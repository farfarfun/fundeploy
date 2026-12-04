#![cfg(target_os = "linux")]

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use tempfile::tempdir;

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn funclash_start_enables_lan_prints_links_and_stops_cleanly() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("funclash-home");
    let data = home.join("data");
    let fake_bin = dir.path().join("FunClash");
    let args_log = dir.path().join("args.log");
    let port = free_port();

    let script = r##"#!/usr/bin/env python3
import json, os, signal, socket, sys, time
from pathlib import Path

Path(os.environ["FAKE_FUNCLASH_ARGS"]).write_text(" ".join(sys.argv[1:]), encoding="utf-8")

args = sys.argv[1:]
port = 47891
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
            .env("NO_COLOR", "1")
            .env("NONINTERACTIVE", "1")
            .env("FUNCLASH_HOME", &home)
            .env("FUNCLASH_DATA_DIR", &data)
            .env("FUNCLASH_BIN", &fake_bin)
            .env("FUNCLASH_PANEL_PORT", port.to_string())
            .env("FAKE_FUNCLASH_ARGS", &args_log)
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
    assert!(
        start_stdout.contains(&expected_local),
        "start 输出缺少本机链接:\n{start_stdout}"
    );
    assert!(
        start_stdout.contains("局域网访问:") && start_stdout.contains("#token=test_token_123"),
        "start 输出缺少局域网链接:\n{start_stdout}"
    );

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
        status_stdout.contains(&expected_local),
        "status stdout:\n{status_stdout}"
    );

    let stop_out = run(&["service", "funclash", "stop"]);
    let stop_stdout = String::from_utf8_lossy(&stop_out.stdout);
    let stop_stderr = String::from_utf8_lossy(&stop_out.stderr);
    assert!(
        stop_out.status.success(),
        "stop failed:\nstdout:\n{stop_stdout}\nstderr:\n{stop_stderr}"
    );
    assert!(
        TcpListener::bind(("127.0.0.1", port)).is_ok(),
        "stop 后端口 {port} 应当已释放"
    );
}
