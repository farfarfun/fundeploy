//! 服务层。
//!
//! 对外只有一个 [`Service`]：配置、装、升、退、起、跑、停、重启、查、卸，
//! 命令行照着调就行。
//!
//! 往里分三族，分界线是**谁管进程**和**包从哪来**：
//!
//! | | 进程归上游管 | 进程归 fundeploy 管 |
//! |---|---|---|
//! | **包来自 PyPI/npm** | [`upstream`] | [`venv`] |
//! | **包来自 GitHub release** | — | [`daemon`] |
//!
//! - [`upstream`]：上游 CLI 自带 `server start/stop/status`，PID 文件、守护、
//!   日志都是它自己的事，fundeploy 只负责装包、按顺序调它、核对端口。
//! - [`daemon`]：上游只给一个前台二进制，进程管理这摊事全落在 fundeploy 头上——
//!   下载附件、起后台进程、写 PID、停的时候 TERM 完再 KILL。
//! - [`venv`]：同样由 fundeploy 管进程，但包是 pip 装进一个独占虚拟环境的。
//!   认进程的方式也因此不同：venv 里的控制台脚本跑起来 `/proc/<pid>/exe` 是
//!   python 解释器，只能认「属于这个 venv」而不是某个具体文件。
//!
//! 三族各自把生命周期实现一次，具体服务退化成一份声明。
//!
//! 三族都装不下的服务直接实现 [`Service`]（见 [`paperclip`]），并用
//! [`Service::extras`] 把标准动作之外的东西挂出来。

pub mod airflow;
pub mod casdoor;
pub mod celery;
pub mod config;
pub mod daemon;
pub mod frp;
pub mod funclash;
pub mod funfleet;
pub mod funmill;
pub mod hapi;
pub mod paperclip;
pub mod registry;
mod settings;
pub mod spec;
pub(crate) mod systemd;
pub mod upstream;
pub mod venv;

use std::path::Path;
use std::time::{Duration, Instant};

use crate::common::{fs, port, proc};
use crate::ui;

/// 等端口监听起来的上限。
///
/// 启动命令只要 fork 成功就返回 0，子进程几秒后崩掉它也不报错，所以必须自己等
/// 端口。这个值要能覆盖「装了一堆依赖的 Python 后端 import 完」的时间。
const START_TIMEOUT: Duration = Duration::from_secs(30);

/// stop 收尾强停时，SIGTERM 之后等多久再上 SIGKILL。
///
/// 比正常停止的宽限短得多：走到这一步，这个进程已经收过一轮停止请求了
/// （daemon/venv 自己的 TERM→KILL，或者上游 stop 发的那个 TERM），还赖着
/// 不走就别再陪它等下去。
const FORCE_GRACE: Duration = Duration::from_secs(5);

pub use crate::Extra;
pub use systemd::Scope as AutostartScope;

/// 一个服务能做的事。两族各自实现一遍，命令行只认这个。
pub trait Service {
    fn name(&self) -> &str;
    fn summary(&self) -> &str;
    /// 这个服务会占住的端口，列表里拿来提示。
    fn ports(&self) -> Vec<u16>;

    /// 默认使用通用配置向导，多角色服务可自行分发。
    fn configure(&self, args: &[String]) -> anyhow::Result<()> {
        settings::configure(self.name(), args)
    }

    fn install(&self, version: Option<&str>) -> anyhow::Result<()>;
    fn upgrade(&self) -> anyhow::Result<()>;
    fn rollback(&self, version: &str) -> anyhow::Result<()>;
    fn start(&self) -> anyhow::Result<()>;
    fn run(&self) -> anyhow::Result<()>;
    fn stop(&self) -> anyhow::Result<()>;
    fn restart(&self) -> anyhow::Result<()>;
    fn status(&self) -> anyhow::Result<()>;
    fn uninstall(&self) -> anyhow::Result<()>;

