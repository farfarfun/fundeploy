//! fundeploy 自己当进程管理器的那一族。
//!
//! 这些服务上游只发一个前台二进制（GitHub release 的附件），没有 `server start`
//! 之类的东西。于是下载、解包、起后台进程、写 PID、停的时候先 TERM 后 KILL，
//! 全都落在这儿。
//!
//! 目录是固定的四格，`home` 由各服务自己给：
//!
//! ```text
//! <home>/app/   上游解出来的东西，每次装都整个换掉
//! <home>/data/  服务自己的数据，装和升都不碰
//! <home>/run/   PID 文件
//! <home>/log/   日志
//! ```
//!
//! `app/` 整体替换是刻意的：原地覆盖会把上个版本多出来的文件留在那里，上游删掉
//! 某个插件之后它还在，表现为「升级了但老行为还在」。

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};

use super::{force_free_port, systemd, uninstall_env_var, Extra, Service, START_TIMEOUT};
use crate::common::fs::guard_removable;
use crate::common::platform::Platform;
use crate::common::{archive, cmd, download, github, port, proc};
use crate::ui;

/// 按 tag 和平台算出附件名。
///
/// 收 tag 而不是版本号，因为附件名里嵌的到底带不带 `v` 各家不一样
/// （`new-api-v0.12.6` 对 `code-server-4.112.0-linux-amd64.tar.gz`）。
pub type AssetFn = Box<dyn Fn(&str, Platform) -> String>;

/// 上游在 GitHub release 里发二进制。
pub struct Github {
    pub repo: String,
    pub asset: AssetFn,
    /// 归档要剥掉的前导目录层数，对应 `tar --strip-components`。
    pub strip: usize,
    /// 附件是裸二进制时，放进 `app/` 后叫什么名字。
    pub binary_name: String,
    /// 往回翻几条 release 找带附件的那条。
    pub scan: usize,
}

/// 一个要守着的进程。
pub struct Proc {
    pub key: String,
    pub label: String,
    /// 可执行文件，相对 `app/`。
    pub bin: String,
    pub args: Vec<String>,
    pub host: String,
    /// 0 表示没有本地监听端口，按托管 PID 判断运行状态。
    pub port: u16,
    /// 在哪个目录下跑。
    pub cwd: PathBuf,
    pub env: Vec<cmd::EnvEdit>,
}

impl Proc {
    pub fn new(key: &str, label: &str, bin: &str, host: &str, port: u16, cwd: PathBuf) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            bin: bin.into(),
            args: Vec::new(),
            host: host.into(),
            port,
            cwd,
            env: Vec::new(),
        }
    }

    pub fn args(mut self, args: Vec<String>) -> Self {
        self.args = args;
        self
    }

    pub fn env(mut self, k: &str, v: impl Into<String>) -> Self {
        self.env.push((k.into(), Some(v.into())));
        self
    }

    /// 确保这个变量不出现在子进程的环境里。见 [`cmd::EnvEdit`]。
    pub fn unset(mut self, k: &str) -> Self {
        self.env.push((k.into(), None));
        self
    }

    /// 监听地址在本机之外也能到吗。
    fn is_public(&self) -> bool {
        port::is_public(&self.host)
    }
}

pub struct DaemonSpec {
    pub name: String,
    pub summary: String,
    pub home: PathBuf,
    pub source: Github,
    pub procs: Vec<Proc>,
    /// 装完/起完给人看的入口地址。
    pub entry: Option<String>,
    pub notes: Vec<String>,
}

impl DaemonSpec {
    pub fn new(name: &str, summary: &str, home: PathBuf, source: Github, procs: Vec<Proc>) -> Self {
        Self {
            name: name.into(),
            summary: summary.into(),
            home,
            source,
            procs,
            entry: None,
            notes: Vec::new(),
        }
    }

    pub fn entry(mut self, url: impl Into<String>) -> Self {
        self.entry = Some(url.into());
        self
    }

    pub fn note(mut self, n: impl Into<String>) -> Self {
        self.notes.push(n.into());
        self
    }

    pub fn app_dir(&self) -> PathBuf {
        self.home.join("app")
    }
    pub fn data_dir(&self) -> PathBuf {
        self.home.join("data")
    }
    pub(super) fn pid_file(&self, p: &Proc) -> PathBuf {
        self.home.join("run").join(format!("{}.pid", p.key))
    }
    fn log_file(&self, p: &Proc) -> PathBuf {
        self.home.join("log").join(format!("{}.log", p.key))
    }
    /// 装进去的是哪个版本。上游二进制的 `--version` 未必和 release tag 对得上，
    /// 自己记一笔最靠得住。
    pub(super) fn version_file(&self) -> PathBuf {
        self.home.join("version")
    }

    pub fn installed_version(&self) -> Option<String> {
        let v = std::fs::read_to_string(self.version_file()).ok()?;
        let v = v.trim().to_string();
        (!v.is_empty()).then_some(v)
    }

