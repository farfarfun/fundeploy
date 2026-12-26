#![cfg(unix)]

use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const TOKEN: &str = "test-runner-token-no-echo";
const KEY: &str = "test-gateway-secret-no-echo";

fn hapi(home: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_fundeploy"));
    c.env_clear()
        .env("HOME", home)
        .env("PATH", format!("{}:/usr/bin:/bin", home.display()))
        .current_dir(home)
        .args(["service", "hapi"])
        .args(args);
    c
}

fn check(c: &mut Command, success: bool) -> String {
    let output = c.output().unwrap();
    let text =
        String::from_utf8(output.stdout).unwrap() + &String::from_utf8(output.stderr).unwrap();
    assert!(!text.contains(TOKEN) && !text.contains(KEY));
    assert_eq!(output.status.success(), success, "{text}");
    text
}

fn read(path: &Path) -> Value {
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn executable(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn master_and_runner_keep_separate_identity_and_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let root = home.join(".farfarfun/hapi");
    let hub = root.join("master/state/settings.json");
    let runner = root.join("runner/state/settings.json");
    check(
        &mut hapi(home, &["master", "config", "--port", "18819"]),
        true,
    );
    let master = read(&hub);
    let generated = master["cliApiToken"].as_str().unwrap();
    assert_eq!(generated.len(), 64);
    assert_eq!(master["peerSpawnDefaults"]["permissionMode"], "read-only");
    check(
        &mut hapi(
            home,
            &["config", "master", "--url", "https://hub.example.com"],
        ),
        true,
    );
    assert_eq!(master, read(&hub));
    assert!(!check(&mut hapi(home, &["master", "token"]), false).contains(generated));
    let args = [
        "runner",
        "config",
        "--hub",
        "https://hub.example.com",
        "--name",
        "build",
        "--root",
        "~",
    ];
    check(hapi(home, &args).env("HAPI_RUNNER_TOKEN", TOKEN), true);
    let mut auth = read(&runner);
    assert_eq!(auth["cliApiToken"], TOKEN);
    auth["machineId"] = "existing-machine".into();
    fs::write(&runner, auth.to_string()).unwrap();
    check(
        &mut hapi(home, &["runner", "config", "--name", "build2"]),
        true,
    );
    assert_eq!(read(&runner), auth);
    let status = check(&mut hapi(home, &["status"]), true);
    assert!(status.contains("18819") && status.contains("build2") && !status.contains(generated));
    let change = ["runner", "config", "--hub", "https://other.example.com"];
    check(&mut hapi(home, &change), false);
    assert_eq!(read(&runner), auth);
    check(
        hapi(home, &change).env("HAPI_RUNNER_TOKEN", "new-token"),
        true,
    );
    assert!(read(&runner).get("machineId").is_none());
    assert_eq!(read(&hub), master);
}

#[test]
fn gateway_key_is_bound_to_the_endpoint_and_only_available_to_codex() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let root = home.join(".farfarfun/hapi");
    let work = home.join("repo with ' quotes");
    fs::create_dir(&work).unwrap();
    let args = [
        "config",
        "runner",
        "--hub",
        "http://127.0.0.1:8819",
        "--root",
        "~/repo with ' quotes",
        "--name",
        "$(touch injected)",
        "--gateway",
        "https://gateway.example.com",
        "--model",
        "a'b",
    ];
    check(
        hapi(home, &args)
            .env("HAPI_RUNNER_TOKEN", TOKEN)
            .env("HAPI_RUNNER_CODEX_KEY", KEY),
        true,
    );
    check(
        &mut hapi(home, &["runner", "config", "--name", "$(touch injected)"]),
        true,
    );
    check(
        &mut hapi(
            home,
            &["runner", "config", "--gateway", "https://other.example.com"],
        ),
        false,
    );
    let key = root.join("runner/codex.key");
    assert_eq!(
        fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    executable(
        &root.join("hapi"),
        r#"
test "$1" = runner && test "$2" = start-sync && test "$3" = --workspace-root
test -d "$4"
test -z "${HAPI_CODEX_GATEWAY_KEY:-}"
test -z "${HAPI_RUNNER_TOKEN:-}"
test -z "${HAPI_RUNNER_CODEX_KEY:-}"
test "$HAPI_DISABLE_PEER_TOOLS" = 1
exec codex app-server"#,
    );
    executable(
        &home.join("codex"),
        r#"
test "$HAPI_CODEX_GATEWAY_KEY" = test-gateway-secret-no-echo
test "$1" = -c
case "$4" in *https://gateway.example.com/v1*) ;; *) exit 4;; esac
test "$7" = app-server"#,
    );
    check(
        hapi(home, &["runner", "run"])
            .env("HAPI_RUNNER_TOKEN", TOKEN)
            .env("HAPI_RUNNER_CODEX_KEY", KEY),
        true,
    );
    for file in ["runner/run.sh", "runner/bin/codex", "runner/profile.json"] {
        let s = fs::read_to_string(root.join(file)).unwrap();
        assert!(!s.contains(KEY) && !s.contains(TOKEN));
    }
    assert!(!root.join("runner/injected").exists());
    assert!(!home.join(".codex").exists());
    check(&mut hapi(home, &["runner", "config", "--native"]), true);
    assert!(!key.exists());
    executable(
        &home.join("codex"),
        r#"test "$1" = app-server && test -z "${HAPI_CODEX_GATEWAY_KEY:-}""#,
    );
    check(&mut hapi(home, &["runner", "run"]), true);
}

#[test]
fn rejects_unsafe_urls_and_incomplete_input_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for bad in [
        "http://remote.example.com",
        "https://u:p@example.com",
        "https://example.com/path",
        "https://example.com/?t=1",
    ] {
        check(&mut hapi(home, &["master", "config", "--url", bad]), false);
    }
    check(&mut hapi(home, &["runner", "config"]), false);
    check(&mut hapi(home, &["master", "config", "--port", "0"]), false);
    check(
        &mut hapi(home, &["install", "--version", "file:bad"]),
        false,
    );
    check(
        &mut hapi(
            home,
            &[
                "runner",
                "config",
                "--name",
                "node",
                "--hub",
                "https://example.com",
                "--root",
                "~",
            ],
        ),
        false,
    );
    assert!(!home.join(".farfarfun/hapi").exists());
}

