//! Python 包的安装与查询。
//!
//! 这里要处理的核心难点是**同一个包可能被装成两份**：一份由 `uv tool`
//! 装在独立工具 venv 里，一份由 `pip` / `uv pip` 装在虚拟环境（如 `~/opt/py312`）的
//! site-packages 里。两份并存时实际跑哪个完全由 PATH 顺序决定，于是会出现
//! 「升级成功、行为没变」——升的是没人跑的那份。所以这一层围绕三条原则：
//!
//! 1. **常规安装统一用 `uv pip install`**：已有 CLI 钉住它所在的解释器；首次安装时
//!    若未激活 `VIRTUAL_ENV`，自动复用 PATH 上本身位于虚拟环境里的 `python3`/`python`
//!    （同级上级目录含 `pyvenv.cfg`），避免直接撞上 `No virtual environment found`。
//! 2. **旧的 `uv tool` 环境精准识别**：仅当 PATH 上实际命中的 CLI 真的落在含
//!    `uv-receipt.toml` 的工具 venv 下时才视为 `Mode::UvTool`，升降级走 `uv tool install`
//!    以同步维护 receipt 和 `~/.local/bin` 入口软链，不再绕过 `uv tool` 硬写其内部 venv。
//! 3. **多副本遮挡必报**：检测 PATH 上全部同名副本及 `uv tool` 版本差异，在安装与
//!    状态查询时明确指出哪一份遮住了哪一份。

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

use super::cmd;

/// 已有安装的来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// `uv tool` 独立工具 venv。
    UvTool,
    /// 常规 pip 路线（经由 `uv pip` 或解释器自带的 pip）。
    Pip,
}

/// 一个用 Python 分发的包，带它提供的 CLI 名。
#[derive(Debug, Clone)]
pub struct PipPkg {
    pkg: String,
    cli: String,
    /// 显式指定的 pip 可执行文件。给了就只走它，不再探测。
    explicit_pip: Option<String>,
}

impl PipPkg {
    pub fn new(pkg: impl Into<String>, cli: impl Into<String>) -> Self {
        Self {
            pkg: pkg.into(),
            cli: cli.into(),
            explicit_pip: None,
        }
    }

    pub fn with_explicit_pip(mut self, bin: Option<&str>) -> Self {
        self.explicit_pip = bin.filter(|s| !s.is_empty()).map(str::to_string);
        self
    }

    pub fn pkg(&self) -> &str {
        &self.pkg
    }

    pub fn cli(&self) -> &str {
        &self.cli
    }

    /// 识别当前生效安装的来源，供状态查询和卸载使用。
    ///
    /// 以 PATH 上实际命中的 CLI 归属为准：若它落在 `uv tool` 环境里（含
    /// `uv-receipt.toml`）才是 `Mode::UvTool`；落在普通 venv 里即使机器上残留着一份
    /// 旧 `uv tool`，当前生效的仍然是 `Mode::Pip`。仅当 CLI 不在 PATH 上时才退回查
    /// `uv tool list`。
    pub fn mode(&self) -> Mode {
        if self.explicit_pip.is_some() || !cmd::has("uv") {
            return Mode::Pip;
        }
        if let Some(py) = self.cli_python() {
            return if is_uv_tool_python(&py) {
                Mode::UvTool
            } else {
                Mode::Pip
            };
        }
        if self.uv_tool_version().is_some() {
            Mode::UvTool
        } else {
            Mode::Pip
        }
    }

    /// 拼安装 spec。`version` 为 None 表示最新版。
    pub fn spec(&self, version: Option<&str>) -> String {
        match version.filter(|v| !v.is_empty()) {
            Some(v) => format!("{}=={}", self.pkg, v.trim_start_matches('v')),
            None => self.pkg.clone(),
        }
    }

