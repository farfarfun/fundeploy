//! FunClash 代理客户端与远程网页面板服务。
//!
//! 生命周期：
//! - `install` / `upgrade` / `rollback`：Linux 优先走 GitHub Release `.deb`/`.rpm`（或已配置的 apt 源）
//!   以自动补齐 Xvfb/GTK 运行依赖，无 root 或显式指定时走免 root AppImage；macOS 走 Homebrew cask。
//! - `start` / `run`：Linux 默认开启远程面板与局域网访问，macOS 使用桌面应用设置。
//!   端口就绪后显示面板链接，重定向时隐藏令牌。
//! - `stop` / `restart` / `status` / `uninstall`：PID 文件 + 端口校验收尾，并支持 `url` / `open` / `logs` 额外动作。

use std::io::IsTerminal;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
#[cfg(target_os = "macos")]
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;

use super::{force_free_port, uninstall_env_var, Extra, Service};
#[cfg(not(target_os = "macos"))]
use super::{wait_for_pid_listener, ListenWait};
use crate::common::asset;
use crate::common::cmd::{self, EnvEdit};
use crate::common::download;
use crate::common::env;
use crate::common::github::{self, Release};
use crate::common::platform::{Os, Platform};
use crate::common::pm::Pm;
use crate::common::{archive, port, proc};
use crate::ui;

const DEFAULT_REPO: &str = "farfarfun/funclash";
const DEFAULT_PANEL_PORT: u16 = 8818;
const START_TIMEOUT: Duration = Duration::from_secs(45);
const STOP_GRACE: Duration = Duration::from_secs(15);
const APPIMAGE_NAME: &str = "FunClash.AppImage";
const FARFARFUN_APT_LIST: &str = "/etc/apt/sources.list.d/farfarfun.list";

