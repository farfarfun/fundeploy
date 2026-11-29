//! Paperclip 安装、升级、版本检查与 Node/npm 环境管理。

use super::*;

/// 官方 `update --check --json` 的判读。
pub(super) struct UpdateCheck {
    pub(super) current: String,
    pub(super) target: String,
    pub(super) available: bool,
    pub(super) downgrade: bool,
}

impl Paperclip {
    // --------------------------------------------------------- 全局 npm 路径与 shim

    pub(super) fn global_prefix(&self) -> PathBuf {
        self.home.join("cli").join("npm-global")
    }

    pub(super) fn global_cli_path(&self) -> PathBuf {
        self.global_prefix().join("bin/paperclipai")
    }

    pub(super) fn global_service_shim_path(&self) -> PathBuf {
        self.global_prefix().join("bin/paperclipai-service")
    }

    pub(super) fn write_global_service_shim(&self, node_env: &[EnvEdit]) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let configured_node = node_env
            .iter()
            .find(|(key, _)| key == "PATH")
            .and_then(|(_, path)| path.as_deref())
            .and_then(|path| path.split(':').next())
            .map(|bin| Path::new(bin).join("node"))
            .filter(|path| is_executable(path));
        let node = match configured_node {
            Some(node) => node,
            None => PathBuf::from(cmd::require("node", "Paperclip 服务需要 Node.js")?),
        };
        let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
        let script = format!(
            "#!/bin/sh\nexec {} {} \"$@\"\n",
            quote(&node.display().to_string()),
            quote(&self.global_cli_path().display().to_string())
        );
        let shim = self.global_service_shim_path();
        let temporary = shim.with_extension(format!("tmp-{}", std::process::id()));
        std::fs::write(&temporary, script).context("写 Paperclip 服务启动器失败")?;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o755))?;
        std::fs::rename(&temporary, shim).context("启用 Paperclip 服务启动器失败")
    }

    pub(super) fn global_registry(&self) -> String {
        self.npm_registry
            .clone()
            .or_else(|| {
                std::fs::read_to_string(self.global_prefix().join(".fundeploy-registry"))
                    .ok()
                    .as_deref()
                    .and_then(checked_registry)
            })
            .unwrap_or_else(|| NPM_MIRROR.to_string())
    }

    pub(super) fn global_channel(&self) -> Channel {
        std::fs::read_to_string(self.global_prefix().join(".fundeploy-channel"))
            .ok()
            .and_then(|s| Channel::parse(s.trim()).ok())
            .unwrap_or(Channel::Prod)
    }

    pub(super) fn prefetch_registry(&self) -> String {
        if is_executable(&env::home().join(".local/bin/paperclipai")) || self.install_via_npx {
            NPM_REGISTRY.to_string()
        } else {
            self.global_registry()
        }
    }

    pub(super) fn using_global_cli(&self) -> bool {
        self.cli_path().as_deref() == Some(self.global_cli_path().as_path())
    }

    // --------------------------------------------------------------- Node

    /// 保证子进程的 PATH 上有个够新的 node，返回要追加的环境改动。
    pub(super) fn node_env(&self) -> Result<Vec<EnvEdit>> {
        let cached = self.node_env_cache.get_or_init(|| {
            let current = node_version();
            if current
                .as_deref()
                .is_some_and(|v| !version::is_newer(NODE_MIN, v))
            {
                return Ok(Vec::new());
            }
            if let Some(bin) = nvm_node_bin(NODE_MIN) {
                let path = format!(
                    "{}:{}",
                    bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                );
                return Ok(vec![("PATH".to_string(), Some(path))]);
            }
            Err(format!(
                "需要 Node.js {NODE_MIN}+，当前 {}。可执行: nvm install 24",
                current.unwrap_or_else(|| "没装".to_string())
            ))
        });
        match cached {
            Ok(env) => Ok(env.clone()),
            Err(msg) => bail!("{msg}"),
        }
    }

    pub(super) fn npm_command(&self) -> Result<(String, Vec<EnvEdit>)> {
        let node_env = self.node_env()?;
        if let Some((_, Some(path))) = node_env.iter().find(|(key, _)| key == "PATH") {
            if let Some(bin) = path.split(':').next() {
                let npm = Path::new(bin).join("npm");
                if is_executable(&npm) {
                    return Ok((npm.display().to_string(), node_env));
                }
            }
        }
        Ok((
            cmd::require("npm", "它随 Node.js 一起装：https://nodejs.org/")?,
            node_env,
        ))
    }

    // ------------------------------------------------------------ 安装与升级

    pub(super) fn install_channel(&self, ch: Channel) -> Result<()> {
        if !is_executable(&env::home().join(".local/bin/paperclipai")) && !self.install_via_npx {
            return self.install_global_with_fallback(ch);
        }
        if self.using_global_cli() {
            bail!("已有 npm 镜像安装，不能同时使用 managed install；先卸载旧版再切换");
        }
        let npmrc = Npmrc::write(NPM_REGISTRY);
        let mut env = self.npm_env(npmrc.as_ref());
        self.print_network_hint(ch);

        // 执行器优先级：本机已装的 CLI > npx。
        //
        // `npx paperclipai@latest` 会把整棵依赖树再下一份到 ~/.npm/_npx（实测 1.4G），
        // 而它唯一的用途是执行一次 install 子命令；install 自己会解析目标版本，跟执行
        // 它的那个 CLI 的版本无关，所以复用已有 CLI 不会装到旧版。
        // PAPERCLIP_INSTALL_VIA_NPX=1 是本机 CLI 坏掉时的逃生门。
        let reuse = if self.install_via_npx {
            None
        } else {
            self.cli_path().filter(|b| self.cli_runnable(b))
        };

        let mut argv: Vec<String> = Vec::new();
        match reuse {
            Some(bin) => {
                ui::step("复用本机 paperclipai 执行 managed install（省掉 npx 那份重复下载）");
                argv.push(bin.display().to_string());
            }
            None => {
                // 只有这条路需要版本门槛：此时还没有 shim，npx 用的就是 PATH 上那个 node。
                env.extend(self.node_env()?);
                cmd::require("npx", "它随 Node.js 一起装：https://nodejs.org/")?;
                for a in [
                    "npx",
                    "--yes",
                    "--registry",
                    NPM_REGISTRY,
                    "paperclipai@latest",
                ] {
                    argv.push(a.to_string());
                }
            }
        }
        argv.push("install".to_string());
        argv.push("--yes".to_string());
        if ch == Channel::Canary {
            argv.push("--canary".to_string());
        }

        let mut full = self.cli_env(&self.config());
        full.extend(env);
        // 走 npx 引导时，npx 自己那份下载是 npm 直接打在终端上的（那会儿暂存目录还不
        // 存在，进度条不出现），紧接着的 managed install 那段沉默才由 watch 接管。
        match self.spawn_watching(&argv, &full)? {
            Some(0) => {}
            other => bail!(
                "managed install 失败（退出码 {}）",
                other.map_or_else(|| "信号终止".to_string(), |c| c.to_string())
            ),
        }
        self.must(&["--version"])
    }

    fn install_global_with_fallback(&self, ch: Channel) -> Result<()> {
        let primary = self.global_registry();
        let mut registries = vec![primary.as_str()];
        if self.npm_registry.is_none() {
            for registry in [NPM_MIRROR, NPM_MIRROR_TENCENT, NPM_REGISTRY] {
                if !registries.contains(&registry) {
                    registries.push(registry);
                }
            }
        }
        let mut error = None;
        for registry in registries {
            match self.install_global(ch, registry) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    ui::warn(format!("从 {registry} 安装失败: {e}"));
                    error = Some(e);
                }
            }
        }
        Err(error.expect("至少有一个 npm 源"))
    }

    fn install_global(&self, ch: Channel, registry: &str) -> Result<()> {
        let (npm, node_env) = self.npm_command()?;
        let npmrc = Npmrc::write(registry);
        let mut env = self.npm_env(npmrc.as_ref());
        env.extend(node_env);
        let prefix = self.global_prefix();
        ui::step(format!(
            "从 {registry} 安装 Paperclip {} 到 {}",
            ch.name(),
            prefix.display()
        ));
        let spec = format!("paperclipai@{}", ch.dist_tag());
        let registry_arg = format!("--registry={registry}");
        let scope_arg = format!("--@paperclipai:registry={registry}");
        let prefix_arg = prefix.display().to_string();
        let code = cmd::spawn_status_in(
            [
                &npm,
                "install",
                "--global",
                "--prefix",
                &prefix_arg,
                &spec,
                &registry_arg,
                &scope_arg,
                "--no-audit",
                "--no-fund",
                &format!("--allow-scripts={NPM_ALLOW_SCRIPTS}"),
            ],
            &env,
            None,
        )?;
        if code != Some(0) {
            bail!(
                "npm 安装失败（退出码 {}）",
                code.map_or_else(|| "信号终止".to_string(), |c| c.to_string())
            );
        }
        self.must(&["--version"])?;
        self.write_global_service_shim(&env)?;
        std::fs::write(prefix.join(".fundeploy-registry"), registry)
            .context("保存 Paperclip npm 镜像地址失败")?;
        std::fs::write(prefix.join(".fundeploy-channel"), ch.name())
            .context("保存 Paperclip 安装通道失败")
    }

    pub(super) fn check(&self, ch: Channel) -> Result<()> {
        let Some(c) = self.update_check(ch) else {
            bail!(
                "取不到 {} 通道的版本信息（网络不通，或者还没装 paperclipai）",
                ch.name()
            );
        };
        ui::info(format!("当前版本: {}", or_unknown(&c.current)));
        ui::info(format!("通道目标: {}", or_unknown(&c.target)));
        if c.downgrade {
            ui::info("结论: 目标比当前旧，执行 upgrade 会是一次降级（要确认）");
        } else if c.available {
            ui::info(format!(
                "结论: 有新版可升，执行: PAPERCLIP_CHANNEL={} fundeploy service paperclip upgrade",
                ch.name()
            ));
            ui::hint(format!(
                "升级最久的一段是下载。想先把它跑完、等到真升级时只剩解包: \
                 fundeploy service paperclip prefetch {} --background",
                ch.name()
            ));
        } else {
            ui::info("结论: 已经是该通道的最新版");
        }
        Ok(())
    }

    pub(super) fn update_check(&self, ch: Channel) -> Option<UpdateCheck> {
        if self.using_global_cli() {
            let (npm, node_env) = self.npm_command().ok()?;
            let registry = self.global_registry();
            let npmrc = Npmrc::write(&registry);
            let mut env = self.npm_env(npmrc.as_ref());
            env.extend(node_env);
            let spec = format!("paperclipai@{}", ch.dist_tag());
            let out = cmd::try_run_with(
                [
                    &npm,
                    "view",
                    &spec,
                    "version",
                    "--registry",
                    &registry,
                    "--json",
                ],
                &env,
            )
            .ok()?;
            if !out.success() {
                return None;
            }
            let target = prefetch::npm_view_version(&out.stdout)?;
            let current = self.installed_version()?;
            return Some(UpdateCheck {
                available: version::is_newer(&target, &current),
                downgrade: version::is_newer(&current, &target),
                current,
                target,
            });
        }
        let v = self.json(&["update", ch.flag(), "--check", "--json"])?;
        Some(UpdateCheck {
            current: v["currentVersion"].as_str().unwrap_or_default().to_string(),
            target: v["targetVersion"].as_str().unwrap_or_default().to_string(),
            available: v["updateAvailable"].as_bool().unwrap_or(false),
            downgrade: v["downgrade"].as_bool().unwrap_or(false),
        })
    }

    pub(super) fn upgrade_channel(&self, ch: Channel) -> Result<()> {
        let mut args: Vec<&str> = vec![ch.flag()];
        // 先问官方要不要动，别自己比版本号；已是最新时直接返回，免得先扫十万个文件算缓存大小。
        if let Some(c) = self.update_check(ch) {
            if c.downgrade {
                // canary 机器上 --latest 指向的 stable 往往比当前版本旧；官方 update
                // 把这种情况当显式降级、要 -y 确认，不补的话非交互环境里会卡住。
                ui::warn(format!(
                    "{} 通道的 {} 比当前的 {} 旧，这是一次降级。",
                    ch.name(),
                    or_unknown(&c.target),
                    or_unknown(&c.current)
                ));
                if !ui::confirm_default_yes(
                    &format!(
                        "确认把 Paperclip 从 {} 降到 {}？（不会备份数据库，要备份先执行 backup）",
                        or_unknown(&c.current),
                        or_unknown(&c.target)
                    ),
                    DOWNGRADE_YES,
                ) {
                    bail!("已取消。");
                }
                args.push("-y");
            } else if !c.available {
                ui::info(format!(
                    "已经是 {} 通道的最新版 {}，跳过更新（没有重启服务；要重启用 restart）",
                    ch.name(),
                    or_unknown(&c.current)
                ));
                return Ok(());
            } else {
                ui::step(format!(
                    "{} 通道有新版本: {} → {}",
                    ch.name(),
                    or_unknown(&c.current),
                    or_unknown(&c.target)
                ));
            }
        }
        let global = self.using_global_cli();
        let npmrc = (!global).then(|| Npmrc::write(NPM_REGISTRY)).flatten();
        let npm = if global {
            Vec::new()
        } else {
            self.print_network_hint(ch);
            self.npm_env(npmrc.as_ref())
        };
        self.apply_update(&args, &npm)
    }

    /// 停服 → 一次官方 update → doctor --repair → 重启 → 健康检查。upgrade 和
    /// rollback 共用这套编排。
    ///
    /// 刻意不做升级前备份，还给官方 update 传 `--no-backup` 关掉它自己那次：实测一次
    /// 备份 370M、耗时数十秒，而 update 换的是 payload，不动数据目录；payload 要退回去
    /// 有 rollback。备份是单独的 backup 动作，需要就先执行一次再升级。
    pub(super) fn apply_update(&self, update_args: &[&str], npm: &[EnvEdit]) -> Result<()> {
        let cfg = self.config();

        // 两条通道都要停：官方 service stop 在没有服务管理器的机器上会假成功（返回 0
        // 且什么都没停），fundeploy 托管的那个只能从 PID 文件收。这里刻意尽力而为、
        // 不因为停不掉就退出——真正的护栏是紧随其后的端口检查。
        let _ = self.exec(&["service", "stop"]);
        self.stop_fallback(true)?;

        // 假成功会让上面两步什么都没停下，继续下去就是在服务运行中替换 payload；用
        // `run` 前台起的实例正是这种情况。所以无条件确认端口真的放开了。
        if port::is_listening(&cfg.host, cfg.port) {
            bail!(
                "Paperclip 还在监听 {}（可能是 `fundeploy service paperclip run` 起的前台实例，\
                 不归服务管理器管），先停掉再试",
                cfg.port
            );
        }
        if cfg.embedded_pg {
            self.stop_embedded_pg(&cfg)?;
        }

        let mut argv = vec!["update"];
        argv.extend_from_slice(update_args);
        argv.push("--no-backup");
        // update 是整条命令里最长的一段沉默：上游从头到尾只在最后 emit 一行。
        let update_result = if self.using_global_cli() {
            let ch = if update_args.contains(&"--canary") {
                Channel::Canary
            } else if update_args.contains(&"--latest") {
                Channel::Prod
            } else {
                bail!("npm 镜像安装没有 managed payload，无法使用官方 rollback");
            };
            self.install_global_with_fallback(ch).map(|_| 0)
        } else {
            self.exec_watching(&argv, npm)
        };
        let failed = match update_result {
            Ok(0) => None,
            Ok(code) => Some(format!("退出码 {code}")),
            Err(e) => Some(e.to_string()),
        };
        if let Some(reason) = failed {
            // 尽力把服务拉起来，但保留 update 本身的失败语义。
            if let Err(e) = self.start() {
                ui::warn(format!("换包失败后想把服务拉起来，也没成功: {e}"));
            }
            bail!("Paperclip 更新失败: {reason}");
        }

        // 只对 managed install 修复 install store；npm 安装没有那套 store，运行修复
        // 反而可能重建旧 shim，把服务入口切回 managed payload。
        if !self.using_global_cli() && self.exec(&["doctor", "--repair", "--yes"])? != 0 {
            ui::warn(
                "doctor --repair 没全过，继续启动；起来之后可执行 \
                 `fundeploy service paperclip doctor` 看详情",
            );
        }

        self.start()?;

        // payload 换过之后配置可能也变了，重新读一次。
        let cfg = self.config();
        if self.wait_healthy(&cfg, self.update_timeout, None) {
            ui::ok("Paperclip 升级完成，健康检查通过。");
            return Ok(());
        }
        // payload 已经换完、start 也执行过了，服务很可能只是还在起——先把状态打出来，
        // 别把「仍在启动」报成「升级失败」。
        ui::warn("健康检查没通过，当前状态：");
        let _ = self.status();
        bail!(
            "Paperclip 升级后没在 {} 秒内通过健康检查（payload 已经换好，服务可能还在启动，\
             用 status / logs 确认）",
            self.update_timeout.as_secs()
        )
    }
}

