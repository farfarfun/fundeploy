//! Linux 用户级和系统级 systemd。自启沿用服务自己的配置、启动检查、PID 和日志。
use super::daemon::{Daemon, DaemonSpec};
use crate::common::{cmd, env};
use crate::ui;
use anyhow::{bail, ensure, Context, Result};
use std::fs;
use std::io::{Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    User,
    System,
}

impl Scope {
    fn flag(self) -> &'static str {
        match self {
            Self::User => "--user",
            Self::System => "--system",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::User => "用户级",
            Self::System => "系统级",
        }
    }

    fn path(self, name: &str) -> Result<PathBuf> {
        let file = format!("fundeploy-{name}.service");
        if self == Self::System {
            return Ok(Path::new("/etc/systemd/system").join(file));
        }
        let root = env::opt("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| env::home().join(".config"));
        ensure!(root.is_absolute(), "systemd 配置目录必须是绝对路径");
        Ok(root.join("systemd/user").join(file))
    }

    fn systemctl(self, args: &[&str], vars: &[cmd::EnvEdit]) -> Result<()> {
        if self == Self::System {
            let status = admin("systemctl")?.arg(self.flag()).args(args).status()?;
            ensure!(
                status.success(),
                "系统级 systemctl {} 失败，请检查服务状态和管理权限",
                args.join(" ")
            );
            return Ok(());
        }
        let mut argv = vec!["systemctl", self.flag()];
        argv.extend_from_slice(args);
        cmd::run_with(argv, vars)
    }
}

fn registered(name: &str) -> Result<Option<Scope>> {
    let mut found = None;
    for scope in [Scope::User, Scope::System] {
        let path = scope.path(name)?;
        if path.is_symlink() || path.try_exists()? {
            ensure!(
                found.is_none(),
                "{name} 同时存在用户级和系统级单元，已保留，请先核对这两份配置"
            );
            found = Some(scope);
        }
    }
    Ok(found)
}

fn systemd_path(path: &Path) -> Result<String> {
    let raw = path.to_str().context("systemd 路径需要 UTF-8")?;
    ensure!(
        path.is_absolute() && !raw.chars().any(char::is_control),
        "systemd 需要不含控制字符的绝对路径"
    );
    Ok(raw.replace('%', "%%"))
}

fn unit_text(spec: &DaemonSpec, exe: &Path, scope: Scope) -> Result<String> {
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
    let (wants, user, target) = match scope {
        Scope::User => ("", String::new(), "default.target"),
        Scope::System => (
            "Wants=network-online.target\n",
            format!("User={}\n", uid()),
            "multi-user.target",
        ),
    };
    // Type=forking 让现有 start 完成配置检查和就绪检查，再由 systemd 监视实际进程。
    Ok(format!(
        r#"[Unit]
Description=fundeploy {name}
{wants}After=network-online.target{after}

[Service]
{user}Type=forking
Environment="{home_var}_SERVICE_HOME={home}"
Environment=FUNDEPLOY_SYSTEMD_START={name}
ExecStart="{exe}" service {name} start
PIDFile={pid}
Restart=on-failure
RestartSec=10
TimeoutStartSec=90
UMask=0077

[Install]
WantedBy={target}
"#
    ))
}

fn check_file(path: &Path, expected: &str, scope: Scope) -> Result<bool> {
    ensure!(!path.is_symlink(), "已保留符号链接 {}", path.display());
    if !path.try_exists()? {
        return Ok(false);
    }
    let meta = fs::symlink_metadata(path)?;
    if scope == Scope::System {
        ensure!(
            meta.uid() == 0 && meta.mode() & 0o022 == 0,
            "{} 的属主或权限不安全，已保留",
            path.display()
        );
    }
    ensure!(
        meta.is_file() && fs::read_to_string(path)? == expected,
        "{} 与本次配置不符，已保留。请检查自定义服务目录、fundeploy 路径和手工修改",
        path.display()
    );
    Ok(true)
}

// 只提权写入固定的系统单元。内容经标准输入传递，临时文件归 root 所有，硬链接拒绝覆盖。
fn write_unit(scope: Scope, path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().context("无效的 systemd 配置目录")?;
    if scope == Scope::User {
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(text.as_bytes())?;
        file.persist_noclobber(path)?;
        return Ok(());
    }

    let mut input = tempfile::tempfile()?;
    input.write_all(text.as_bytes())?;
    input.rewind()?;
    let status = admin("/bin/sh")?
        .args([
            "-ec",
            r#"
PATH=/usr/bin:/bin
tmp=$(mktemp "$1.XXXXXXXX")
trap 'unlink "$tmp"' EXIT
cat > "$tmp"
chmod 0644 "$tmp"
ln -T "$tmp" "$1"
"#,
            "fundeploy",
        ])
        .arg(path)
        .stdin(input)
        .status()?;
    ensure!(
        status.success(),
        "创建系统单元 {} 失败，请检查 sudo 权限或同名文件",
        path.display()
    );
    Ok(())
}

