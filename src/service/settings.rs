//! 通用配置向导。只编辑声明过的键，未修改的字段保留原样。
use super::{config, daemon::Daemon, registry};
use crate::common::{env, fs, ini::Ini};
use crate::ui;
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Host,
    Port,
    Bool,
    Secret,
    Origin,
}
use Kind::*;
type Field = (&'static str, &'static str, Kind, &'static str);

const SUB: &[Field] = &[
    ("SERVER_HOST", "监听地址", Host, "127.0.0.1"),
    ("SERVER_PORT", "监听端口", Port, "8802"),
    ("DATABASE_HOST", "PostgreSQL 地址", Host, ""),
    ("DATABASE_PORT", "PostgreSQL 端口", Port, "5432"),
    ("DATABASE_USER", "数据库用户", Text, ""),
    ("DATABASE_PASSWORD", "数据库密码", Secret, ""),
    ("DATABASE_NAME", "数据库名", Text, ""),
    ("REDIS_HOST", "Redis 地址", Host, ""),
    ("REDIS_PORT", "Redis 端口", Port, "6379"),
    ("REDIS_PASSWORD", "Redis 密码", Secret, ""),
    ("JWT_SECRET", "JWT 密钥", Secret, ""),
    ("TOTP_ENCRYPTION_KEY", "TOTP 加密密钥", Secret, ""),
    ("ADMIN_EMAIL", "管理员邮箱", Text, ""),
    ("ADMIN_PASSWORD", "初始管理员密码", Secret, ""),
];

fn fields(name: &str) -> &'static [Field] {
    match name {
        "new-api" => &[
            ("PORT", "监听端口", Port, "8801"),
            ("SQL_DSN", "数据库连接", Secret, ""),
            ("REDIS_CONN_STRING", "Redis 连接", Secret, ""),
            ("SESSION_SECRET", "会话密钥", Secret, ""),
        ],
        "sub2api" => SUB,
        "code-server" => &[
            ("CODE_SERVER_HOST", "监听地址", Host, "127.0.0.1"),
            ("CODE_SERVER_PORT", "监听端口", Port, "8803"),
            ("PASSWORD", "访问密码", Secret, ""),
        ],
        "funmill" => &[
            (
                "FUNMILL_BACKEND",
                "编排后端（dagu/windmill/none）",
                Text,
                "dagu",
            ),
            ("FUNMILL_API_KEY", "API Key（启动必填）", Secret, ""),
        ],
        "casdoor" => &[
            ("origin", "HTTPS 域名", Origin, ""),
            (
                "driverName",
                "数据库类型（sqlite/postgres）",
                Text,
                "sqlite",
            ),
            ("dbName", "数据库名", Text, "casdoor"),
            ("dataSourceName", "数据库连接", Secret, ""),
            (
                "initAdminPassword",
                "初始密码（64 位小写十六进制）",
                Secret,
                "",
            ),
        ],
        "airflow" => &[
            ("AIRFLOW_HOST", "监听地址", Host, "127.0.0.1"),
            ("AIRFLOW_PORT", "监听端口", Port, "8815"),
            ("AIRFLOW__CORE__PARALLELISM", "并行任务数", Port, "4"),
            ("AIRFLOW__API__WORKERS", "API 工作进程数", Port, "2"),
            ("AIRFLOW_ADMIN_USER", "安装时创建的管理员", Text, ""),
            ("AIRFLOW_ADMIN_EMAIL", "管理员邮箱", Text, ""),
            ("AIRFLOW_ADMIN_PASSWORD", "管理员密码", Secret, ""),
        ],
        "celery" => &[
            ("CELERY_APP", "应用", Text, "celery_app:app"),
            ("CELERY_BROKER_URL", "Broker 连接", Secret, ""),
            ("CELERY_RESULT_BACKEND", "结果后端连接", Secret, ""),
            ("CELERY_CONCURRENCY", "并发数", Port, ""),
            ("CELERY_BEAT", "启用 Beat", Bool, "true"),
            ("CELERY_FLOWER", "启用 Flower", Bool, "true"),
            ("FLOWER_ADDRESS", "Flower 地址", Host, "127.0.0.1"),
            ("FLOWER_PORT", "Flower 端口", Port, "8816"),
            ("FLOWER_BASIC_AUTH", "Flower 认证（用户:密码）", Secret, ""),
        ],
        "funclash" => &[
            ("FUNCLASH_PANEL_PORT", "面板端口", Port, "8818"),
            ("FUNCLASH_ALLOW_LAN", "允许局域网访问", Bool, "true"),
            ("FUNCLASH_DATA_DIR", "数据目录", Text, ""),
        ],
        "farfarfun-web" => &[
            ("FARFARFUN_WEB_FRONTEND_HOST", "监听地址", Host, "127.0.0.1"),
            ("FARFARFUN_WEB_FRONTEND_PORT", "监听端口", Port, "8800"),
        ],
        "funfluid" => &[
            ("FUNFLUID_WEB_BACKEND_SERVICE", "后端服务", Text, "gunicorn"),
            ("FUNFLUID_WEB_FRONTEND_HOST", "前端地址", Host, "127.0.0.1"),
            ("FUNFLUID_WEB_FRONTEND_PORT", "前端端口", Port, "8806"),
        ],
        "funlesson" => &[
            ("FUNLESSON_WEB_BACKEND_HOST", "后端地址", Host, "127.0.0.1"),
            ("FUNLESSON_WEB_BACKEND_PORT", "后端端口", Port, "18814"),
            ("FUNLESSON_WEB_FRONTEND_HOST", "前端地址", Host, "127.0.0.1"),
            ("FUNLESSON_WEB_FRONTEND_PORT", "前端端口", Port, "8814"),
        ],
        "fungame" => &[
            ("FUNGAME_WEB_BACKEND_HOST", "后端地址", Host, "127.0.0.1"),
            ("FUNGAME_WEB_BACKEND_PORT", "后端端口", Port, "8809"),
            ("FUNGAME_WEB_ADMIN_HOST", "管理端地址", Host, "127.0.0.1"),
            ("FUNGAME_WEB_ADMIN_PORT", "管理端端口", Port, "8807"),
            ("FUNGAME_WEB_CLIENT_HOST", "用户端地址", Host, "127.0.0.1"),
            ("FUNGAME_WEB_CLIENT_PORT", "用户端端口", Port, "8808"),
        ],
        "funflix" => &[
            ("FUNFLIX_WEB_BACKEND_HOST", "后端地址", Host, "127.0.0.1"),
            ("FUNFLIX_WEB_BACKEND_PORT", "后端端口", Port, "18810"),
            ("FUNFLIX_WEB_FRONTEND_HOST", "前端地址", Host, "127.0.0.1"),
            ("FUNFLIX_WEB_FRONTEND_PORT", "前端端口", Port, "8810"),
            ("FUNFLIX_WEB_BACKEND_CONFIG", "后端配置路径", Text, ""),
            ("FUNFLIX_WEB_FRONTEND_CONFIG", "前端配置路径", Text, ""),
        ],
        "funread" => &[
            ("database.url", "数据库连接", Secret, ""),
            ("auth.password", "管理端密码", Secret, ""),
            ("auth.session_secret", "会话密钥", Secret, ""),
            ("auth.reader_public", "阅读端公开", Bool, "false"),
            ("auth.register_open", "开放注册", Bool, "true"),
        ],
        "courseware" => &[
            ("CW_DATABASE_URL", "PostgreSQL 连接（必填）", Secret, ""),
            ("CW_SECRET_KEY", "会话密钥（首次留空自动生成）", Secret, ""),
            (
                "CW_PUBLIC_ORIGIN",
                "公网入口",
                Origin,
                "http://127.0.0.1:8817",
            ),
            ("CW_SECURE_COOKIES", "安全 Cookie", Bool, "false"),
            ("CW_STORAGE_PATH", "存储目录", Text, ""),
            ("COURSEWARE_BACKEND_HOST", "后端地址", Host, "127.0.0.1"),
            ("COURSEWARE_BACKEND_PORT", "后端端口", Port, "8008"),
            ("COURSEWARE_FRONTEND_HOST", "前端地址", Host, "127.0.0.1"),
            ("COURSEWARE_FRONTEND_PORT", "前端端口", Port, "8817"),
        ],
        "paperclip" => &[
            ("server.host", "监听地址", Host, "127.0.0.1"),
            ("server.port", "监听端口", Port, "8804"),
            (
                "database.embeddedPostgresPort",
                "内置 PostgreSQL 端口",
                Port,
                "",
            ),
            ("database.connectionString", "外部数据库连接", Secret, ""),
        ],
        _ => &[],
    }
}

