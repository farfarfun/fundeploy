//! 进程生命周期：PID 文件、存活判定、优雅停止。

use anyhow::{Context, Result};
use std::path::Path;
use std::time::{Duration, Instant};

/// 读 PID 文件。文件不存在、内容不是正整数，都当成「没有记录在跑的进程」返回 None，
/// 而不是报错——PID 文件缺失是 stop/status 的正常情况，不是故障。
pub fn read_pid_file(path: &Path) -> Option<i32> {
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    match trimmed.parse::<i32>() {
        Ok(pid) if pid > 0 => Some(pid),
        _ => None,
    }
}

pub fn write_pid_file(path: &Path, pid: i32) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("建不了 PID 文件的目录: {}", dir.display()))?;
    }
    std::fs::write(path, format!("{pid}\n"))
        .with_context(|| format!("写不了 PID 文件: {}", path.display()))
}

/// 进程是否活着。
///
/// 等价于 `kill -0 <pid>`，但额外修正两个常见陷阱：
/// - 返回 `EPERM`（进程属于别的用户，如 root）时仍算存活，不能误删其 PID 文件；
/// - 已退出待父进程回收的僵尸进程（Zombie）不算存活，否则 `stop_pid` 会空等完整超时。
///
/// 注意这回答的是「这个 PID 当前有活进程」，不是「还是原来那个进程」：PID 会被系统回收，
/// 调用方在要据此发信号时，应当同时核对进程归属或端口（见 `managed_process` / `StopTarget`）。
pub fn is_alive(pid: i32) -> bool {
    // 最后用 kill -0 确认存在，避免把读取状态时刚被回收的进程误判为存活。
    if pid <= 0 || is_zombie(pid) {
        return false;
    }
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(target_os = "linux")]
fn is_zombie(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // `/proc/<pid>/stat` 格式：`pid (comm) state ...`，comm 里可能有空格和括号，
    // 所以从最后一个 `)` 往后找状态字节。
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return false;
    };
    matches!(rest.trim_start().as_bytes().first(), Some(b'Z' | b'X'))
}

#[cfg(target_os = "macos")]
fn is_zombie(pid: i32) -> bool {
    // XNU 仅在第三个参数非零时查询已退出、等待父进程回收的 PID。
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: 传入匹配的结构体和长度，只在系统返回完整结构体后读取。
    unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            1,
            info.as_mut_ptr().cast(),
            size,
        ) == size
            && info.assume_init().pbi_status == libc::SZOMB
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn is_zombie(pid: i32) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};
    let pid = Pid::from_u32(pid as u32);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        false,
        ProcessRefreshKind::nothing(),
    );
    system
        .process(pid)
        .is_some_and(|p| matches!(p.status(), ProcessStatus::Zombie | ProcessStatus::Dead))
}

/// 绝不能发信号的 PID，`Some` 里是为什么。
///
/// 按端口反查出来的 PID 什么都可能是，动手前先过这道闸：
///
/// - **1 号进程**是 init，容器里把它停了整个容器就跟着没了。
/// - **自己**：fundeploy 占着自己要腾的端口确实少见，但真撞上时信号发出去，
///   调用方剩下的收尾（复查端口、停下一个进程、把服务起回来）一件都不会发生。
pub fn protected(pid: i32) -> Option<&'static str> {
    if pid <= 1 {
        return Some("是 init");
    }
    if pid == std::process::id() as i32 {
        return Some("就是 fundeploy 自己");
    }
    None
}

/// 取 pid 的进程组 ID。拿不到（进程已退出、/proc 不可读）返回 None。
fn pgid_of(pid: i32) -> Option<i32> {
    let r = unsafe { libc::getpgid(pid) };
    if r < 0 {
        None
    } else {
        Some(r)
    }
}

