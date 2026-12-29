//! Linux 用户级 systemd。自启沿用服务自己的配置、启动检查、PID 和日志。
use super::daemon::{Daemon, DaemonSpec};
use crate::common::{cmd, env};
use crate::ui;
use anyhow::{bail, ensure, Context, Result};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) fn supported(name: &str) -> bool {
    cfg!(target_os = "linux") && matches!(name, "new-api" | "frpc" | "frps")
}

// SSH、su 等会话有时只缺 XDG_RUNTIME_DIR。仅给 systemctl 补本用户的目录，
// 不覆盖显式指定的总线，不改调用者的 shell 环境。
pub(super) fn user_manager() -> Result<Option<Vec<cmd::EnvEdit>>> {
    if !cmd::has("systemctl") {
        return Ok(None);
    }
    let mut vars = vec![("LC_ALL".to_owned(), Some("C".to_owned()))];
    if env::opt("XDG_RUNTIME_DIR").is_none() && env::opt("DBUS_SESSION_BUS_ADDRESS").is_none() {
        use std::os::unix::fs::MetadataExt;
        let dir = format!("/run/user/{}", uid());
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && m.uid() == uid()) {
            vars.push(("XDG_RUNTIME_DIR".to_owned(), Some(dir)));
        }
    }
    let out = cmd::try_run_timeout_with(
        ["systemctl", "--user", "show", "--property=Version"],
        &vars,
        Duration::from_secs(5),
    )?
    .context("检查用户级 systemd 超时，请先确认服务状态")?;
    if out.success() {
        return Ok(Some(vars));
    }
    let err = out.stderr.trim();
    if (err.contains("Failed to connect to") && err.contains("bus"))
        || err.contains("System has not been booted with systemd")
        || err.contains("No medium found")
    {
        return Ok(None);
    }
    anyhow::bail!("检查用户级 systemd 失败：{err}")
}

fn uid() -> libc::uid_t {
    // SAFETY: geteuid 不接受参数。
    unsafe { libc::geteuid() }
}

fn lingering() -> Result<bool> {
    let out = cmd::try_run_timeout(
        [
            "loginctl",
            "show-user",
            &uid().to_string(),
            "--property=Linger",
            "--value",
        ],
        Duration::from_secs(5),
    )?
    .context("查询用户的 linger 状态超时")?;
    match (out.success(), out.stdout.trim()) {
        (true, "yes") => Ok(true),
        (true, "no") => Ok(false),
        _ => bail!("无法确认当前账号的 linger 状态：{}", out.stderr.trim()),
    }
}

