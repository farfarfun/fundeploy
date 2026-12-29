//! 服务注册表与声明汇总。
//!
//! 按服务族拆成子模块：
//! - [`upstream`]：PyPI / npm 包，进程由上游 CLI 自治的服务声明；
//! - [`daemon`]：GitHub Release 二进制，进程由 fundeploy 托管的服务声明；
//! - 其余有独立复杂逻辑的服务（`funmill` / `casdoor` / `airflow` / `celery` / `paperclip`）
//!   各自在 `service/` 下成模块，统一在此登记。
//!
//! 所有端口、地址、包名、版本都可以用环境变量盖掉，变量名的规律是
//! `<服务名大写>_<组件名大写>_<字段>`，例如 `FUNREAD_WEB_BACKEND_PORT`。

pub(super) mod daemon;
mod upstream;

pub(super) use daemon::env_file_value;
pub use daemon::{NewApi, Sub2Api};
pub use upstream::{funread_web, FunreadWeb};

use super::airflow::Airflow;
use super::casdoor;
use super::celery::Celery;
use super::daemon as daemon_family;
use super::frp;
use super::funclash::Funclash;
use super::funmill::Funmill;
use super::paperclip::Paperclip;
use super::upstream as upstream_family;
use super::venv;
use super::Service;

/// 静态服务表：`(服务名, 构造器)`。
///
/// `names()` 和 `find()` 走这张表按需构造，避免单查一个服务时把所有服务全建一遍、
/// 读一堆无关的磁盘配置甚至触发别的服务的告警。
type ServiceCtor = fn() -> Box<dyn Service>;

const SERVICES: &[(&str, ServiceCtor)] = &[
    ("farfarfun-web", || {
        upstream_family::declared(upstream::farfarfun_web())
    }),
    ("funfluid", || {
        upstream_family::declared(upstream::funfluid_web())
    }),
    ("funlesson", || {
        upstream_family::declared(upstream::funlesson_web())
    }),
    ("courseware", || {
        upstream_family::declared(upstream::courseware())
    }),
    ("fungame", || {
        upstream_family::declared(upstream::fungame_web())
    }),
    ("funflix", || {
        upstream_family::declared(upstream::funflix_web())
    }),
    (
        "funread",
        || upstream_family::boxed(upstream::funread_web()),
    ),
    ("funmill", || upstream_family::boxed(Funmill::from_env())),
    ("frp", || Box::new(frp::Group)),
    ("funclash", || Box::new(Funclash::from_env())),
    ("new-api", || daemon_family::boxed(daemon::new_api())),
    ("code-server", || {
        daemon_family::declared(daemon::code_server())
    }),
    ("sub2api", || daemon_family::boxed(daemon::sub2api())),
    ("casdoor", || daemon_family::boxed(casdoor::from_env())),
    ("airflow", || venv::boxed(Airflow::from_env())),
    ("celery", || venv::boxed(Celery::from_env())),
    ("paperclip", || Box::new(Paperclip::from_env())),
    ("hapi", || Box::new(super::hapi::Hapi)),
    ("funfleet", || {
        daemon_family::boxed(super::funfleet::Funfleet::new())
    }),
];

pub fn all() -> Vec<Box<dyn Service>> {
    all_with_ports().into_iter().map(|(s, _)| s).collect()
}

pub(crate) fn all_with_ports() -> Vec<(Box<dyn Service>, Vec<u16>)> {
    let services: Vec<Box<dyn Service>> = SERVICES.iter().map(|(_, ctor)| ctor()).collect();
    // ports() 可能从磁盘读取当前配置，排序和展示共用本次查询的结果。
    let mut services: Vec<_> = services
        .into_iter()
        .map(|s| {
            let mut ports = s.ports();
            ports.sort_unstable();
            (s, ports)
        })
        .collect();
    services.sort_by_key(|(_, ports)| ports.first().copied().unwrap_or(u16::MAX));
    services
}

pub fn names() -> Vec<String> {
    SERVICES
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect()
}

