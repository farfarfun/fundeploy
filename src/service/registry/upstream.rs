//! 上游自带守护那一族（PyPI / npm 包）的服务声明。
//!
//! 绝大多数服务只需要一份 [`ServiceSpec`] 声明，生命周期全由 [`Upstream`] 的默认实现
//! 提供；只有真有个性的服务（见 [`FunreadWeb`]）才需要自己的类型去覆盖钩子。

use anyhow::Result;
use std::path::PathBuf;

use crate::args;
use crate::common::env::{home, opt as env_opt, port as env_port, str_or as env_str};
use crate::service::config;
use crate::service::spec::{Arg, CliShape, Component, Pkg, ServiceSpec};
use crate::service::upstream::Upstream;
use crate::ui;

// ---------------------------------------------------------------- farfarfun-web

pub(super) fn farfarfun_web() -> ServiceSpec {
    let saved = crate::service::settings::Settings::load("farfarfun-web");
    let frontend = Component::new(
        "frontend",
        "官网 farfarfun-web",
        Pkg::Npm {
            name: env_str("FARFARFUN_WEB_FRONTEND_PACKAGE", "@farfarfun/farfarfun-web"),
            cli: "farfarfun-web".into(),
            registry_scope: Some("@farfarfun".into()),
        },
        &saved.text("FARFARFUN_WEB_FRONTEND_HOST", "127.0.0.1"),
        saved.port("FARFARFUN_WEB_FRONTEND_PORT", 8800),
    )
    .version(env_opt("FARFARFUN_WEB_FRONTEND_VERSION"))
    .cli_shape(server_subcommand_shape(vec![]));

    ServiceSpec::new("farfarfun-web", "farfarfun 组织官网", vec![frontend]).entry("frontend")
}

// ---------------------------------------------------------------- funfluid-web

pub(super) fn funfluid_web() -> ServiceSpec {
    let saved = crate::service::settings::Settings::load("funfluid");
    // 后端的子命令带一个 service 位置参数（gunicorn / celery / …），这里只管
    // gunicorn 那一个。
    let service = saved.text("FUNFLUID_WEB_BACKEND_SERVICE", "gunicorn");

    let backend = Component::new(
        "backend",
        "后端 funfluid-api",
        Pkg::pip(
            &env_str("FUNFLUID_WEB_BACKEND_PACKAGE", "funfluid-api"),
            "funfluid-api",
        ),
        &env_str("FUNFLUID_WEB_BACKEND_HOST", "127.0.0.1"),
        env_port("FUNFLUID_WEB_BACKEND_PORT", 18806),
    )
    .version(env_opt("FUNFLUID_WEB_BACKEND_VERSION"))
    .cli_shape(
        CliShape::new()
            .start(args!["start", service.clone(), "-d"])
            .run(args!["run", service.clone()])
            // 停的目标必须是 all。funfluid-api 自己守着一个 watch 循环，只有
            // 目标为 all 时才会把那个循环一起停掉；否则循环会在半分钟后把服务
            // 重新拉起来，表现为「停了又活」。
            .stop(args!["stop", "all"])
            .status(args!["status", service.clone()]),
    );

    let frontend = Component::new(
        "frontend",
        "前端 funfluid-web",
        Pkg::npm(
            &env_str("FUNFLUID_WEB_FRONTEND_PACKAGE", "@farfarfun/funfluid-web"),
            "funfluid-web",
        ),
        &saved.text("FUNFLUID_WEB_FRONTEND_HOST", "127.0.0.1"),
        saved.port("FUNFLUID_WEB_FRONTEND_PORT", 8806),
    )
    .version(env_opt("FUNFLUID_WEB_FRONTEND_VERSION"))
    .cli_shape(
        CliShape::new()
            .start(args![
                "start",
                "--port",
                Arg::Port,
                "--host",
                Arg::Host,
                "-d"
            ])
            .run(args!["run", "--port", Arg::Port, "--host", Arg::Host])
            .stop(args!["stop"])
            .status(args!["status"]),
    );

    ServiceSpec::new("funfluid", "funfluid 前后端", vec![backend, frontend]).entry("frontend")
}