    pub(super) fn validate(&self) -> Result<()> {
        if !self.home.is_absolute() {
            bail!("{} 服务目录必须是绝对路径", self.name);
        }
        if self.procs.is_empty() {
            bail!("服务 {} 没有进程声明", self.name);
        }
        let mut seen: Vec<&str> = Vec::new();
        for p in &self.procs {
            if seen.contains(&p.key.as_str()) {
                bail!("服务 {} 里有重复的进程 key: {}", self.name, p.key);
            }
            seen.push(&p.key);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- Daemon

pub trait Daemon {
    fn spec(&self) -> &DaemonSpec;

    // ------------------------------------------------------------ 钩子

    /// 在下载和修改本地目录前核对安装条件。
    fn prepare_install(&self, _version: Option<&str>) -> Result<()> {
        Ok(())
    }

    /// 启动时才读取凭据，菜单和状态查询不需要加载密钥。
    fn process_env(&self, p: &Proc) -> Result<Vec<cmd::EnvEdit>> {
        Ok(p.env.clone())
    }

    /// 启动前要就位的东西（配置文件、数据目录、密钥）。
    fn ensure_config(&self) -> Result<()> {
        Ok(())
    }

    /// 装完之后的收尾。
    fn post_install(&self) -> Result<()> {
        Ok(())
    }

    /// status 末尾追加的服务专属信息。
    fn extra_status(&self) -> Result<()> {
        Ok(())
    }

    fn configure(&self, args: &[String]) -> Result<()> {
        super::settings::configure(&self.spec().name, args)
    }

    fn extras(&self) -> &'static [Extra] {
        &[]
    }

    fn extra(&self, name: &str, _args: &[String]) -> Result<()> {
        bail!("{} 没有 {name} 这个动作", self.spec().name)
    }

    fn managed_pid(&self, p: &Proc) -> Option<i32> {
        let spec = self.spec();
        let path = spec.pid_file(p);
        proc::read_pid_file(&path)
            .filter(|&pid| proc::managed_process(pid, &path, &spec.app_dir()) == Some(true))
    }

    /// 实际生效的端口。
    ///
    /// 有些服务的端口最终由它自己的配置文件说了算（new-api 读 `.env` 里的 PORT），
    /// 声明里的值只是默认。看状态、等监听都得用这个。
    fn effective_port(&self, p: &Proc) -> u16 {
        p.port
    }

    /// 安装包缺少可用的上游 SHA-256 时是否拒绝安装。
    fn require_checksum(&self) -> bool {
        false
    }

    fn checksums_url<'a>(&self, release: &'a github::Release, _asset: &str) -> Option<&'a str> {
        release.checksums_url()
    }

    /// 切换 `app/` 之前校验解包内容。校验失败时原安装毫发无损。
    fn validate_staging(&self, _staging: &Path, _version: &str) -> Result<()> {
        Ok(())
    }

    // ------------------------------------------------------------ 生命周期

    fn install(&self, version: Option<&str>) -> Result<()> {
        let spec = self.spec();
        spec.validate()?;
        self.prepare_install(version)?;
        let src = &spec.source;
        let plat = Platform::current()?;
        download::hint_mirror();

        let (release, asset_name) = match version {
            Some(v) => {
                let tag = github::tag_of(v)?;
                let r = github::by_tag(&src.repo, &tag)?;
                let name = (src.asset)(&r.tag_name, plat);
                if r.asset(&name).is_none() {
                    bail!(
                        "{} 的 {tag} 里没有 {name}（这个版本没发当前平台的包）",
                        src.repo
                    );
                }
                (r, name)
            }
            // latest 可能刚打完 tag、CI 还没传附件，照着它装只会 404。
            None => github::latest_with_asset(&src.repo, src.scan, |t| (src.asset)(t, plat))?,
        };
        let url = release
            .asset(&asset_name)
            .map(|a| a.browser_download_url.clone())
            .unwrap_or_else(|| github::asset_url(&src.repo, &release.tag_name, &asset_name));

        ui::step(format!(
            "安装 {} {}（{asset_name}）",
            spec.name,
            release.version()
        ));

        // 临时目录放在 home 下而不是 /tmp：同一个文件系统，最后那步换目录才是
        // 原子的 rename，且随机名避免并发安装互相踩踏、出错自动清理。
        std::fs::create_dir_all(&spec.home)
            .with_context(|| format!("建目录失败: {}", spec.home.display()))?;
        let work_dir = tempfile::Builder::new()
            .prefix(".tmp-")
            .tempdir_in(&spec.home)
            .with_context(|| format!("建临时目录失败: {}", spec.home.display()))?;
        let work = work_dir.path();

        let downloaded = work.join(&asset_name);
        let got_sha = download::to_file_sha256(&url, &downloaded, &asset_name)?;

        let checksums = self
            .checksums_url(&release, &asset_name)
            .and_then(|u| download::get_text(u).ok());
        if self.require_checksum() {
            download::verify_required(&got_sha, checksums.as_deref(), &asset_name)?;
        } else {
            download::verify_hash(&got_sha, checksums.as_deref(), &asset_name)?;
        }

        let staging = work.join("app");
        unpack(&downloaded, &asset_name, &staging, src)?;

        // 解出来没有要跑的那个文件，多半是 strip 剥多了或者上游换了布局。
        // 这里不拦住的话，install 报成功、start 才说找不到二进制。
        for p in &spec.procs {
            let bin = staging.join(&p.bin);
            if !bin.is_file() {
                bail!(
                    "{asset_name} 里没有 {}（解包后的布局和预期不符，strip={} 可能不对）",
                    p.bin,
                    src.strip
                );
            }
            archive::make_executable(&bin)?;
        }
        self.validate_staging(&staging, release.version())?;

        activate(self, work_dir, release.version())?;

        ui::blank();
        ui::heading("已安装版本");
        ui::kv(&spec.name, Some(release.version()));
        ui::hint(format!("装在 {}", spec.home.display()));
        Ok(())
    }

