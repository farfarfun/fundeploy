//! Paperclip。
//!
//! 装、升、诊断和后台服务都归官方 `paperclipai` CLI。它既不属于
//! [`upstream`](super::upstream)——那族的上游只管起停、装包归 fundeploy；也不属于
//! [`daemon`](super::daemon)——那族的上游只给一个前台二进制。Paperclip 两头都自己
//! 管：managed install 自带版本仓库和 shim，`service` 子命令会去写 systemd --user
//! 单元或 LaunchAgent。fundeploy 在它上面只补两件事：
//!
//! 1. 中文封装，以及把官方那些「用退出码传信息」「检测不到就假装成功」的接口
//!    翻译成明确的话；
//! 2. 没有服务管理器的机器上的后台托管。`systemd --user` 需要一个用户级 systemd
//!    实例，容器、WSL1 和没有登录会话的终端里不存在；官方 `service start/stop/status`
//!    在那种机器上只打印一条 reason 就以 0 退出（`resolveManager` 返回 null 而不是
//!    抛错），对调用方是彻底的假成功——返回 0、什么都没启动。官方给出的唯一出路
//!    `paperclipai run` 是前台、不自守护的。
//!
//! 为什么不走官方 install.sh：paperclip.ing 上那份是过期快照（给 CLI 传了 `install`
//! 并不接受的 `--no-prompt`、Node 下限写成 20、用了 bash 4 语法在 macOS 自带的 3.2 上
//! 崩），而 master 上那份正确的没有发布 .sha256，无从校验，它的 Node 引导还会在见到
//! `~/.nvm` 时直接 fail。只要 PATH 上已有够新的 node，install.sh 的 Node 引导块会被
//! 整个跳过，剩下的就是本模块执行的那一行 npx——终态一致，但不引入一个过期、且在装了
//! nvm 的机器上根本跑不起来的脚本依赖。

// 拆出去的六块。按职责切分，父模块只留主体类型、CLI 执行器与 Service trait 实现：
//   install   安装、升级、版本检查、全局 npm shim 与 Node/npm 环境探测
//   runtime   官方服务管理器探测、健康检查、embedded PostgreSQL 收尾与后台托管
//   prefetch  npm 预取与安装期进度测量——上游把 npm 的输出吞了，只能从外面观察
//   progress  进度条样式与时长格式化，没有任何 Paperclip 语义
//   plugin    插件目录，一张会随上游生态增补的静态表
//   log       托管那条路的日志读取，只在没有服务管理器的机器上用得到
// 子模块都 `use super::*`，所以这边的常量和类型它们直接用；反过来父模块用到的
// 入口在子模块里标了 pub(super)。
mod install;
mod log;
mod plugin;
mod prefetch;
mod progress;
mod runtime;

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{Extra, Service};
use crate::common::cmd::{self, EnvEdit};
use crate::common::fs::{dir_size, human_size, Scratch};
use crate::common::{env, port, proc, version};
use crate::ui;

// 这几个是主流程还直接用到的。各子模块里那些只有自己用的零件不在这儿露面——
// 它们连同用到它们的方法一起搬过去了，这正是拆分想达到的效果。
use log::print_tail;
use prefetch::{InstallWatch, Npmrc, WATCH_TICK};
use progress::{human_secs, progress_bar, STEADY_TICK};
use runtime::process_cmdline;

/// 上游要求的 Node 下限。只有 npx 引导首次安装那一步真需要它——装完之后 shim 里
/// 是绝对路径，自带了它那份 node，PATH 上是不是旧版无关。
const NODE_MIN: &str = "24.11.0";

/// 官方源。npx 引导与 managed install 使用同一源，才能共享 npm 的 URL 缓存。
const NPM_REGISTRY: &str = "https://registry.npmjs.org";
const NPM_MIRROR: &str = "https://registry.npmmirror.com";
const NPM_MIRROR_TENCENT: &str = "https://mirrors.cloud.tencent.com/npm";
const NPM_ALLOW_SCRIPTS: &str = "@embedded-postgres/darwin-arm64,@embedded-postgres/darwin-x64,@embedded-postgres/linux-arm64,@embedded-postgres/linux-x64,opencode-ai,ssh2,protobufjs,cpu-features,@paperclipai/server";

/// 下载量与落盘体积的比值。
///
/// 实测 2026.1015.0-canary.9 在 linux-x64 上：要单独下的 tarball 431 个、合计
/// 0.97 GiB（数字来自灌完之后 `_cacache/index-v5` 里每条的 `size`），落盘 2.7 GiB。
/// 比值上不去是因为树里最大的几项本来就是压过的二进制（codex 那个 155 MiB 的包解开
/// 是 427 MiB）。
///
/// 写成比值而不是绝对值：依赖树一直在长（曾经的 1.4 GiB 现在是 2.7 GiB），而这个
/// 比值跟着树的构成走，比字节数稳得多。
///
/// 另有约 1 GiB 的 packument 元数据会进缓存，但那是解开之后的体积，线上是 gzip 传的
/// （百来 MiB 量级），而且同样命中缓存，所以不算进这个比值里。
const TARBALL_RATIO: f64 = 0.36;

