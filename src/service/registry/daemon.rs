//! GitHub Release 二进制那一族（进程由 fundeploy 托管）的服务声明。

use anyhow::Result;
use std::path::PathBuf;

use crate::common::env::{expand_tilde, home, opt as env_opt, port as env_port, str_or as env_str};
use crate::common::platform::{self, Platform};
use crate::common::port;
use crate::service::config;
use crate::service::daemon::{self, DaemonSpec, Github, Proc};
use crate::ui;

// ---------------------------------------------------------------- new-api

/// new-api 自己要守着，而且端口最终由它读的 `.env` 说了算。
pub struct NewApi {
    spec: DaemonSpec,
}

pub(in crate::service) const NEW_API_DEFAULT_PORT: u16 = 8801;

pub(in crate::service) fn new_api_saved_port(data: &std::path::Path) -> Option<u16> {
    env_file_value(&data.join(".env"), "PORT")
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|&p| p > 0)
}

pub(in crate::service) fn new_api() -> NewApi {
    let home = env_opt("NEW_API_SERVICE_HOME")
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home().join("opt/new-api"));
    let data = home.join("data");
    let configured_port = if env_opt("NEW_API_FORCE_SCRIPT_PORT").as_deref() == Some("1") {
        None
    } else {
        new_api_saved_port(&data)
    };
    let port = configured_port.unwrap_or_else(|| env_port("NEW_API_PORT", NEW_API_DEFAULT_PORT));
    let host = env_str("NEW_API_HOST", "127.0.0.1");

    // 上游给三种附件，macOS 不分架构。
    let asset = |tag: &str, p: Platform| {
        let ver = tag.trim_start_matches(['v', 'V']);
        match (p.os, p.arch) {
            (platform::Os::MacOs, _) => format!("new-api-macos-v{ver}"),
            (platform::Os::Linux, platform::Arch::Aarch64) => format!("new-api-arm64-v{ver}"),
            (platform::Os::Linux, platform::Arch::X86_64) => format!("new-api-v{ver}"),
        }
    };

    // 必须在数据目录里跑：上游启动时执行 godotenv.Load(".env")，走的是相对路径。
    let mut proc = Proc::new("main", "new-api", "new-api", &host, port, data.clone());

    // godotenv 不覆盖已存在的环境变量。有 .env 就把 PORT 让给它，同时从继承环境里
    // 删掉 PORT——操作者 shell 里 export 过一个，.env 那行就白写了，而且没人报错。
    proc = if configured_port.is_some() {
        proc.unset("PORT")
    } else {
        proc.env("PORT", port.to_string())
    };

    let spec = DaemonSpec::new(
        "new-api",
        "new-api 中转网关",
        home,
        Github {
            repo: env_str("NEW_API_GITHUB_REPO", "QuantumNous/new-api"),
            asset: Box::new(asset),
            // 附件是裸二进制，没有归档可剥。
            strip: 0,
            binary_name: "new-api".into(),
            scan: 40,
        },
        vec![proc],
    )
    .entry(port::http_url(&host, port))
    .note("SQL_DSN 等配置写在 data/.env 里，它的 PORT 优先于 NEW_API_PORT。");

    NewApi { spec }
}

impl daemon::Daemon for NewApi {
    fn spec(&self) -> &DaemonSpec {
        &self.spec
    }
}

/// 从 `KEY=VALUE` 风格的文件里取一个值。取最后一条，和 shell 里重复赋值的语义一致。
pub(in crate::service) fn env_file_value(path: &std::path::Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .rev()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let line = line
                .strip_prefix("export")
                .filter(|r| r.starts_with(char::is_whitespace))
                .map_or(line, str::trim_start);
            let (k, v) = line.split_once('=')?;
            (k.trim() == key).then(|| parse_env_rhs(v))
        })
        .find(|v| !v.is_empty())
}

/// 解析 `.env` 右值：支持引号内的 `#` 不被截断，也支持不带引号时的行尾 `#` 注释。
fn parse_env_rhs(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('"') {
        if let Some((quoted, _)) = rest.split_once('"') {
            return quoted.to_string();
        }
    }
    if let Some(rest) = s.strip_prefix('\'') {
        if let Some((quoted, _)) = rest.split_once('\'') {
            return quoted.to_string();
        }
    }
    s.split('#').next().unwrap_or("").trim().to_string()
}

