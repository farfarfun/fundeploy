#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use toml_edit::DocumentMut;

fn service(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fundeploy"));
    cmd.env_clear()
        .env("HOME", home)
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

#[test]
fn local_defaults_share_a_private_token_and_only_frps_listens() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let list = check(&mut service(home, &[]), true);
    assert!(list
        .lines()
        .any(|line| line.split_whitespace().take(2).eq(["frp", "8700"])));
    let config = |name| {
        check(&mut service(home, &[name, "config"]), true);
        let data = home.join(format!(".farfarfun/{name}/data"));
        let path = data.join(format!("{name}.toml"));
        assert_eq!(
            fs::metadata(&data).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::read_to_string(path)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap()
    };
    let server = config("frps");
    let client = config("frpc");
    assert_eq!(server["bindAddr"].as_str(), Some("127.0.0.1"));
    assert_eq!(server["proxyBindAddr"].as_str(), Some("127.0.0.1"));
    assert_eq!(server["bindPort"].as_integer(), Some(8700));
    assert_eq!(client["serverAddr"].as_str(), Some("127.0.0.1"));
    assert_eq!(client["serverPort"].as_integer(), Some(8700));
    assert!(!client.contains_key("proxies"));
    let token = server["auth"]["token"].as_str().unwrap();
    assert_eq!(token.len(), 64);
    assert_eq!(client["auth"]["token"].as_str(), Some(token));

    check(
        &mut service(home, &["frp", "server", "config", "--bind-port", "17000"]),
        true,
    );
    let list = check(&mut service(home, &[]), true);
    let line = |name: &str| {
        list.lines()
            .find(|s| s.trim_start().starts_with(name))
            .unwrap()
    };
    assert!(line("frp").contains("17000"));
    assert!(line("frp").contains("frpc") && line("frp").contains("frps"));
    assert_eq!(
        list.lines()
            .filter(|s| s.trim_start().starts_with("frp"))
            .count(),
        1
    );
    let status = check(&mut service(home, &["frp", "client", "status"]), true);
    assert!(status.contains("127.0.0.1:8700"));
    assert!(!status.contains(token));
    let both = check(&mut service(home, &["frp", "status"]), true);
    assert!(both.contains("frpc.toml") && both.contains("frps.toml"));
    let err = check(&mut service(home, &["frp", "stop"]), false);
    assert!(err.contains("请指定 FRP 角色"));
    fs::remove_file(home.join(".farfarfun/frpc/data/frpc.toml")).unwrap();
    let client = config("frpc");
    assert_eq!(client["serverPort"].as_integer(), Some(17000));
    assert_eq!(client["auth"]["token"].as_str(), Some(token));
}

#[test]
fn mapping_edits_preserve_other_entries_and_reject_conflicts() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let path = home.join(".farfarfun/frpc/data/frpc.toml");
    let map = |name, local, remote| {
        service(
            home,
            &[
                "frpc",
                "config",
                "--name",
                name,
                "--local-port",
                local,
                "--remote-port",
                remote,
            ],
        )
    };
    check(
        map("demo", "8817", "18817").args(["--local-ip", "127.0.0.2"]),
        true,
    );
    let original = fs::read_to_string(&path).unwrap();
    fs::write(&path, original + "\n# keep\n[[proxies]]\nname = 'other'\ntype = 'udp'\nlocalPort = 9000\nremotePort = 9001\n").unwrap();
    check(&mut map("demo", "8818", "18818"), true);
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("# keep"));
    let doc: DocumentMut = saved.parse().unwrap();
    let proxies = doc["proxies"].as_array_of_tables().unwrap();
    assert_eq!(proxies.len(), 2);
    assert_eq!(
        proxies.get(0).unwrap()["localIP"].as_str(),
        Some("127.0.0.2")
    );
    assert_eq!(
        proxies.get(0).unwrap()["localPort"].as_integer(),
        Some(8818)
    );
    assert_eq!(proxies.get(1).unwrap()["type"].as_str(), Some("udp"));
    check(&mut map("new", "80", "18818"), false);
    check(&mut map("other", "80", "18819"), false);
    check(&mut map("new", "0", "18819"), false);
    check(
        &mut service(home, &["frpc", "config", "--local-port", "80"]),
        false,
    );
    let remove = |name| service(home, &["frp", "config", "client", "--remove", name]);
    check(&mut remove("other"), false);
    check(&mut remove("missing"), false);
    check(map("demo", "80", "18819").args(["--remove", "demo"]), false);
    assert_eq!(fs::read_to_string(&path).unwrap(), saved);
    check(remove("demo").args(["--login-fail-exit", "false"]), true);
    let doc: DocumentMut = fs::read_to_string(path).unwrap().parse().unwrap();
    assert_eq!(doc["loginFailExit"].as_bool(), Some(false));
    let proxies = doc["proxies"].as_array_of_tables().unwrap();
    assert_eq!(proxies.len(), 1);
    assert_eq!(proxies.get(0).unwrap()["name"].as_str(), Some("other"));
}

