//! 同步 GitHub 组织里的技能仓库。
//!
//! 组织里名字带 `--` 的仓库才算技能仓库（命名约定是 `<领域>--<名字>`），别的
//! 一概不碰。每个仓库在本地占一个同名子目录。
//!
//! 同步完会把仓库里除 `.git` 之外的点目录递归删掉。`.github`、`.cursor`、
//! `.claude` 这些装的是**那个仓库自己开发时**的配置，跟着同步到本地之后，读技能
//! 的工具会把它们当成当前环境的配置来用。

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::common::{cmd, download, env, fs, par};
use crate::ui;

const DEFAULT_ORG: &str = "farfarfun-skills";
const MANAGED_MARKER: &str = ".git/fundeploy-skill";
const PER_PAGE: usize = 100;

/// 为自定义 API 设置上限，防止服务端重复返回最后一页。
const MAX_PAGES: usize = 50;

/// 删本地仓库时跳过确认的环境变量。
const ENV_RM_YES: &str = "FUNDEPLOY_SKILLS_RM_YES";

// ---------------------------------------------------------------- 配置

struct Conf {
    org: String,
    dir: PathBuf,
    api: String,
}

impl Conf {
    fn from_env() -> Result<Self> {
        let org = env::str_or("FUNDEPLOY_SKILLS_ORG", DEFAULT_ORG);
        if org.is_empty() || !org.chars().all(ok_char) {
            bail!("组织名里有不该有的字符: {org}");
        }
        // 目录默认跟着组织名走：指到另一个组织时，两边的仓库不该堆在同一个
        // 目录里互相覆盖。
        let dir = match env::opt("FUNDEPLOY_SKILLS_DIR") {
            Some(d) => env::expand_tilde(&d),
            None => env::home().join("workspace").join("github").join(&org),
        };
        let api = env::str_or(
            "FUNDEPLOY_SKILLS_API",
            &format!("https://api.github.com/orgs/{org}/repos"),
        );
        guard(&dir)?;
        Ok(Self { org, dir, api })
    }
}

/// 目标目录的安全闸。
///
/// 删除那条路会对这底下的目录做递归删除，而目录名来自环境变量。这道闸不是防
/// 攻击的——能设这个变量的人本来就能直接 `rm`——是防手滑：少打一级路径，或者
/// 变量展开成了空串，代价就是整台机器。
fn guard(dir: &Path) -> Result<()> {
    if !dir.is_absolute() {
        bail!("FUNDEPLOY_SKILLS_DIR 必须是绝对路径: {}", dir.display());
    }
    // 拒绝 `..` 并对最近已存在的祖先解析符号链接与 macOS firmlink。
    let real = fs::resolve_no_parent_dir(dir)?;
    let home = fs::unfirmlink(env::home().canonicalize().unwrap_or_else(|_| env::home()));
    if real == home {
        bail!("不能直接拿 $HOME 当目标目录: {}", real.display());
    }
    const SYSTEM: &[&str] = &[
        "/", "/bin", "/boot", "/dev", "/etc", "/home", "/lib", "/lib64", "/opt", "/proc", "/root",
        "/run", "/sbin", "/srv", "/sys", "/tmp", "/usr", "/var", "/Users",
    ];
    if SYSTEM.contains(&real.to_string_lossy().as_ref()) {
        bail!("不能拿系统目录当目标目录: {}", real.display());
    }
    // 组件数含根，所以 /a/b/c 是 4。层级太浅的多半是路径打漏了一段。
    if real.components().count() < 4 {
        bail!("目标目录至少要三层: {}", real.display());
    }
    Ok(())
}

fn ok_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

/// 技能仓库的命名约定：含 `--`，只用安全字符，不以点开头。
///
/// 字符集必须收紧，因为这个名字会直接拼进本地路径——组织里真要是有人建了个名字
/// 带 `/` 的仓库，同步就会写到目标目录外面去。
fn valid_repo(name: &str) -> bool {
    name.contains("--") && !name.starts_with('.') && name.chars().all(ok_char)
}

// ---------------------------------------------------------------- 远端

#[derive(Deserialize)]
struct Repo {
    name: String,
}

/// 一个远端技能仓库。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Remote {
    name: String,
    url: String,
}