// ---------------------------------------------------------------- code-server

pub(super) fn code_server() -> DaemonSpec {
    let saved = crate::service::settings::Settings::load("code-server");
    let workspace = home();
    let home = env_opt("CODE_SERVER_SERVICE_HOME")
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| workspace.join("opt/code-server"));
    let host = saved.text("CODE_SERVER_HOST", "127.0.0.1");
    let port = saved.port("CODE_SERVER_PORT", 8803);
    let bind_addr = match host.parse::<std::net::IpAddr>() {
        Ok(ip) => std::net::SocketAddr::new(ip, port).to_string(),
        Err(_) => format!("{host}:{port}"),
    };

    let asset = |tag: &str, p: Platform| {
        let ver = tag.trim_start_matches(['v', 'V']);
        format!(
            "code-server-{ver}-{}-{}.tar.gz",
            p.os.macos_style(),
            p.arch.go()
        )
    };

    // 工作区就是家目录：code-server 打开的是 cwd，装在 opt 下不代表要在那儿写代码。
    let mut proc = Proc::new(
        "main",
        "code-server",
        "bin/code-server",
        &host,
        port,
        workspace,
    )
    .args(vec!["--bind-addr".into(), bind_addr]);
    // 走环境变量而不是命令行：/proc/<pid>/cmdline 是全机可读的。
    if let Some(pw) = saved.opt("PASSWORD") {
        proc = proc.env("PASSWORD", pw);
    }

    DaemonSpec::new(
        "code-server",
        "浏览器里的 VS Code",
        home,
        Github {
            repo: env_str("CODE_SERVER_GITHUB_REPO", "coder/code-server"),
            asset: Box::new(asset),
            // 归档里是 code-server-<版本>-<平台>/ 一层壳，剥掉它安装路径才不随版本变。
            strip: 1,
            binary_name: "code-server".into(),
            scan: 20,
        },
        vec![proc],
    )
    .entry(port::http_url(&host, port))
    .note("没设 PASSWORD 的话，登录密码在首次启动的日志里（log/main.log）。")
}

// ---------------------------------------------------------------- sub2api

/// sub2api 要在启动前把环境变量文件和示例配置放好。
pub struct Sub2Api {
    spec: DaemonSpec,
}

pub(in crate::service) fn sub2api() -> Sub2Api {
    let home = env_opt("SUB2API_SERVICE_HOME")
        .map(|s| expand_tilde(&s))
        .unwrap_or_else(|| home().join("opt/sub2api"));
    let data = home.join("data");
    let env_file = data.join("sub2api.env");

    // 优先级：显式环境变量 > 环境变量文件 > 默认值。
    // 默认绑 127.0.0.1 而不是 0.0.0.0 是刻意的：这里存着上游渠道的 key 和用户
    // token，默认对外开等于把它们挂到公网上。
    let host = env_opt("SUB2API_HOST")
        .or_else(|| env_file_value(&env_file, "SERVER_HOST"))
        .unwrap_or_else(|| "127.0.0.1".into());
    let port = env_opt("SUB2API_PORT")
        .or_else(|| env_file_value(&env_file, "SERVER_PORT"))
        .and_then(|v| v.parse().ok())
        .filter(|&x: &u16| x > 0)
        .unwrap_or(8802);

    let asset = |tag: &str, p: Platform| {
        let ver = tag.trim_start_matches(['v', 'V']);
        format!("sub2api_{ver}_{}_{}.tar.gz", p.os.go(), p.arch.go())
    };

    // 归档里是 sub2api + deploy/ 平铺在根上，没有壳要剥；在 app/ 下跑，
    // 上游才找得到同级的 deploy/。
    let mut proc = Proc::new("main", "sub2api", "sub2api", &host, port, home.join("app"))
        .env("DATA_DIR", data.to_string_lossy().into_owned())
        .env("SERVER_HOST", &host)
        .env("SERVER_PORT", port.to_string())
        .env("RUN_MODE", env_str("SUB2API_RUN_MODE", "simple"))
        .env("SIMPLE_MODE_CONFIRM", "true")
        .env("GIN_MODE", "release");

    for key in crate::service::settings::sub2api_keys() {
        if env_opt(key).is_none() {
            if let Some(value) = env_file_value(&env_file, key) {
                proc = proc.env(key, value);
            }
        }
    }
    let spec = DaemonSpec::new(
        "sub2api",
        "sub2api 订阅转 API",
        home,
        Github {
            repo: env_str("SUB2API_GITHUB_REPO", "Wei-Shaw/sub2api"),
            asset: Box::new(asset),
            strip: 0,
            binary_name: "sub2api".into(),
            scan: 30,
        },
        vec![proc],
    )
    .entry(port::http_url(&host, port))
    .note("库地址、JWT 密钥、管理员口令写在 data/sub2api.env 里。");

    Sub2Api { spec }
}