pub const EXTRAS: &[Extra] = &[
    Extra {
        name: "url",
        about: "打印远程面板的本机与局域网访问链接",
    },
    Extra {
        name: "open",
        about: "用默认浏览器打开远程面板",
    },
    Extra {
        name: "logs",
        about: "查看面板运行日志 [-n 行数]",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstallMethod {
    Apt,
    Deb,
    Rpm,
    AppImage,
    Brew,
}

impl InstallMethod {
    fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "apt" => Ok(Self::Apt),
            "deb" => Ok(Self::Deb),
            "rpm" => Ok(Self::Rpm),
            "appimage" => Ok(Self::AppImage),
            "brew" | "cask" => Ok(Self::Brew),
            other => {
                bail!("不支持的 FUNCLASH_INSTALL_METHOD={other}（支持 apt/deb/rpm/appimage/brew）")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct PanelSettings {
    #[serde(default)]
    enabled: bool,
    #[serde(rename = "allowLan", default)]
    allow_lan: bool,
    #[serde(default = "default_panel_port")]
    port: u16,
    #[serde(default)]
    token: String,
}

fn default_panel_port() -> u16 {
    DEFAULT_PANEL_PORT
}

pub struct Funclash {
    repo: String,
    home: PathBuf,
    data_dir: PathBuf,
    port: u16,
    allow_lan: bool,
    bin_override: Option<PathBuf>,
    version: Option<String>,
    asset: Option<String>,
    install_method: Option<String>,
}

impl Funclash {
    pub fn from_env() -> Self {
        let saved = super::settings::Settings::load("funclash");
        let home = env::opt("FUNCLASH_HOME")
            .map(|s| env::expand_tilde(&s))
            .unwrap_or_else(|| env::home().join(".farfarfun/funclash"));
        let data_dir = saved
            .opt("FUNCLASH_DATA_DIR")
            .map(|s| env::expand_tilde(&s))
            .unwrap_or_else(|| home.join("data"));
        let port = env::port(
            "FUNCLASH_PANEL_PORT",
            env::port(
                "FUNCLASH_PORT",
                saved.stored_port("FUNCLASH_PANEL_PORT", DEFAULT_PANEL_PORT),
            ),
        );
        let allow_lan = saved.flag("FUNCLASH_ALLOW_LAN", true);

        Self {
            repo: env::str_or("FUNCLASH_GITHUB_REPO", DEFAULT_REPO),
            home,
            data_dir,
            port,
            allow_lan,
            bin_override: env::opt("FUNCLASH_BIN").map(|s| env::expand_tilde(&s)),
            version: env::opt("FUNCLASH_VERSION"),
            asset: env::opt("FUNCLASH_ASSET"),
            install_method: env::opt("FUNCLASH_INSTALL_METHOD"),
        }
    }

    fn appimage_path(&self) -> PathBuf {
        self.home.join("bin").join(APPIMAGE_NAME)
    }

    fn version_file(&self) -> PathBuf {
        self.home.join("version")
    }

    fn pid_file(&self) -> PathBuf {
        self.home.join("run/panel.pid")
    }

    fn log_file(&self) -> PathBuf {
        self.home.join("log/panel.log")
    }

    fn appimage_version(&self) -> Option<String> {
        if !self.appimage_path().is_file() {
            return None;
        }
        let v = std::fs::read_to_string(self.version_file()).ok()?;
        let v = v.trim().to_string();
        (!v.is_empty()).then_some(v)
    }

    fn apt_version(&self) -> Option<String> {
        let out =
            cmd::try_run(["dpkg-query", "-W", "-f=${Status}\t${Version}", "funclash"]).ok()?;
        if !out.success() {
            return None;
        }
        parse_dpkg_status(&out.stdout)
    }

    fn rpm_version(&self) -> Option<String> {
        if !cmd::has("rpm") {
            return None;
        }
        let out = cmd::try_run(["rpm", "-q", "--qf", "%{VERSION}", "funclash"]).ok()?;
        if !out.success() {
            return None;
        }
        let v = out.stdout.trim();
        (!v.is_empty()).then(|| v.to_string())
    }

    fn brew_version(&self) -> Option<String> {
        if !cmd::has("brew") {
            return None;
        }
        let out = cmd::try_run(["brew", "list", "--versions", "--cask", "funclash"]).ok()?;
        if !out.success() {
            return None;
        }
        out.stdout.split_whitespace().nth(1).map(str::to_string)
    }

    fn installed_version(&self) -> Option<String> {
        self.appimage_version()
            .or_else(|| self.apt_version())
            .or_else(|| self.rpm_version())
            .or_else(|| self.brew_version())
    }

    fn resolve_binary(&self) -> Option<PathBuf> {
        if let Some(bin) = &self.bin_override {
            if bin.is_file() {
                return Some(bin.clone());
            }
        }
        let appimage = self.appimage_path();
        if appimage.is_file() {
            return Some(appimage);
        }
        #[cfg(target_os = "macos")]
        {
            let candidates = [
                PathBuf::from("/Applications/FunClash.app/Contents/MacOS/FunClash"),
                env::home().join("Applications/FunClash.app/Contents/MacOS/FunClash"),
            ];
            for path in candidates {
                if path.is_file() {
                    return Some(path);
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            let candidates = [
                PathBuf::from("/usr/share/funclash/FunClash"),
                PathBuf::from("/usr/share/FunClash/FunClash"),
                PathBuf::from("/opt/funclash/FunClash"),
                PathBuf::from("/opt/FunClash/FunClash"),
            ];
            for path in candidates {
                if path.is_file() {
                    return Some(path);
                }
            }
        }
        cmd::find("FunClash")
            .or_else(|| cmd::find("funclash"))
            .map(PathBuf::from)
    }

    fn require_binary(&self) -> Result<PathBuf> {
        self.resolve_binary().ok_or_else(|| {
            anyhow!("FunClash 尚未安装，请先运行: fundeploy service funclash install")
        })
    }

    fn is_running(&self) -> bool {
        if port::is_listening("127.0.0.1", self.panel_port()) {
            return true;
        }
        proc::read_pid_file(&self.pid_file()).is_some_and(proc::is_alive)
    }

    fn owns_pid(&self, pid: i32) -> bool {
        let data_marker = self.data_dir.to_string_lossy();
        let cmdline = read_cmdline(pid).unwrap_or_default();
        let lower = cmdline.to_ascii_lowercase();
        lower.contains("funclash")
            && (data_marker.is_empty() || cmdline.contains(data_marker.as_ref()))
    }

    fn resolve_install_method(
        &self,
        plat: Platform,
        version: Option<&str>,
        prefer_existing: bool,
    ) -> Result<InstallMethod> {
        if let Some(raw) = &self.install_method {
            return InstallMethod::parse(raw);
        }
        if plat.os == Os::MacOs {
            if !cmd::has("brew") {
                bail!("macOS 需要先安装 Homebrew: fundeploy tool brew install");
            }
            return Ok(InstallMethod::Brew);
        }
        if prefer_existing {
            if self.appimage_path().is_file() {
                return Ok(InstallMethod::AppImage);
            }
            if self.apt_version().is_some() {
                return Ok(
                    if version.is_none() && Path::new(FARFARFUN_APT_LIST).is_file() {
                        InstallMethod::Apt
                    } else {
                        InstallMethod::Deb
                    },
                );
            }
            if self.rpm_version().is_some() {
                return Ok(InstallMethod::Rpm);
            }
        }
        let can_elevate = is_root() || cmd::has("sudo");
        if cmd::has("apt-get") && can_elevate {
            if version.is_none() && Path::new(FARFARFUN_APT_LIST).is_file() {
                return Ok(InstallMethod::Apt);
            }
            return Ok(InstallMethod::Deb);
        }
        if (cmd::has("dnf") || cmd::has("yum")) && can_elevate {
            return Ok(InstallMethod::Rpm);
        }
        Ok(InstallMethod::AppImage)
    }

    fn fetch_release(&self, version: Option<&str>) -> Result<Release> {
        match version {
            Some(v) => github::by_tag(&self.repo, &github::tag_of(v)?),
            None => github::latest(&self.repo),
        }
    }

    fn choose_asset<'a>(
        &self,
        release: &'a Release,
        plat: Platform,
        exts: &[&str],
    ) -> Result<&'a github::Asset> {
        if let Some(name) = &self.asset {
            return release.asset(name).ok_or_else(|| {
                anyhow!(
                    "{} 上没有附件 {name}。可用附件: {}",
                    release.tag_name,
                    asset::names(release)
                )
            });
        }
        asset::pick_ext(&release.assets, plat, exts).ok_or_else(|| {
            anyhow!(
                "{} 里没有适配本机（{} {}，后缀 {:?}）的安装包。\n可用附件: {}\n可设 FUNCLASH_ASSET=<附件名> 手动指定。",
                release.tag_name,
                plat.os.go(),
                plat.arch.go(),
                exts,
                asset::names(release)
            )
        })
    }

    fn download_verified_asset(
        &self,
        release: &Release,
        want: &github::Asset,
        dest: &Path,
    ) -> Result<()> {
        ui::step(format!("下载 {} {}", release.tag_name, want.name));
        download::hint_mirror();
        let got_sha = download::to_file_sha256(
            &want.browser_download_url,
            dest,
            &format!("funclash {}", release.tag_name),
        )?;
        let sums = release
            .checksums_url()
            .and_then(|u| download::get_text(u).ok());
        download::verify_hash(&got_sha, sums.as_deref(), &want.name)?;
        Ok(())
    }

    fn install_via_apt(&self, upgrade: bool) -> Result<()> {
        let verb = if upgrade { "升级" } else { "安装" };
        ui::step(format!("用 apt {verb} funclash"));
        let res = if upgrade {
            Pm::Apt.upgrade(&["funclash"])
        } else {
            Pm::Apt.install(&["funclash"])
        };
        res.with_context(|| {
            "apt 安装失败；可检查 /etc/apt/sources.list.d/farfarfun.list 或改设 FUNCLASH_INSTALL_METHOD=deb"
        })?;
        Ok(())
    }

    fn install_via_brew(&self, version: Option<&str>, upgrade: bool) -> Result<()> {
        if let Some(v) = version {
            bail!(
                "macOS Homebrew cask 不支持指定版本 {v}，请直接从 https://github.com/{}/releases 下载 dmg",
                self.repo
            );
        }
        let verb = if upgrade { "升级" } else { "安装" };
        ui::step(format!("用 Homebrew cask {verb} funclash"));
        let argv = if upgrade {
            vec!["brew", "upgrade", "--cask", "funclash"]
        } else {
            vec!["brew", "install", "--cask", "funclash"]
        };
        cmd::run(argv).with_context(|| {
            "请先运行 brew tap farfarfun/packages https://github.com/farfarfun/packages && brew trust farfarfun/packages"
        })?;
        Ok(())
    }

    fn install_via_deb(&self, plat: Platform, version: Option<&str>) -> Result<()> {
        let release = self.fetch_release(version)?;
        let want = self.choose_asset(&release, plat, &[".deb"])?;
        std::fs::create_dir_all(&self.home)
            .with_context(|| format!("建目录失败: {}", self.home.display()))?;
        let work = tempfile::Builder::new()
            .prefix(".tmp-deb-")
            .tempdir_in(&self.home)
            .with_context(|| format!("建临时目录失败: {}", self.home.display()))?;
        let deb_path = work.path().join(&want.name);
        self.download_verified_asset(&release, want, &deb_path)?;

        ui::step(format!("安装 deb 包 {}", want.name));
        let deb_str = deb_path.to_string_lossy().into_owned();
        let mut argv = Vec::new();
        if !is_root() && cmd::has("sudo") {
            argv.push("sudo".to_string());
        }
        argv.extend([
            "apt-get".to_string(),
            "install".to_string(),
            "-y".to_string(),
            "--allow-downgrades".to_string(),
            deb_str,
        ]);
        cmd::run(argv).with_context(|| "apt-get 安装 .deb 失败")?;
        Ok(())
    }

    fn install_via_rpm(&self, plat: Platform, version: Option<&str>) -> Result<()> {
        let release = self.fetch_release(version)?;
        let want = self.choose_asset(&release, plat, &[".rpm"])?;
        std::fs::create_dir_all(&self.home)
            .with_context(|| format!("建目录失败: {}", self.home.display()))?;
        let work = tempfile::Builder::new()
            .prefix(".tmp-rpm-")
            .tempdir_in(&self.home)
            .with_context(|| format!("建临时目录失败: {}", self.home.display()))?;
        let rpm_path = work.path().join(&want.name);
        self.download_verified_asset(&release, want, &rpm_path)?;

        let pm = if cmd::has("dnf") { "dnf" } else { "yum" };
        ui::step(format!("用 {pm} 安装 {}", want.name));
        let rpm_str = rpm_path.to_string_lossy().into_owned();
        let mut argv = Vec::new();
        if !is_root() && cmd::has("sudo") {
            argv.push("sudo".to_string());
        }
        argv.extend([
            pm.to_string(),
            "install".to_string(),
            "-y".to_string(),
            rpm_str,
        ]);
        cmd::run(argv).with_context(|| format!("{pm} 安装 .rpm 失败"))?;
        Ok(())
    }

    fn install_via_appimage(&self, plat: Platform, version: Option<&str>) -> Result<()> {
        let release = self.fetch_release(version)?;
        let want = self.choose_asset(&release, plat, &[".appimage"])?;
        std::fs::create_dir_all(&self.home)
            .with_context(|| format!("建目录失败: {}", self.home.display()))?;
        let work = tempfile::Builder::new()
            .prefix(".tmp-appimage-")
            .tempdir_in(&self.home)
            .with_context(|| format!("建临时目录失败: {}", self.home.display()))?;
        let tmp = work.path().join(&want.name);
        self.download_verified_asset(&release, want, &tmp)?;
        archive::make_executable(&tmp)?;

        let dest = self.appimage_path();
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&tmp, &dest)
            .with_context(|| format!("放置 AppImage 失败: {}", dest.display()))?;
        std::fs::write(self.version_file(), format!("{}\n", release.version()))
            .with_context(|| format!("写版本记录失败: {}", self.version_file().display()))?;
        Ok(())
    }

    fn headless_args(&self, binary: &Path) -> Vec<String> {
        let mut argv = vec![
            binary.to_string_lossy().into_owned(),
            "--headless".to_string(),
            "--accept-disclaimer".to_string(),
            "--panel".to_string(),
            if self.allow_lan {
                "--allow-lan".to_string()
            } else {
                "--no-allow-lan".to_string()
            },
            "--panel-port".to_string(),
            self.port.to_string(),
            "--data-dir".to_string(),
            self.data_dir.to_string_lossy().into_owned(),
        ];
        if cfg!(target_os = "macos") {
            argv.retain(|arg| arg != "--headless");
        }
        argv
    }

    fn headless_env(&self) -> Vec<EnvEdit> {
        // 清理 DISPLAY/WAYLAND_DISPLAY，确保无界面模式始终走独立虚拟显示，不抢占 SSH X11 或桌面会话。
        vec![
            ("DISPLAY".into(), None),
            ("WAYLAND_DISPLAY".into(), None),
            ("FUNCLASH_HEADLESS".into(), None),
        ]
    }

    fn read_panel_settings(&self) -> Option<PanelSettings> {
        #[cfg(target_os = "macos")]
        {
            let out = cmd::try_run([
                "defaults",
                "read",
                "com.farfarfun.funclash",
                "flutter.panel_settings",
            ])
            .ok()?;
            if !out.success() {
                return None;
            }
            serde_json::from_str(&out.stdout).ok()
        }
        #[cfg(not(target_os = "macos"))]
        {
            let raw =
                std::fs::read_to_string(self.data_dir.join("shared_preferences.json")).ok()?;
            parse_panel_settings_from_prefs(&raw)
        }
    }

    fn panel_port(&self) -> u16 {
        #[cfg(target_os = "macos")]
        if let Some(settings) = self.read_panel_settings() {
            return settings.port;
        }
        self.port
    }

    #[cfg(not(target_os = "macos"))]
    fn query_panel_link_from_cli(&self, binary: &Path) -> Option<String> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let argv = [
            binary.to_string_lossy().into_owned(),
            "--data-dir".to_string(),
            self.data_dir.to_string_lossy().into_owned(),
            "--panel-url".to_string(),
        ];
        let out = cmd::try_run_timeout_with(argv, &self.headless_env(), Duration::from_secs(20))
            .ok()??;
        extract_panel_url(&out.stdout).or_else(|| extract_panel_url(&out.stderr))
    }

    #[cfg(not(target_os = "macos"))]
    fn query_panel_link_from_log(&self) -> Option<String> {
        let tail = crate::common::fs::tail_lines(&self.log_file(), 80)?;
        extract_panel_url(&tail)
    }

    fn resolve_panel_info(&self) -> Option<PanelSettings> {
        if let Some(settings) = self.read_panel_settings() {
            if !settings.token.is_empty() {
                return Some(settings);
            }
        }
        #[cfg(target_os = "macos")]
        {
            None
        }
        #[cfg(not(target_os = "macos"))]
        {
            let url = self.query_panel_link_from_log().or_else(|| {
                self.resolve_binary()
                    .and_then(|b| self.query_panel_link_from_cli(&b))
            })?;
            parse_panel_url(&url, self.allow_lan)
        }
    }

    fn print_panel_links(&self, info: Option<&PanelSettings>, running: bool, explicit: bool) {
        let Some(info) = info else {
            #[cfg(target_os = "macos")]
            ui::warn("未能读取到面板访问令牌。请在 FunClash「设置 → 常规 → 远程面板」中复制链接。");
            #[cfg(not(target_os = "macos"))]
            ui::warn(format!(
                "未能读取到面板访问令牌；可查看日志 {} 或稍后执行 fundeploy service funclash url",
                self.log_file().display()
            ));
            return;
        };

        let token = if explicit || std::io::stdout().is_terminal() {
            &info.token
        } else {
            ui::hint("已隐藏面板令牌。完整链接请运行 fundeploy service funclash url。");
            "***"
        };
        let local_url = format_panel_url("127.0.0.1", info.port, token);
        let lan_ips = if info.allow_lan {
            detect_lan_ipv4s()
        } else {
            Vec::new()
        };

        ui::blank();
        ui::heading("远程面板链接");
        ui::info(format!("  本机访问:   {local_url}"));
        if info.allow_lan {
            if lan_ips.is_empty() {
                ui::info(format!(
                    "  局域网访问: http://<本机局域网IP>:{}/#token={}",
                    info.port, token
                ));
            } else {
                for ip in &lan_ips {
                    let lan_url = format_panel_url(&ip.to_string(), info.port, token);
                    ui::info(format!("  局域网访问: {lan_url}"));
                }
            }
            ui::hint(format!(
                "已开启局域网访问（监听 0.0.0.0:{}）；其他设备访问请确保防火墙放行 TCP {}，并使用新版 Chrome / Edge 打开完整链接。",
                info.port, info.port
            ));
        } else {
            ui::hint(
                "当前仅限本机访问（127.0.0.1）；如需局域网访问请取消 FUNCLASH_ALLOW_LAN=0 后重启。",
            );
        }
        if !running {
            ui::warn("面板当前未运行，执行 fundeploy service funclash start 启动后再访问。");
        }
    }

    fn extra_url(&self) -> Result<()> {
        let running = self.is_running();
        self.print_panel_links(self.resolve_panel_info().as_ref(), running, true);
        Ok(())
    }

    fn extra_open(&self) -> Result<()> {
        let info = self
            .resolve_panel_info()
            .context("未能读取到面板访问令牌。请先执行 fundeploy service funclash start")?;
        if !info.enabled || !port::is_listening("127.0.0.1", info.port) {
            bail!("面板未在运行。请先执行 fundeploy service funclash start");
        }
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let status = Command::new(opener)
            .arg(format_panel_url("127.0.0.1", info.port, &info.token))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .with_context(|| format!("无法运行 {opener}"))?;
        if !status.success() {
            bail!("{opener} 无法打开浏览器（{status}）。可运行 fundeploy service funclash url 查看链接");
        }
        Ok(())
    }

    fn log_tail(&self, lines: usize) -> String {
        let tail = super::format_tail(&self.log_file(), lines);
        if std::io::stdout().is_terminal() && std::io::stderr().is_terminal() {
            return tail;
        }
        tail.lines()
            .map(|line| match line.split_once("#token=") {
                Some((prefix, _)) => format!("{prefix}#token=***"),
                None => line.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn extra_logs(&self, args: &[String]) -> Result<()> {
        let mut lines: usize = 60;
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            if arg == "-n" || arg == "--lines" {
                let Some(val) = iter.next() else {
                    bail!("{arg} 需要跟一个正整数");
                };
                lines = val.parse().with_context(|| format!("无效的行数: {val}"))?;
            } else if let Some(val) = arg.strip_prefix("-n") {
                lines = val.parse().with_context(|| format!("无效的行数: {val}"))?;
            } else {
                bail!("logs 不认识的参数: {arg}（支持 -n <行数>）");
            }
        }
        if cfg!(target_os = "macos") {
            ui::info("请在 FunClash 桌面应用的「日志」页面查看运行日志。");
        } else {
            ui::heading(format!("FunClash 日志（{}）", self.log_file().display()));
            ui::info(self.log_tail(lines));
        }
        Ok(())
    }

    fn install_inner(&self, version: Option<&str>, upgrade: bool) -> Result<()> {
        let plat = Platform::current()?;
        let effective_version = version.or(self.version.as_deref());
        let method = self.resolve_install_method(plat, effective_version, upgrade)?;
        match method {
            InstallMethod::Apt => self.install_via_apt(upgrade)?,
            InstallMethod::Brew => self.install_via_brew(effective_version, upgrade)?,
            InstallMethod::Deb => self.install_via_deb(plat, effective_version)?,
            InstallMethod::Rpm => self.install_via_rpm(plat, effective_version)?,
            InstallMethod::AppImage => self.install_via_appimage(plat, effective_version)?,
        }
        Ok(())
    }
}

impl Service for Funclash {
    fn name(&self) -> &str {
        "funclash"
    }

    fn summary(&self) -> &str {
        "FunClash 代理客户端与远程网页面板"
    }

    fn ports(&self) -> Vec<u16> {
        vec![self.panel_port()]
    }

    fn extras(&self) -> &'static [Extra] {
        EXTRAS
    }

    fn extra(&self, name: &str, args: &[String]) -> Result<()> {
        match name {
            "url" => self.extra_url(),
            "open" if args.is_empty() => self.extra_open(),
            "open" => bail!("用法为 fundeploy service funclash open"),
            "logs" => self.extra_logs(args),
            _ => bail!("funclash 不支持额外动作 {name}"),
        }
    }

    fn install(&self, version: Option<&str>) -> Result<()> {
        self.install_inner(version, false)?;
        let installed_ver = self.installed_version();
        let bin = self.resolve_binary();
        ui::blank();
        ui::ok("FunClash 已安装。");
        ui::kv("版本", installed_ver.as_deref());
        if let Some(path) = bin {
            ui::kv("程序", Some(&path.to_string_lossy()));
        }
        ui::hint("启动远程面板（默认开启局域网）: fundeploy service funclash start");
        Ok(())
    }

    fn upgrade(&self) -> Result<()> {
        let before = self.installed_version();
        let was_running = self.is_running();

        if was_running {
            ui::step("升级前面板在运行，先停止");
            self.stop()?;
            ui::blank();
        }

        self.install_inner(None, true).map_err(|e| {
            if was_running {
                e.context(
                    "升级失败，面板已停止。修复后执行 `fundeploy service funclash start` 重新拉起。",
                )
            } else {
                e
            }
        })?;

        let after = self.installed_version();
        ui::blank();
        ui::heading("版本变化");
        ui::info(format!(
            "funclash: {} -> {}",
            before.as_deref().unwrap_or("未安装"),
            after.as_deref().unwrap_or("未知"),
        ));

        ui::blank();
        if was_running {
            ui::step("升级前面板在运行，重新启动");
            self.start()
        } else {
            ui::ok("升级完成（升级前面板未运行，未自动启动）。");
            ui::hint("启动远程面板: fundeploy service funclash start");
            Ok(())
        }
    }

    fn rollback(&self, version: &str) -> Result<()> {
        let v = version.trim().trim_start_matches(['v', 'V']);
        if v.is_empty() {
            bail!("rollback 需要指定版本号，例如: fundeploy service funclash rollback 1.0.26");
        }
        let was_running = self.is_running();
        if was_running {
            ui::step("回退前面板在运行，先停止");
            self.stop()?;
            ui::blank();
        }
        self.install_inner(Some(v), false).map_err(|e| {
            if was_running {
                e.context(
                    "回退失败，面板已停止。修复后执行 `fundeploy service funclash start` 重新拉起。",
                )
            } else {
                e
            }
        })?;
        ui::blank();
        if was_running {
            ui::step("回退前面板在运行，重新启动");
            self.start()
        } else {
            ui::ok(format!("已回退到 {v}（回退前面板未运行，未自动启动）。"));
            Ok(())
        }
    }

    fn start(&self) -> Result<()> {
        let binary = self.require_binary()?;
        let panel_port = self.panel_port();

        if port::is_listening("127.0.0.1", panel_port) {
            let owned = port::listener_pid(panel_port).is_some_and(|pid| self.owns_pid(pid));
            if !owned {
                bail!(
                    "端口 {panel_port} 已有其他进程监听，无法启动 FunClash 面板（可用 fundeploy port-kill {panel_port} --list 查看）"
                );
            }
            ui::ok(format!("FunClash 面板已在运行（端口 {panel_port}）。"));
            self.print_panel_links(self.resolve_panel_info().as_ref(), true, false);
            return Ok(());
        }

        #[cfg(target_os = "macos")]
        {
            let _ = &binary;
            ui::step("启动 FunClash 桌面应用");
            let data_dir = self.data_dir.to_string_lossy();
            let argv = [
                "open",
                "-a",
                "FunClash",
                "--args",
                // 保留用于核实 fundeploy 启动进程的命令行标记。
                "--data-dir",
                &data_dir,
            ];
            cmd::run(argv).with_context(|| "启动 FunClash.app 失败")?;
            let sp = ui::Spinner::new("等待 FunClash 面板监听");
            let deadline = Instant::now() + START_TIMEOUT;
            loop {
                let port = self.panel_port();
                if port::is_listening("127.0.0.1", port) {
                    sp.done(format!("FunClash 面板已就绪，监听端口 {port}"));
                    break;
                }
                if Instant::now() >= deadline {
                    sp.give_up();
                    bail!("等待 FunClash 面板超时，请在应用内「设置 → 常规 → 远程面板」确认已开启");
                }
                sp.tick();
                std::thread::sleep(Duration::from_millis(300));
            }
            self.print_panel_links(self.resolve_panel_info().as_ref(), true, false);
            Ok(())
        }

        #[cfg(not(target_os = "macos"))]
        {
            std::fs::create_dir_all(&self.data_dir)
                .with_context(|| format!("建数据目录失败: {}", self.data_dir.display()))?;
            let argv = self.headless_args(&binary);
            ui::step(format!(
                "后台启动 FunClash 无界面面板（端口 {}，局域网: {}）",
                self.port,
                if self.allow_lan { "开启" } else { "关闭" }
            ));
            let pid =
                proc::spawn_detached(&argv, &self.home, &self.headless_env(), &self.log_file())?;
            proc::write_pid_file(&self.pid_file(), pid)?;

            match wait_for_pid_listener("FunClash 面板", pid, "127.0.0.1", self.port, START_TIMEOUT)
            {
                ListenWait::Listening => {
                    ui::ok("FunClash 远程面板已启动。");
                    self.print_panel_links(self.resolve_panel_info().as_ref(), true, false);
                    ui::hint(format!("日志: {}", self.log_file().display()));
                    Ok(())
                }
                ListenWait::Exited => {
                    let _ = std::fs::remove_file(self.pid_file());
                    let tail = self.log_tail(40);
                    bail!(
                        "FunClash 启动后提前退出。\n最近日志（{}）:\n{tail}\n\
                         提示: AppImage 方式需安装 xvfb / xauth / dbus / libgtk-3-0 等依赖，建议使用 deb/rpm 安装。",
                        self.log_file().display()
                    )
                }
                ListenWait::TimedOut => {
                    let tail = self.log_tail(40);
                    bail!(
                        "等待 FunClash 面板监听 127.0.0.1:{} 超时（PID {pid}）。\n最近日志（{}）:\n{tail}",
                        self.port,
                        self.log_file().display()
                    )
                }
            }
        }
    }

    fn run(&self) -> Result<()> {
        let binary = self.require_binary()?;
        std::fs::create_dir_all(&self.data_dir)
            .with_context(|| format!("建数据目录失败: {}", self.data_dir.display()))?;
        if cfg!(target_os = "macos") {
            ui::step("前台运行 FunClash 桌面应用（Ctrl+C 退出）");
        } else {
            ui::step(format!(
                "前台运行 FunClash 面板（端口 {}，局域网: {}，Ctrl+C 退出）",
                self.port,
                if self.allow_lan { "开启" } else { "关闭" }
            ));
        }
        ui::hint("另一个终端可执行 `fundeploy service funclash url` 查看完整本机与局域网链接");
        let argv = self.headless_args(&binary);
        let code = cmd::spawn_status_in(&argv, &self.headless_env(), Some(&self.home))?;
        match code {
            Some(0) | None => Ok(()),
            Some(c) => bail!("FunClash 退出，状态码 {c}"),
        }
    }

    fn stop(&self) -> Result<()> {
        let was_running = self.is_running();
        proc::stop_owned_pid_file(&self.pid_file(), STOP_GRACE, true, |pid| self.owns_pid(pid))?;

        force_free_port("FunClash 面板", "127.0.0.1", self.panel_port(), |pid| {
            self.owns_pid(pid)
        })?;
        if was_running {
            ui::ok("FunClash 面板已停止。");
        } else {
            ui::info("FunClash 面板未在运行。");
        }
        Ok(())
    }

    fn restart(&self) -> Result<()> {
        self.stop()?;
        ui::blank();
        self.start()
    }

    fn status(&self) -> Result<()> {
        let binary = self.resolve_binary();
        let version = self.installed_version();
        let info = self.resolve_panel_info();
        #[cfg(target_os = "macos")]
        let panel_port = info.as_ref().map_or(self.port, |panel| panel.port);
        #[cfg(not(target_os = "macos"))]
        let panel_port = self.port;
        let listening = port::is_listening("127.0.0.1", panel_port);
        let pid = proc::read_pid_file(&self.pid_file()).filter(|&p| proc::is_alive(p));
        let running = listening || pid.is_some();

        let (state, label) = if running {
            (ui::State::Up, "运行中")
        } else if binary.is_some() {
            (ui::State::Idle, "已停止")
        } else {
            (ui::State::Idle, "未安装")
        };

        let mut card = ui::Card::new("funclash").badge(state, label);
        card = card.row("版本", version.as_deref().unwrap_or("未安装"));
        if let Some(path) = &binary {
            card = card.row("程序", path.display().to_string());
        }
        card = card.row_state(
            format!("面板端口 {panel_port}"),
            if listening {
                ui::State::Up
            } else {
                ui::State::Idle
            },
            if listening { "监听中" } else { "未监听" },
        );
        if let Some(p) = pid {
            card = card.row("PID", p.to_string());
        }
        let lan_label = info.as_ref().map(|s| s.allow_lan).unwrap_or(self.allow_lan);
        card = card.row(
            "局域网访问",
            if lan_label {
                format!("已开启 (0.0.0.0:{panel_port})")
            } else {
                format!("仅本机 (127.0.0.1:{panel_port})")
            },
        );
        if cfg!(target_os = "macos") {
            card = card.row("日志", "FunClash 桌面应用");
        } else {
            card = card.row("数据目录", self.data_dir.display().to_string());
            card = card.row("日志", self.log_file().display().to_string());
        }
        card.print();

        if running || info.is_some() {
            self.print_panel_links(info.as_ref(), running, false);
        }
        Ok(())
    }

    fn uninstall(&self) -> Result<()> {
        let has_appimage = self.appimage_path().is_file();
        let has_apt = self.apt_version().is_some();
        let has_rpm = self.rpm_version().is_some();
        let has_brew = self.brew_version().is_some();
        if !has_appimage && !has_apt && !has_rpm && !has_brew {
            ui::info("FunClash 未安装。");
            return Ok(());
        }

        ui::confirm_destructive("要卸载 funclash 吗", &uninstall_env_var("funclash"))?;
        if self.is_running() {
            self.stop()?;
        }

        if has_appimage {
            let _ = std::fs::remove_file(self.appimage_path());
            let _ = std::fs::remove_file(self.version_file());
        }
        if has_apt {
            Pm::Apt.uninstall(&["funclash"])?;
        }
        if has_rpm {
            if cmd::has("dnf") {
                Pm::Dnf.uninstall(&["funclash"])?;
            } else if cmd::has("yum") {
                Pm::Yum.uninstall(&["funclash"])?;
            }
        }
        if has_brew {
            cmd::run(["brew", "uninstall", "--cask", "funclash"])?;
        }
        ui::ok("FunClash 已卸载。");
        ui::hint(format!("数据目录已保留: {}", self.data_dir.display()));
        Ok(())
    }
}

fn is_root() -> bool {
    unsafe { libc::getuid() == 0 }
}

fn read_cmdline(pid: i32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let parts: Vec<String> = raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        Some(parts.join(" "))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let out = cmd::try_run(["ps", "-p", &pid.to_string(), "-o", "command="]).ok()?;
        out.success().then(|| out.stdout.trim().to_string())
    }
}

fn parse_dpkg_status(stdout: &str) -> Option<String> {
    let (status, version) = stdout.trim().split_once('\t')?;
    (status == "install ok installed" && !version.is_empty()).then(|| version.to_string())
}

#[cfg(any(not(target_os = "macos"), test))]
fn parse_panel_settings_from_prefs(raw: &str) -> Option<PanelSettings> {
    let root: serde_json::Value = serde_json::from_str(raw).ok()?;
    let map = root.as_object()?;
    let entry = map
        .get("flutter.panel_settings")
        .or_else(|| map.get("panel_settings"))?;
    match entry {
        serde_json::Value::String(inner) => serde_json::from_str(inner).ok(),
        serde_json::Value::Object(_) => serde_json::from_value(entry.clone()).ok(),
        _ => None,
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn extract_panel_url(text: &str) -> Option<String> {
    text.split_whitespace()
        .rev()
        .map(|tok| tok.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | '"' | '\'')))
        .find(|tok| tok.starts_with("http://") && tok.contains("#token="))
        .map(str::to_string)
}

#[cfg(any(not(target_os = "macos"), test))]
fn parse_panel_url(url: &str, default_allow_lan: bool) -> Option<PanelSettings> {
    let parsed = url::Url::parse(url).ok()?;
    let port = parsed.port_or_known_default().unwrap_or(DEFAULT_PANEL_PORT);
    let fragment = parsed.fragment()?;
    let token = fragment
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="))?
        .to_string();
    if token.is_empty() {
        return None;
    }
    Some(PanelSettings {
        enabled: true,
        allow_lan: default_allow_lan,
        port,
        token,
    })
}

fn format_panel_url(host: &str, port: u16, token: &str) -> String {
    format!("http://{host}:{port}/#token={token}")
}

fn detect_lan_ipv4s() -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    if let Some(primary) = primary_outbound_ipv4() {
        if is_usable_lan_ipv4(primary) {
            ips.push(primary);
        }
    }
    for ip in list_interface_ipv4s() {
        if is_usable_lan_ipv4(ip) && !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    ips
}

fn primary_outbound_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() && !ip.is_multicast()
}

fn list_interface_ipv4s() -> Vec<Ipv4Addr> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = cmd::try_run(["ip", "-4", "-o", "addr", "show", "scope", "global"]) {
            if out.success() {
                return parse_ip_addr_output(&out.stdout);
            }
        }
        Vec::new()
    }
    #[cfg(not(target_os = "linux"))]
    {
        if let Ok(out) = cmd::try_run(["ifconfig"]) {
            if out.success() {
                return parse_ifconfig_output(&out.stdout);
            }
        }
        Vec::new()
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_ip_addr_output(stdout: &str) -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let mut words = line.split_whitespace();
        while let Some(word) = words.next() {
            if word == "inet" {
                if let Some(cidr) = words.next() {
                    let ip_str = cidr.split('/').next().unwrap_or(cidr);
                    if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                        if !out.contains(&ip) {
                            out.push(ip);
                        }
                    }
                }
            }
        }
    }
    out
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn parse_ifconfig_output(stdout: &str) -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("inet ") {
            if let Some(ip_str) = rest.split_whitespace().next() {
                if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                    if !out.contains(&ip) {
                        out.push(ip);
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 解析_shared_preferences_中的面板配置() {
        let raw = r#"{
            "flutter.panel_settings": "{\"enabled\":true,\"allowLan\":true,\"port\":8818,\"token\":\"abc123\"}"
        }"#;
        let parsed = parse_panel_settings_from_prefs(raw).expect("应解析成功");
        assert!(parsed.enabled);
        assert!(parsed.allow_lan);
        assert_eq!(parsed.port, 8818);
        assert_eq!(parsed.token, "abc123");
    }

    #[test]
    fn 从日志和命令行输出提取面板链接() {
        let log = "Remote panel: http://127.0.0.1:8818/#token=tok_xyz (LAN: true; use the host IP)";
        let url = extract_panel_url(log).expect("应提取出链接");
        assert_eq!(url, "http://127.0.0.1:8818/#token=tok_xyz");

        let parsed = parse_panel_url(&url, true).expect("应解析出配置");
        assert_eq!(parsed.port, 8818);
        assert_eq!(parsed.token, "tok_xyz");
        assert!(parsed.allow_lan);
    }

    #[test]
    fn 解析_linux_ip_addr_输出() {
        let sample = "\
2: eth0    inet 192.168.1.88/24 brd 192.168.1.255 scope global dynamic eth0\\       valid_lft 86000sec
3: tailscale0    inet 100.64.0.12/32 scope global tailscale0\\       valid_lft forever
";
        let ips = parse_ip_addr_output(sample);
        assert_eq!(
            ips,
            vec![
                Ipv4Addr::new(192, 168, 1, 88),
                Ipv4Addr::new(100, 64, 0, 12)
            ]
        );
    }

    #[test]
    fn 解析_macos_ifconfig_输出() {
        let sample = "\
en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500
\tinet 192.168.50.10 netmask 0xffffff00 broadcast 192.168.50.255
\tinet6 fe80::1%en0 prefixlen 64
";
        let ips = parse_ifconfig_output(sample);
        assert_eq!(ips, vec![Ipv4Addr::new(192, 168, 50, 10)]);
    }

    #[test]
    fn 无界面启动参数默认开启面板与局域网() {
        let _g = crate::common::env::test_env::EnvGuard::set(&[
            ("FUNCLASH_PANEL_PORT", None),
            ("FUNCLASH_PORT", None),
            ("FUNCLASH_ALLOW_LAN", None),
        ]);
        let svc = Funclash::from_env();
        let args = svc.headless_args(Path::new("/usr/share/funclash/FunClash"));
        assert!(args.contains(&"--accept-disclaimer".to_string()));
        assert!(args.contains(&"--panel".to_string()));
        assert!(args.contains(&"--allow-lan".to_string()));
        assert!(args.contains(&"--panel-port".to_string()));
        assert!(args.contains(&"8818".to_string()));
        assert!(args.contains(&"--data-dir".to_string()));
    }

    #[test]
    fn 解析_dpkg_状态() {
        assert_eq!(
            parse_dpkg_status("install ok installed\t1.0.26"),
            Some("1.0.26".into())
        );
        assert_eq!(parse_dpkg_status("deinstall ok config-files\t1.0.26"), None);
    }
}