/// 停止一个进程：先 SIGTERM，等到 `timeout` 还活着再 SIGKILL。
///
/// `process_group = true` 时连同整个进程组一起停（服务常会派生子进程，只杀父进程会留下孤儿）。
///
/// # 只有组 leader 才能整组停
///
/// **只有当 pid 本身就是进程组 leader 时，才可以对 `-pgid` 发信号。** 以
/// `nohup cmd &` 方式起的子进程会**继承调用者的进程组**——此时 pgid 指向的是
/// fundeploy 自己（或用户的 shell）所在的组，对 `-pgid` 发 SIGKILL 等于把调用者
/// 连同它的终端会话一起杀掉。无条件 `kill(-pgid)` 的症状是「停个服务顺手把 ssh
/// 会话踢了」，且只在服务由 nohup 起的机器上复现。
pub fn stop_pid(pid: i32, timeout: Duration, process_group: bool) -> Result<()> {
    if !is_alive(pid) {
        return Ok(());
    }

    // 决定信号投给谁：进程组（负数）还是单个进程。
    let target = if process_group {
        match pgid_of(pid) {
            Some(pgid) if pgid == pid => -pgid, // pid 是组 leader，整组停是安全的
            _ => pid,                           // 否则退回只停这一个，绝不碰别人的组
        }
    } else {
        pid
    };

    signal(target, libc::SIGTERM);

    let deadline = Instant::now() + timeout;
    while is_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }

    if is_alive(pid) {
        signal(target, libc::SIGKILL);
        // KILL 之后再给内核一点时间回收，否则紧随其后的 status 会报「还在跑」。
        let deadline = Instant::now() + Duration::from_secs(3);
        while is_alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    Ok(())
}

/// 只投一个 SIGTERM，不等、也不升级成 SIGKILL。
///
/// 给那些「停不下来就该停手」的进程用。数据库是典型：SIGKILL 过去虽然能从 WAL
/// 恢复，但那是下次启动时实打实的一轮崩溃恢复，不该由一条 upgrade 顺手触发。
pub fn term(pid: i32) {
    signal(pid, libc::SIGTERM);
}

/// 投信号。失败一律忽略：进程正好在这一刻退出（ESRCH）是竞态而非错误，
/// 而权限不足（EPERM）在 stop 的语义下也只能继续往下走到超时。
fn signal(target: i32, sig: libc::c_int) {
    unsafe {
        libc::kill(target, sig);
    }
}

/// 跳过服务停止强杀确认的环境变量名（交互终端下也不再询问）。
pub(crate) const ENV_STOP_KILL_YES: &str = "FUNDEPLOY_STOP_KILL_PORT_YES";

/// 记录确认框中展示的目标，避免用户输入期间 PID 已经换成另一个进程。
#[derive(Clone, PartialEq)]
pub(crate) struct StopTarget {
    name: std::ffi::OsString,
    started: u64,
}

impl StopTarget {
    pub(crate) fn name(&self) -> String {
        self.name.to_string_lossy().into_owned()
    }

    pub(crate) fn snapshot(pid: i32) -> Option<Self> {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
        let pid = Pid::from_u32(pid as u32);
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            false,
            ProcessRefreshKind::nothing(),
        );
        let p = system.process(pid)?;
        Some(Self {
            name: p.name().to_owned(),
            started: p.start_time(),
        })
    }

    pub(crate) fn confirm(pid: i32, source: &str) -> Result<Self> {
        if let Some(reason) = protected(pid) {
            anyhow::bail!("{source} 的 PID {pid} {reason}，已中止停止操作");
        }
        let target = Self::snapshot(pid)
            .with_context(|| format!("{source} 的 PID {pid} 无法读取，已中止停止操作"))?;
        let prompt = format!(
            "{source} 的 PID {pid}（{}）无法确认归属，仍要终止这个进程吗？",
            target.name.to_string_lossy()
        );
        if !crate::ui::confirm_default_yes(&prompt, ENV_STOP_KILL_YES) {
            anyhow::bail!("已保留 PID {pid}，中止停止操作");
        }
        Ok(target)
    }

    pub(crate) fn recheck(&self, pid: i32) -> Result<()> {
        if Self::snapshot(pid).as_ref() != Some(self) {
            anyhow::bail!("PID {pid} 的进程已变化，已中止停止操作");
        }
        Ok(())
    }
}

/// 按 PID 文件停止，并在停成功后删掉那个文件。
pub fn stop_by_pid_file(path: &Path, timeout: Duration, process_group: bool) -> Result<bool> {
    stop_owned_pid_file(path, timeout, process_group, |_| true)
}