impl Sub2Api {
    fn env_file(&self) -> PathBuf {
        self.spec.data_dir().join("sub2api.env")
    }

    /// 放一份注释掉的环境变量模板。
    ///
    /// 整份注释掉等于「这台机器没有特殊配置」。这里面该填什么库、什么口令不是
    /// 安装脚本能替人决定的，写个默认值进去只会让人在连错库之后才发现。
    fn seed_env_file(&self) -> Result<()> {
        let path = self.env_file();
        let body = "# sub2api 的运行环境变量，由 fundeploy 生成。整份是注释，去掉 # 即生效。\n\
                    # 这个文件会被 sub2api 读走，权限是 0600——里面放的是口令和密钥。\n\
                    # 监听地址由 fundeploy 的 SUB2API_HOST / SUB2API_PORT 决定，\n\
                    # 没设时才回落到这里的 SERVER_HOST / SERVER_PORT。\n\
                    #\n\
                    # SERVER_HOST=127.0.0.1\n\
                    # SERVER_PORT=8802\n\
                    # DATABASE_HOST=127.0.0.1\n\
                    # DATABASE_PORT=5432\n\
                    # DATABASE_USER=postgres\n\
                    # DATABASE_PASSWORD=\n\
                    # DATABASE_NAME=sub2api\n\
                    # REDIS_HOST=127.0.0.1\n\
                    # REDIS_PORT=6379\n\
                    # REDIS_PASSWORD=\n\
                    # JWT_SECRET=换成一串随机值\n\
                    # TOTP_ENCRYPTION_KEY=换成一串随机值\n\
                    # ADMIN_EMAIL=admin@sub2api.local\n\
                    # ADMIN_PASSWORD=换掉我\n";
        match config::write_if_absent(&path, body) {
            Ok(true) => ui::step(format!("已生成 {}（库地址和口令写这里）", path.display())),
            Ok(false) => {}
            Err(e) => ui::warn(format!("{e}（库地址和口令要写在这里）")),
        }
        Ok(())
    }
}

impl daemon::Daemon for Sub2Api {
    fn spec(&self) -> &DaemonSpec {
        &self.spec
    }

    fn ensure_config(&self) -> Result<()> {
        self.seed_env_file()
    }

