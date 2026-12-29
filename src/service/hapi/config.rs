//! Master 与 Runner 的交互配置。密钥不进命令行、服务定义和启动脚本。
use super::Instance;
use crate::common::{cmd, env, fs};
use crate::service::config::{self, ensure_private_dir};
use crate::ui;
use anyhow::{ensure, Context, Result};
use clap::{CommandFactory, Parser};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use url::Url;

#[derive(Parser)]
#[command(
    name = "fundeploy service hapi runner config",
    about = "不带参数进入配置向导。自动化请用 HAPI_RUNNER_TOKEN 和 HAPI_RUNNER_CODEX_KEY 传入密钥。"
)]
struct Options {
    /// Hub 根地址，远端必须用 HTTPS
    #[arg(long)]
    hub: Option<String>,
    /// 网页上显示的机器名
    #[arg(long)]
    name: Option<String>,
    /// 已存在的项目根目录
    #[arg(long)]
    root: Option<String>,
    /// Runner 专用的 Codex Responses API 地址
    #[arg(long, conflicts_with = "native")]
    gateway: Option<String>,
    /// 取消网关，沿用本机 CLI 配置
    #[arg(long)]
    native: bool,
    /// 网关默认模型，网页选择优先
    #[arg(long, conflicts_with = "native")]
    model: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Profile {
    pub hub: String,
    pub name: String,
    pub root: PathBuf,
    pub gateway: Option<String>,
    pub model: String,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn endpoint(raw: &str, hub: bool) -> Result<String> {
    let mut url = Url::parse(raw).context("地址无效")?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    ensure!(
        (url.scheme() == "https" || (local && url.scheme() == "http"))
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && !raw.chars().any(|c| c.is_control() || c.is_whitespace())
            && (!hub || url.path() == "/"),
        "请填写 HTTPS 地址，不含凭据、查询参数或片段。Hub 只填根地址，本机回环支持 HTTP"
    );
    if !hub && url.path() == "/" {
        url.set_path("/v1");
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn secret(label: &str, var: &str, previous: Option<&str>, interactive: bool) -> Result<String> {
    let input = if interactive {
        let hint = if previous.is_some() {
            "（回车保留）"
        } else {
            ""
        };
        ui::password(&format!("{label}{hint}"))?
    } else {
        env::opt(var).unwrap_or_default()
    };
    let value = match input.trim() {
        "" => previous.with_context(|| format!("缺少{label}，请重新输入或设置 {var}"))?,
        value => value,
    };
    ensure!(
        !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic()),
        "{label} 格式无效"
    );
    Ok(value.to_owned())
}

fn read<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Result<T> {
    if !path.try_exists()? {
        return Ok(T::default());
    }
    serde_json::from_slice(&std::fs::read(path)?)
        .map_err(|_| anyhow::anyhow!("无法解析 {}，已保留原文件", path.display()))
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

impl Instance {
    pub(super) fn profile(&self) -> Result<Profile> {
        read(&self.base.join("profile.json"))
    }

    pub(super) fn configure_runner(&self, args: &[String]) -> Result<()> {
        if matches!(args, [arg] if arg == "--help" || arg == "-h") {
            Options::command()
                .after_help("--show  仅查看当前配置，凭据打码")
                .print_help()?;
            return Ok(());
        }
        let interactive = args.is_empty();
        ensure!(
            !interactive || ui::interactive(),
            "请在终端运行配置向导，或用 config --help 查看参数"
        );
        let state = self.base.join("state");
        let settings = state.join("settings.json");
        let key_file = self.base.join("codex.key");
        config::preview(&[&self.base.join("profile.json"), &settings, &key_file])?;
        let mut auth: Map<String, Value> = read(&settings)?;
        let old = self.profile()?;
        config::field("Hub 地址", &old.hub);
        config::field("机器名", &old.name);
        config::field("项目根目录", &old.root.to_string_lossy());
        config::masked(
            "Hub 访问令牌",
            auth.get("cliApiToken")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty()),
        );
        config::field(
            "Codex 网关",
            old.gateway.as_deref().unwrap_or("未设置（沿用本机 CLI）"),
        );
        config::field("默认模型", &old.model);
        config::masked("Codex API Key", key_file.try_exists()?);
        if matches!(args, [arg] if arg == "--show") {
            return Ok(());
        }
        let mut opts = Options::try_parse_from(
            std::iter::once("config").chain(args.iter().map(String::as_str)),
        )?;
        let mut p = Profile {
            extra: old.extra,
            ..Profile::default()
        };
        if interactive {
            ui::heading("HAPI Runner · 接入已有 Hub");
            let local = Instance::new(super::Role::Master).master_config().ok();
            let default_hub = if old.hub.is_empty() {
                local
                    .map(|m| format!("http://127.0.0.1:{}", m.port))
                    .unwrap_or_default()
            } else {
                old.hub.clone()
            };
            opts.hub = Some(config::input("Hub 地址（https://主机名）", &default_hub)?);
            let host = if old.name.is_empty() {
                cmd::capture(["hostname", "-s"])
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            } else {
                old.name.clone()
            };
            opts.name = Some(config::input("机器名", &host)?);
            let root = old
                .root
                .to_str()
                .filter(|v| !v.is_empty())
                .unwrap_or("~/workspace");
            opts.root = Some(config::input("项目根目录", root)?);
        }
        p.hub = endpoint(opts.hub.as_deref().unwrap_or(&old.hub), true)?;
        p.name = opts.name.unwrap_or(old.name);
        ensure!(
            !p.name.trim().is_empty() && !p.name.chars().any(char::is_control),
            "请填写机器名"
        );
        let root = opts
            .root
            .as_deref()
            .map(env::expand_tilde)
            .unwrap_or(old.root);
        ensure!(root.is_dir(), "请填写已存在的项目目录");
        p.root = root.canonicalize()?;
        let same_hub = auth.get("apiUrl").and_then(Value::as_str) == Some(&p.hub);
        let previous = auth
            .get("cliApiToken")
            .and_then(Value::as_str)
            .filter(|_| same_hub);
        let token = secret("Hub 访问令牌", "HAPI_RUNNER_TOKEN", previous, interactive)?;
        if interactive {
            let custom =
                inquire::Confirm::new("为 Runner 单独配置 Codex 网关？选否沿用本机 CLI 登录")
                    .with_default(old.gateway.is_some())
                    .prompt()?;
            opts.native = !custom;
            if custom {
                opts.gateway = Some(config::input(
                    "Codex API 地址（含 /v1）",
                    old.gateway.as_deref().unwrap_or(""),
                )?);
            }
        }
        if !opts.native {
            p.gateway = opts
                .gateway
                .as_deref()
                .map(|url| endpoint(url, false))
                .transpose()?
                .or_else(|| old.gateway.clone());
        }
        let mut key = None;
        if let Some(url) = &p.gateway {
            let same = old.gateway.as_ref() == Some(url);
            let saved = if same && key_file.try_exists()? {
                let raw = std::fs::read_to_string(&key_file)?;
                raw.split_once('\n')
                    .filter(|(origin, _)| *origin == url)
                    .map(|(_, k)| k.to_owned())
            } else {
                None
            };
            key = Some(secret(
                "Codex API Key",
                "HAPI_RUNNER_CODEX_KEY",
                saved.as_deref().map(str::trim),
                interactive,
            )?);
            let default = if same { old.model } else { String::new() };
            p.model = if interactive {
                config::input("默认模型 ID（可留空）", &default)?
            } else {
                opts.model.unwrap_or(default)
            };
            ensure!(!p.model.chars().any(char::is_control), "模型 ID 无效");
        } else {
            ensure!(opts.model.is_none(), "请先设置 --gateway");
        }
        if (!same_hub || p.gateway != old.gateway) && (self.unit().exists() || self.pid().is_some())
        {
            ensure!(
                interactive
                    && inquire::Confirm::new("切换地址需要停止当前 Runner，确认停止并保存？")
                        .with_default(false)
                        .prompt()?,
                "切换 Hub 或网关前请执行 fundeploy service hapi runner stop"
            );
            self.stop()?;
        }
        // HAPI 会在 settings.json 中追加 machineId，更新同一 Hub 时保留它。
        if !same_hub {
            auth.remove("machineId");
        }
        auth.insert("apiUrl".into(), Value::String(p.hub.clone()));
        auth.insert("cliApiToken".into(), Value::String(token));
        ensure_private_dir(&self.base)?;
        ensure_private_dir(&state)?;
        if let (Some(key), Some(origin)) = (key, &p.gateway) {
            fs::write_atomic_mode(&key_file, &format!("{origin}\n{key}\n"), Some(0o600))?;
        }
        fs::write_atomic_mode(
            &settings,
            &serde_json::to_string_pretty(&auth)?,
            Some(0o600),
        )?;
        fs::write_atomic_mode(
            &self.base.join("profile.json"),
            &serde_json::to_string_pretty(&p)?,
            Some(0o600),
        )?;
        if p.gateway.is_none() && key_file.try_exists()? {
            std::fs::remove_file(key_file)?;
        }
        ui::ok(
            "配置已保存。执行 fundeploy service hapi runner restart 应用配置，首次也可直接 start。",
        );
        Ok(())
    }

    // 服务管理器不加载交互式 shell。只在 Runner 的 PATH 前放专用入口，
    // 不改 ~/.codex，也不向 Claude 或其他工具注入网关密钥。
    pub(super) fn prepare_runner(&self) -> Result<PathBuf> {
        let p = self.profile()?;

        ensure!(
            p.root.is_dir(),
            "项目目录不存在，请执行 fundeploy service hapi runner config"
        );
        let state = self.base.join("state");
        let auth: Map<String, Value> = read(&state.join("settings.json"))?;
        ensure!(
            auth.get("apiUrl").and_then(Value::as_str) == Some(&p.hub)
                && auth
                    .get("cliApiToken")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
            "请重新执行 fundeploy service hapi runner config"
        );
        ensure!(endpoint(&p.hub, true)? == p.hub, "请重新配置 Hub 地址");
        let mut paths: Vec<_> =
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .filter(|p| p.is_absolute())
                .collect();
        if let Some(url) = &p.gateway {
            let codex = cmd::require("codex", "请运行 fundeploy ai codex install")?;
            ensure!(
                Path::new(&codex).is_absolute(),
                "请用绝对路径把 Codex 加入 PATH"
            );
            let bin = self.base.join("bin");
            ensure_private_dir(&bin)?;
            let key = self.base.join("codex.key");
            let saved = std::fs::read_to_string(&key).context("网关缺少密钥，请重新配置")?;
            ensure!(
                saved
                    .split_once('\n')
                    .is_some_and(|(origin, key)| origin == url && !key.trim().is_empty()),
                "网关与密钥不匹配，请重新配置"
            );
            let origin = quote(url);
            let url = toml::Value::String(endpoint(url, false)?);
            let provider = format!(
                r#"model_providers.hapi={{name="hapi",base_url={url},wire_api="responses",env_key="HAPI_CODEX_GATEWAY_KEY"}}"#
            );
            let mut args = vec!["model_provider=\"hapi\"".to_owned(), provider];
            if !p.model.is_empty() {
                args.push(format!("model={}", toml::Value::String(p.model.clone())));
            }
            let flags = args
                .iter()
                .map(|a| format!("-c {}", quote(a)))
                .collect::<Vec<_>>()
                .join(" ");
            // 校验密钥所属地址，避免换网关时旧进程拿到新网关的密钥。
            let wrapper = format!(
                r#"#!/bin/sh
set -eu
{{
  IFS= read -r origin
  [ "$origin" = {} ] || exit 1
  IFS= read -r HAPI_CODEX_GATEWAY_KEY
}} < {}
export HAPI_CODEX_GATEWAY_KEY
exec {} {flags} "$@"
"#,
                origin,
                quote(&key.to_string_lossy()),
                quote(&codex)
            );
            fs::write_atomic_mode(&bin.join("codex"), &wrapper, Some(0o700))?;
            paths.insert(0, bin);
        }
        let path = std::env::join_paths(paths)?;
        let script = format!(
            "#!/bin/sh
set -eu
umask 077
unset CLI_API_TOKEN HAPI_MASTER_TOKEN HAPI_RUNNER_TOKEN HAPI_RUNNER_CODEX_KEY HAPI_CODEX_APP_SERVER_BIN
cd {}
export PATH={}
export HAPI_HOME={}
export HAPI_API_URL={}
export HAPI_HOSTNAME={}
export HAPI_DISABLE_PEER_TOOLS=1 HAPI_DISABLE_VERSION_HANDOFF=1
export HAPI_RUNNER_SUPERVISED=1 HAPI_MAX_UPLOAD_BYTES=16777216
echo $$ > process.pid
exec {} runner start-sync --workspace-root {}
",
            quote(&self.base.to_string_lossy()),
            quote(&path.to_string_lossy()),
            quote(&state.to_string_lossy()),
            quote(&p.hub),
            quote(&p.name),
            quote(&self.binary().to_string_lossy()),
            quote(&p.root.to_string_lossy())
        );
        let run = self.base.join("run.sh");
        fs::write_atomic_mode(&run, &script, Some(0o700))?;
        Ok(run)
    }
}

#[derive(Parser)]
#[command(
    name = "fundeploy service hapi master config",
    about = "管理端监听本机，远端通过 HTTPS 代理访问。自动化可用 HAPI_MASTER_TOKEN 设置令牌。"
)]
struct MasterOptions {
    /// 网页访问地址
    #[arg(long)]
    url: Option<String>,
    /// 本机监听端口
    #[arg(long)]
    port: Option<std::num::NonZeroU16>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Master {
    pub port: u16,
    pub url: String,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Instance {
    pub(super) fn master_config(&self) -> Result<Master> {
        let m: Master = read(&self.base.join("profile.json"))?;
        ensure!(
            m.port > 0 && !m.url.is_empty(),
            "请先执行 fundeploy service hapi master config"
        );
        Ok(m)
    }

    fn master_settings(&self) -> PathBuf {
        self.base.join("state/settings.json")
    }

    pub(super) fn show_token(&self) -> Result<()> {
        ensure!(ui::interactive(), "访问令牌只在交互终端显示");
        let mut path = self.master_settings();
        if !path.try_exists()? {
            // 兼容早期的分离部署，仅显式查看令牌时读取，绝不改写或接管。
            path = env::home().join(".local/share/hapi/hub/state/settings.json");
            if path.is_file() {
                ui::hint("显示本机手工部署的 HAPI Hub 令牌。");
            }
        }
        let auth: Map<String, Value> = read(&path)?;
        let token = auth
            .get("cliApiToken")
            .and_then(Value::as_str)
            .context("请先配置 Master")?;
        ui::warn("此令牌能访问管理端及所属机器，请勿公开。");
        ui::info(token);
        Ok(())
    }

    pub(super) fn configure_master(&self, args: &[String]) -> Result<()> {
        use std::io::Read;
        if matches!(args, [arg] if arg=="--help"||arg=="-h") {
            MasterOptions::command()
                .after_help("--show  仅查看当前配置，凭据打码")
                .print_help()?;
            return Ok(());
        }
        let file = self.base.join("profile.json");
        config::preview(&[&file, &self.master_settings()])?;
        let old: Master = read(&file)?;
        let mut auth: Map<String, Value> = read(&self.master_settings())?;
        let interactive = args.is_empty();
        ensure!(
            !interactive || ui::interactive(),
            "请在终端运行配置向导，或用 config --help 查看参数"
        );
        config::field(
            "监听端口",
            &if old.port == 0 {
                "未设置（默认 8819）".to_owned()
            } else {
                old.port.to_string()
            },
        );
        config::field("网页访问地址", &old.url);
        config::masked(
            "访问令牌",
            auth.get("cliApiToken")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty()),
        );
        if matches!(args, [arg] if arg == "--show") {
            return Ok(());
        }
        let opts = MasterOptions::try_parse_from(
            std::iter::once("config").chain(args.iter().map(String::as_str)),
        )?;
        let mut port =
            opts.port
                .map(|v| v.get())
                .unwrap_or(if old.port == 0 { 8819 } else { old.port });
        if interactive {
            ui::heading("HAPI Master · 网页管理端");
            port = config::input("本机监听端口（127.0.0.1）", &port.to_string())?
                .parse()
                .context("端口无效")?;
        }
        ensure!(port > 0, "端口不能是 0");
        let default = if old.url.is_empty() || old.url == format!("http://127.0.0.1:{}", old.port) {
            format!("http://127.0.0.1:{port}")
        } else {
            old.url
        };
        let url = if interactive {
            config::input("网页访问地址（远程访问请填写 HTTPS 域名）", &default)?
        } else {
            opts.url.unwrap_or(default)
        };
        let url = endpoint(&url, true)?;
        if url.starts_with("http://") {
            ensure!(
                Url::parse(&url)?.port_or_known_default() == Some(port),
                "本机 HTTP 地址端口须与监听端口一致"
            );
        }
        let existing = auth
            .get("cliApiToken")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let value = if interactive {
            ui::password(if existing.is_some() {
                "访问令牌（回车保留）"
            } else {
                "访问令牌（回车随机生成）"
            })?
        } else {
            env::opt("HAPI_MASTER_TOKEN").unwrap_or_default()
        };
        if !value.trim().is_empty() {
            let token = value.trim();
            ensure!(
                token.len() >= 16 && token.bytes().all(|b| b.is_ascii_graphic() && b != b':'),
                "请设置至少 16 位且不含空白、冒号的 ASCII 令牌"
            );
            auth.insert("cliApiToken".into(), Value::String(token.into()));
        } else if existing.is_none() {
            let mut random = [0u8; 32];
            std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
            auth.insert("cliApiToken".into(), Value::String(hex::encode(random)));
        }
        auth.entry("peerSpawnDefaults")
            .or_insert_with(|| serde_json::json!({"agent":"codex","permissionMode":"read-only"}));
        ensure_private_dir(&self.base)?;
        ensure_private_dir(&self.base.join("state"))?;
        fs::write_atomic_mode(
            &self.master_settings(),
            &serde_json::to_string_pretty(&auth)?,
            Some(0o600),
        )?;
        fs::write_atomic_mode(
            &file,
            &serde_json::to_string_pretty(&Master {
                port,
                url,
                extra: old.extra,
            })?,
            Some(0o600),
        )?;
        ui::ok("Master 配置已保存。用 fundeploy service hapi master token 查看访问令牌。");
        ui::hint("运行 fundeploy service hapi master restart 应用配置。远程访问需要反向代理支持 WebSocket 和 SSE。");
        Ok(())
    }

    pub(super) fn prepare_master(&self) -> Result<PathBuf> {
        let master = self.master_config()?;
        let settings: Map<String, Value> = read(&self.master_settings())?;
        ensure!(
            settings
                .get("cliApiToken")
                .and_then(Value::as_str)
                .is_some_and(|v| !v.is_empty()),
            "请重新配置 Master 令牌"
        );
        ensure!(
            self.pid().is_some() || !crate::common::port::is_listening("127.0.0.1", master.port),
            "端口 {} 已被占用，请执行 fundeploy service hapi master config 修改",
            master.port
        );
        let script = format!(
            "#!/bin/sh
set -eu
umask 077
unset CLI_API_TOKEN HAPI_MASTER_TOKEN HAPI_RUNNER_TOKEN HAPI_RUNNER_CODEX_KEY
cd {}
export HAPI_HOME={}
export HAPI_PUBLIC_URL={}
export HAPI_MAX_UPLOAD_BYTES=16777216
echo $$ > process.pid
exec {} hub --host 127.0.0.1 --port {} --no-relay
",
            quote(&self.base.to_string_lossy()),
            quote(&self.base.join("state").to_string_lossy()),
            quote(&endpoint(&master.url, true)?),
            quote(&self.binary().to_string_lossy()),
            master.port
        );
        let run = self.base.join("run.sh");
        fs::write_atomic_mode(&run, &script, Some(0o700))?;
        Ok(run)
    }
}
