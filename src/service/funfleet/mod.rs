//! 由 FunDeploy 托管个人版 Hub。Runner 在授权的执行机单独配置。
mod config;
mod runner;

use super::{
    daemon::{Daemon, DaemonSpec, Github, Proc},
    uninstall_env_var, Extra, START_TIMEOUT,
};
use crate::common::{cmd, env, port, proc};
use crate::ui;
use anyhow::{bail, ensure, Context, Result};
use std::{
    fs,
    os::unix::fs::symlink,
    path::Path,
    time::{Duration, Instant},
};

pub(super) struct Funfleet(DaemonSpec, Option<runner::Runner>);

const HOST: &str = "127.0.0.1";
const ASSET: &str = "funfleet-linux-x64.tar.gz";

fn stable_version(version: &str) -> bool {
    let mut parts = version.strip_prefix('v').unwrap_or(version).split('.');
    parts.clone().count() == 3
        && parts.all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
}

impl Funfleet {
    pub(super) fn new() -> Self {
        let home = env::home().join(".farfarfun/funfleet");
        let saved = config::read_optional(&home).ok().flatten();
        let port = config::effective_port(saved.as_ref());
        let hub = Proc::new(
            "hub",
            "FunFleet Hub",
            "funfleet",
            HOST,
            port,
            home.join("data"),
        )
        .args(vec!["hub".into(), "--no-relay".into()]);
        let github = Github {
            repo: "farfarfun/funfleet".into(),
            asset: Box::new(|tag, _| {
                if stable_version(tag) {
                    ASSET.into()
                } else {
                    String::new()
                }
            }),
            strip: 0,
            binary_name: "funfleet".into(),
            scan: 10,
        };
        Self(
            DaemonSpec::new(
                "funfleet",
                "FunFleet 个人版 Hub 与网页控制台",
                home,
                github,
                vec![hub],
            )
            .entry(format!("http://{HOST}:{port}"))
            .note("在可信终端执行 fundeploy service funfleet token 查看登录令牌。"),
            None,
        )
    }

    fn runner(&self, launch: bool) -> Result<Self> {
        let mut service = Self::new();
        service.0.name = "funfleet runner".into();
        service.0.entry = None;
        service.0.notes.clear();
        let mut worker = Proc::new(
            "runner",
            "FunFleet Runner",
            "funfleet",
            HOST,
            0,
            self.0.home.join("data"),
        );
        if launch {
            let settings = runner::load(&self.0.home)?;
            worker.args = vec![
                "runner".into(),
                "start-sync".into(),
                "--workspace-root".into(),
                settings.root.to_str().context("仓库路径须为 UTF-8")?.into(),
            ];
            service.1 = Some(settings);
        }
        service.0.procs = vec![worker];
        Ok(service)
    }

    fn dispatch(&self, runner: bool, args: &[String]) -> Result<()> {
        let (action, rest) = match args.split_first() {
            Some((name, rest)) => (name.as_str(), rest),
            None if ui::interactive() => {
                let mut choices = vec!["config", "start", "status", "restart", "stop"];
                if !runner {
                    choices.extend(["run", "token"]);
                }
                (
                    inquire::Select::new("FunFleet 操作", choices).prompt()?,
                    args,
                )
            }
            None => ("status", args),
        };
        if action == "config" {
            return if runner {
                runner::configure(&self.0.home, rest)
            } else {
                config::configure(&self.0.home, rest)
            };
        }
        if action == "token" && !runner {
            return config::token(&self.0.home, rest);
        }
        // Runner 没有监听端口，前台 run 不记录 PID，无法防止重复接单。
        ensure!(
            !runner || action != "run",
            "请用 runner start 启动托管 Runner"
        );
        ensure!(rest.is_empty(), "仅 config 和 token 接受额外参数");
        let worker;
        let service = if runner {
            worker = self.runner(matches!(action, "start" | "restart"))?;
            &worker
        } else {
            self
        };
        match action {
            "start" => service.start(),
            "stop" => service.stop(),
            "run" => service.run(),
            "restart" => service.restart(),
            "status" => service.status(),
            "--help" | "-h" => {
                ui::info(
                    "fundeploy service funfleet hub config|start|run|status|restart|stop|token",
                );
                ui::info("fundeploy service funfleet runner config|start|status|restart|stop");
                Ok(())
            }
            _ => bail!("未知角色操作，请使用 --help 查看可用操作"),
        }
    }