// ---------------------------------------------------------------- funlesson-web

pub(super) fn funlesson_web() -> ServiceSpec {
    let saved = crate::service::settings::Settings::load("funlesson");
    let backend = Component::new(
        "backend",
        "后端 funlesson-api",
        Pkg::pip(
            &env_str("FUNLESSON_WEB_BACKEND_PACKAGE", "funlesson-api"),
            "funlesson-api",
        ),
        &saved.text("FUNLESSON_WEB_BACKEND_HOST", "127.0.0.1"),
        saved.port("FUNLESSON_WEB_BACKEND_PORT", 18814),
    )
    .version(env_opt("FUNLESSON_WEB_BACKEND_VERSION"))
    .cli_shape(server_subcommand_shape(vec![]));

    let frontend = Component::new(
        "frontend",
        "前端 funlesson-web",
        Pkg::npm(
            &env_str("FUNLESSON_WEB_FRONTEND_PACKAGE", "funlesson-web"),
            "funlesson-web",
        ),
        &saved.text("FUNLESSON_WEB_FRONTEND_HOST", "127.0.0.1"),
        // 8812 让给 funmill——那边是上游写死的，这边只是本项目自己定的默认值。
        // 8813 也被 funmill 的编排后端占着，所以跳到 8814。
        saved.port("FUNLESSON_WEB_FRONTEND_PORT", 8814),
    )
    .version(env_opt("FUNLESSON_WEB_FRONTEND_VERSION"))
    .cli_shape(server_subcommand_shape(args![
        "--backend",
        Arg::SiblingUrl("backend".into())
    ]));

    ServiceSpec::new("funlesson", "funlesson 前后端", vec![backend, frontend]).entry("frontend")
}

// ---------------------------------------------------------------- courseware

pub(super) fn courseware() -> ServiceSpec {
    let saved = crate::service::settings::Settings::load("courseware");
    // API 的 server 命令同时管理同步 Worker；Worker 没有单独的网络端口。
    let backend = Component::new(
        "backend",
        "后端 courseware-api（含 Worker）",
        Pkg::pip(
            &env_str("COURSEWARE_BACKEND_PACKAGE", "courseware-api"),
            "courseware-api",
        ),
        &saved.text("COURSEWARE_BACKEND_HOST", "127.0.0.1"),
        saved.port("COURSEWARE_BACKEND_PORT", 8008),
    )
    .version(env_opt("COURSEWARE_BACKEND_VERSION"))
    .cli_shape(server_subcommand_shape(vec![]));
    let frontend = Component::new(
        "frontend",
        "前端 courseware-web",
        Pkg::npm(
            &env_str("COURSEWARE_FRONTEND_PACKAGE", "@farfarfun/courseware-web"),
            "courseware-web",
        ),
        &saved.text("COURSEWARE_FRONTEND_HOST", "127.0.0.1"),
        saved.port("COURSEWARE_FRONTEND_PORT", 8817),
    )
    .version(env_opt("COURSEWARE_FRONTEND_VERSION"))
    .cli_shape(server_subcommand_shape(args![
        "--backend",
        Arg::SiblingUrl("backend".into())
    ]));
    ServiceSpec::new("courseware", "交互课程平台", vec![backend, frontend])
        .entry("frontend")
        .note("首次安装请先执行 fundeploy service courseware config，再运行 courseware-api init 并创建管理员。前端默认 8817；已有 8814/frpc 入口用 COURSEWARE_FRONTEND_PORT=8814 保持不变，并同步 CW_PUBLIC_ORIGIN。")
}

// ---------------------------------------------------------------- fungame-web