#[test]
fn install_checks_the_package_and_uninstall_preserves_state() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let root = home.join(".farfarfun/hapi");
    executable(
        &home.join("npm"),
        r#"
while [ "$1" != "--prefix" ]; do shift; done
dir="$2/node_modules/${3%@*}/bin"
mkdir -p "$dir"
printf '#!/bin/sh\necho "hapi %s"\n' "${FAKE_VERSION:-0.37.3}" > "$dir/hapi"
chmod +x "$dir/hapi""#,
    );
    check(&mut hapi(home, &["install"]), true);
    check(
        hapi(home, &["rollback", "0.36.1"]).env("FAKE_VERSION", "0.35.0"),
        false,
    );
    assert!(check(&mut hapi(home, &["status"]), true).contains("0.37.3"));
    check(
        &mut hapi(home, &["master", "config", "--port", "18819"]),
        true,
    );
    check(
        hapi(home, &["uninstall"]).env("FUNDEPLOY_HAPI_UNINSTALL_YES", "1"),
        true,
    );
    assert!(!root.join("hapi").exists());
    assert!(root.join("master/state/settings.json").is_file());
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::os::unix::fs::symlink;

    const UNIT: &str = ".config/systemd/user/fundeploy-hapi-runner.service";
    const LEGACY: &str = "[Unit]