    /// 安装或升级：常规环境走 `uv pip install`，`uv tool` 环境走 `uv tool install`。
    pub fn install(&self, version: Option<&str>) -> Result<()> {
        let spec = self.spec(version);
        let pinned = version.is_some_and(|v| !v.is_empty());
        let uv = cmd::require("uv", "可先运行 `fundeploy dev uv install`")?;

        // 显式指定了 pip 入口时只认它的解释器；否则先看 PATH 上已装的 CLI。
        let cli_py = if self.explicit_pip.is_none() {
            self.cli_python()
        } else {
            None
        };

        // PATH 命中的就是 `uv tool` 环境时，走 `uv tool install` 才能同步更新
        // `uv-receipt.toml` 与 `~/.local/bin` 入口软链，避免环境元数据与实际包漂移。
        if cli_py.as_deref().is_some_and(is_uv_tool_python) {
            let flag = if pinned { "--force" } else { "--upgrade" };
            return cmd::run([uv.as_str(), "tool", "install", flag, &spec]);
        }

        // 已有安装时钉住它所在的解释器：`uv pip` 自己探测出来的环境未必是同一个，
        // 装进别的环境等于升级了一份没人跑的副本。首次安装则优先复用 PATH 上本身
        // 位于虚拟环境里的 python（例如 `~/opt/py312/bin/python3`），不必强制手动 activate。
        let py = if let Some(pip) = &self.explicit_pip {
            let head = read_first_line(Path::new(pip))
                .with_context(|| format!("读不到 pip 入口的解释器: {pip}"))?;
            Some(parse_shebang_python(&head).context("pip 入口没有绝对路径解释器")?)
        } else {
            cli_py.or_else(discover_venv_python)
        };
        let mut args = vec![uv, "pip".into(), "install".into(), spec];
        if let Some(p) = &py {
            args.push("--python".into());
            args.push(p.to_string_lossy().into_owned());
        }
        if !pinned {
            args.push("-U".into());
        }
        let res = cmd::run(args);
        if res.is_err()
            && py.is_none()
            && std::env::var_os("VIRTUAL_ENV").is_none_or(|v| v.is_empty())
        {
            return res.context(
                "未检测到已激活或位于 PATH 上的 Python 虚拟环境；\
                 可先激活虚拟环境（如 `source ~/opt/py312/bin/activate`），\
                 或运行 `fundeploy dev python install` 创建环境后把其 bin 目录加入 PATH",
            );
        }
        res
    }

    /// 卸。返回是否确实执行了一次成功的卸载。
    pub fn uninstall(&self) -> bool {
        let ok = |r: Result<super::cmd::Output>| r.map(|o| o.success()).unwrap_or(false);

        if self.mode() == Mode::UvTool {
            return ok(cmd::try_run(["uv", "tool", "uninstall", &self.pkg]));
        }
        if let Some(pip) = &self.explicit_pip {
            return ok(cmd::try_run([pip, "uninstall", "-y", &self.pkg]));
        }
        if let Some(py) = self.cli_python() {
            let py = py.to_string_lossy().into_owned();
            if cmd::has("uv") {
                return ok(cmd::try_run([
                    "uv",
                    "pip",
                    "uninstall",
                    "--python",
                    &py,
                    &self.pkg,
                ]));
            }
            return ok(cmd::try_run([
                &py,
                "-m",
                "pip",
                "uninstall",
                "-y",
                &self.pkg,
            ]));
        }
        if let Some(py3) = cmd::find("python3") {
            return ok(cmd::try_run([
                &py3,
                "-m",
                "pip",
                "uninstall",
                "-y",
                &self.pkg,
            ]));
        }
        false
    }

    /// `uv tool` 管理的那份的版本。没有则 None。
    pub fn uv_tool_version(&self) -> Option<String> {
        if !cmd::has("uv") {
            return None;
        }
        let out = cmd::try_run(["uv", "tool", "list"]).ok()?;
        if !out.success() {
            return None;
        }
        parse_uv_tool_list(&out.stdout, &self.pkg)
    }

    /// PATH 上那个 CLI 实际由哪个解释器跑。
    ///
    /// console script 的 shebang 就是答案——`uv tool` 装的指向工具 venv，
    /// pip 装的指向对应 venv。拿不到解释器路径时返回 None。
    pub fn cli_python(&self) -> Option<PathBuf> {
        let cli = cmd::find(&self.cli)?;
        cli_python_of(Path::new(&cli))
    }

    /// 问指定解释器这个包的元数据版本。
    fn version_for_python(&self, py: &Path) -> Option<String> {
        // 通过 argv[1] 传包名而不是字符串插值，避免特殊字符影响脚本语法。
        const SCRIPT: &str = "import importlib.metadata as m, sys\n\
             try: print(m.version(sys.argv[1]))\n\
             except Exception: pass\n";
        let out = cmd::try_run([&*py.to_string_lossy(), "-c", SCRIPT, &self.pkg]).ok()?;
        let v = out.stdout.trim();
        (!v.is_empty()).then(|| v.to_string())
    }