    fn post_install(&self) -> Result<()> {
        self.seed_env_file()?;
        // 上游把一份完整的示例配置打在 deploy/ 里，放到 data/ 下人才找得到；
        // app/ 每次升级会被整个换掉，留在那儿等于没留。
        let from = self.spec.app_dir().join("deploy/config.example.yaml");
        let to = self.spec.data_dir().join("config.example.yaml");
        if from.is_file() && !to.exists() {
            if let Err(e) = std::fs::copy(&from, &to) {
                ui::warn(format!("复制示例配置失败: {e}"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn 排队() -> std::sync::MutexGuard<'static, ()> {
        crate::common::env::test_env::EnvGuard::lock()
    }

    #[test]
    fn new_api_按平台拼附件名() {
        let _排队 = 排队();
        // 三种附件名互不相同，而且 macOS 不分架构——拼错了就是 404。
        let s = new_api().spec;
        let cases = [
            (
                platform::Os::Linux,
                platform::Arch::X86_64,
                "new-api-v0.12.6",
            ),
            (
                platform::Os::Linux,
                platform::Arch::Aarch64,
                "new-api-arm64-v0.12.6",
            ),
            (
                platform::Os::MacOs,
                platform::Arch::Aarch64,
                "new-api-macos-v0.12.6",
            ),
        ];
        for (os, arch, want) in cases {
            assert_eq!((s.source.asset)("v0.12.6", Platform { os, arch }), want);
        }
    }

    #[test]
    fn code_server_监听_ipv6_时保留通配地址并加方括号() {
        let _env = crate::common::env::test_env::EnvGuard::set(&[
            ("CODE_SERVER_HOST", Some("::")),
            ("CODE_SERVER_PORT", Some("18803")),
        ]);
        assert_eq!(code_server().procs[0].args, ["--bind-addr", "[::]:18803"]);
    }

    #[test]
    fn code_server_和_sub2api_的附件名各按各家的写法() {
        let _排队 = 排队();
        let p = Platform {
            os: platform::Os::MacOs,
            arch: platform::Arch::Aarch64,
        };
        // code-server 用 macos-arm64，sub2api 用 darwin_arm64。
        assert_eq!(
            (code_server().source.asset)("v4.112.0", p),
            "code-server-4.112.0-macos-arm64.tar.gz"
        );
        assert_eq!(
            (sub2api().spec.source.asset)("v0.1.144", p),
            "sub2api_0.1.144_darwin_arm64.tar.gz"
        );
    }

    #[test]
    fn new_api_有_env_时把端口让给它() {
        let _排队 = 排队();
        // godotenv 不覆盖已存在的环境变量，所以这时必须把 PORT 从环境里删掉，
        // 否则操作者 shell 里 export 过的那个会静默压住 .env 里的配置。
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::write(dir.path().join("data/.env"), "PORT=9999\n").unwrap();
        std::env::set_var("NEW_API_SERVICE_HOME", dir.path());

        let s = new_api();
        assert_eq!(s.spec.procs[0].env, [("PORT".to_string(), None)]);
        assert_eq!(
            daemon::Daemon::effective_port(&s, &s.spec.procs[0]),
            9999,
            ".env 里的 PORT 才是真正生效的那个"
        );

        assert_eq!(daemon::boxed(s).ports(), [9999]);
        std::env::set_var("NEW_API_FORCE_SCRIPT_PORT", "1");
        assert_eq!(daemon::boxed(new_api()).ports(), [8801]);
        std::env::remove_var("NEW_API_FORCE_SCRIPT_PORT");
        std::env::remove_var("NEW_API_SERVICE_HOME");
    }

    #[test]
    fn new_api_没有_env_时自己注入端口() {
        let _排队 = 排队();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("NEW_API_SERVICE_HOME", dir.path());

        let s = new_api();
        assert_eq!(
            s.spec.procs[0].env,
            [("PORT".to_string(), Some("8801".to_string()))]
        );
        assert_eq!(daemon::Daemon::effective_port(&s, &s.spec.procs[0]), 8801);

        std::env::remove_var("NEW_API_SERVICE_HOME");
    }

    #[test]
    fn 从_env_文件里取值() {
        let _排队 = 排队();
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join(".env");
        std::fs::write(
            &f,
            "# PORT=1\nexport SERVER_HOST = \"0.0.0.0\"\nPORT=3000 # 注释\nPORT=4000\n",
        )
        .unwrap();
        // 重复赋值取最后一条，和 shell 的语义一致。
        assert_eq!(env_file_value(&f, "PORT").as_deref(), Some("4000"));
        // export 前缀、引号、行尾注释都要剥掉。
        assert_eq!(
            env_file_value(&f, "SERVER_HOST").as_deref(),
            Some("0.0.0.0")
        );
        assert_eq!(env_file_value(&f, "没有这个"), None);
        assert_eq!(env_file_value(&dir.path().join("没有"), "PORT"), None);
    }

    #[test]
    fn sub2api_默认只绑本机() {
        let _排队 = 排队();
        // 它存着上游渠道的 key 和用户 token，默认对外开等于把这些挂到公网上。
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("SUB2API_SERVICE_HOME", dir.path());
        let s = sub2api().spec;
        assert_eq!(s.procs[0].host, "127.0.0.1");
        assert_eq!(s.procs[0].port, 8802);
        std::env::remove_var("SUB2API_SERVICE_HOME");
    }
}
