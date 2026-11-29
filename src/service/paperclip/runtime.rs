//! Paperclip 运行时：官方服务管理器探测、健康检查、embedded PostgreSQL 收尾与
//! fundeploy 后台托管。

use super::*;

/// 官方 `service status --json` 的判读。
pub(super) struct Supervisor {
    /// 有没有可用的服务管理器。`None` 表示问不出来——那时候不猜，让官方命令自己报错。
    pub(super) available: Option<bool>,
    pub(super) pid: Option<i32>,
    /// 服务在服务管理器眼里的状态。launchd 给 `running` / `loaded`，job 没加载时
    /// （`launchctl print` 失败）这个字段根本不存在；systemd 给的是 ActiveState。
    pub(super) detail: Option<String>,
    pub(super) message: String,
}

impl Supervisor {
    pub(super) fn reason(&self) -> String {
        if self.message.is_empty() {
            "没检测到可用的服务管理器".to_string()
        } else {
            self.message.clone()
        }
    }
}

impl Paperclip {
    // ------------------------------------------------------- 官方服务管理器

    pub(super) fn supervisor(&self) -> Supervisor {
        let Some(v) = self.json(&["service", "status", "--json"]) else {
            return Supervisor {
                available: None,
                pid: None,
                detail: None,
                message: String::new(),
            };
        };
        Supervisor {
            // 只有明确的 supported:false 才算「没有」。字段缺失说明是旧版本或换了
            // 格式，那种情况下走官方路径、让它自己报错，比我们猜一个强。
            available: Some(v["supported"].as_bool() != Some(false)),
            pid: v["pid"]
                .as_i64()
                .and_then(|p| i32::try_from(p).ok())
                .filter(|p| *p > 0),
            detail: v["detail"].as_str().map(str::to_string),
            message: v["message"]
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        }
    }

    /// 官方 supervisor 不可用时，该不该由 fundeploy 接管。
    pub(super) fn require_fallback(&self, sup: &Supervisor) -> Result<()> {
        if self.fallback {
            return Ok(());
        }
        bail!(
            "{}（PAPERCLIP_FALLBACK=off）\n\
             可选: `fundeploy service paperclip run` 前台跑，或在有登录会话的 shell 里执行 \
             `fundeploy service paperclip service-install --enable-linger`",
            sup.reason()
        )
    }

    // ------------------------------------------------------------ 端口与健康

    /// 一次健康探测：数据库端口（embedded 时）、服务端口、`/api/health` 都通。
    ///
    /// 刻意用裸 HTTP 而不是官方 `paperclipai health`：后者每次都要起一个 node 进程
    /// 加载整个 CLI bundle，按秒轮询最多 180 次扛不住。`health` 作为用户命令另给。
    fn healthy(&self, cfg: &Config) -> bool {
        if cfg.embedded_pg && !port::is_listening("127.0.0.1", cfg.pg_port) {
            return false;
        }
        port::is_listening(&cfg.host, cfg.port) && health_endpoint_ok(cfg)
    }