pub fn find(name: &str) -> Option<Box<dyn Service>> {
    // 保留旧命令和按进程名刷新的配置。
    match name {
        "frpc" => return Some(daemon_family::boxed(frp::client())),
        "frps" => return Some(daemon_family::boxed(frp::server())),
        _ => {}
    }
    SERVICES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, ctor)| ctor())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::spec::{Arg, CliShape, ServiceSpec};
    use crate::service::upstream::Upstream;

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
    fn 前后端整套服务使用产品名() {
        let names = names();
        for name in [
            "funfluid",
            "funlesson",
            "courseware",
            "fungame",
            "funflix",
            "funread",
        ] {
            assert!(names.contains(&name.to_string()), "缺少服务 {name}");
            assert!(
                !names.contains(&format!("{name}-web")),
                "旧名称仍在列表里: {name}-web"
            );
        }
        assert!(names.contains(&"farfarfun-web".to_string()));
    }

    /// 上游自带守护那一族的全部声明。`all()` 里只剩 `dyn Service`，
    /// 拿不到 spec，组件级的自检只能在这里对着原始声明做。
    fn upstream_specs() -> Vec<ServiceSpec> {
        vec![
            upstream::farfarfun_web(),
            upstream::funfluid_web(),
            upstream::funlesson_web(),
            upstream::courseware(),
            upstream::fungame_web(),
            upstream::funflix_web(),
            upstream::funread_web().spec,
            Funmill::from_env().spec,
        ]
    }

    #[test]
    fn funmill_的两个组件来自同一个包() {
        let _排队 = 排队();
        let missing_cfg = "/nonexistent/fundeploy/funmill-api.env";
        std::env::set_var("FUNMILL_CONFIG", missing_cfg);
        std::env::remove_var("FUNMILL_BACKEND");
        // 两个进程、一个包。装/卸要按包去重，否则同一个包装两遍，
        // 卸载时第二遍还会多报一句「卸载失败」。
        let spec = Funmill::from_env().spec;
        std::env::remove_var("FUNMILL_CONFIG");
        assert_eq!(spec.components.len(), 2);
        let names: Vec<&str> = spec.components.iter().map(|c| c.pkg.name()).collect();
        assert_eq!(names, ["funmill-api", "funmill-api"]);
    }

    #[test]
    fn funmill_先起后端再起_api() {
        let _排队 = 排队();
        let missing_cfg = "/nonexistent/fundeploy/funmill-api.env";
        std::env::set_var("FUNMILL_CONFIG", missing_cfg);
        std::env::remove_var("FUNMILL_BACKEND");
        // 声明顺序就是启动顺序：API 连的是后端，后端没起来 API 起来也没用。
        let spec = Funmill::from_env().spec;
        std::env::remove_var("FUNMILL_CONFIG");
        assert_eq!(spec.components[0].key, "backend");
        assert_eq!(spec.components[1].key, "api");
        assert_eq!(
            argv(&spec, "backend", |c| &c.start),
            ["funmill", "start", "dagu"]
        );
        assert_eq!(argv(&spec, "api", |c| &c.start), ["funmill", "start"]);
    }

    #[test]
    fn funmill_的参数里不出现_host_和_port() {
        let _排队 = 排队();
        let missing_cfg = "/nonexistent/fundeploy/funmill-api.env";
        std::env::set_var("FUNMILL_CONFIG", missing_cfg);
        std::env::remove_var("FUNMILL_BACKEND");
        // 上游 CLI 不收这两个，传了直接报参数错误；声明里的端口只拿来探测死活。
        let spec = Funmill::from_env().spec;
        std::env::remove_var("FUNMILL_CONFIG");
        for key in ["backend", "api"] {
            for pick in [
                (|c: &CliShape| &c.start) as fn(&CliShape) -> &Vec<Arg>,
                |c| &c.stop,
                |c| &c.status,
            ] {
                let a = argv(&spec, key, pick);
                assert!(
                    !a.iter().any(|x| x == "--host" || x == "--port"),
                    "{key} 的参数里混进了地址参数: {a:?}"
                );
            }
        }
    }

    #[test]
    fn funmill_后端设成_none_就只剩_api() {
        let _排队 = 排队();
        let missing_cfg = "/nonexistent/fundeploy/funmill-api.env";
        std::env::set_var("FUNMILL_CONFIG", missing_cfg);
        std::env::set_var("FUNMILL_BACKEND", "none");
        let f = Funmill::from_env();
        assert!(f.backend.is_none());
        assert_eq!(f.spec.components.len(), 1);
        assert_eq!(f.spec.components[0].key, "api");
        // 后端归别处管时，就别再往 API 的环境里塞 FUNMILL_BACKEND 了。
        assert!(f.spec.components[0].env.is_empty());
        std::env::remove_var("FUNMILL_BACKEND");
        std::env::remove_var("FUNMILL_CONFIG");
    }

    #[test]
    fn funmill_没有_api_key_时不让启动() {
        let _排队 = 排队();
        let missing_cfg = "/nonexistent/fundeploy/funmill-api.env";
        std::env::set_var("FUNMILL_CONFIG", missing_cfg);
        // 缺了照样能起来，但之后每个请求都是 401——那比起不来更难查。
        std::env::remove_var("FUNMILL_API_KEY");
        let err = Upstream::ensure_config(&Funmill::from_env())
            .unwrap_err()
            .to_string();
        assert!(err.contains("FUNMILL_API_KEY"), "实际: {err}");

        std::env::set_var("FUNMILL_API_KEY", "k");
        assert!(Upstream::ensure_config(&Funmill::from_env()).is_ok());
        std::env::remove_var("FUNMILL_API_KEY");
        std::env::remove_var("FUNMILL_CONFIG");
    }

    #[test]
    fn 每个上游服务的声明都自检通过() {
        let _排队 = 排队();
        // 声明写错（key 重复、端口撞车、引用了不存在的组件）属于编程错误，
        // 不该等到操作者跑 start 时才炸。
        for spec in upstream_specs() {
            spec.validate()
                .unwrap_or_else(|e| panic!("{} 的声明有问题: {e}", spec.name));
        }
    }

    #[test]
    fn 每个上游服务都至少声明了_start_和_stop() {
        let _排队 = 排队();
        for spec in upstream_specs() {
            for c in &spec.components {
                assert!(
                    !c.cli.start.is_empty(),
                    "{}/{} 没有 start",
                    spec.name,
                    c.key
                );
                assert!(!c.cli.stop.is_empty(), "{}/{} 没有 stop", spec.name, c.key);
            }
        }
    }

    #[test]
    fn 每个上游服务的最后一个组件都能前台跑() {
        let _排队 = 排队();
        // run 把最后一个组件放前台，它必须有 run 形态，否则 run 命令直接不可用。
        for spec in upstream_specs() {
            let last = spec.components.last().unwrap();
            assert!(
                !last.cli.run.is_empty(),
                "{} 的 {} 没有 run",
                spec.name,
                last.key
            );
        }
    }
}