/// 还没装过、无从现量时落盘量的垫底值，同上实测。
const MEASURED_DISK: u64 = 2_700 * 1024 * 1024;

/// 一批塞给 `npm cache add` 的包数。
///
/// 一批之内 npm 自己并发取，所以批越大越快；但进度只在批与批之间往前走，批越大
/// 屏幕上越像卡着。12 个是个折中：既有并发，又不会让人盯着一个数字看好几分钟。
const PREFETCH_BATCH: usize = 12;

/// 还没 onboard 过时的端口，跟上游的默认值一致。
const DEFAULT_SERVER_PORT: u16 = 8804;
const DEFAULT_PG_PORT: u16 = 5432;

/// 无人值守下确认降级的开关。
const DOWNGRADE_YES: &str = "FUNDEPLOY_PAPERCLIP_DOWNGRADE_YES";

const EXTRAS: &[Extra] = &[
    Extra {
        name: "install-canary",
        about: "装开发版（官方 managed install）",
    },
    Extra {
        name: "check",
        about: "只查有没有新版，什么都不改 [canary|prod]",
    },
    Extra {
        name: "prefetch",
        about: "把下一版要下的 tarball 先灌进 npm 缓存 [canary|prod] [--background]",
    },
    Extra {
        name: "backup",
        about: "备份数据库（官方 db:backup）",
    },
    Extra {
        name: "channels",
        about: "看发布通道和当前跟的那个",
    },
    Extra {
        name: "doctor",
        about: "官方诊断；加 --repair 试着自动修",
    },
    Extra {
        name: "health",
        about: "官方健康检查，不通时退出码非 0",
    },
    Extra {
        name: "onboard",
        about: "首次配置向导",
    },
    Extra {
        name: "logs",
        about: "看日志 [-f] [-n 行数]",
    },
    Extra {
        name: "plugin",
        about: "插件 list / install [包名] / installed",
    },
    Extra {
        name: "service-install",
        about: "注册后台服务并设开机自启",
    },
];

// ------------------------------------------------------------------ 发布通道

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    Prod,
    Canary,
}

impl Channel {
    fn parse(s: &str) -> Result<Self> {
        match s {
            "canary" => Ok(Self::Canary),
            "prod" | "latest" | "stable" => Ok(Self::Prod),
            other => bail!("未知通道 {other}（支持 canary / prod）"),
        }
    }

    /// 传给官方 `update` 的通道选项。
    fn flag(self) -> &'static str {
        match self {
            Self::Prod => "--latest",
            Self::Canary => "--canary",
        }
    }

    /// 通道在 npm 上对应的 dist-tag。
    ///
    /// 只给 [`Paperclip::prefetch_target`] 在问不出官方版本时垫底用。它跟官方的通道
    /// 解析不一定同步——实测 canary 的 dist-tag 是 2026.1015.0-canary.9，而同一时刻
    /// `update --check --canary` 给的是 2026.1014.0-canary.11。
    fn dist_tag(self) -> &'static str {
        match self {
            Self::Prod => "latest",
            Self::Canary => "canary",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Prod => "prod",
            Self::Canary => "canary",
        }
    }
}

// -------------------------------------------------------------------- 配置

/// 实例 config.json 里本模块用得到的那几项。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Config {
    /// 数据库是不是服务自己带起来的那份 PostgreSQL。
    ///
    /// 是的话它就是服务的子进程，这件事有三处后果：外部的 `DATABASE_URL` 会让 CLI
    /// 连错库、服务停着就备份不了、服务被强停后它可能变成孤儿占住端口。
    embedded_pg: bool,
    pg_dir: PathBuf,
    pg_port: u16,
    host: String,
    port: u16,
}

/// 解析 config.json。给空串就得到一份默认值——还没 onboard 过是正常状态，不是故障。
fn parse_config(raw: &str, default_pg_dir: &Path) -> Config {
    let v: serde_json::Value = serde_json::from_str(raw).unwrap_or(serde_json::Value::Null);
    let db = &v["database"];
    let server = &v["server"];
    Config {
        embedded_pg: db["mode"].as_str() == Some("embedded-postgres"),
        pg_dir: db["embeddedPostgresDataDir"]
            .as_str()
            .map(env::expand_tilde)
            .unwrap_or_else(|| default_pg_dir.to_path_buf()),
        pg_port: json_port(&db["embeddedPostgresPort"]).unwrap_or(DEFAULT_PG_PORT),
        host: server["host"].as_str().unwrap_or("127.0.0.1").to_string(),
        port: json_port(&server["port"]).unwrap_or(DEFAULT_SERVER_PORT),
    }
}

