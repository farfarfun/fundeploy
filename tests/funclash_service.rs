#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use tempfile::tempdir;

const FAKE_BROWSER: &str =
    "#!/bin/sh\n[ \"$#\" -eq 1 ] || exit 1\nprintf '%s' \"$1\" > \"$FUNCLASH_TEST_OPENED_URL\"\n";

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn test_path(dir: &Path) -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(&path)))
        .unwrap()
}

#[cfg(target_os = "linux")]
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
#[cfg(target_os = "linux")]
fn funclash_start_enables_lan_prints_links_and_stops_cleanly() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("funclash-home");
    let data = home.join("data");
    let fake_bin = dir.path().join("FunClash");
    let args_log = dir.path().join("args.log");
    let opened_url = dir.path().join("opened-url");
    write_executable(&dir.path().join("xdg-open"), FAKE_BROWSER);
    let path = test_path(dir.path());
    let port = free_port();

    let script = r##"#!/usr/bin/env python3
import json, os, signal, socket, sys, time
from pathlib import Path

Path(os.environ["FAKE_FUNCLASH_ARGS"]).write_text(" ".join(sys.argv[1:]), encoding="utf-8")

args = sys.argv[1:]
port = 8818
data_dir = None
allow_lan = True
i = 0
while i < len(args):
    if args[i] == "--panel-port" and i + 1 < len(args):
        port = int(args[i + 1])
        i += 2
    elif args[i] == "--data-dir" and i + 1 < len(args):
        data_dir = Path(args[i + 1])
        i += 2
    elif args[i] == "--no-allow-lan":
        allow_lan = False
        i += 1
    else:
        i += 1

token = "test_token_123"
if data_dir is not None:
    data_dir.mkdir(parents=True, exist_ok=True)
    prefs = {
        "flutter.panel_settings": json.dumps({
            "enabled": True,
            "allowLan": allow_lan,
            "port": port,
            "token": token,
        })
    }
    (data_dir / "shared_preferences.json").write_text(json.dumps(prefs), encoding="utf-8")

if "--panel-url" in args:
    print(f"http://127.0.0.1:{port}/#token={token}", flush=True)
    sys.exit(0)

sock = socket.socket()
sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
sock.bind(("127.0.0.1", port))
sock.listen(5)
print(f"Remote panel: http://127.0.0.1:{port}/#token={token} (LAN: {str(allow_lan).lower()})", flush=True)

running = True
def on_term(signum, frame):
    global running
    running = False

signal.signal(signal.SIGTERM, on_term)
signal.signal(signal.SIGINT, on_term)
while running:
    time.sleep(0.1)
sock.close()
"##;
    write_executable(&fake_bin, script);

    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_fundeploy"))
            .args(extra)
            .env("PATH", &path)
            .env("NO_COLOR", "1")
            .env("NONINTERACTIVE", "1")
            .env("FUNCLASH_HOME", &home)
            .env("FUNCLASH_DATA_DIR", &data)
            .env("FUNCLASH_BIN", &fake_bin)
            .env("FUNCLASH_PANEL_PORT", port.to_string())
            .env("FAKE_FUNCLASH_ARGS", &args_log)
            .env("FUNCLASH_TEST_OPENED_URL", &opened_url)
            .output()
            .unwrap()
    };

    let start_out = run(&["service", "funclash", "start"]);
    let start_stdout = String::from_utf8_lossy(&start_out.stdout);
    let start_stderr = String::from_utf8_lossy(&start_out.stderr);
    assert!(
        start_out.status.success(),
        "start failed:\nstdout:\n{start_stdout}\nstderr:\n{start_stderr}"
    );

    let recorded_args = fs::read_to_string(&args_log).unwrap();
    for flag in [
        "--headless",
        "--accept-disclaimer",
        "--panel",
        "--allow-lan",
        "--panel-port",
        "--data-dir",
    ] {
        assert!(
            recorded_args.contains(flag),
            "启动参数缺少 {flag}: {recorded_args}"
        );
    }

    let expected_local = format!("http://127.0.0.1:{port}/#token=test_token_123");
    assert!(start_stdout.contains("局域网访问:"));
    assert!(start_stdout.contains("#token=***"));
    assert!(!start_stdout.contains("test_token_123"));
    assert!(!start_stderr.contains("test_token_123"));

    let url_out = run(&["service", "funclash", "url"]);
    let url_stdout = String::from_utf8_lossy(&url_out.stdout);
    assert!(url_out.status.success(), "url failed: {url_stdout}");
    assert!(
        url_stdout.contains(&expected_local),
        "url stdout:\n{url_stdout}"
    );
    assert!(
        url_stdout.contains("局域网访问:"),
        "url stdout:\n{url_stdout}"
    );

    let open_out = run(&["service", "funclash", "open"]);
    assert!(
        open_out.status.success(),
        "{}",
        String::from_utf8_lossy(&open_out.stderr)
    );
    assert_eq!(fs::read_to_string(&opened_url).unwrap(), expected_local);

    let status_out = run(&["service", "funclash", "status"]);
    let status_stdout = String::from_utf8_lossy(&status_out.stdout);
    assert!(
        status_out.status.success(),
        "status failed: {status_stdout}"
    );
    assert!(
        status_stdout.contains("运行中"),
        "status stdout:\n{status_stdout}"
    );
    assert!(
        !status_stdout.contains("test_token_123") && status_stdout.contains("#token=***"),
        "status stdout:\n{status_stdout}"
    );

    fs::remove_file(home.join("run/panel.pid")).unwrap();
    let stop_out = run(&["service", "funclash", "stop"]);
    let stop_stdout = String::from_utf8_lossy(&stop_out.stdout);
    let stop_stderr = String::from_utf8_lossy(&stop_out.stderr);
    assert!(
        stop_out.status.success(),
        "stop failed:\nstdout:\n{stop_stdout}\nstderr:\n{stop_stderr}"
    );
    assert!(stop_stdout.contains("FunClash 面板已停止"));
    assert!(
        TcpListener::bind(("127.0.0.1", port)).is_ok(),
        "stop 后端口 {port} 应当已释放"
    );
    fs::remove_file(&opened_url).unwrap();
    let stopped_open = run(&["service", "funclash", "open"]);
    assert!(!stopped_open.status.success());
    assert!(String::from_utf8_lossy(&stopped_open.stderr).contains("funclash start"));
    assert!(!opened_url.exists());
}

