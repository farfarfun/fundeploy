//! Hub 配置与私有文件。安装不覆盖已有凭据，错误不携带输入或文件原文。
use crate::{common::env, ui};
use anyhow::{anyhow, bail, ensure, Context, Result};
use clap::{CommandFactory, Parser};
use serde::{de, Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufReader, ErrorKind, Read};
use std::num::NonZeroU16;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use url::Url;

const HUB: &str = "hub.json";

fn default_port() -> u16 {
    8820
}

pub(super) fn effective_port(hub: Option<&HubConfig>) -> u16 {
    env::port("FUNFLEET_PORT", hub.map_or_else(default_port, |h| h.port))
}

pub(super) fn endpoint(raw: &str, hub: bool) -> Result<String> {
    let mut url = Url::parse(raw).map_err(|_| anyhow!("地址无效"))?;
    let (_, rest) = raw.split_once("://").context("请填写完整地址")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let local = (url.host_str() == Some("127.0.0.1")
        && authority.split(':').next() == Some("127.0.0.1"))
        || (!hub && matches!(url.host_str(), Some("localhost" | "[::1]")));
    ensure!(
        (url.scheme() == "https" || (local && url.scheme() == "http"))
            && url.has_host()
            && !authority.is_empty()
            && !authority.contains('@')
            && !authority.ends_with(':')
            && url.port() != Some(0)
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && !raw
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
            && (!hub || (path.is_empty() && url.path() == "/")),
        "请填写不含凭据、查询和片段的 HTTPS 地址。Hub 只填根地址，仅 127.0.0.1 可用 HTTP"
    );
    if !hub && url.path() == "/" {
        url.set_path("/v1");
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct HubConfig {
    pub(super) token: String,
    #[serde(deserialize_with = "unique_runners")]
    pub(super) runners: BTreeMap<String, String>,
    #[serde(default = "default_port")]
    pub(super) port: u16,
    #[serde(default)]
    pub(super) url: Option<String>,
    #[serde(default)]
    pub(super) writes: bool,
}

// 直接反序列化成 BTreeMap 会悄悄用最后一项替换同名机器的令牌。
fn unique_runners<'de, D: de::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    struct Runners;
    impl<'de> de::Visitor<'de> for Runners {
        type Value = BTreeMap<String, String>;

        fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            fmt.write_str("Runner 令牌表")
        }

        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut runners = BTreeMap::new();
            while let Some((name, token)) = map.next_entry()? {
                if runners.insert(name, token).is_some() {
                    return Err(de::Error::custom("机器名重复"));
                }
            }
            Ok(runners)
        }
    }
    deserializer.deserialize_map(Runners)
}

impl HubConfig {
    fn fresh() -> Result<Self> {
        Ok(Self {
            token: random_token()?,
            runners: BTreeMap::from([("local".into(), random_token()?)]),
            port: default_port(),
            url: None,
            writes: false,
        })
    }

    fn validate(&mut self) -> Result<()> {
        ensure!(self.port != 0, "Hub 端口须在 1 到 65535 之间");
        if let Some(url) = &mut self.url {
            *url = endpoint(url, true)?;
            if url.starts_with("http://") {
                ensure!(
                    Url::parse(url)?.port_or_known_default() == Some(self.port),
                    "本机 HTTP 地址须与 Hub 监听端口一致"
                );
            }
        }
        ensure!(
            !self.runners.is_empty()
                && self
                    .runners
                    .keys()
                    .all(|name| !name.trim().is_empty() && !name.chars().any(char::is_control)),
            "hub.json 需要至少一台 Runner，机器名不能为空或含控制字符"
        );
        let mut seen = BTreeSet::new();
        for value in std::iter::once(&self.token).chain(self.runners.values()) {
            ensure!(
                value.len() >= 32
                    && value.bytes().all(|b| b.is_ascii_graphic())
                    && seen.insert(value),
                "hub.json 的令牌须互不重复，且均为至少 32 位不含空白的可见 ASCII 字符"
            );
        }
        Ok(())
    }

    fn select(&self, args: &[String]) -> Result<&str> {
        match args {
            [] => Ok(&self.token),
            [name] => self
                .runners
                .get(name)
                .map(String::as_str)
                .context("未配置该 Runner"),
            _ => bail!("用法为 token [机器名]"),
        }
    }
}

