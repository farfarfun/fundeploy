//! 交互式菜单与多级导航。

use anyhow::{bail, Result};
use clap::CommandFactory;

use super::{
    about, ai_cmd, dev_cmd, list_all, skills_cmd, source_cmd, status_all, tool_status_all, Action,
    AiAction, AiHow, Cli, DevAction, DevHow, SkillsAction, SourceAction, ToolAction,
};
use crate::ai;
use crate::dev;
use crate::doctor;
use crate::port_kill;
use crate::selfup;
use crate::service::{self, Service};
use crate::source;
use crate::tool::{self, Tool};
use crate::ui;
use crate::Extra;

/// 无参数时那张菜单。每行的第一个词必须是一个真实的子命令名。
///
/// 和 clap 的 `Command` 是两份定义，天然会漂移——`upgrade` 和 `list` 就这么漏过
/// 一阵子：菜单里没有，`--help` 里有。所以提成常量，由
/// [`super::tests::菜单和命令两边都不许漏`] 双向钉住。
pub(super) const MENU: [&str; 13] = [
    "service    服务（装、起、停、查）",
    "tool       工具（装、升、卸、查）",
    "source     换源（pip、npm、brew、cargo、go）",
    "harmony    鸿蒙手机软件安装",
    "monitor    本机资源面板（CPU、内存、磁盘、GPU）",
    "port-kill  腾端口（查出谁占着，停掉它）",
    "doctor     诊断（GitHub 连不上）",
    "dev        开发工具链（go、nodejs、pnpm、rust、uv、python）",
    "ai         AI 命令行（claude、codex、cursor、antigravity）",
    "skills     技能仓库（从 GitHub 同步）",
    "upgrade    升级 fundeploy 自己",
    "list       列出能管的东西",
    "about      这是什么、谁做的",
];

// 下面这几张表是各域动作菜单的**唯一出处**: 菜单由它生成, 测试也拿它和 clap 的
// 子命令对照。写成「命令名 + 说明」两列而不是两份清单, 就不会出现「菜单里改了、
// 测试里忘了」这种漂移。

/// 换源这一域的动作。
pub(super) const SOURCE_MENU: [(&str, &str); 7] = [
    ("status", "看当前配的是哪个"),
    ("list", "列出可用的源"),
    ("test", "测所有源的延迟"),
    ("use", "自动换到最快的"),
    ("reset", "恢复官方源"),
    ("add", "加一个自定义源"),
    ("rm", "删掉一个自定义源"),
];

/// AI 命令行那一域的动作。
pub(super) const AI_MENU: [(&str, &str); 6] = [
    ("status", "装没装、装在哪儿、哪个版本"),
    ("install", "安装"),
    ("config", "配置 API 地址、密钥和默认模型"),
    ("run", "使用已保存的配置启动"),
    ("upgrade", "升到最新版"),
    ("uninstall", "卸载"),
];

/// 开发工具链那一域的动作。
pub(super) const DEV_MENU: [(&str, &str); 4] = [
    ("status", "装没装、装在哪儿、哪个版本"),
    ("install", "安装"),
    ("upgrade", "升到最新版"),
    ("uninstall", "卸载"),
];

/// 技能仓库那一域的动作。
pub(super) const SKILLS_MENU: [(&str, &str); 5] = [
    ("list", "查远端，列出每个仓库在本机的状态"),
    ("sync", "把缺的装上、已有的更新到最新"),
    ("install", "装一个"),
    ("update", "更新一个"),
    ("rm", "删掉一个"),
];

fn service_menu(all: &[(Box<dyn Service>, Vec<u16>)]) -> Vec<String> {
    let format_ports = |ports: &[u16]| {
        ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let port_labels: Vec<_> = all.iter().map(|(_, ports)| format_ports(ports)).collect();
    let port_width = port_labels.iter().map(String::len).max().unwrap_or(0);
    let mut menu = vec!["status          所有服务的状态总览".to_string()];
    menu.extend(all.iter().zip(port_labels).map(|((s, _), ports)| {
        format!(
            "{}{}  {}",
            ui::pad(s.name(), 16),
            ui::pad(&ports, port_width),
            s.summary()
        )
    }));
    menu
}

fn tool_menu(all: &[Box<dyn Tool>]) -> Vec<String> {
    let mut menu = vec!["status         所有工具的状态".to_string()];
    menu.extend(
        all.iter()
            .map(|t| format!("{}{}", ui::pad(t.name(), 16), t.summary())),
    );
    menu
}

/// 把动作表渲染成菜单行，命令名按显示宽度对齐。
fn action_menu(items: &[(&str, &str)]) -> Vec<String> {
    let w = items.iter().map(|(k, _)| k.len()).max().unwrap_or(0) + 2;
    items
        .iter()
        .map(|(k, d)| format!("{}{d}", ui::pad(k, w)))
        .collect()
}

/// 子页按 Esc 时重新显示当前菜单；当前菜单的 Esc 交给上一级。
fn submenu<T, R>(
    mut pick: impl FnMut() -> Result<T>,
    mut enter: impl FnMut(T) -> Result<R>,
) -> Result<R> {
    loop {
        let picked = pick()?;
        match enter(picked) {
            Err(e)
                if matches!(
                    e.downcast_ref::<inquire::InquireError>(),
                    Some(inquire::InquireError::OperationCanceled)
                ) =>
            {
                continue
            }
            result => return result,
        }
    }
}

fn choose<'a>(prompt: &str, menu: &'a [String]) -> Result<&'a String> {
    ui::select(prompt, menu)?.ok_or_else(|| inquire::InquireError::OperationCanceled.into())
}