fn boot_manager(original: &str) -> Result<Vec<cmd::EnvEdit>> {
    cmd::require("loginctl", "无人登录时开机自启需要 systemd-logind")?;
    let manager = user_manager()?;
    if let Some(vars) = &manager {
        check_conflict("--user", original, vars)?;
    }
    // 从未登录过的账号还没有 logind 记录，show-user 也会失败。
    if !matches!(lingering(), Ok(true)) {
        let uid = uid().to_string();
        ui::step("为当前账号开启 linger，让用户服务在无人登录时也能随系统启动");
        cmd::run(["loginctl", "enable-linger", &uid])
            .with_context(|| format!("请先执行 sudo loginctl enable-linger {uid}，然后重试"))?;
        ensure!(lingering()?, "无法确认该账号已启用 linger，未注册自启");
    }
    if let Some(vars) = manager {
        return Ok(vars);
    }
    // 新开启 linger 时，用户管理器可能还在创建总线。
    for _ in 0..20 {
        if let Some(vars) = user_manager()? {
            check_conflict("--user", original, &vars)?;
            return Ok(vars);
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    bail!("用户级 systemd 不可用，请确认 systemctl --user 可连接后重试")
}

fn unit_path(name: &str) -> Result<PathBuf> {
    let root = env::opt("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| env::home().join(".config"));
    ensure!(root.is_absolute(), "systemd 配置目录必须是绝对路径");
    Ok(root
        .join("systemd/user")
        .join(format!("fundeploy-{name}.service")))
}

fn systemd_path(path: &Path) -> Result<String> {
    let raw = path.to_str().context("systemd 路径需要 UTF-8")?;
    ensure!(
        path.is_absolute() && !raw.chars().any(char::is_control),
        "systemd 需要不含控制字符的绝对路径"
    );
    Ok(raw.replace('%', "%%"))
}

fn unit_text(spec: &DaemonSpec, exe: &Path) -> Result<String> {
    let quote = |s: String| s.replace('\\', "\\\\").replace('"', "\\\"");
    let name = &spec.name;
    let home_var = name.to_ascii_uppercase().replace('-', "_");
    let home = quote(systemd_path(&spec.home)?);
    let exe = quote(systemd_path(exe)?);
    let pid = systemd_path(&spec.pid_file(&spec.procs[0]))?;
    let after = if name == "frpc" {
        " fundeploy-frps.service"
    } else {
        ""
    };
    // Type=forking 让现有 start 完成配置检查和就绪检查，再由 systemd 监视实际进程。
    Ok(format!(
        r#"[Unit]
Description=fundeploy {name}
After=network-online.target{after}

[Service]
Type=forking
Environment="{home_var}_SERVICE_HOME={home}"
Environment=FUNDEPLOY_SYSTEMD_START={name}
ExecStart="{exe}" service {name} start
PIDFile={pid}
Restart=on-failure
RestartSec=10
TimeoutStartSec=90
UMask=0077

[Install]
WantedBy=default.target
"#
    ))
}

fn check_file(path: &Path, expected: &str) -> Result<bool> {
    ensure!(!path.is_symlink(), "已保留符号链接 {}", path.display());
    if !path.try_exists()? {
        return Ok(false);
    }
    ensure!(
        path.is_file() && fs::read_to_string(path)? == expected,
        "{} 与本次配置不符，已保留。请检查自定义服务目录、fundeploy 路径和手工修改",
        path.display()
    );
    Ok(true)
}

fn properties(scope: &str, name: &str, vars: &[cmd::EnvEdit]) -> Result<String> {
    let out = cmd::try_run_timeout_with(
        [
            "systemctl",
            scope,
            "show",
            "--property=ActiveState,UnitFileState,FragmentPath,DropInPaths",
            name,
        ],
        vars,
        Duration::from_secs(5),
    )?
    .context("查询 systemd 服务超时")?;
    ensure!(
        out.success() && !property(&out.stdout, "ActiveState=").is_empty(),
        "查询 {scope} {name} 失败：{}",
        out.stderr.trim()
    );
    Ok(out.stdout)
}

fn property<'a>(text: &'a str, name: &str) -> &'a str {
    text.lines()
        .find_map(|s| s.strip_prefix(name))
        .unwrap_or_default()
}

fn active(text: &str) -> bool {
    !matches!(property(text, "ActiveState="), "inactive" | "failed")
}

fn check_conflict(scope: &str, name: &str, vars: &[cmd::EnvEdit]) -> Result<()> {
    let text = properties(scope, name, vars)?;
    ensure!(
        !active(&text) && !property(&text, "UnitFileState=").starts_with("enabled"),
        "已有 {scope} {name} 正在运行或已设自启。请先核对并停用原服务，避免重复启动"
    );
    Ok(())
}

pub(super) struct Unit {
    path: PathBuf,
    name: String,
    vars: Vec<cmd::EnvEdit>,
    pub enabled: bool,
    pub active: bool,
}

impl Unit {
    fn load(path: PathBuf, vars: Vec<cmd::EnvEdit>) -> Result<Self> {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("无效的 systemd 单元名")?;
        let text = properties("--user", name, &vars)?;
        ensure!(
            Path::new(property(&text, "FragmentPath=")) == path
                && matches!(property(&text, "UnitFileState="), "enabled" | "disabled")
                && property(&text, "DropInPaths=").is_empty(),
            "systemd 实际加载的单元与 {} 不符，已中止",
            path.display()
        );
        Ok(Self {
            name: name.to_owned(),
            path,
            vars,
            enabled: property(&text, "UnitFileState=") == "enabled",
            active: active(&text),
        })
    }

    pub fn control(&self, action: &str) -> Result<()> {
        cmd::run_with(["systemctl", "--user", action, &self.name], &self.vars)
    }

    fn set_enabled(&self, enabled: bool) -> Result<()> {
        if self.enabled != enabled {
            let action = if enabled { "enable" } else { "disable" };
            self.control(action)?;
            ensure!(
                Self::load(self.path.clone(), self.vars.clone())?.enabled == enabled,
                "未能确认 {} 的 {action} 操作生效",
                self.name
            );
        }
        Ok(())
    }

    pub fn disable(self, now: bool) -> Result<()> {
        self.set_enabled(false)?;
        if self.active {
            if !now {
                return Ok(());
            }
            self.control("stop")?;
        }
        fs::remove_file(self.path)?;
        cmd::run_with(["systemctl", "--user", "daemon-reload"], &self.vars)
    }
}

pub(super) fn current(spec: &DaemonSpec) -> Result<Option<Unit>> {
    if !supported(&spec.name) {
        return Ok(None);
    }
    let path = unit_path(&spec.name)?;
    if !path.is_symlink() && !path.try_exists()? {
        return Ok(None);
    }
    check_file(&path, &unit_text(spec, &std::env::current_exe()?)?)?;
    let vars = user_manager()?.context("用户级 systemd 不可用，无法安全管理原服务")?;
    Unit::load(path, vars).map(Some)
}

pub(super) fn status(spec: &DaemonSpec) -> Result<&'static str> {
    match current(spec)? {
        Some(unit) if unit.enabled && lingering()? => Ok("已启用（systemd）"),
        Some(unit) if unit.enabled => Ok("仅登录时启动，需开启 linger"),
        _ => Ok("未启用"),
    }
}