fn private_file(home: &Path, name: &str) -> Result<Option<File>> {
    ensure!(
        Path::new(name).file_name() == Some(std::ffi::OsStr::new(name)),
        "配置文件名无效"
    );
    // SAFETY: geteuid 不接收参数，也不访问调用方的内存。
    let uid = unsafe { libc::geteuid() };
    let dir = match home.symlink_metadata() {
        Ok(dir) => dir,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => bail!("无法检查 FunFleet 目录"),
    };
    ensure!(
        dir.is_dir() && dir.uid() == uid && dir.mode() & 0o7777 == 0o700,
        "FunFleet 目录须归当前用户所有、权限为 0700 且不能是链接"
    );
    // 在已打开的描述符上检查所属和权限。拒绝跟随链接，遇到管道也不阻塞。
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(home.join(name))
    {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => bail!("无法安全打开 FunFleet 配置，请检查文件和权限"),
    };
    let meta = file
        .metadata()
        .map_err(|_| anyhow!("无法检查 FunFleet 配置"))?;
    ensure!(
        meta.is_file() && meta.uid() == uid && meta.nlink() == 1 && meta.mode() & 0o7777 == 0o600,
        "配置须为当前用户所有、权限为 0600 且没有链接的普通文件"
    );
    Ok(Some(file))
}

pub(super) fn read_private<T: de::DeserializeOwned>(home: &Path, name: &str) -> Result<Option<T>> {
    let Some(file) = private_file(home, name)? else {
        return Ok(None);
    };
    serde_json::from_reader(BufReader::new(file))
        .map(Some)
        .map_err(|_| anyhow!("FunFleet 配置格式无效，已保留原文件"))
}

// 首次创建时禁止覆盖并发安装生成的凭据。更新时仅原子替换已核验过的普通文件。
fn persist<T: Serialize>(home: &Path, name: &str, value: &T, replace: bool) -> Result<bool> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(home)
        .map_err(|_| anyhow!("无法创建 FunFleet 私有目录"))?;
    let exists = private_file(home, name)?.is_some();
    if exists && !replace {
        return Ok(false);
    }
    let mut staged =
        tempfile::NamedTempFile::new_in(home).map_err(|_| anyhow!("无法创建临时配置文件"))?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|_| anyhow!("无法设置临时配置文件权限"))?;
    serde_json::to_writer_pretty(&mut staged, value)
        .map_err(|_| anyhow!("无法写入 FunFleet 配置"))?;
    staged
        .as_file()
        .sync_all()
        .map_err(|_| anyhow!("无法保存 FunFleet 配置"))?;
    let path = home.join(name);
    let result = if exists {
        staged.persist(path)
    } else {
        staged.persist_noclobber(path)
    };
    match result {
        Ok(_) => Ok(true),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(_) => bail!("无法保存 FunFleet 配置，已保留原文件"),
    }
}

pub(super) fn save_private<T: Serialize>(home: &Path, name: &str, value: &T) -> Result<()> {
    ensure!(
        persist(home, name, value, true)?,
        "配置文件已变化，请重新配置"
    );
    Ok(())
}

pub(super) fn read_optional(home: &Path) -> Result<Option<HubConfig>> {
    let mut config = read_private::<HubConfig>(home, HUB)?;
    if let Some(hub) = &mut config {
        hub.validate()?;
    }
    Ok(config)
}

pub(super) fn read(home: &Path) -> Result<HubConfig> {
    read_optional(home)?.context("缺少 hub.json，请先配置 FunFleet")
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|_| anyhow!("无法生成 FunFleet 随机令牌"))?;
    Ok(hex::encode(bytes))
}

pub(super) fn ensure(home: &Path) -> Result<()> {
    if read_optional(home)?.is_none() {
        let mut config = HubConfig::fresh()?;
        config.validate()?;
        if !persist(home, HUB, &config, false)? {
            read(home)?;
        }
    }
    Ok(())
}