pub(super) fn fungame_web() -> ServiceSpec {
    let saved = crate::service::settings::Settings::load("fungame");
    let backend = Component::new(
        "backend",
        "后端 fungame-api",
        Pkg::pip(
            &env_str("FUNGAME_WEB_BACKEND_PACKAGE", "fungame-api"),
            "fungame-api",
        ),
        &saved.text("FUNGAME_WEB_BACKEND_HOST", "127.0.0.1"),
        saved.port("FUNGAME_WEB_BACKEND_PORT", 8809),
    )
    .version(env_opt("FUNGAME_WEB_BACKEND_VERSION"))
    .cli_shape(server_subcommand_shape(vec![]));

    // B 端和 C 端都是独立的前端进程，各自连同一个后端。
    let upstream = args![
        "--api-upstream-host",
        Arg::SiblingHost("backend".into()),
        "--api-upstream-port",
        Arg::SiblingPort("backend".into())
    ];

    let admin = Component::new(
        "admin",
        "管理端 fungame-admin",
        Pkg::npm(
            &env_str("FUNGAME_WEB_ADMIN_PACKAGE", "@farfarfun/fungame-admin"),
            "fungame-admin",
        ),
        &saved.text("FUNGAME_WEB_ADMIN_HOST", "127.0.0.1"),
        saved.port("FUNGAME_WEB_ADMIN_PORT", 8807),
    )
    .version(env_opt("FUNGAME_WEB_ADMIN_VERSION"))
    .cli_shape(server_subcommand_shape(upstream.clone()));

    let client = Component::new(
        "client",
        "用户端 fungame-web",
        Pkg::npm(
            &env_str("FUNGAME_WEB_CLIENT_PACKAGE", "@farfarfun/fungame-web"),
            "fungame-web",
        ),
        &saved.text("FUNGAME_WEB_CLIENT_HOST", "127.0.0.1"),
        saved.port("FUNGAME_WEB_CLIENT_PORT", 8808),
    )
    .version(env_opt("FUNGAME_WEB_CLIENT_VERSION"))
    .cli_shape(server_subcommand_shape(upstream));

    ServiceSpec::new(
        "fungame",
        "fungame 后端 + 管理端 + 用户端",
        vec![backend, admin, client],
    )
    .entry("client")
    .note("管理端在上面那个 admin 的地址上，和用户端是两个进程。")
}

// ---------------------------------------------------------------- funflix-web

pub(super) fn funflix_web() -> ServiceSpec {
    let saved = crate::service::settings::Settings::load("funflix");
    let backend_cfg = saved.opt("FUNFLIX_WEB_BACKEND_CONFIG");
    let frontend_cfg = saved.opt("FUNFLIX_WEB_FRONTEND_CONFIG");

    let mut backend_start = args!["--host", Arg::Host, "--port", Arg::Port];
    if let Some(c) = &backend_cfg {
        backend_start.extend(args!["--config", c.clone()]);
    }
    let mut frontend_start = args![
        "--host",
        Arg::Host,
        "--port",
        Arg::Port,
        "--backend",
        Arg::SiblingUrl("backend".into())
    ];
    if let Some(c) = &frontend_cfg {
        frontend_start.extend(args!["--config", c.clone()]);
    }

    let backend = Component::new(
        "backend",
        "后端 funflix-api",
        Pkg::pip(
            &env_str("FUNFLIX_WEB_BACKEND_PACKAGE", "funflix-api"),
            "funflix-api",
        ),
        &saved.text("FUNFLIX_WEB_BACKEND_HOST", "127.0.0.1"),
        saved.port("FUNFLIX_WEB_BACKEND_PORT", 18810),
    )
    .version(env_opt("FUNFLIX_WEB_BACKEND_VERSION"))
    .cli_shape(server_shape_with(backend_start, vec![], vec![]));

    let frontend = Component::new(
        "frontend",
        "前端 funflix-web",
        Pkg::npm(
            &env_str("FUNFLIX_WEB_FRONTEND_PACKAGE", "@farfarfun/funflix-web"),
            "funflix-web",
        ),
        &saved.text("FUNFLIX_WEB_FRONTEND_HOST", "127.0.0.1"),
        saved.port("FUNFLIX_WEB_FRONTEND_PORT", 8810),
    )
    .version(env_opt("FUNFLIX_WEB_FRONTEND_VERSION"))
    .cli_shape(server_shape_with(frontend_start, vec![], vec![]));

    ServiceSpec::new("funflix", "funflix 前后端", vec![backend, frontend]).entry("frontend")
}

