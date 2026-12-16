//! frpc 主动连接 frps，客户端的 serverPort 不能当成本机监听端口。
use std::io::{Read, Write};
use std::net::IpAddr;
use std::num::NonZeroU16;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use clap::{CommandFactory, Parser};
use toml_edit::{value, ArrayOfTables, DocumentMut, Item, Table};

use super::config;
use super::daemon::{Daemon, DaemonSpec, Github, Proc};
use super::Extra;
use crate::common::{cmd, env};
use crate::ui;

const LOCAL: &str = "127.0.0.1";
const DEFAULT_PORT: u16 = 7000;

pub struct Frp {
    spec: DaemonSpec,
    server: bool,
}

fn home(name: &str) -> PathBuf {
    env::opt(&format!("{}_SERVICE_HOME", name.to_uppercase()))
        .map(|v| env::expand_tilde(&v))
        .unwrap_or_else(|| env::home().join(".farfarfun").join(name))
}

pub fn server() -> Frp {
    Frp::new("frps", true)
}

pub fn client() -> Frp {
    Frp::new("frpc", false)
}

fn read_config(path: &Path) -> Result<DocumentMut> {
    let meta =
        std::fs::symlink_metadata(path).with_context(|| format!("读不了 {}", path.display()))?;
    ensure!(meta.is_file(), "{} 必须是普通文件", path.display());
    ensure!(
        meta.permissions().mode() & 0o077 == 0,
        "配置文件含令牌，请执行 chmod 600 {}",
        path.display()
    );
    let text =
        std::fs::read_to_string(path).with_context(|| format!("读不了 {}", path.display()))?;
    text.parse()
        .map_err(|_| anyhow::anyhow!("{} 的 TOML 格式有误，已保留原文件", path.display()))
}

fn token(doc: &DocumentMut) -> Option<&str> {
    doc.get("auth")?
        .get("token")?
        .as_str()
        .filter(|t| !t.trim().is_empty())
}

fn validate(doc: &DocumentMut, server: bool) -> Result<(&str, u16)> {
    ensure!(token(doc).is_some(), "请配置 auth.token");
    let (addr, port) = if server {
        ("bindAddr", "bindPort")
    } else {
        ("serverAddr", "serverPort")
    };
    let host = doc
        .get(addr)
        .and_then(Item::as_str)
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("请配置 {addr}"))?;
    if server {
        host.parse::<IpAddr>().context("bindAddr 需要 IP 地址")?;
        doc.get("proxyBindAddr")
            .and_then(Item::as_str)
            .context("请显式配置 proxyBindAddr")?
            .parse::<IpAddr>()
            .context("proxyBindAddr 需要 IP 地址")?;
    } else {
        ensure!(
            host.parse::<IpAddr>().is_ok()
                || host.split('.').all(|label| !label.is_empty()
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')),
            "serverAddr 需要 IP 地址或主机名，端口请单独指定"
        );
    }
    let number = doc
        .get(port)
        .and_then(Item::as_integer)
        .and_then(|n| u16::try_from(n).ok().and_then(NonZeroU16::new))
        .with_context(|| format!("{port} 应在 1 到 65535 之间"))?;
    Ok((host, number.get()))
}

#[derive(Parser)]
#[command(
    bin_name = "fundeploy service frps config",
    about = "配置服务端。令牌从 FRP_TOKEN 或交互输入读取"
)]
struct ServerArgs {
    /// 客户端连接的监听地址
    #[arg(long)]
    bind_addr: Option<IpAddr>,
    /// 客户端连接的监听端口
    #[arg(long)]
    bind_port: Option<NonZeroU16>,
    /// TCP 代理端口的监听地址
    #[arg(long)]
    proxy_bind_addr: Option<IpAddr>,
}

#[derive(Parser)]
#[command(
    bin_name = "fundeploy service frpc config",
    about = "配置客户端和 TCP 映射。令牌从 FRP_TOKEN 或交互输入读取"
)]
struct ClientArgs {
    /// frps 的主机名或 IP 地址
    #[arg(long)]
    server_addr: Option<String>,
    /// frps 的监听端口
    #[arg(long)]
    server_port: Option<NonZeroU16>,
    /// 新增或更新同名 TCP 映射
    #[arg(long, requires_all=["local_port", "remote_port"])]
    name: Option<String>,
    /// 本地服务地址，新增时默认 127.0.0.1
    #[arg(long, requires = "name")]
    local_ip: Option<IpAddr>,
    /// 本地服务端口
    #[arg(long, requires = "name")]
    local_port: Option<NonZeroU16>,
    /// frps 端的映射端口
    #[arg(long, requires = "name")]
    remote_port: Option<NonZeroU16>,
}

