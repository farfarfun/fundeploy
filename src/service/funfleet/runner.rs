//! Runner 只登记一个仓库。机器名供本机核对，实际身份由 Hub 按令牌判定。
use super::config::{self, endpoint, HubConfig};
use crate::common::{cmd::EnvEdit, env, fs};
use crate::ui;
use anyhow::{anyhow, ensure, Context, Result};
use clap::{CommandFactory, Parser};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

const FILE: &str = "runner.json";
const TOKEN: &str = "FUNFLEET_RUNNER_TOKEN";
const KEY: &str = "FUNFLEET_RUNNER_CODEX_KEY";

#[derive(Parser)]
#[command(
    name = "fundeploy service funfleet runner config",
    about = "无参数进入向导。用 config --show 只读预览。自动化用 FUNFLEET_RUNNER_TOKEN 和 FUNFLEET_RUNNER_CODEX_KEY 提供密钥。"
)]
struct Options {
    /// Hub 根地址，远端必须用 HTTPS
    #[arg(long)]
    hub: Option<String>,
    /// Hub 已登记的机器名，身份以机器令牌为准
    #[arg(long)]
    name: Option<String>,
    /// 唯一授权的本机 Git 仓库根目录
    #[arg(long)]
    root: Option<String>,
    /// 并发槽位数（1 到 4，默认 1）
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=4))]
    parallel: Option<u8>,
    /// Hub 私有 CA 的 PEM 文件，传空串清除
    #[arg(long)]
    ca_cert: Option<String>,
    /// 只读 Codex app-server，使用 --app-server=false 切回 exec
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    app_server: Option<bool>,
    /// Runner 专用的 Codex Responses API 根地址，默认补 /v1
    #[arg(long, conflicts_with = "native")]
    gateway: Option<String>,
    /// 网关默认模型，网页明确选择时以网页为准
    #[arg(long, conflicts_with = "native")]
    model: Option<String>,
    /// 移除专用网关并沿用本机 Codex 登录
    #[arg(long)]
    native: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Gateway {
    url: String,
    key: String,
    model: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Runner {
    pub(super) hub: String,
    pub(super) name: String,
    pub(super) root: PathBuf,
    parallel: u8,
    ca_cert: Option<PathBuf>,
    app_server: bool,
    token: String,
    gateway: Option<Gateway>,
}

fn local_url(hub: &HubConfig) -> Result<String> {
    let port = config::effective_port(Some(hub));
    endpoint(&format!("http://127.0.0.1:{port}"), true)
}

fn check_repository(root: &Path, home: &Path) -> Result<()> {
    ensure!(
        root.canonicalize().ok().as_deref() == Some(root)
            && !root.join(".git").is_symlink()
            && !fs::resolve_no_parent_dir(home)?.starts_with(root),
        "仓库路径已变化或包含 FunFleet 私有配置"
    );
    // 不继承 GIT_DIR、GIT_WORK_TREE、令牌等，避免把仓库子目录或空 .git 当作授权根。
    let out = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(root)
        .args(["-c", "core.fsmonitor=false", "rev-parse", "--show-toplevel"])
        .output()
        .context("无法运行 git，请检查安装和授权目录")?;
    ensure!(
        out.status.success()
            && out.stdout.strip_suffix(b"\n") == Some(root.as_os_str().as_encoded_bytes()),
        "请指定本机 Git 仓库根目录"
    );
    Ok(())
}

fn secret(label: &str, var: &str, saved: Option<&str>, interactive: bool) -> Result<String> {
    let input = if interactive {
        let hint = if saved.is_some() {
            "（回车沿用）"
        } else {
            ""
        };
        ui::password(&format!("{label}{hint}"))?
    } else {
        env::opt(var).unwrap_or_default()
    };
    let value = match input.trim() {
        "" => saved.with_context(|| format!("缺少{label}，请在向导中输入或设置 {var}"))?,
        value => value,
    };
    Ok(value.to_owned())
}

impl Runner {
    fn validate(&self, home: &Path, local: Option<&HubConfig>) -> Result<()> {
        self.validate_fields(local)?;
        check_repository(&self.root, home)?;
        if let Some(path) = &self.ca_cert {
            ensure!(path.is_absolute() && path.is_file(), "Hub CA 文件不可用");
        }
        Ok(())
    }

    fn validate_fields(&self, local: Option<&HubConfig>) -> Result<()> {
        ensure!(
            endpoint(&self.hub, true)? == self.hub,
            "请重新配置 Hub 地址"
        );
        ensure!(
            !self.name.trim().is_empty() && !self.name.chars().any(char::is_control),
            "请填写 Hub 登记的机器名"
        );
        ensure!((1..=4).contains(&self.parallel), "并发数须在 1 到 4 之间");
        // v0.1.0 的 --workspace-root 会去掉末尾空白，不能让它选到相邻仓库。
        ensure!(
            self.root.is_absolute()
                && self
                    .root
                    .to_str()
                    .is_some_and(|p| p.trim_end() == p && !p.chars().any(char::is_control)),
            "仓库须为 UTF-8 绝对路径，不能含控制字符或以空白结尾"
        );
        ensure!(
            self.token.len() >= 32 && self.token.bytes().all(|b| b.is_ascii_graphic()),
            "机器令牌须为至少 32 位可见 ASCII 字符"
        );
        if let Some(hub) = local {
            ensure!(self.token != hub.token, "禁止使用 Hub 所有者令牌");
            if self.hub == local_url(hub)? {
                ensure!(
                    hub.runners.get(&self.name) == Some(&self.token),
                    "机器名或令牌与本机 Hub 不符，请重新配置 Runner"
                );
            } else if self.hub.starts_with("http://") {
                ensure!(
                    !hub.runners.values().any(|v| v == &self.token),
                    "Hub 端口已变化，请重新配置 Runner 地址"
                );
            }
        }
        if let Some(g) = &self.gateway {
            ensure!(endpoint(&g.url, false)? == g.url, "请重新配置网关地址");
            ensure!(
                !g.key.is_empty()
                    && g.key.bytes().all(|b| b.is_ascii_graphic())
                    && g.key != self.token
                    && local.is_none_or(|hub| {
                        g.key != hub.token && !hub.runners.values().any(|token| token == &g.key)
                    }),
                "请提供独立的 Codex 网关密钥"
            );
            ensure!(
                g.model.len() <= 100
                    && !g.model.starts_with('-')
                    && g.model
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b)),
                "Codex 模型 ID 无效"
            );
        }
        Ok(())
    }

    pub(super) fn env(&self, home: &Path) -> Result<Vec<EnvEdit>> {
        let mut edits = vec![
            ("FUNFLEET_URL".into(), Some(self.hub.clone())),
            (TOKEN.into(), Some(self.token.clone())),
            ("FUNFLEET_CODEX_ONLY".into(), Some("1".into())),
            ("FUNFLEET_PROJECT".into(), Some("1".into())),
            ("FUNFLEET_PARALLEL".into(), Some(self.parallel.to_string())),
        ];
        if let Some(path) = &self.ca_cert {
            edits.push((
                "FUNFLEET_CA_CERT".into(),
                Some(path.to_string_lossy().into_owned()),
            ));
        }
        if self.app_server {
            edits.push(("FUNFLEET_CODEX_APP_SERVER".into(), Some("1".into())));
        }
        if let Some(gateway) = &self.gateway {
            // 分开机器和网关的原生历史，避免旧进程读取另一网关的配置。
            let scope = format!("{}\n{}\n{}", self.hub, self.name, gateway.url);
            let dir = home.join(format!("codex-{:x}", Sha256::digest(scope.as_bytes())));
            let path = dir.join("config.toml");
            ensure!(
                !dir.is_symlink() && !path.is_symlink(),
                "Runner Codex 配置不能是链接"
            );
            crate::service::config::ensure_private_dir(&dir)?;
            let mut config = String::from("model_provider = \"funfleet\"\n");
            if !gateway.model.is_empty() {
                config.push_str(&format!("model = \"{}\"\n", gateway.model));
            }
            let url = toml::Value::String(gateway.url.clone());
            config.push_str(&format!(
                r#"
[model_providers.funfleet]
name = "FunFleet"
base_url = {url}
wire_api = "responses"
env_key = "{KEY}"

[shell_environment_policy]
inherit = "core"
[shell_environment_policy.filters]
{KEY} = "exclude"
"#
            ));
            fs::write_atomic_mode(&path, &config, Some(0o600))?;
            edits.extend([
                (
                    "CODEX_HOME".into(),
                    Some(dir.to_string_lossy().into_owned()),
                ),
                (KEY.into(), Some(gateway.key.clone())),
                ("OPENAI_API_KEY".into(), None),
                ("CODEX_API_KEY".into(), None),
            ]);
        }
        Ok(edits)
    }
}