/// 同 [`choose`]，但只要选中那行的**第一个词**。
///
/// 菜单行一律是「命令名 + 若干空格 + 一句说明」，而分发只认命令名。取第一个词
/// 这件事原先在九处各写一遍，默认值还各不相同（`"status"` / `"list"` / `"诊断"`
/// / `""`）——那些默认值其实永远取不到（菜单行不可能是空串），却让人每次读到都
/// 要停下来想一下它什么时候生效。这里不留默认值：选不出词就是菜单行写错了，
/// 那是本仓库自己的 bug，报出来比静默走进某个分支强。
fn choose_head(prompt: &str, menu: &[String]) -> Result<String> {
    let picked = choose(prompt, menu)?;
    picked
        .split_whitespace()
        .next()
        .map(ToString::to_string)
        .ok_or_else(|| anyhow::anyhow!("菜单项 {picked:?} 是空的，这是 fundeploy 自己的 bug"))
}

/// 把动作表弹成菜单，返回选中的命令名。
fn pick_action(items: &[(&str, &str)]) -> Result<String> {
    choose_head("要做什么", &action_menu(items))
}

/// 同 [`choose`]，但返回的是选中那行在菜单里的下标。
///
/// 按下标分发的地方（服务和工具的动作菜单把标准动作和 extras 拼成一张表，再用
/// 下标切回去）此前写的是 `position(...).unwrap()`。选中的行一定在表里，那个
/// unwrap 确实打不到，但每次读到都要重新确认一遍这件事。
fn choose_index(prompt: &str, menu: &[String]) -> Result<usize> {
    let picked = choose(prompt, menu)?;
    menu.iter()
        .position(|l| l == picked)
        .ok_or_else(|| anyhow::anyhow!("认不出选中的那一项，这是 fundeploy 自己的 bug"))
}

/// 先问「看全部，还是挑一个」。挑了就返回那个名字。
///
/// `overview` 是「不点名」那条路的说明——每一域都有这条路，而菜单从前要么直接
/// 跳进列表、要么直接执行默认动作，另一半在交互里走不到。
fn pick_name(names: &[String], prompt: &str, overview: &str) -> Result<Option<String>> {
    let mut menu = vec![format!("（全部）  {overview}")];
    menu.extend_from_slice(names);
    let picked = choose(prompt, &menu)?;
    if picked.starts_with("（全部）") {
        return Ok(None);
    }
    Ok(Some(
        picked.split_whitespace().next().unwrap_or("").to_string(),
    ))
}

fn pick_ai_action(name: &str) -> Result<AiAction> {
    // 装法不在交互里问：不给就是 official，要点名装法命令行上 `--method` 更顺手。
    let how = AiHow { method: None };
    let menu: Vec<_> = AI_MENU
        .into_iter()
        .filter(|(action, _)| match *action {
            "config" => name != "all",
            "run" => matches!(name, "cursor" | "antigravity"),
            _ => true,
        })
        .collect();
    Ok(match pick_action(&menu)?.as_str() {
        "config" => AiAction::Config,
        "run" => AiAction::Run { args: Vec::new() },
        "install" => AiAction::Install {
            how,
            args: Vec::new(),
        },
        "upgrade" => AiAction::Upgrade { how },
        "uninstall" => AiAction::Uninstall { how, yes: false },
        _ => AiAction::Status,
    })
}

fn pick_dev_action() -> Result<DevAction> {
    let how = DevHow {
        method: None,
        version: None,
    };
    Ok(match pick_action(&DEV_MENU)?.as_str() {
        "install" => DevAction::Install { how, force: false },
        "upgrade" => DevAction::Upgrade { how },
        "uninstall" => DevAction::Uninstall {
            how: DevHow {
                method: None,
                version: None,
            },
            yes: false,
        },
        _ => DevAction::Status,
    })
}

