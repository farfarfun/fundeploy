#![cfg(any(all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]

use serde_json::Value;
use std::fs;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const TEST_OWNER: &str = "test-owner-00000000000000000000000000000000";
const TEST_RUNNER: &str = "test-runner-11111111111111111111111111111111";
const OTHER_RUNNER: &str = "test-runner-22222222222222222222222222222222";
const TEST_KEY: &str = "test-only-codex-gateway-key";

struct Fleet {
    home: tempfile::TempDir,
    root: PathBuf,
    port: Option<u16>,
}

impl Fleet {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".farfarfun/funfleet");
        Self {
            home,
            root,
            port: None,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_fundeploy"));
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    self.home.path().display()
                ),
            )
            .current_dir(self.home.path())
            .arg("service");
        if !args.is_empty() {
            cmd.arg("funfleet").args(args);
        }
        if let Some(port) = self.port {
            cmd.env("FUNFLEET_PORT", port.to_string());
        }
        cmd
    }

    fn config(&self) -> Value {
        serde_json::from_slice(&fs::read(self.root.join("hub.json")).unwrap()).unwrap()
    }

    fn runner(&self) -> Value {
        serde_json::from_slice(&fs::read(self.root.join("runner.json")).unwrap()).unwrap()
    }

    fn pid(&self, role: &str) -> u32 {
        fs::read_to_string(self.root.join(format!("run/{role}.pid")))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn workspace(&self) -> String {
        let repo = self.home.path().join("git workspace");
        assert!(Command::new("/usr/bin/git")
            .env_clear()
            .env("HOME", self.home.path())
            .args(["init", "-q"])
            .arg(&repo)
            .status()
            .unwrap()
            .success());
        repo.canonicalize().unwrap().to_str().unwrap().to_owned()
    }

    #[track_caller]
    fn check(&self, cmd: &mut Command, success: bool) -> String {
        let out = cmd.output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap();
        if self.root.join("hub.json").is_file() {
            no_secrets(&self.config(), &text);
        }
        for secret in [TEST_OWNER, TEST_RUNNER, OTHER_RUNNER, TEST_KEY] {
            assert!(!text.contains(secret), "输出包含测试凭据");
        }
        let operation = cmd.get_args().skip(2).take(2).collect::<Vec<_>>();
        assert_eq!(out.status.success(), success, "{operation:?} {text}");
        text
    }

    #[track_caller]
    fn run(&self, args: &[&str], success: bool) -> String {
        self.check(&mut self.command(args), success)
    }

    fn stage_app(&self) {
        // 离线用例只检查安装布局和进程归属，意外启动占位程序会立即退出。
        fs::create_dir_all(self.root.join("app/web")).unwrap();
        fs::write(self.root.join("app/web/index.html"), "FunFleet").unwrap();
        fs::copy("/usr/bin/false", self.root.join("app/funfleet")).unwrap();
        fs::write(self.root.join("version"), "0.1.0\n").unwrap();
    }

    fn uninstall(&self) {
        self.check(
            self.command(&["uninstall"])
                .env("FUNDEPLOY_FUNFLEET_UNINSTALL_YES", "1"),
            true,
        );
        assert!(!self.root.join("app/funfleet").exists());
        assert!(!self.root.join("app/web").exists());
    }
}

impl Drop for Fleet {
    fn drop(&mut self) {
        for role in ["runner", "hub"] {
            if self.root.join(format!("run/{role}.pid")).is_file() {
                let _ = self.command(&[role, "stop"]).output();
            }
        }
    }
}

fn no_secrets(config: &Value, text: &str) {
    let runners = config["runners"].as_object().unwrap();
    for secret in std::iter::once(&config["token"]).chain(runners.values()) {
        assert!(!text.contains(secret.as_str().unwrap()), "输出包含凭据");
    }
}

