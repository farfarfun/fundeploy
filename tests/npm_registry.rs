#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct MockNpmEnv {
    dir: tempfile::TempDir,
    log: PathBuf,
    installed_file: PathBuf,
    port: u16,
}

impl MockNpmEnv {
    fn new(tool: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let installed_file = dir.path().join("installed_version");
        let bin = dir.path().join(tool);
        let is_pnpm = tool == "pnpm";

        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$FUNDEPLOY_TEST_NPM_LOG"
if [ -n "${{npm_config_allow_remote:-}}" ]; then
    printf 'ENV npm_config_allow_remote=%s\n' "$npm_config_allow_remote" >> "$FUNDEPLOY_TEST_NPM_LOG"
fi
case "$1" in
    config)
        [ "$2" = 'get' ] || exit 90
        case "$3" in
            @farfarfun:registry)
                printf '%s\n' "$FUNDEPLOY_TEST_NPM_REGISTRY"
                ;;
            registry)
                printf '%s\n' "${{FUNDEPLOY_TEST_DEFAULT_REGISTRY:-https://registry.npmjs.org/}}"
                ;;
            *) exit 90 ;;
        esac
        ;;
    ls)
        ver=""
        if [ -f "$FUNDEPLOY_TEST_INSTALLED_FILE" ]; then
            read -r ver < "$FUNDEPLOY_TEST_INSTALLED_FILE" || true
        fi
        if [ -z "$ver" ]; then
            if {is_pnpm}; then
                printf '[{{"dependencies":{{}}}}]\n'
            else
                printf '{{"dependencies":{{}}}}\n'
            fi
        else
            if {is_pnpm}; then
                printf '[{{"dependencies":{{"@farfarfun/farfarfun-web":{{"version":"%s"}}}}}}]\n' "$ver"
            else
                printf '{{"dependencies":{{"@farfarfun/farfarfun-web":{{"version":"%s"}}}}}}\n' "$ver"
            fi
        fi
        ;;
    view)
        [ "$4 $5" = '--registry https://private.example/npm/' ] || exit 91
        case "$3" in
            version)
                case "$2" in
                    ?*@*) printf '%s\n' "${{2##*@}}" ;;
                    *) printf '%s\n' "${{FUNDEPLOY_TEST_LATEST_VERSION:-0.1.9}}" ;;
                esac
                ;;
            dist.tarball)
                ver="${{2##*@}}"
                case "${{FUNDEPLOY_TEST_TARBALL_MODE:-https}}" in
                    http)
                        printf 'http://private.example/npm/@farfarfun/farfarfun-web/-/@farfarfun/farfarfun-web-%s.tgz\n' "$ver"
                        ;;
                    https)
                        printf 'https://private.example/npm/@farfarfun/farfarfun-web/-/@farfarfun/farfarfun-web-%s.tgz\n' "$ver"
                        ;;
                    untrusted)
                        printf 'http://untrusted.example/npm/@farfarfun/farfarfun-web/-/@farfarfun/farfarfun-web-%s.tgz\n' "$ver"
                        ;;
                    none)
                        exit 1
                        ;;
                esac
                ;;
            *) exit 91 ;;
        esac
        ;;
    install|add)
        [ "$4 $5" = '--registry https://private.example/npm/' ] || exit 92
        if [ "${{FUNDEPLOY_TEST_FAIL_INSTALL:-0}}" = "1" ]; then
            printf 'simulated tarball fetch failed\n' >&2
            exit 1
        fi
        if [ -n "${{FUNDEPLOY_TEST_FORCE_INSTALLED_VERSION:-}}" ]; then
            printf '%s' "$FUNDEPLOY_TEST_FORCE_INSTALLED_VERSION" > "$FUNDEPLOY_TEST_INSTALLED_FILE"
        else
            target="$3"
            case "$target" in
                *.tgz)
                    base="${{target##*-}}"
                    ver="${{base%.tgz}}"
                    printf '%s' "$ver" > "$FUNDEPLOY_TEST_INSTALLED_FILE"
                    ;;
                ?*@*)
                    printf '%s' "${{target##*@}}" > "$FUNDEPLOY_TEST_INSTALLED_FILE"
                    ;;
            esac
        fi
        ;;
    *) exit 93 ;;