fn json_port(v: &serde_json::Value) -> Option<u16> {
    v.as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|p| *p > 0)
}

// ------------------------------------------------------------------- 主体

/// npm 取回参数。
///
/// npm 默认 fetch-retries=2、fetch-timeout=5min，而 paperclip 单个 tarball 能到 370M
/// （@openai/codex-linux-x64），跨境直连极易中途断流；一次失败整棵 1.4G 的依赖树都要
/// 重来，所以重试次数和超时默认都放宽。
struct NpmFetch {
    retries: u32,
    min_timeout: u64,
    max_timeout: u64,
    timeout: u64,
}

pub struct Paperclip {
    home: PathBuf,
    instance: String,
    run_dir: PathBuf,
    log_file: PathBuf,
    /// 没有服务管理器时由 fundeploy 托管后台进程。`PAPERCLIP_FALLBACK=off` 关掉它，
    /// 维持官方行为。
    fallback: bool,
    /// `PAPERCLIP_CHANNEL` 显式指定的通道，覆盖 install / upgrade 各自的默认值。
    channel: Option<Channel>,
    proxy: Option<String>,
    no_proxy: Option<String>,
    network_hint: bool,
    install_via_npx: bool,
    npm_registry: Option<String>,
    prefer_offline: bool,
    fetch: NpmFetch,
    start_timeout: Duration,
    stop_timeout: Duration,
    update_timeout: Duration,
    log_lines: usize,
    /// `node_env()` 的按实例缓存：一次命令里 `status` / `upgrade` / `exec` 会多次调它，
    /// 缓存后免去反复起 `node --version` 和扫 `~/.nvm`。
    node_env_cache: std::sync::OnceLock<std::result::Result<Vec<EnvEdit>, String>>,
}

impl Paperclip {
    pub fn from_env() -> Self {
        let home = env::opt("PAPERCLIP_HOME")
            .map(|v| env::expand_tilde(&v))
            .unwrap_or_else(|| env::home().join(".paperclip"));
        let instance = env::str_or("PAPERCLIP_INSTANCE_ID", "default");
        // 运行时文件落在 ${PAPERCLIP_HOME}/run/<实例>/：官方在那底下只用 cli/ 和
        // instances/，不会撞上。刻意不放仓库里——fundeploy 以 apt / Homebrew /
        // ~/.local 形式分发，运行时根本不存在「仓库工作区」。
        let run_dir = env::opt("PAPERCLIP_RUN_DIR")
            .map(|v| env::expand_tilde(&v))
            .unwrap_or_else(|| home.join("run").join(&instance));
        let log_file = env::opt("PAPERCLIP_LOG_FILE")
            .map(|v| env::expand_tilde(&v))
            .unwrap_or_else(|| run_dir.join("paperclip.log"));

        Self {
            home,
            instance,
            run_dir,
            log_file,
            fallback: env::str_or("PAPERCLIP_FALLBACK", "auto") != "off",
            channel: env::opt("PAPERCLIP_CHANNEL").and_then(|v| match Channel::parse(&v) {
                Ok(c) => Some(c),
                Err(e) => {
                    ui::warn(format!("{e}；PAPERCLIP_CHANNEL 当没设处理。"));
                    None
                }
            }),
            proxy: env::opt("PAPERCLIP_HTTPS_PROXY").and_then(checked_proxy),
            no_proxy: env::opt("PAPERCLIP_NO_PROXY"),
            network_hint: env::flag("PAPERCLIP_NETWORK_HINT", true),
            install_via_npx: env::flag("PAPERCLIP_INSTALL_VIA_NPX", false),
            npm_registry: env::opt("PAPERCLIP_NPM_REGISTRY")
                .as_deref()
                .and_then(checked_registry),
            prefer_offline: env::flag("PAPERCLIP_NPM_PREFER_OFFLINE", false),
            fetch: NpmFetch {
                retries: env::num("PAPERCLIP_NPM_FETCH_RETRIES", 5),
                min_timeout: env::num("PAPERCLIP_NPM_FETCH_RETRY_MINTIMEOUT", 20_000),
                max_timeout: env::num("PAPERCLIP_NPM_FETCH_RETRY_MAXTIMEOUT", 180_000),
                timeout: env::num("PAPERCLIP_NPM_FETCH_TIMEOUT", 1_200_000),
            },
            // 升级后要等 embedded PostgreSQL 冷启动、数据库迁移和服务就绪，低配或
            // 受限网络的机器 60 秒常不够，超时就报错会把「还在启动」说成「升级失败」。
            start_timeout: secs("PAPERCLIP_START_HEALTH_TIMEOUT_SEC", 180),
            // 与官方 systemd 单元的 TimeoutStopSec=300 对齐：SIGTERM 之后服务要排空
            // 正在跑的 heartbeat run，提前 KILL 会打断执行中的任务。
            stop_timeout: secs("PAPERCLIP_STOP_TIMEOUT_SEC", 300),
            update_timeout: secs("PAPERCLIP_UPDATE_HEALTH_TIMEOUT_SEC", 180),
            log_lines: env::num("PAPERCLIP_LOG_TAIL_LINES", 200),
            node_env_cache: std::sync::OnceLock::new(),
        }
    }