fn node_version() -> Option<String> {
    let out = cmd::try_run(["node", "--version"]).ok()?;
    out.success()
        .then(|| out.stdout.trim().trim_start_matches('v').to_string())
        .filter(|v| !v.is_empty())
}

/// nvm 装的那些 node 里挑一个够新的，返回它的 bin 目录。
///
/// 刻意不去 source nvm.sh：那东西只对 shell 有意义，而 nvm 的布局
/// （`$NVM_DIR/versions/node/v<版本>/bin`）是稳定的。直接挑目录既不用起 shell，挑中
/// 哪一个也是确定的——官方 install.sh 恰恰相反，它见到 ~/.nvm 就直接 fail。
fn nvm_node_bin(min: &str) -> Option<PathBuf> {
    let root = env::opt("NVM_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| env::home().join(".nvm"))
        .join("versions")
        .join("node");

    let mut best: Option<(String, PathBuf)> = None;
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let v = entry
            .file_name()
            .to_string_lossy()
            .trim_start_matches('v')
            .to_string();
        if version::is_newer(min, &v) {
            continue; // 比下限旧
        }
        let bin = entry.path().join("bin");
        if !bin.join("node").exists() {
            continue;
        }
        let better = match &best {
            None => true,
            Some((cur, _)) => version::is_newer(&v, cur),
        };
        if better {
            best = Some((v, bin));
        }
    }
    best.map(|(_, bin)| bin)
}