    fn check_paths(&self) -> Result<()> {
        crate::common::fs::guard_removable(&self.0.home)?;
        ensure!(!self.0.home.is_symlink(), "FunFleet 目录不能是链接");
        for dir in [
            "app",
            "app/funfleet",
            "version",
            "data",
            "data/funfleet.sqlite",
            "log",
            "run",
            "run/hub.pid",
            "run/runner.pid",
            "log/hub.log",
            "log/runner.log",
        ] {
            ensure!(
                !self.0.home.join(dir).is_symlink(),
                "FunFleet {dir} 不能是链接"
            );
        }
        Ok(())
    }
}

impl Daemon for Funfleet {
    fn spec(&self) -> &DaemonSpec {
        &self.0
    }

    fn prepare_install(&self, version: Option<&str>) -> Result<()> {
        ensure!(
            cfg!(all(target_os = "linux", target_arch = "x86_64")),
            "FunFleet 个人版目前仅支持 Linux x86_64"
        );
        ensure!(
            version.is_none_or(stable_version),
            "请使用正式版本号，例如 0.1.0"
        );
        self.check_paths()?;
        ensure!(
            !self.runner(false)?.running(),
            "请先停止正在运行的 FunFleet Runner 再切换程序版本"
        );
        config::ensure(&self.0.home)
    }

    fn require_checksum(&self) -> bool {
        true
    }