#[test]
fn defaults_and_private_configuration_survive_uninstall() {
    let mut fleet = Fleet::new();
    let preview = fleet.run(&["config", "--show"], true);
    assert!(
        preview.starts_with("配置文件 /")
            && preview.contains("当前配置")
            && preview.contains("8820")
    );
    assert!(!fleet.root.exists());
    let list = fleet.run(&[], true);
    assert!(list
        .lines()
        .any(|line| line.trim_start().starts_with("funfleet ") && line.contains("8820")));
    assert!(fleet.run(&["status"], true).contains("127.0.0.1:8820"));
    assert!(fleet
        .run(&["runner", "run"], false)
        .contains("runner start"));
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    fleet.port = Some(addr.port());
    drop(socket);
    assert!(fleet.run(&["start"], false).contains("install"));

    fleet.run(&["config"], true);
    let file = fleet.root.join("hub.json");
    for (path, mode) in [(&fleet.root, 0o700), (&file, 0o600)] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
    let preview = fleet.run(&["hub", "config", "--show"], true);
    assert!(preview.contains("******") && preview.contains("local"));
    let auth = fleet.config();
    let owner = auth["token"].as_str().unwrap();
    let runner = auth["runners"]["local"].as_str().unwrap();
    assert!(owner.len() == 64 && runner.len() == 64 && owner != runner);
    fleet.run(&["config"], true);
    assert!(fleet.run(&["status"], true).contains(&addr.to_string()));
    fleet.run(&["token"], false);
    fleet.run(&["token", "local"], false);
    assert!(fleet.config() == auth);

    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    fleet.run(&["config"], false);
    assert!(fleet.config() == auth);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();

    fleet.stage_app();
    fs::create_dir_all(fleet.root.join("data")).unwrap();
    let db = fleet.root.join("data/funfleet.sqlite");
    fs::write(&db, b"preserve").unwrap();
    fleet.run(&["uninstall"], false);
    assert!(fleet.root.join("app/funfleet").is_file());
    let version = fleet.root.join("version");
    fs::remove_file(&version).unwrap();
    std::os::unix::fs::symlink(&db, &version).unwrap();
    fleet.check(
        fleet
            .command(&["uninstall"])
            .env("FUNDEPLOY_FUNFLEET_UNINSTALL_YES", "1"),
        false,
    );
    assert!(fleet.root.join("app/funfleet").is_file() && version.is_symlink());
    fs::remove_file(&version).unwrap();
    fleet.uninstall();
    assert_eq!(fs::read(db).unwrap(), b"preserve");
    assert!(fleet.config() == auth);
}

#[test]
fn hub_config_updates_credentials_and_writes_atomically() {
    let fleet = Fleet::new();
    fleet.check(
        fleet
            .command(&["master", "config", "--port", "9910"])
            .args(["--url", "https://hub.example.invalid", "--writes", "true"])
            .args(["--runner", "build", "--owner-from-env"])
            .env("FUNFLEET_TOKEN", TEST_OWNER)
            .env("FUNFLEET_RUNNER_TOKEN", TEST_RUNNER),
        true,
    );
    let saved = fleet.config();
    assert_eq!(saved["port"], 9910);
    assert_eq!(saved["url"], "https://hub.example.invalid");
    assert!(saved["token"] == TEST_OWNER && saved["runners"]["build"] == TEST_RUNNER);
    assert_eq!(saved["writes"].as_bool(), Some(true));
    fleet.run(&["config", "--owner-from-env"], false);
    fleet.check(
        fleet
            .command(&["config", "--port", "9911", "--runner", "other"])
            .env("FUNFLEET_RUNNER_TOKEN", TEST_OWNER),
        false,
    );
    fleet.run(&["config"], true);
    assert!(fleet.config() == saved);

    let add = ["config", "hub", "--runner", "generated"];
    fleet.run(&add, true);
    let generated = fleet.config();
    assert!(generated["runners"]["generated"].as_str().unwrap().len() == 64);
    fleet.run(&add, true);
    assert!(fleet.config() == generated);
    let remove = [
        "hub",
        "config",
        "--remove-runner",
        "build",
        "--writes",
        "false",
    ];
    fleet.run(&remove, true);
    let updated = fleet.config();
    assert!(updated["runners"].get("build").is_none());
    assert!(updated["runners"]["generated"] == generated["runners"]["generated"]);
    assert_eq!(updated["writes"].as_bool(), Some(false));
}

