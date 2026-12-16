//! PyPI 换源。
//!
//! 直接写 pip 的用户级配置文件，不调 `python -m pip config set`：那条路要求机器上
//! 先有一个能跑的 python，而「换源」恰恰常常是装 python 之前就要做的事。
//!
//! 同时同步维护 `uv.toml`：pip / poetry / pdm 读 `pip.conf`，但 `uv` 不读 `pip.conf`，
//! 它只认自己的 `uv.toml`（或 `UV_*` 环境变量）。fundeploy 的 Python 包安装已统一走
//! `uv pip`，两边一起同步，换一次源才真的全生效。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, Value};

use super::{Mirror, Source};
use crate::common::ini::Ini;
use crate::common::platform::{Os, Platform};
use crate::common::{env, fs};
use crate::ui;

const SECTION: &str = "global";
const UV_INDEX_NAME: &str = "fundeploy-mirror";

pub struct Pip;

/// 从索引地址里取出主机名，给 `trusted-host` / `allow-insecure-host` 用。
fn host_of(url: &str) -> Option<&str> {
    let authority = url.split_once("://")?.1.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    (!host.is_empty()).then_some(host)
}

impl Pip {
    fn file(&self) -> PathBuf {
        if let Some(p) = env::opt("FUNDEPLOY_PIP_CONFIG") {
            return env::expand_tilde(&p);
        }
        // macOS 上 pip 的用户级配置在 Application Support 下，不是 ~/.config。
        // 写错地方的症状是「配好了，pip 还是走官方源」。
        if matches!(Platform::current(), Ok(p) if p.os == Os::MacOs) {
            return env::home().join("Library/Application Support/pip/pip.conf");
        }
        dirs::config_dir()
            .unwrap_or_else(|| env::home().join(".config"))
            .join("pip")
            .join("pip.conf")
    }

    /// `uv` 的用户级配置文件位置。
    ///
    /// Linux 与 macOS 上 `uv` 均读 `$XDG_CONFIG_HOME/uv/uv.toml`（默认 `~/.config/uv/uv.toml`），
    /// 不走 macOS 的 `Application Support`。测试里只设 `FUNDEPLOY_PIP_CONFIG` 时，自动把
    /// `uv.toml` 落在同目录，避免污染本机真实配置。
    fn uv_file(&self) -> PathBuf {
        if let Some(p) = env::opt("FUNDEPLOY_UV_CONFIG") {
            return env::expand_tilde(&p);
        }
        if let Some(pip_cfg) = env::opt("FUNDEPLOY_PIP_CONFIG") {
            let p = env::expand_tilde(&pip_cfg);
            return p.parent().unwrap_or_else(|| Path::new(".")).join("uv.toml");
        }
        if let Some(p) = env::opt("UV_CONFIG_FILE") {
            return env::expand_tilde(&p);
        }
        let base = env::opt("XDG_CONFIG_HOME")
            .map(|p| env::expand_tilde(&p))
            .unwrap_or_else(|| env::home().join(".config"));
        base.join("uv").join("uv.toml")
    }
}