pub(super) fn set(service: &impl Daemon, enable: bool, now: bool) -> Result<()> {
    let spec = service.spec();
    let name = &spec.name;
    ensure!(
        supported(name),
        "当前仅支持 Linux 上的 new-api、frpc、frps 开机自启"
    );
    spec.validate()?;
    if !enable {
        if let Some(unit) = current(spec)? {
            unit.disable(now)?;
        }
        if now {
            let p = &spec.procs[0];
            if service.managed_pid(p).is_some() {
                service.stop_managed(p)?;
            }
        }
        ui::ok(format!("{name} 已关闭开机自启"));
        return Ok(());
    }
    service.require_installed()?;
    service.ensure_config()?;
    if name == "new-api" {
        use super::registry::daemon::{new_api_saved_port, NEW_API_DEFAULT_PORT};
        let port = spec.procs[0].port;
        let saved = new_api_saved_port(&spec.data_dir()).unwrap_or(NEW_API_DEFAULT_PORT);
        ensure!(port == saved,
            "当前端口 {port} 仅在此会话生效，开机时会使用 {saved}。请先执行 fundeploy service new-api config --set PORT={port}");
    }
    cmd::require("systemctl", "开机自启需要 Linux systemd")?;
    let path = unit_path(name)?;
    let text = unit_text(spec, &std::env::current_exe()?)?;
    let exists = check_file(&path, &text)?;
    let original = format!("{name}.service");
    let unit_name = format!("fundeploy-{name}.service");
    check_conflict("--system", &original, &[])?;
    check_conflict("--system", &unit_name, &[])?;
    let vars = boot_manager(&original)?;
    if !exists {
        let info = properties("--user", &unit_name, &vars)?;
        ensure!(
            !active(&info)
                && property(&info, "FragmentPath=").is_empty()
                && property(&info, "DropInPaths=").is_empty()
                && property(&info, "UnitFileState=").is_empty(),
            "已有同名单元 {unit_name}，已保留"
        );
        let dir = path.parent().context("无效的 systemd 配置目录")?;
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(text.as_bytes())?;
        file.persist_noclobber(&path)?;
    }
    let mut attempted = false;
    let result = (|| -> Result<()> {
        cmd::run_with(["systemctl", "--user", "daemon-reload"], &vars)?;
        let unit = Unit::load(path.clone(), vars.clone())?;
        attempted = !unit.enabled;
        unit.set_enabled(true)
    })();
    if result.is_err() && !exists && check_file(&path, &text)? {
        if attempted {
            Unit::load(path.clone(), vars.clone())?.set_enabled(false)?;
        }
        fs::remove_file(&path)?;
        let _ = cmd::try_run_with(["systemctl", "--user", "daemon-reload"], &vars);
    }
    result?;
    ui::ok(format!(
        "{name} 已启用开机自启，单元文件 {}",
        path.display()
    ));
    if now {
        service.start().with_context(|| {
            format!(
                "已启用开机自启，但 {name} 本次启动失败。请检查 journalctl --user -u {unit_name}"
            )
        })?;
    }
    Ok(())
}