fn prompt_port(doc: &DocumentMut, key: &str, prompt: &str) -> Result<NonZeroU16> {
    let port = doc
        .get(key)
        .and_then(Item::as_integer)
        .unwrap_or(DEFAULT_PORT.into());
    Ok(ui::input(prompt, &port.to_string())?.parse()?)
}

fn set_proxy(doc: &mut DocumentMut, args: &ClientArgs) -> Result<()> {
    let Some(name) = &args.name else {
        return Ok(());
    };
    ensure!(!name.trim().is_empty(), "映射名称不能为空");
    let local = args.local_port.context("缺少本地端口")?;
    let remote = args.remote_port.context("缺少远端端口")?;
    if !doc.contains_key("proxies") {
        doc["proxies"] = Item::ArrayOfTables(ArrayOfTables::new());
    }
    let proxies = doc["proxies"]
        .as_array_of_tables_mut()
        .context("请用 [[proxies]] 配置映射")?;
    let mut index = None;
    for (i, proxy) in proxies.iter().enumerate() {
        if proxy.get("name").and_then(Item::as_str) == Some(name) {
            ensure!(index.is_none(), "存在重复的映射名称");
            ensure!(
                proxy.get("type").and_then(Item::as_str) == Some("tcp"),
                "不能覆盖同名的非 TCP 映射"
            );
            index = Some(i);
        } else if proxy.get("type").and_then(Item::as_str) == Some("tcp") {
            ensure!(
                proxy.get("remotePort").and_then(Item::as_integer) != Some(remote.get().into()),
                "远端端口已用于其他 TCP 映射"
            );
        }
    }
    let i = index.unwrap_or_else(|| {
        let mut proxy = Table::new();
        proxy["name"] = value(name.as_str());
        proxy["type"] = value("tcp");
        proxy["localIP"] = value(LOCAL);
        proxies.push(proxy);
        proxies.len() - 1
    });
    let proxy = proxies.get_mut(i).context("找不到 TCP 映射")?;
    if let Some(ip) = args.local_ip {
        proxy["localIP"] = value(ip.to_string());
    }
    proxy["localPort"] = value(i64::from(local.get()));
    proxy["remotePort"] = value(i64::from(remote.get()));
    Ok(())
}

impl Frp {
    fn new(name: &str, server: bool) -> Self {
        let root = home(name);
        let data = root.join("data");
        let file = format!("{name}.toml");
        // 没有可用的配置时，stop 只能复查 PID，不能清理默认端口的其他进程。
        let doc = if server && root.is_absolute() {
            read_config(&data.join(&file)).ok()
        } else {
            None
        };
        let (addr, port) = doc
            .as_ref()
            .and_then(|d| validate(d, true).ok())
            .unwrap_or((LOCAL, 0));
        let process = Proc::new("main", name, name, addr, port, data)
            .args(vec!["-c".into(), file])
            .unset("FRP_TOKEN");
        let source = Github {
            repo: "fatedier/frp".into(),
            asset: Box::new(|tag, p| {
                format!(
                    "frp_{}_{}_{}.tar.gz",
                    tag.trim_start_matches('v'),
                    p.os.go(),
                    p.arch.go()
                )
            }),
            strip: 1,
            binary_name: name.into(),
            scan: 10,
        };
        let summary = if server {
            "FRP 服务端"
        } else {
            "FRP 客户端"
        };
        Self {
            spec: DaemonSpec::new(name, summary, root, source, vec![process]),
            server,
        }
    }

    fn path(&self) -> PathBuf {
        self.spec
            .data_dir()
            .join(format!("{}.toml", self.spec.name))
    }

    // 客户端可沿用本机服务端的自定义端口，服务端不跟随客户端更改监听端口。
    fn local_peer(&self) -> Option<(u16, String)> {
        let peer = if self.server { "frpc" } else { "frps" };
        let file = home(peer).join(format!("data/{peer}.toml"));
        if !file.is_absolute() {
            return None;
        }
        let doc = read_config(&file).ok()?;
        let (host, port) = validate(&doc, !self.server).ok()?;
        if host != LOCAL || (self.server && port != DEFAULT_PORT) {
            return None;
        }
        Some((port, token(&doc)?.to_owned()))
    }

