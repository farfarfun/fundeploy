//! HAPI 共用一份原生程序。Master 和 Runner 独立配置、启动和停止。
mod config;
mod supervisor;

use super::{config::ensure_private_dir, uninstall_env_var, Extra, Service};
use crate::common::{
    cmd, env,
    platform::{Arch, Platform},
    proc,
};
use crate::ui;
use anyhow::{ensure, Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const DEFAULT_VERSION: &str = "0.37.3";

pub(super) struct Hapi;

fn home() -> PathBuf {
    env::home().join(".farfarfun/hapi")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Master,
    Runner,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Master => "master",
            Self::Runner => "runner",
        }
    }
    fn choose() -> Result<Self> {
        ensure!(
            ui::interactive(),
            "请指定角色，例如 fundeploy service hapi runner start"
        );
        let choices = ["Master  网页管理端（Hub）", "Runner  本机执行端"];
        Ok(
            if inquire::Select::new("选择 HAPI 角色", choices.to_vec()).prompt()? == choices[0]
            {
                Self::Master
            } else {
                Self::Runner
            },
        )
    }
}

struct Instance {
    role: Role,
    base: PathBuf,
}

fn version(binary: &Path) -> Result<String> {
    let out = cmd::capture([binary, Path::new("--version")])?;
    Ok(out
        .split_whitespace()
        .last()
        .context("读不到 HAPI 版本")?
        .to_owned())
}

impl Hapi {
    // npm 只用于下载平台包。先校验原生程序，最后在同一文件系统中换入。
    fn deploy(&self, target: &str) -> Result<()> {
        ensure!(
            target == "latest"
                || (target.split('.').count() == 3
                    && target
                        .split('.')
                        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))),
            "请使用 x.y.z 版本号或 latest"
        );
        let npm = cmd::require("npm", "请先执行 fundeploy dev nodejs install")?;
        let platform = Platform::current()?;
        let cpu = match platform.arch {
            Arch::X86_64 => "x64",
            Arch::Aarch64 => "arm64",
        };
        let pkg = format!("@twsxtd/hapi-{}-{cpu}", platform.os.go());
        let base = home();
        ensure_private_dir(&base)?;
        let stage = tempfile::tempdir_in(&base)?;
        ui::step(format!("安装 HAPI {target}"));
        let result = std::process::Command::new(npm)
            .args([
                "install",
                "--ignore-scripts",
                "--no-fund",
                "--no-audit",
                "--no-save",
                "--prefix",
            ])
            .arg(stage.path())
            .arg(format!("{pkg}@{target}"))
            .env_remove("HAPI_MASTER_TOKEN")
            .env_remove("HAPI_RUNNER_TOKEN")
            .env_remove("HAPI_RUNNER_CODEX_KEY")
            .status()?;
        ensure!(result.success(), "HAPI 平台包安装失败");
        let new = stage.path().join("node_modules").join(pkg).join("bin/hapi");
        let actual = version(&new)?;
        ensure!(
            target == "latest" || actual == target,
            "HAPI 版本不符合预期"
        );
        let mut active = Vec::new();
        for role in [Role::Master, Role::Runner] {
            let instance = Instance::new(role);
            if let Some(pid) = instance.pid() {
                ensure!(
                    instance.unit().is_file() || instance.detached(pid),
                    "请先退出前台 {}",
                    role.name()
                );
                active.push(instance);
            }
        }
        fs::rename(new, base.join("hapi"))?;
        ui::ok(format!("HAPI {actual} 已安装"));
        for instance in active {
            instance.restart()?;
        }
        ui::hint("运行 fundeploy service hapi config 选择角色并配置。");
        Ok(())
    }
}

impl Service for Hapi {
    fn name(&self) -> &str {
        "hapi"
    }
    fn summary(&self) -> &str {
        "HAPI · Master 网页管理端 / Runner 本机执行端"
    }
    fn ports(&self) -> Vec<u16> {
        Instance::new(Role::Master)
            .master_config()
            .ok()
            .map(|c| vec![c.port])
            .unwrap_or_default()
    }
    fn install(&self, requested: Option<&str>) -> Result<()> {
        self.deploy(requested.unwrap_or(DEFAULT_VERSION))
    }
    fn upgrade(&self) -> Result<()> {
        self.deploy("latest")
    }
    fn rollback(&self, target: &str) -> Result<()> {
        self.deploy(target)
    }