    fn autostart(&self, enable: bool, now: bool) -> anyhow::Result<()> {
        self.autostart_in(enable, now, None)
    }

    fn autostart_in(
        &self,
        _enable: bool,
        _now: bool,
        _scope: Option<AutostartScope>,
    ) -> anyhow::Result<()> {
        anyhow::bail!(
            "{} 不支持此开机自启操作。当前支持 Linux 上的 new-api、frpc、frps",
            self.name()
        )
    }

    /// 这个服务额外支持的动作。绝大多数服务没有。
    fn extras(&self) -> &'static [Extra] {
        &[]
    }

    /// 执行一个额外动作。`args` 是动作名之后的全部参数。
    ///
    /// 名字由命令行对着 [`Service::extras`] 核过才会传进来，所以实现里不必再防
    /// 不认识的名字——走到默认实现只说明声明和实现对不上，那是编程错误。
    fn extra(&self, name: &str, args: &[String]) -> anyhow::Result<()> {
        let _ = args;
        anyhow::bail!("{} 声明了动作 {name} 却没有实现它", self.name())
    }
}

/// 归属未知的监听进程需要逐个确认；任何未解决的占用都会中断 restart。
fn force_free_port(
    label: &str,
    host: &str,
    port: u16,
    owns: impl Fn(i32) -> bool,
) -> anyhow::Result<()> {
    let listening =
        || port::listening_many(&[port]).contains(&port) || port::is_listening(host, port);
    if !listening() {
        return Ok(());
    }
    let listeners: Vec<_> = port::holders(port)
        .into_iter()
        .filter(|h| h.protos.contains(&"tcp"))
        .collect();
    if listeners.is_empty() {
        if !listening() {
            return Ok(());
        }
        anyhow::bail!("{label} 的端口 {port} 仍在监听，无法确认占用者");
    }
    let mut targets = Vec::new();
    for h in &listeners {
        if let Some(reason) = proc::protected(h.pid) {
            anyhow::bail!(
                "{label} 的端口 {port} 被 {} 占用，该进程{reason}，已中止",
                describe(h)
            );
        }
        let consent = if owns(h.pid) {
            None
        } else {
            Some(proc::StopTarget::confirm(
                h.pid,
                &format!("{label} 端口 {port}"),
            )?)
        };
        targets.push((h.pid, consent));
    }
    for (pid, consent) in targets {
        if !port::holders(port)
            .iter()
            .any(|v| v.pid == pid && v.protos.contains(&"tcp"))
        {
            continue;
        }
        match consent {
            Some(target) => target.recheck(pid)?,
            None if !owns(pid) => anyhow::bail!("PID {pid} 的归属已变化，已中止停止操作"),
            None => {}
        }
        proc::stop_pid(pid, FORCE_GRACE, false)?;
    }
    if listening() {
        anyhow::bail!("{label} 的端口 {port} 仍在监听，停止失败");
    }
    Ok(())
}

/// 把占用者说清楚：有进程名就带上。问人「要不要停掉 PID 12345」，光一个数字
/// 没法判断；带上 `gunicorn` 才认得出那是不是自己要停的东西。
fn describe(h: &port::Holder) -> String {
    if h.comm.is_empty() {
        format!("PID {}", h.pid)
    } else {
        format!("PID {}（{}）", h.pid, h.comm)
    }
}

/// 等待刚启动的进程把端口监听起来；若期间进程已提前退出则立刻中止，避免干等满超时。
pub(crate) enum ListenWait {
    Listening,
    Exited,
    TimedOut,
}

