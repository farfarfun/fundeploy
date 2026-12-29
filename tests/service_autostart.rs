#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

fn executable(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn setup() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    executable(
        &home.join("loginctl"),
        r#"#!/bin/sh
echo "$*" >> "$HOME/calls"
case "$1" in
  show-user) if [ -e "$HOME/linger" ]; then echo yes; else echo no; fi ;;
  enable-linger) [ ! -e "$HOME/denied" ] && : > "$HOME/linger" ;;
  *) exit 2 ;;
esac
"#,
    );
    executable(
        &home.join("systemctl"),
        r#"#!/bin/sh
set -e
echo "$*" >> "$HOME/calls"
if [ "$1" = --user ] && [ -e "$HOME/offline" ]; then
  echo 'Failed to connect to bus: No medium found' >&2
  exit 1
fi
if [ "$2" = show ]; then
  if [ "$3" = --property=Version ]; then echo Version=255; exit 0; fi
  state=inactive
  if [ -f "$HOME/$1-$4" ]; then
    echo UnitFileState=enabled
  elif [ "$1" = --user ] && [ -f "$HOME/.config/systemd/user/$4" ]; then
    echo "FragmentPath=$HOME/.config/systemd/user/$4"
    if [ -s "$HOME/$4.enabled" ]; then echo UnitFileState=enabled; else echo UnitFileState=disabled; fi
    if [ -s "$HOME/$4.active" ]; then state=active; fi
    if [ -e "$HOME/dropin" ]; then echo DropInPaths=override.conf; fi
  fi
  echo ActiveState=$state
  exit 0
fi
[ "$1" = --user ]
case "$2" in
  daemon-reload) [ ! -e "$HOME/reload-error" ] ;;
  enable) echo yes > "$HOME/$3.enabled"; [ ! -e "$HOME/enable-error" ] ;;
  disable) : > "$HOME/$3.enabled" ;;
  start) [ ! -e "$HOME/start-error" ] && echo yes > "$HOME/$3.active" ;;
  stop) : > "$HOME/$3.active" ;;
  *) exit 2 ;;
esac
"#,
    );
    executable(&home.join("opt/new-api/app/new-api"), "#!/bin/sh\nexit 2\n");
    temp
}

fn command(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fundeploy"));
    cmd.env_clear()
        .env("HOME", home)
        .env("PATH", home)
        .env("FRP_TOKEN", "private-test-token")
        .current_dir(home)
        .arg("service")
        .args(args);
    cmd
}

fn check(cmd: &mut Command, success: bool) -> String {
    let out = cmd.output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap();
    assert!(!text.contains("private-test-token"));
    assert_eq!(out.status.success(), success, "{text}");
    text
}

fn unit(home: &Path, name: &str) -> PathBuf {
    home.join(format!(".config/systemd/user/fundeploy-{name}.service"))
}

fn marked(home: &Path, key: &str) -> bool {
    fs::metadata(home.join(key)).is_ok_and(|m| m.len() > 0)
}

#[test]
fn autostart_and_running_state_change_independently() {
    let temp = setup();
    let h = temp.path();
    let fd = |args: &[&str]| check(&mut command(h, args), true);
    let active = || marked(h, "fundeploy-new-api.service.active");
    let enabled = || marked(h, "fundeploy-new-api.service.enabled");
    let help = fd(&["new-api", "enable", "--help"]);
    assert!(
        help.contains("new-api|frpc|frps")
            && help.contains("frp <client|server> enable [--now] [--user|--system]")
    );
    fd(&["new-api", "enable"]);
    assert!(enabled() && !active() && h.join("linger").exists());
    assert!(fd(&["new-api", "status"]).contains("已启用（用户级 systemd）"));
    fd(&["new-api", "enable", "--user", "--now"]);
    assert!(active());
    fd(&["new-api", "stop"]);
    assert!(enabled() && !active());
    fd(&["new-api", "start"]);
    fd(&["new-api", "restart"]);
    assert!(active());
    fd(&["new-api", "disable"]);
    assert!(!enabled() && active());
    assert!(fd(&["new-api", "status"]).contains("未启用"));
    fd(&["new-api", "disable", "--now"]);
    fd(&["new-api", "disable"]);
    assert!(!active() && !unit(h, "new-api").exists());
    assert!(h.join("linger").exists());
    let calls = fs::read_to_string(h.join("calls")).unwrap();
    assert_eq!(calls.matches("enable-linger").count(), 1);
    assert_eq!(
        calls
            .matches("--user start fundeploy-new-api.service")
            .count(),
        3
    );
    assert!(!calls.contains("disable-linger"));
}