// ---------------------------------------------------------------- funread-web

pub fn funread_web() -> FunreadWeb {
    let backend_cfg = env_opt("FUNREAD_WEB_BACKEND_CONFIG").map(PathBuf::from);
    let frontend_cfg = env_opt("FUNREAD_WEB_FRONTEND_CONFIG").map(PathBuf::from);

    let backend_port = env_port("FUNREAD_WEB_BACKEND_PORT", 18811);
    let frontend_port = env_port("FUNREAD_WEB_FRONTEND_PORT", 8811);

    let mut backend_start = args!["--host", Arg::Host, "--port", Arg::Port];
    // stop/status 不接受 --host（上游只给了 --config 和 --port）：--config 用来定位
    // PID 文件，--port 是 PID 文件丢了之后的兜底，两个都要传。
    let mut backend_addr = args!["--port", Arg::Port];
    if let Some(c) = &backend_cfg {
        let c = c.to_string_lossy().into_owned();
        backend_start.extend(args!["--config", c.clone()]);
        backend_addr.extend(args!["--config", c]);
    }

    let mut frontend_start = args![
        "--host",
        Arg::Host,
        "--port",
        Arg::Port,
        "--backend",
        Arg::SiblingUrl("backend".into())
    ];
    let mut frontend_addr = args!["--port", Arg::Port];
    if let Some(c) = &frontend_cfg {
        let c = c.to_string_lossy().into_owned();
        frontend_start.extend(args!["--config", c.clone()]);
        frontend_addr.extend(args!["--config", c]);
    }

    let backend = Component::new(
        "backend",
        "后端 funread-api",
        Pkg::pip(
            &env_str("FUNREAD_WEB_BACKEND_PACKAGE", "funread-api"),
            "funread-api",
        ),
        &env_str("FUNREAD_WEB_BACKEND_HOST", "127.0.0.1"),
        backend_port,
    )
    .version(env_opt("FUNREAD_WEB_BACKEND_VERSION"))
    .cli_shape(server_shape_with(
        backend_start,
        backend_addr.clone(),
        backend_addr,
    ));

    let frontend = Component::new(
        "frontend",
        "前端 funread-web",
        Pkg::npm(
            &env_str("FUNREAD_WEB_FRONTEND_PACKAGE", "@farfarfun/funread-web"),
            "funread-web",
        ),
        &env_str("FUNREAD_WEB_FRONTEND_HOST", "127.0.0.1"),
        frontend_port,
    )
    .version(env_opt("FUNREAD_WEB_FRONTEND_VERSION"))
    .cli_shape(server_shape_with(
        frontend_start,
        frontend_addr.clone(),
        frontend_addr,
    ));

    let spec = ServiceSpec::new("funread", "funread 前后端", vec![backend, frontend])
        .entry_at("frontend", "/web")
        .note("管理端在 /admin。")
        .note("还没有账号就先: funread-api accounts create-admin <用户名>");

    FunreadWeb {
        spec,
        backend_cfg,
        frontend_cfg,
    }
}

/// funread 要在启动前把配置文件准备好，所以有自己的类型。
pub struct FunreadWeb {
    pub(super) spec: ServiceSpec,
    backend_cfg: Option<PathBuf>,
    frontend_cfg: Option<PathBuf>,
}

impl FunreadWeb {
    fn shared_config_path(&self) -> PathBuf {
        home().join(".farfarfun/funread/config.toml")
    }