    fn upgrade(&self) -> Result<()> {
        let spec = self.spec();
        spec.validate()?;

        let before = spec.installed_version();
        self.install(None)?;
        ui::blank();
        ui::heading("版本变化");
        ui::info(format!(
            "{}: {} -> {}",
            spec.name,
            before.as_deref().unwrap_or("未安装"),
            spec.installed_version().as_deref().unwrap_or("未知"),
        ));

        Ok(())
    }

    fn rollback(&self, version: &str) -> Result<()> {
        let spec = self.spec();
        spec.validate()?;
        let v = version.trim().trim_start_matches(['v', 'V']);
        if v.is_empty() {
            bail!(
                "rollback 要给版本号，例如: fundeploy service {} rollback 0.12.6",
                spec.name
            );
        }

        self.install(Some(v))?;
        ui::ok(format!("已回退到 {v}。"));
        Ok(())
    }

    fn start(&self) -> Result<()> {
        let spec = self.spec();
        spec.validate()?;
        self.require_installed()?;
        if systemd::supported(&spec.name)
            && std::env::var_os("INVOCATION_ID").is_some()
            && std::env::var("FUNDEPLOY_SYSTEMD_START").as_deref() == Ok(&spec.name)
        {
            if self.running() {
                bail!("{} 已有进程在运行，systemd 不接管旧进程", spec.name);
            }
        } else if let Some(unit) = systemd::current(spec)? {
            if unit.active || (unit.enabled && self.managed_pid(&spec.procs[0]).is_none()) {
                unit.control("start")?;
                ui::ok(format!("{} 已启动。", spec.name));
                return Ok(());
            }
        }
        ensure_dirs(spec)?;
        self.ensure_config()?;

        for p in &spec.procs {
            let port = self.effective_port(p);
            if port != 0 && port::is_listening(&p.host, port) {
                if port::listener_pid(port)
                    .and_then(|pid| proc::managed_process(pid, &spec.pid_file(p), &spec.app_dir()))
                    != Some(true)
                {
                    bail!("{}:{} 已有监听，无法确认归属，启动中止", p.host, port);
                }
                ui::info(format!("{} {}:{port} 已在运行，跳过。", p.label, p.host));
                continue;
            }
            if let Some(pid) = self.managed_pid(p) {
                if port != 0 {
                    bail!(
                        "{} 进程 {pid} 未监听端口 {port}，请用 restart 重启",
                        p.label
                    );
                }
                ui::info(format!("{} 已在运行（PID {pid}），跳过。", p.label));
                continue;
            }
            self.spawn(p, port)?;
        }

        ui::ok("已启动。");
        if let Some(url) = &spec.entry {
            ui::hint(format!("入口: {url}"));
        }
        for n in &spec.notes {
            ui::hint(n);
        }
        Ok(())
    }

    /// 前台跑最后一个进程，前面的后台起；前台退出时把后台那些一起停掉。
    fn run(&self) -> Result<()> {
        let spec = self.spec();
        spec.validate()?;
        self.require_installed()?;
        if systemd::current(spec)?.is_some_and(|unit| unit.active) {
            bail!("{} 已由 systemd 启动，请先停止服务", spec.name);
        }
        ensure_dirs(spec)?;

        // run 起的是全新一套。接管已有进程的话，前台一退就会把别人起的服务停掉。
        for p in &spec.procs {
            let port = self.effective_port(p);
            if self.managed_pid(p).is_some() {
                bail!("{} 已在后台运行，请先停止。", p.label);
            }
            if port != 0 && port::is_listening(&p.host, port) {
                bail!(
                    "{} 的端口 {port} 已被占用；run 不接管已有进程。\n\
                     要前台跑，先 `fundeploy service {} stop`。",
                    p.label,
                    spec.name
                );
            }
        }
        self.ensure_config()?;

        let (last, rest) = spec
            .procs
            .split_last()
            .ok_or_else(|| anyhow!("服务 {} 没有进程", spec.name))?;

        let env = self.process_env(last)?;
        let mut started: Vec<&Proc> = Vec::new();
        let mut result = Ok(());
        for p in rest {
            let port = self.effective_port(p);
            if let Err(e) = self.spawn(p, port) {
                result = Err(e);
                break;
            }
            started.push(p);
        }

        if result.is_ok() {
            ui::step(format!(
                "前台启动 {}（Ctrl+C 退出，退出时自动停掉后台进程）",
                last.label
            ));
            let argv = self.argv(last)?;
            // 前台子进程和自己在同一个进程组里，Ctrl+C 两边都收到。自己要是按默认
            // 行为当场死掉，就没机会回来停上面那些后台进程了。
            let guard = proc::SignalGuard::install();
            let code = cmd::spawn_status_in(&argv, &env, Some(&last.cwd));
            drop(guard);

            result = match code {
                // 被信号终止（Ctrl+C）是正常的退出方式，不是失败。
                Ok(Some(0)) | Ok(None) => Ok(()),
                Ok(Some(c)) => Err(anyhow!("{} 退出，退出码 {c}", last.label)),
                Err(e) => Err(e),
            };
        }

        if !started.is_empty() {
            ui::blank();
            for p in started.iter().rev() {
                if let Err(e) = self.kill(p) {
                    result = result.and(Err(e));
                }
            }
        }
        result
    }