    fn initial(&self) -> Result<DocumentMut> {
        let mut doc = DocumentMut::new();
        let peer = self.local_peer();
        let port = peer.as_ref().map_or(DEFAULT_PORT, |p| p.0);
        if self.server {
            doc["bindAddr"] = value(LOCAL);
            doc["bindPort"] = value(i64::from(DEFAULT_PORT));
            doc["proxyBindAddr"] = value(LOCAL);
        } else {
            doc["serverAddr"] = value(LOCAL);
            doc["serverPort"] = value(i64::from(port));
            doc["loginFailExit"] = value(true);
        }
        let mut auth = Table::new();
        auth["method"] = value("token");
        let secret = match env::opt("FRP_TOKEN").or_else(|| peer.map(|p| p.1)) {
            Some(t) => t,
            None => {
                let mut bytes = [0u8; 32];
                std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
                hex::encode(bytes)
            }
        };
        auth["token"] = value(secret);
        doc["auth"] = Item::Table(auth);
        Ok(doc)
    }

    fn verify(&self, app: &Path, path: &Path) -> Result<()> {
        let bin = app.join(&self.spec.name);
        let out = cmd::try_run_timeout_with(
            [
                bin.as_os_str(),
                "verify".as_ref(),
                "-c".as_ref(),
                path.as_os_str(),
            ],
            &[("FRP_TOKEN".into(), None)],
            Duration::from_secs(10),
        )?
        .context("FRP 配置校验超时")?;
        ensure!(
            out.success(),
            "{} 配置校验失败，请检查 {}",
            self.spec.name,
            self.path().display()
        );
        Ok(())
    }

    fn configure(&self, args: &[String]) -> Result<()> {
        let path = self.path();
        self.spec.validate()?;
        let exists = path.try_exists()?;
        let mut doc = if exists {
            read_config(&path)?
        } else {
            self.initial()?
        };
        let interactive = args.is_empty() && ui::interactive();
        let argv = std::iter::once("config").chain(args.iter().map(String::as_str));
        let mut new_remote = false;
        if self.server {
            let mut opts = ServerArgs::try_parse_from(argv)?;
            if interactive {
                let addr = doc.get("bindAddr").and_then(Item::as_str).unwrap_or(LOCAL);
                opts.bind_addr = Some(ui::input("客户端连接的监听 IP", addr)?.parse()?);
                opts.bind_port = Some(prompt_port(&doc, "bindPort", "监听端口")?);
                let proxy_addr = doc
                    .get("proxyBindAddr")
                    .and_then(Item::as_str)
                    .unwrap_or(LOCAL);
                opts.proxy_bind_addr = Some(ui::input("代理端口监听 IP", proxy_addr)?.parse()?);
            }
            if let Some(ip) = opts.bind_addr {
                doc["bindAddr"] = value(ip.to_string());
            }
            if let Some(port) = opts.bind_port {
                doc["bindPort"] = value(i64::from(port.get()));
            }
            if let Some(ip) = opts.proxy_bind_addr {
                doc["proxyBindAddr"] = value(ip.to_string());
            }
        } else {
            let mut opts = ClientArgs::try_parse_from(argv)?;
            let host = doc
                .get("serverAddr")
                .and_then(Item::as_str)
                .unwrap_or(LOCAL);
            if interactive {
                opts.server_addr = Some(ui::input("frps 地址", host)?);
                opts.server_port = Some(prompt_port(&doc, "serverPort", "frps 端口")?);
                let name = ui::input("新增或更新的 TCP 映射名（留空跳过）", "")?;
                if !name.is_empty() {
                    opts.name = Some(name);
                    opts.local_ip = Some(ui::input("本地 IP", LOCAL)?.parse()?);
                    opts.local_port = Some(ui::input("本地端口", "")?.parse()?);
                    opts.remote_port = Some(ui::input("远端端口", "")?.parse()?);
                }
            }
            if let Some(addr) = &opts.server_addr {
                new_remote = addr != host && addr != LOCAL && addr != "::1" && addr != "localhost";
                doc["serverAddr"] = value(addr);
            }
            if let Some(port) = opts.server_port {
                doc["serverPort"] = value(i64::from(port.get()));
            }
            set_proxy(&mut doc, &opts)?;
        }
        let mut secret = env::opt("FRP_TOKEN");
        if interactive && secret.is_none() {
            let input = ui::password(if new_remote {
                "新服务器的共享令牌"
            } else {
                "共享令牌（留空保留）"
            })?;
            if !input.trim().is_empty() {
                secret = Some(input);
            }
        }
        ensure!(
            !new_remote || secret.is_some(),
            "切换到远端 frps 时，请通过 FRP_TOKEN 或交互输入提供该服务器的共享令牌"
        );
        if let Some(t) = secret {
            if !doc.contains_key("auth") {
                doc["auth"] = Item::Table(Table::new());
            }
            let auth = doc
                .get_mut("auth")
                .and_then(Item::as_table_like_mut)
                .context("请先配置 [auth]")?;
            auth.insert("token", value(t));
        }
        validate(&doc, self.server)?;
        config::ensure_private_dir(&self.spec.data_dir())?;
        let mut staged = tempfile::Builder::new()
            .suffix(".toml")
            .tempfile_in(self.spec.data_dir())?;
        staged.write_all(doc.to_string().as_bytes())?;
        if self.spec.app_dir().join(&self.spec.name).is_file() {
            self.verify(&self.spec.app_dir(), staged.path())?;
        }
        if exists {
            staged.persist(&path)?;
        } else {
            staged.persist_noclobber(&path)?;
        }
        ui::ok(format!("配置已保存到 {}", path.display()));
        ui::hint(format!(
            "启动或重启后生效：fundeploy service {} restart",
            self.spec.name
        ));
        Ok(())
    }
}