    fn start(&self) -> Result<()> {
        Instance::new(Role::choose()?).start()
    }
    fn stop(&self) -> Result<()> {
        Instance::new(Role::choose()?).stop()
    }
    fn run(&self) -> Result<()> {
        Instance::new(Role::choose()?).run()
    }
    fn restart(&self) -> Result<()> {
        Instance::new(Role::choose()?).restart()
    }
    fn status(&self) -> Result<()> {
        let binary = home().join("hapi");
        if binary.is_file() {
            ui::info(format!("HAPI {}", version(&binary)?));
        } else {
            ui::info("fundeploy 尚未安装 HAPI");
        }
        for role in [Role::Master, Role::Runner] {
            Instance::new(role).status()?;
        }
        Ok(())
    }
    fn uninstall(&self) -> Result<()> {
        ui::confirm_destructive(
            "停止 Master 和 Runner 并卸载 HAPI？保留配置和会话数据。",
            &uninstall_env_var(self.name()),
        )?;
        for role in [Role::Runner, Role::Master] {
            Instance::new(role).stop()?;
        }
        let binary = home().join("hapi");
        if binary.try_exists()? {
            fs::remove_file(binary)?;
        }
        ui::ok("已卸载，保留配置、凭据和会话数据。");
        Ok(())
    }
    fn extras(&self) -> &'static [Extra] {
        &[
            Extra {
                name: "master",
                about: "管理网页端、端口、地址和访问令牌",
            },
            Extra {
                name: "runner",
                about: "管理执行端、项目目录和 Codex 网关",
            },
        ]
    }
    fn configure(&self, args: &[String]) -> Result<()> {
        let (role, rest) = match args.split_first() {
            Some((s, rest)) if s == "master" => (Role::Master, rest),
            Some((s, rest)) if s == "runner" => (Role::Runner, rest),
            Some((flag, [])) if flag == "--show" => {
                Instance::new(Role::Master).configure(args)?;
                return Instance::new(Role::Runner).configure(args);
            }
            None => (Role::choose()?, args),
            _ => {
                ui::info("fundeploy service hapi config [master|runner] [--show]，分角色参数见 master config --help 或 runner config --help");
                ensure!(
                    matches!(args, [arg] if arg=="-h" || arg=="--help"),
                    "请指定 master 或 runner"
                );
                return Ok(());
            }
        };
        Instance::new(role).configure(rest)
    }
    fn extra(&self, name: &str, args: &[String]) -> Result<()> {
        match name {
            "master" => Instance::new(Role::Master).dispatch(args),
            "runner" => Instance::new(Role::Runner).dispatch(args),
            _ => anyhow::bail!("未知动作 {name}"),
        }
    }
}