#[derive(Parser)]
#[command(
    name = "fundeploy service funfleet config",
    about = "配置 FunFleet Hub。无参数时进入向导，非交互环境只初始化或校验。",
    after_help = "用 config --show 只读预览两端，Runner 参数见 fundeploy service funfleet runner config --help。令牌不能通过命令行传入。远程访问须自行设置 HTTPS 反向代理和访问控制。"
)]
struct Options {
    /// Hub 在 127.0.0.1 上的监听端口，默认 8820
    #[arg(long)]
    port: Option<NonZeroU16>,
    /// 建议 Runner 使用的 Hub 根地址。传入空字符串恢复本机地址
    #[arg(long)]
    url: Option<String>,
    /// 从 FUNFLEET_TOKEN 设置所有者令牌
    #[arg(long)]
    owner_from_env: bool,
    /// 添加或更新一台机器。未设 FUNFLEET_RUNNER_TOKEN 时新机随机生成，旧机保留
    #[arg(long, value_name = "NAME", conflicts_with = "remove_runner")]
    runner: Option<String>,
    /// 移除一台机器，至少保留一台
    #[arg(long, value_name = "NAME")]
    remove_runner: Option<String>,
    /// 是否启用需单次授权的隔离写入，默认 false
    #[arg(long, action = clap::ArgAction::Set)]
    writes: Option<bool>,
}

impl Options {
    fn prompt(&mut self, config: &HubConfig) -> Result<()> {
        ui::heading("FunFleet Hub");
        let port: NonZeroU16 = ui::input("本机监听端口", &config.port.to_string())?
            .parse()
            .map_err(|_| anyhow!("端口须在 1 到 65535 之间"))?;
        self.port = Some(port);
        let local = format!("http://127.0.0.1:{port}");
        let suggested = config
            .url
            .as_deref()
            .filter(|s| s.starts_with("https://"))
            .unwrap_or(&local);
        self.url = Some(ui::input("建议 Runner 使用的 Hub 根地址", suggested)?);
        self.writes = Some(
            inquire::Confirm::new("启用需单次授权的隔离写入？")
                .with_default(config.writes)
                .prompt()?,
        );
        match inquire::Select::new(
            "Runner 配置",
            vec!["保留所有机器", "添加或更新机器", "移除机器"],
        )
        .prompt()?
        {
            "添加或更新机器" => self.runner = Some(ui::input("机器名", "local")?),
            "移除机器" => self.remove_runner = Some(ui::input("要移除的机器名", "")?),
            _ => {}
        }
        Ok(())
    }
}