    /// 等端口和 `/api/health` 就绪。超时或被盯住的进程提前退出时返回 false。
    ///
    /// 首探就通过时一声不吭：升级编排里 start 已经等过一轮，再打一遍只是噪音。
    pub(super) fn wait_healthy(
        &self,
        cfg: &Config,
        timeout: Duration,
        watch_pid: Option<i32>,
    ) -> bool {
        if self.healthy(cfg) {
            return true;
        }
        let mut targets = format!("Paperclip {} 和 /api/health", cfg.port);
        if cfg.embedded_pg {
            targets = format!("PostgreSQL {}、{targets}", cfg.pg_port);
        }
        ui::step(format!("检查 {targets}（最长 {} 秒）", timeout.as_secs()));

        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(pid) = watch_pid {
                if !proc::is_alive(pid) {
                    return self.healthy(cfg);
                }
            }
            std::thread::sleep(Duration::from_secs(1));
            if self.healthy(cfg) {
                return true;
            }
        }
        false
    }

    /// 收掉 embedded PostgreSQL。
    ///
    /// 它是服务的子进程，但托管进程被收掉之后它可能变成孤儿继续占着端口，换 payload
    /// 或重启时就会失败。所有平台都要收，不是 macOS 专属。
    ///
    /// 停不下来就停手，不升级成 SIGKILL：那会让下次启动走一轮 WAL 崩溃恢复，不该由
    /// 一条 upgrade 顺手触发。
    pub(super) fn stop_embedded_pg(&self, cfg: &Config) -> Result<()> {
        let Some(pid) = postmaster_pid(&cfg.pg_dir.join("postmaster.pid")) else {
            return Ok(());
        };
        if !proc::is_alive(pid) {
            return Ok(());
        }
        if let Some(reason) = proc::protected(pid) {
            bail!("postmaster.pid 记录的 PID {pid} {reason}，已中止");
        }
        // 认准再动手：PID 会被复用，这个文件可能是上次崩溃留下的。
        let cmdline = process_cmdline(pid).unwrap_or_default();
        let dir = cfg.pg_dir.display().to_string();
        let canon = cfg
            .pg_dir
            .canonicalize()
            .ok()
            .map(|p| p.display().to_string());
        let matches_dir = |d: &str| {
            cmdline
                .split_whitespace()
                .any(|tok| tok == d || tok.ends_with(&format!("={d}")))
        };
        if !cmdline.contains("postgres")
            || !(matches_dir(&dir) || canon.as_deref().is_some_and(matches_dir))
        {
            bail!("PID {pid} 跑的不是 {dir} 的 PostgreSQL，没有动它");
        }

        ui::step(format!("停止 embedded PostgreSQL（PID {pid}）"));
        proc::term(pid);
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if !proc::is_alive(pid) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        bail!("embedded PostgreSQL 在 30 秒内没停下来，升级中止")
    }

    // ------------------------------------------------------- fundeploy 托管

    /// 判断一个进程是否属于本实例托管的 Paperclip（即使 PID 文件已删除也能靠环境变量认出）。
    fn owns_process(&self, pid: i32) -> bool {
        if proc::protected(pid).is_some() {
            return false;
        }
        let program = self.cli_path().unwrap_or_else(|| self.global_cli_path());
        proc::managed_process(pid, &self.pid_file(), &program) == Some(true)
    }

    /// fundeploy 托管的那个进程的 PID；没在跑返回 None。
    pub(super) fn fallback_pid(&self) -> Option<i32> {
        let pid = proc::read_pid_file(&self.pid_file())?;
        (proc::is_alive(pid) && self.owns_process(pid)).then_some(pid)
    }

    pub(super) fn start_fallback(&self, cfg: &Config, reason: &str) -> Result<()> {
        let bin = self.require_cli()?;
        if let Some(pid) = self.fallback_pid() {
            ui::info(format!(
                "Paperclip 已由 fundeploy 在后台运行（PID {pid}，日志 {}）。",
                self.log_file.display()
            ));
            return Ok(());
        }
        // 端口上已经有别的进程（比如一个 `run` 起的前台实例）时再起一个，只会抢不到
        // 端口后自己退出，白留一份 PID 文件。
        if port::is_listening(&cfg.host, cfg.port) {
            match port::listener_pid(cfg.port) {
                Some(other) => bail!(
                    "端口 {} 已被 PID {other} 占着（可能是 `fundeploy service paperclip run` 的前台实例），先停掉再试",
                    cfg.port
                ),
                None => bail!(
                    "端口 {} 已经有人在听（查不到 PID，多半属于别的用户），先腾出来再试",
                    cfg.port
                ),
            }
        }

        let mut spawn_env = self.cli_env(cfg);
        spawn_env.extend(self.node_env()?);
        spawn_env.push((
            "FUNDEPLOY_SERVICE_PID_FILE".into(),
            Some(self.pid_file().display().to_string()),
        ));
        // 刻意不设 PAPERCLIP_SERVICE_MANAGED=1：它只用来让 run 跳过「同实例已在
        // supervisor 下运行」的检查，而这里恰好要保留那层保护。

        ui::step(reason);
        ui::step(format!(
            "改由 fundeploy 托管后台进程；PID {}，日志 {}",
            self.pid_file().display(),
            self.log_file.display()
        ));

        let argv = [
            bin.display().to_string(),
            "run".to_string(),
            "--instance".to_string(),
            self.instance.clone(),
        ];
        // cwd 对齐官方单元的 WorkingDirectory=%h：别让服务继承调用者的目录，否则
        // agent 的 fallback cwd 会随在哪儿执行 start 而变。
        let pid = proc::spawn_detached(&argv, &env::home(), &spawn_env, &self.log_file)?;
        proc::write_pid_file(&self.pid_file(), pid)?;

        if self.wait_healthy(cfg, self.start_timeout, Some(pid)) {
            ui::ok(format!(
                "Paperclip 已启动（PID {pid}，{}），健康检查通过。",
                port::http_url(&cfg.host, cfg.port)
            ));
            return Ok(());
        }

        if !proc::is_alive(pid) {
            let _ = std::fs::remove_file(self.pid_file());
            ui::warn("进程已经退出，日志末尾：");
            print_tail(&self.log_file, 40);
            bail!(
                "Paperclip 启动失败（完整日志: {}）",
                self.log_file.display()
            );
        }
        ui::warn(format!("进程还在（PID {pid}），日志末尾："));
        print_tail(&self.log_file, 40);
        bail!(
            "Paperclip 没在 {} 秒内通过健康检查（用 status / logs 确认，stop 停止）",
            self.start_timeout.as_secs()
        )
    }

    /// 停掉 fundeploy 托管的进程并清掉 PID 文件。返回有没有真停掉一个进程。
    ///
    /// `quiet`：没东西可停时不出声，供官方 stop 之后的收尾调用——那条路径已经有输出了。
    pub(super) fn stop_fallback(&self, quiet: bool) -> Result<bool> {
        let path = self.pid_file();
        let stopped = proc::stop_owned_pid_file(&path, self.stop_timeout, true, |pid| {
            self.fallback_pid() == Some(pid)
        })?;
        if !quiet {
            if stopped {
                ui::ok("已停止 PID 文件记录的 Paperclip 进程。");
            } else {
                ui::info("Paperclip 没有 fundeploy 托管的进程。");
            }
        }
        Ok(stopped)
    }

    pub(super) fn ensure_port_free(&self) -> Result<()> {
        let cfg = self.config();
        // 用 owns_process 而不是 fallback_pid()：stop_fallback 刚删掉 PID 文件，
        // 靠环境变量里的 FUNDEPLOY_SERVICE_PID_FILE 仍能认出残留子进程。
        crate::service::force_free_port("Paperclip", &cfg.host, cfg.port, |pid| {
            self.owns_process(pid)
        })
    }

    /// 官方 `service stop` 报错之后，判断这是不是「本来就停着」。
    ///
    /// 停着的服务再停一次该是个 no-op，但官方 stop 把服务管理器的原始错误直接升成了
    /// 失败：launchd 后端的 `stop()` 是一句裸的 `launchctl bootout`，job 没加载时它以
    /// ESRCH(3) 退出（`Boot-out failed: 3: No such process`），而同一个 bootout 在官方
    /// 的 install / uninstall 里都带着 `.catch()`，只有 stop 没有；systemd 后端的
    /// `systemctl --user stop` 对没加载的单元同样非零退出。
    ///
    /// 只有核实过才能说「已经停了」——真停不下来（没权限、卡在退出中、job 还加载着会
    /// 被 KeepAlive 拉回来）必须保留失败语义，否则又是一次假成功。
    ///
    /// 不过报失败之前先动一次手：端口上还坐着东西就按端口把它收掉（见
    /// [`crate::service::force_free_port`]），这跟三族服务的 stop 收尾是同一套做法。
    pub(super) fn confirm_stopped(&self, code: i32, reaped: bool) -> Result<()> {
        let cfg = self.config();
        let sup = self.supervisor();
        let listening = port::is_listening(&cfg.host, cfg.port);
        if let Some(evidence) = still_running(&sup, listening, cfg.port) {
            ui::warn(format!("官方 stop 没把它停下来：{evidence}"));
            // 只按端口强停，不去碰服务管理器里那个 PID：那条进程有 KeepAlive 守着，
            // 杀掉只会被立刻拉起来，把「停不下来」变成更难看的「停了又起」。
            crate::service::force_free_port("Paperclip", &cfg.host, cfg.port, |pid| {
                self.owns_process(pid)
            })?;

            // 重新问一遍状态：强停可能已经解决问题，也可能根本没碰到真正的占用者。
            let sup = self.supervisor();
            let listening = port::is_listening(&cfg.host, cfg.port);
            if let Some(evidence) = still_running(&sup, listening, cfg.port) {
                bail!("paperclipai service stop 失败（退出码 {code}），强停也没解决：{evidence}");
            }
            ui::ok("已强制停止 Paperclip（官方 stop 没停下来，按端口收的）。");
            return Ok(());
        }
        ui::ok(if reaped {
            "已停止 fundeploy 托管的 Paperclip。"
        } else {
            "Paperclip 本来就没在跑，不用停。"
        });
        ui::hint(format!(
            "上面官方 service stop 的报错（退出码 {code}）不改变结果：服务管理器里没有在跑的实例，\
             端口 {} 也没人在听。服务没加载时 launchctl bootout / systemctl stop 报的就是这种错，\
             官方 stop 没把它当成 no-op。",
            cfg.port
        ));
        Ok(())
    }

    pub(super) fn status_fallback(&self, cfg: &Config, supervisor_unavailable: Option<&str>) {
        let listening = port::is_listening(&cfg.host, cfg.port);
        let healthy = health_endpoint_ok(cfg);
        let mut card = ui::Card::new("Paperclip");

        let (pst, ptext) = match self.fallback_pid() {
            Some(pid) => (ui::State::Up, format!("运行中 · PID {pid}")),
            // PID 文件还在但进程没了：和「本来就没跑」不是一回事，后者不用清理。
            None if self.pid_file().exists() => {
                (ui::State::Down, "没在运行 · PID 文件已失效".to_string())
            }
            None => (ui::State::Idle, "没在运行".to_string()),
        };
        card = card.row_state("fundeploy 托管", pst, ptext);

        card = match self.installed_version() {
            Some(v) => card.row("版本", v),
            None => card.row_state("版本", ui::State::Idle, "未安装"),
        };
        card = card.row_state(
            format!("端口 {}", cfg.port),
            if listening {
                ui::State::Up
            } else {
                ui::State::Idle
            },
            yes_no(listening, "监听中", "没监听"),
        );
        // 端口在听但健康检查不过，是「起来了又崩在里面」——这个组合最该被看见，
        // 所以单独标红，而不是跟「没在跑」一个成色。
        let hst = match (listening, healthy) {
            (_, true) => ui::State::Up,
            (true, false) => ui::State::Down,
            (false, false) => ui::State::Idle,
        };
        card = card.row_state("健康检查", hst, yes_no(healthy, "通过", "不通过"));
        if let Some(why) = supervisor_unavailable {
            card = card
                .row_state("官方管理器", ui::State::Idle, "不可用")
                .note(why);
        }

        let badge = match (listening, healthy) {
            (true, true) => (ui::State::Up, "在运行"),
            (true, false) => (ui::State::Partial, "端口在听，健康检查不过"),
            _ => (ui::State::Idle, "未运行"),
        };
        card.badge(badge.0, badge.1).print();

        // 这两条都比框里任何字段长，摆框外免得把卡片撑到满屏或者被省略成认不出。
        ui::hint(format!(
            "健康检查 http://{}:{}/api/health",
            cfg.host, cfg.port
        ));
        ui::hint(format!("日志 {}", self.log_file.display()));
    }
}

