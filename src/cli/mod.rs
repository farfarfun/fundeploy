//! 命令行解析与分发。

mod menu;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};

use crate::ai;
use crate::common::port;
use crate::dev;
use crate::doctor;
use crate::port_kill;
use crate::selfup;
use crate::service::{self, Service};
use crate::skills;
use crate::source;
use crate::tool::{self, Tool};
use crate::ui;
use crate::Extra;

#[derive(Parser)]
#[command(
    name = "fundeploy",
    version,
    about = "开发环境、工具与服务管理",
    arg_required_else_help = false,
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// 鸿蒙手机软件安装
    #[command(subcommand)]
    Harmony(crate::harmony::Action),
    /// 本机资源面板（CPU、内存、磁盘、GPU）
    Monitor(crate::monitor::Options),
    /// 服务管理（FRP 用 frp client <动作> 或 frp server <动作>）
    #[command(visible_alias = "svc")]
    Service {
        /// 服务名。不给就列出所有服务。
        name: Option<String>,
        #[command(subcommand)]
        action: Option<Action>,
    },
    /// 工具管理
    Tool {
        /// 工具名。不给就列出所有工具。
        name: Option<String>,
        #[command(subcommand)]
        action: Option<ToolAction>,
    },
    /// 换源（pip / npm / brew / cargo / go）
    #[command(visible_alias = "src")]
    Source {
        /// 哪个工具。不给就看全部的当前状态。
        name: Option<String>,
        #[command(subcommand)]
        action: Option<SourceAction>,
    },
    /// 腾端口：查出谁占着，停掉它
    PortKill {
        /// 端口号，可以给多个
        #[arg(required = true, value_name = "PORT")]
        ports: Vec<u16>,
        /// 只看占用情况，不动手
        #[arg(short, long)]
        list: bool,
        /// 不问直接停
        #[arg(short, long)]
        yes: bool,
    },
    /// 诊断：网页打得开、命令行却不动的那类问题
    Doctor {
        #[command(subcommand)]
        what: DoctorWhat,
    },
    /// 开发工具链（go / nodejs / pnpm / rust / uv / python）
    Dev {
        /// 工具名。不给就列出全部的当前状态。
        name: Option<String>,
        #[command(subcommand)]
        action: Option<DevAction>,
    },
    /// AI 命令行工具（claude / codex / cursor / antigravity）
    Ai {
        /// 工具名，或 all 批量安装、升级、卸载。不给就列出全部的当前状态。
        name: Option<String>,
        #[command(subcommand)]
        action: Option<AiAction>,
    },
    /// 技能仓库同步（GitHub 上的 farfarfun-skills）
    Skills {
        #[command(subcommand)]
        action: Option<SkillsAction>,
    },
    /// 升级 fundeploy 自己（包管理器装的就调它自己的升级命令）
    Upgrade {
        /// 装指定版本。比当前旧也照做，这是回退的用法。brew / apt 装的点不了版本。
        #[arg(long, value_name = "版本")]
        version: Option<String>,
        /// 只看有没有新版本，不动手
        #[arg(long)]
        check: bool,
    },
    /// 列出能管的东西
    List,
    /// 这是什么、谁做的
    About,
}