    fn stop(&self) -> Result<()> {
        let spec = self.spec();
        spec.validate()?;
        if let Some(unit) = systemd::current(spec)? {
            if !unit.active {
                return self.stop_managed(&spec.procs[0]);
            }
            if unit.enabled {
                unit.control("stop")?;
            } else {
                unit.disable(true)?;
            }
            ui::info("已停止。");
            return Ok(());
        }
        // 逆序停：先停依赖别人的那个，它才不会在被依赖方消失后报一堆连接错误。
        let mut result = Ok(());
        for p in spec.procs.iter().rev() {
            if let Err(e) = self.kill(p) {
                ui::warn(format!("{}: {e}", p.label));
                result = result.and(Err(e));
            }
        }
        result?;
        ui::info("已停止。");
        Ok(())
    }

    fn restart(&self) -> Result<()> {
        self.stop()?;
        ui::blank();
        self.start()
    }

    /// 一张卡片说完：版本、每个进程的状态、要排查时去哪看。
    ///
    /// 这里不用 [`ui::warn`]——「进程在但端口没监听」是**状态本身**，不是操作中
    /// 途出的意外。分到 stderr 会让一次 status 的输出一半进文件、一半留在屏幕，
    /// 顺序还会因为两个流各自缓冲而错乱。真正的 warn 留给 install / start / stop
    /// 那些「正在做事，出了点意外」的场合。
    fn status(&self) -> Result<()> {
        let spec = self.spec();
        spec.validate()?;
        let mut card = ui::Card::new(&spec.name);
        if systemd::supported(&spec.name) {
            match systemd::status(spec) {
                Ok(label) => card = card.row("开机自启", label),
                Err(e) => {
                    card = card.row("开机自启", "无法确认");
                    ui::warn(e.to_string());
                }
            }
        }

        match spec.installed_version() {
            Some(v) => card = card.row("版本", v),
            None => {
                card = card.row_state("版本", ui::State::Idle, "未安装");
                card = card.note(format!("装上: fundeploy service {} install", spec.name));
            }
        }

        let ports: Vec<u16> = spec.procs.iter().map(|p| self.effective_port(p)).collect();
        let listeners: Vec<_> = ports.iter().copied().filter(|&port| port != 0).collect();
        let holders_map = port::holders_many(&listeners);

        let mut up = 0usize;
        for (p, &port) in spec.procs.iter().zip(&ports) {
            let at = format!("{}:{port}", p.host);
            let pid = self.managed_pid(p);
            if port == 0 {
                card = if let Some(pid) = pid {
                    up += 1;
                    card.row_state(&p.label, ui::State::Up, format!("进程在运行 · PID {pid}"))
                } else {
                    card.row_state(&p.label, ui::State::Idle, "未运行")
                };
                continue;
            }
            let listening = port::is_listening(&p.host, port);

            let (st, text) = match (pid, listening) {
                (Some(pid), true) => {
                    up += 1;
                    (ui::State::Up, format!("在运行 · PID {pid} · {at}"))
                }
                // PID 还活着但端口没开：多半是起来之后业务初始化就挂了，
                // 这跟「没在运行」是两件事，排查方向也不一样。
                (Some(pid), false) => {
                    (ui::State::Down, format!("进程在 PID {pid}，但 {at} 没监听"))
                }
                // 端口有人但 PID 文件对不上。是手工起的本服务，还是别的程序正好占了
                // 这个端口，差别很大——后者意味着 start 会起不来、stop 不会去碰它。
                (None, true) => {
                    let listener = holders_map
                        .get(&port)
                        .and_then(|hs| hs.iter().find(|h| h.protos.contains(&"tcp")))
                        .map(|h| h.pid);
                    match listener {
                        Some(other) => {
                            match proc::managed_process(other, &spec.pid_file(p), &spec.app_dir()) {
                                Some(true) => {
                                    up += 1;
                                    (
                                        ui::State::Up,
                                        format!(
                                            "在运行 · PID {other}（不是 fundeploy 起的）· {at}"
                                        ),
                                    )
                                }
                                Some(false) => (
                                    ui::State::Down,
                                    format!("{at} 被 PID {other} 占着，跑的不是本服务"),
                                ),
                                None => (
                                    ui::State::Down,
                                    format!("{at} 被 PID {other} 占着，认不出是不是本服务"),
                                ),
                            }
                        }
                        None => (ui::State::Partial, format!("端口已监听 · 归属未知 · {at}")),
                    }
                }
                (None, false) => (ui::State::Idle, format!("没在运行 · {at}")),
            };
            card = card.row_state(&p.label, st, text);
        }

        let (bst, blabel) = match (up, spec.procs.len()) {
            (_, 0) => (ui::State::Idle, "没有进程".to_string()),
            (0, _) => (ui::State::Idle, "未运行".to_string()),
            (u, n) if u == n => (ui::State::Up, "在运行".to_string()),
            (u, n) => (ui::State::Partial, format!("部分 {u}/{n}")),
        };
        card.badge(bst, blabel).print();

        // 日志路径摆在框外：它常常比框里所有字段都长，塞进去只会把整张卡片
        // 撑到满屏宽，或者被省略成看不出是哪个文件。
        for p in &spec.procs {
            ui::hint(format!("日志 {} {}", p.label, spec.log_file(p).display()));
        }

        self.extra_status()
    }