    fn validate_staging(&self, staging: &Path) -> Result<()> {
        for item in [
            "funfleet",
            "web/index.html",
            "web/main.dart.js",
            "artifacts.json",
        ] {
            let path = staging.join(item);
            ensure!(
                path.is_file() && !path.is_symlink(),
                "FunFleet 包缺少 {item} 或包含链接"
            );
        }
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(staging.join("artifacts.json"))?)?;
        ensure!(
            manifest["role"] == "candidate"
                && manifest["cli"].as_str().is_some_and(stable_version)
                && manifest["workspace"].as_str().is_some_and(
                    |sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
                ),
            "FunFleet 构件版本记录无效"
        );
        Ok(())
    }

    fn post_install(&self) -> Result<()> {
        ui::hint("运行 fundeploy service funfleet start 启动 Hub，配置和会话在升级时保留。");
        Ok(())
    }

    fn ensure_config(&self) -> Result<()> {
        self.check_paths()?;
        if self.1.is_some() {
            return Ok(());
        }
        let p = &self.0.procs[0];
        if port::is_listening(HOST, p.port) {
            ensure!(
                self.managed_pid(p).is_some() && self.managed_pid(p) == port::listener_pid(p.port),
                "无法确认端口 {} 的 Hub 归属，已保留原进程",
                p.port
            );
        }
        // Hub 从当前目录读取 web/ 和 SQLite。只链接静态资源，保留独立的数据目录。
        crate::service::config::ensure_private_dir(&self.0.data_dir())?;
        let web = self.0.data_dir().join("web");
        let target = Path::new("../app/web");
        if web.is_symlink() {
            ensure!(web.read_link()? == target, "FunFleet data/web 指向未知目录");
        } else {
            symlink(target, &web).context("无法创建 FunFleet data/web，保留已有文件")?;
        }
        Ok(())
    }

    fn process_env(&self, p: &Proc) -> Result<Vec<cmd::EnvEdit>> {
        // 不继承调用方的 Runner、模型、写入或对外集成配置。
        let mut edits: Vec<_> = std::env::vars_os()
            .filter_map(|(name, _)| name.into_string().ok())
            .filter(|name| name.starts_with("FUNFLEET_"))
            .map(|name| (name, None))
            .collect();
        if let Some(profile) = &self.1 {
            edits.extend(profile.env(&self.0.home)?);
            // Hub 根据令牌确定机器身份，确认与授权的仓库配置匹配后才允许接单。
            let binary = self.0.app_dir().join("funfleet");
            let reply = cmd::try_run_with(
                [binary.as_path(), Path::new("runner"), Path::new("status")],
                &edits,
            )?;
            ensure!(
                reply.success(),
                "Hub 连接或 Runner 认证失败，请检查地址、证书及机器令牌"
            );
            let state: serde_json::Value =
                serde_json::from_str(&reply.stdout).context("Hub 机器状态无效")?;
            ensure!(
                state["machine"].as_str() == Some(&profile.name),
                "机器名与 Hub 令牌绑定不一致"
            );
            return Ok(edits);
        }
        let auth = config::read(&self.0.home)?;
        if auth.writes {
            edits.push(("FUNFLEET_WRITES".into(), Some("1".into())));
        }
        edits.extend([
            ("FUNFLEET_PORT".into(), Some(p.port.to_string())),
            ("FUNFLEET_TOKEN".into(), Some(auth.token)),
            (
                "FUNFLEET_RUNNERS".into(),
                Some(serde_json::to_string(&auth.runners)?),
            ),
            ("FUNFLEET_CODEX_ONLY".into(), Some("1".into())),
        ]);
        Ok(edits)
    }

    fn extra_status(&self) -> Result<()> {
        if self.0.procs[0].key == "hub" {
            self.runner(false)?.status()?;
        }
        Ok(())
    }

    fn managed_pid(&self, p: &Proc) -> Option<i32> {
        // 同一程序也可手动启动，且 Hub 和 Runner 共用它。必须同时匹配启动标记与可执行文件。
        let file = self.0.pid_file(p);
        let pid = proc::read_pid_file(&file)?;
        if proc::protected(pid).is_some() || !proc::is_alive(pid) {
            return None;
        }
        let exe = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        let expected = self.0.app_dir().join(&p.bin).canonicalize().ok()?;
        let marker = format!("FUNDEPLOY_SERVICE_PID_FILE={}", file.display());
        (exe == expected
            && fs::read(format!("/proc/{pid}/environ"))
                .ok()?
                .split(|b| *b == 0)
                .any(|var| var == marker.as_bytes()))
        .then_some(pid)
    }

    fn kill(&self, p: &Proc) -> Result<()> {
        self.check_paths()?;
        let file = self.0.pid_file(p);
        let recorded = proc::read_pid_file(&file);
        if let Some(pid) = recorded.filter(|&pid| proc::is_alive(pid)) {
            ensure!(
                self.managed_pid(p) == Some(pid),
                "无法确认 PID {pid} 属于 {}，已保留该进程",
                p.label
            );
            // Runner 可派生 Codex，向已确认归属的独立进程组发送停止信号。
            proc::stop_pid(pid, START_TIMEOUT, p.key == "runner")?;
            ensure!(
                !proc::is_alive(pid),
                "{} PID {pid} 未退出，保留进程记录",
                p.label
            );
        }
        if file.try_exists()? {
            ensure!(
                proc::read_pid_file(&file) == recorded,
                "{} 进程记录已变更",
                p.label
            );
            fs::remove_file(file)?;
        }
        if p.port != 0 {
            let deadline = Instant::now() + Duration::from_secs(2);
            while port::is_listening(HOST, p.port) {
                let listener = port::listener_pid(p.port);
                if recorded.is_none()
                    || (listener.is_some() && listener != recorded)
                    || Instant::now() >= deadline
                {
                    bail!("端口 {} 仍被占用，未终止其他进程（原 PID {recorded:?}，监听 PID {listener:?}）",p.port);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Ok(())
    }

    fn uninstall(&self) -> Result<()> {
        ui::confirm_destructive(
            "停止 Hub 与 Runner 并卸载 FunFleet？保留凭据、会话数据库和日志。",
            &uninstall_env_var("funfleet"),
        )?;
        self.runner(false)?.stop()?;
        self.stop()?;
        for path in [self.0.app_dir(), self.0.version_file()] {
            if path.try_exists()? {
                if path.is_dir() && path == self.0.app_dir() {
                    fs::remove_dir_all(path)?;
                } else {
                    fs::remove_file(path)?;
                }
            }
        }
        ui::ok("已卸载 FunFleet，保留配置、会话和日志。");
        Ok(())
    }

    fn extras(&self) -> &'static [Extra] {
        &[
            Extra {
                name: "hub",
                about: "管理个人版 Hub、端口和令牌",
            },
            Extra {
                name: "master",
                about: "Hub 别名，兼容 HAPI 的 Master 操作习惯",
            },
            Extra {
                name: "runner",
                about: "管理本机执行端、授权仓库和 Codex 网关",
            },
            Extra {
                name: "token",
                about: "在可信终端查看所有者令牌或指定机器令牌",
            },
        ]
    }

    fn configure(&self, args: &[String]) -> Result<()> {
        let home = &self.0.home;
        match args.split_first() {
            Some((s, rest)) if s == "runner" => runner::configure(home, rest),
            Some((s, rest)) if s == "hub" || s == "master" => config::configure(home, rest),
            Some((flag, [])) if flag == "--show" => {
                config::configure(home, args)?;
                runner::configure(home, args)
            }
            None if ui::interactive() => {
                let role = inquire::Select::new(
                    "选择 FunFleet 角色",
                    vec!["Hub  网页管理端", "Runner  本机执行端"],
                )
                .prompt()?;
                if role.starts_with("Runner") {
                    runner::configure(home, args)
                } else {
                    config::configure(home, args)
                }
            }
            _ => config::configure(home, args),
        }
    }

    fn extra(&self, name: &str, args: &[String]) -> Result<()> {
        match name {
            "hub" | "master" => self.dispatch(false, args),
            "runner" => self.dispatch(true, args),
            "token" => config::token(&self.0.home, args),
            _ => bail!("未知 FunFleet 动作 {name}"),
        }
    }
}