#[derive(Subcommand, Clone)]
enum AiAction {
    /// 装没装、装在哪儿、哪个版本
    Status,
    /// 配置 API 地址、密钥和默认模型
    #[command(visible_alias = "configure")]
    Config,
    /// 使用已保存的配置启动 Cursor 或 Antigravity
    Run {
        /// `--` 之后的参数原样交给上游 CLI
        #[arg(trailing_var_arg = true, value_name = "参数")]
        args: Vec<String>,
    },
    /// 安装
    Install {
        #[command(flatten)]
        how: AiHow,
        /// `--` 之后的参数原样交给官方安装器
        #[arg(trailing_var_arg = true, value_name = "参数")]
        args: Vec<String>,
    },
    /// 升到最新版
    Upgrade {
        #[command(flatten)]
        how: AiHow,
    },
    /// 卸载。不点名装法就每条路都走一遍。
    Uninstall {
        #[command(flatten)]
        how: AiHow,
        /// 不问直接卸
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(clap::Args, Clone)]
struct AiHow {
    /// 装法。不给走 official。
    #[arg(long, value_enum, value_name = "装法")]
    method: Option<ai::Method>,
}

#[derive(Subcommand, Clone)]
enum DevAction {
    /// 装没装、装在哪儿、哪个版本
    Status,
    /// 安装
    Install {
        #[command(flatten)]
        how: DevHow,
        /// python：已存在时删掉重建；其余工具无此动作
        #[arg(long)]
        force: bool,
    },
    /// 升到最新版
    Upgrade {
        #[command(flatten)]
        how: DevHow,
    },
    /// 卸载。不点名装法就两边都清。
    Uninstall {
        #[command(flatten)]
        how: DevHow,
        /// 不问直接卸
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(clap::Args, Clone)]
struct DevHow {
    /// pkg=系统包管理器，source=官方包装到 ~/opt。不给看 FUNDEPLOY_INSTALL_METHOD，再不给用 pkg。
    #[arg(long, value_enum, value_name = "装法")]
    method: Option<dev::Method>,
    /// 钉版本。go/nodejs/rust 只在 source 装法下有效；python 用它选 Python 版本。
    #[arg(long, value_name = "版本")]
    version: Option<String>,
}

#[derive(Subcommand, Clone)]
enum SkillsAction {
    /// 查远端，列出每个仓库在本机的状态
    #[command(visible_alias = "ls")]
    List,
    /// 把缺的装上、已有的更新到最新
    Sync,
    /// 装一个
    Install {
        /// 仓库名
        name: String,
    },
    /// 更新一个
    Update {
        /// 仓库名
        name: String,
    },
    /// 删掉本地的仓库（有本地改动的会被拒绝）
    Rm {
        /// 仓库名；不给就要配 --all
        name: Option<String>,
        /// 删掉本地全部已装的
        #[arg(long, conflicts_with = "name")]
        all: bool,
        /// 不问直接删
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum DoctorWhat {
    /// GitHub 连不上 / clone 卡住
    Github {
        /// 改到某条通道上；只给 --fix 不给通道名就按诊断结果自动挑
        #[arg(long, value_enum, value_name = "通道", num_args = 0..=1, default_missing_value = "auto")]
        fix: Option<doctor::github::Fix>,
        /// 撤掉 fundeploy 写进 git / ssh 配置里的东西
        #[arg(long, conflicts_with = "fix")]
        undo: bool,
    },
}

#[derive(Subcommand, Clone)]
enum SourceAction {
    /// 列出可用的源
    #[command(visible_alias = "ls")]
    List,
    /// 看当前配的是哪个
    Status,
    /// 测所有源的延迟
    Test,
    /// 换源。不给名字就自动选最快的那个。
    Use {
        /// 源名，或者直接给一个 http(s) 地址
        mirror: Option<String>,
    },
    /// 恢复官方源
    Reset,
    /// 添一个自己的源
    Add {
        /// 短名，以后用它点名
        name: String,
        /// 地址
        url: String,
        /// 备注，列表里显示
        #[arg(long)]
        label: Option<String>,
    },
    /// 删掉自己添的源
    Rm {
        /// 短名
        name: String,
    },
}

#[derive(clap::Args, Clone, Default)]
struct AutostartOptions {
    /// 同时启动或停止服务
    #[arg(long)]
    now: bool,
    /// 用户级 systemd，首次启用时默认使用
    #[arg(long, conflicts_with = "system")]
    user: bool,
    /// 系统级 systemd，使用当前账号运行，管理时需要 root 或 sudo
    #[arg(long)]
    system: bool,
}

impl AutostartOptions {
    fn scope(&self) -> Option<service::AutostartScope> {
        if self.system {
            Some(service::AutostartScope::System)
        } else if self.user {
            Some(service::AutostartScope::User)
        } else {
            None
        }
    }
}

#[derive(Subcommand, Clone)]
enum Action {
    /// 查看和修改服务配置
    #[command(disable_help_flag = true)]
    Config {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// 安装
    Install {
        /// 钉到某个版本，不给就装最新版
        #[arg(long)]
        version: Option<String>,
    },
    /// 升到最新版（升级前在跑的话，换完包自动拉起来）
    Upgrade,
    /// 回退到指定版本
    Rollback {
        /// 版本号，例如 1.1.109
        version: String,
    },
    /// 后台启动
    Start,
    /// 前台运行（Ctrl+C 退出）
    Run,
    /// 停止
    Stop,
    /// 重启
    Restart,
    /// 启用开机自启（Linux systemd，支持 new-api、frpc、frps）
    #[command(
        override_usage = "fundeploy service <new-api|frpc|frps> enable [--now] [--user|--system]\n       fundeploy service frp <client|server> enable [--now] [--user|--system]"
    )]
    Enable(AutostartOptions),
    /// 关闭开机自启（Linux systemd，支持 new-api、frpc、frps）
    #[command(
        override_usage = "fundeploy service <new-api|frpc|frps> disable [--now] [--user|--system]\n       fundeploy service frp <client|server> disable [--now] [--user|--system]"
    )]
    Disable(AutostartOptions),
    /// 看状态
    Status,
    /// 卸载
    Uninstall,

    /// 服务自己声明的额外动作（见 [`Service::extras`]），原样收下交给它。
    ///
    /// 参数不在这里解析：额外动作多半是转调上游 CLI，`-f`、`--repair` 这些该由
    /// 上游自己认，clap 插一手只会把它不认识的选项拦下来。
    #[command(external_subcommand)]
    Extra(Vec<String>),
}

/// 标准动作的名字。
///
/// [`Action::Extra`] 一旦生效，clap 就不再为拼错的子命令报错了——`statsu` 会被
/// 原样收下。这份名单是用来把那条报错补回去的，有测试守着它和 clap 不脱节。
const STANDARD: [&str; 12] = [
    "config",
    "install",
    "upgrade",
    "rollback",
    "start",
    "run",
    "stop",
    "restart",
    "enable",
    "disable",
    "status",
    "uninstall",
];

impl Action {
    fn label(&self) -> String {
        match self {
            Action::Config { .. } => "config   查看和修改配置".to_string(),
            Action::Install { .. } => "install  安装".to_string(),
            Action::Upgrade => "upgrade  升到最新版".to_string(),
            Action::Rollback { .. } => "rollback 回退到指定版本".to_string(),
            Action::Start => "start    后台启动".to_string(),
            Action::Run => "run      前台运行".to_string(),
            Action::Stop => "stop     停止".to_string(),
            Action::Restart => "restart  重启".to_string(),
            Action::Enable(_) => "enable   开启开机自启".to_string(),
            Action::Disable(_) => "disable  关闭开机自启".to_string(),
            Action::Status => "status   看状态".to_string(),
            Action::Uninstall => "uninstall 卸载".to_string(),
            Action::Extra(argv) => argv.join(" "),
        }
    }