impl Instance {
    fn new(role: Role) -> Self {
        Self {
            role,
            base: home().join(role.name()),
        }
    }
    fn install_dir(&self) -> &Path {
        // 两个角色都固定在安装目录下的一级子目录中。
        self.base.parent().expect("HAPI 角色必须有安装目录")
    }
    fn binary(&self) -> PathBuf {
        self.install_dir().join("hapi")
    }
    fn pid(&self) -> Option<i32> {
        let file = self.base.join("process.pid");
        let pid = proc::read_pid_file(&file)?;
        (pid > 0
            && proc::is_alive(pid)
            && proc::managed_process(pid, &file, self.install_dir()) == Some(true))
        .then_some(pid)
    }
    fn dispatch(&self, args: &[String]) -> Result<()> {
        let mut actions = vec!["config", "start", "status", "restart", "stop", "run"];
        if self.role == Role::Master {
            actions.push("token");
        }
        let role = self.role.name();
        let (action, rest) = match args.split_first() {
            Some((action, rest)) => (action.as_str(), rest),
            None if ui::interactive() => (
                inquire::Select::new(&format!("HAPI {role}"), actions.clone()).prompt()?,
                args,
            ),
            _ => ("--help", args),
        };
        if action == "config" {
            return self.configure(rest);
        }
        ensure!(rest.is_empty(), "{role} {action} 不接受额外参数");
        match action {
            "start" => self.start(),
            "stop" => self.stop(),
            "restart" => self.restart(),
            "run" => self.run(),
            "status" => self.status(),
            "token" if self.role == Role::Master => self.show_token(),
            "--help" | "-h" => {
                ui::info(format!(
                    "fundeploy service hapi {role} [{}]",
                    actions.join("|")
                ));
                Ok(())
            }
            _ => anyhow::bail!(
                "未知 {role} 动作 {action}，可用动作：{}",
                actions.join("、")
            ),
        }
    }
    fn configure(&self, args: &[String]) -> Result<()> {
        match self.role {
            Role::Master => self.configure_master(args),
            Role::Runner => self.configure_runner(args),
        }
    }
    fn prepare(&self) -> Result<PathBuf> {
        ensure!(
            self.binary().is_file(),
            "请先执行 fundeploy service hapi install"
        );
        match self.role {
            Role::Master => self.prepare_master(),
            Role::Runner => self.prepare_runner(),
        }
    }
    fn run(&self) -> Result<()> {
        ensure!(self.pid().is_none() && !self.enabled()?, "请先停止后台服务");
        cmd::run([self.prepare()?])
    }
    fn start(&self) -> Result<()> {
        if let Some(pid) = self.pid() {
            ui::info(format!("已在运行，PID {pid}。更新配置请执行 restart。"));
            return Ok(());
        }
        self.launch(&self.prepare()?)
    }
    fn launch(&self, script: &Path) -> Result<()> {
        self.enable(script)?;
        let role = self.role.name();
        let spinner = ui::Spinner::new(format!("等待 HAPI {role} 启动"));
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(250));
            if let Some(pid) = self.pid() {
                if self.ready(pid)? {
                    spinner.done(format!("HAPI {role} 已启动，PID {pid}"));
                    if self.role == Role::Runner {
                        ui::hint("请在 Hub 网页确认机器在线，用新会话核对目录和模型回复。");
                    }
                    return Ok(());
                }
            }
        }
        spinner.give_up();
        anyhow::bail!("15 秒内未确认 {role} 就绪。{}", self.log_hint())
    }
    fn stop(&self) -> Result<()> {
        self.disable()?;
        for _ in 0..40 {
            if self.pid().is_none() {
                ui::ok(format!("HAPI {} 已停止", self.role.name()));
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        anyhow::bail!("服务仍在运行，请检查前台会话")
    }
    fn restart(&self) -> Result<()> {
        let script = self.prepare()?;
        self.stop()?;
        self.launch(&script)
    }
    fn status(&self) -> Result<()> {
        let role = self.role.name();
        ui::heading(format!("HAPI {role}"));
        if let Some(pid) = self.pid() {
            ui::info(format!("运行中，PID {pid}"));
            if self.detached(pid) {
                ui::hint("由 fundeploy 后台运行，未设置开机自启。");
            }
        } else {
            ui::info("未检测到本机进程");
        }
        if !self.base.join("profile.json").try_exists()? {
            ui::hint(format!("执行 fundeploy service hapi {role} config 配置"));
        } else if self.role == Role::Master {
            let m = self.master_config()?;
            ui::info(format!("监听 127.0.0.1:{}，网页地址 {}", m.port, m.url));
        } else {
            let p = self.profile()?;
            ui::kv("Hub", Some(&p.hub));
            ui::kv("机器名", Some(&p.name));
            ui::kv("项目根目录", p.root.to_str());
            ui::kv(
                "Codex",
                Some(p.gateway.as_deref().unwrap_or("沿用本机 CLI")),
            );
            if !p.model.is_empty() {
                ui::kv("默认模型", Some(&p.model));
            }
        }
        ui::hint(self.log_hint());
        Ok(())
    }
}