    // --------------------------------------------------------------- 路径

    fn instance_dir(&self) -> PathBuf {
        self.home.join("instances").join(&self.instance)
    }

    pub(super) fn config_path(&self) -> PathBuf {
        self.instance_dir().join("config.json")
    }

    fn pid_file(&self) -> PathBuf {
        self.run_dir.join("paperclip.pid")
    }

    fn config(&self) -> Config {
        let default_pg_dir = self.instance_dir().join("db");
        let raw = std::fs::read_to_string(self.config_path()).unwrap_or_default();
        parse_config(&raw, &default_pg_dir)
    }

    // ------------------------------------------------------------ 官方 CLI

    /// 官方 shim 的位置。
    ///
    /// managed install 固定装到 `~/.local/bin/paperclipai`，而那个目录可能还没进
    /// PATH（新装的机器上要重开 shell 才生效），所以先看文件再查 PATH。
    fn cli_path(&self) -> Option<PathBuf> {
        let shim = env::home().join(".local/bin/paperclipai");
        if is_executable(&shim) {
            return Some(shim);
        }
        let global = self.global_cli_path();
        if is_executable(&global) {
            return Some(global);
        }
        cmd::find("paperclipai").map(PathBuf::from)
    }

    fn require_cli(&self) -> Result<PathBuf> {
        self.cli_path().ok_or_else(|| {
            anyhow!("没找到 paperclipai，先执行: fundeploy service paperclip install")
        })
    }

    /// 调官方 CLI 时要带的环境。
    ///
    /// embedded 模式下必须把 `DATABASE_URL` 从环境里删掉：操作者 shell 里为别的项目
    /// export 过一个，CLI 就会拿它去连——连的是另一个库，而且谁也不会报错。
    fn cli_env(&self, cfg: &Config) -> Vec<EnvEdit> {
        let mut env = vec![
            (
                "PAPERCLIP_HOME".to_string(),
                Some(self.home.display().to_string()),
            ),
            (
                "PAPERCLIP_INSTANCE_ID".to_string(),
                Some(self.instance.clone()),
            ),
        ];
        if cfg.embedded_pg {
            env.push(("DATABASE_URL".to_string(), None));
        }
        if self.using_global_cli() {
            env.push((
                "PAPERCLIP_SHIM_PATH".to_string(),
                Some(self.global_service_shim_path().display().to_string()),
            ));
        }
        env
    }

    fn exec(&self, args: &[&str]) -> Result<i32> {
        self.exec_with(args, &[])
    }

    /// 跑一条官方命令，输出直通终端，返回退出码。
    fn exec_with(&self, args: &[&str], extra_env: &[EnvEdit]) -> Result<i32> {
        self.exec_inner(args, extra_env, false)
    }

    /// 同 [`Self::exec_with`]，另外盯着 managed install 的暂存目录报进度。
    /// 只用在真会去装 payload 的那几条命令上（见 [`InstallWatch`]）。
    fn exec_watching(&self, args: &[&str], extra_env: &[EnvEdit]) -> Result<i32> {
        self.exec_inner(args, extra_env, true)
    }

    fn exec_inner(&self, args: &[&str], extra_env: &[EnvEdit], watch: bool) -> Result<i32> {
        let bin = self.require_cli()?;
        let mut env = self.cli_env(&self.config());
        env.extend_from_slice(extra_env);
        if self.using_global_cli() {
            env.extend(self.node_env()?);
        }

        let mut argv = vec![bin.display().to_string()];
        argv.extend(args.iter().map(|s| (*s).to_string()));
        let code = if watch {
            self.spawn_watching(&argv, &env)?
        } else {
            cmd::spawn_status_in(&argv, &env, None)?
        };

        // payload 被删或损坏而 shim 还在时，官方 CLI 抛的是 node 的原始堆栈，看不出
        // 是安装坏了。失败之后补一次探测把它翻译成能照着做的事；正常路径零开销。
        if code != Some(0) && !self.cli_runnable(&bin) {
            ui::warn(format!(
                "{} 跑不起来，paperclipai 的安装可能已损坏。\n\
                 修复: fundeploy service paperclip install",
                bin.display()
            ));
        }
        Ok(code.unwrap_or(-1))
    }