pub(super) fn load(home: &Path) -> Result<Runner> {
    let runner: Runner = config::read_private(home, FILE)?
        .context("请先运行 fundeploy service funfleet runner config")?;
    runner.validate(home, config::read_optional(home)?.as_ref())?;
    Ok(runner)
}

pub(super) fn show(home: &Path) -> Result<()> {
    ui::info(format!("配置文件 {}", home.join(FILE).display()));
    ui::heading("当前配置 · Runner");
    let Some(profile): Option<Runner> = config::read_private(home, FILE)? else {
        ui::hint("尚未创建 Runner 配置");
        return Ok(());
    };
    // 预览无需运行 Git、连接 Hub 或创建 CODEX_HOME。只展示通过校验的地址。
    profile.validate_fields(None)?;
    ui::kv("Hub", Some(&profile.hub));
    ui::kv("机器", Some(&profile.name));
    ui::kv("机器令牌", Some("******"));
    ui::kv("授权仓库", profile.root.to_str());
    if let Some(ca) = &profile.ca_cert {
        ui::kv(
            "Hub 私有 CA",
            Some(&ca.to_string_lossy().escape_debug().to_string()),
        );
    }
    ui::kv("并发数", Some(&profile.parallel.to_string()));
    ui::kv(
        "Codex",
        Some(if profile.app_server {
            "app-server"
        } else {
            "exec"
        }),
    );
    if let Some(gateway) = profile.gateway {
        let origin = url::Url::parse(&gateway.url)?
            .origin()
            .ascii_serialization();
        ui::kv("网关", Some(&origin));
        ui::kv("网关密钥", Some("******"));
        if !gateway.model.is_empty() {
            ui::kv("默认模型", Some(&gateway.model));
        }
    } else {
        ui::hint("使用本机 Codex 登录");
    }
    Ok(())
}