#[test]
fn runner_config_keeps_credentials_private_and_bound_to_their_endpoints() {
    let fleet = Fleet::new();
    let root = fleet.workspace();
    let hub = "https://hub.example.invalid";
    let gateway = "https://gateway.example.invalid";
    let ca = fleet.home.path().join("private-ca.pem");
    fs::write(&ca, "test fixture").unwrap();
    fleet.check(
        fleet
            .command(&["config", "runner", "--hub", hub, "--name", "工作站"])
            .args(["--root", &root, "--parallel", "1"])
            .arg("--ca-cert")
            .arg(&ca)
            .args(["--gateway", gateway, "--model", "test"])
            .env("FUNFLEET_RUNNER_TOKEN", TEST_RUNNER)
            .env("FUNFLEET_RUNNER_CODEX_KEY", TEST_KEY),
        true,
    );
    assert!(!fleet.root.join("hub.json").exists());
    let path = fleet.root.join("runner.json");
    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let preview = fleet.run(&["runner", "config", "--show"], true);
    assert!(preview.contains(hub) && preview.contains("******") && preview.contains(gateway));
    assert!(preview.contains("工作站") && preview.contains("private-ca.pem"));
    let saved = fleet.runner();
    assert_eq!(saved["hub"], hub);
    assert_eq!(saved["name"], "工作站");
    assert_eq!(saved["root"], root);
    assert_eq!(saved["parallel"], 1);
    assert!(saved["token"] == TEST_RUNNER && saved["gateway"]["key"] == TEST_KEY);
    assert_eq!(saved["gateway"]["url"], format!("{gateway}/v1"));
    let change = |url: &str| fleet.command(&["runner", "config", "--hub", url, "--name", "工作站"]);
    let other = "https://other.example.invalid";
    fleet.check(
        change("http://remote.example.invalid").env("FUNFLEET_RUNNER_TOKEN", OTHER_RUNNER),
        false,
    );
    fleet.check(&mut change(other), false);
    fleet.check(
        change(other).env("FUNFLEET_RUNNER_TOKEN", TEST_RUNNER),
        false,
    );
    fleet.run(&["runner", "config", "--gateway", other], false);
    fleet.run(&["runner", "config", "--root", "/"], false);
    assert!(fleet.runner() == saved);
    fleet.check(
        change(other).env("FUNFLEET_RUNNER_TOKEN", OTHER_RUNNER),
        true,
    );
    assert!(fleet.runner()["token"] == OTHER_RUNNER);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    fleet.run(&["runner", "config", "--parallel", "2"], false);
    assert_eq!(fleet.runner()["parallel"], 1);
}

struct ForeignListener(Child);

impl Drop for ForeignListener {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn refuses_to_take_over_an_unrelated_listener() {
    let mut fleet = Fleet::new();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    fleet.port = Some(addr.port());
    fleet.run(&["config"], true);
    fleet.stage_app();
    // 由独立子进程持有套接字，避免测试进程本身受父进程保护而漏测。
    let mut other = ForeignListener(
        Command::new("/bin/sleep")
            .env_clear()
            .arg("60")
            .stdin(OwnedFd::from(socket))
            .spawn()
            .unwrap(),
    );
    for action in ["start", "run", "stop", "restart"] {
        let output = fleet.run(&[action], false);
        assert!(
            output.contains(&addr.port().to_string()),
            "{action}: {output}"
        );
        assert!(other.0.try_wait().unwrap().is_none());
        assert!(TcpStream::connect(addr).is_ok());
        assert!(!fleet.root.join("run/hub.pid").exists());
    }
    // PID 文件过期并指向另一个进程时也必须拒绝停止。
    let pid_file = fleet.root.join("run/hub.pid");
    fs::write(&pid_file, other.0.id().to_string()).unwrap();
    fleet.run(&["stop"], false);
    assert!(other.0.try_wait().unwrap().is_none());
    fs::remove_file(pid_file).unwrap();
}

fn argv(pid: u32) -> String {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let mut system = System::new();
    let id = Pid::from_u32(pid);
    let fields = ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[id]), false, fields);
    system
        .process(id)
        .unwrap()
        .cmd()
        .join(std::ffi::OsStr::new("\0"))
        .into_string()
        .unwrap()
}