/// 同步 `uv.toml` 中的 `fundeploy-mirror` 默认源。
///
/// 传 `Some(mirror)` 表示设置/更新镜像（官方源等价于移除镜像）；传 `None` 表示移除。
/// 若文件里已存在用户手写的其他默认源或顶层 `index-url`，告警后跳过，绝不覆盖。
fn sync_uv_config(path: &Path, mirror: Option<&Mirror>) -> Result<()> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("读不了 {}", path.display())),
    };
    let mut doc: DocumentMut = match raw.parse() {
        Ok(d) => d,
        Err(_) => {
            ui::warn(format!("{} 解析失败，跳过同步 uv 源。", path.display()));
            return Ok(());
        }
    };

    // TOML 允许用内联表数组表示同一组索引，不能将已有数组当作空配置。
    if let Some(index) = doc.get_mut("index").filter(|v| !v.is_array_of_tables()) {
        if index.as_array().is_some_and(Array::is_empty) {
            *index = Item::ArrayOfTables(ArrayOfTables::new());
        } else if let Ok(tables) = std::mem::take(index).into_array_of_tables() {
            *index = Item::ArrayOfTables(tables);
        } else {
            ui::warn(format!(
                "{} 的 index 格式无法识别，跳过同步 uv 源。",
                path.display()
            ));
            return Ok(());
        }
    }

    let want = mirror.filter(|m| !m.official);
    if want.is_some() {
        if doc.get("index-url").is_some() {
            ui::warn(format!(
                "{} 里已有手写的 index-url，跳过同步 uv 源（避免与 [[index]] 冲突）。",
                path.display()
            ));
            return Ok(());
        }
        if has_other_default_index(&doc) {
            ui::warn(format!(
                "{} 里已有其他 default = true 的 [[index]]，跳过同步 uv 源。",
                path.display()
            ));
            return Ok(());
        }
    }

    // 先记下旧镜像的 http 主机，换源或重置时只清理我们曾经加进 allow-insecure-host 的那一项。
    let old_http_host = managed_index_url(&doc)
        .filter(|u| u.starts_with("http://"))
        .and_then(|u| host_of(&u).map(str::to_string));

    if let Some(host) = old_http_host.as_deref() {
        remove_insecure_host(&mut doc, host);
    }

    match want {
        Some(m) => {
            upsert_managed_index(&mut doc, &m.url);
            if m.url.starts_with("http://") {
                if let Some(host) = host_of(&m.url) {
                    add_insecure_host(&mut doc, host);
                }
            }
            fs::write_atomic_mode(path, &doc.to_string(), Some(0o600))?;
            ui::hint(format!("已同步写入 {}", path.display()));
        }
        None => {
            let removed = remove_managed_index(&mut doc);
            if !removed && old_http_host.is_none() {
                return Ok(());
            }
            let rendered = doc.to_string();
            if rendered.trim().is_empty() && !path.is_symlink() {
                if path.exists() {
                    std::fs::remove_file(path)
                        .with_context(|| format!("删不掉 {}", path.display()))?;
                }
            } else {
                fs::write_atomic_mode(path, &rendered, Some(0o600))?;
            }
        }
    }
    Ok(())
}

fn is_managed_index(table: &Table) -> bool {
    table.get("name").and_then(Item::as_str) == Some(UV_INDEX_NAME)
}

fn has_other_default_index(doc: &DocumentMut) -> bool {
    doc.get("index")
        .and_then(Item::as_array_of_tables)
        .is_some_and(|arr| {
            arr.iter().any(|t| {
                !is_managed_index(t) && t.get("default").and_then(Item::as_bool) == Some(true)
            })
        })
}

fn managed_index_url(doc: &DocumentMut) -> Option<String> {
    doc.get("index")
        .and_then(Item::as_array_of_tables)?
        .iter()
        .find(|t| is_managed_index(t))
        .and_then(|t| t.get("url"))
        .and_then(Item::as_str)
        .map(str::to_string)
}

fn upsert_managed_index(doc: &mut DocumentMut, url: &str) {
    if let Some(arr) = doc.get_mut("index").and_then(Item::as_array_of_tables_mut) {
        if let Some(table) = arr.iter_mut().find(|t| is_managed_index(t)) {
            table["url"] = toml_edit::value(url);
            table["default"] = toml_edit::value(true);
            return;
        }
        let mut table = Table::new();
        table["name"] = toml_edit::value(UV_INDEX_NAME);
        table["url"] = toml_edit::value(url);
        table["default"] = toml_edit::value(true);
        arr.push(table);
        return;
    }
    let mut arr = ArrayOfTables::new();
    let mut table = Table::new();
    table["name"] = toml_edit::value(UV_INDEX_NAME);
    table["url"] = toml_edit::value(url);
    table["default"] = toml_edit::value(true);
    arr.push(table);
    doc["index"] = Item::ArrayOfTables(arr);
}

fn remove_managed_index(doc: &mut DocumentMut) -> bool {
    let Some(arr) = doc.get_mut("index").and_then(Item::as_array_of_tables_mut) else {
        return false;
    };
    let before = arr.len();
    arr.retain(|t| !is_managed_index(t));
    let removed = arr.len() < before;
    if arr.is_empty() {
        doc.remove("index");
    }
    removed
}

fn add_insecure_host(doc: &mut DocumentMut, host: &str) {
    if let Some(arr) = doc
        .get_mut("allow-insecure-host")
        .and_then(Item::as_array_mut)
    {
        if !arr.iter().any(|v| v.as_str() == Some(host)) {
            arr.push(Value::from(host));
        }
        return;
    }
    let mut arr = Array::new();
    arr.push(Value::from(host));
    doc["allow-insecure-host"] = Item::Value(Value::Array(arr));
}