pub(crate) fn stop_owned_pid_file(
    path: &Path,
    timeout: Duration,
    process_group: bool,
    owns: impl Fn(i32) -> bool,
) -> Result<bool> {
    let Some(pid) = read_pid_file(path) else {
        // 没有 PID 文件：可能从没起过，也可能上次是干净退出的。都不算错。
        let _ = std::fs::remove_file(path);
        return Ok(false);
    };
    if !is_alive(pid) {
        // 陈旧的 PID 文件。清掉它，让下次 status 不再误报「在跑」。
        let _ = std::fs::remove_file(path);
        return Ok(false);
    }
    if let Some(reason) = protected(pid) {
        anyhow::bail!(
            "{} 记录的 PID {pid} {reason}，已中止停止操作",
            path.display()
        );
    }
    let owned = owns(pid);
    if !owned {
        let target = StopTarget::confirm(pid, &path.display().to_string())?;
        if read_pid_file(path) != Some(pid) {
            anyhow::bail!("{} 的 PID 记录已变化，已中止停止操作", path.display());
        }
        target.recheck(pid)?;
    }
    stop_pid(pid, timeout, owned && process_group)?;
    if read_pid_file(path) == Some(pid) {
        let _ = std::fs::remove_file(path);
    }
    Ok(true)
}

/// 优先认启动时传入的 PID 文件标记。旧版启动的进程按专属安装目录核实。
pub(crate) fn managed_process(pid: i32, pid_file: &Path, install_dir: &Path) -> Option<bool> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let pid = Pid::from_u32(pid as u32);
    let mut system = System::new();
    let fields = ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::Always)
        .with_cmd(UpdateKind::Always)
        .with_environ(UpdateKind::Always);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, fields);
    let process = system.process(pid)?;
    if let Some(marker) = process
        .environ()
        .iter()
        .filter_map(|s| s.to_str())
        .find_map(|s| s.strip_prefix("FUNDEPLOY_SERVICE_PID_FILE="))
    {
        return Some(Path::new(marker) == pid_file);
    }
    let dir = install_dir.canonicalize().ok()?;
    let exe = process.exe()?;
    if exe.starts_with(&dir) {
        return Some(true);
    }
    // venv 的 python 往往是系统解释器的符号链接，argv[0] 仍指向 venv/bin。
    let matches = |arg: &std::ffi::OsString| {
        let p = Path::new(arg);
        p.is_absolute() && (p.starts_with(&dir) || p.starts_with(install_dir))
    };
    if process.cmd().first().is_some_and(matches) {
        return Some(true);
    }
    // 只有解释器的脚本参数才代表正在执行的程序，普通程序打开的文件不能用来认领进程。
    let interpreter = exe.file_name()?.to_str()?;
    let runs_script =
        interpreter.starts_with("python") || matches!(interpreter, "node" | "bash" | "sh" | "dash");
    Some(runs_script && process.cmd().get(1).is_some_and(matches))
}

/// 检查某个进程的名称、可执行路径或命令行是否包含上游服务的标识词（按边界分段匹配，忽略大小写）。
///
/// 给上游 CLI 报告的残留 PID 做归属核实，避免陈旧 PID 文件里的数字被系统复用到
/// 无关进程后遭到误杀。
pub(crate) fn process_matches_tokens(pid: i32, tokens: &[String]) -> bool {
    if tokens.is_empty() || pid <= 0 {
        return false;
    }
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let pid = Pid::from_u32(pid as u32);
    let mut system = System::new();
    let fields = ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::Always)
        .with_cmd(UpdateKind::Always);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, fields);
    let Some(process) = system.process(pid) else {
        return false;
    };
    let mut haystacks = Vec::new();
    if let Some(name) = process.name().to_str() {
        haystacks.push(name.to_ascii_lowercase());
    }
    if let Some(exe) = process.exe().and_then(|p| p.to_str()) {
        haystacks.push(exe.to_ascii_lowercase());
    }
    for arg in process.cmd() {
        if let Some(s) = arg.to_str() {
            haystacks.push(s.to_ascii_lowercase());
        }
    }
    haystacks.iter().any(|h| {
        h.split([
            '/', '\\', ':', '=', '.', ' ', '\t', ',', ';', '(', ')', '[', ']',
        ])
        .filter(|seg| !seg.is_empty())
        .any(|seg| tokens.iter().any(|tok| seg == tok))
    })
}