    /// 这个动作从菜单选中之后，还得再问一次参数吗。
    ///
    /// [`Action::menu`] 只能摆出不带参数的占位，带必填参数的动作必须由
    /// [`menu::pick_and_run`] 补问，否则会拿着空值一路走到底。这里是那份名单的唯一出处
    /// ——`pick_and_run` 和测试都读它，所以加了新的带参数动作时，改完这里测试会
    /// 立刻提醒你去补那条分支。
    fn needs_input(&self) -> bool {
        matches!(self, Action::Rollback { .. })
    }

    /// 交互菜单里列出的动作。
    ///
    /// 顺序是「常用的在前」，不是 clap 里的声明顺序。但**必须一个不少**——菜单是
    /// 唯一能发现这些动作的地方，漏掉的那个等于不存在。有测试钉着它和 clap 一致。
    fn menu() -> Vec<Action> {
        vec![
            Action::Status,
            Action::Config { args: vec![] },
            Action::Start,
            Action::Stop,
            Action::Restart,
            Action::Enable(AutostartOptions::default()),
            Action::Disable(AutostartOptions::default()),
            Action::Install { version: None },
            Action::Upgrade,
            Action::Run,
            // 版本号在选中之后再问，这里只占位。
            Action::Rollback {
                version: String::new(),
            },
            Action::Uninstall,
        ]
    }

    fn apply(&self, svc: &dyn Service) -> Result<()> {
        match self {
            Action::Config { args } => svc.configure(args),
            Action::Install { version } => svc.install(version.as_deref()),
            Action::Upgrade => svc.upgrade(),
            Action::Rollback { version } => svc.rollback(version),
            Action::Start => svc.start(),
            Action::Run => svc.run(),
            Action::Stop => svc.stop(),
            Action::Restart => svc.restart(),
            Action::Enable(opts) => svc.autostart_in(true, opts.now, opts.scope()),
            Action::Disable(opts) => svc.autostart_in(false, opts.now, opts.scope()),
            Action::Status => svc.status(),
            Action::Uninstall => svc.uninstall(),
            Action::Extra(argv) => run_extra(svc, argv),
        }
    }
}

#[derive(Subcommand, Clone)]
enum ToolAction {
    /// 安装
    Install {
        /// 钉到某个版本，不给就装最新版
        #[arg(long)]
        version: Option<String>,
    },
    /// 升到最新版
    Upgrade,
    /// 看状态
    Status,
    /// 卸载
    Uninstall,

    /// 工具自己声明的额外动作（见 [`Tool::extras`]）。
    #[command(external_subcommand)]
    Extra(Vec<String>),
}

/// 工具的四个标准动作。作用同 [`STANDARD`]。
const TOOL_STANDARD: [&str; 4] = ["install", "upgrade", "status", "uninstall"];

impl ToolAction {
    fn label(&self) -> String {
        match self {
            ToolAction::Install { .. } => "install  安装".to_string(),
            ToolAction::Upgrade => "upgrade  升到最新版".to_string(),
            ToolAction::Status => "status   看状态".to_string(),
            ToolAction::Uninstall => "uninstall 卸载".to_string(),
            ToolAction::Extra(argv) => argv.join(" "),
        }
    }

    fn menu() -> Vec<ToolAction> {
        vec![
            ToolAction::Status,
            ToolAction::Install { version: None },
            ToolAction::Upgrade,
            ToolAction::Uninstall,
        ]
    }

    fn apply(&self, t: &dyn Tool) -> Result<()> {
        match self {
            ToolAction::Install { version } => t.install(version.as_deref()),
            ToolAction::Upgrade => t.upgrade(),
            ToolAction::Status => t.status(),
            ToolAction::Uninstall => t.uninstall(),
            ToolAction::Extra(argv) => {
                let (name, args) = split_extra(t.name(), "tool", t.extras(), &TOOL_STANDARD, argv)?;
                t.extra(name, args)
            }
        }
    }
}

/// 执行一个服务声明的额外动作。
fn run_extra(svc: &dyn Service, argv: &[String]) -> Result<()> {
    let (name, args) = split_extra(svc.name(), "service", svc.extras(), &STANDARD, argv)?;
    svc.extra(name, args)
}

/// 把 `额外动作名 参数...` 拆开，顺便核一遍这个名字确实被声明过。
///
/// 必须核：clap 的 external_subcommand 会原样收下任何没见过的词，不核的话
/// `statsu` 这种手滑会一路传下去，变成一条拿拼错的子命令去调上游 CLI 的调用——
/// 报错也就成了上游的用法提示，跟「打错了」八竿子打不着。
fn split_extra<'a>(
    who: &str,
    domain: &str,
    extras: &[Extra],
    standard: &[&str],
    argv: &'a [String],
) -> Result<(&'a str, &'a [String])> {
    let Some((name, args)) = argv.split_first() else {
        bail!("没给动作名。看全部动作: fundeploy {domain} {who} --help");
    };
    if !extras.iter().any(|e| e.name == name) {
        let known: Vec<&str> = standard
            .iter()
            .copied()
            .chain(extras.iter().map(|e| e.name))
            .collect();
        bail!("{who} 没有 {name} 这个动作。可选: {}", known.join("、"));
    }
    Ok((name, args))
}