    /// PATH 上实际会跑到的那份的版本。
    ///
    /// 问解释器要包元数据，而不是跑 `--version`：后者由上游自己实现，
    /// 格式不统一，而且有些包根本没有 `--version`。
    pub fn version_on_path(&self) -> Option<String> {
        let py = self.cli_python()?;
        self.version_for_python(&py)
    }

    /// 一次探出版本和来源模式，避免 status 路径里重复执行 `uv tool list`。
    pub fn probe_status(&self) -> (Option<String>, Mode) {
        if self.explicit_pip.is_some() || !cmd::has("uv") {
            return (self.version_on_path(), Mode::Pip);
        }
        if let Some(py) = self.cli_python() {
            let ver = self.version_for_python(&py);
            let mode = if is_uv_tool_python(&py) {
                Mode::UvTool
            } else {
                Mode::Pip
            };
            return (ver, mode);
        }
        let uv_ver = self.uv_tool_version();
        let mode = if uv_ver.is_some() {
            Mode::UvTool
        } else {
            Mode::Pip
        };
        (uv_ver, mode)
    }

    /// 优先报告实际运行和升级的那份；CLI 不在 PATH 时兼容旧工具环境。
    pub fn managed_version(&self) -> Option<String> {
        self.version_on_path().or_else(|| self.uv_tool_version())
    }

    /// 核对 CLI 是否在 PATH 上，以及是否存在多份副本相互遮挡。
    ///
    /// 返回 Some(警告文案) 表示检出了问题，覆盖三种情况：
    /// 1. CLI 根本不在 PATH 上；
    /// 2. PATH 上存在多个不同真实路径的同名 CLI（例如 `~/.local/bin` 的旧 `uv tool`
    ///    副本遮住了 `~/opt/py312/bin` 里的副本）；
    /// 3. 机器上残留的 `uv tool` 环境版本与 PATH 上实际生效的版本不一致。
    pub fn shadow_warning(&self) -> Option<String> {
        let copies = cmd::find_all(&self.cli);
        let Some(active) = copies.first() else {
            return Some(format!(
                "{pkg} 已安装，但 {cli} 不在 PATH 上。\n\
                 请激活安装时使用的虚拟环境，或把它的 bin 目录加进 PATH。",
                pkg = self.pkg,
                cli = self.cli,
            ));
        };

        let active_py = cli_python_of(active);
        let on_path = active_py
            .as_deref()
            .and_then(|py| self.version_for_python(py));

        if copies.len() > 1 {
            let fmt_copy = |p: &Path, ver: Option<String>, is_tool: bool| {
                let mut tags = Vec::new();
                if let Some(v) = ver {
                    tags.push(v);
                }
                if is_tool {
                    tags.push("uv tool".to_string());
                }
                if tags.is_empty() {
                    p.display().to_string()
                } else {
                    format!("{}（{}）", p.display(), tags.join(" · "))
                }
            };
            let active_is_tool = active_py.as_deref().is_some_and(is_uv_tool_python);
            let active_desc = fmt_copy(active, on_path, active_is_tool);
            let shadowed: Vec<String> = copies[1..]
                .iter()
                .map(|p| {
                    let py = cli_python_of(p);
                    let v = py.as_deref().and_then(|py| self.version_for_python(py));
                    let tool = py.as_deref().is_some_and(is_uv_tool_python);
                    format!("  - {}", fmt_copy(p, v, tool))
                })
                .collect();
            let mut msg = format!(
                "PATH 上存在多个 {cli}，实际生效的是 {active_desc}，遮住了：\n{}\n\
                 建议只保留一份，避免升级和实际运行的版本不一致。",
                shadowed.join("\n"),
                cli = self.cli,
            );
            if active_is_tool {
                msg.push_str(&format!(
                    "\n若要统一迁到虚拟环境，可执行: uv tool uninstall {}",
                    self.pkg
                ));
            }
            return Some(msg);
        }

        let managed = self.uv_tool_version()?;
        let on_path = on_path?;
        if managed == on_path {
            return None;
        }
        Some(format!(
            "uv tool 环境里的 {pkg} 是 {managed}，但 PATH 上的 {} 是 {on_path}。\n\
             机器上有第二份安装把它遮住了，先卸掉多余的那份（或调整 PATH）再重试。",
            active.display(),
            pkg = self.pkg,
        ))
    }
}