    /// 跑一条会装 payload 的命令，中途按暂存目录报进度。
    ///
    /// stderr 不是终端就原样退回阻塞那条路：没人看的时候不该为了画一个隐藏的进度条
    /// 每两秒走一遍七万个文件，非交互环境（CI、重定向到日志）的行为也就跟以前逐字节
    /// 一致。
    fn spawn_watching(&self, argv: &[String], env: &[EnvEdit]) -> Result<Option<i32>> {
        if !std::io::IsTerminal::is_terminal(&std::io::stderr()) {
            return cmd::spawn_status_in(argv, env, None);
        }
        let mut watch = InstallWatch::new(&self.home);
        let code = cmd::spawn_status_ticking(argv, env, None, WATCH_TICK, &mut || watch.tick());
        // 子进程被打断时暂存目录可能还在，进度条也就还挂着；收尾不能只写在成功路径上。
        watch.finish();
        code
    }

    fn must(&self, args: &[&str]) -> Result<()> {
        self.must_with(args, &[])
    }

    fn must_with(&self, args: &[&str], extra_env: &[EnvEdit]) -> Result<()> {
        match self.exec_with(args, extra_env)? {
            0 => Ok(()),
            code => bail!("paperclipai {} 失败（退出码 {code}）", args.join(" ")),
        }
    }

    /// 跑一条 `--json` 命令并解析 stdout。
    ///
    /// 刻意不看退出码：官方拿它传信息而不只是成败（`update --check` 有可用更新时退
    /// 10，像 diff 那样）。把非零当失败，恰好就把唯一需要升级的那种情况判成「查不到
    /// 版本」。判据只有一个——stdout 能不能解析成 JSON。
    fn json(&self, args: &[&str]) -> Option<serde_json::Value> {
        let bin = self.cli_path()?;
        let mut c = std::process::Command::new(&bin);
        c.args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut cli_env = self.cli_env(&self.config());
        if self.using_global_cli() {
            cli_env.extend(self.node_env().ok()?);
        }
        cmd::apply_env(&mut c, &cli_env);
        serde_json::from_slice(&c.output().ok()?.stdout).ok()
    }

    fn installed_version(&self) -> Option<String> {
        let bin = self.cli_path()?;
        let node_env = if self.using_global_cli() {
            self.node_env().ok()?
        } else {
            Vec::new()
        };
        let out =
            cmd::try_run_with([bin.display().to_string().as_str(), "--version"], &node_env).ok()?;
        out.success()
            .then(|| {
                out.stdout
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_string()
            })
            .filter(|s| !s.is_empty())
    }

    fn cli_runnable(&self, bin: &Path) -> bool {
        let env = self.node_env().unwrap_or_default();
        cmd::try_run_with([bin.display().to_string().as_str(), "--version"], &env)
            .is_ok_and(|o| o.success())
    }

    // -------------------------------------------------------------- 其他动作

    fn backup(&self, args: &[&str]) -> Result<()> {
        let cfg = self.config();
        // embedded PostgreSQL 是服务的子进程，服务停着它就没在跑，db:backup 必然连不上。
        // 在这儿说清楚，别把上游的连接错误丢给人自己猜。
        if cfg.embedded_pg && !port::is_listening("127.0.0.1", cfg.pg_port) {
            bail!(
                "embedded PostgreSQL 没在监听 {}（它随 Paperclip 一起停），先 start 再备份",
                cfg.pg_port
            );
        }
        self.must(&prepend(&["db:backup"], args))
    }

    fn onboard(&self, args: &[&str]) -> Result<()> {
        let mut argv = prepend(&["onboard"], args);
        // 无人值守下向导会停在第一个问题上等输入，表现是「卡死」。
        if !ui::interactive() && !args.iter().any(|a| *a == "--yes" || *a == "-y") {
            argv.push("--yes");
        }
        self.must(&argv)
    }
}

// --------------------------------------------------------------- Service

impl Service for Paperclip {
    fn name(&self) -> &str {
        "paperclip"
    }

    fn summary(&self) -> &str {
        "Paperclip 本机服务"
    }

    fn ports(&self) -> Vec<u16> {
        vec![self.config().port]
    }

    fn install(&self, version: Option<&str>) -> Result<()> {
        let ch = match version {
            None => self.channel.unwrap_or(Channel::Prod),
            Some(v) => Channel::parse(v).context(
                "paperclip 的 managed install 自己决定装哪个版本，钉不到指定版本；\
                 这里的 --version 只认通道",
            )?,
        };
        self.install_channel(ch)
    }

    fn upgrade(&self) -> Result<()> {
        // managed install 默认跟 canary；npm 安装跟随首次安装时选的通道。
        let default = if self.using_global_cli() {
            self.global_channel()
        } else {
            Channel::Canary
        };
        self.upgrade_channel(self.channel.unwrap_or(default))
    }