fn pick_skills_action() -> Result<SkillsAction> {
    submenu(
        || pick_action(&SKILLS_MENU),
        |head| {
            // 这三个都要点名仓库，选中之后才问。
            let name = match head.as_str() {
                "install" | "update" | "rm" => {
                    let n = ui::input("仓库名", "")?;
                    if n.is_empty() {
                        bail!("没给仓库名。");
                    }
                    Some(n)
                }
                _ => None,
            };
            Ok(match head.as_str() {
                "sync" => SkillsAction::Sync,
                "install" => SkillsAction::Install {
                    name: name.unwrap(),
                },
                "update" => SkillsAction::Update {
                    name: name.unwrap(),
                },
                "rm" => SkillsAction::Rm {
                    name,
                    all: false,
                    yes: false,
                },
                _ => SkillsAction::List,
            })
        },
    )
}

/// GitHub 诊断那一域。`--fix` / `--undo` 以前在交互里走不到。
fn pick_doctor_action() -> Result<()> {
    let menu = [
        "诊断  只看，不改任何配置".to_string(),
        "修    按诊断结果自己挑一条改法".to_string(),
        "撤销  把之前改过的配置还回去".to_string(),
    ];
    match choose_head("要做什么", &menu)?.as_str() {
        "修" => doctor::github::fix(doctor::github::Fix::Auto),
        "撤销" => doctor::github::undo(),
        _ => doctor::github::diagnose(),
    }
}

/// 自升级。默认只看不动手——菜单是随手点开的，真替换自己该是明确的决定。
fn pick_upgrade_action() -> Result<()> {
    let menu = [
        "check    只看有没有新版，不动手".to_string(),
        "upgrade  升上去".to_string(),
    ];
    let check = !choose("要做什么", &menu)?.starts_with("upgrade");
    selfup::run(None, check)
}

pub(super) fn pick_source_action() -> Result<SourceAction> {
    submenu(
        || pick_action(&SOURCE_MENU),
        |action| {
            Ok(match action.as_str() {
                "list" => SourceAction::List,
                "test" => SourceAction::Test,
                "use" => SourceAction::Use { mirror: None },
                "reset" => SourceAction::Reset,
                // 这两个要带值，选中之后才问。
                "add" => {
                    let name = ui::input("源的名字", "")?;
                    let url = ui::input("地址", "")?;
                    if name.is_empty() || url.is_empty() {
                        bail!("名字和地址都得给。");
                    }
                    // 备注是可选的，交互里不问——真要写，命令行上 `--label` 更方便。
                    SourceAction::Add {
                        name,
                        url,
                        label: None,
                    }
                }
                "rm" => {
                    let name = ui::input("要删哪个（自定义源的名字）", "")?;
                    if name.is_empty() {
                        bail!("没给名字。");
                    }
                    SourceAction::Rm { name }
                }
                _ => SourceAction::Status,
            })
        },
    )
}

/// 不带任何参数时。
///
/// 无人值守下必须打 help 然后正常退出，不能停在菜单上等输入——这条路径会被装机
/// 脚本和 CI 走到，卡住的表现是「安装脚本挂死」，比报错难查得多。
pub(super) fn no_args() -> Result<()> {
    if !ui::interactive() {
        Cli::command().print_help()?;
        println!();
        return Ok(());
    }
    ui::menu_banner();
    ui::blank();
    let domains: Vec<String> = MENU.iter().map(|s| s.to_string()).collect();
    // 逐个列全、不留 `_ =>` 兜底: 兜底会把「菜单加了项却忘了加分支」变成「选了
    // upgrade 却跳出工具列表」, 不报错也查不出来。
    submenu(
        || choose_head("主菜单", &domains),
        |domain| run_domain(&domain),
    )
}