    /// 前后端共用的那份根配置。
    ///
    /// funread 1.1.116 起，库地址和管理口令只从这个文件读，没有环境变量可走。
    /// 生成的是一份**整体注释掉的模板**：这台机器该连哪个库不是安装脚本能替人
    /// 决定的事，写一个默认值进去只会让人在连错库之后才发现。
    fn ensure_shared_config(&self) -> Result<()> {
        let path = self.shared_config_path();
        let body = r#"# funread 的共享根配置，由 fundeploy 首次安装时生成。
# 前后端与核心库管线都读这一份；各服务目录下的 config.toml 优先级更高。
# 解析顺序：命令行参数 > 服务自己的 config.toml > 本文件 > funsecret > 兜底。
#
# 下面整份是注释，等于「这台机器没有特殊配置」。要用的话去掉对应的 # 即可。

# [database]
# 不填就按 funsecret 的 funread/cache/source/db_url > 本地 SQLite 解析。
# url = "postgresql+psycopg2://user:password@host/dbname"

# [auth]
# password        管理端（/admin）口令。不填＝管理端无鉴权全开。
# session_secret  会话签名密钥。不填会在 api 的配置目录下自动生成一个。
# reader_public   只读的阅读端 GET 是否免鉴权，默认 false。
# register_open   注册入口开不开，默认 true（闸门是邀请码）。
# password = "..."
# reader_public = false
# register_open = true
"#;
        match config::write_if_absent(&path, body) {
            Ok(true) => ui::step(format!(
                "已生成共享配置: {}（库地址和口令写这里）",
                path.display()
            )),
            Ok(false) => {}
            // 写不出来不该挡住启动：库地址也可能是从 funsecret 来的。
            Err(e) => ui::warn(format!("{e}（库地址和口令要写在这里）")),
        }
        Ok(())
    }

    /// 单个组件自己的 config.toml。
    ///
    /// 上游的 `server start` 要求这个文件存在，缺了只报一行 config file not found，
    /// 内容本身可以是空壳。
    fn ensure_component_config(&self, key: &str, explicit: &Option<PathBuf>, fallback: &str) {
        // 操作者点名了配置文件，就由他自己负责，不去生成。
        if explicit.is_some() {
            return;
        }
        let Some(c) = self.spec.component(key) else {
            return;
        };

        let dir = config::cli_config_dir(c.pkg.cli(), &home().join(fallback));
        let path = dir.join("config.toml");
        let shared = self.shared_config_path();
        let body = format!(
            "# 由 fundeploy 生成（{label}）。funread 的 server start 要求这个文件存在，\n\
             # 缺了只会报一行 config file not found —— 内容本身可以是空壳。\n\
             # host/port 以 fundeploy 的 FUNREAD_WEB_* 环境变量为准：start 时会用显式\n\
             # --host/--port 盖掉这里的值，改监听地址请改环境变量，不是改这个文件。\n\
             #\n\
             # 这份只放本服务自己的设置。库地址、口令那些两端共用的，写在上一层的\n\
             # {shared} 里（本文件优先级更高，这里写了就盖掉它）。\n\
             [server]\n\
             host = \"{host}\"\n\
             port = {port}\n",
            label = c.label,
            shared = shared.display(),
            host = c.host,
            port = c.port,
        );

        match config::write_if_absent(&path, &body) {
            Ok(true) => ui::step(format!("已生成 {} 的配置: {}", c.label, path.display())),
            Ok(false) => {}
            Err(e) => ui::warn(format!(
                "{e}，{} 的 server start 可能仍会报 config file not found",
                c.label
            )),
        }
    }
}

impl Upstream for FunreadWeb {
    fn spec(&self) -> &ServiceSpec {
        &self.spec
    }

    fn ensure_config(&self) -> Result<()> {
        self.ensure_shared_config()?;
        self.ensure_component_config("backend", &self.backend_cfg, ".farfarfun/funread/api");
        self.ensure_component_config("frontend", &self.frontend_cfg, ".farfarfun/funread/web");
        Ok(())
    }

    fn post_install(&self) -> Result<()> {
        // 装完就把根配置放好，让人能在启动前先去填库地址。
        self.ensure_shared_config()
    }
}

// ---------------------------------------------------------------- 形态模板

/// 动作挂在 `server` 子组下、start/run 接受 `--host/--port` 的形态。
/// `extra` 是追加在 start/run 后面的参数（比如 `--backend <url>`）。
fn server_subcommand_shape(extra: Vec<Arg>) -> CliShape {
    let mut addr = args!["--host", Arg::Host, "--port", Arg::Port];
    addr.extend(extra);
    server_shape_with(addr, vec![], vec![])
}