    fn uninstall(&self) -> Result<()> {
        let spec = self.spec();
        guard_removable(&spec.home)?;

        ui::confirm_destructive(
            &format!(
                "将停止服务并删除整个 {}（含 data/ 下的数据，不可逆），确认？",
                spec.home.display()
            ),
            &uninstall_env_var(&spec.name),
        )?;

        self.stop()?;
        if let Some(unit) = systemd::current(spec)? {
            unit.disable(true)?;
        }
        ui::blank();

        if spec.home.exists() {
            std::fs::remove_dir_all(&spec.home)
                .with_context(|| format!("删除失败: {}", spec.home.display()))?;
        }
        ui::ok(format!("已删除 {}。", spec.home.display()));
        Ok(())
    }

    // ------------------------------------------------------------ 内部

    /// 我们起的那份在跑吗。
    ///
    /// 跟「端口上有东西」不是一回事。别人的进程占着同一个端口时这里要答「没在跑」，
    /// 否则 upgrade/rollback 会先去停一个不归自己管的进程，再在换完包之后把一个
    /// 从没停过的服务「恢复」起来。
    fn running(&self) -> bool {
        let spec = self.spec();
        spec.procs.iter().any(|p| {
            if self.managed_pid(p).is_some() {
                return true;
            }
            let port = self.effective_port(p);
            if port == 0 {
                return false;
            }
            // PID 文件没了也可能真是我们的进程（手工删过），认二进制。
            port::listener_pid(port)
                .and_then(|pid| proc::managed_process(pid, &spec.pid_file(p), &spec.app_dir()))
                .unwrap_or(false)
        })
    }

    fn require_installed(&self) -> Result<()> {
        let spec = self.spec();
        for p in &spec.procs {
            if !spec.app_dir().join(&p.bin).is_file() {
                bail!(
                    "{} 还没装（{} 不存在）\n先执行 `fundeploy service {} install`",
                    p.label,
                    spec.app_dir().join(&p.bin).display(),
                    spec.name
                );
            }
        }
        Ok(())
    }

    fn argv(&self, p: &Proc) -> Result<Vec<String>> {
        let bin = self.spec().app_dir().join(&p.bin);
        let mut argv = vec![bin.to_string_lossy().into_owned()];
        argv.extend(p.args.iter().cloned());
        Ok(argv)
    }

    /// 等待监听就绪，无监听端口的进程检查是否提前退出。
    fn spawn(&self, p: &Proc, port: u16) -> Result<()> {
        let spec = self.spec();
        if p.is_public() {
            ui::warn(format!(
                "{} 监听 {}，本机之外也能访问；确认这是你要的。",
                p.label, p.host
            ));
        }
        std::fs::create_dir_all(&p.cwd)
            .with_context(|| format!("建工作目录失败: {}", p.cwd.display()))?;
        if port == 0 {
            ui::step(format!("启动 {}", p.label));
        } else {
            ui::step(format!("启动 {}，监听 {}:{port}", p.label, p.host));
        }

        let log = spec.log_file(p);
        let argv = self.argv(p)?;
        let mut env = self.process_env(p)?;
        env.push((
            "FUNDEPLOY_SERVICE_PID_FILE".into(),
            Some(spec.pid_file(p).display().to_string()),
        ));
        let pid = proc::spawn_detached(&argv, &p.cwd, &env, &log)?;
        let pid_file = spec.pid_file(p);
        proc::write_pid_file(&pid_file, pid)?;

        let state = if port == 0 {
            std::thread::sleep(std::time::Duration::from_secs(2));
            if proc::is_alive(pid) {
                return Ok(());
            }
            super::ListenWait::Exited
        } else {
            super::wait_for_pid_listener(&p.label, pid, &p.host, port, START_TIMEOUT)
        };
        match state {
            super::ListenWait::Listening => Ok(()),
            super::ListenWait::Exited => {
                let _ = std::fs::remove_file(&pid_file);
                bail!(
                    "{} 起来之后就退了（PID {pid} 已经没了）。\n日志 {}:\n{}",
                    p.label,
                    log.display(),
                    super::format_tail(&log, 20)
                )
            }
            super::ListenWait::TimedOut => {
                let why = if proc::is_alive(pid) {
                    format!(
                        "{} 起来了（PID {pid}）但端口 {port} 迟迟没被监听。",
                        p.label
                    )
                } else {
                    let _ = std::fs::remove_file(&pid_file);
                    format!("{} 起来之后就退了（PID {pid} 已经没了）。", p.label)
                };
                bail!(
                    "{why}\n日志 {}:\n{}",
                    log.display(),
                    super::format_tail(&log, 20)
                )
            }
        }
    }

