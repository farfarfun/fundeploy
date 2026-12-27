use std::path::PathBuf;
use std::process::Command;

use anyhow::{bail, ensure, Context, Result};

#[derive(clap::Subcommand)]
pub enum Action {
    /// 安装或覆盖更新已签名的 HAP
    Install {
        /// funclash（最新版）、HTTP(S) 下载地址或本地 .hap 路径
        source: String,
    },
}

impl Action {
    pub fn run(self) -> Result<()> {
        match self {
            Self::Install { source } => install(&source),
        }
    }
}

fn device() -> Result<String> {
    let output = Command::new("hdc")
        .args(["list", "targets"])
        .output()
        .context("无法运行 hdc，请把 HarmonyOS SDK 的 toolchains 目录加入 PATH")?;
    ensure!(
        output.status.success(),
        "hdc list targets 失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let list = String::from_utf8_lossy(&output.stdout);
    let mut devices = list
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "[Empty]");
    let id = devices
        .next()
        .context("未找到鸿蒙手机，请连接 USB、开启调试并在手机上授权")?;
    ensure!(
        devices.next().is_none(),
        "发现多个设备，请只连接目标手机：{list}"
    );
    Ok(id.to_owned())
}

pub fn install(source: &str) -> Result<()> {
    let target = device()?;
    let tmp;
    let funclash = source.eq_ignore_ascii_case("funclash");
    let path = if funclash || source.starts_with("https://") || source.starts_with("http://") {
        tmp = tempfile::tempdir()?;
        let path = tmp.path().join("app.hap");
        let mut get = Command::new("funget");
        get.args(["download", "--auto", "-o"]).arg(&path);
        if funclash {
            get.args([
                "--github",
                "farfarfun/funclash",
                "FunClash-{version}-harmony-panel-signed.hap",
            ]);
        } else {
            get.arg(source);
        }
        let status = get
            .status()
            .context("无法运行 funget，请先安装并加入 PATH")?;
        ensure!(
            status.success() && path.is_file(),
            "HAP 下载或校验失败，未安装。安装 FunClash 需要支持 --github 的 funget"
        );
        path
    } else {
        let path = PathBuf::from(source);
        ensure!(
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("hap")),
            "请提供本地 .hap 文件或 HTTP(S) 下载地址"
        );
        std::path::absolute(path)?
    };

    println!("正在安装到 {target}");
    let output = Command::new("hdc")
        .args(["-t", &target, "install", "-r"])
        .arg(path)
        .output()
        .context("运行 hdc install 失败")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // 部分 hdc 在手机拒绝安装时仍返回退出码 0。
    if !output.status.success() || !stdout.contains("install bundle successfully") {
        bail!("未确认安装成功，请检查设备授权和签名是否允许调试安装。\n{stdout}{stderr}");
    }
    println!("安装成功");
    Ok(())
}