#[test]
fn config_routes_to_the_selected_role() {
    let home = tempfile::tempdir().unwrap();
    let config = |args: &[&str]| {
        let mut cmd = service(home.path(), &["frp", "config"]);
        cmd.args(args);
        cmd
    };
    assert!(check(&mut config(&[]), false).contains("请指定 FRP 角色"));
    assert!(check(&mut config(&["--help"]), true).contains("client|server"));
    assert!(check(&mut config(&["client", "--help"]), true).contains("--remove"));
    assert!(check(&mut config(&["server", "--help"]), true).contains("--bind-port"));
    check(&mut config(&["server", "--bind-port", "18700"]), true);
    check(&mut config(&["client"]), true);
    let doc: DocumentMut = fs::read_to_string(home.path().join(".farfarfun/frpc/data/frpc.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(doc["serverPort"].as_integer(), Some(18700));
}

#[test]
fn remote_requires_explicit_secret_and_failed_validation_is_atomic() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let root = home.join("custom");
    let path = root.join("data/frpc.toml");
    let mut cmd = service(
        home,
        &["frpc", "config", "--server-addr", "frps.example.org"],
    );
    cmd.env("FRPC_SERVICE_HOME", &root);
    assert!(check(&mut cmd, false).contains("FRP_TOKEN"));
    assert!(!path.exists());
    check(cmd.env("FRP_TOKEN", "private-test-token"), true);
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("private-test-token"));
    assert!(saved.contains("frps.example.org"));

    let app = root.join("app");
    fs::create_dir(&app).unwrap();
    let bin = app.join("frpc");
    fs::write(&bin, "#!/bin/sh\n/bin/cat \"$3\" >&2\nexit 1\n").unwrap();
    fs::set_permissions(bin, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(check(cmd.args(["--server-port", "7011"]), false).contains("校验失败"));
    assert_eq!(fs::read_to_string(&path).unwrap(), saved);

    let invalid = "token = 'private-test-token' [";
    fs::write(&path, invalid).unwrap();
    assert!(check(&mut cmd, false).contains("TOML"));
    let help = check(
        service(home, &["frpc", "config", "--help"]).env("FRPC_SERVICE_HOME", &root),
        true,
    );
    assert!(help.contains("--server-addr"));
    assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
}

#[test]
fn invalid_home_is_rejected_before_install_or_writes() {
    let home = tempfile::tempdir().unwrap();
    for action in ["config", "install", "start", "run", "stop"] {
        let mut cmd = service(home.path(), &["frps", action]);
        assert!(check(cmd.env("FRPS_SERVICE_HOME", "relative"), false).contains("绝对路径"));
    }
    assert!(!home.path().join("relative").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn client_lifecycle_uses_its_pid_and_leaves_server_port_alone() {
    use std::net::TcpListener;
    use std::os::fd::OwnedFd;

    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let app = home.join(".farfarfun/frpc/app");
    fs::create_dir_all(&app).unwrap();
    let bin = app.join("frpc");
    fs::write(
        &bin,
        "#!/bin/sh\n[ \"$1\" = verify ] && exit 0\nexec /bin/sleep 30\n",
    )
    .unwrap();
    fs::set_permissions(bin, fs::Permissions::from_mode(0o700)).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let mut server = Command::new("sleep")
        .arg("30")
        .stdin(OwnedFd::from(listener))
        .spawn()
        .unwrap();
    check(
        &mut service(home, &["frpc", "config", "--server-port", &port]),
        true,
    );
    let action = |name| check(&mut service(home, &["frpc", name]), true);
    let pid_file = home.join(".farfarfun/frpc/run/main.pid");
    action("start");
    let pid = fs::read_to_string(&pid_file).unwrap();
    action("start");
    let status = action("status");
    action("stop");
    let server_alive = server.try_wait().unwrap().is_none();
    let _ = server.kill();
    server.wait().unwrap();

    assert!(server_alive);
    assert!(status.contains(&format!("PID {}", pid.trim())));
    assert!(!pid_file.exists());
}