    fn rollback(&self, version: &str) -> Result<()> {
        // 官方只在 install store 里留上一份 payload，没有「回到任意版本」这回事。
        if !matches!(version, "previous" | "prev" | "last" | "-") {
            bail!(
                "paperclip 只能退回 install store 里留着的上一份 payload，退不到指定版本。\n\
                 执行: fundeploy service paperclip rollback previous"
            );
        }
        if self.using_global_cli() {
            bail!("npm 镜像安装不保留 managed payload，无法 rollback；可重新安装指定通道");
        }
        let npmrc = Npmrc::write(NPM_REGISTRY);
        let npm = self.npm_env(npmrc.as_ref());
        self.apply_update(&["--rollback"], &npm)
    }

    fn start(&self) -> Result<()> {
        let sup = self.supervisor();
        if sup.available != Some(false) {
            if self.using_global_cli() {
                self.write_global_service_shim(&self.node_env()?)?;
            }
            self.must(&["service", "start"])?;
            // launchd 返回成功只表示 job 已加载，入口丢失或进程崩溃仍可能没起来。
            if !self.wait_healthy(&self.config(), self.start_timeout, None) {
                bail!(
                    "Paperclip 没在 {} 秒内通过健康检查，请用 status / logs 查看原因",
                    self.start_timeout.as_secs()
                );
            }
            return Ok(());
        }
        self.require_fallback(&sup)?;
        self.start_fallback(&self.config(), &sup.reason())
    }

    fn run(&self) -> Result<()> {
        let bin = self.require_cli()?;
        // 官方 run 自带的「同实例已在 supervisor 下运行」检查覆盖不到 fundeploy 托管的
        // 进程（那种机器上根本没有 supervisor），不挡住就会起第二个实例去抢同一个端口。
        if let Some(pid) = self.fallback_pid() {
            bail!(
                "Paperclip 已由 fundeploy 在后台运行（PID {pid}），\
                 先执行: fundeploy service paperclip stop"
            );
        }
        let mut env = self.cli_env(&self.config());
        env.extend(self.node_env()?);
        let argv = [bin.display().to_string(), "run".to_string()];
        match cmd::spawn_status_in(argv, &env, None)? {
            // 被信号终止就是 Ctrl+C，那是前台运行的正常收场。
            Some(0) | None => Ok(()),
            Some(code) => bail!("paperclipai run 退出（退出码 {code}）"),
        }
    }

    fn stop(&self) -> Result<()> {
        let sup = self.supervisor();
        if sup.available != Some(false) {
            let code = self.exec(&["service", "stop"])?;
            // 无条件再收一次 fundeploy 托管的进程：机器从「没有 supervisor」变成「有」
            // 之后，上次 start 留下的那个不归 supervisor 管辖，只能从 PID 文件收尾。
            // 官方那步失败时也要收——失败的常见原因恰恰是服务管理器里没有这个服务，
            // 那种机器上真在跑的就是托管的那个。
            let reaped = self.stop_fallback(true)?;
            if code != 0 {
                // 官方 stop 分不清「停不下来」和「本来就停着」，自己核实一遍。
                return self.confirm_stopped(code, reaped);
            }
            return self.ensure_port_free();
        }
        // 关掉兜底时也不该假成功：官方 stop 在这种机器上什么都不会停。
        self.require_fallback(&sup)?;
        self.stop_fallback(false)?;
        self.ensure_port_free()
    }

    fn restart(&self) -> Result<()> {
        self.stop()?;
        ui::blank();
        self.start()
    }

    fn status(&self) -> Result<()> {
        let sup = self.supervisor();
        let cfg = self.config();
        if sup.available != Some(false) {
            let code = self.exec(&["service", "status"])?;
            // 只在确实留着 PID 文件时才追加托管那段，免得正常机器上多出无关输出。
            if !self.pid_file().exists() {
                return match code {
                    0 => Ok(()),
                    c => bail!("paperclipai service status 失败（退出码 {c}）"),
                };
            }
            ui::blank();
            self.status_fallback(&cfg, None);
            return Ok(());
        }
        // 官方管理器不可用的原因是上游给的一长段英文，塞进卡片会把框撑到满屏，
        // 所以进框外的脚注，原文一个字不动——那是诊断信息。
        let reason = sup.reason();
        self.status_fallback(&cfg, Some(&reason));
        Ok(())
    }