Description=fundeploy HAPI runner
[Service]
ExecStart=%h/.farfarfun/hapi/runner/run.sh
Restart=always
RestartSec=10
KillMode=process
UMask=0077
[Install]
WantedBy=default.target
";

    fn setup(home: &Path) {
        check(
            hapi(
                home,
                &[
                    "runner",
                    "config",
                    "--name",
                    "test-linux",
                    "--root",
                    "~",
                    "--hub",
                    "https://example.com",
                ],
            )
            .env("HAPI_RUNNER_TOKEN", TOKEN),
            true,
        );
        let unit = home.join(UNIT);
        fs::create_dir_all(unit.parent().unwrap()).unwrap();
        fs::write(unit, LEGACY).unwrap();
        executable(
            &home.join("systemctl"),
            r#"
echo "$*" >> "$HOME/ctl.log"
echo 'Failed to connect to bus: No medium found' >&2
exit 1"#,
        );
        executable(
            &home.join(".farfarfun/hapi/hapi"),
            r#"
test "$1" = runner && test "$2" = start-sync
printf '{"pid":%s,"startedWithMachineId":"test-linux"}' "$$" > "$HAPI_HOME/runner.state.json"
echo started
exec sleep 60"#,
        );
    }

    #[test]
    fn restart_after_043_no_medium_then_start_status_restart_stop() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        setup(home);
        let base = home.join(".farfarfun/hapi/runner");
        let pid = || fs::read_to_string(base.join("detached.pid")).unwrap();
        let runner = |action: &str| check(&mut hapi(home, &["runner", action]), true);
        assert!(runner("restart").contains("没有开机自启"));
        assert!(!home.join(UNIT).exists());
        let first = pid();
        assert!(runner("status").contains("service.log"));
        runner("start");
        assert_eq!(pid(), first);
        runner("restart");
        assert_ne!(pid(), first);
        runner("stop");
        assert!(!base.join("detached.pid").exists());
        assert!(!base.join("process.pid").exists());
        assert_eq!(
            fs::metadata(base.join("service.log"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        runner("start");
        runner("stop");
        assert!(fs::read_to_string(home.join("ctl.log"))
            .unwrap()
            .lines()
            .all(|s| s.starts_with("--user show ")));
    }

    #[test]
    fn bus_outage_does_not_replace_enabled_units_or_user_edits() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        setup(home);
        let unit = home.join(UNIT);
        let link = unit
            .with_file_name("default.target.wants")
            .join(unit.file_name().unwrap());
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&unit, &link).unwrap();
        for action in ["start", "restart", "stop"] {
            check(&mut hapi(home, &["runner", action]), false);
            assert_eq!(fs::read_to_string(&unit).unwrap(), LEGACY);
            assert!(link.is_symlink());
        }
        fs::remove_file(link).unwrap();
        fs::write(&unit, "# custom").unwrap();
        check(&mut hapi(home, &["runner", "restart"]), false);
        assert_eq!(fs::read_to_string(&unit).unwrap(), "# custom");
        assert!(!home.join(".farfarfun/hapi/runner/detached.pid").exists());
    }

    #[test]
    fn reachable_manager_does_not_mask_a_real_unit_error() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        setup(home);
        executable(
            &home.join("systemctl"),
            r#"
echo "$*" >> "$HOME/ctl.log"
if [ "$2" = enable ]; then echo "bad unit" >&2; exit 1; fi"#,
        );
        assert!(check(&mut hapi(home, &["runner", "start"]), false).contains("bad unit"));
        assert!(home.join(UNIT).is_file());
        assert!(!home.join(".farfarfun/hapi/runner/detached.pid").exists());
        check(&mut hapi(home, &["runner", "stop"]), true);
        assert!(!home.join(UNIT).exists());
        let log = fs::read_to_string(home.join("ctl.log")).unwrap();
        assert!(log.contains("--user daemon-reload"));
        assert!(log.contains("--user disable --now fundeploy-hapi-runner.service"));
    }
}