pub fn cli_main() -> Result<()> {
    match dispatch() {
        Err(e)
            if matches!(
                e.downcast_ref::<inquire::InquireError>(),
                Some(
                    inquire::InquireError::OperationCanceled
                        | inquire::InquireError::OperationInterrupted
                )
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

fn dispatch() -> Result<()> {
    // 必须在任何交互之前：inquire 不走 ui::color()，默认配色会在重定向时把 ANSI
    // 码漏进管道。
    ui::init_theme();
    match Cli::parse().command {
        Some(Command::Harmony(action)) => action.run(),
        Some(Command::Monitor(options)) => options.run(),
        Some(Command::List) => {
            list_all();
            Ok(())
        }
        Some(Command::Service { name, action }) => service_cmd(name, action),
        Some(Command::Tool { name, action }) => tool_cmd(name, action),
        Some(Command::Source { name, action }) => source_cmd(name, action),
        Some(Command::PortKill { ports, list, yes }) => {
            if list {
                port_kill::list(&ports)
            } else {
                port_kill::kill(&ports, yes)
            }
        }
        Some(Command::Doctor { what }) => match what {
            DoctorWhat::Github { fix, undo } => match (fix, undo) {
                (_, true) => doctor::github::undo(),
                (Some(f), _) => doctor::github::fix(f),
                // 不带动作时只诊断，不改配置：这条命令多半是在「出了问题想看看」
                // 的时候跑的，默认就动别人的 git 配置太横了。
                _ => doctor::github::diagnose(),
            },
        },
        Some(Command::Dev { name, action }) => dev_cmd(name, action),
        Some(Command::Ai { name, action }) => ai_cmd(name, action),
        Some(Command::Skills { action }) => skills_cmd(action),
        Some(Command::Upgrade { version, check }) => selfup::run(version.as_deref(), check),
        Some(Command::About) => {
            about();
            Ok(())
        }
        None => menu::no_args(),
    }
}

fn dev_cmd(name: Option<String>, action: Option<DevAction>) -> Result<()> {
    let Some(name) = name else {
        dev::status_all(&dev::registry::all())?;
        dev::python::list()?;
        ui::blank();
        ui::hint("装: fundeploy dev <go|nodejs|pnpm|rust|uv|python> install [--method pkg|source]");
        return Ok(());
    };

    // 不给动作时只报状态，不动手：这一域的每个动作都会往机器上写东西。
    let action = action.unwrap_or(DevAction::Status);

    if name == "python" || name == "python-env" || name == "py" {
        return match action {
            DevAction::Status => dev::python::list(),
            DevAction::Install { how, force } => {
                dev::python::install(how.version.as_deref(), force)
            }
            DevAction::Upgrade { how } => dev::python::update(how.version.as_deref()),
            DevAction::Uninstall { how, yes } => {
                dev::python::uninstall(how.version.as_deref(), yes)
            }
        };
    }

    let d = dev::registry::find(&name).ok_or_else(|| {
        anyhow::anyhow!(
            "没有 {name} 这样东西。可选: {}、python",
            dev::registry::names().join("、")
        )
    })?;
    match action {
        DevAction::Status => dev::status(d.as_ref()),
        DevAction::Install { how, force } => {
            if force {
                bail!("--force 只对 python 有意义。");
            }
            dev::install(d.as_ref(), how.method, how.version.as_deref())
        }
        DevAction::Upgrade { how } => dev::upgrade(d.as_ref(), how.method),
        DevAction::Uninstall { how, yes } => dev::uninstall(d.as_ref(), how.method, yes),
    }
}

fn ai_cmd(name: Option<String>, action: Option<AiAction>) -> Result<()> {
    let Some(name) = name else {
        return ai::list();
    };
    if name == "all" {
        return match action.unwrap_or(AiAction::Status) {
            AiAction::Status => ai::list(),
            AiAction::Config | AiAction::Run { .. } => bail!("请指定一个 AI 工具"),
            AiAction::Install { how, args } => {
                ai::each(how.method, |t| t.install(how.method, &args))
            }
            AiAction::Upgrade { how } => ai::each(how.method, |t| t.upgrade(how.method)),
            AiAction::Uninstall { how, yes } => {
                ai::each(how.method, |t| t.uninstall(how.method, yes))
            }
        };
    }
    let t = ai::registry::find(&name).ok_or_else(|| {
        anyhow::anyhow!(
            "没有 {name} 这样东西。可选: {}",
            ai::registry::names().join("、")
        )
    })?;
    // 跟 dev 一样：不给动作时只报状态，不动手。
    match action.unwrap_or(AiAction::Status) {
        AiAction::Status => t.status(),
        AiAction::Config => ai::config::configure(&t),
        AiAction::Run { args } => ai::config::run(&t, &args),
        AiAction::Install { how, args } => t.install(how.method, &args),
        AiAction::Upgrade { how } => t.upgrade(how.method),
        AiAction::Uninstall { how, yes } => t.uninstall(how.method, yes),
    }
}

fn skills_cmd(action: Option<SkillsAction>) -> Result<()> {
    match action {
        Some(SkillsAction::List) | None => skills::list(),
        Some(SkillsAction::Sync) => skills::sync(),
        Some(SkillsAction::Install { name }) => skills::install(&name),
        Some(SkillsAction::Update { name }) => skills::update(&name),
        Some(SkillsAction::Rm { name, all, yes }) => skills::remove(name.as_deref(), all, yes),
    }
}

fn source_cmd(name: Option<String>, action: Option<SourceAction>) -> Result<()> {
    let Some(name) = name else {
        // 不点名就把五个的现状一次报全：人想知道的通常是「我这台机器配了什么」，
        // 而不是「有哪些能配」。
        for s in source::registry::all() {
            s.status()?;
            ui::blank();
        }
        ui::hint("换源: fundeploy source <pip|npm|brew|cargo|go> use [源名]");
        return Ok(());
    };

    let s = source::registry::find(&name)?;
    let action = match action {
        Some(a) => a,
        None if ui::interactive() => menu::pick_source_action()?,
        // 无人值守下默认看状态，而不是默默换源——换源会动配置文件。
        None => SourceAction::Status,
    };

    match action {
        SourceAction::List => s.list(),
        SourceAction::Status => s.status(),
        SourceAction::Test => s.test(),
        SourceAction::Use { mirror } => s.switch(mirror.as_deref()),
        SourceAction::Reset => s.reset(),
        SourceAction::Add { name, url, label } => {
            source::store::add(s.name(), &name, &url, label.as_deref())?;
            ui::ok(format!("已添加 {name} -> {}", source::display_url(&url)));
            ui::hint(format!("换过去: fundeploy source {} use {name}", s.name()));
            Ok(())
        }
        SourceAction::Rm { name } => {
            if source::store::remove(s.name(), &name)? {
                ui::ok(format!("已删除 {name}"));
            } else {
                // 内置源删不掉，但说「没有这个源」会让人以为是打错了名字。
                ui::warn(format!(
                    "{} 里没有你自己添的 {name}（内置源删不掉）。",
                    s.name()
                ));
            }
            Ok(())
        }
    }
}

fn list_services() {
    ui::heading("服务");
    for (s, ports) in service::registry::all_with_ports() {
        let ports = ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "  {}{}{}",
            ui::strong(ui::pad(s.name(), 16)),
            ui::muted(ui::pad(&ports, 22)),
            s.summary()
        );
    }
}

fn list_all() {
    // 一律先 ui::pad 再上色: pad 算的是终端显示宽度, 带着 ANSI 转义码进去, 那些
    // 不可见的字节会被当成列宽, 整张表歪得莫名其妙。
    list_services();
    ui::blank();
    list_tools();
    ui::blank();
    ui::heading("可换源");
    for s in source::registry::all() {
        println!("  {}{}", ui::strong(ui::pad(s.name(), 16)), s.summary());
    }
}

/// `fundeploy about`：这是什么、谁做的、去哪儿找。
///
/// 内容和 README 的「关于 farfarfun」一节对齐。fundeploy 目前基本只在自己人里
/// 用，这条命令是顺手把组织带出去的地方。
fn about() {
    ui::brand();
    ui::blank();
    ui::info("专注实用工具库的开源组织，涵盖云存储、数据处理、AI、多媒体与开发工具链。");
    ui::blank();
    ui::Card::new("farfarfun")
        .section("组织")
        .row("主页", "https://github.com/farfarfun")
        .row("PyPI", "https://pypi.org/user/niuliangtao/")
        .row("联系", "farfarfun@qq.com")
        // apt 源和 Homebrew tap 是同一个仓库：那边一个源管全组织的包，
        // fundeploy 发版时只是通知它重建索引。
        .section("分发")
        .row("包源", "https://github.com/farfarfun/packages")
        .row("apt", "https://farfarfun.github.io/packages/deb")
        .row("brew tap", "farfarfun/packages")
        .section("本项目")
        .row("仓库", "https://github.com/farfarfun/fundeploy")
        .row("许可", "MIT")
        .print();

    // 这几条是要被复制去敲的，所以用常色、不省略，也不塞进卡片——它们比框里任何
    // 字段都长，塞进去只会把框撑到满屏或者被掐成认不出的样子。
    ui::blank();
    ui::heading("装一份");
    ui::info(
        "  curl -fsSL https://raw.githubusercontent.com/farfarfun/fundeploy/HEAD/install.sh | sh",
    );
    ui::blank();
    ui::info("  brew tap farfarfun/packages https://github.com/farfarfun/packages");
    ui::info("  brew install farfarfun/packages/fundeploy");
    ui::hint("Homebrew 6.0 起第三方 tap 默认不可信，装之前先 brew trust farfarfun/packages");
    ui::blank();
    ui::hint("能管什么: fundeploy list");
}

fn list_tools() {
    ui::heading("工具");
    for t in tool::registry::all() {
        println!("  {}{}", ui::strong(ui::pad(t.name(), 16)), t.summary());
    }
}

/// 所有服务的状态总览（`fundeploy service status`）。
///
/// 只探端口、不碰 PID 文件：这条命令的用处是「扫一眼这台机器上什么在跑」，得快。
/// 单个服务的细节（PID、版本、日志路径）归 `fundeploy service <服务> status`。
///
/// 端口被占不等于「我们起的那份在跑」——别人的进程也可能正好坐在同一个端口上。
/// 这里刻意不去分辨：总览回答的是「这个口通不通」，认归属是单服务 status 的事。
fn status_all() {
    ui::heading("服务状态");
    let all = service::registry::all_with_ports();
    let every: Vec<u16> = all
        .iter()
        .flat_map(|(_, ports)| ports.iter().copied())
        .collect();
    let taken = port::listening_many(&every);
    for (s, ports) in all {
        let up = ports.iter().filter(|p| taken.contains(p)).count();
        let (kind, label) = match (up, ports.len()) {
            (_, 0) => (ui::State::Idle, "没有端口".to_string()),
            (0, _) => (ui::State::Idle, "端口未监听".to_string()),
            (u, n) if u == n => (ui::State::Up, "端口已监听".to_string()),
            (u, n) => (ui::State::Partial, format!("部分端口监听 {u}/{n}")),
        };
        let list: Vec<String> = ports.iter().map(u16::to_string).collect();
        println!(
            "  {}{}{}",
            ui::strong(ui::pad(s.name(), 16)),
            ui::muted(ui::pad(&list.join(" "), 22)),
            ui::state(kind, label)
        );
    }
    ui::blank();
    ui::hint("细节: fundeploy service <服务> status");
}

/// 所有工具的状态（`fundeploy tool status`）。
///
/// 工具没有端口可探，[`Tool`] 也只给了会自己打印的 `status()`，所以这里逐个调。
/// 一个工具查不了不该挡住后面的——这条命令是来看全局的。
///
/// 不在这儿补标题：每个工具的 `status()` 自己就会打一个，再加一层会变成重复两行。
fn tool_status_all() {
    for (i, t) in tool::registry::all().iter().enumerate() {
        if i > 0 {
            ui::blank();
        }
        if let Err(e) = t.status() {
            ui::warn(format!("{} 查不了: {e}", t.name()));
        }
    }
}

#[derive(Parser)]
#[command(
    bin_name = "fundeploy service frp",
    no_binary_name = true,
    disable_help_subcommand = true
)]
struct FrpCommand {
    /// client 客户端（frpc）或 server 服务端（frps）
    #[arg(value_parser = ["client", "server", "frpc", "frps"])]
    role: String,
    #[command(subcommand)]
    action: Option<Action>,
}