    fn uninstall(&self) -> Result<()> {
        ui::info(format!(
            "Paperclip 的数据目录 {} 不会删。",
            self.home.display()
        ));
        ui::confirm_destructive(
            "确认卸载 Paperclip 的官方服务和 CLI？",
            &super::uninstall_env_var("paperclip"),
        )?;
        // 先停再卸：官方 service uninstall 在没有服务管理器的机器上同样假成功，不先
        // 收掉 fundeploy 托管的进程就会在服务运行中把它的 payload 删掉。
        self.stop_fallback(false)?;
        self.must(&["service", "uninstall"])?;
        if self.using_global_cli() {
            let prefix = self.global_prefix().display().to_string();
            let (npm, mut npm_env) = self.npm_command()?;
            npm_env.push(("npm_config_audit".to_string(), Some("false".to_string())));
            match cmd::spawn_status_in(
                [
                    &npm,
                    "uninstall",
                    "--global",
                    "--prefix",
                    &prefix,
                    "paperclipai",
                ],
                &npm_env,
                None,
            )? {
                Some(0) => {}
                other => bail!("npm 卸载 paperclipai 失败（退出码 {other:?}）"),
            }
            // 清掉 fundeploy 为全局安装写的 shim 与通道/源标记，免得影响下次重装。
            let _ = std::fs::remove_file(self.global_service_shim_path());
            let _ = std::fs::remove_file(self.global_prefix().join(".fundeploy-registry"));
            let _ = std::fs::remove_file(self.global_prefix().join(".fundeploy-channel"));
        } else {
            self.must(&["uninstall"])?;
        }
        let _ = self.ensure_port_free();
        ui::ok(format!(
            "已卸载 Paperclip 的服务和 CLI；数据留在 {}。",
            self.home.display()
        ));
        Ok(())
    }

    fn extras(&self) -> &'static [Extra] {
        EXTRAS
    }

    fn extra(&self, name: &str, args: &[String]) -> Result<()> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match name {
            "install-canary" => self.install_channel(Channel::Canary),
            "check" => {
                let default = if self.using_global_cli() {
                    self.global_channel()
                } else {
                    Channel::Canary
                };
                let ch = match args.first() {
                    Some(s) => Channel::parse(s)?,
                    None => self.channel.unwrap_or(default),
                };
                self.check(ch)
            }
            "prefetch" => self.prefetch(&args),
            "backup" => self.backup(&args),
            "channels" => self.must(&prepend(&["channels"], &args)),
            "doctor" => self.must(&prepend(&["doctor"], &args)),
            "health" => self.must(&prepend(&["health"], &args)),
            "onboard" => self.onboard(&args),
            "logs" => self.logs(&args),
            "plugin" => self.plugin(&args),
            "service-install" => self.must(&prepend(&["service", "install"], &args)),
            other => bail!("paperclip 没有 {other} 这个动作"),
        }
    }
}

// --------------------------------------------------------------- 小零件

fn secs(key: &str, default: u64) -> Duration {
    Duration::from_secs(env::num(key, default))
}

/// 一段输出的末尾几行，用来在报错里引上游的原话。
fn last_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn or_unknown(s: &str) -> &str {
    if s.is_empty() {
        "未知"
    } else {
        s
    }
}

fn yes_no(cond: bool, yes: &'static str, no: &'static str) -> &'static str {
    if cond {
        yes
    } else {
        no
    }
}