fn run_domain(domain: &str) -> Result<()> {
    match domain {
        "harmony" => {
            let source = match pick_action(&[("funclash", "安装最新版"), ("hap", "自定义安装包")])?
                .as_str()
            {
                "funclash" => "funclash".to_owned(),
                _ => ui::input("HAP 下载地址或本地路径", "")?,
            };
            crate::harmony::install(source.trim())
        }
        "monitor" => crate::monitor::Options::default().run(),
        "service" => {
            let all = service::registry::all_with_ports();
            let menu = service_menu(&all);
            submenu(
                || choose_index("服务 · 选择服务", &menu),
                |idx| {
                    if idx == 0 {
                        status_all();
                        Ok(())
                    } else {
                        let (svc, _) = &all[idx - 1];
                        pick_and_run(svc.as_ref())
                    }
                },
            )
        }
        "tool" => {
            let all = tool::registry::all();
            let menu = tool_menu(&all);
            submenu(
                || choose_index("工具 · 选择工具", &menu),
                |idx| {
                    if idx == 0 {
                        tool_status_all();
                        Ok(())
                    } else {
                        let t = &all[idx - 1];
                        pick_and_run_tool(t.as_ref())
                    }
                },
            )
        }
        "source" => {
            let names: Vec<_> = source::registry::all()
                .iter()
                .map(|s| format!("{}{}", ui::pad(s.name(), 14), s.summary()))
                .collect();
            submenu(
                || pick_name(&names, "给哪个换源", "所有源的状态"),
                |name| {
                    let Some(name) = name else {
                        return source_cmd(None, None);
                    };
                    source_cmd(Some(name), Some(pick_source_action()?))
                },
            )
        }
        "port-kill" => {
            // `--list` 那条路（只看谁占着、不动手）以前在交互里走不到。
            let menu = [
                "kill  查出谁占着，停掉它".to_string(),
                "list  只看谁占着，不动手".to_string(),
            ];
            submenu(
                || choose("要做什么", &menu),
                |how| {
                    let line = ui::input("端口号（多个用空格隔开）", "")?;
                    let ports = port_kill::parse_ports(&line)?;
                    if how.starts_with("list") {
                        port_kill::list(&ports)
                    } else {
                        port_kill::kill(&ports, false)
                    }
                },
            )
        }
        "doctor" => pick_doctor_action(),
        "dev" => {
            let mut names = dev::registry::names();
            names.push("python".into());
            submenu(
                || pick_name(&names, "哪个工具链", "全部的状态"),
                |name| match name {
                    None => dev_cmd(None, None),
                    Some(n) => {
                        let action = pick_dev_action()?;
                        dev_cmd(Some(n), Some(action))
                    }
                },
            )
        }
        "ai" => {
            // `all` 是 ai_cmd 认的特殊名字，一次对所有 AI 命令行执行。
            let mut names = vec!["all  批量安装、升级或卸载".to_string()];
            names.extend(ai::registry::names());
            submenu(
                || pick_name(&names, "哪个 AI 命令行", "只看全部状态"),
                |name| match name {
                    None => ai::list(),
                    Some(n) => {
                        let action = pick_ai_action(&n)?;
                        ai_cmd(Some(n), Some(action))
                    }
                },
            )
        }
        "skills" => {
            let action = pick_skills_action()?;
            skills_cmd(Some(action))
        }
        "upgrade" => pick_upgrade_action(),
        "list" => {
            list_all();
            Ok(())
        }
        "about" => {
            about();
            Ok(())
        }
        other => bail!("菜单项 {other} 没有对应的处理分支，这是 fundeploy 自己的 bug"),
    }
}

/// 没给动作时的提示。额外动作不在 `--help` 里（clap 不认识它们），不在这儿说
/// 就等于没有。
fn no_action_hint(who: &str, domain: &str, extras: &[Extra]) -> String {
    let mut msg = format!(
        "要做什么？例如 `fundeploy {domain} {who} status`（看全部动作: `fundeploy {domain} {who} --help`）"
    );
    if !extras.is_empty() {
        let names: Vec<&str> = extras.iter().map(|e| e.name).collect();
        msg.push_str(&format!("\n{who} 还支持: {}", names.join("、")));
    }
    msg
}

/// 额外动作跟标准动作并列进菜单：对使用者来说它们同样是「这东西能做的事」。
fn action_labels(standard: Vec<String>, extras: &[Extra]) -> Vec<String> {
    let mut labels = standard;
    let width = extras
        .iter()
        .map(|e| ui::cols(e.name) + 2)
        .max()
        .unwrap_or(9)
        .max(9);
    labels.extend(
        extras
            .iter()
            .map(|e| format!("{}{}", ui::pad(e.name, width), e.about)),
    );
    labels
}