fn path(name: &str) -> PathBuf {
    match name {
        "new-api" => registry::daemon::new_api().spec().data_dir().join(".env"),
        "sub2api" => registry::daemon::sub2api()
            .spec()
            .data_dir()
            .join("sub2api.env"),
        "funmill" => super::funmill::Funmill::from_env().config_file,
        "casdoor" => super::casdoor::from_env().config_path(),
        "courseware" => env::opt("CW_CONFIG_FILE")
            .map(|s| env::expand_tilde(&s))
            .unwrap_or_else(|| env::home().join(".farfarfun/courseware/backend/config.json")),
        "funread" => env::home().join(".farfarfun/funread/config.toml"),
        "paperclip" => super::paperclip::Paperclip::from_env().config_path(),
        _ => env::home().join(format!(".farfarfun/fundeploy/services/{name}.ini")),
    }
}

fn json(path: &Path) -> Result<serde_json::Value> {
    if !path.try_exists()? {
        return Ok(serde_json::json!({}));
    }
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)
        .map_err(|_| anyhow::anyhow!("JSON 无效，已保留原文件"))?;
    ensure!(v.is_object(), "配置应为 JSON 对象");
    Ok(v)
}

// 启动参数只从当前服务的配置中读取，不向进程全局环境写入凭据。
pub(super) struct Settings(BTreeMap<String, String>);
impl Settings {
    pub(super) fn load(name: &str) -> Self {
        let file = path(name);
        let mut values = BTreeMap::new();
        if file.is_file() {
            let result = read_values(name, &file);
            match result {
                Ok(v) => values = v,
                Err(_) => ui::warn(format!("无法读取 {}，请检查配置", file.display())),
            }
        }
        Self(values)
    }
    pub(super) fn opt(&self, key: &str) -> Option<String> {
        env::opt(key).or_else(|| self.0.get(key).cloned())
    }
    pub(super) fn text(&self, key: &str, default: &str) -> String {
        self.opt(key).unwrap_or_else(|| default.to_owned())
    }
    pub(super) fn stored_port(&self, key: &str, default: u16) -> u16 {
        self.0
            .get(key)
            .and_then(|v| v.parse::<NonZeroU16>().ok())
            .map_or(default, NonZeroU16::get)
    }
    pub(super) fn port(&self, key: &str, default: u16) -> u16 {
        env::port(key, self.stored_port(key, default))
    }
    pub(super) fn flag(&self, key: &str, default: bool) -> bool {
        env::flag(
            key,
            self.0
                .get(key)
                .and_then(|v| v.parse().ok())
                .unwrap_or(default),
        )
    }
}