fn fetch_remote(c: &Conf) -> Result<Vec<Remote>> {
    let mut names: Vec<String> = Vec::new();
    for page in 1..=MAX_PAGES {
        let url = format!("{}?type=public&page={page}&per_page={PER_PAGE}", c.api);
        let body =
            download::get_text(&url).with_context(|| format!("查询 {} 的技能仓库失败", c.org))?;
        let page_repos: Vec<Repo> = serde_json::from_str(&body)
            .with_context(|| format!("第 {page} 页返回的不是仓库列表"))?;

        let n = page_repos.len();
        names.extend(
            page_repos
                .into_iter()
                .map(|r| r.name)
                .filter(|n| valid_repo(n)),
        );
        // 不足一页就是到头了，比等一个空页少一次请求。
        if n < PER_PAGE {
            break;
        }
    }
    names.sort();
    names.dedup();
    Ok(names
        .into_iter()
        .map(|name| {
            let url = format!("https://github.com/{}/{name}.git", c.org);
            Remote { name, url }
        })
        .collect())
}

// ---------------------------------------------------------------- 状态

/// 对一个仓库做完之后的结局。
///
/// 「跳过」不是失败，所以它在 `Ok` 这一边：sync 一次处理二十几个仓库，其中一个
/// 的目录被别人占着不该让整条命令以非零退出。点名装一个的时候它才是失败——那个
/// 判断由调用方用 [`Did::into_result`] 做，而不是靠去匹配错误里的字。
#[derive(Debug, PartialEq, Eq)]
enum Did {
    Installed,
    Updated,
    Skipped(String),
}

impl Did {
    /// 「跳过」在点名操作单个仓库时算失败。
    fn into_result(self) -> Result<()> {
        match self {
            Did::Skipped(why) => bail!("{why}"),
            _ => Ok(()),
        }
    }
}

/// 一个技能仓库在本机的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// 本地没有。
    Missing,
    /// 装着，没有本地改动。
    Clean,
    /// 装着，有本地改动。
    Dirty,
    /// 同名的东西在，但不是我们装的：不是 git 仓库，或者 origin 指向别处，
    /// 又或者压根不是目录。
    Foreign,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            State::Missing => "未安装",
            State::Clean => "已安装",
            State::Dirty => "已安装，有改动",
            State::Foreign => "目录冲突",
        }
    }
}

struct Sync {
    conf: Conf,
    remote: Vec<Remote>,
}

impl Sync {
    fn open() -> Result<Self> {
        cmd::require("git", "先装 git。")?;
        let conf = Conf::from_env()?;
        let remote = fetch_remote(&conf)?;
        Ok(Self { conf, remote })
    }

    fn dir_of(&self, name: &str) -> PathBuf {
        self.conf.dir.join(name)
    }