pub(super) fn pick_and_run(svc: &dyn Service) -> Result<()> {
    if svc.name() == "frp" {
        return submenu(service::frp::choose_role, |role| {
            pick_and_run(role.as_ref())
        });
    }
    if !ui::interactive() {
        bail!(no_action_hint(svc.name(), "service", svc.extras()));
    }

    let mut actions = Action::menu();
    if !service::systemd::supported(svc.name()) {
        actions.retain(|a| !matches!(a, Action::Enable(_) | Action::Disable(_)));
    }
    let extras = svc.extras();
    let labels = action_labels(actions.iter().map(Action::label).collect(), extras);

    submenu(
        || choose_index(&format!("服务 › {}", svc.name()), &labels),
        |idx| {
            // 配置动作可能刚改过监听地址和端口。
            let refreshed = service::registry::find(svc.name());
            let svc = refreshed.as_deref().unwrap_or(svc);
            match actions.get(idx) {
                Some(Action::Enable(_)) => {
                    let choices = [
                        "用户级 systemd（当前账号开启 linger）".to_string(),
                        "系统级 systemd（用当前账号运行，管理需要 root 或 sudo）".to_string(),
                    ];
                    let scope = match choose_index("开机自启方式", &choices)? {
                        0 => service::AutostartScope::User,
                        _ => service::AutostartScope::System,
                    };
                    svc.autostart_in(true, false, Some(scope))
                }
                // 带必填参数的动作，菜单里只占了个位，这会儿才问。
                Some(a) if a.needs_input() => {
                    let version = ui::input("回退到哪个版本（例如 1.1.109）", "")?;
                    if version.is_empty() {
                        bail!("没给版本号。");
                    }
                    Action::Rollback { version }.apply(svc)
                }
                Some(a) => a.apply(svc),
                // 越过标准动作的下标落在 extras 上，顺序跟上面拼 labels 时一致。
                None => svc.extra(extras[idx - actions.len()].name, &[]),
            }
        },
    )
}

pub(super) fn pick_and_run_tool(t: &dyn Tool) -> Result<()> {
    if !ui::interactive() {
        bail!(no_action_hint(t.name(), "tool", t.extras()));
    }

    let actions = ToolAction::menu();
    let labels = action_labels(actions.iter().map(ToolAction::label).collect(), t.extras());

    submenu(
        || choose_index(&format!("工具 › {}", t.name()), &labels),
        |idx| match actions.get(idx) {
            Some(a) => a.apply(t),
            None => t.extra(t.extras()[idx - actions.len()].name, &[]),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 子页取消回父菜单_当前页取消继续向上返回() {
        let mut picks = 0;
        let result = submenu(
            || {
                picks += 1;
                if picks == 1 {
                    Ok(())
                } else {
                    Err(inquire::InquireError::OperationCanceled.into())
                }
            },
            |()| -> Result<()> { Err(inquire::InquireError::OperationCanceled.into()) },
        );
        assert_eq!(picks, 2);
        assert!(result.unwrap_err().is::<inquire::InquireError>());
    }

    #[test]
    fn 服务菜单先列状态再列全部服务() {
        let all = service::registry::all_with_ports();
        let menu = service_menu(&all);
        assert!(menu[0].starts_with("status"));
        assert_eq!(menu.len(), all.len() + 1);
        let minimums: Vec<u16> = all
            .iter()
            .map(|(_, ports)| ports.first().copied().unwrap_or(u16::MAX))
            .collect();
        assert!(minimums.windows(2).all(|pair| pair[0] <= pair[1]));
        for (line, (svc, ports)) in menu.iter().skip(1).zip(all.iter()) {
            assert!(line.starts_with(svc.name()));
            let mut expected = svc.ports();
            expected.sort_unstable();
            assert_eq!(ports, &expected);
            let ports = ports
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(" ");
            assert!(line.contains(&ports), "菜单搜不到端口 {ports}: {line}");
            assert!(line.find(&ports).unwrap() < line.find(svc.summary()).unwrap());
        }
    }

    #[test]
    fn 工具菜单先列状态再列全部工具() {
        let all = tool::registry::all();
        let menu = tool_menu(&all);
        assert!(menu[0].starts_with("status"));
        assert_eq!(menu.len(), all.len() + 1);
        for (line, tool) in menu.iter().skip(1).zip(all.iter()) {
            assert!(line.starts_with(tool.name()));
            assert!(line.contains(tool.summary()));
        }
    }

    #[test]
    fn 没给动作时的提示里带上额外动作() {
        let extras = tool::registry::find("open-pencil").unwrap().extras();
        let msg = no_action_hint("open-pencil", "tool", extras);
        assert!(msg.contains("mcp-config"), "实际: {msg}");
        assert!(msg.contains("fundeploy tool open-pencil"), "实际: {msg}");
    }

    #[test]
    fn 无人值守下不带参数打_help_而不是卡住() {
        // 装机脚本和 CI 会走到这条路径，卡在菜单上的表现是「安装挂死」。
        let _g = crate::common::env::test_env::EnvGuard::set(&[("NONINTERACTIVE", Some("1"))]);
        no_args().unwrap();
    }
}
