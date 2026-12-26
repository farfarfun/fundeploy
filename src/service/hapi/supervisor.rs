//! 只操作 fundeploy 专属的用户服务，保留手工部署的 Hub 和 Runner。
use super::{Instance, Role};
use crate::common::{cmd, env, fs};
use anyhow::{ensure, Result};
use std::path::{Path, PathBuf};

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
        if cfg!(target_os = "macos") {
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
            Ok(cmd::try_run(["systemctl", "--user", "is-active", &self.service()])?.success())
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
            fs::write_atomic_mode(&unit, &systemd(self.role), Some(0o600))?;
            cmd::run(["systemctl", "--user", "daemon-reload"])?;
            cmd::run(["systemctl", "--user", "enable", "--now", &self.service()])
        }
    }

    pub(super) fn disable(&self) -> Result<()> {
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
            cmd::run(["systemctl", "--user", "disable", "--now", &self.service()])?;
            std::fs::remove_file(unit)?;
            cmd::run(["systemctl", "--user", "daemon-reload"])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