/// 服务在服务管理器眼里是不是已经彻底停了（没在跑，而且不会被自己拉回来）。
///
/// 「没有 pid」不等于「停了」：官方的 LaunchAgent 带 `KeepAlive <true/>`，job 只要还
/// 加载着，进程死了 launchd 也会在 ThrottleInterval 之后重新拉起来。两种后端给的值
/// 不一样——launchd 的 `loaded` 表示加载着但此刻没进程，而 job 没加载时它根本不带
/// detail；systemd 给的是 ActiveState，没加载的单元是 `inactive`。
fn supervisor_idle(detail: Option<&str>) -> bool {
    match detail {
        None => true,
        Some(d) => matches!(d, "inactive" | "failed" | "dead" | "not-found"),
    }
}

/// 官方 `service stop` 报错之后核实服务到底停了没有。返回 `Some(还在跑的证据)` 就是
/// 真的没停下来。
fn still_running(sup: &Supervisor, listening: bool, port: u16) -> Option<String> {
    if let Some(pid) = sup.pid {
        return Some(format!("服务还在跑（PID {pid}）"));
    }
    // 状态问不出来（`service status --json` 没给出能解析的 JSON）时不替它下结论：
    // 手上只剩一个端口探测，而端口号是从可能已经读坏的 config.json 来的。
    if sup.available.is_none() {
        return Some("问不出服务管理器里的状态，核实不了是不是真停了".to_string());
    }
    if !supervisor_idle(sup.detail.as_deref()) {
        return Some(format!(
            "服务此刻没进程，但在服务管理器里还加载着（状态 {}），会被重新拉起来",
            sup.detail.as_deref().unwrap_or("未知")
        ));
    }
    if listening {
        return Some(format!(
            "端口 {port} 还有人在听（可能是 `fundeploy service paperclip run` 起的前台实例，不归服务管理器管）"
        ));
    }
    None
}