#[test]
#[cfg(target_os = "macos")]
fn funclash_uses_macos_panel_preferences_and_points_to_desktop_logs() {
    let dir = tempdir().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let prefs = dir.path().join("panel-settings.json");
    fs::write(
        &prefs,
        serde_json::json!({
            "enabled": true,
            "allowLan": false,
            "port": port,
            "token": "test_macos_token",
        })
        .to_string(),
    )
    .unwrap();
    write_executable(
        &dir.path().join("defaults"),
        "#!/bin/sh\n[ \"$*\" = 'read com.farfarfun.funclash flutter.panel_settings' ] || exit 1\nexec /bin/cat \"$FUNCLASH_TEST_PREFS\"\n",
    );
    let opened_url = dir.path().join("opened-url");
    write_executable(&dir.path().join("open"), FAKE_BROWSER);
    let path = test_path(dir.path());
    let run = |action| {
        let out = Command::new(env!("CARGO_BIN_EXE_fundeploy"))
            .args(["service", "funclash", action])
            .env("PATH", &path)
            .env("FUNCLASH_HOME", dir.path())
            .env(
                "FUNCLASH_PANEL_PORT",
                if port == 8818 { "47891" } else { "8818" },
            )
            .env("FUNCLASH_TEST_PREFS", &prefs)
            .env("FUNCLASH_TEST_OPENED_URL", &opened_url)
            .env("NO_COLOR", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap()
    };

    let expected_local = format!("http://127.0.0.1:{port}/#token=test_macos_token");
    let url = run("url");
    assert!(url.contains(&expected_local));
    assert!(!url.contains("面板当前未运行"));
    assert!(!url.contains("局域网访问:"));

    let open = run("open");
    assert!(!open.contains("test_macos_token"));
    assert_eq!(fs::read_to_string(&opened_url).unwrap(), expected_local);

    let logs = run("logs");
    assert!(logs.contains("桌面应用的「日志」页面"));
    assert!(!logs.contains("panel.log"));

    fs::remove_file(&prefs).unwrap();
    let missing = run("url");
    assert!(missing.contains("远程面板」中复制链接"));
    assert!(!missing.contains("panel.log"));
}

#[cfg(target_os = "linux")]
#[test]
fn stopped_status_queries_panel_once_and_hides_token() {
    let dir = tempdir().unwrap();
    let bin = dir.path().join("fake-funclash");
    write_executable(&bin, "#!/bin/sh\n[ \"$3\" = --panel-url ] || exit 1\necho call >> \"$HOME/calls\"\necho 'http://127.0.0.1:8818/#token=secret-value'\n");
    let out = Command::new(env!("CARGO_BIN_EXE_fundeploy"))
        .args(["service", "funclash", "status"])
        .env_clear()
        .env("HOME", dir.path())
        .env("PATH", dir.path())
        .env("FUNCLASH_BIN", bin)
        .env("FUNCLASH_PANEL_PORT", free_port().to_string())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        fs::read_to_string(dir.path().join("calls")).unwrap(),
        "call\n"
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains("secret-value"));
}