esac
"#,
            is_pnpm = if is_pnpm { "true" } else { "false" }
        );

        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        Self {
            dir,
            log,
            installed_file,
            port,
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn run_farfarfun_web(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fundeploy"));
        command.args(["service", "farfarfun-web"]);
        command.args(args);
        command
            .env("PATH", self.path())
            .env_remove("npm_config_registry")
            .env_remove("NPM_CONFIG_REGISTRY")
            .env_remove("npm_config_allow_remote")
            .env_remove("FARFARFUN_WEB_FRONTEND_VERSION")
            .env_remove("FARFARFUN_WEB_FRONTEND_PACKAGE")
            .env("FARFARFUN_WEB_FRONTEND_HOST", "127.0.0.1")
            .env("FARFARFUN_WEB_FRONTEND_PORT", self.port.to_string())
            .env("FUNDEPLOY_TEST_NPM_LOG", &self.log)
            .env("FUNDEPLOY_TEST_INSTALLED_FILE", &self.installed_file)
            .env(
                "FUNDEPLOY_TEST_NPM_REGISTRY",
                "https://private.example/npm/",
            );
        for (k, v) in extra_env {
            command.env(k, v);
        }
        command.output().unwrap()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn installed(&self) -> Option<String> {
        std::fs::read_to_string(&self.installed_file).ok()
    }
}

#[test]
fn farfarfun_website_uses_the_scoped_package_and_registry() {
    for tool in ["npm", "pnpm"] {
        for action in ["install", "upgrade", "rollback", "missing-registry"] {
            let env = MockNpmEnv::new(tool);
            let args: &[&str] = match action {
                "rollback" => &["rollback", "0.1.8"],
                "missing-registry" => &["install"],
                _ => &[action],
            };
            let extra = if action == "missing-registry" {
                vec![("FUNDEPLOY_TEST_NPM_REGISTRY", "undefined")]
            } else {
                vec![("FUNDEPLOY_TEST_TARBALL_MODE", "https")]
            };
            let output = env.run_farfarfun_web(args, &extra);
            let calls = env.calls();
            let install = if tool == "pnpm" { "add" } else { "install" };
            if action == "missing-registry" {
                assert!(!output.status.success());
                assert!(String::from_utf8_lossy(&output.stderr).contains("@farfarfun:registry"));
                assert!(!calls.contains(&format!("{install} -g")), "{calls}");
                continue;
            }
            assert!(output.status.success(), "{tool} {action}: {output:?}");
            assert_eq!(
                calls.lines().filter(|l| l.starts_with("ls -g ")).count(),
                2,
                "{calls}"
            );
            let version = if action == "rollback" {
                "0.1.8"
            } else {
                "0.1.9"
            };
            let query = if action == "rollback" {
                "@farfarfun/farfarfun-web@0.1.8"
            } else {
                "@farfarfun/farfarfun-web"
            };
            assert!(
                calls.contains(&format!(
                    "view {query} version --registry https://private.example/npm/"
                )),
                "{calls}"
            );
            assert!(
                calls.contains(&format!(
                    "{install} -g @farfarfun/farfarfun-web@{version} --registry https://private.example/npm/"
                )),
                "{calls}"
            );
            assert_eq!(env.installed().as_deref(), Some(version));
            assert!(!calls.contains("config set"), "{calls}");
        }
    }
}

#[test]
fn uninstall_failure_returns_nonzero() {
    let env = MockNpmEnv::new("npm");
    std::fs::write(&env.installed_file, "0.1.8").unwrap();
    let output = env.run_farfarfun_web(
        &["uninstall"],
        &[("FUNDEPLOY_FARFARFUN_WEB_UNINSTALL_YES", "1")],
    );
    assert!(env.calls().contains("uninstall -g"));
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("已卸载"));
}

#[test]
fn trusted_http_tarball_is_rewritten_to_https_for_install_upgrade_and_rollback() {
    for tool in ["npm", "pnpm"] {
        for action in ["install", "upgrade", "rollback"] {
            let env = MockNpmEnv::new(tool);
            let args: &[&str] = match action {
                "rollback" => &["rollback", "0.1.24"],
                _ => &[action],
            };
            let output = env.run_farfarfun_web(
                args,
                &[
                    ("FUNDEPLOY_TEST_TARBALL_MODE", "http"),
                    ("FUNDEPLOY_TEST_LATEST_VERSION", "0.1.25"),
                ],
            );
            let calls = env.calls();
            let install = if tool == "pnpm" { "add" } else { "install" };
            assert!(output.status.success(), "{tool} {action}: {output:?}");

            let version = if action == "rollback" {
                "0.1.24"
            } else {
                "0.1.25"
            };
            let https_tarball = format!(
                "https://private.example/npm/@farfarfun/farfarfun-web/-/@farfarfun/farfarfun-web-{version}.tgz"
            );
            assert!(
                calls.contains(&format!(
                    "view @farfarfun/farfarfun-web@{version} dist.tarball --registry https://private.example/npm/"
                )),
                "{calls}"
            );
            assert!(
                calls.contains(&format!(
                    "{install} -g {https_tarball} --registry https://private.example/npm/"
                )),
                "{calls}"
            );
            assert!(
                !calls.contains(&format!("{install} -g http://")),
                "never install via http tarball: {calls}"
            );
            if tool == "npm" {
                assert!(
                    calls.contains("ENV npm_config_allow_remote=all"),
                    "npm should enable allow-remote for rewritten https tarball: {calls}"
                );
            }
            assert_eq!(env.installed().as_deref(), Some(version));
        }
    }
}