/// `postmaster.pid` 的第一行是 PID，后面还有数据目录、启动时间等若干行，所以不能直接
/// 用 [`proc::read_pid_file`]——它认的是整个文件只有一个数。
fn postmaster_pid(path: &Path) -> Option<i32> {
    let raw = std::fs::read_to_string(path).ok()?;
    raw.lines()
        .next()?
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|p| *p > 0)
}

/// 进程的完整命令行。Linux 直接读 /proc，其余平台退回 ps。
pub(super) fn process_cmdline(pid: i32) -> Option<String> {
    #[cfg(target_os = "linux")]
    if let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) {
        // /proc 里参数之间是 NUL。
        return Some(
            String::from_utf8_lossy(&raw)
                .replace('\0', " ")
                .trim()
                .to_string(),
        );
    }
    let out = cmd::try_run(["ps", "-p", &pid.to_string(), "-o", "command="]).ok()?;
    out.success().then(|| out.stdout.trim().to_string())
}

fn health_endpoint_ok(cfg: &Config) -> bool {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    let client = AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(3))
            .build()
    });
    let url = format!("{}/api/health", port::http_url(&cfg.host, cfg.port));
    client.get(&url).call().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 残留端口没有清掉就不能继续重启() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let mut pc = Paperclip::from_env();
        pc.home = dir.path().to_path_buf();
        std::fs::create_dir_all(pc.instance_dir()).unwrap();
        std::fs::write(
            pc.config_path(),
            format!(r#"{{"server":{{"host":"127.0.0.1","port":{port}}}}}"#),
        )
        .unwrap();
        // 测试进程自身受保护，不会被杀掉；端口清理失败必须阻止后续 start。
        let err = pc.ensure_port_free().unwrap_err().to_string();
        assert!(
            err.contains(&port.to_string()) && err.contains("已中止"),
            "{err}"
        );
        drop(listener);
        pc.ensure_port_free().unwrap();
    }

    #[test]
    fn postmaster_的_pid_只取第一行() {
        // 这个文件不止一行，直接整篇解析会失败，于是 embedded PostgreSQL 永远收不掉。
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("postmaster.pid");
        std::fs::write(&p, "12345\n/home/u/db\n1728000000\n5432\n").unwrap();
        assert_eq!(postmaster_pid(&p), Some(12345));
        std::fs::write(&p, "乱码\n").unwrap();
        assert_eq!(postmaster_pid(&p), None);
        assert_eq!(postmaster_pid(&dir.path().join("nope")), None);
    }

    #[test]
    fn 官方_stop_报错之后分得清本来就停着和还没停下来() {
        let sup = |pid: Option<i32>, detail: Option<&str>| Supervisor {
            available: Some(true),
            pid,
            detail: detail.map(str::to_string),
            message: String::new(),
        };

        // launchd 的 job 没加载时 status 既没有 pid 也没有 detail，端口也空着：
        // bootout 报的那句 No such process 不是故障，stop 该以成功收场。
        assert_eq!(still_running(&sup(None, None), false, 8804), None);
        // systemd 那边没加载的单元是 inactive，同理。
        assert_eq!(
            still_running(&sup(None, Some("inactive")), false, 8804),
            None
        );

        // 有 pid 就是没停下来，必须保留失败语义，不能因为「停过了」就报成功。
        assert!(
            still_running(&sup(Some(123), None), false, 8804).is_some_and(|e| e.contains("123"))
        );
        // 此刻没进程但 job 还加载着：KeepAlive 会把它拉回来，这不叫停了。
        for d in ["loaded", "running", "active", "activating", "deactivating"] {
            assert!(
                still_running(&sup(None, Some(d)), false, 8804).is_some(),
                "detail={d}"
            );
        }
        // 服务管理器说没在跑，可端口还有人听——多半是 run 起的前台实例，也不算停了。
        assert!(still_running(&sup(None, None), true, 8804).is_some_and(|e| e.contains("8804")));
        // 状态问不出来时宁可报失败：此时端口号也可能是从读坏的配置里来的默认值。
        let unknown = Supervisor {
            available: None,
            pid: None,
            detail: None,
            message: String::new(),
        };
        assert!(still_running(&unknown, false, 8804).is_some());
    }
}