    fn kill(&self, p: &Proc) -> Result<()> {
        let spec = self.spec();
        ui::step(format!("停止 {}", p.label));
        let owns =
            |pid| proc::managed_process(pid, &spec.pid_file(p), &spec.app_dir()) == Some(true);
        proc::stop_owned_pid_file(&spec.pid_file(p), START_TIMEOUT, true, owns)?;
        let port = self.effective_port(p);
        if port != 0 {
            force_free_port(&p.label, &p.host, port, owns)?;
        }
        Ok(())
    }

    /// 启用自启前由 fundeploy 启动的后台进程仍在原会话。只停已确认的 PID。
    fn stop_managed(&self, p: &Proc) -> Result<()> {
        let Some(pid) = self.managed_pid(p) else {
            ui::info("服务未运行。");
            return Ok(());
        };
        let file = self.spec().pid_file(p);
        if proc::protected(pid).is_some() || self.managed_pid(p) != Some(pid) {
            bail!("无法确认 {} 进程归属，已中止停止操作", p.label);
        }
        proc::stop_pid(pid, START_TIMEOUT, true)?;
        if proc::read_pid_file(&file) == Some(pid) {
            std::fs::remove_file(file)?;
        }
        ui::info("已停止。");
        Ok(())
    }
}

// ---------------------------------------------------------------- 安装细节

fn ensure_dirs(spec: &DaemonSpec) -> Result<()> {
    for d in ["run", "log", "data"] {
        let p = spec.home.join(d);
        std::fs::create_dir_all(&p).with_context(|| format!("建目录失败: {}", p.display()))?;
    }
    Ok(())
}

/// 把下载来的附件铺到 `staging`。
fn unpack(downloaded: &Path, asset_name: &str, staging: &Path, src: &Github) -> Result<()> {
    match archive::Kind::of(asset_name) {
        archive::Kind::Raw => {
            std::fs::create_dir_all(staging)
                .with_context(|| format!("建目录失败: {}", staging.display()))?;
            let to = staging.join(&src.binary_name);
            std::fs::rename(downloaded, &to)
                .with_context(|| format!("放置二进制失败: {}", to.display()))?;
            archive::make_executable(&to)
        }
        archive::Kind::TarGz => {
            // 镜像站出错时常常回一个 HTML 错误页，但 HTTP 状态是 200、文件名还是
            // .tar.gz。不看魔数的话，报错会是「不是有效的 gzip 流」，离真因太远。
            if !archive::looks_gzip(downloaded) {
                bail!(
                    "{asset_name} 下下来不是 gzip（多半是镜像或代理回了错误页）。\n\
                     换个源再试: FUNDEPLOY_GITHUB_DOWNLOAD_MODE=hub_proxy"
                );
            }
            archive::extract(downloaded, asset_name, staging, src.strip)
        }
        archive::Kind::Zip => archive::extract(downloaded, asset_name, staging, src.strip),
    }
}

/// 下载和验证全部完成后才停服。版本记录放在最后，失败时仍对应旧程序。
fn activate(
    service: &(impl Daemon + ?Sized),
    work: tempfile::TempDir,
    version: &str,
) -> Result<()> {
    let spec = service.spec();
    let app = spec.app_dir();
    let old = work.path().join("app.old");
    let staged = work.path().join("app");
    let had_old = app.try_exists()?;
    let is_running = || -> Result<bool> {
        Ok(systemd::current(spec)?.is_some_and(|unit| unit.active) || service.running())
    };
    let running = is_running()?;
    if running {
        ui::step("新包已就绪，停服切换版本");
        service.stop()?;
    }

    let mut backed_up = false;
    let mut switched = false;
    let result = (|| -> Result<()> {
        if had_old {
            std::fs::rename(&app, &old).context("备份旧程序失败")?;
            backed_up = true;
        }
        std::fs::rename(&staged, &app).context("启用新版本失败")?;
        switched = true;
        service.post_install()?;
        if running {
            service.start().context("新版本启动失败")?;
        }
        crate::common::fs::write_atomic(&spec.version_file(), &format!("{version}\n"))
            .context("写版本记录失败")
    })();
    let Err(error) = result else { return Ok(()) };

    let restore = (|| -> Result<()> {
        if switched {
            if running && is_running()? {
                service.stop().context("停止新版本失败")?;
            }
            std::fs::rename(&app, &staged).context("移出新版本失败")?;
        }
        if backed_up {
            std::fs::rename(&old, &app).context("还原旧程序失败")?;
        }
        if running {
            service.start().context("重新启动原版本失败")?;
        }
        Ok(())
    })();
    if let Err(recovery) = restore {
        let saved = work.keep();
        return Err(error.context(format!(
            "恢复失败（{recovery:#}），已保留现场 {}，请检查 {}",
            saved.display(),
            app.display()
        )));
    }
    if had_old {
        Err(error.context("换包失败，已退回原来那份"))
    } else {
        Err(error.context("安装失败，已撤回新程序"))
    }
}