#[test]
fn explicit_scope_never_stops_or_replaces_the_other_manager() {
    let temp = setup();
    let h = temp.path();
    for action in ["enable", "disable"] {
        check(
            &mut command(h, &["frp", "server", action, "--system", "--user"]),
            false,
        );
    }
    assert!(!h.join("calls").exists());
    check(
        &mut command(h, &["new-api", "enable", "--user", "--now"]),
        true,
    );
    let before = fs::read(h.join("calls")).unwrap();
    for action in ["enable", "disable"] {
        let msg = check(
            &mut command(h, &["new-api", action, "--system", "--now"]),
            false,
        );
        assert!(msg.contains("disable --user --now"));
    }
    assert_eq!(before, fs::read(h.join("calls")).unwrap());
    assert!(marked(h, "fundeploy-new-api.service.active"));
    assert!(marked(h, "fundeploy-new-api.service.enabled"));
}

#[test]
fn system_registration_checks_manual_units_without_enabling_linger() {
    let temp = setup();
    let h = temp.path();
    for scope in ["--system", "--user"] {
        let manual = h.join(format!("{scope}-new-api.service"));
        fs::write(&manual, "manual").unwrap();
        let err = check(&mut command(h, &["new-api", "enable", "--system"]), false);
        assert!(err.contains("停用原服务"));
        fs::remove_file(manual).unwrap();
    }
    fs::write(h.join("offline"), "").unwrap();
    let wants = h.join(".config/systemd/user/default.target.wants");
    fs::create_dir_all(&wants).unwrap();
    let link = wants.join("new-api.service");
    symlink("../new-api.service", &link).unwrap();
    let err = check(&mut command(h, &["new-api", "enable", "--system"]), false);
    assert!(err.contains("已有用户级自启项") && link.is_symlink());
    let calls = fs::read_to_string(h.join("calls")).unwrap();
    assert!(!calls.contains("linger") && !calls.contains("daemon-reload"));
}

#[test]
fn frp_roles_keep_separate_units_and_reuse_private_config() {
    let temp = setup();
    let h = temp.path();
    for (role, name) in [("server", "frps"), ("client", "frpc")] {
        executable(
            &h.join(format!(".farfarfun/{name}/app/{name}")),
            "#!/bin/sh\n[ \"$1\" = verify ] && [ -f \"$3\" ]\n",
        );
        check(&mut command(h, &["frp", role, "config"]), true);
        check(&mut command(h, &["frp", role, "enable", "--now"]), true);
        let text = fs::read_to_string(unit(h, name)).unwrap();
        assert!(text.contains(&format!(" service {name} start")));
        assert!(text.contains("PIDFile=") && text.contains("/run/main.pid"));
        assert!(!text.contains("private-test-token"));
        assert_eq!(text.contains(" fundeploy-frps.service"), role == "client");
        assert!(check(&mut command(h, &[name, "status"]), true).contains("已启用"));
    }
    check(&mut command(h, &["frpc", "disable", "--now"]), true);
    assert!(marked(h, "fundeploy-frps.service.active"));
    check(
        command(h, &["frps", "uninstall"]).env("FUNDEPLOY_FRPS_UNINSTALL_YES", "1"),
        true,
    );
    assert!(!unit(h, "frps").exists() && !h.join(".farfarfun/frps").exists());
    assert!(!marked(h, "fundeploy-frps.service.enabled"));
    assert!(h.join(".farfarfun/frpc/data/frpc.toml").exists());
}