pub(crate) fn wait_for_pid_listener(
    label: &str,
    pid: i32,
    host: &str,
    port: u16,
    timeout: Duration,
) -> ListenWait {
    let sp = ui::Spinner::new(format!("等 {label} 监听 {host}:{port}"));
    let deadline = Instant::now() + timeout;
    loop {
        if port::is_listening(host, port) {
            sp.done(format!("{label} 起来了，{host}:{port} 在听"));
            return ListenWait::Listening;
        }
        if !proc::is_alive(pid) {
            // 进程虽退，极少数 daemon 会 fork 后退出父进程，补查一次端口防误判。
            if port::is_listening(host, port) {
                sp.done(format!("{label} 起来了，{host}:{port} 在听"));
                return ListenWait::Listening;
            }
            sp.give_up();
            return ListenWait::Exited;
        }
        if Instant::now() >= deadline {
            sp.give_up();
            return ListenWait::TimedOut;
        }
        sp.tick();
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// 读取服务日志末尾若干行（256 KiB 窗口，大日志不 OOM，非 UTF-8 不崩）。
pub(crate) fn format_tail(path: &Path, lines: usize) -> String {
    match fs::tail_lines(path, lines) {
        None => "（读不到日志）".into(),
        Some(s) if s.is_empty() => "（日志是空的）".into(),
        Some(s) => s,
    }
}

/// 卸载确认的跳过开关。实现和 tool 那边共用一份（见
/// [`crate::common::env::uninstall_yes_var`]）：变量名是对外承诺，两份实现漂开
/// 一点，无人值守脚本就会静默卡在确认上。
pub(crate) use crate::common::env::uninstall_yes_var as uninstall_env_var;

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn 没人占的端口不用腾也不报错() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        force_free_port("测试", "127.0.0.1", port, |_| false).unwrap();
    }

    #[test]
    fn 占用者的提示里带着进程名() {
        // 问「要停掉 PID 12345 吗」时，光一个数字没法判断该不该答应。
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let me = std::process::id() as i32;

        let h = port::holders(port)
            .into_iter()
            .find(|h| h.pid == me)
            .expect("自己持有的 socket 必须能反查到");
        let s = describe(&h);

        assert!(s.contains(&me.to_string()), "实际: {s}");
        assert!(s.contains('（'), "没带上进程名: {s}");
        drop(listener);
    }

    #[test]
    fn 自己占的端口不会把自己杀掉() {
        // 没有 proc::protected 那道闸，这条测试会把测试进程自己干掉。
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        assert!(force_free_port("测试", "127.0.0.1", port, |_| true).is_err());

        assert!(
            port::is_listening("127.0.0.1", port),
            "端口 {port} 不该被腾掉"
        );
        drop(listener);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn 停止后按端口关闭残留监听进程() {
        let _g = crate::common::env::test_env::EnvGuard::set(&[("NONINTERACTIVE", Some("1"))]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // 只传入本测试的监听 socket，避免子进程持有并行测试的端口。
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .stdin(std::os::fd::OwnedFd::from(listener))
            .spawn()
            .unwrap();

        force_free_port("测试", "127.0.0.1", port, |_| false).unwrap();
        let freed = !port::is_taken(port);
        let _ = child.kill();
        child.wait().unwrap();
        assert!(freed, "端口 {port} 没腾出来");
    }

    #[test]
    fn 注册表里没有重名服务() {
        let names: Vec<String> = registry::all()
            .iter()
            .map(|s| s.name().to_string())
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "有重名: {names:?}");
    }

    #[test]
    fn 按名字能找到服务() {
        for name in registry::names() {
            assert!(registry::find(&name).is_some(), "找不到 {name}");
        }
        assert!(registry::find("__不存在的服务__").is_none());
    }

    #[test]
    fn 所有服务的端口在全局范围内不撞车() {
        // 同机常常同时跑好几个服务，端口撞了会表现成「另一个服务莫名其妙起不来」。
        let mut seen: Vec<(u16, String)> = Vec::new();
        for s in registry::all() {
            for p in s.ports() {
                if let Some((_, who)) = seen.iter().find(|(x, _)| *x == p) {
                    panic!("端口 {p} 被 {who} 和 {} 同时占用", s.name());
                }
                seen.push((p, s.name().to_string()));
            }
        }
    }
}