fn read_values(name: &str, path: &Path) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    if !path.try_exists()? {
        return Ok(values);
    }
    let mut insert = |key: &str, v: Option<String>| {
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            values.insert(key.to_owned(), v);
        }
    };
    match name {
        "paperclip" | "courseware" => {
            let doc = json(path)?;
            for &(key, ..) in fields(name) {
                let v = doc.pointer(&format!("/{}", key.replace('.', "/")));
                insert(
                    key,
                    v.and_then(|v| match v {
                        serde_json::Value::String(s) => Some(s.clone()),
                        serde_json::Value::Number(_) | serde_json::Value::Bool(_) => {
                            Some(v.to_string())
                        }
                        _ => None,
                    }),
                );
            }
        }
        "funread" => {
            let doc = toml_doc(path)?;
            for &(key, ..) in fields(name) {
                let (section, k) = key.split_once('.').unwrap();
                insert(
                    key,
                    doc.get(section).and_then(|t| t.get(k)).and_then(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .or_else(|| v.as_bool().map(|b| b.to_string()))
                    }),
                );
            }
        }
        _ => {
            let ini = Ini::load(path)?;
            for &(key, ..) in fields(name) {
                let value = if matches!(name, "new-api" | "sub2api" | "funmill") {
                    registry::env_file_value(path, key)
                } else {
                    ini.get_last(key)
                };
                insert(key, value);
            }
        }
    }
    Ok(values)
}