fn remove_insecure_host(doc: &mut DocumentMut, host: &str) {
    let Some(arr) = doc
        .get_mut("allow-insecure-host")
        .and_then(Item::as_array_mut)
    else {
        return;
    };
    arr.retain(|v| v.as_str() != Some(host));
    if arr.is_empty() {
        doc.remove("allow-insecure-host");
    }
}

fn update_trusted_host(ini: &mut Ini, next: Option<&str>) -> Result<()> {
    let key = "trusted-host";
    let section = Some(SECTION);
    let old = ini.get(section, "index-url");
    let old_host = old
        .as_deref()
        .filter(|u| u.starts_with("http://"))
        .and_then(host_of);
    let current = ini.get(section, key);
    if old_host.is_some() && old_host == current.as_deref() {
        ini.unset(section, key);
    }
    if let Some(host) = next.filter(|u| u.starts_with("http://")).and_then(host_of) {
        if let Some(user) = ini.get(section, key) {
            if !user.split_whitespace().any(|h| h == host) {
                anyhow::bail!("已有手写的 trusted-host，请先将 {host} 加入信任列表。");
            }
        } else {
            ini.set(section, key, host);
        }
    }
    Ok(())
}

impl Source for Pip {
    fn name(&self) -> &str {
        "pip"
    }

    fn summary(&self) -> &str {
        "PyPI（同步配置 pip.conf 与 uv.toml；poetry / pdm 读 pip.conf）"
    }

    fn config_path(&self) -> PathBuf {
        self.file()
    }

    fn builtin(&self) -> Vec<Mirror> {
        vec![
            Mirror::new(
                "aliyun",
                "阿里云",
                "https://mirrors.aliyun.com/pypi/simple/",
            ),
            Mirror::new(
                "tuna",
                "清华大学",
                "https://pypi.tuna.tsinghua.edu.cn/simple/",
            ),
            Mirror::new(
                "ustc",
                "中国科大",
                "https://pypi.mirrors.ustc.edu.cn/simple/",
            ),
            Mirror::new(
                "tencent",
                "腾讯云",
                "https://mirrors.cloud.tencent.com/pypi/simple/",
            ),
            Mirror::new(
                "huawei",
                "华为云",
                "https://mirrors.huaweicloud.com/repository/pypi/simple/",
            ),
            Mirror::new(
                "nju",
                "南京大学",
                "https://mirrors.nju.edu.cn/pypi/web/simple/",
            ),
            Mirror::new(
                "bfsu",
                "北京外国语",
                "https://mirrors.bfsu.edu.cn/pypi/web/simple/",
            ),
            Mirror::new(
                "sjtu",
                "上海交大",
                "https://mirror.sjtu.edu.cn/pypi/web/simple/",
            ),
            Mirror::new("official", "官方", "https://pypi.org/simple/").official(),
        ]
    }

    /// 量一个确定存在的小包的索引页，不量索引根。
    ///
    /// 索引根在不少镜像上是整张包列表（几十 MB 的 HTML），而且有的站对它返回
    /// 403。`setuptools` 是 PEP 503 索引里必定有的一项。
    fn probe_url(&self, m: &Mirror) -> String {
        format!("{}/setuptools/", m.url.trim_end_matches('/'))
    }

    fn current(&self) -> Option<String> {
        Ini::load(&self.file())
            .ok()?
            .get(Some(SECTION), "index-url")
    }

    fn apply(&self, m: &Mirror) -> Result<()> {
        let path = self.file();
        let mut ini = Ini::load(&path)?;
        update_trusted_host(&mut ini, Some(&m.url))?;
        ini.set(Some(SECTION), "index-url", &m.url);
        ini.save(&path)?;
        sync_uv_config(&self.uv_file(), Some(m))
    }

    fn reset(&self) -> Result<()> {
        let path = self.file();
        let mut ini = Ini::load(&path)?;
        update_trusted_host(&mut ini, None)?;
        ini.unset(Some(SECTION), "index-url");
        if ini.is_trivial() && path.exists() && !path.is_symlink() {
            // 只剩一个空的 [global]，留着没有意义，还会让人以为这儿配了东西。
            std::fs::remove_file(&path)?;
            ui::ok(format!("已删除 {}", path.display()));
        } else {
            ini.save(&path)?;
        }
        sync_uv_config(&self.uv_file(), None)?;
        super::brew::sync_pip_index();
        Ok(())
    }