#[test]
fn manual_units_links_and_dropins_are_preserved() {
    let temp = setup();
    let h = temp.path();
    let path = unit(h, "new-api");
    let fail = || check(&mut command(h, &["new-api", "enable"]), false);
    for scope in ["--system", "--user"] {
        let manual = h.join(format!("{scope}-new-api.service"));
        fs::write(&manual, "manual").unwrap();
        assert!(fail().contains("停用原服务"));
        assert!(!path.exists() && !h.join("linger").exists());
        fs::remove_file(manual).unwrap();
    }
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(h.join("missing"), &path).unwrap();
    assert!(fail().contains("符号链接") && path.is_symlink());
    fs::remove_file(&path).unwrap();
    fs::write(&path, "custom").unwrap();
    assert!(fail().contains("已保留"));
    check(&mut command(h, &["new-api", "disable", "--now"]), false);
    assert_eq!(fs::read_to_string(&path).unwrap(), "custom");
    fs::remove_file(&path).unwrap();
    fs::write(h.join("dropin"), "").unwrap();
    fail();
    assert!(!path.exists());
    assert_eq!(
        fs::metadata(dir).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let calls = fs::read_to_string(h.join("calls")).unwrap();
    assert!(!calls.contains("--user disable") && !calls.contains("--user stop"));
}

#[test]
fn failures_preserve_existing_state_and_report_partial_success() {
    let temp = setup();
    let h = temp.path();
    let path = unit(h, "new-api");
    check(&mut command(h, &["frpc", "enable"]), false);
    check(&mut command(h, &["code-server", "enable"]), false);
    check(&mut command(h, &["frp", "enable"]), false);
    assert!(!h.join("calls").exists());
    for error in ["denied", "reload-error", "enable-error"] {
        fs::write(h.join(error), "").unwrap();
        let text = check(&mut command(h, &["new-api", "enable"]), false);
        if error == "denied" {
            assert!(text.contains("sudo loginctl enable-linger"));
        }
        assert!(!path.exists() && !marked(h, "fundeploy-new-api.service.enabled"));
        fs::remove_file(h.join(error)).unwrap();
    }
    fs::write(h.join("start-error"), "").unwrap();
    let err = check(&mut command(h, &["new-api", "enable", "--now"]), false);
    assert!(err.contains("本次启动失败") && marked(h, "fundeploy-new-api.service.enabled"));
    fs::remove_file(h.join("linger")).unwrap();
    assert!(check(&mut command(h, &["new-api", "status"]), true).contains("仅登录"));
    fs::write(h.join("offline"), "").unwrap();
    assert!(check(&mut command(h, &["new-api", "status"]), true).contains("无法确认"));
    check(&mut command(h, &["new-api", "disable"]), false);
    assert!(path.exists() && marked(h, "fundeploy-new-api.service.enabled"));
}

#[test]
fn service_directory_is_escaped_and_cannot_inject_directives() {
    let temp = setup();
    let h = temp.path();
    for (name, ok) in [
        ("a\nExecStart=bad", false),
        ("service 100% \"quoted\"", true),
    ] {
        let base = h.join(name);
        executable(&base.join("app/new-api"), "#!/bin/sh\nexit 2\n");
        check(
            command(h, &["new-api", "enable"]).env("NEW_API_SERVICE_HOME", base),
            ok,
        );
        assert_eq!(unit(h, "new-api").exists(), ok);
    }
    let text = fs::read_to_string(unit(h, "new-api")).unwrap();
    assert!(text.contains(r#"service 100%% \"quoted\""#));
    assert_eq!(text.matches("ExecStart=").count(), 1);
}

#[test]
fn boot_uses_the_saved_new_api_port_and_never_copies_secrets() {
    let temp = setup();
    let h = temp.path();
    let enable = || {
        let mut cmd = command(h, &["new-api", "enable"]);
        cmd.env("NEW_API_PORT", "18801");
        cmd
    };
    assert!(check(&mut enable(), false).contains("config --set PORT=18801"));
    assert!(!h.join("calls").exists());
    check(
        command(
            h,
            &[
                "new-api",
                "config",
                "--set",
                "PORT=18801",
                "--from-env",
                "SQL_DSN",
            ],
        )
        .env("SQL_DSN", "private-test-token"),
        true,
    );
    check(&mut enable(), true);
    let path = unit(h, "new-api");
    let body = fs::read_to_string(&path).unwrap();
    assert!(!body.contains("private-test-token"));
    check(
        &mut command(h, &["new-api", "config", "--set", "PORT=18802"]),
        true,
    );
    assert!(check(&mut command(h, &["new-api", "status"]), true).contains("18802"));
    assert_eq!(body, fs::read_to_string(path).unwrap());
}

#[test]
fn disable_now_ignores_stale_pid_and_unrelated_listener() {
    let temp = setup();
    let h = temp.path();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let run = h.join("opt/new-api/run");
    fs::create_dir_all(&run).unwrap();
    let mut other = Command::new("/bin/sleep").arg("20").spawn().unwrap();
    fs::write(run.join("main.pid"), other.id().to_string()).unwrap();
    let output = command(h, &["new-api", "disable", "--now"])
        .env("NEW_API_PORT", port.to_string())
        .output()
        .unwrap();
    let untouched = other.try_wait().unwrap().is_none();
    if untouched {
        other.kill().unwrap();
    }
    other.wait().unwrap();
    assert!(output.status.success() && untouched);
    assert!(run.join("main.pid").exists());
}