fn toml_doc(path: &Path) -> Result<toml_edit::DocumentMut> {
    if !path.try_exists()? {
        return Ok(toml_edit::DocumentMut::new());
    }
    std::fs::read_to_string(path)?
        .parse()
        .map_err(|_| anyhow::anyhow!("TOML 无效，已保留原文件"))
}

fn validate(key: &str, kind: Kind, v: &str) -> Result<()> {
    ensure!(
        !v.trim().is_empty() && !v.chars().any(char::is_control),
        "{key} 不能为空或包含控制字符"
    );
    match kind {
        Port => ensure!(
            v.parse::<NonZeroU16>().is_ok(),
            "{key} 应为 1 至 65535 的整数"
        ),
        Host => ensure!(
            v.parse::<std::net::IpAddr>().is_ok()
                || v.split('.').all(|s| !s.is_empty()
                    && !s.starts_with('-')
                    && !s.ends_with('-')
                    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')),
            "{key} 需要 IP 地址或主机名"
        ),
        Bool => ensure!(matches!(v, "true" | "false"), "{key} 需要 true 或 false"),
        Origin => {
            let url = url::Url::parse(v).context("网址无效")?;
            ensure!(
                matches!(url.scheme(), "http" | "https")
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.path() == "/",
                "请输入不含凭据、路径和查询参数的 HTTP(S) 地址"
            );
        }
        _ => {}
    }
    match key {
        "FUNMILL_BACKEND" => ensure!(
            matches!(v, "dagu" | "windmill" | "none"),
            "不支持该编排后端"
        ),
        "FUNFLUID_WEB_BACKEND_SERVICE" => ensure!(
            !v.starts_with('-') && !v.contains(char::is_whitespace),
            "服务名无效"
        ),
        "CW_SECRET_KEY" => ensure!(v.len() >= 32, "会话密钥至少 32 位"),
        "CW_DATABASE_URL" => ensure!(
            url::Url::parse(v)
                .is_ok_and(|u| matches!(u.scheme(), "postgresql" | "postgresql+psycopg")),
            "请使用 PostgreSQL 连接串"
        ),
        "FLOWER_BASIC_AUTH" => ensure!(
            v.split_once(':')
                .is_some_and(|(user, pass)| !user.is_empty() && !pass.is_empty()),
            "请使用 用户:密码"
        ),
        _ => {}
    }
    Ok(())
}

fn save(name: &str, file: &Path, changes: &BTreeMap<String, String>) -> Result<()> {
    match name {
        "courseware" | "paperclip" => {
            let mut doc = json(file)?;
            for (k, v) in changes {
                if let Some((section, key)) = k.split_once('.') {
                    ensure!(
                        doc[section].is_null() || doc[section].is_object(),
                        "配置节 {section} 格式错误"
                    );
                    doc[section][key] = if matches!(key, "port" | "embeddedPostgresPort") {
                        v.parse::<u16>()?.into()
                    } else {
                        v.clone().into()
                    };
                } else {
                    doc[k] = v.clone().into();
                }
            }
            if name == "courseware" {
                if doc["CW_SECRET_KEY"].is_null() {
                    use std::io::Read;
                    let mut key = [0; 48];
                    std::fs::File::open("/dev/urandom")?.read_exact(&mut key)?;
                    doc["CW_SECRET_KEY"] = hex::encode(key).into();
                }
                if doc["CW_STORAGE_PATH"].is_null() {
                    doc["CW_STORAGE_PATH"] = file
                        .parent()
                        .unwrap()
                        .join("storage")
                        .to_string_lossy()
                        .to_string()
                        .into();
                }
                ensure!(
                    doc["CW_DATABASE_URL"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                        || env::opt("CW_DATABASE_URL").is_some(),
                    "请填写 PostgreSQL 连接串"
                );
                if doc["CW_SECURE_COOKIES"] == "false" {
                    let url = url::Url::parse(
                        doc["CW_PUBLIC_ORIGIN"]
                            .as_str()
                            .unwrap_or("http://127.0.0.1:8817"),
                    )?;
                    ensure!(
                        matches!(url.host_str(), Some("localhost" | "127.0.0.1"))
                            || (url.scheme() == "http" && doc["CW_ALLOW_INSECURE_HTTP"] == "true"),
                        "公网访问请启用安全 Cookie"
                    );
                }
            }
            fs::write_atomic_mode(file, &serde_json::to_string_pretty(&doc)?, Some(0o600))
        }
        "funread" => {
            let mut doc = toml_doc(file)?;
            for (k, v) in changes {
                let (section, key) = k.split_once('.').unwrap();
                if !doc.contains_key(section) {
                    doc[section] = toml_edit::Item::Table(toml_edit::Table::new());
                }
                let table = doc[section].as_table_like_mut().context("配置节格式错误")?;
                let value = if matches!(key, "reader_public" | "register_open") {
                    toml_edit::value(v.parse::<bool>()?)
                } else {
                    toml_edit::value(v.as_str())
                };
                table.insert(key, value);
            }
            fs::write_atomic_mode(file, &doc.to_string(), Some(0o600))
        }
        _ => {
            let mut ini = Ini::load(file)?;
            for (key, v) in changes {
                if matches!(name, "new-api" | "funmill" | "sub2api") {
                    ini.unset(None, &format!("export {key}"));
                    ensure!(!v.contains('\''), "{key} 不支持单引号");
                    ini.set_flat(key, &format!("'{v}'"));
                } else {
                    // INI 读取时会裁掉两端空白，不能静默改掉密码。
                    ensure!(v.trim() == v, "{key} 不能以空白开头或结尾");
                    ini.set_flat(key, v);
                }
            }
            if name == "casdoor" {
                super::casdoor::from_env().check_settings(&ini)?;
            }
            ini.save(file)
        }
    }
}

fn override_key(name: &str, key: &str) -> &'static str {
    match (name, key) {
        ("sub2api", "SERVER_HOST") => "SUB2API_HOST",
        ("sub2api", "SERVER_PORT") => "SUB2API_PORT",
        ("new-api", "PORT") => "NEW_API_PORT",
        ("airflow", "AIRFLOW_HOST") => "AIRFLOW__API__HOST",
        ("airflow", "AIRFLOW_PORT") => "AIRFLOW__API__PORT",
        ("funclash", "FUNCLASH_PANEL_PORT") => "FUNCLASH_PORT",
        _ => "",
    }
}

fn related_files(name: &str, saved: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let configured = |key: &str, fallback: PathBuf| {
        env::opt(key)
            .map(|v| env::expand_tilde(&v))
            .unwrap_or(fallback)
    };
    let paths = match name {
        "code-server" => vec![configured(
            "CODE_SERVER_CONFIG",
            configured("XDG_CONFIG_HOME", env::home().join(".config"))
                .join("code-server/config.yaml"),
        )],
        "courseware" => vec![configured(
            "CW_WEB_CONFIG_FILE",
            env::home().join(".farfarfun/courseware/frontend/config.json"),
        )],
        "funread" => vec![
            configured(
                "FUNREAD_WEB_BACKEND_CONFIG",
                env::home().join(".farfarfun/funread/api/config.toml"),
            ),
            configured(
                "FUNREAD_WEB_FRONTEND_CONFIG",
                env::home().join(".farfarfun/funread/web/config.toml"),
            ),
        ],
        "funflix" => ["FUNFLIX_WEB_FRONTEND_CONFIG", "FUNFLIX_WEB_BACKEND_CONFIG"]
            .iter()
            .filter_map(|k| env::opt(k).or_else(|| saved.get(*k).cloned()))
            .map(PathBuf::from)
            .collect(),
        _ => vec![],
    };
    paths.into_iter().filter(|p| p.is_file()).collect()
}

fn preview_related(name: &str, file: &Path) -> Result<()> {
    ui::info(format!("上游配置 {}（只读）", file.display()));
    match name {
        "courseware" => {
            let doc = json(file)?;
            for key in ["host", "port", "backend"] {
                if let Some(v) = doc.get(key) {
                    if let Some(s) = v.as_str() {
                        config::field(key, s);
                    } else if let Some(n) = v.as_u64() {
                        config::field(key, &n.to_string());
                    }
                }
            }
        }
        "funread" => {
            for (key, v) in read_values(name, file)? {
                if matches!(key.as_str(), "auth.reader_public" | "auth.register_open") {
                    config::field(&key, &v);
                } else {
                    config::masked(&key, true);
                }
            }
        }
        "code-server" => {
            // shortcut: 只读 code-server 自动生成的顶层标量，支持嵌套配置时换 YAML 解析器。
            for line in std::fs::read_to_string(file)?.lines() {
                let Some((key, value)) = line.split_once(':') else {
                    continue;
                };
                let value = value.split('#').next().unwrap_or_default().trim();
                match key {
                    "password" | "hashed-password" => config::masked(key, !value.is_empty()),
                    "bind-addr" | "auth" | "cert" => config::field(key, value),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn configure(name: &str, args: &[String]) -> Result<()> {
    let fields = fields(name);
    ensure!(!fields.is_empty(), "{name} 尚未提供配置");
    if matches!(args,[arg] if arg=="--help" || arg=="-h") {
        ui::info(format!(
            "fundeploy service {name} config [--show | --set KEY=VALUE | --from-env KEY]"
        ));
        for &(key, label, kind, _) in fields {
            ui::info(format!(
                "{key}  {label}{}",
                if kind == Secret {
                    "（仅交互或 --from-env）"
                } else {
                    ""
                }
            ));
        }
        return Ok(());
    }
    let file = path(name);
    ensure!(file.is_absolute(), "服务配置文件必须使用绝对路径");
    let saved = read_values(name, &file).with_context(|| format!("配置文件 {}", file.display()))?;
    let related = related_files(name, &saved);
    let mut paths = vec![file.as_path()];
    paths.extend(related.iter().map(PathBuf::as_path));
    config::preview(&paths)?;
    for other in &related {
        preview_related(name, other)?;
    }
    if !related.is_empty() {
        ui::info("以下为可修改的配置");
    }
    if name == "funfluid" {
        ui::hint("后端地址和端口由上游管理，fundeploy 只提供服务类型选择。");
    }
    if name == "airflow" {
        ui::hint("管理员资料仅用于安装时创建账号，现有账号请使用 users-reset-password。");
    }
    if name == "casdoor" {
        config::field("httpport（固定）", "8805");
    }
    if name == "funmill" {
        config::field("API / 后端端口（上游固定）", "8812 / 8813");
    }
    if name == "paperclip" {
        let doc = json(&file)?;
        config::field(
            "数据库模式",
            doc.pointer("/database/mode")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
        );
    }
    for &(key, label, kind, default) in fields {
        let current = saved.get(key);
        let label = format!("{label} [{key}]");
        if kind == Secret {
            config::masked(&label, current.is_some());
        } else if let Some(value) = current {
            config::field(&label, value);
        } else if !default.is_empty() {
            config::field(&label, &format!("未设置（默认 {default}）"));
        } else {
            config::field(&label, "");
        }
        if !matches!(name, "casdoor" | "paperclip" | "funread") {
            for var in [override_key(name, key), key] {
                if var.is_empty() || (key == "PORT" && var == "PORT") {
                    continue;
                }
                if let Some(v) = env::opt(var) {
                    let label = format!("  环境变量 {var}");
                    if kind == Secret {
                        config::masked(&label, true);
                    } else {
                        config::field(&label, &v);
                    }
                }
            }
        }
    }
    if matches!(args,[arg] if arg=="--show") {
        return Ok(());
    }
    if name == "paperclip" && !file.try_exists()? {
        ensure!(
            args.is_empty() && ui::interactive(),
            "首次配置请先运行 fundeploy service paperclip onboard"
        );
        return super::Service::extra(&super::paperclip::Paperclip::from_env(), "onboard", &[]);
    }
    if name == "casdoor" {
        ensure!(file.is_file(), "请先安装 Casdoor 以生成安全初始配置");
    }
    if name == "funclash" && cfg!(target_os = "macos") {
        bail!("macOS 请在 FunClash 设置 → 常规 → 远程面板中配置");
    }
    let mut changes = BTreeMap::new();
    if args.is_empty() {
        ensure!(
            ui::interactive(),
            "请在终端修改配置，或用 config --help 查看参数"
        );
        ui::hint("回车保留原值。密码和连接串输入时隐藏。");
        for &(key, label, kind, default) in fields {
            let old = saved.get(key).map(String::as_str);
            let value = match kind {
                Secret => ui::password(label)?,
                _ => config::input(label, old.unwrap_or(default))?,
            };
            if !value.is_empty() && Some(value.as_str()) != old {
                validate(key, kind, &value)?;
                changes.insert(key.to_string(), value);
            }
        }
    } else {
        for pair in args.chunks(2) {
            let [flag, arg] = pair else {
                bail!("请使用 --set KEY=VALUE 或 --from-env KEY")
            };
            let (key, value) = match flag.as_str() {
                "--set" => {
                    let (k, v) = arg.split_once('=').context("--set 需要 KEY=VALUE")?;
                    (k, Some(v))
                }
                "--from-env" => (arg.as_str(), None),
                _ => bail!("请使用 --show、--set KEY=VALUE 或 --from-env KEY"),
            };
            let &(_, _, kind, _) = fields
                .iter()
                .find(|f| f.0 == key)
                .context("未知配置项，用 config --help 查看")?;
            ensure!(
                kind != Secret || value.is_none(),
                "敏感项请使用交互输入或 --from-env {key}"
            );
            let value = value
                .map(str::to_owned)
                .or_else(|| env::opt(key))
                .context("未设置对应环境变量")?;
            validate(key, kind, &value)?;
            changes.insert(key.to_owned(), value);
        }
    }
    if name == "funmill" {
        ensure!(
            changes.contains_key("FUNMILL_API_KEY")
                || saved.contains_key("FUNMILL_API_KEY")
                || env::opt("FUNMILL_API_KEY").is_some(),
            "请填写启动所需的 FUNMILL_API_KEY"
        );
    }
    if changes.is_empty() {
        ui::info("配置未更改");
        return Ok(());
    }
    if name == "casdoor" && changes.get("driverName").is_some_and(|d| d == "postgres") {
        ensure!(
            changes.contains_key("dataSourceName"),
            "切换到 PostgreSQL 时请同时填写数据库连接"
        );
    }
    if name == "casdoor" && changes.get("driverName").is_some_and(|d| d == "sqlite") {
        changes.insert(
            "dataSourceName".into(),
            super::casdoor::from_env().database_uri(),
        );
    }
    let dir = file.parent().context("配置文件缺少父目录")?;
    if !dir.try_exists()? {
        config::ensure_private_dir(dir)?;
    }
    save(name, &file, &changes)?;
    ui::ok(format!("已保存 {}，启动或重启后生效", file.display()));
    if name == "courseware" {
        ui::hint("首次使用或升级需单独执行 courseware-api init 完成迁移。");
    }
    Ok(())
}

pub(super) fn sub2api_keys() -> impl Iterator<Item = &'static str> {
    SUB.iter()
        .map(|f| f.0)
        .filter(|key| !matches!(*key, "SERVER_PORT" | "SERVER_HOST"))
}