fn admin(program: &str) -> Result<Command> {
    if uid() == 0 {
        return Ok(Command::new(program));
    }
    let mut cmd = Command::new(cmd::require("sudo", "管理系统级服务需要 sudo 权限")?);
    cmd.args(["--", program]);
    Ok(cmd)
}

fn remove_unit(scope: Scope, path: &Path) -> Result<()> {
    if scope == Scope::System {
        let status = admin("unlink")?.arg(path).status()?;
        ensure!(
            status.success(),
            "移除系统单元 {} 失败，请检查 sudo 权限",
            path.display()
        );
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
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
    scope: Scope,
    path: PathBuf,
    name: String,
    definition: String,
    vars: Vec<cmd::EnvEdit>,
    pub enabled: bool,
    pub active: bool,
}

impl Unit {
    fn load(spec: &DaemonSpec, scope: Scope, vars: Vec<cmd::EnvEdit>) -> Result<Self> {
        let mut unit = Self {
            scope,
            path: scope.path(&spec.name)?,
            name: format!("fundeploy-{}.service", spec.name),
            definition: unit_text(spec, &std::env::current_exe()?, scope)?,
            vars,
            enabled: false,
            active: false,
        };
        unit.refresh()?;
        Ok(unit)
    }

    fn refresh(&mut self) -> Result<()> {
        ensure!(
            check_file(&self.path, &self.definition, self.scope)?,
            "单元文件已变动，请重试"
        );
        let text = properties(self.scope.flag(), &self.name, &self.vars)?;
        ensure!(
            Path::new(property(&text, "FragmentPath=")) == self.path
                && matches!(property(&text, "UnitFileState="), "enabled" | "disabled")
                && property(&text, "DropInPaths=").is_empty(),
            "systemd 实际加载的单元与 {} 不符，已中止",
            self.path.display()
        );
        self.enabled = property(&text, "UnitFileState=") == "enabled";
        self.active = active(&text);
        Ok(())
    }

    pub fn control(&self, action: &str) -> Result<()> {
        self.scope.systemctl(&[action, &self.name], &self.vars)
    }

    fn set_enabled(&mut self, enabled: bool) -> Result<()> {
        if self.enabled != enabled {
            let action = if enabled { "enable" } else { "disable" };
            self.control(action)?;
            self.refresh()?;
            ensure!(
                self.enabled == enabled,
                "未能确认 {} 的 {action} 操作生效",
                self.name
            );
        }
        Ok(())
    }

    pub fn disable(mut self, now: bool) -> Result<()> {
        self.set_enabled(false)?;
        if self.active {
            if !now {
                return Ok(());
            }
            self.control("stop")?;
            self.refresh()?;
        }
        ensure!(
            !self.active && !self.enabled,
            "{} 仍在运行或已启用，已保留单元",
            self.name
        );
        remove_unit(self.scope, &self.path)?;
        self.scope.systemctl(&["daemon-reload"], &self.vars)
    }
}

pub(super) fn current(spec: &DaemonSpec) -> Result<Option<Unit>> {
    if !supported(&spec.name) {
        return Ok(None);
    }
    let Some(scope) = registered(&spec.name)? else {
        return Ok(None);
    };
    let vars = match scope {
        Scope::User => user_manager()?.context("用户级 systemd 不可用，无法安全管理原服务")?,
        Scope::System => vec![],
    };
    Unit::load(spec, scope, vars).map(Some)
}

pub(super) fn status(spec: &DaemonSpec) -> Result<&'static str> {
    match current(spec)? {
        Some(unit) if unit.enabled && unit.scope == Scope::System => Ok("已启用（系统级 systemd）"),
        Some(unit) if unit.enabled && lingering()? => Ok("已启用（用户级 systemd）"),
        Some(unit) if unit.enabled => Ok("仅登录时启动，需开启 linger"),
        Some(unit) if unit.active && unit.scope == Scope::System => Ok("未启用（系统级仍在运行）"),
        Some(unit) if unit.active => Ok("未启用（用户级仍在运行）"),
        _ => Ok("未启用"),
    }
}