pub(super) fn show(home: &Path) -> Result<()> {
    ui::info(format!("配置文件 {}", home.join(HUB).display()));
    ui::heading("当前配置 · Hub");
    let saved = read_optional(home)?;
    let port = effective_port(saved.as_ref());
    ui::kv("监听", Some(&format!("127.0.0.1:{port}")));
    if let Some(hub) = saved {
        ui::kv("建议入口", hub.url.as_deref().or(Some("本机地址")));
        ui::kv("所有者令牌", Some("******"));
        ui::kv(
            "隔离写入",
            Some(if hub.writes {
                "需单次授权"
            } else {
                "关闭"
            }),
        );
        for name in hub.runners.keys() {
            ui::kv("已登记机器", Some(name));
        }
    } else {
        ui::hint("尚未创建 Hub 配置");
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
    if args.is_empty() && !ui::interactive() {
        ensure(home)?;
        ui::ok("已初始化或校验 FunFleet Hub 配置。");
        return Ok(());
    }
    // clap 的默认诊断会回显误放在命令行中的令牌或含凭据的 URL。
    let mut opts =
        Options::try_parse_from(std::iter::once("config").chain(args.iter().map(String::as_str)))
            .map_err(|_| anyhow!("配置参数无效，请查看 fundeploy service funfleet config --help"))?;
    let previous = read_optional(home)?;
    let mut config = match &previous {
        Some(old) => old.clone(),
        None => HubConfig::fresh()?,
    };
    let interactive = args.is_empty();
    if interactive {
        opts.prompt(&config)?;
        let hint = if previous.is_some() {
            "回车保留"
        } else {
            "回车随机生成"
        };
        let key = ui::password(&format!("所有者令牌（{hint}）"))?;
        if !key.is_empty() {
            config.token = key;
        }
    } else if opts.owner_from_env {
        config.token = env::opt("FUNFLEET_TOKEN").context("请设置 FUNFLEET_TOKEN")?;
    }
    if let Some(port) = opts.port {
        if port.get() != config.port
            && config
                .url
                .as_deref()
                .is_some_and(|s| s.starts_with("http://"))
        {
            config.url = None;
        }
        config.port = port.get();
    }
    if let Some(url) = opts.url {
        config.url = (!url.is_empty()).then_some(url);
    }
    if let Some(enabled) = opts.writes {
        config.writes = enabled;
    }
    if let Some(name) = opts.runner {
        let key = if interactive {
            let known = previous
                .as_ref()
                .is_some_and(|old| old.runners.contains_key(&name));
            let hint = if known {
                "回车保留"
            } else {
                "回车随机生成"
            };
            let key = ui::password(&format!("Runner 令牌（{hint}）"))?;
            (!key.is_empty()).then_some(key)
        } else {
            env::opt("FUNFLEET_RUNNER_TOKEN")
        };
        if let Some(key) = key {
            config.runners.insert(name, key);
        } else if let std::collections::btree_map::Entry::Vacant(slot) = config.runners.entry(name)
        {
            slot.insert(random_token()?);
        }
    }
    if let Some(name) = opts.remove_runner {
        ensure!(config.runners.remove(&name).is_some(), "未配置该 Runner");
    }
    config.validate()?;
    ensure!(read_optional(home)? == previous, "配置已变化，请重新配置");
    if previous.is_some() {
        save_private(home, HUB, &config)?;
    } else {
        ensure!(
            persist(home, HUB, &config, false)?,
            "配置已变化，请重新配置"
        );
    }
    if config
        .url
        .as_deref()
        .is_some_and(|s| s.starts_with("https://"))
    {
        ui::hint("Hub 仍只监听本机。请为远程入口配置 HTTPS 反向代理及访问控制列表。");
    }
    ui::ok("已保存 Hub 配置。运行 fundeploy service funfleet restart 应用更改。");
    Ok(())
}

pub(super) fn token(home: &Path, args: &[String]) -> Result<()> {
    // SAFETY: 只查询标准输出所在终端的前台进程组和当前进程组。
    ensure!(
        ui::interactive() && unsafe { libc::tcgetpgrp(libc::STDOUT_FILENO) == libc::getpgrp() },
        "令牌只在前台交互终端显示"
    );
    let config = read(home)?;
    let value = config.select(args)?;
    ui::warn("请妥善保管此令牌。Runner 只应使用对应机器的令牌。");
    ui::info(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn first_install_creates_two_private_tokens_once() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("funfleet");
        let path = home.join("hub.json");
        ensure(&home)?;
        assert_eq!(home.metadata()?.mode() & 0o7777, 0o700);
        assert_eq!(path.metadata()?.mode() & 0o7777, 0o600);
        let config = read(&home)?;
        let owner = config.select(&[])?;
        let runner = config.select(&["local".into()])?;
        assert!(owner != runner);
        for value in [owner, runner] {
            assert!(value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        assert!(config.select(&["missing".into()]).is_err());
        assert!(config.select(&["local".into(), "other".into()]).is_err());
        let saved = fs::read(&path)?;
        ensure(&home)?;
        assert!(fs::read(path)? == saved);
        Ok(())
    }

    #[test]
    fn preserves_custom_runner_names_and_credentials() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("funfleet");
        ensure(&home)?;
        let owner = "O".repeat(32);
        let runner = "R".repeat(32);
        let saved = format!(r#"{{"token":"{owner}","runners":{{"工作站":"{runner}"}}}}"#);
        let path = home.join("hub.json");
        fs::write(&path, &saved)?;
        ensure(&home)?;
        let config = read(&home)?;
        assert_eq!(config.port, 8820);
        assert!(config.url.is_none() && !config.writes);
        assert!(config.select(&[])? == owner);
        assert!(config.select(&["工作站".into()])? == runner);
        assert!(fs::read_to_string(path)? == saved);
        Ok(())
    }

    #[test]
    fn only_accepts_trusted_roots_and_normalizes_gateway_paths() -> Result<()> {
        assert_eq!(endpoint("http://127.0.0.1:80/", true)?, "http://127.0.0.1");
        assert_eq!(endpoint("https://hub.test/", true)?, "https://hub.test");
        assert_eq!(endpoint("https://api.test", false)?, "https://api.test/v1");
        assert_eq!(
            endpoint("http://localhost:8000/api/", false)?,
            "http://localhost:8000/api"
        );
        for raw in [
            "http://hub.test",
            "http://localhost",
            "http://[::1]",
            "http://127.1",
            "https://hub.test/private",
            "https://hub.test/a/..",
            "https://@hub.test",
            "https://hub.test:0",
            "https://hub.test?key=x",
            "https://hub.test#x",
        ] {
            assert!(endpoint(raw, true).is_err());
        }
        assert!(endpoint("https://user:secret@api.test/v1", false).is_err());
        Ok(())
    }

    #[test]
    fn updates_only_requested_fields_and_rejects_partial_changes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("funfleet");
        let apply = |args: &[&str]| {
            configure(
                &home,
                &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
        };
        assert!(read_optional(&home)?.is_none());
        assert!(apply(&["--port", "0"]).is_err() && !home.exists());
        ensure(&home)?;
        let before = read(&home)?;
        apply(&[
            "--port",
            "9910",
            "--url",
            "https://hub.test/",
            "--writes",
            "true",
        ])?;
        let updated = read(&home)?;
        assert!(updated.port == 9910 && updated.writes);
        assert_eq!(updated.url.as_deref(), Some("https://hub.test"));
        assert!(before.token == updated.token && before.runners == updated.runners);
        for args in [
            ["--remove-runner", "local"],
            ["--remove-runner", "missing"],
            ["--url", "http://127.0.0.1:8820"],
            ["--url", "https://private-input@hub.test/"],
            ["--token", "private-input"],
        ] {
            let error = apply(&args).unwrap_err();
            assert!(!format!("{error:#}").contains("private-input"));
            assert!(read(&home)? == updated);
        }
        apply(&["--writes", "false", "--url", ""])?;
        let local = read(&home)?;
        assert!(!local.writes && local.url.is_none() && local.port == 9910);
        Ok(())
    }

    #[test]
    fn invalid_data_is_never_replaced_or_echoed() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("funfleet");
        ensure(&home)?;
        let path = home.join("hub.json");
        let owner = "O".repeat(32);
        let runner = "R".repeat(32);
        for entries in [
            String::new(),
            format!(r#""  ":"{runner}""#),
            format!(r#""a":"{owner}""#),
            format!(r#""a":"{runner}","b":"{runner}""#),
            format!(r#""a":"{owner}","a":"{runner}""#),
            format!(r#""a":"{runner}\n""#),
            r#""a":"short""#.into(),
            format!(r#""a":{{"{runner}":true}}"#),
        ] {
            let raw = format!(r#"{{"token":"{owner}","runners":{{{entries}}}}}"#);
            fs::write(&path, &raw)?;
            let error = ensure(&home).unwrap_err();
            let message = format!("{error:#}");
            assert!(!message.contains(&owner) && !message.contains(&runner));
            assert!(fs::read_to_string(&path)? == raw);
        }
        Ok(())
    }

    #[test]
    fn rejects_links_and_open_permissions_without_repairing_them() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("funfleet");
        ensure(&home)?;
        let alias = root.path().join("alias");
        symlink(&home, &alias)?;
        assert!(ensure(&alias).is_err());
        let path = home.join("hub.json");
        let other = root.path().join("other");
        fs::rename(&path, &other)?;
        symlink(&other, &path)?;
        assert!(ensure(&home).is_err() && path.is_symlink());
        assert!(save_private(&home, HUB, &true).is_err());
        assert!(save_private(&home, "../other", &true).is_err());
        fs::remove_file(&path)?;
        fs::hard_link(&other, &path)?;
        assert!(read(&home).is_err());
        fs::remove_file(other)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
        assert!(ensure(&home).is_err());
        assert_eq!(path.metadata()?.mode() & 0o777, 0o640);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o750))?;
        assert!(ensure(&home).is_err());
        assert_eq!(home.metadata()?.mode() & 0o777, 0o750);
        Ok(())
    }
}