impl Daemon for Frp {
    fn spec(&self) -> &DaemonSpec {
        &self.spec
    }

    fn require_checksum(&self) -> bool {
        true
    }

    fn validate_staging(&self, staging: &Path) -> Result<()> {
        if self.path().try_exists()? {
            validate(&read_config(&self.path())?, self.server)?;
            self.verify(staging, &self.path())?;
        }
        Ok(())
    }

    fn post_install(&self) -> Result<()> {
        let path = self.path();
        config::ensure_private_dir(&self.spec.data_dir())?;
        if !path.try_exists()? {
            config::write_if_absent(&path, &self.initial()?.to_string())?;
        }
        self.ensure_config()?;
        ui::hint(format!(
            "配置文件 {}，修改请运行 fundeploy service {} config",
            path.display(),
            self.spec.name
        ));
        Ok(())
    }

    fn ensure_config(&self) -> Result<()> {
        let path = self.path();
        validate(&read_config(&path)?, self.server)?;
        self.verify(&self.spec.app_dir(), &path)
    }

    fn extra_status(&self) -> Result<()> {
        ui::hint(format!("配置文件 {}", self.path().display()));
        if self.path().try_exists()? {
            let doc = read_config(&self.path())?;
            let (host, port) = validate(&doc, self.server)?;
            if !self.server {
                ui::info(format!("目标 frps {host}:{port}"));
            }
        }
        Ok(())
    }

    fn extras(&self) -> &'static [Extra] {
        &[Extra {
            name: "config",
            about: "配置连接、认证与端口",
        }]
    }

    fn extra(&self, name: &str, args: &[String]) -> Result<()> {
        ensure!(name == "config", "未知动作 {name}");
        if matches!(args, [arg] if arg == "--help" || arg == "-h") {
            let mut command = if self.server {
                ServerArgs::command()
            } else {
                ClientArgs::command()
            };
            command.print_help()?;
            return Ok(());
        }
        self.configure(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::env::test_env::EnvGuard;
    use crate::common::platform::{Arch, Os, Platform};

    #[test]
    fn 两端按同一发布包安装且保留原配置() {
        let dir = tempfile::tempdir().unwrap();
        let client_home = dir.path().join("client");
        let server_home = dir.path().join("server");
        let _env = EnvGuard::set(&[
            ("FRPC_SERVICE_HOME", client_home.to_str()),
            ("FRPS_SERVICE_HOME", server_home.to_str()),
            ("FRP_TOKEN", Some("initial")),
        ]);
        for service in [client(), server()] {
            let source = &service.spec.source;
            assert!(service.require_checksum());
            assert_eq!(source.repo, "fatedier/frp");
            assert_eq!(source.strip, 1);
            for (os, arch, suffix) in [
                (Os::Linux, Arch::X86_64, "linux_amd64"),
                (Os::Linux, Arch::Aarch64, "linux_arm64"),
                (Os::MacOs, Arch::X86_64, "darwin_amd64"),
                (Os::MacOs, Arch::Aarch64, "darwin_arm64"),
            ] {
                assert_eq!(
                    (source.asset)("v0.72.1", Platform { os, arch }),
                    format!("frp_0.72.1_{suffix}.tar.gz")
                );
            }
            let app = service.spec.app_dir();
            std::fs::create_dir_all(&app).unwrap();
            let bin = app.join(&service.spec.name);
            std::fs::write(&bin, "#!/bin/sh\n[ \"$1 $2\" = 'verify -c' ] && [ -f \"$3\" ] && [ -z \"$FRP_TOKEN\" ]\n").unwrap();
            std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o700)).unwrap();
            service.post_install().unwrap();
            let file = service.path();
            let original = std::fs::read_to_string(&file).unwrap();
            assert!(original.contains("initial"));
            let edited = original.replace("initial", "changed");
            std::fs::write(&file, &edited).unwrap();
            service.validate_staging(&app).unwrap();
            service.post_install().unwrap();
            assert_eq!(std::fs::read_to_string(file).unwrap(), edited);
        }
    }
}