fn service_cmd(name: Option<String>, action: Option<Action>) -> Result<()> {
    let Some(name) = name else {
        // 不给服务名时 clap 会把 `fundeploy service status` 里的 status 解析成
        // action。以前这儿只看 name，解析出来的 action 被整个丢掉——给了动作却
        // 一声不吭地打出一张清单，退出码还是 0。
        return match action {
            Some(Action::Status) => {
                status_all();
                Ok(())
            }
            // 其余动作一律拒绝而不是对所有服务来一遍：`service stop` 看着像
            // 「停一下」，真跑起来是把这台机器上十几个服务全停了。
            Some(_) => bail!(
                "这个动作要点名服务: fundeploy service <服务> <动作>\n\
                 可选: {}\n\
                 不点名只支持 status（所有服务的状态总览）。",
                service::registry::names().join("、")
            ),
            None => {
                list_services();
                Ok(())
            }
        };
    };

    if let ("frp", Some(Action::Extra(args))) = (name.as_str(), &action) {
        let cmd = FrpCommand::parse_from(args);
        let role = match cmd.role.as_str() {
            "client" | "frpc" => "frpc",
            _ => "frps",
        };
        return service_cmd(Some(role.into()), cmd.action);
    }

    let svc = service::registry::find(&name).ok_or_else(|| {
        anyhow::anyhow!(
            "没有叫 {name} 的服务。可选: {}",
            service::registry::names().join("、")
        )
    })?;

    match action {
        Some(a) => a.apply(svc.as_ref()),
        None => menu::pick_and_run(svc.as_ref()),
    }
}