/// 后台起一个进程，返回它的 PID。
///
/// 做了三件 `nohup cmd &` 会做的事：输出重定向到日志、脱离终端、自成进程组。
///
/// 自成进程组（`setsid`）不只是为了躲 SIGHUP。[`stop_pid`] 只在 pid 本身是组
/// leader 时才敢整组停，而服务基本都会派生子进程；不 setsid 的话子进程继承的是
/// fundeploy 自己的组，整组停这条路就彻底走不通，只能留下孤儿。
///
/// 日志按 0600 建。服务往日志里打密码是常事（code-server 启动时就会把自动生成的
/// 登录密码写进去），默认 umask 下的 0644 等于把它给了同机所有用户。
pub fn spawn_detached(
    argv: &[String],
    cwd: &Path,
    env: &[crate::common::cmd::EnvEdit],
    log: &Path,
) -> Result<i32> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::process::CommandExt;

    let (program, args) = argv.split_first().context("启动命令是空的")?;

    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("建日志目录失败: {}", dir.display()))?;
    }
    let out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(log)
        .with_context(|| format!("打开日志失败: {}", log.display()))?;
    // mode() 只在新建时生效。上一轮以 0644 建出来的日志得收紧一次，不然
    // 「以后都是 0600」对那台已经跑过的机器是空话。
    let _ = std::fs::set_permissions(log, std::fs::Permissions::from_mode(0o600));
    let err = out
        .try_clone()
        .with_context(|| format!("打开日志失败: {}", log.display()))?;

    let mut c = std::process::Command::new(program);
    c.args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(err);
    crate::common::cmd::apply_env(&mut c, env);
    unsafe {
        c.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let child = c
        .spawn()
        .with_context(|| format!("起不了 {program}（工作目录 {}）", cwd.display()))?;
    Ok(child.id() as i32)
}

/// 在作用域内把 SIGINT/SIGTERM 从「默认杀掉自己」改成「记下来」。
///
/// 给前台子进程用：Ctrl+C 会投给整个前台进程组，父子都收到。父进程若按默认行为
/// 当场死掉，就没机会去停它先前起好的后台组件，留下孤儿进程。
///
/// 装的必须是**处理函数**而不是 `SIG_IGN`：`exec` 会把已装处理函数的信号重置为
/// 默认行为，但会保留 `SIG_IGN`——用 `SIG_IGN` 的话子进程也跟着忽略 Ctrl+C，
/// 表现为「按了没反应」。
pub struct SignalGuard {
    saved: Vec<(libc::c_int, libc::sighandler_t)>,
}

static CAUGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_signal(_sig: libc::c_int) {
    CAUGHT.store(true, std::sync::atomic::Ordering::SeqCst);
}