/// 从指定 CLI 入口脚本的 shebang 读出解释器路径。
fn cli_python_of(cli: &Path) -> Option<PathBuf> {
    let head = read_first_line(cli)?;
    parse_shebang_python(&head)
}

/// 解释器是否位于 Python 虚拟环境内（`<venv>/bin/python*` 对应 `<venv>/pyvenv.cfg`）。
fn is_venv_python(py: &Path) -> bool {
    py.parent()
        .and_then(Path::parent)
        .is_some_and(|root| root.join("pyvenv.cfg").is_file())
}

/// 解释器是否位于 `uv tool` 管理的独立工具 venv 内（含 `uv-receipt.toml`）。
fn is_uv_tool_python(py: &Path) -> bool {
    py.parent()
        .and_then(Path::parent)
        .is_some_and(|root| root.join("uv-receipt.toml").is_file())
}

/// 首次安装且未显式激活 `VIRTUAL_ENV` 时，从 PATH 上找一个本身处于 venv 的 python。
///
/// 不会选中系统 `/usr/bin/python3`（它没有 `pyvenv.cfg`），避免误改系统环境；
/// 若用户已把 `~/opt/py312/bin` 放进 PATH，就能直接装进去，不必每次手动 `source activate`。
fn discover_venv_python() -> Option<PathBuf> {
    if std::env::var_os("VIRTUAL_ENV").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    for name in ["python3", "python"] {
        for candidate in cmd::find_all(name) {
            if is_venv_python(&candidate) && !is_uv_tool_python(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// 读文件第一行。读不到（文件不存在、是二进制、无权限）返回 None。
fn read_first_line(path: &Path) -> Option<String> {
    use std::io::{BufRead, BufReader};
    let f = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    BufReader::new(f).read_line(&mut line).ok()?;
    Some(line)
}

/// 从 shebang 里取解释器的绝对路径。
///
/// `#!/usr/bin/env python3` 这种壳形式定位不到具体环境，当探测失败处理——
/// 它只告诉你「去 PATH 里找 python3」，而那个 python3 未必是装了这个包的那个。
fn parse_shebang_python(line: &str) -> Option<PathBuf> {
    let rest = line.trim_end().strip_prefix("#!")?;
    let rest = rest.trim();
    if !rest.starts_with('/') || rest.contains(char::is_whitespace) {
        return None;
    }
    Some(PathBuf::from(rest))
}

/// 从 `uv tool list` 的输出里取某个包的版本。
///
/// 输出形如：
/// ```text
/// funread-api v1.1.116
/// - funread-api
/// ruff v0.6.1
/// - ruff
/// ```
/// 包名行之后缩进的 `- xxx` 是该工具提供的可执行文件，不是版本行。
fn parse_uv_tool_list(stdout: &str, pkg: &str) -> Option<String> {
    for line in stdout.lines() {
        let mut it = line.split_whitespace();
        let (Some(name), Some(ver)) = (it.next(), it.next()) else {
            continue;
        };
        if name != pkg {
            continue;
        }
        if let Some(v) = ver.strip_prefix('v') {
            return Some(v.to_string());
        }
    }
    None
}

/// 要求 Python 侧的安装手段至少有一个可用。
pub fn require_any_installer() -> Result<()> {
    if cmd::has("uv") {
        return Ok(());
    }
    bail!("未找到 uv（可先运行 `fundeploy dev uv install`）")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str) -> PipPkg {
        PipPkg::new(name, name)
    }

    #[test]
    fn spec_在不钉版本时就是包名() {
        assert_eq!(p("funread-api").spec(None), "funread-api");
        assert_eq!(p("funread-api").spec(Some("")), "funread-api");
    }

    #[test]
    fn spec_钉版本时用双等号且剥掉_v_前缀() {
        assert_eq!(
            p("funread-api").spec(Some("1.1.116")),
            "funread-api==1.1.116"
        );
        assert_eq!(
            p("funread-api").spec(Some("v1.1.116")),
            "funread-api==1.1.116"
        );
    }

    #[test]
    fn 显式_pip_强制走_pip_路线() {
        // 即使机器上有 uv，显式指定 pip 也不能改道——否则会在用户点名的
        // 那个环境之外另装一份。
        let pkg = p("foo").with_explicit_pip(Some("/opt/venv/bin/pip"));
        assert_eq!(pkg.mode(), Mode::Pip);
    }

    #[test]
    fn 空字符串的显式_pip_当作没给() {
        let pkg = p("foo").with_explicit_pip(Some(""));
        assert!(pkg.explicit_pip.is_none());
    }

    #[test]
    fn 识别_venv_和_uv_tool_解释器() {
        let dir = tempfile::tempdir().unwrap();
        let venv_py = dir.path().join("py312/bin/python3");
        std::fs::create_dir_all(venv_py.parent().unwrap()).unwrap();
        std::fs::write(dir.path().join("py312/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        assert!(is_venv_python(&venv_py));
        assert!(!is_uv_tool_python(&venv_py));

        let tool_py = dir.path().join("tool/bin/python3");
        std::fs::create_dir_all(tool_py.parent().unwrap()).unwrap();
        std::fs::write(dir.path().join("tool/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        std::fs::write(dir.path().join("tool/uv-receipt.toml"), "[tool]\n").unwrap();
        assert!(is_venv_python(&tool_py));
        assert!(is_uv_tool_python(&tool_py));

        let sys_py = dir.path().join("sys/bin/python3");
        std::fs::create_dir_all(sys_py.parent().unwrap()).unwrap();
        assert!(!is_venv_python(&sys_py));
        assert!(!is_uv_tool_python(&sys_py));
    }

    #[test]
    fn 解析绝对路径的_shebang() {
        assert_eq!(
            parse_shebang_python("#!/home/u/.local/share/uv/tools/funread-api/bin/python\n"),
            Some(PathBuf::from(
                "/home/u/.local/share/uv/tools/funread-api/bin/python"
            ))
        );
    }

    #[test]
    fn env_形式的_shebang_当探测失败() {
        // 它只说「去 PATH 找 python3」，而那个 python3 未必装了这个包。
        assert_eq!(parse_shebang_python("#!/usr/bin/env python3\n"), None);
    }

    #[test]
    fn 非_shebang_的首行返回_none() {
        assert_eq!(parse_shebang_python("import sys\n"), None);
        assert_eq!(parse_shebang_python(""), None);
        assert_eq!(parse_shebang_python("#!python\n"), None); // 不是绝对路径
    }

    #[test]
    fn shebang_末尾的回车被处理() {
        // Windows 换行写进来的脚本。
        assert_eq!(
            parse_shebang_python("#!/usr/bin/python3\r\n"),
            Some(PathBuf::from("/usr/bin/python3"))
        );
    }

    #[test]
    fn 解析_uv_tool_list() {
        let out = "funread-api v1.1.116\n- funread-api\nruff v0.6.1\n- ruff\n";
        assert_eq!(
            parse_uv_tool_list(out, "funread-api"),
            Some("1.1.116".into())
        );
        assert_eq!(parse_uv_tool_list(out, "ruff"), Some("0.6.1".into()));
    }

    #[test]
    fn uv_tool_list_里没有的包返回_none() {
        let out = "ruff v0.6.1\n- ruff\n";
        assert_eq!(parse_uv_tool_list(out, "funread-api"), None);
    }

    #[test]
    fn uv_tool_list_的可执行文件行不会被当成版本() {
        // `- funread-api` 这行第一列是 `-`，不该匹配到任何包名；
        // 若实现把它当版本行，会把 `funread-api` 的版本读成空。
        let out = "- funread-api\nfunread-api v1.1.116\n";
        assert_eq!(
            parse_uv_tool_list(out, "funread-api"),
            Some("1.1.116".into())
        );
        assert_eq!(parse_uv_tool_list(out, "-"), None);
    }

    #[test]
    fn uv_tool_list_空输出不会_panic() {
        assert_eq!(parse_uv_tool_list("", "foo"), None);
        assert_eq!(parse_uv_tool_list("\n\n", "foo"), None);
    }
}