#[cfg(test)]
fn tail(path: &Path, lines: usize) -> String {
    super::format_tail(path, lines)
}

// ---------------------------------------------------------------- 适配

/// 把 [`Daemon`] 接到统一的 [`Service`] 上。另一族也有一个这样的壳，
/// 见 [`super::upstream::Adapter`] 处的说明。
pub struct Adapter<T>(pub T);

impl<T: Daemon> Service for Adapter<T> {
    fn name(&self) -> &str {
        &self.0.spec().name
    }
    fn summary(&self) -> &str {
        &self.0.spec().summary
    }
    fn ports(&self) -> Vec<u16> {
        self.0
            .spec()
            .procs
            .iter()
            .map(|p| self.0.effective_port(p))
            .filter(|&port| port != 0)
            .collect()
    }
    fn install(&self, version: Option<&str>) -> Result<()> {
        self.0.install(version)
    }
    fn upgrade(&self) -> Result<()> {
        self.0.upgrade()
    }
    fn rollback(&self, version: &str) -> Result<()> {
        self.0.rollback(version)
    }
    fn start(&self) -> Result<()> {
        self.0.start()
    }
    fn run(&self) -> Result<()> {
        self.0.run()
    }
    fn stop(&self) -> Result<()> {
        self.0.stop()
    }
    fn restart(&self) -> Result<()> {
        self.0.restart()
    }
    fn autostart_in(&self, enable: bool, now: bool, scope: Option<systemd::Scope>) -> Result<()> {
        systemd::set(&self.0, enable, now, scope)
    }
    fn status(&self) -> Result<()> {
        self.0.status()
    }
    fn uninstall(&self) -> Result<()> {
        self.0.uninstall()
    }
    fn configure(&self, args: &[String]) -> Result<()> {
        self.0.configure(args)
    }
    fn extras(&self) -> &'static [Extra] {
        self.0.extras()
    }
    fn extra(&self, name: &str, args: &[String]) -> Result<()> {
        self.0.extra(name, args)
    }
}

pub fn boxed<T: Daemon + 'static>(t: T) -> Box<dyn Service> {
    Box::new(Adapter(t))
}

/// 没有任何特殊性的后台服务。
pub struct Declared(pub DaemonSpec);

impl Daemon for Declared {
    fn spec(&self) -> &DaemonSpec {
        &self.0
    }
}