impl SignalGuard {
    pub fn install() -> Self {
        CAUGHT.store(false, std::sync::atomic::Ordering::SeqCst);
        let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        let mut saved = Vec::new();
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            let prev = unsafe { libc::signal(sig, handler) };
            saved.push((sig, prev));
        }
        Self { saved }
    }

    /// 作用域内有没有收到过信号。
    pub fn caught(&self) -> bool {
        CAUGHT.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for SignalGuard {
    fn drop(&mut self) {
        for (sig, prev) in self.saved.drain(..) {
            unsafe {
                libc::signal(sig, prev);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn 按标识词核实进程归属() {
        use std::io::Read;
        use std::process::{Command, Stdio};

        // 等 shell 就绪再查命令行，关闭输入管道即可退出，不留下 sleep 子进程。
        let mut child = Command::new("/bin/sh")
            .args(["-c", "printf x; read -r line", "funflix-api"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdout.take().unwrap().read_exact(&mut [0]).unwrap();
        let pid = child.id() as i32;
        assert!(process_matches_tokens(pid, &["funflix-api".into()]));
        assert!(!process_matches_tokens(pid, &["funread-api".into()]));
        assert!(!process_matches_tokens(pid, &[]));
        child.wait().unwrap();
    }

    #[test]
    fn 确认后仍须是原来的进程() {
        let pid = std::process::id() as i32;
        let mut shown = StopTarget::snapshot(pid).unwrap();
        shown.recheck(pid).unwrap();
        shown.started = shown.started.wrapping_sub(1);
        assert!(shown.recheck(pid).is_err());
    }

    #[test]
    fn 自己一定活着() {
        let me = unsafe { libc::getpid() };
        assert!(is_alive(me));
    }

    #[test]
    fn 非法_pid_一律判死() {
        assert!(!is_alive(0));
        assert!(!is_alive(-1));
    }

    #[test]
    fn 读不存在的_pid_文件返回_none() {
        let d = tmp();
        assert_eq!(read_pid_file(&d.path().join("nope.pid")), None);
    }

    #[test]
    fn pid_文件里的空白被忽略() {
        let d = tmp();
        let p = d.path().join("a.pid");
        std::fs::write(&p, "  12345 \n").unwrap();
        assert_eq!(read_pid_file(&p), Some(12345));
    }

    #[test]
    fn 垃圾内容的_pid_文件返回_none() {
        let d = tmp();
        let p = d.path().join("b.pid");
        // 服务崩在写 PID 文件的半路上，或磁盘满了只写进半行，都会得到这种内容。
        // 这里必须返回 None 而不是 panic，否则 status 会直接崩掉而不是报「没在跑」。
        for junk in ["", "abc", "0", "-5", "12x34", "\n\n"] {
            std::fs::write(&p, junk).unwrap();
            assert_eq!(read_pid_file(&p), None, "junk={junk:?}");
        }
    }

    #[test]
    fn 写了能读回来() {
        let d = tmp();
        let p = d.path().join("c/d/e.pid"); // 顺带验证父目录会被建出来
        write_pid_file(&p, 4242).unwrap();
        assert_eq!(read_pid_file(&p), Some(4242));
    }

    #[test]
    fn 停一个陈旧_pid_文件不报错且会清掉文件() {
        let d = tmp();
        let p = d.path().join("stale.pid");
        // 取一个几乎不可能存在的 PID。
        let mut f = std::fs::File::create(&p).unwrap();
        writeln!(f, "4194303").unwrap();
        drop(f);
        let stopped = stop_by_pid_file(&p, Duration::from_secs(1), false).unwrap();
        assert!(!stopped, "不该报告「停掉了」——那个进程本来就不在");
        assert!(!p.exists(), "陈旧 PID 文件必须被清掉");
    }

    #[test]
    fn 真的能停掉一个子进程() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("起不了 sleep");
        let pid = child.id() as i32;
        assert!(is_alive(pid));

        stop_pid(pid, Duration::from_secs(5), false).unwrap();
        assert!(!is_alive(pid), "待回收的进程应判定为已停止");
        let reaper = std::thread::spawn(move || child.wait().unwrap());
        while !reaper.is_finished() {
            assert!(!is_alive(pid), "回收中的进程应判定为已停止");
        }
        reaper.join().unwrap();
        assert!(!is_alive(pid));
    }

    #[test]
    fn 停不是组_leader_的进程时绝不整组停() {
        // 这条守的是上面那条「血换来的规则」：测试进程自己不是组 leader 时
        // （cargo test 跑在 shell 的进程组里），stop_pid 必须退化成只停单个进程。
        // 若实现回退成无条件 kill(-pgid)，这个测试会把 cargo test 自己杀掉——
        // 表现为整个测试二进制被 SIGKILL，而不是一条断言失败。
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let me = unsafe { libc::getpid() };

        // 子进程继承了我们的组，所以它的 pgid != 它自己的 pid。
        let child_pgid = pgid_of(pid).unwrap();
        assert_ne!(
            child_pgid, pid,
            "前提不成立：子进程竟是组 leader，这个测试就测不到那条规则了"
        );

        stop_pid(pid, Duration::from_secs(5), true).unwrap();
        let _ = child.wait();

        assert!(!is_alive(pid), "子进程该被停掉");
        assert!(is_alive(me), "调用者必须还活着——整组停会把自己也杀了");
    }
}