/// 同上，但 start/run、stop、status 的参数各自给定。
fn server_shape_with(start: Vec<Arg>, stop: Vec<Arg>, status: Vec<Arg>) -> CliShape {
    let mut start_args = args!["server", "start"];
    start_args.extend(start.clone());
    let mut run_args = args!["server", "run"];
    run_args.extend(start);
    let mut stop_args = args!["server", "stop"];
    stop_args.extend(stop);
    let mut status_args = args!["server", "status"];
    status_args.extend(status);

    CliShape::new()
        .start(start_args)
        .run(run_args)
        .stop(stop_args)
        .status(status_args)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 这个模块的测试要排队跑。
    ///
    /// 声明是从环境变量算出来的，而环境变量是进程级的：cargo test 默认多线程，
    /// 一个测试 `set_var` 的那一瞬间，另一个测试读到的就是它。表现是偶发失败，
    /// 重跑又好了——最难查的那种。
    fn 排队() -> std::sync::MutexGuard<'static, ()> {
        crate::common::env::test_env::EnvGuard::lock()
    }

    fn argv(spec: &ServiceSpec, key: &str, pick: fn(&CliShape) -> &Vec<Arg>) -> Vec<String> {
        let c = spec.component(key).unwrap();
        let mut v = c.render(pick(&c.cli), &spec.components).unwrap();
        v.insert(0, c.pkg.cli().to_string());
        v
    }

    #[test]
    fn farfarfun_官网使用单个_npm_组件和_server_子命令() {
        let _排队 = 排队();
        let spec = farfarfun_web();
        assert!(super::super::find("farfarfun-web").is_some());
        assert_eq!(spec.components.len(), 1);
        let frontend = spec.component("frontend").unwrap();
        assert!(
            matches!(&frontend.pkg, Pkg::Npm { name, cli, registry_scope }
            if name == "@farfarfun/farfarfun-web" && cli == "farfarfun-web"
                && registry_scope.as_deref() == Some("@farfarfun"))
        );
        assert_eq!(spec.entry_url().as_deref(), Some("http://127.0.0.1:8800"));
        for (action, template) in [("start", &frontend.cli.start), ("run", &frontend.cli.run)] {
            assert_eq!(
                frontend.render(template, &spec.components).unwrap(),
                ["server", action, "--host", "127.0.0.1", "--port", "8800"]
            );
        }
        assert_eq!(
            argv(&spec, "frontend", |c| &c.stop),
            ["farfarfun-web", "server", "stop"]
        );
        assert_eq!(
            argv(&spec, "frontend", |c| &c.status),
            ["farfarfun-web", "server", "status"]
        );
    }

    #[test]
    fn funfluid_后端停的是_all() {
        let _排队 = 排队();
        // 不带 all 的话，funfluid-api 自己那个 watch 循环不会停，半分钟后会把
        // 服务重新拉起来——表现为「停了又活」，而 stop 报的是成功。
        let spec = funfluid_web();
        assert_eq!(
            argv(&spec, "backend", |c| &c.stop),
            ["funfluid-api", "stop", "all"]
        );
    }

    #[test]
    fn funfluid_后端带_service_位置参数而不是地址参数() {
        let _排队 = 排队();
        let spec = funfluid_web();
        let start = argv(&spec, "backend", |c| &c.start);
        assert_eq!(start, ["funfluid-api", "start", "gunicorn", "-d"]);
        assert!(!start.iter().any(|a| a == "--port"), "上游不接受 --port");
    }

    #[test]
    fn funfluid_前端带守护参数() {
        let _排队 = 排队();
        let spec = funfluid_web();
        assert_eq!(
            argv(&spec, "frontend", |c| &c.start),
            [
                "funfluid-web",
                "start",
                "--port",
                "8806",
                "--host",
                "127.0.0.1",
                "-d"
            ]
        );
        // 前台形态不能带 -d，否则 run 会立刻返回、把后端留成孤儿。
        assert!(!argv(&spec, "frontend", |c| &c.run)
            .iter()
            .any(|a| a == "-d"));
    }

    #[test]
    fn funlesson_前端连得上后端() {
        let _排队 = 排队();
        let spec = funlesson_web();
        assert_eq!(
            argv(&spec, "frontend", |c| &c.start),
            [
                "funlesson-web",
                "server",
                "start",
                "--host",
                "127.0.0.1",
                "--port",
                "8814",
                "--backend",
                "http://127.0.0.1:18814"
            ]
        );
    }

    #[test]
    fn courseware_前端代理到_api_且_api_拥有_worker() {
        let _排队 = 排队();
        let spec = courseware();
        assert_eq!(spec.components.len(), 2);
        assert_eq!(
            argv(&spec, "backend", |c| &c.start),
            [
                "courseware-api",
                "server",
                "start",
                "--host",
                "127.0.0.1",
                "--port",
                "8008"
            ]
        );
        assert_eq!(
            argv(&spec, "frontend", |c| &c.start),
            [
                "courseware-web",
                "server",
                "start",
                "--host",
                "127.0.0.1",
                "--port",
                "8817",
                "--backend",
                "http://127.0.0.1:8008"
            ]
        );
        assert_eq!(
            argv(&spec, "backend", |c| &c.stop),
            ["courseware-api", "server", "stop"]
        );
        assert_eq!(
            spec.component("frontend").unwrap().pkg.name(),
            "@farfarfun/courseware-web"
        );
        std::env::set_var("COURSEWARE_BACKEND_PORT", "28008");
        let overridden = courseware();
        assert!(argv(&overridden, "frontend", |c| &c.start)
            .contains(&"http://127.0.0.1:28008".to_string()));
        std::env::remove_var("COURSEWARE_BACKEND_PORT");
    }

    #[test]
    fn fungame_的两个前端都指向同一个后端() {
        let _排队 = 排队();
        let spec = fungame_web();
        for key in ["admin", "client"] {
            let a = argv(&spec, key, |c| &c.start);
            let i = a.iter().position(|x| x == "--api-upstream-port").unwrap();
            assert_eq!(a[i + 1], "8809", "{key} 的上游端口不对");
        }
    }

    #[test]
    fn fungame_的后端是_fungame_api_包和命令() {
        let _排队 = 排队();
        let spec = fungame_web();
        let a = argv(&spec, "backend", |c| &c.stop);
        assert_eq!(a[0], "fungame-api", "后端命令应为 fungame-api");
        assert_eq!(a[1], "server");
        assert_eq!(spec.component("backend").unwrap().pkg.cli(), "fungame-api");
    }

    #[test]
    fn fungame_是三个组件且用户端是入口() {
        let _排队 = 排队();
        let spec = fungame_web();
        assert_eq!(spec.components.len(), 3);
        assert_eq!(spec.entry_url().as_deref(), Some("http://127.0.0.1:8808"));
    }

    #[test]
    fn funread_的_stop_不带_host() {
        let _排队 = 排队();
        // 上游的 stop/status 只认 --config 和 --port，多给 --host 会直接报参数错误。
        let spec = funread_web().spec;
        let stop = argv(&spec, "backend", |c| &c.stop);
        assert_eq!(stop, ["funread-api", "server", "stop", "--port", "18811"]);
        assert!(!stop.iter().any(|a| a == "--host"));
    }

    #[test]
    fn funread_的入口带_web_路径() {
        let _排队 = 排队();
        let spec = funread_web().spec;
        assert_eq!(
            spec.entry_url().as_deref(),
            Some("http://127.0.0.1:8811/web")
        );
    }

    #[test]
    fn 端口能用环境变量盖掉() {
        let _排队 = 排队();
        std::env::set_var("FUNLESSON_WEB_FRONTEND_PORT", "19999");
        let spec = funlesson_web();
        assert_eq!(spec.component("frontend").unwrap().port, 19999);
        std::env::remove_var("FUNLESSON_WEB_FRONTEND_PORT");
    }
}