pub(super) fn configure(home: &Path, args: &[String]) -> Result<()> {
    if matches!(args, [arg] if arg == "--show") {
        return show(home);
    }
    if matches!(args, [arg] if arg == "--help" || arg == "-h") {
        Options::command().print_help()?;
        return Ok(());
    }
    let mut opts = Options::try_parse_from(
        std::iter::once("config").chain(args.iter().map(String::as_str)),
    )
    .map_err(|_| anyhow!("Runner 参数无效，请用 config --help 查看参数。密钥请勿写入命令行"))?;
    let interactive = args.is_empty();
    ensure!(
        !interactive || ui::interactive(),
        "请在终端运行向导，或用 config --help 查看参数"
    );
    let old: Option<Runner> = config::read_private(home, FILE)?;
    let old = old.as_ref();
    if let Some(profile) = old {
        profile.validate_fields(None)?;
    }
    let local = config::read_optional(home)?;
    let address = local.as_ref().map(local_url).transpose()?;
    let default = old
        .map(|p| p.hub.as_str())
        .or_else(|| {
            local
                .as_ref()
                .and_then(|h| h.url.as_deref())
                .filter(|url| interactive && url.starts_with("https://"))
        })
        .or(address.as_deref())
        .unwrap_or_default();
    if interactive {
        ui::heading("FunFleet Runner · 连接已有 Hub");
        opts.hub = Some(ui::input("Hub 地址", default)?);
    }
    let hub = endpoint(opts.hub.as_deref().unwrap_or(default), true)?;
    let matched = local.as_ref().filter(|_| address.as_ref() == Some(&hub));
    let same_hub = old.filter(|p| p.hub == hub);
    let default_name = same_hub
        .map(|p| p.name.as_str())
        .or_else(|| {
            matched
                .filter(|h| h.runners.len() == 1)?
                .runners
                .keys()
                .next()
                .map(String::as_str)
        })
        .unwrap_or_default();
    let mut parallel = opts
        .parallel
        .unwrap_or_else(|| old.map_or(1, |p| p.parallel));
    let mut app_server = opts
        .app_server
        .unwrap_or_else(|| old.is_some_and(|p| p.app_server));
    let mut ca_cert = same_hub.and_then(|p| p.ca_cert.clone());
    if interactive {
        opts.name = Some(ui::input("Hub 登记的机器名", default_name)?);
        opts.root = Some(ui::input(
            "授权的 Git 仓库",
            old.and_then(|p| p.root.to_str()).unwrap_or(""),
        )?);
        parallel = ui::input("并发数（1 到 4）", &parallel.to_string())?
            .parse()
            .context("并发数无效")?;
        opts.ca_cert = Some(ui::input(
            "Hub 私有 CA 文件（可留空，输入 - 清除）",
            ca_cert.as_deref().and_then(Path::to_str).unwrap_or(""),
        )?);
        app_server = inquire::Confirm::new("使用只读 Codex app-server？")
            .with_default(app_server)
            .prompt()?;
    }
    let name = opts.name.unwrap_or_else(|| default_name.to_owned());
    let root = opts
        .root
        .as_deref()
        .map(env::expand_tilde)
        .or_else(|| old.map(|p| p.root.clone()))
        .context("请用 --root 指定 Git 仓库")?
        .canonicalize()
        .context("项目目录不存在")?;
    if let Some(path) = opts.ca_cert {
        ca_cert = match path.as_str() {
            "" | "-" => None,
            _ => Some(
                env::expand_tilde(&path)
                    .canonicalize()
                    .context("CA 文件不存在")?,
            ),
        };
    }
    let same = same_hub.filter(|p| p.name == name);
    let registered = matched.and_then(|h| h.runners.get(&name));
    let saved = registered.or_else(|| same.map(|p| &p.token));
    let token = secret("机器令牌", TOKEN, saved.map(String::as_str), interactive)?;
    ensure!(
        same.is_some() || registered == Some(&token) || old.is_none_or(|p| p.token != token),
        "切换 Hub 或机器须提供新的机器令牌"
    );
    let previous = old.and_then(|p| p.gateway.as_ref());
    if interactive {
        opts.native = !inquire::Confirm::new("使用 Runner 专用 Codex 网关？选否沿用本机登录")
            .with_default(previous.is_some())
            .prompt()?;
        if !opts.native {
            opts.gateway = Some(ui::input(
                "Codex API 地址",
                previous.map_or("", |g| g.url.as_str()),
            )?);
        }
    }
    let gateway = if opts.native {
        None
    } else if let Some(raw) = opts
        .gateway
        .as_deref()
        .or_else(|| previous.map(|g| g.url.as_str()))
    {
        let url = endpoint(raw, false)?;
        let saved = previous.filter(|g| g.url == url);
        let key = secret(
            "Codex API Key",
            KEY,
            saved.map(|g| g.key.as_str()),
            interactive,
        )?;
        ensure!(
            saved.is_some() || previous.is_none_or(|g| g.key != key),
            "切换网关须提供新密钥"
        );
        let default = saved.map_or("", |g| g.model.as_str());
        let model = if interactive {
            ui::input("网关默认模型 ID（可留空）", default)?
        } else {
            opts.model.unwrap_or_else(|| default.to_owned())
        };
        Some(Gateway { url, key, model })
    } else {
        ensure!(opts.model.is_none(), "请先设置 --gateway");
        None
    };
    let runner = Runner {
        hub,
        name,
        root,
        parallel,
        ca_cert,
        app_server,
        token,
        gateway,
    };
    runner.validate(home, local.as_ref())?;
    if same.is_some_and(|p| p.root != runner.root) {
        ui::warn("相同机器名会接收原仓库的排队任务。启动前请核对队列，切换项目建议登记新机器名。");
    }
    config::save_private(home, FILE, &runner)?;
    ui::ok(
        "已保存 Runner 配置。运行 fundeploy service funfleet runner restart 应用，首次可用 start。",
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::env::test_env::EnvGuard;
    use std::os::unix::fs::PermissionsExt;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| (*v).to_owned()).collect()
    }

    fn value<'a>(env: &'a [EnvEdit], name: &str) -> Option<&'a str> {
        env.iter().find(|(k, _)| k == name)?.1.as_deref()
    }

    fn repository(dir: &Path) -> Result<PathBuf> {
        let root = dir.join("git workspace");
        ensure!(
            Command::new("git")
                .env_clear()
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success(),
            "测试仓库初始化失败"
        );
        Ok(root)
    }

    #[test]
    fn only_exact_loopback_and_name_use_local_machine_token() -> Result<()> {
        let _guard = EnvGuard::set(&[(TOKEN, None), (KEY, None), ("FUNFLEET_PORT", None)]);
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("service");
        let root = repository(temp.path())?;
        config::ensure(&home)?;
        let mut hub = config::read(&home)?;
        hub.port = 8931;
        hub.url = Some("https://public.invalid".into());
        config::save_private(&home, "hub.json", &hub)?;
        configure(&home, &args(&["--root", root.to_str().unwrap()]))?;
        let runner = load(&home)?;
        let edits = runner.env(&home)?;
        assert_eq!(runner.hub, "http://127.0.0.1:8931");
        assert_eq!(runner.name, "local");
        assert_eq!(runner.root, root.canonicalize()?);
        assert!(value(&edits, TOKEN) == Some(hub.runners["local"].as_str()));
        for key in [
            "FUNFLEET_PARALLEL",
            "FUNFLEET_CODEX_ONLY",
            "FUNFLEET_PROJECT",
        ] {
            assert_eq!(value(&edits, key), Some("1"));
        }
        for key in [
            "FUNFLEET_TOKEN",
            "FUNFLEET_WRITES",
            "FUNFLEET_CODEX_APP_SERVER",
            "CODEX_HOME",
            KEY,
        ] {
            assert!(value(&edits, key).is_none());
        }
        let file = home.join(FILE);
        assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
        let saved = std::fs::read(&file)?;
        let mut ambiguous = load(&home)?;
        ambiguous.root.as_mut_os_string().push(" ");
        assert!(ambiguous.validate_fields(None).is_err());
        let subdir = root.join("src");
        std::fs::create_dir(&subdir)?;
        for values in [
            ["--hub", "http://127.0.0.1:8932"],
            ["--hub", "https://remote.invalid"],
            ["--name", "other"],
            ["--parallel", "0"],
            ["--parallel", "5"],
            ["--root", temp.path().to_str().unwrap()],
            ["--root", subdir.to_str().unwrap()],
            ["--ca-cert", "/nonexistent/funfleet.pem"],
            ["--model", "gpt-5.4"],
        ] {
            assert!(configure(&home, &args(&values)).is_err());
            assert!(std::fs::read(&file)? == saved);
        }
        let error = configure(&home, &[format!("--token={}", hub.token)]).unwrap_err();
        assert!(!error.to_string().contains(&hub.token));
        hub.port = 8932;
        config::save_private(&home, "hub.json", &hub)?;
        assert!(load(&home).is_err());
        configure(
            &home,
            &args(&["--hub", "http://127.0.0.1:8932", "--name", "local"]),
        )?;
        let moved = load(&home)?;
        assert_eq!(moved.hub, "http://127.0.0.1:8932");
        assert!(moved.token == hub.runners["local"]);
        std::env::set_var("FUNFLEET_PORT", "8933");
        assert!(load(&home).is_err());
        std::env::remove_var("FUNFLEET_PORT");
        std::env::set_var(TOKEN, "D".repeat(32));
        configure(
            &home,
            &args(&["--hub", "http://127.0.0.1:8931", "--name", "other"]),
        )?;
        assert!(load(&home)?.token != hub.runners["local"]);
        let mut bad = runner;
        bad.token = hub.token;
        config::save_private(&home, FILE, &bad)?;
        assert!(load(&home).is_err());
        Ok(())
    }

    #[test]
    fn gateway_and_machine_credentials_do_not_follow_address_changes() -> Result<()> {
        let token = "M".repeat(32);
        let key = "test-api-key";
        let _guard = EnvGuard::set(&[(TOKEN, Some(&token)), (KEY, Some(key))]);
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("service");
        let root = repository(temp.path())?;
        let ca = temp.path().join("ca.pem");
        std::fs::write(&ca, "fixture")?;
        configure(
            &home,
            &args(&[
                "--hub",
                "https://remote.invalid/",
                "--name",
                "work",
                "--root",
                root.to_str().unwrap(),
                "--parallel",
                "4",
                "--app-server",
                "--ca-cert",
                ca.to_str().unwrap(),
                "--gateway",
                "https://one.invalid",
                "--model",
                "gpt-5.4",
            ]),
        )?;
        let edits = load(&home)?.env(&home)?;
        assert_eq!(value(&edits, "FUNFLEET_CODEX_APP_SERVER"), Some("1"));
        assert_eq!(value(&edits, "FUNFLEET_PARALLEL"), Some("4"));
        assert_eq!(
            value(&edits, "FUNFLEET_CA_CERT"),
            ca.canonicalize()?.to_str()
        );
        assert!(value(&edits, KEY) == Some(key));
        let codex = Path::new(value(&edits, "CODEX_HOME").unwrap());
        assert!(codex.starts_with(&home));
        let path = codex.join("config.toml");
        let raw = std::fs::read_to_string(&path)?;
        assert!(!raw.contains(key) && !raw.contains(&token));
        let cfg: toml::Value = toml::from_str(&raw)?;
        let provider = &cfg["model_providers"]["funfleet"];
        assert_eq!(
            provider["base_url"].as_str(),
            Some("https://one.invalid/v1")
        );
        assert_eq!(provider["env_key"].as_str(), Some(KEY));
        assert_eq!(cfg["model"].as_str(), Some("gpt-5.4"));
        assert_eq!(
            cfg["shell_environment_policy"]["filters"][KEY].as_str(),
            Some("exclude")
        );
        for values in [
            ["--name", "other"],
            ["--hub", "https://other.invalid"],
            ["--gateway", "https://two.invalid"],
        ] {
            let message = configure(&home, &args(&values)).unwrap_err().to_string();
            assert!(!message.contains(&token) && !message.contains(key));
        }
        std::env::set_var(KEY, "second-key");
        configure(&home, &args(&["--gateway", "https://two.invalid"]))?;
        let second = load(&home)?.env(&home)?;
        assert_ne!(value(&second, "CODEX_HOME"), codex.to_str());
        assert_eq!(std::fs::read_to_string(path)?, raw);
        configure(
            &home,
            &args(&["--native", "--app-server=false", "--ca-cert", ""]),
        )?;
        let native = load(&home)?.env(&home)?;
        for key in [
            KEY,
            "CODEX_HOME",
            "FUNFLEET_CA_CERT",
            "FUNFLEET_CODEX_APP_SERVER",
        ] {
            assert!(value(&native, key).is_none());
        }
        assert!(!std::fs::read_to_string(home.join(FILE))?.contains("second-key"));
        Ok(())
    }
}