pub fn declared(spec: DaemonSpec) -> Box<dyn Service> {
    boxed(Declared(spec))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(procs: Vec<Proc>) -> DaemonSpec {
        DaemonSpec::new(
            "demo",
            "演示",
            PathBuf::from("/tmp/__fd_demo"),
            Github {
                repo: "o/r".into(),
                asset: Box::new(|tag, p| format!("demo-{tag}-{}-{}", p.os.go(), p.arch.go())),
                strip: 1,
                binary_name: "demo".into(),
                scan: 10,
            },
            procs,
        )
    }

    fn one(key: &str, port: u16) -> Proc {
        Proc::new(key, key, "demo", "127.0.0.1", port, PathBuf::from("/tmp"))
    }

    #[test]
    fn 目录布局是固定的四格() {
        let s = spec(vec![one("main", 1)]);
        assert!(s.app_dir().ends_with("app"));
        assert!(s.data_dir().ends_with("data"));
        assert!(s.pid_file(&s.procs[0]).ends_with("run/main.pid"));
        assert!(s.log_file(&s.procs[0]).ends_with("log/main.log"));
    }

    #[test]
    fn 重复的进程_key_在声明阶段就被挡住() {
        // key 决定 PID 文件名，重了会让两个进程抢同一个文件：
        // 停的时候只停得掉后写进去的那个，另一个变成孤儿。
        let s = spec(vec![one("main", 1), one("main", 2)]);
        assert!(s.validate().unwrap_err().to_string().contains("重复"));
        assert!(spec(vec![]).validate().is_err());
    }

    #[test]
    fn 附件名按_tag_和平台拼出来() {
        let s = spec(vec![one("main", 1)]);
        let p = Platform {
            os: crate::common::platform::Os::Linux,
            arch: crate::common::platform::Arch::Aarch64,
        };
        assert_eq!((s.source.asset)("v1.2.3", p), "demo-v1.2.3-linux-arm64");
    }

    #[test]
    fn 换目录失败时旧版本会被放回来() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        let work = tempfile::tempdir_in(dir.path()).unwrap();
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("old"), b"v1").unwrap();
        let mut demo = spec(vec![one("demo", 0)]);
        demo.home = dir.path().to_owned();

        // staging 不存在 —— 第二步的 rename 必然失败。
        let err = activate(&Declared(demo), work, "2").unwrap_err();
        assert!(err.to_string().contains("退回"), "实际: {err}");
        assert_eq!(std::fs::read(app.join("old")).unwrap(), b"v1");
    }

    #[test]
    fn 换目录会整个替换而不是叠加() {
        // 原地覆盖会把上个版本多出来的文件留下，表现为「升级了但老行为还在」。
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        let work = tempfile::tempdir_in(dir.path()).unwrap();
        let staging = work.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("只有老版本有"), b"x").unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("新文件"), b"y").unwrap();

        let mut demo = spec(vec![one("demo", 0)]);
        demo.home = dir.path().to_owned();
        activate(&Declared(demo), work, "2").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("version")).unwrap(),
            "2\n"
        );
        assert!(app.join("新文件").exists());
        assert!(!app.join("只有老版本有").exists());
    }

    #[test]
    fn 写版本失败也要撤回新程序() {
        let dir = tempfile::tempdir().unwrap();
        let mut demo = spec(vec![one("demo", 0)]);
        demo.home = dir.path().to_owned();
        let work = tempfile::tempdir_in(dir.path()).unwrap();
        std::fs::create_dir(demo.version_file()).unwrap();
        std::fs::create_dir(demo.app_dir()).unwrap();
        std::fs::write(demo.app_dir().join("old"), "1").unwrap();
        std::fs::create_dir(work.path().join("app")).unwrap();
        let e = activate(&Declared(demo), work, "2").unwrap_err();
        assert!(format!("{e:#}").contains("写版本记录失败"));
        assert!(dir.path().join("app/old").exists());
    }

    #[test]
    fn 启动失败会恢复旧程序并重新启动() {
        struct Demo(DaemonSpec, std::cell::Cell<bool>);
        impl Daemon for Demo {
            fn spec(&self) -> &DaemonSpec {
                &self.0
            }
            fn running(&self) -> bool {
                self.1.get()
            }
            fn stop(&self) -> Result<()> {
                self.1.set(false);
                Ok(())
            }
            fn start(&self) -> Result<()> {
                self.1.set(true);
                if self.spec().app_dir().join("bad").exists() {
                    bail!("新版本端口未监听");
                }
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let mut demo = Demo(spec(vec![one("demo", 0)]), std::cell::Cell::new(true));
        demo.0.home = dir.path().to_owned();
        let app = demo.spec().app_dir();
        std::fs::create_dir(&app).unwrap();
        std::fs::write(app.join("old"), "old").unwrap();
        std::fs::write(demo.spec().version_file(), "1").unwrap();
        let work = tempfile::tempdir_in(dir.path()).unwrap();
        std::fs::create_dir(work.path().join("app")).unwrap();
        std::fs::write(work.path().join("app/bad"), "").unwrap();
        let e = activate(&demo, work, "2").unwrap_err();
        assert!(format!("{e:#}").contains("新版本端口未监听"));
        assert!(demo.running() && app.join("old").exists());
        assert_eq!(demo.spec().installed_version().as_deref(), Some("1"));
    }

    #[test]
    fn 恢复失败会保留备份路径() {
        struct Demo(DaemonSpec, PathBuf);
        impl Daemon for Demo {
            fn spec(&self) -> &DaemonSpec {
                &self.0
            }
            fn post_install(&self) -> Result<()> {
                std::fs::create_dir(self.1.join("app"))?;
                std::fs::write(self.1.join("app/busy"), "")?;
                bail!("模拟收尾失败")
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir_in(dir.path()).unwrap();
        let mut demo = Demo(spec(vec![one("demo", 0)]), work.path().to_owned());
        demo.0.home = dir.path().to_owned();
        std::fs::create_dir(demo.spec().app_dir()).unwrap();
        std::fs::write(demo.spec().app_dir().join("old"), "1").unwrap();
        std::fs::create_dir(work.path().join("app")).unwrap();
        let e = activate(&demo, work, "2").unwrap_err();
        assert!(e.to_string().contains(&demo.1.display().to_string()));
        assert!(demo.1.join("app.old/old").exists());
    }

    #[test]
    fn 日志尾巴只取最后几行() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("a.log");
        std::fs::write(
            &log,
            (1..=50).fold(String::new(), |a, i| a + &format!("{i}\n")),
        )
        .unwrap();
        let t = tail(&log, 3);
        assert_eq!(t, "48\n49\n50");
        assert!(tail(&dir.path().join("没有"), 3).contains("读不到"));
    }

    #[test]
    fn 非本机地址会被认出来() {
        let mut p = one("main", 1);
        assert!(!p.is_public());
        p.host = "0.0.0.0".into();
        assert!(p.is_public());
    }
}