fn check_runner_registration(fleet: &Fleet, http: &ureq::Agent, auth: &Value) {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    let url = format!("http://{addr}");
    let port = addr.port().to_string();
    fleet.run(&["hub", "config", "--port", &port, "--url", &url], true);
    drop(socket);
    fleet.run(&["master", "start"], true);
    let root = fleet.workspace();
    fleet.check(
        fleet
            .command(&["runner", "config", "--hub", &url, "--name", "local"])
            .args(["--root", &root, "--parallel", "1"]),
        true,
    );
    assert!(fleet.runner()["token"] == auth["runners"]["local"]);

    // 仅响应 Runner 的版本探测。拒绝发送模型请求，也不接受 Hub 凭据。
    let codex = fleet.home.path().join("codex");
    fs::write(
        &codex,
        r#"#!/bin/sh
[ "$#" = 1 ] && [ "$1" = --version ] || exit 2
[ -z "$FUNFLEET_TOKEN$FUNFLEET_RUNNERS$FUNFLEET_RUNNER_TOKEN" ] || exit 3
if [ ! -f "$HOME/codex-probed" ]; then
    /bin/sleep 60 </dev/null >/dev/null 2>&1 &
    echo "$!" > "$HOME/codex-probed"
fi
echo 'codex-cli 0.154.0'
"#,
    )
    .unwrap();
    fs::set_permissions(codex, fs::Permissions::from_mode(0o700)).unwrap();
    fleet.run(&["runner", "start"], true);
    let pid = fleet.pid("runner");
    fleet.run(&["runner", "start"], true);
    assert_eq!(pid, fleet.pid("runner"));
    let argv = argv(pid);
    no_secrets(auth, &argv);
    assert!(argv.split('\0').any(|arg| arg == "runner"));
    assert!(argv.split('\0').any(|arg| arg == root));
    let runner = format!("PID {pid}");
    assert!(fleet.run(&["runner", "status"], true).contains(&runner));
    let all = fleet.run(&["status"], true);
    assert!(all.contains(&runner) && all.contains(&addr.to_string()));

    let owner = auth["token"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let data: Value = http
            .get(&format!("{url}/api/v1/fleet"))
            .set("Connection", "close")
            .set("Authorization", &format!("Bearer {owner}"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        no_secrets(auth, &data.to_string());
        assert_eq!(data["sessions"], serde_json::json!([]));
        let machines = data["machines"].as_array().unwrap();
        if let [machine] = machines.as_slice() {
            assert_eq!(machine["name"], "local");
            assert_eq!(machine["online"], 1);
            assert_eq!(machine["project"], 1);
            assert_eq!(machine["agents"], serde_json::json!(["codex"]));
            assert_eq!(machine["workspaces"], serde_json::json!(["default"]));
            assert!(fleet.home.path().join("codex-probed").is_file());
            break;
        }
        assert!(Instant::now() < deadline, "未等到唯一的 Runner 注册");
        std::thread::sleep(Duration::from_millis(100));
    }
    let child = fs::read_to_string(fleet.home.path().join("codex-probed"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(fundeploy::common::proc::is_alive(child));
    fleet.run(&["runner", "stop"], true);
    assert!(!fundeploy::common::proc::is_alive(child));
    let pid_file = fleet.root.join("run/runner.pid");
    assert!(!pid_file.exists());
    // 两个角色来自同一可执行文件，陈旧的 Runner 记录不能导致 Hub 被停掉。
    fs::write(&pid_file, fleet.pid("hub").to_string()).unwrap();
    fleet.run(&["runner", "stop"], false);
    fs::remove_file(pid_file).unwrap();
    assert_eq!(
        http.get(&format!("{url}/health")).call().unwrap().status(),
        200
    );
    fleet.run(&["hub", "stop"], true);
    assert!(TcpStream::connect(addr).is_err());
    no_secrets(
        auth,
        &fs::read_to_string(fleet.root.join("log/runner.log")).unwrap(),
    );
}

#[test]
#[ignore = "在独立作业运行 FunFleet 发行包或已校验的 macOS 候选包"]
fn github_release_hub_lifecycle() {
    let fleet = Fleet::new();
    let addr = SocketAddr::from(([127, 0, 0, 1], 8820));
    drop(TcpListener::bind(addr).expect("独立作业需要空闲的默认端口 8820"));
    let version = std::env::var("FUNFLEET_TEST_VERSION").unwrap_or_else(|_| {
        if cfg!(target_os = "macos") {
            "0.2.0".into()
        } else {
            "0.1.0".into()
        }
    });
    if let Some(package) = std::env::var_os("FUNFLEET_TEST_ARCHIVE") {
        let path = PathBuf::from(package);
        fleet.run(&["config"], true);
        let app = fleet.root.join("app");
        fundeploy::common::archive::untar_gz(&path, &app, 0).unwrap();
        fundeploy::common::archive::make_executable(&app.join("funfleet")).unwrap();
        fs::write(fleet.root.join("version"), &version).unwrap();
    } else {
        fleet.run(&["install", "--version", &version], true);
    }
    assert!(fleet.root.join("app/funfleet").is_file());
    assert!(fleet.root.join("app/web/index.html").is_file());
    let auth = fleet.config();
    let owner = auth["token"].as_str().unwrap();
    let runner = auth["runners"]["local"].as_str().unwrap();
    fleet.run(&["start"], true);
    let first = fleet.pid("hub");
    assert_eq!(
        fleet
            .root
            .join("data")
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    fleet.run(&["start"], true);
    assert_eq!(first, fleet.pid("hub"));
    let status = fleet.run(&["status"], true);
    assert!(status.contains(&version) && status.contains(&addr.to_string()));
    let argv = argv(first);
    no_secrets(&auth, &argv);
    assert!(argv.split('\0').any(|arg| arg == "hub"));
    // 若监听 0.0.0.0，此处无法在另一个回环地址绑定同一端口。
    #[cfg(target_os = "linux")]
    assert!(TcpListener::bind(("127.0.0.2", addr.port())).is_ok());
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("/usr/sbin/lsof")
            .args([
                "-nP",
                "-a",
                "-p",
                &first.to_string(),
                "-iTCP",
                "-sTCP:LISTEN",
                "-Fn",
            ])
            .output()
            .unwrap();
        let listeners = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            listeners
                .lines()
                .filter(|l| l.starts_with('n'))
                .collect::<Vec<_>>(),
            [format!("n{addr}")]
        );
    }

    let http = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(5))
        .build();
    let get = |path: &str| {
        http.get(&format!("http://{addr}{path}"))
            .set("Connection", "close")
    };
    let health = || {
        let data: Value = get("/health").call().unwrap().into_json().unwrap();
        assert_eq!(data["status"], "ok");
        assert_eq!(data["protocolVersion"], 1);
        data["hubId"].as_str().unwrap().to_owned()
    };
    let id = health();
    let html = get("/").call().unwrap().into_string().unwrap();
    assert!(html.contains("FunFleet") && html.contains("flutter_bootstrap.js"));
    no_secrets(&auth, &html);
    assert_eq!(get("/flutter_bootstrap.js").call().unwrap().status(), 200);
    for path in ["/hub.json", "/funfleet.sqlite"] {
        assert!(matches!(get(path).call(), Err(ureq::Error::Status(404, _))));
    }
    let endpoint = "/api/v1/fleet";
    let authorized = |token: &str| get(endpoint).set("Authorization", &format!("Bearer {token}"));
    for request in [get(endpoint), authorized(runner)] {
        assert!(matches!(request.call(), Err(ureq::Error::Status(401, _))));
    }
    let snapshot = || {
        let data: Value = authorized(owner).call().unwrap().into_json().unwrap();
        no_secrets(&auth, &data.to_string());
        assert_eq!(data["owner"].as_bool(), Some(true));
        assert_eq!(data["machines"], serde_json::json!([]));
        assert_eq!(data["writesEnabled"].as_bool(), Some(false));
    };
    snapshot();
    fleet.run(&["restart"], true);
    assert_ne!(first, fleet.pid("hub"));
    assert_eq!(id, health());
    snapshot();
    fleet.run(&["stop"], true);
    assert!(!fleet.root.join("run/hub.pid").exists());
    assert!(TcpStream::connect(addr).is_err());
    check_runner_registration(&fleet, &http, &auth);
    no_secrets(
        &auth,
        &fs::read_to_string(fleet.root.join("log/hub.log")).unwrap(),
    );
    let db = fleet.root.join("data/funfleet.sqlite");
    let saved = fs::read(&db).unwrap();
    assert!(saved.starts_with(b"SQLite format 3\0"));
    let hub_config = fleet.config();
    let runner_config = fleet.runner();
    assert!(hub_config["token"] == auth["token"] && hub_config["runners"] == auth["runners"]);
    fleet.uninstall();
    assert!(fleet.config() == hub_config && fleet.runner() == runner_config);
    assert!(fs::read(db).unwrap() == saved);
}