    fn url_of(&self, name: &str) -> Option<&str> {
        self.remote
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.url.as_str())
    }

    /// 这个目录是不是我们装的那个仓库。
    ///
    /// 默认目录也常用来开发。只接管自己克隆且 origin 仍然匹配的副本，避免
    /// `reset --hard` 清掉同一 GitHub 仓库的开发工作区。
    fn managed(&self, name: &str) -> bool {
        let dir = self.dir_of(name);
        if !dir.join(MANAGED_MARKER).is_file() {
            return false;
        }
        let Ok(o) = cmd::try_run([
            "git",
            "-C",
            &dir.to_string_lossy(),
            "remote",
            "get-url",
            "origin",
        ]) else {
            return false;
        };
        if !o.success() {
            return false;
        }
        let origin = o.stdout.trim();
        if self.url_of(name) == Some(origin) {
            return true;
        }
        let actual = origin.strip_suffix(".git").unwrap_or(origin);
        let org = &self.conf.org;
        [
            format!("https://github.com/{org}/{name}"),
            format!("git@github.com:{org}/{name}"),
            format!("ssh://git@github.com/{org}/{name}"),
        ]
        .iter()
        .any(|e| e == actual)
    }

    fn state(&self, name: &str) -> State {
        let dir = self.dir_of(name);
        // symlink_metadata 不跟随符号链接：目录项要是一条指向别处的链接，
        // 后面那些 reset --hard / 递归删除动的就不是我们以为的地方。
        let Ok(md) = std::fs::symlink_metadata(&dir) else {
            return State::Missing;
        };
        if !md.is_dir() || !self.managed(name) {
            return State::Foreign;
        }
        if is_dirty(&dir) {
            State::Dirty
        } else {
            State::Clean
        }
    }

    /// 目标目录里已经装着的技能仓库（并发探测 `git remote get-url`，跳过 `skip` 里的名字）。
    fn local_excluding(&self, skip: &std::collections::HashSet<&str>) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(&self.conf.dir) else {
            return Vec::new();
        };
        let mut candidates: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| valid_repo(n) && !skip.contains(n.as_str()))
            .collect();
        candidates.sort();
        let flags = par::map(&candidates, par::JOBS, |n| self.managed(n));
        candidates
            .into_iter()
            .zip(flags)
            .filter_map(|(n, ok)| ok.then_some(n))
            .collect()
    }

    fn local(&self) -> Vec<String> {
        self.local_excluding(&std::collections::HashSet::new())
    }

    fn list(&self) -> Result<()> {
        println!(
            "远端 {} 个技能仓库，目标目录 {}",
            self.remote.len(),
            self.conf.dir.display()
        );
        // 状态并发问。每个仓库的 state() 要起一次 `git status --porcelain`，实测
        // 二十几个仓库串行就是两秒多——而这条命令只是「列一下」，人会盯着等。
        // 结果按输入顺序回来，所以打印顺序和远端列表完全一致。
        let states = par::map(&self.remote, par::JOBS, |r| self.state(&r.name));
        for (r, st) in self.remote.iter().zip(states) {
            println!("{}{}", ui::pad(st.label(), 18), r.name);
        }
        // 远端没有、本地还留着的也要报出来：跳过已在远端列表里查过的名字，避免重复跑 git。
        let remote_names: std::collections::HashSet<&str> =
            self.remote.iter().map(|r| r.name.as_str()).collect();
        let orphan = self.local_excluding(&remote_names);
        let dirty_flags = par::map(&orphan, par::JOBS, |n| is_dirty(&self.dir_of(n)));
        for (name, dirty) in orphan.into_iter().zip(dirty_flags) {
            let tail = if dirty {
                "仅本地，有改动"
            } else {
                "仅本地"
            };
            println!("{}{name}", ui::pad(tail, 18));
        }
        Ok(())
    }

    /// 跑一条 git。`quiet` 为真时捕获输出，失败时它会进错误里。
    ///
    /// 并发路径必须 quiet：八条 git 同时往终端上写，出来的东西没法看，而 git 的
    /// 进度条还会用回车重画当前行，交错之后连已经打出去的行也会被盖掉。单仓库的
    /// 命令走 false，让 git 自己的进度直通终端——那时候终端是它一个人的。
    fn git(&self, args: &[&str], quiet: bool) -> Result<()> {
        if quiet {
            // capture 失败时会把 stderr 末尾几行带进错误，所以 quiet 丢掉的只有
            // 成功时的噪音，不是诊断信息。
            cmd::capture(args).map(|_| ())
        } else {
            cmd::run(args)
        }
    }

    /// 把一个仓库拉到位：本地没有就 clone，已有就 fetch + reset。
    ///
    /// 返回干了哪件事，给调用方汇总用。这里不打印任何东西——并发跑的时候谁先打
    /// 完全看调度，报告由调用方按固定顺序出。
    ///
    /// 「目录被别人占着」用 [`Did::Skipped`] 而不是 `Err` 表达：对 sync 来说那是
    /// 预料之内的局面（人自己在那儿放了东西），不该让整条命令以非零退出；而对点名
    /// 装一个的命令来说它是失败。两种判断靠类型区分，不靠匹配错误里的字。
    fn pull_one(&self, name: &str, quiet: bool) -> Result<Did> {
        let url = self
            .url_of(name)
            .ok_or_else(|| anyhow::anyhow!("远端没有 {name}"))?
            .to_string();
        let dir = self.dir_of(name);
        // pull 不关心 Clean vs Dirty（都会 fetch + reset --hard），只判断存在性与归属，
        // 省掉每个仓库一次多余的 `git status --porcelain`。
        match std::fs::symlink_metadata(&dir) {
            Err(_) => {
                std::fs::create_dir_all(&self.conf.dir)
                    .with_context(|| format!("建目录失败: {}", self.conf.dir.display()))?;
                // --depth 1：技能仓库要的是内容，历史是纯粹的下载量。
                self.git(
                    &["git", "clone", "--depth", "1", &url, &dir.to_string_lossy()],
                    quiet,
                )?;
                std::fs::write(dir.join(MANAGED_MARKER), b"")?;
                strip_dot_dirs(&dir)?;
                Ok(Did::Installed)
            }
            Ok(md) if !md.is_dir() || !self.managed(name) => Ok(Did::Skipped(format!(
                "{} 已存在且不由 fundeploy 管理，已保留。可用 FUNDEPLOY_SKILLS_DIR 指定新目录。",
                dir.display()
            ))),
            Ok(_) => {
                let d = dir.to_string_lossy().into_owned();
                // 本地改动会被覆盖，这是这条命令说好的语义：技能仓库是只读的消费
                // 端，真要改就去上游改。
                //
                // fetch 带 --depth 1：clone 时是浅的，fetch 不说深度的话会把整部
                // 历史拉回来，仓库越同步越大。
                self.git(
                    &[
                        "git", "-C", &d, "fetch", "--force", "--prune", "--depth", "1", "origin",
                        "HEAD",
                    ],
                    quiet,
                )?;
                self.git(&["git", "-C", &d, "reset", "--hard", "FETCH_HEAD"], quiet)?;
                self.git(&["git", "-C", &d, "clean", "-ffdx"], quiet)?;
                strip_dot_dirs(&dir)?;
                Ok(Did::Updated)
            }
        }
    }

    fn install_one(&self, name: &str) -> Result<()> {
        if matches!(self.state(name), State::Clean | State::Dirty) {
            ui::info(format!("{name} 已经装着了，跳过。"));
            return Ok(());
        }
        ui::step(format!("装 {name}"));
        self.pull_one(name, false)?.into_result()
    }

    fn update_one(&self, name: &str) -> Result<()> {
        if self.url_of(name).is_none() {
            bail!("远端没有 {name}");
        }
        if self.state(name) == State::Missing {
            bail!("{name} 还没装，先 install。");
        }
        ui::step(format!("更新 {name}"));
        self.pull_one(name, false)?.into_result()
    }

    fn remove_one(&self, name: &str) -> Result<()> {
        let dir = self.dir_of(name);
        match self.state(name) {
            State::Missing => {
                ui::info(format!("{name} 本来就没装。"));
                return Ok(());
            }
            State::Foreign => bail!("{} 不由 fundeploy 管理，已保留。", dir.display()),
            State::Dirty => bail!(
                "{name} 有本地改动，没删。先 `git -C {} status` 看一眼。",
                dir.display()
            ),
            State::Clean => {}
        }
        ui::step(format!("删 {name}"));
        std::fs::remove_dir_all(&dir).with_context(|| format!("删不掉 {}", dir.display()))
    }

    /// 装上缺的、更新已有的。
    ///
    /// 每个仓库都要一次独立的 git 网络往返，并发执行可减少等待。
    ///
    /// 输出不随完成顺序走：各仓库的 git 输出被捕获（见 [`Self::git`]），报告按远端
    /// 列表的固定顺序出。并发跑却想保留逐行进度的话，拿到的是八条 git 的进度条互相
    /// 覆盖，比没有还糟。
    fn sync(&self) -> Result<()> {
        let results = par::map(&self.remote, par::JOBS, |r| self.pull_one(&r.name, true));

        let (mut added, mut updated, mut skipped) = (0, 0, 0);
        let mut failed: Vec<String> = Vec::new();
        for (r, res) in self.remote.iter().zip(results) {
            match res {
                Ok(Did::Installed) => {
                    ui::step(format!("装 {}", r.name));
                    added += 1;
                }
                Ok(Did::Updated) => {
                    ui::step(format!("更新 {}", r.name));
                    updated += 1;
                }
                Ok(Did::Skipped(why)) => {
                    ui::warn(format!("跳过 {}：{why}", r.name));
                    skipped += 1;
                }
                Err(e) => {
                    // 一个仓库失败不该把剩下几十个也带停：这条命令的价值就在于
                    // 一次把全部拉齐，中途退出等于每次都得从头再来一遍。
                    ui::warn(format!("{} 失败：{e}", r.name));
                    failed.push(r.name.clone());
                }
            }
        }
        ui::blank();
        ui::ok(format!(
            "装了 {added} 个，更新 {updated} 个，跳过 {skipped} 个。"
        ));
        if !failed.is_empty() {
            bail!("有 {} 个没弄成：{}", failed.len(), failed.join("、"));
        }
        Ok(())
    }

    fn remove_all(&self, yes: bool) -> Result<()> {
        let names = self.local();
        if names.is_empty() {
            ui::info("本地一个技能仓库都没有。");
            return Ok(());
        }
        for n in &names {
            println!("  {n}");
        }
        if !yes {
            ui::confirm_destructive(
                &format!("要删掉上面这 {} 个仓库吗", names.len()),
                ENV_RM_YES,
            )?;
        }
        let mut failed = Vec::new();
        for n in &names {
            if let Err(e) = self.remove_one(n) {
                ui::warn(e.to_string());
                failed.push(n.clone());
            }
        }
        if !failed.is_empty() {
            bail!("有 {} 个没删掉：{}", failed.len(), failed.join("、"));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- 工作区

/// 这个仓库有没有本地改动。
///
/// 我们自己删掉的点目录不算。同步的最后一步就是把除 `.git` 之外的点目录删干净，
/// 而它们多半是被 git 跟踪着的（`.github/workflows` 几乎人手一份），于是
/// `git status` 从同步完成的那一刻起就一直挂着一片 deleted。照它判，仓库永远是
/// 「有改动」，删除永远被拒——装上去就再也删不掉了。
fn is_dirty(dir: &Path) -> bool {
    let Ok(o) = cmd::try_run(["git", "-C", &dir.to_string_lossy(), "status", "--porcelain"]) else {
        // 跑不了 git status 时保守判脏，避免把损坏或无权限的仓库误删。
        return true;
    };
    if !o.success() {
        return true;
    }
    o.stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .any(|l| !is_our_removal(l))
}

/// `status --porcelain` 的这一行是不是我们删点目录留下的。
fn is_our_removal(line: &str) -> bool {
    // 格式是「XY 路径」：X 是暂存区状态，Y 是工作区状态。我们只动工作区，所以
    // 必须恰好是 ` D`；已经暂存的删除（`D `）是人自己下的手，得算改动。
    let Some(path) = line.strip_prefix(" D ") else {
        return false;
    };
    // 路径里有特殊字符时 git 会加引号转义。认不出来就当是人改的——判错的方向是
    // 「拒绝删除」，比误删安全。
    let path = path.trim();
    if path.starts_with('"') {
        return false;
    }
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop(); // 最后一段是文件名，点文件不在我们的清理范围里
    parts.iter().any(|p| p.starts_with('.'))
}

/// 递归删掉仓库里除 `.git` 之外的点目录。
///
/// 全程不跟随符号链接：跟进去就可能走出这个仓库，在别人的目录里删东西。
fn strip_dot_dirs(root: &Path) -> Result<()> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("读不了 {}", dir.display())),
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(ft) = entry.file_type() else { continue };

            if name.starts_with('.') {
                if name == ".git" {
                    continue;
                }
                if ft.is_symlink() {
                    // 删链接本身，不碰它指向的东西。
                    std::fs::remove_file(&path)
                        .with_context(|| format!("删不掉 {}", path.display()))?;
                } else if ft.is_dir() {
                    std::fs::remove_dir_all(&path)
                        .with_context(|| format!("删不掉 {}", path.display()))?;
                }
                // 点文件（.gitignore 之类）留着，它们不会被当成环境配置读。
                continue;
            }
            if ft.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- 入口

pub fn list() -> Result<()> {
    Sync::open()?.list()
}

pub fn sync() -> Result<()> {
    let s = Sync::open()?;
    s.list()?;
    ui::blank();
    s.sync()
}

pub fn install(name: &str) -> Result<()> {
    Sync::open()?.install_one(name)
}

pub fn update(name: &str) -> Result<()> {
    Sync::open()?.update_one(name)
}

pub fn remove(name: Option<&str>, all: bool, yes: bool) -> Result<()> {
    let s = Sync::open()?;
    match (name, all) {
        (Some(n), _) => s.remove_one(n),
        (None, true) => s.remove_all(yes),
        (None, false) => bail!("给个仓库名，或者用 --all 删全部。"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::fs::unfirmlink;

    #[test]
    fn 只认带两道杠的仓库名() {
        assert!(valid_repo("web--react"));
        assert!(valid_repo("a--b.c_d-e"));
        assert!(!valid_repo("plain"));
        assert!(!valid_repo("one-dash"));
    }

    #[test]
    fn 仓库名里的怪字符一律不认() {
        // 这个名字会被拼进本地路径，放行 / 等于让远端决定往哪儿写。
        assert!(!valid_repo("a--b/../../etc"));
        assert!(!valid_repo("../--.."));
        assert!(!valid_repo("a--b c"));
        assert!(!valid_repo("a--b;rm"));
        assert!(!valid_repo(".hidden--x"));
        assert!(!valid_repo(""));
    }

    #[test]
    fn 目标目录的闸拦得住手滑() {
        assert!(guard(Path::new("relative/path")).is_err());
        assert!(guard(Path::new("/")).is_err());
        assert!(guard(Path::new("/usr")).is_err());
        assert!(guard(Path::new("/home")).is_err());
        assert!(guard(Path::new("/a/b")).is_err(), "两层就该拦下");
        assert!(guard(&env::home()).is_err(), "$HOME 本身不能当目标");
        assert!(guard(Path::new("/a/b/c")).is_ok());
    }

    #[test]
    fn 系统目录名单不被_macos_的_firmlink_绕过() {
        // Mac 上 canonicalize("/home") 给的是 /System/Volumes/Data/home，
        // 照原样比名单就全放行了。这里直接验还原那一步，Linux 上也跑得到。
        assert_eq!(
            unfirmlink("/System/Volumes/Data/home".into()),
            Path::new("/home")
        );
        assert_eq!(
            unfirmlink("/System/Volumes/Data/Users/x".into()),
            Path::new("/Users/x")
        );
        assert_eq!(unfirmlink("/home/x".into()), Path::new("/home/x"));
        // 前缀只在整段匹配时才算，不能被名字开头像它的目录骗过去。
        assert_eq!(
            unfirmlink("/System/Volumes/Datum/x".into()),
            Path::new("/System/Volumes/Datum/x")
        );
    }

    #[test]
    fn 我们自己删的点目录不算本地改动() {
        // 同步的最后一步会删掉这些被跟踪的点目录，照搬 git status 的话仓库
        // 从此永远是「有改动」，删除永远被拒。
        assert!(is_our_removal(" D .github/workflows/ci.yml"));
        assert!(is_our_removal(" D nested/.cursor/rules"));
        assert!(!is_our_removal(" D README.md"), "普通文件被删是人干的");
        assert!(!is_our_removal(" D .gitignore"), "点文件我们不删");
        assert!(!is_our_removal("D  .github/x"), "暂存过的删除是人干的");
        assert!(!is_our_removal(" M .github/x"));
        assert!(!is_our_removal("?? .github/x"));
        assert!(!is_our_removal(r#" D ".github/带空格 的"#));
    }

    #[test]
    fn 点目录删光_点文件和_git_留着() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        for sub in [
            ".github/workflows",
            ".git/info",
            "nested/.cursor",
            "nested/keep",
        ] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
            std::fs::write(root.join(sub).join("f"), "x").unwrap();
        }
        std::fs::write(root.join(".gitignore"), "x").unwrap();

        strip_dot_dirs(root).unwrap();

        assert!(!root.join(".github").exists());
        assert!(!root.join("nested/.cursor").exists());
        assert!(root.join(".git/info/f").exists(), ".git 不能动");
        assert!(root.join(".gitignore").exists(), "点文件不在清理范围");
        assert!(root.join("nested/keep/f").exists());
    }

    #[test]
    fn 点链接只删链接本身_不碰目标() {
        let d = tempfile::tempdir().unwrap();
        let outside = d.path().join("outside");
        std::fs::create_dir_all(outside.join("precious")).unwrap();
        std::fs::write(outside.join("precious/f"), "x").unwrap();

        let repo = d.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join(".link")).unwrap();

        strip_dot_dirs(&repo).unwrap();

        assert!(!repo.join(".link").exists(), "链接本身该删掉");
        assert!(outside.join("precious/f").exists(), "链接指向的东西不能动");
    }

    #[test]
    fn 不顺着普通目录的符号链接走出仓库() {
        // 跟进去就会在别人的目录里删点目录。
        let d = tempfile::tempdir().unwrap();
        let outside = d.path().join("outside");
        std::fs::create_dir_all(outside.join(".secret")).unwrap();

        let repo = d.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("plain")).unwrap();

        strip_dot_dirs(&repo).unwrap();

        assert!(outside.join(".secret").exists(), "不该走到仓库外面去");
    }

    /// 造一个「远端」裸仓库和一份 Sync，整套流程不碰网络。
    fn 搭台() -> (tempfile::TempDir, Sync, String) {
        let d = tempfile::tempdir().unwrap();
        let name = "demo--skills".to_string();
        let upstream = d.path().join("upstream.git");
        let seed = d.path().join("seed");

        let up = upstream.to_string_lossy().into_owned();
        let sd = seed.to_string_lossy().into_owned();
        cmd::run(["git", "init", "-q", "--bare", "-b", "main", &up]).unwrap();
        cmd::run(["git", "init", "-q", "-b", "main", &sd]).unwrap();
        for (k, v) in [("user.name", "t"), ("user.email", "t@e.com")] {
            cmd::run(["git", "-C", &sd, "config", k, v]).unwrap();
        }
        std::fs::create_dir_all(seed.join(".github/workflows")).unwrap();
        std::fs::write(seed.join(".github/workflows/ci.yml"), "x").unwrap();
        std::fs::write(seed.join("version"), "one\n").unwrap();
        cmd::run(["git", "-C", &sd, "add", "."]).unwrap();
        cmd::run(["git", "-C", &sd, "commit", "-qm", "one"]).unwrap();
        cmd::run(["git", "-C", &sd, "remote", "add", "origin", &up]).unwrap();
        cmd::run(["git", "-C", &sd, "push", "-q", "-u", "origin", "main"]).unwrap();

        // 目标目录要够深，否则被 guard 拦下。
        let target = d.path().join("a").join("b").join("repos");
        let s = Sync {
            conf: Conf {
                org: "testorg".into(),
                dir: target,
                api: String::new(),
            },
            remote: vec![Remote {
                name: name.clone(),
                url: up,
            }],
        };
        (d, s, name)
    }

    fn 改上游(d: &Path, text: &str) {
        let sd = d.join("seed").to_string_lossy().into_owned();
        std::fs::write(d.join("seed/version"), text).unwrap();
        cmd::run(["git", "-C", &sd, "commit", "-qam", "next"]).unwrap();
        cmd::run(["git", "-C", &sd, "push", "-q", "-u", "origin", "main"]).unwrap();
    }

    #[test]
    fn 装完就该是干净的() {
        let (_d, s, name) = 搭台();
        assert_eq!(s.state(&name), State::Missing);
        s.install_one(&name).unwrap();

        assert!(!s.dir_of(&name).join(".github").exists(), "点目录该被清掉");
        assert!(s.dir_of(&name).join("version").exists());
        // 清点目录留下一片 deleted，照搬 git status 这里就会是 Dirty，
        // 然后这个仓库再也删不掉。
        assert_eq!(s.state(&name), State::Clean);
    }

    #[test]
    fn 更新会把本地改动覆盖掉() {
        let (d, s, name) = 搭台();
        s.install_one(&name).unwrap();
        let repo = s.dir_of(&name);
        std::fs::write(repo.join("version"), "local\n").unwrap();
        std::fs::write(repo.join("untracked"), "x").unwrap();
        assert_eq!(s.state(&name), State::Dirty);

        改上游(d.path(), "two\n");
        s.update_one(&name).unwrap();

        assert_eq!(
            std::fs::read_to_string(repo.join("version")).unwrap(),
            "two\n"
        );
        assert!(!repo.join("untracked").exists(), "clean -ffdx 该清掉它");
        assert!(!repo.join(".github").exists(), "更新完也要清点目录");
        assert_eq!(s.state(&name), State::Clean);
    }

    #[test]
    fn 本地另有提交也会被拉回远端的版本() {
        let (d, s, name) = 搭台();
        s.install_one(&name).unwrap();
        let repo = s.dir_of(&name).to_string_lossy().into_owned();
        std::fs::write(s.dir_of(&name).join("version"), "mine\n").unwrap();
        cmd::run([
            "git",
            "-C",
            &repo,
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e.com",
            "commit",
            "-qam",
            "mine",
        ])
        .unwrap();

        改上游(d.path(), "three\n");
        s.update_one(&name).unwrap();

        assert_eq!(
            std::fs::read_to_string(s.dir_of(&name).join("version")).unwrap(),
            "three\n"
        );
    }

    #[test]
    fn 有改动的仓库拒绝删除_干净的能删() {
        let (_d, s, name) = 搭台();
        s.install_one(&name).unwrap();
        std::fs::write(s.dir_of(&name).join("version"), "dirty\n").unwrap();
        assert!(s.remove_one(&name).is_err(), "有改动不能删");
        assert!(s.dir_of(&name).exists());

        std::fs::write(s.dir_of(&name).join("version"), "one\n").unwrap();
        s.remove_one(&name).unwrap();
        assert!(!s.dir_of(&name).exists());
    }

    #[test]
    fn 只管理自己克隆且来源匹配的技能仓库() {
        let (_d, s, name) = 搭台();
        s.install_one(&name).unwrap();
        let dir = s.dir_of(&name);
        let p = dir.to_string_lossy().into_owned();
        for (origin, state) in [
            (
                "https://example.com/testorg/demo--skills.git",
                State::Foreign,
            ),
            ("https://github.com/other/demo--skills.git", State::Foreign),
            (
                "https://github.com/testorg/demo--skills.git.git",
                State::Foreign,
            ),
            ("git@github.com:testorg/demo--skills.git", State::Clean),
            ("ssh://git@github.com/testorg/demo--skills", State::Clean),
            ("https://github.com/testorg/demo--skills.git", State::Clean),
        ] {
            cmd::run(["git", "-C", &p, "remote", "set-url", "origin", origin]).unwrap();
            assert_eq!(s.state(&name), state, "{origin}");
        }

        // 手工克隆的同一仓库也不能接管。
        std::fs::remove_file(dir.join(MANAGED_MARKER)).unwrap();
        assert_eq!(s.state(&name), State::Foreign);
        // 三条写操作都必须停手，否则洗掉的是别人的东西。
        assert!(s.install_one(&name).is_err());
        assert!(s.update_one(&name).is_err());
        assert!(s.remove_one(&name).is_err());
        assert!(dir.join(".git").exists());
    }

    #[test]
    fn 指向别处的符号链接不算已安装() {
        let (_d, s, name) = 搭台();
        std::fs::create_dir_all(&s.conf.dir).unwrap();
        std::os::unix::fs::symlink("/etc", s.dir_of(&name)).unwrap();
        assert_eq!(s.state(&name), State::Foreign);
        assert!(s.remove_one(&name).is_err(), "绝不能对着链接做递归删除");
    }

    #[test]
    fn sync_把缺的装上_已有的更新() {
        let (d, s, name) = 搭台();
        s.sync().unwrap();
        assert_eq!(s.state(&name), State::Clean);

        改上游(d.path(), "four\n");
        s.sync().unwrap();
        assert_eq!(
            std::fs::read_to_string(s.dir_of(&name).join("version")).unwrap(),
            "four\n"
        );
    }

    #[test]
    fn 只扫得到受管的本地仓库() {
        let (_d, s, name) = 搭台();
        s.install_one(&name).unwrap();
        std::fs::create_dir_all(s.conf.dir.join("not--managed")).unwrap();
        std::fs::create_dir_all(s.conf.dir.join("nodashes")).unwrap();
        assert_eq!(s.local(), vec![name]);
    }
}