fn tool_cmd(name: Option<String>, action: Option<ToolAction>) -> Result<()> {
    let Some(name) = name else {
        // 同 service_cmd：`fundeploy tool status` 的 status 会被解析成 action。
        return match action {
            Some(ToolAction::Status) => {
                tool_status_all();
                Ok(())
            }
            Some(_) => bail!(
                "这个动作要点名工具: fundeploy tool <工具> <动作>\n\
                 可选: {}\n\
                 不点名只支持 status。",
                tool::registry::names().join("、")
            ),
            None => {
                list_tools();
                Ok(())
            }
        };
    };

    let t = tool::registry::find(&name).ok_or_else(|| {
        anyhow::anyhow!(
            "没有叫 {name} 的工具。可选: {}",
            tool::registry::names().join("、")
        )
    })?;

    match action {
        Some(a) => a.apply(t.as_ref()),
        None => menu::pick_and_run_tool(t.as_ref()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn 命令定义本身是合法的() {
        // clap 的参数冲突（重复的长选项、子命令重名）只在运行时才炸，
        // 这条断言把它提到编译测试阶段。
        Cli::command().debug_assert();
    }

    #[test]
    fn 菜单和命令两边都不许漏() {
        // 无参数菜单是手写的第二份命令清单，和 clap 的定义会漂移。双向断言:
        // 漏一边就红。`upgrade` 和 `list` 曾经只在 --help 里有、菜单里没有。
        let commands: Vec<String> = Cli::command()
            .get_subcommands()
            // help 是 clap 自动生成的，不该出现在菜单上。
            .filter(|c| c.get_name() != "help")
            .map(|c| c.get_name().to_string())
            .collect();

        for item in menu::MENU {
            let head = item.split_whitespace().next().unwrap_or("");
            assert!(
                commands.contains(&head.to_string()),
                "菜单项 {head} 不是真实命令；可选: {commands:?}"
            );
        }
        for name in &commands {
            assert!(
                menu::MENU.iter().any(|m| m.starts_with(name.as_str())),
                "命令 {name} 没进无参数菜单"
            );
        }
    }

    #[test]
    fn 不点名时的_status_是动作而不是服务名() {
        // 这是 `fundeploy service status` 那个回归的根: clap 把 status 解析成
        // action、name 留空，而旧代码只看 name，于是把 action 整个丢掉、打了张
        // 清单还返回 0。
        let cli = Cli::try_parse_from(["fundeploy", "service", "status"]).unwrap();
        match cli.command {
            Some(Command::Service { name, action }) => {
                assert!(name.is_none(), "status 不该被当成服务名");
                assert!(
                    matches!(action, Some(Action::Status)),
                    "status 没被解析成 Status 动作"
                );
            }
            _ => panic!("fundeploy service status 没被解析成 Service 命令"),
        }
    }

    #[test]
    fn 解析服务动作() {
        let cli = Cli::try_parse_from(["fundeploy", "service", "funread", "start"]).unwrap();
        match cli.command {
            Some(Command::Service { name, action }) => {
                assert_eq!(name.as_deref(), Some("funread"));
                assert!(matches!(action, Some(Action::Start)));
            }
            _ => panic!("解析成了别的命令"),
        }
    }

    #[test]
    fn rollback_必须给版本号() {
        // 不给版本号就回退是没有意义的，这里要在解析阶段就挡住。
        assert!(Cli::try_parse_from(["fundeploy", "service", "x", "rollback"]).is_err());
        assert!(Cli::try_parse_from(["fundeploy", "service", "x", "rollback", "1.1.109"]).is_ok());
    }

    #[test]
    fn install_的版本号是可选的() {
        let cli = Cli::try_parse_from(["fundeploy", "service", "x", "install"]).unwrap();
        match cli.command {
            Some(Command::Service {
                action: Some(Action::Install { version }),
                ..
            }) => {
                assert_eq!(version, None);
            }
            _ => panic!("解析成了别的命令"),
        }
        let cli =
            Cli::try_parse_from(["fundeploy", "service", "x", "install", "--version", "1.2.3"])
                .unwrap();
        match cli.command {
            Some(Command::Service {
                action: Some(Action::Install { version }),
                ..
            }) => {
                assert_eq!(version.as_deref(), Some("1.2.3"));
            }
            _ => panic!("解析成了别的命令"),
        }
    }

    #[test]
    fn 不带参数不报错() {
        // 交互菜单的入口。解析阶段必须放行，否则无人值守下连 help 都打不出来。
        let cli = Cli::try_parse_from(["fundeploy"]).unwrap();
        assert!(cli.command.is_none());
    }

    #[test]
    fn 不认识的子命令要报错() {
        assert!(Cli::try_parse_from(["fundeploy", "没这个命令"]).is_err());
    }

    /// clap 那边某个域实际有哪些子命令。
    fn 子命令(域: &str) -> Vec<String> {
        let cmd = Cli::command();
        let d = cmd
            .find_subcommand(域)
            .unwrap_or_else(|| panic!("没有 {域} 子命令"));
        let mut names: Vec<String> = d
            .get_subcommands()
            .map(|c| c.get_name().to_string())
            .filter(|n| n != "help")
            .collect();
        names.sort();
        names
    }

    /// 菜单项形如 `install  安装`，取前面那个命令名。
    fn 首词(s: &str) -> String {
        s.split_whitespace().next().unwrap_or("").to_string()
    }

    #[test]
    fn 交互菜单列全了每个域的动作() {
        // 每个域的动作菜单都是手写的第二份清单，和 clap 的定义天然会漂移。漏掉的
        // 动作在交互里等于不存在——而菜单正是「不知道有哪些命令」时唯一能翻的地方。
        // 已经漏过：service 的 rollback、source 的 add/rm，以及 ai / dev / skills
        // 整域（菜单从前直接跳列表，一个动作都到不了）。
        for (域, 菜单) in [
            ("source", &menu::SOURCE_MENU[..]),
            ("ai", &menu::AI_MENU[..]),
            ("dev", &menu::DEV_MENU[..]),
            ("skills", &menu::SKILLS_MENU[..]),
        ] {
            let mut mine: Vec<String> = 菜单.iter().map(|(k, _)| k.to_string()).collect();
            mine.sort();
            assert_eq!(子命令(域), mine, "{域} 的交互菜单和 clap 对不上");
        }
    }

    #[test]
    fn 服务和工具的动作菜单不漏项() {
        // 和下面那条的区别：STANDARD / TOOL_STANDARD 守的是「拼错子命令时的报错
        // 文案」，这条守的是**交互里真正列出来的那些**。rollback 曾经只在前者里
        // 有——报错认得它，菜单里却找不到。
        let mut mine: Vec<String> = Action::menu().iter().map(|a| 首词(&a.label())).collect();
        mine.sort();
        assert_eq!(子命令("service"), mine, "service 的动作菜单漏项了");

        let mut mine: Vec<String> = ToolAction::menu()
            .iter()
            .map(|a| 首词(&a.label()))
            .collect();
        mine.sort();
        assert_eq!(子命令("tool"), mine, "tool 的动作菜单漏项了");
    }

    #[test]
    fn 标准动作名单和_clap_不脱节() {
        // STANDARD 是手抄的，加了动作忘了抄就会在报错里漏掉它。
        let mut mine = STANDARD.to_vec();
        mine.sort_unstable();
        assert_eq!(子命令("service"), mine);

        let mut mine = TOOL_STANDARD.to_vec();
        mine.sort_unstable();
        assert_eq!(子命令("tool"), mine);
    }

    #[test]
    fn 解析工具动作() {
        let cli = Cli::try_parse_from(["fundeploy", "tool", "open-pencil", "status"]).unwrap();
        match cli.command {
            Some(Command::Tool { name, action }) => {
                assert_eq!(name.as_deref(), Some("open-pencil"));
                assert!(matches!(action, Some(ToolAction::Status)));
            }
            _ => panic!("解析成了别的命令"),
        }
    }

    #[test]
    fn 工具没有起停这类动作() {
        // 工具是没有进程的东西，`start` 应当像拼错了一样被挡下，而不是被
        // external_subcommand 收下再传到工具里。
        let err = tool_cmd(
            Some("open-pencil".into()),
            Some(ToolAction::Extra(vec!["start".into()])),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("start"), "实际: {err}");
        assert!(err.contains("install"), "实际: {err}");
    }

    #[test]
    fn 工具的额外动作被放行() {
        let cli = Cli::try_parse_from(["fundeploy", "tool", "open-pencil", "mcp-config"]).unwrap();
        match cli.command {
            Some(Command::Tool {
                action: Some(ToolAction::Extra(argv)),
                ..
            }) => assert_eq!(argv, ["mcp-config"]),
            _ => panic!("解析成了别的命令"),
        }
    }

    #[test]
    fn 不存在的工具名报错里列出可选项() {
        let err = tool_cmd(Some("没这个工具".into()), Some(ToolAction::Status))
            .unwrap_err()
            .to_string();
        assert!(err.contains("open-pencil"), "实际: {err}");
    }

    #[test]
    fn 工具菜单里的动作都不需要额外参数() {
        for a in ToolAction::menu() {
            assert!(!matches!(a, ToolAction::Extra(_)));
        }
    }

    #[test]
    fn 没见过的动作被原样收下交给服务() {
        // external_subcommand 生效后 clap 不再报错，核名字这件事归 run_extra。
        let cli = Cli::try_parse_from(["fundeploy", "service", "paperclip", "doctor", "--repair"])
            .unwrap();
        match cli.command {
            Some(Command::Service {
                action: Some(Action::Extra(argv)),
                ..
            }) => assert_eq!(argv, ["doctor", "--repair"]),
            _ => panic!("解析成了别的命令"),
        }
    }

    #[test]
    fn 手滑拼错的动作报错里列出可选项() {
        // 不核名字的话，`statsu` 会被当成额外动作一路传到上游 CLI，
        // 报出来的是上游的用法提示，跟「打错了」八竿子打不着。
        let err = service_cmd(
            Some("funread".into()),
            Some(Action::Extra(vec!["statsu".into()])),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("statsu"), "实际: {err}");
        assert!(err.contains("status"), "实际: {err}");
    }

    #[test]
    fn 声明了额外动作的服务在报错里也列出它们() {
        let err = service_cmd(
            Some("paperclip".into()),
            Some(Action::Extra(vec!["没这个".into()])),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("doctor"), "实际: {err}");
    }

    #[test]
    fn 菜单里要补参数的动作只有_rollback() {
        // 菜单选完就执行，带必填参数的动作混进来会拿着空值一路走到底。rollback 是
        // 唯一的例外: pick_and_run 看 needs_input() 把它分流出去, 先问版本号、空的
        // 就报错。这条断言的是那份名单本身——改了 needs_input 却忘了在
        // pick_and_run 里接一下, 这里会红。
        let 要补: Vec<String> = Action::menu()
            .iter()
            .filter(|a| a.needs_input())
            .map(|a| 首词(&a.label()))
            .collect();
        assert_eq!(要补, ["rollback"]);
    }

    #[test]
    fn 解析腾端口() {
        let cli = Cli::try_parse_from(["fundeploy", "port-kill", "8080", "8081", "-y"]).unwrap();
        match cli.command {
            Some(Command::PortKill { ports, list, yes }) => {
                assert_eq!(ports, [8080, 8081]);
                assert!(!list);
                assert!(yes);
            }
            _ => panic!("解析成了别的命令"),
        }
    }

    #[test]
    fn 腾端口必须给端口号() {
        // 不给端口就执行等于「停掉所有端口上的进程」，必须在解析阶段挡住。
        assert!(Cli::try_parse_from(["fundeploy", "port-kill"]).is_err());
        // 端口号超出 u16 也该在这儿被拒，而不是跑起来再说。
        assert!(Cli::try_parse_from(["fundeploy", "port-kill", "70000"]).is_err());
    }

    #[test]
    fn 不存在的服务名报错里列出可选项() {
        let err = service_cmd(Some("没这个服务".into()), Some(Action::Status))
            .unwrap_err()
            .to_string();
        assert!(err.contains("funread"), "实际: {err}");
    }
}
