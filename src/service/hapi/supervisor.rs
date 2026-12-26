//! 只操作 fundeploy 专属的用户服务，保留手工部署的 Hub 和 Runner。
use super::{Instance, Role};
use crate::common::{cmd, env, fs, proc};
use crate::ui;
use anyhow::{ensure, Context, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn systemd(role: Role) -> String {
    let kill = if role == Role::Master {
        "control-group"
    } else {
        "process"
    };
    let role = role.name();
    format!(
        "[Unit]
Description=fundeploy HAPI {role}
[Service]
ExecStart=%h/.farfarfun/hapi/{role}/run.sh
Restart=always
RestartSec=10
KillMode={kill}
UMask=0077
[Install]
WantedBy=default.target
"
    )
}

// SSH、su 等会话有时只缺 XDG_RUNTIME_DIR。仅给 systemctl 补本用户的目录，
// 不覆盖显式指定的总线，不改调用者的 shell 环境。
fn user_manager() -> Result<Option<Vec<cmd::EnvEdit>>> {
    if !cmd::has("systemctl") {
        return Ok(None);
    }
    let mut vars = vec![("LC_ALL".to_owned(), Some("C".to_owned()))];
    if env::opt("XDG_RUNTIME_DIR").is_none() && env::opt("DBUS_SESSION_BUS_ADDRESS").is_none() {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid 不接受参数，也不访问调用方的内存。
        let uid = unsafe { libc::geteuid() };
        let dir = format!("/run/user/{uid}");
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && m.uid() == uid) {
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

fn xml(path: &Path) -> String {
    path.to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn domain() -> Result<String> {
    Ok(format!("gui/{}", cmd::capture(["id", "-u"])?))
}

impl Instance {
    fn label(&self) -> String {
        format!("org.farfarfun.fundeploy.hapi-{}", self.role.name())
    }
    fn service(&self) -> String {
        format!("fundeploy-hapi-{}.service", self.role.name())
    }
    pub(super) fn ready(&self, pid: i32) -> Result<bool> {
        if self.role == Role::Master {
            let port = self.master_config()?.port;
            return Ok(ureq::get(&format!("http://127.0.0.1:{port}/health"))
                .timeout(std::time::Duration::from_millis(400))
                .call()
                .ok()
                .and_then(|r| r.into_json::<serde_json::Value>().ok())
                .is_some_and(|v| v["status"] == "ok" && v["hubId"].is_string()));
        }
        let state = self.base.join("state/runner.state.json");
        let info = std::fs::read(state)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
        Ok(info.is_some_and(|v| v["pid"] == pid && v["startedWithMachineId"].is_string()))
    }

    pub(super) fn unit(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            env::home().join(format!("Library/LaunchAgents/{}.plist", self.label()))
        } else {
            env::home()
                .join(".config/systemd/user")
                .join(self.service())
        }
    }

    pub(super) fn log_hint(&self) -> String {
        if cfg!(target_os = "macos") || self.detached_file().is_file() {
            format!("日志：{}", self.base.join("service.log").display())
        } else {
            format!("日志：journalctl --user -u {} -n 50", self.service())
        }
    }

    fn plist(&self, script: &Path) -> String {
        let label = self.label();
        let path = xml(script);
        let log = xml(&self.base.join("service.log"));
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array><string>{path}</string></array>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/>
<key>ThrottleInterval</key><integer>10</integer><key>Umask</key><integer>63</integer>
<key>StandardOutPath</key><string>{log}</string>
<key>StandardErrorPath</key><string>{log}</string>
</dict></plist>
"#
        )
    }

    fn detached_file(&self) -> PathBuf {
        self.base.join("detached.pid")
    }

    pub(super) fn detached(&self, pid: i32) -> bool {
        proc::read_pid_file(&self.detached_file()) == Some(pid)
    }

    // 0.3.43 在 daemon-reload 之前就创建了 unit。只清理由本工具生成、
    // 未启用且无进程的残留文件，避免同一个角色同时被两个管理器拉起。
    fn clear_inactive_unit(&self) -> Result<()> {
        let unit = self.unit();
        let link = unit
            .with_file_name("default.target.wants")
            .join(self.service());
        ensure!(
            !link.is_symlink() && !link.try_exists()? && self.pid().is_none(),
            "用户级 systemd 不可用，此服务可能仍受 systemd 管理。请以原账号重新登录后再操作"
        );
        if unit.try_exists()? {
            ensure!(
                !unit.is_symlink() && std::fs::read_to_string(&unit)? == systemd(self.role),
                "无法确认 {} 的归属，保留原文件",
                unit.display()
            );
            std::fs::remove_file(unit)?;
        }
        Ok(())
    }

    fn spawn_background(&self, script: &Path) -> Result<i32> {
        let log = self.base.join("service.log");
        let file = self.base.join("process.pid");
        let env = [(
            "FUNDEPLOY_SERVICE_PID_FILE".into(),
            Some(file.display().to_string()),
        )];
        let pid = proc::spawn_detached(&[script.display().to_string()], &self.base, &env, &log)?;
        if let Err(err) = proc::write_pid_file(&self.detached_file(), pid) {
            proc::term(pid);
            return Err(err);
        }
        Ok(pid)
    }

    fn start_detached(&self, script: &Path) -> Result<()> {
        self.clear_inactive_unit()?;
        self.spawn_background(script)?;
        ui::warn("用户级 systemd 不可用，改由 fundeploy 后台启动。没有开机自启或崩溃自动重启。");
        ui::hint(self.log_hint());
        Ok(())
    }

    fn stop_detached(&self, pid: i32) -> Result<()> {
        // Master 和 Runner 共用同一可执行文件，不能只凭路径或陈旧的 PID 停进程。
        let file = self.base.join("process.pid");
        let target = proc::StopTarget::snapshot(pid).context("无法确认后台进程")?;
        ensure!(
            proc::protected(pid).is_none() && self.pid() == Some(pid) && self.detached(pid),
            "后台进程归属已变化，已取消停止操作"
        );
        #[cfg(target_os = "linux")]
        {
            // 两份 PID 文件同时过期时，新进程也可能是同目录下的另一个角色。
            let marker = format!("FUNDEPLOY_SERVICE_PID_FILE={}", file.display());
            let environ = std::fs::read(format!("/proc/{pid}/environ"))
                .context("无法检查 HAPI 后台进程标记")?;
            ensure!(
                environ.split(|&b| b == 0).any(|v| v == marker.as_bytes()),
                "后台进程标记不匹配，已取消停止操作"
            );
        }
        target.recheck(pid)?;
        proc::stop_pid(pid, Duration::from_secs(10), self.role == Role::Master)?;
        ensure!(!proc::is_alive(pid), "后台进程仍在运行");
        for path in [file, self.detached_file()] {
            if proc::read_pid_file(&path) == Some(pid) {
                std::fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    pub(super) fn enabled(&self) -> Result<bool> {
        if !self.unit().try_exists()? {
            return Ok(false);
        }
        if cfg!(target_os = "macos") {
            Ok(cmd::try_run([
                "launchctl",
                "print",
                &format!("{}/{}", domain()?, self.label()),
            ])?
            .success())
        } else {
            let Some(vars) = user_manager()? else {
                self.clear_inactive_unit()?;
                return Ok(false);
            };
            Ok(
                cmd::try_run_with(["systemctl", "--user", "is-active", &self.service()], &vars)?
                    .success(),
            )
        }
    }

    pub(super) fn enable(&self, script: &Path) -> Result<()> {
        let unit = self.unit();
        if cfg!(target_os = "macos") {
            fs::write_atomic_mode(&unit, &self.plist(script), Some(0o600))?;
            if self.enabled()? {
                cmd::run([
                    "launchctl",
                    "kickstart",
                    &format!("{}/{}", domain()?, self.label()),
                ])
            } else {
                cmd::run([
                    "launchctl",
                    "bootstrap",
                    &domain()?,
                    &unit.to_string_lossy(),
                ])
            }
        } else {
            let Some(vars) = user_manager()? else {
                return self.start_detached(script);
            };
            if self.detached_file().try_exists()? {
                std::fs::remove_file(self.detached_file())?;
            }
            fs::write_atomic_mode(&unit, &systemd(self.role), Some(0o600))?;
            cmd::run_with(["systemctl", "--user", "daemon-reload"], &vars)?;
            cmd::run_with(
                ["systemctl", "--user", "enable", "--now", &self.service()],
                &vars,
            )
        }
    }

    pub(super) fn disable(&self) -> Result<()> {
        if let Some(pid) = self.pid().filter(|&pid| self.detached(pid)) {
            return self.stop_detached(pid);
        }
        let unit = self.unit();
        if !unit.try_exists()? {
            ensure!(self.pid().is_none(), "请先退出前台服务");
            return Ok(());
        }
        if cfg!(target_os = "macos") {
            if self.enabled()? {
                cmd::run([
                    "launchctl",
                    "bootout",
                    &format!("{}/{}", domain()?, self.label()),
                ])?;
            }
            std::fs::remove_file(unit)?;
        } else {
            let Some(vars) = user_manager()? else {
                return self.clear_inactive_unit();
            };
            cmd::run_with(
                ["systemctl", "--user", "disable", "--now", &self.service()],
                &vars,
            )?;
            std::fs::remove_file(unit)?;
            cmd::run_with(["systemctl", "--user", "daemon-reload"], &vars)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_process_has_a_private_log_and_can_be_stopped_without_systemd() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mut instance = Instance::new(Role::Master);
        instance.base = dir.path().canonicalize().unwrap().join("master");
        std::fs::create_dir(&instance.base).unwrap();
        let script = instance.base.join("run.sh");
        fs::write_atomic_mode(
            &script,
            "#!/bin/sh\necho $$ > process.pid\nsleep 45\nexit 0\n",
            Some(0o700),
        )
        .unwrap();
        let pid = instance.spawn_background(&script).unwrap();
        for _ in 0..20 {
            if instance.pid() == Some(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(
            instance.pid(),
            Some(pid),
            "log: {:?}",
            std::fs::read_to_string(instance.base.join("service.log"))
        );
        assert!(instance.detached(pid));
        assert_eq!(
            std::fs::metadata(instance.base.join("service.log"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        instance.stop_detached(pid).unwrap();
        assert!(instance.pid().is_none());
        assert!(!instance.detached_file().exists());
    }

    #[test]
    fn role_services_use_distinct_launchers_and_logs() {
        let mut master = Instance::new(Role::Master);
        let mut runner = Instance::new(Role::Runner);
        assert_ne!(master.unit(), runner.unit());
        for instance in [&mut master, &mut runner] {
            let role = instance.role.name();
            instance.base = PathBuf::from(format!("/tmp/a&b/{role}"));
            let plist = instance.plist(&instance.base.join("run.sh"));
            assert!(plist.contains(&format!("/tmp/a&amp;b/{role}/run.sh")));
            assert!(plist.contains(&format!("/tmp/a&amp;b/{role}/service.log")));
            assert!(plist.contains(&format!("fundeploy.hapi-{role}")));
            let unit = systemd(instance.role);
            assert!(unit.contains(&format!("ExecStart=%h/.farfarfun/hapi/{role}/run.sh")));
            assert!(unit.contains("WantedBy=default.target"));
            assert_eq!(
                unit.contains("KillMode=process"),
                instance.role == Role::Runner
            );
        }
    }
}