#[test]
fn untrusted_third_party_http_tarball_is_not_rewritten() {
    for tool in ["npm", "pnpm"] {
        let env = MockNpmEnv::new(tool);
        let output = env.run_farfarfun_web(
            &["upgrade"],
            &[
                ("FUNDEPLOY_TEST_TARBALL_MODE", "untrusted"),
                ("FUNDEPLOY_TEST_LATEST_VERSION", "0.1.25"),
            ],
        );
        let calls = env.calls();
        let install = if tool == "pnpm" { "add" } else { "install" };
        assert!(output.status.success(), "{tool}: {output:?}");
        assert!(
            calls.contains(&format!(
                "{install} -g @farfarfun/farfarfun-web@0.1.25 --registry https://private.example/npm/"
            )),
            "{calls}"
        );
        assert!(
            !calls.contains("https://untrusted.example/"),
            "must not rewrite arbitrary third-party host: {calls}"
        );
        assert_eq!(env.installed().as_deref(), Some("0.1.25"));
    }
}

#[test]
fn download_failure_and_version_mismatch_fail_clearly() {
    for tool in ["npm", "pnpm"] {
        // 1. 下载失败：命令必须失败，不能报告升级成功
        let env = MockNpmEnv::new(tool);
        let output = env.run_farfarfun_web(
            &["upgrade"],
            &[
                ("FUNDEPLOY_TEST_TARBALL_MODE", "http"),
                ("FUNDEPLOY_TEST_LATEST_VERSION", "0.1.25"),
                ("FUNDEPLOY_TEST_FAIL_INSTALL", "1"),
            ],
        );
        assert!(
            !output.status.success(),
            "{tool} should fail on download error"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stdout.contains("升级完成"), "{stdout}");
        assert!(
            stderr.contains("安装失败") || stderr.contains("命令失败"),
            "{stderr}"
        );

        // 2. 安装后版本不一致：升级与回滚都必须报错
        for action in [&["upgrade"][..], &["rollback", "0.1.24"][..]] {
            let env = MockNpmEnv::new(tool);
            let output = env.run_farfarfun_web(
                action,
                &[
                    ("FUNDEPLOY_TEST_TARBALL_MODE", "http"),
                    ("FUNDEPLOY_TEST_LATEST_VERSION", "0.1.25"),
                    ("FUNDEPLOY_TEST_FORCE_INSTALLED_VERSION", "0.1.20"),
                ],
            );
            assert!(
                !output.status.success(),
                "{tool} {action:?} should fail on version mismatch"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("版本不一致"), "{stderr}");
        }
    }
}

#[test]
fn running_service_upgrade_failure_reports_recovery_hint() {
    let env = MockNpmEnv::new("pnpm");
    let stop_log = env.path().join("stop_calls");
    let cli = env.path().join("farfarfun-web");
    let pid_file = env.path().join("server.pid");
    let server = Command::new("/bin/sh")
        .args([
            "-c",
            &format!(
                "python3 -c 'import socket, time; s=socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind((\"127.0.0.1\", {})); s.listen(16); time.sleep(30)' & echo $! > '{}' ; wait",
                env.port,
                pid_file.display()
            ),
        ])
        .spawn()
        .unwrap();
    let _server_guard = KillOnDrop(server);

    // 等待端口就绪
    for _ in 0..50 {
        if std::net::TcpStream::connect(("127.0.0.1", env.port)).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", env.port)).is_ok(),
        "mock server should listen on port {}",
        env.port
    );

    std::fs::write(
        &cli,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1 $2\" = 'server stop' ] && [ -f '{}' ]; then\n    read -r pid < '{}'\n    kill \"$pid\" 2>/dev/null || true\nfi\nexit 0\n",
            stop_log.display(),
            pid_file.display(),
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();

    let output = env.run_farfarfun_web(
        &["upgrade"],
        &[
            ("FUNDEPLOY_TEST_TARBALL_MODE", "http"),
            ("FUNDEPLOY_TEST_LATEST_VERSION", "0.1.25"),
            ("FUNDEPLOY_TEST_FAIL_INSTALL", "1"),
        ],
    );
    assert!(
        !output.status.success(),
        "upgrade must fail on download error"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("换包失败，而服务已经被停掉了"),
        "should preserve stopped-service recovery hint: {stderr}"
    );
    assert!(
        stderr.contains("fundeploy service farfarfun-web start"),
        "should suggest start command: {stderr}"
    );
    let stops = std::fs::read_to_string(&stop_log).unwrap_or_default();
    assert!(stops.contains("server stop"), "{stops}");
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