    fn after_apply(&self, _m: &Mirror) {
        // brew 装 Python 类配方时读的是另一个变量，见 [`super::brew`]。
        super::brew::sync_pip_index();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::排队;

    fn 临时配置() -> (tempfile::TempDir, std::sync::MutexGuard<'static, ()>) {
        let g = 排队();
        let d = tempfile::tempdir().unwrap();
        std::env::set_var("FUNDEPLOY_PIP_CONFIG", d.path().join("pip.conf"));
        std::env::remove_var("FUNDEPLOY_UV_CONFIG");
        (d, g)
    }

    #[test]
    fn 取主机名() {
        assert_eq!(host_of("https://a.b/simple/"), Some("a.b"));
        assert_eq!(host_of("http://a.b:8080/simple/"), Some("a.b:8080"));
        // 带凭据的内网源，@ 前面的部分不能混进 trusted-host。
        assert_eq!(host_of("http://u:p@a.b/simple/"), Some("a.b"));
        assert_eq!(host_of("不是地址"), None);
    }

    #[test]
    fn 换源写进_global_节() {
        let (_d, _g) = 临时配置();
        let p = Pip;
        p.apply(&p.lookup("aliyun").unwrap()).unwrap();
        assert_eq!(
            p.current().as_deref(),
            Some("https://mirrors.aliyun.com/pypi/simple/")
        );
        let text = std::fs::read_to_string(p.config_path()).unwrap();
        assert!(text.contains("[global]"), "实际:\n{text}");
    }

    #[test]
    fn 换源同步写入_uv_toml_并在重置时清理() {
        let (_d, _g) = 临时配置();
        let p = Pip;
        p.apply(&p.lookup("aliyun").unwrap()).unwrap();
        let uv_text = std::fs::read_to_string(p.uv_file()).unwrap();
        assert!(uv_text.contains("[[index]]"), "实际:\n{uv_text}");
        assert!(
            uv_text.contains("https://mirrors.aliyun.com/pypi/simple/"),
            "实际:\n{uv_text}"
        );
        assert!(uv_text.contains("default = true"), "实际:\n{uv_text}");

        // 切到官方源等价于移除 uv 的镜像覆盖。
        p.apply(&p.lookup("official").unwrap()).unwrap();
        assert!(!p.uv_file().exists(), "切回官方源后空的 uv.toml 应被删除");

        // 再换回去后 reset，同样清理干净。
        p.apply(&p.lookup("tuna").unwrap()).unwrap();
        assert!(p.uv_file().exists());
        p.reset().unwrap();
        assert!(!p.uv_file().exists());
    }

    #[test]
    fn uv_toml_同步保留用户原有设置和私有源() {
        let (_d, _g) = 临时配置();
        let p = Pip;
        std::fs::write(
            p.uv_file(),
            "# 自定义注释\n[[index]]\nname = \"funpy\"\nurl = \"https://pypi.example.com/simple/\"\n",
        )
        .unwrap();

        p.apply(&p.lookup("tuna").unwrap()).unwrap();
        let text = std::fs::read_to_string(p.uv_file()).unwrap();
        assert!(text.contains("# 自定义注释"), "实际:\n{text}");
        assert!(text.contains("funpy"), "实际:\n{text}");
        assert!(text.contains("fundeploy-mirror"), "实际:\n{text}");

        p.reset().unwrap();
        let after = std::fs::read_to_string(p.uv_file()).unwrap();
        assert!(after.contains("funpy"), "不应删掉私有源:\n{after}");
        assert!(
            !after.contains("fundeploy-mirror"),
            "应移除 fundeploy-mirror:\n{after}"
        );
    }

    #[test]
    fn uv_toml_已有其他默认源时不覆盖() {
        let (_d, _g) = 临时配置();
        let p = Pip;
        let orig =
            "[[index]]\nname = \"corp\"\nurl = \"https://corp.example/simple/\"\ndefault = true\n";
        std::fs::write(p.uv_file(), orig).unwrap();

        p.apply(&p.lookup("aliyun").unwrap()).unwrap();
        let after = std::fs::read_to_string(p.uv_file()).unwrap();
        assert_eq!(after, orig);
    }

    #[test]
    fn 内联私有源保留且手写默认源不动() {
        let (_d, _g) = 临时配置();
        let p = Pip;
        let raw = "index = [{name='corp',url='https://corp.example/',default=true}]\n";
        std::fs::write(p.uv_file(), raw).unwrap();
        p.apply(&p.lookup("tuna").unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(p.uv_file()).unwrap(), raw);
        std::fs::write(p.uv_file(), raw.replace("true", "false")).unwrap();
        p.apply(&p.lookup("tuna").unwrap()).unwrap();
        let updated = std::fs::read_to_string(p.uv_file()).unwrap();
        assert!(updated.contains("corp.example") && updated.contains(UV_INDEX_NAME));
        p.reset().unwrap();
        assert!(std::fs::read_to_string(p.uv_file())
            .unwrap()
            .contains("corp.example"));
    }

    #[test]
    fn 重置保留额外源和手写信任列表() {
        let (_d, _g) = 临时配置();
        let p = Pip;
        let original = "[global]\ntrusted-host = corp\nextra-index-url = https://corp/simple/\n";
        std::fs::write(p.config_path(), original).unwrap();
        p.apply(&p.lookup("tuna").unwrap()).unwrap();
        p.reset().unwrap();
        assert_eq!(std::fs::read_to_string(p.config_path()).unwrap(), original);
    }

    #[test]
    fn 换源不动文件里别的设置() {
        let (_d, _g) = 临时配置();
        let p = Pip;
        std::fs::write(
            p.config_path(),
            "[global]\ntimeout = 120\n\n[install]\nuser = true\n",
        )
        .unwrap();
        p.apply(&p.lookup("tuna").unwrap()).unwrap();
        let text = std::fs::read_to_string(p.config_path()).unwrap();
        assert!(text.contains("timeout = 120"), "实际:\n{text}");
        assert!(text.contains("user = true"), "实际:\n{text}");
    }

    #[test]
    fn 明文源才配_trusted_host_并且换回去要清掉() {
        let (_d, _g) = 临时配置();
        let p = Pip;
        p.apply(&Mirror::new("土", "内网", "http://a.b/simple/"))
            .unwrap();
        let ini = Ini::load(&p.config_path()).unwrap();
        assert_eq!(
            ini.get(Some("global"), "trusted-host").as_deref(),
            Some("a.b")
        );
        let uv_text = std::fs::read_to_string(p.uv_file()).unwrap();
        assert!(
            uv_text.contains("allow-insecure-host") && uv_text.contains("a.b"),
            "实际:\n{uv_text}"
        );

        // 换到 https 源之后那行必须消失：留着等于对那台主机永久关掉校验。
        p.apply(&p.lookup("tuna").unwrap()).unwrap();
        let ini = Ini::load(&p.config_path()).unwrap();
        assert_eq!(ini.get(Some("global"), "trusted-host"), None);
        let uv_text = std::fs::read_to_string(p.uv_file()).unwrap();
        assert!(!uv_text.contains("allow-insecure-host"), "实际:\n{uv_text}");
    }

    #[test]
    fn reset_之后文件里不再有索引设置() {
        let (_d, _g) = 临时配置();
        let p = Pip;
        p.apply(&p.lookup("aliyun").unwrap()).unwrap();
        p.reset().unwrap();
        assert_eq!(p.current(), None);
    }

    #[test]
    fn reset_保留别人的设置而不是删文件() {
        let (_d, _g) = 临时配置();
        let p = Pip;
        std::fs::write(p.config_path(), "[global]\ntimeout = 120\n").unwrap();
        p.apply(&p.lookup("aliyun").unwrap()).unwrap();
        p.reset().unwrap();
        let text = std::fs::read_to_string(p.config_path()).unwrap();
        assert!(text.contains("timeout = 120"), "实际:\n{text}");
    }

    #[test]
    fn 没配过的时候当前源是空的() {
        let (_d, _g) = 临时配置();
        assert_eq!(Pip.current(), None);
        // 文件压根不存在也不该报错。
        Pip.status().unwrap();
    }

    #[test]
    fn 探测地址指向一个确定存在的包() {
        let p = Pip;
        let m = p.lookup("tuna").unwrap();
        assert_eq!(
            p.probe_url(&m),
            "https://pypi.tuna.tsinghua.edu.cn/simple/setuptools/"
        );
        // 源地址不带结尾斜杠时也不能拼出双斜杠。
        assert_eq!(
            p.probe_url(&Mirror::new("x", "x", "https://a/simple")),
            "https://a/simple/setuptools/"
        );
    }
}