pub(super) fn set(
    service: &impl Daemon,
    enable: bool,
    now: bool,
    requested: Option<Scope>,
) -> Result<()> {
    let spec = service.spec();
    let name = &spec.name;
    ensure!(
        supported(name),
        "当前仅支持 Linux 上的 new-api、frpc、frps 开机自启"
    );
    spec.validate()?;
    let existing = registered(name)?;
    if let (Some(old), Some(new)) = (existing, requested) {
        ensure!(
            old == new,
            "{name} 已注册{}自启。切换前请先执行 fundeploy service {name} disable {} --now",
            old.label(),
            old.flag()
        );
    }
    let scope = requested.or(existing).unwrap_or(Scope::User);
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
    let path = scope.path(name)?;
    let text = unit_text(spec, &std::env::current_exe()?, scope)?;
    let exists = check_file(&path, &text, scope)?;
    let original = format!("{name}.service");
    let unit_name = format!("fundeploy-{name}.service");
    check_conflict("--system", &original, &[])?;
    let vars = match scope {
        Scope::User => {
            check_conflict("--system", &unit_name, &[])?;
            boot_manager(&original)?
        }
        Scope::System => {
            if let Some(user_vars) = user_manager()? {
                check_conflict("--user", &original, &user_vars)?;
                check_conflict("--user", &unit_name, &user_vars)?;
            } else {
                // 无登录会话时也要保留手工注册的登录自启项。
                let wants = Scope::User
                    .path(name)?
                    .with_file_name("default.target.wants");
                for dir in [
                    wants,
                    PathBuf::from("/etc/systemd/user/default.target.wants"),
                ] {
                    for file in [&original, &unit_name] {
                        let link = dir.join(file);
                        ensure!(
                            !link.is_symlink() && !link.try_exists()?,
                            "已有用户级自启项 {}，请先核对并停用原服务",
                            link.display()
                        );
                    }
                }
            }
            vec![]
        }
    };
    if !exists {
        let info = properties(scope.flag(), &unit_name, &vars)?;
        ensure!(
            !active(&info)
                && property(&info, "FragmentPath=").is_empty()
                && property(&info, "DropInPaths=").is_empty()
                && property(&info, "UnitFileState=").is_empty(),
            "已有同名单元 {unit_name}，已保留"
        );
        write_unit(scope, &path, &text)?;
    }
    let mut attempted = false;
    let result = (|| -> Result<()> {
        scope.systemctl(&["daemon-reload"], &vars)?;
        let mut unit = Unit::load(spec, scope, vars.clone())?;
        attempted = !unit.enabled;
        unit.set_enabled(true)
    })();
    if result.is_err() && !exists && check_file(&path, &text, scope)? {
        if attempted {
            Unit::load(spec, scope, vars.clone())?.set_enabled(false)?;
        }
        remove_unit(scope, &path)?;
        let _ = scope.systemctl(&["daemon-reload"], &vars);
    }
    result?;
    ui::ok(format!(
        "{name} 已启用开机自启（{}），单元文件 {}",
        scope.label(),
        path.display()
    ));
    if now {
        service.start().with_context(|| {
            format!(
                "已启用开机自启，但 {name} 本次启动失败。请检查 journalctl {} -u {unit_name}",
                scope.flag()
            )
        })?;
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::common::env::test_env::EnvGuard;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn 自启沿用原用户单元格式且系统级使用安装账号() {
        let dir = tempfile::tempdir().unwrap();
        let _guard = EnvGuard::set(&[("FRPC_SERVICE_HOME", dir.path().to_str())]);
        let service = crate::service::frp::client();
        let exe = Path::new("/opt/test 100%/fundeploy");
        let user = unit_text(service.spec(), exe, Scope::User).unwrap();
        let system = unit_text(service.spec(), exe, Scope::System).unwrap();
        assert_eq!(
            Scope::System.path("frpc").unwrap(),
            Path::new("/etc/systemd/system/fundeploy-frpc.service")
        );
        assert!(!user.contains("User="));
        assert!(user.ends_with("WantedBy=default.target\n"));
        assert!(system.contains(&format!("\nUser={}\n", uid())));
        assert!(system.contains(
            "Wants=network-online.target\nAfter=network-online.target fundeploy-frps.service"
        ));
        assert!(system.ends_with("WantedBy=multi-user.target\n"));
        for text in [user, system] {
            assert!(text.contains(r#"ExecStart="/opt/test 100%%/fundeploy" service frpc start"#));
            assert!(text.contains(&format!("FRPC_SERVICE_HOME={}", dir.path().display())));
            assert!(text.contains("PIDFile=") && !text.contains("FRP_TOKEN"));
        }
    }

    #[test]
    fn 系统单元原子写入并保留同名文件() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let sudo = root.join("sudo");
        fs::write(
            &sudo,
            "#!/bin/sh\n[ \"$1\" = -- ] || exit 1\nshift\nexec \"$@\"\n",
        )
        .unwrap();
        fs::set_permissions(&sudo, fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.join("fundeploy-new-api.service");
        let search = format!("{}:/usr/bin:/bin", root.display());
        let _guard = EnvGuard::set(&[("PATH", Some(&search))]);
        let text = "[Service]\nUser=1000\nEnvironment=\"NAME=$HOME 100%%\"\n";
        write_unit(Scope::System, &path, text).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o644);
        assert!(write_unit(Scope::System, &path, "replacement").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(check_file(&path, text, Scope::System).is_err());
    }
}