/// 把子命令拼在参数前面。
fn prepend<'a>(head: &[&'a str], rest: &[&'a str]) -> Vec<&'a str> {
    let mut v = head.to_vec();
    v.extend_from_slice(rest);
    v
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// 代理只做隧道（HTTPS 经 CONNECT 透传，TLS 仍是端到端），所以本机 `http://` 代理是
/// 正常用法，这里不强制 https。但限定已知 scheme，免得 registry 地址或一段 shell 被
/// 误填进来之后静默生效。
fn checked_proxy(raw: String) -> Option<String> {
    const OK: [&str; 4] = ["http://", "https://", "socks5://", "socks5h://"];
    if OK.iter().any(|p| raw.starts_with(p)) {
        return Some(raw);
    }
    ui::warn(format!(
        "忽略 PAPERCLIP_HTTPS_PROXY（{raw}）：只支持 http:// https:// socks5:// socks5h://"
    ));
    None
}

fn checked_registry(raw: &str) -> Option<String> {
    let registry = raw.trim_end_matches('/');
    if registry.starts_with("https://")
        && registry.len() > "https://".len()
        && !registry.chars().any(char::is_whitespace)
        && !registry.contains('@')
    {
        return Some(registry.to_string());
    }
    ui::warn("忽略 PAPERCLIP_NPM_REGISTRY：需要不含账号密码的 HTTPS 地址。继续使用 npmjs.org。");
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 镜像地址必须是安全的_https() {
        assert_eq!(
            checked_registry("https://registry.npmmirror.com/"),
            Some("https://registry.npmmirror.com".into())
        );
        for bad in [
            "http://mirror",
            "https://",
            "https://user@host",
            "https://host\nfoo",
        ] {
            assert!(checked_registry(bad).is_none());
        }
    }

    #[test]
    fn 通道只认那两个写法() {
        assert_eq!(Channel::parse("canary").unwrap(), Channel::Canary);
        for s in ["prod", "latest", "stable"] {
            assert_eq!(Channel::parse(s).unwrap(), Channel::Prod);
        }
        // 版本号不是通道。managed install 钉不到具体版本，这里必须拦住而不是
        // 把它当成某个通道悄悄装一个别的版本。
        let err = Channel::parse("2026.1008.0").unwrap_err().to_string();
        assert!(err.contains("canary / prod"), "实际: {err}");
    }

    #[test]
    fn 没有配置文件时用默认端口() {
        // 还没 onboard 过是正常状态：install 之前本来就没有配置，这里不能崩。
        let cfg = parse_config("", Path::new("/tmp/db"));
        assert_eq!(cfg.port, DEFAULT_SERVER_PORT);
        assert_eq!(cfg.pg_port, DEFAULT_PG_PORT);
        assert_eq!(cfg.host, "127.0.0.1");
        assert!(!cfg.embedded_pg);
        assert_eq!(cfg.pg_dir, Path::new("/tmp/db"));
    }

    #[test]
    fn 读得出_embedded_模式和端口() {
        let cfg = parse_config(
            r#"{"database":{"mode":"embedded-postgres","embeddedPostgresPort":54329,
                "embeddedPostgresDataDir":"~/pgdata"},
                "server":{"host":"0.0.0.0","port":9999}}"#,
            Path::new("/tmp/db"),
        );
        assert!(cfg.embedded_pg);
        assert_eq!(cfg.pg_port, 54329);
        assert_eq!(cfg.pg_dir, env::home().join("pgdata"));
        assert_eq!(cfg.host, "0.0.0.0");
        assert_eq!(cfg.port, 9999);
    }

    #[test]
    fn 外部数据库不算_embedded() {
        // 这条决定了三件事：要不要删 DATABASE_URL、备份前要不要查端口、
        // 换 payload 前要不要去收 postmaster。认错一边都会出事。
        let cfg = parse_config(
            r#"{"database":{"mode":"postgres","connectionString":"postgresql://x/y"}}"#,
            Path::new("/tmp/db"),
        );
        assert!(!cfg.embedded_pg);
    }

    #[test]
    fn 配置坏掉时退回默认值而不是崩掉() {
        // 写到一半断电、或者上游换了结构，都会得到这种内容。status 这种只读命令
        // 必须还能打出东西来。
        for junk in ["", "{", "null", "[]", r#"{"server":{"port":"八千"}}"#] {
            let cfg = parse_config(junk, Path::new("/tmp/db"));
            assert_eq!(cfg.port, DEFAULT_SERVER_PORT, "junk={junk}");
        }
    }

    #[test]
    fn 端口为零当作没配() {
        let cfg = parse_config(r#"{"server":{"port":0}}"#, Path::new("/tmp/db"));
        assert_eq!(cfg.port, DEFAULT_SERVER_PORT);
    }

    #[test]
    fn 代理只认已知的_scheme() {
        assert_eq!(
            checked_proxy("http://127.0.0.1:7890".into()).as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            checked_proxy("socks5h://127.0.0.1:1080".into()).as_deref(),
            Some("socks5h://127.0.0.1:1080")
        );
        // 填错的话必须当没填：静默生效的结果是所有下载都走进一个不存在的代理。
        assert_eq!(checked_proxy("127.0.0.1:7890".into()), None);
        assert_eq!(checked_proxy("; rm -rf /".into()), None);
    }

    #[test]
    fn 额外动作的名字不重复() {
        // 重名的那个会被 match 的第一条分支吃掉，另一条永远走不到。
        let mut names: Vec<&str> = EXTRAS.iter().map(|e| e.name).collect();
        let n = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), n, "额外动作重名");
        assert!(EXTRAS.iter().all(|e| !e.about.is_empty()));
    }

    #[test]
    fn 不认识的额外动作有明确报错() {
        // 这条分支必须在动手之前就拦住：往下走就是拿一个拼错的子命令去调官方 CLI。
        let err = Paperclip::from_env()
            .extra("__不存在__", &[])
            .unwrap_err()
            .to_string();
        assert!(err.contains("__不存在__"), "实际: {err}");
    }

    #[test]
    fn 回退只接受_previous_这类说法() {
        let pc = Paperclip::from_env();
        // 给版本号必须明确说「退不到指定版本」，而不是默默退到上一份。
        let err = pc.rollback("2026.1008.0").unwrap_err().to_string();
        assert!(err.contains("退不到指定版本"), "实际: {err}");
    }

    #[test]
    fn 报错里只引上游输出的末尾几行() {
        assert_eq!(last_lines("a\nb\nc\nd", 2), "c\nd");
        // 空行不占配额：npm 的错误输出里空行很多，占着就把有用的那几行挤出去了。
        assert_eq!(
            last_lines("npm error 1\n\n\nnpm error 2\n", 2),
            "npm error 1\nnpm error 2"
        );
        assert_eq!(last_lines("", 3), "");
    }
}
