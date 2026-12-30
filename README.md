# fundeploy

一条命令管本机的开发环境、常驻服务、工具和镜像源。

单个静态二进制，不依赖 Python、Node 或任何运行时，装上就能跑。支持 macOS 与 Linux 的
x86_64 / arm64。Windows x64 支持本机资源面板和鸿蒙手机安装。

```bash
curl -fsSL https://raw.githubusercontent.com/farfarfun/fundeploy/HEAD/install.sh | sh
```

## 安装

### 装机脚本

```bash
curl -fsSL https://raw.githubusercontent.com/farfarfun/fundeploy/HEAD/install.sh | sh
```

默认装到 `~/.local/bin/fundeploy`。装机脚本会先用 `sha256sum` 或 `shasum` 核对 `SHA256SUMS`，缺少校验工具、清单或对应条目时中止安装。脚本不会去动你的 shell 配置，该加的 PATH 那行它会打出来。

可选参数与环境变量：

| 变量 | 作用 | 默认 |
| --- | --- | --- |
| `FUNDEPLOY_VERSION` / `--version` | 装哪一版 | `latest` |
| `FUNDEPLOY_BIN_DIR` / `--bin-dir` | 装到哪儿 | `~/.local/bin` |
| `FUNDEPLOY_RELEASE_REPO` | 从哪个仓库的 release 取 | `farfarfun/fundeploy` |
| `FUNDEPLOY_GITHUB_HUB_PROXY_PREFIX` | GitHub 直连不通时的加速前缀 | 空 |

脚本从 GitHub Releases 下载程序和校验清单。直连受限时，可以为下载设置可信的 HTTPS 加速前缀。

### Homebrew

```bash
brew tap farfarfun/packages https://github.com/farfarfun/packages
brew trust farfarfun/packages
brew install fundeploy
```

`tap` 那行要带 URL：`brew tap a/b` 默认去找 `github.com/a/homebrew-b`，而这个仓库还
兼着 apt 源。`trust` 那行也不能省：Homebrew 6.0 起第三方 tap 默认不可信，不信任的话
装会被拒。两步都只做一次。

### APT

```bash
curl -fsSL https://farfarfun.github.io/packages/farfarfun.gpg \
  | sudo tee /usr/share/keyrings/farfarfun.gpg >/dev/null
echo "deb [signed-by=/usr/share/keyrings/farfarfun.gpg] https://farfarfun.github.io/packages/deb stable main" \
  | sudo tee /etc/apt/sources.list.d/farfarfun.list
sudo apt update && sudo apt install fundeploy
```

这是 farfarfun 所有项目共用的源，加一次以后别的包也直接 `apt install`，见
[farfarfun/packages](https://github.com/farfarfun/packages)。

如果连不上 `farfarfun.github.io`，可使用上面的装机脚本。

### 直接下二进制

[Releases](https://github.com/farfarfun/fundeploy/releases) 里 macOS 和 Linux 每个平台一个 `fundeploy-<target>.tar.gz`，
解开把 `fundeploy` 丢进 PATH 即可。同目录下的 `SHA256SUMS` 可以校验。

Windows x64 的程序打包为 `fundeploy-x86_64-pc-windows-msvc.zip`。解压后在 PowerShell 运行 `.\fundeploy.exe monitor`。

### cargo

```bash
cargo install fundeploy
```

要本地有 Rust 工具链，而且是从源码编，比上面几种慢得多。手上已经有工具链的话这条最省事，
否则不建议——用它装工具链反而要求你先有工具链，顺序是反的。

## 升级与卸载

```bash
fundeploy upgrade            # 升到最新版
fundeploy upgrade --check    # 只看有没有新版本，什么都不动
fundeploy upgrade --version 0.2.0   # 装指定版本，比当前旧也照做（这是回退的用法）
```

不管当初是怎么装的，升级都是这一条命令，它会先认出这份二进制归谁管，再走对应的路：

| 装法 | `fundeploy upgrade` 做什么 |
| --- | --- |
| 装机脚本 / 直接下二进制 | 从 Release 下对应平台的 tar.gz，原子替换掉自己 |
| Homebrew | 进 tap 仓库 `git pull --ff-only`，再 `brew upgrade <tap>/fundeploy` |
| APT | `apt-get update` 后 `apt-get install fundeploy`（按需加 sudo） |
| cargo | `cargo install fundeploy --force --locked`（从源码编，慢） |

直接从 Release 升级时必须通过 SHA-256 校验。新二进制会先跑一次 `--version` 确认能起来，再原子替换掉自己；
跑不起来就原样不动。

交给包管理器的那几条路，跑完会再问一次它那边现在装着哪一版再下结论——`brew upgrade`
和 `apt install` 在「没有更新可升」时也退出 0，光看退出码会把没升上去当成升成功了。
发版之后这几条渠道要等几分钟（apt 索引和 formula 等 farfarfun/packages 重建，cargo 等
crates.io 发布），所以刚看到 GitHub 上有新版时这边可能还是旧的，过一会儿再试。

`--version` 只有自己管的安装和 cargo 支持：brew 的 tap 里只有一个跟着最新版走的
formula，apt 源也只放最新一版，点了版本会直接报错并给出路，不会假装装上了。

卸载就是删掉那个文件。用 Homebrew / APT 装的交给对应包管理器：`brew uninstall fundeploy`、
`sudo apt remove fundeploy`。

## 能管什么

```bash
fundeploy          # 不带参数：打开菜单（输入筛选，Esc 返回上一级，主菜单 Esc 退出）
fundeploy list     # 列出所有能管的东西
fundeploy about    # 这是什么、谁做的
```

![fundeploy 交互主菜单](docs/images/menu.png)

主菜单截图由发布流程用当次发布的 Linux 二进制生成。

输出按「一张卡片说完一件事」排：框宽跟着终端走，窄终端下长路径中间省略而不是把框
撑破；`NO_COLOR=1` 或输出被重定向时自动退回无框的纯文本，不往日志里塞框线和色码。
等端口监听这种最长半分钟的干等会转一个 spinner（进度画在 stderr，不混进重定向的结果）。

### 鸿蒙手机软件安装 `fundeploy harmony install`

将 HarmonyOS SDK 的 `toolchains` 目录加入 PATH，手机开启 USB 调试并授权。用 `hdc list targets` 确认只连接了一台目标设备。下载需要 [funget](https://github.com/farfarfun/funget)，安装本地文件只需 hdc。

```bash
fundeploy harmony install funclash
fundeploy harmony install https://example.com/app.hap
fundeploy harmony install "./my app.hap"
```

`funclash` 调用funget 1.5.0 或更高版本的 `download --github`，下载 GitHub 最新正式版的已签名 HAP，按附件 SHA-256 校验。自定义地址请使用可信来源。下载文件在命令结束时清理。
安装使用 `hdc install -r` 覆盖更新，保留原签名。手机可能拒绝仅供应用市场分发的包，此时需要上游提供允许该设备调试安装的签名包。

### 本机资源面板 `fundeploy monitor`

在 macOS、Linux 或 Windows 终端运行 `fundeploy monitor`，可查看 CPU 型号、物理核与逻辑核数、当前 CPU 利用率、内存与交换空间、各挂载卷的容量和使用率，以及 GPU 利用率。面板也显示主机名、系统版本和开机时长。面板随终端宽度切换双列或单列，内容超出窗口时按 ↑ / ↓ 滚动。按 Q、Esc 或 Ctrl+C 退出。

`fundeploy monitor --once` 输出一次快照。重定向到文件或管道也会自动输出快照，方便保留排障记录。

GPU 读数取决于驱动。Linux 读取 NVIDIA 的 `nvidia-smi` 或 DRM 的 `gpu_busy_percent`，macOS 读取 I/O Registry 中驱动公开的利用率，Windows 读取 WDDM 的 GPU 引擎计数器，显示每张卡最忙的引擎。驱动没有提供计数时，面板显示“暂无读数”。

### 服务 `fundeploy service`

```bash
fundeploy service                    # 列出所有服务
fundeploy service status             # 所有服务实际配置的 TCP 端口监听总览
fundeploy service funread install
fundeploy service funread start
fundeploy service funread status
```

每个服务都支持 `config`、`install`、`upgrade`、`rollback <版本>`、`start`、`run`（前台）、
`stop`、`restart`、`status`、`uninstall`。

Linux 上的 New API 和 FRP 还支持 [开机自启](#linux-开机自启)，用 `enable`、`disable` 单独控制。

运行 `fundeploy service <服务> config`，先查看配置文件完整路径、已保存的值、默认值和未设置项，再按提示修改。敏感项只显示是否已设置，回车保留原值。FRP、HAPI 和 FunFleet 可以先选择角色。只查看时加 `--show`，不会创建或修改配置。

```bash
fundeploy service frp config --show              # 查看客户端和服务端
fundeploy service hapi runner config --show     # 只看 Runner
fundeploy service sub2api config                # 交互修改
fundeploy service code-server config --help     # 查看支持的配置项
fundeploy service code-server config --set CODE_SERVER_PORT=8903
fundeploy service funmill config --from-env FUNMILL_API_KEY
```

FRP、HAPI 和 FunFleet 使用各自的参数。其他服务用 `--set KEY=VALUE` 指定普通字段，密码、令牌和数据库连接串请在终端隐藏输入，或用 `--from-env KEY` 从同名环境变量读取。可重复指定多个字段。保存前会检查输入，已有配置中未修改的字段会保留。建议更换监听端口前先停止运行中的服务，保存后再启动。

- Casdoor、Funmill、New API、Sub2API、Funread、Courseware 和 Paperclip 使用各自的配置文件。Casdoor 需要先安装，Paperclip 首次配置会打开上游 `onboard` 向导。
- 只通过启动参数或环境变量配置的服务把设置保存在 `~/.farfarfun/fundeploy/services/<服务>.ini`，显式环境变量优先。向导会单独标出识别到的环境变量及相关上游文件。只读项由上游管理。
- `config` 不会自动迁移数据库或重置已有管理员密码。Airflow 管理员参数用于安装时创建用户。上游创建命令会通过进程参数接收密码，共享机器上请留意本机进程查看权限。macOS 的 FunClash 面板设置由桌面应用管理。

Python 包默认通过 `uv pip install` 安装和升级：已有 CLI 时复用它对应的 Python
环境；若当前生效的是历史 `uv tool` 安装，则走 `uv tool install` 以同步更新入口与
元数据；首次安装时自动选用已激活环境或 `PATH` 中位于虚拟环境内的 `python3`
（例如已加入 PATH 的 `~/opt/py312/bin`）。若 `PATH` 上存在多个同名副本，状态与
安装结果会提示遮挡关系。

| 服务 | 说明 |
| --- | --- |
| `farfarfun-web` | farfarfun 组织官网，单个 npm 包 `@farfarfun/farfarfun-web`（8800） |
| `funfluid` | funfluid 前后端（18806 / 8806） |
| `funlesson` | funlesson 前后端（18814 / 8814） |
| `courseware` | 交互课程平台，API + 同步 Worker + 前端（8008 / 8817）；安装 `courseware-api` 与 `@farfarfun/courseware-web` |
| `fungame` | fungame 后端 + 管理端 + 用户端（8809 / 8807 / 8808）；后端包为 `fungame-api`，前端包为 `@farfarfun/fungame-admin`、`@farfarfun/fungame-web` |
| `funflix` | funflix 前后端（18810 / 8810） |
| `funread` | funread 前后端（18811 / 8811） |
| `funmill` | funmill 任务执行 API（8813 / 8812） |
| `frp` | [FRP](#frp) 客户端（frpc）与服务端（frps），服务端默认监听 127.0.0.1:8700 |
| `funclash` | FunClash 代理客户端与远程网页面板（8818） |
| `new-api` | new-api 中转网关（8801） |
| `code-server` | 浏览器里的 VS Code（8803） |
| `sub2api` | sub2api 订阅转 API（8802） |
| `airflow` | Apache Airflow standalone（8815） |
| `celery` | Celery worker / beat / flower（8816） |
| `paperclip` | Paperclip 本机服务（8804） |
| `hapi` | [HAPI](#hapi) 网页管理端 Master（默认 8819）和本机执行端 Runner |
| `funfleet` | [FunFleet](#funfleet) 个人版 Hub 与 Web（默认 8820），独立 Codex Runner |
| `casdoor` | Casdoor SSO（8805），官方二进制 + SQLite |

Casdoor 的 Caddy、登录方式和 OIDC 接入说明见 [docs/casdoor.md](docs/casdoor.md)。

Courseware 使用团队的 funpy / `@farfarfun` npm 源，安装前需配置源及读取权限。首次安装后运行 `fundeploy service courseware config` 填写 PostgreSQL 连接并生成 `~/.farfarfun/courseware/backend/config.json`，运行 `courseware-api init` 完成迁移，再运行 `courseware-api create-admin admin` 创建管理员。随后执行 `fundeploy service courseware start`；API 的生命周期命令同时管理课程同步 Worker。前端配置位于 `~/.farfarfun/courseware/frontend/config.json`，由 CLI 首次启动生成。`CW_CONFIG_FILE` / `CW_WEB_CONFIG_FILE` 可覆盖配置路径。

Courseware 默认前端端口为 8817，避免与 funlesson 的 8814 冲突；已有 8814/frpc 入口可设置 `COURSEWARE_FRONTEND_PORT=8814`（并同步后端 `CW_PUBLIC_ORIGIN`）。`COURSEWARE_BACKEND_PORT` 会自动传入前端代理目标。frpc 只需转发前端端口，后端来源配置填写实际公网入口。升级前备份数据库和课程文件；数据库迁移需显式运行 `courseware-api init`，`rollback` 只回退软件包，不自动回退数据结构。
新服务的目录与配置约定见 [开发规范](docs/development.md)。

除 Casdoor 和 Linux 上的 FunClash 面板外，服务默认只监听回环地址。Casdoor 上游会绑定所有网卡，启动前必须
阻止公网访问 TCP 8805；其他服务要对外暴露就显式设对应的 `*_HOST` / `*_ADDRESS`
环境变量。

`@farfarfun/farfarfun-web` 的版本查询、安装和升级使用 npm/pnpm 的 `@farfarfun:registry`
及已有认证，与 `fungame` 的前端共用私有源。

从旧包 `farfarfun-web` 迁移时，先执行 `fundeploy service farfarfun-web stop`，再用原先安装它的
包管理器卸载旧包（`npm uninstall -g farfarfun-web` 或 `pnpm remove -g farfarfun-web`），以免同名命令冲突。
随后安装并启动新包。

```bash
fundeploy service farfarfun-web install
fundeploy service farfarfun-web start
fundeploy service farfarfun-web status
```

默认入口为 `http://127.0.0.1:8800`。可用 `FARFARFUN_WEB_FRONTEND_HOST`、
`FARFARFUN_WEB_FRONTEND_PORT` 覆盖监听地址，用 `FARFARFUN_WEB_FRONTEND_VERSION`
指定包版本；运行配置和 PID、日志仍由上游 CLI 管理。

多进程的服务（前后端一体的那几个）只提供合并命令：一条 `start` 把该起的都起来，
一条 `stop` 全停掉。换全局包之前会停服，安装完成后按原状态启动。

`new-api`、`code-server`、`sub2api`、`casdoor`、`frpc`、`frps` 会先下载、解包并检查新程序，通过后才停服切换。
原来在运行的服务会重新启动并检查监听端口或托管进程。切换、安装收尾、启动或写版本记录失败时，会尝试恢复原程序和运行状态。
如果自动恢复失败，错误信息会指出保留备份的临时目录。回退只涉及程序，升级前请单独备份数据。

`stop` 会复查 PID 和 TCP 监听端口。已确认归属的残留进程直接清理。归属不明时，交互终端会显示 PID、进程名和来源，逐个询问是否终止。
**回车默认 Yes，无人值守时也按 Yes 处理**，只终止对应 PID。选择 No 会保留进程并中止本次重启。
可用 `fundeploy port-kill <端口> --list` 预先查看占用者。`FUNDEPLOY_STOP_KILL_PORT_YES=1` 可以跳过交互确认。

#### Linux 开机自启

New API、FRP 服务端和客户端可以分别选择用户级或系统级 systemd。用安装服务的账号运行 fundeploy，先用 `config` 保存配置。交互菜单选 `enable` 后也能选择自启方式。

| 方式 | 适用条件 | 单元文件 |
| --- | --- | --- |
| `--user`，首次启用时默认 | 有 systemd 用户服务和 systemd-logind，允许为当前账号开启 linger | `~/.config/systemd/user/fundeploy-<服务>.service`，遵循 `XDG_CONFIG_HOME` |
| `--system` | 可用 root 或 sudo 管理系统服务，无需用户会话和 linger | `/etc/systemd/system/fundeploy-<服务>.service` |

```bash
fundeploy service new-api enable --system --now    # 系统级自启并立即启动
fundeploy service frp server enable --system --now # 也可用 service frps
fundeploy service frp client enable --user         # 用户级自启，保留当前运行状态

fundeploy service new-api status                   # 查看自启方式、运行状态和日志路径
fundeploy service frp status                       # 同时查看两端
fundeploy service frps restart                     # 自动识别已注册的方式
fundeploy service frpc disable                     # 取消自启，保留正在运行的进程
fundeploy service frps disable --system --now      # 取消自启并立即停止
```

**系统级**会以运行 fundeploy 的账号启动服务。普通账号直接执行上面的命令，fundeploy 在写入、移除系统单元和管理系统服务时调用 `sudo`。请勿在整条命令前加 `sudo`，以免切换到 root 的服务目录。查看状态无需提权。

**用户级**首次启用会尝试为当前账号开启 linger，让用户服务在无人登录时也随系统启动。如果权限不足，请在原账号下执行 `sudo loginctl enable-linger "$(id -u)"` 后重试。linger 对整个账号生效，关闭某个服务的自启或卸载时会保留它。

同一个服务只注册一种方式。已有注册时，省略方式会沿用原设置。`enable` 和 `disable` 默认只改变自启状态，加 `--now` 才同步启停。下面两条命令把 FRP 服务端从用户级切到系统级，切换时会短暂停服。

```bash
fundeploy service frps disable --user --now
fundeploy service frps enable --system --now
```

日常继续使用 `start`、`stop`、`restart`、`upgrade` 和 `rollback`。`stop` 保留自启设置。已由 fundeploy 在后台启动的进程会保留，下一次重启服务或开机时由 systemd 启动。卸载时清理对应单元。

**已有手工部署的 frps** 可先用 `systemctl cat frps.service` 查看原配置，再用 `fundeploy service frp server config --show` 核对地址、端口和令牌设置。确认可以切换并安排好停机时间后，执行 `sudo systemctl disable --now frps.service`，再运行上面的服务端启用命令。如果原来使用用户单元，改用 `systemctl --user` 操作原单元。fundeploy 遇到同名服务正在运行或已设自启时会提示冲突，保留原服务和文件。

单元名中的服务名为 `new-api`、`frps` 或 `frpc`。启动时使用注册时的 fundeploy 绝对路径和服务目录，重新读取保存的配置。单元文件不写入口令、令牌或数据库连接串。临时 shell 环境变量不会自动保存，修改 New API 端口可用 `fundeploy service new-api config --set PORT=8801`。排查 FRP 服务端的启动日志时，用户级用 `journalctl --user -u fundeploy-frps.service -n 50`，系统级用 `sudo journalctl --system -u fundeploy-frps.service -n 50`。

#### 其他服务的管理

Paperclip 重启时先执行 `stop`，端口释放后再启动并检查 `/api/health`。
停止时会等待运行中的任务退出，fundeploy 托管模式的等待上限由
`PAPERCLIP_STOP_TIMEOUT_SEC` 控制（默认 300 秒）。

`paperclip` 的额外动作包括 `check`、`prefetch`、`backup`、
`doctor`、`health`、`onboard`、`logs`、`plugin`、`service-install`。

`funmill` 除整套启停/升级外，还完整接入了上游 `funmill` CLI 能力，包括：
`services`、`install-backend`、`upgrade-backend`、`dagu`、`windmill`、`start-one`、
`stop-one`、`restart-one`、`status-one`、`run-api`、`server` 与原样透传 `cli`。例如：

```bash
fundeploy service funmill dagu upgrade          # 升级 dagu 到最新（运行中自动停服再拉起）
fundeploy service funmill dagu restart          # 单独重启 dagu
fundeploy service funmill upgrade-backend dagu  # 同 dagu upgrade，等价于 funmill install dagu --force
fundeploy service funmill restart-one api       # 单独重启 Funmill API
fundeploy service funmill server status dagu    # 对应 funmill server status dagu
fundeploy service funmill cli --help            # 原样透传参数给 funmill
```

`funmill` 启动前会同时检查环境变量与 `~/.farfarfun/funmill/api/api.env`（或 `FUNMILL_CONFIG`）中的 `FUNMILL_API_KEY`；执行 `FUNMILL_UPGRADE_BACKEND=1 fundeploy service funmill upgrade` 可在升级 `funmill-api` 时一并升级编排后端。

`funclash` 支持安装、升级、回退与启动远程面板。Linux 默认允许局域网访问，仅需本机访问时请设置 `FUNCLASH_ALLOW_LAN=0`。
`start` 和 `status` 在终端显示完整链接，重定向输出时隐藏令牌。显式运行 `fundeploy service funclash url` 始终显示完整链接，请勿将其写入公开日志。

```bash
fundeploy service funclash install   # 安装（Linux 优先 .deb/.rpm 或 apt 源，无 root 走 AppImage；macOS 走 Homebrew cask）
fundeploy service funclash upgrade   # 升级（运行中自动停服并拉起）
fundeploy service funclash start     # 启动面板并打印访问链接
fundeploy service funclash open      # 用默认浏览器打开已启动的面板
fundeploy service funclash url       # 重新打印本机与局域网面板链接
fundeploy service funclash logs -n 80
```

Linux 以无界面模式启动，可用 `FUNCLASH_PANEL_PORT`（默认 `8818`）、`FUNCLASH_ALLOW_LAN`（默认 `1`）和 `FUNCLASH_DATA_DIR`（默认 `~/.farfarfun/funclash/data`）覆盖默认行为。macOS 启动桌面应用，端口和局域网访问沿用「设置 → 常规 → 远程面板」中的配置，运行日志在应用的「日志」页面查看。两端均可通过 `FUNCLASH_INSTALL_METHOD` 指定安装方式（`apt`/`deb`/`rpm`/`appimage`/`brew`）。

`fundeploy service paperclip install` 默认从 npm 镜像安装正式版到用户目录。
`check`、`prefetch` 和 `upgrade` 均以最新正式版为目标。`upgrade` 沿用上次安装成功的源，镜像失败时会
自动改用官方 npm 源。已有 managed install 继续走原安装路径，避免暗中切换；该模式
可用 `PAPERCLIP_HTTPS_PROXY=http://127.0.0.1:7890` 加速官方源。npm 全局安装不保留
managed payload，因此不支持 `rollback`。

#### HAPI

每台机器只安装一次。执行 `fundeploy service hapi` 进入菜单，选 `config` 后区分 Master 和 Runner。两种角色可以在同一用户下并行运行，独立配置和启停。

```bash
fundeploy service hapi install        # 通过 npm 安装原生程序，默认 0.37.3
fundeploy service hapi config         # 按提示选择角色，输入参数
fundeploy service hapi start          # 选择角色并后台启动
fundeploy service hapi status         # 查看两端状态
```

**已有管理端，添加一台机器**。在运行端装好 Codex 或 Claude Code（可用 `fundeploy ai codex install`、`fundeploy ai claude install`），用开发账号执行上面的安装命令，接着配置并启动 Runner。

```bash
fundeploy service hapi runner config
fundeploy service hapi runner start
```

输入 Hub 地址、机器名、已有项目根目录和 Hub 访问令牌。沿用本机 CLI 时先完成工具登录。使用自定义 Codex 网关时，选择单独配置，填写 API 根地址（例如 `https://api.example.com/v1`）、API Key 和可选的默认模型。网关只对 Runner 生效。换地址需要重新输入对应凭据。打开网页，选新机器、原目录、简单模式和只读权限，发送「执行 pwd 并简要说明项目」，核对路径和模型回复。项目根目录仅限制浏览和会话启动范围。

**新建管理端**。安装后配置并启动 Master。默认监听 `127.0.0.1:8819`，首次配置令牌留空会随机生成。远程访问请填写 HTTPS 域名，反向代理需转发 WebSocket 和 SSE。Runner 主动连接 Hub，无需开放入站端口。

```bash
fundeploy service hapi master config
fundeploy service hapi master start
fundeploy service hapi master token    # 仅在可信交互终端显示
```

修改配置后执行 `fundeploy service hapi runner restart` 或 `fundeploy service hapi master restart`。macOS 登录图形桌面后自启，Linux 使用 systemd 用户服务，无人登录时运行可启用 `loginctl enable-linger`。`stop` 关闭对应角色的自启，已分离的会话可能继续运行。`uninstall` 停止两端、移除共享程序，保留配置、凭据和会话。手工部署的进程不会被接管。

Linux SSH 会话提示 `Failed to connect to bus: No medium found` 时，升级到 0.3.44 后用原账号运行 `fundeploy service hapi runner restart`，无需重新配置。fundeploy 会尝试连接当前用户的 systemd。没有可用的用户总线时，直接在后台启动并用 `status` 显示日志位置。此模式没有开机自启或崩溃重启，注销时也可能受服务器清理策略影响。恢复用户级 systemd 后再执行 `restart` 即可切回。已有自启链接时会保留原服务，防止重复启动。

自动化参数见 `master config --help` 和 `runner config --help`。通过环境变量 `HAPI_MASTER_TOKEN`、`HAPI_RUNNER_TOKEN`、`HAPI_RUNNER_CODEX_KEY` 分别提供管理端令牌、运行端令牌和网关密钥。凭据保存在当前用户的私有文件中。

#### FunFleet

支持 Linux x86_64 和 macOS（Apple Silicon、Intel）。每台机器安装一次，从 [FunFleet 正式版](https://github.com/farfarfun/funfleet/releases/latest) 自动选择对应轻量包并核对 SHA-256。macOS 需要提供对应架构附件的 v0.2.0 或更新版本，请使用原生架构的 FunDeploy。安装包含 Hub、Web 和 CLI，无需 Docker。使用前可用 `fundeploy service` 确认列表里有 `funfleet`。

```bash
fundeploy service funfleet install
fundeploy service funfleet config       # 选择 Hub 或 Runner
fundeploy service funfleet config --show  # 只读预览，隐藏凭据
fundeploy service funfleet hub start
fundeploy service funfleet hub token    # 仅在可信交互终端查看网页登录令牌
fundeploy service funfleet status
```

**Hub** 默认只监听 `127.0.0.1:8820`，用浏览器打开 <http://127.0.0.1:8820>。首次安装生成所有者和 `local` 机器的独立令牌。向导可调整端口、建议访问地址、所有者令牌及机器登记。`master` 是 `hub` 的别名。跨机器访问请配置同源 HTTPS 反向代理、来源限制和 SSE 透传，填写真实的 HTTPS 根地址。修改建议地址不会启用公网监听。单用户版本禁止多人共用所有者令牌。

```bash
fundeploy service funfleet hub config --port 8820
fundeploy service funfleet hub config --runner build
fundeploy service funfleet hub token build
fundeploy service funfleet hub restart
```

**Runner** 在可信执行机安装 Git 和 Codex CLI，完成本机 Codex 登录，或在向导中设置专用网关。先在 Hub 登记机器，远程 Runner 只接收该机器令牌。同机使用默认 `local` 与匹配的回环地址时可沿用自动生成的机器令牌。仓库须是已存在的 Git 根目录。更换 Hub、机器或网关时需要重新核对相应凭据。

每台 Runner 授权一个仓库，Hub 按机器名派发到 `default` 工作区。更换仓库前先处理排队和运行中的任务并停止 Runner。新项目建议登记新机器名，避免旧任务在新目录执行。

```bash
fundeploy service funfleet runner config
fundeploy service funfleet runner start
fundeploy service funfleet runner status
fundeploy service funfleet runner stop
```

无交互配置可用 `config hub` 和 `config runner`。例如，在同一台机器用已登录的 Codex 执行以下命令。将示例目录换成已授权的绝对路径。

```bash
fundeploy service funfleet config runner --hub http://127.0.0.1:8820 --name local --root /srv/git/project --parallel 1 --native
fundeploy service funfleet runner restart
```

| 角色 | 配置方式 |
| --- | --- |
| Hub | `--port` 持久设置端口，`FUNFLEET_PORT` 可临时覆盖。用 `--url` 建议连接地址，`--runner NAME` 增改机器，`--remove-runner NAME` 移除机器，至少保留一台。仅 `--owner-from-env` 读取 `FUNFLEET_TOKEN` |
| Runner | `--hub`、`--name` 和 `--root` 选择 Hub、机器和授权仓库。`--parallel` 为 1 到 4，`--ca-cert` 指定 Hub 私有 CA，`--app-server` 选择只读 app-server。默认使用 Codex exec |
| Codex | `--gateway` 和 `--model` 使用 Runner 独立配置，`--native` 恢复本机登录。用私有环境注入 `FUNFLEET_RUNNER_TOKEN` 和 `FUNFLEET_RUNNER_CODEX_KEY`，不要把密钥放进命令行。机器令牌也可在 Hub 的 `--runner NAME` 操作中注入 |

不指定角色时，`start`、`stop`、`restart` 和 `run` 管理 Hub，`status` 展示两端。改端口前先停本机 Runner，重启 Hub 后用 `runner config --hub http://127.0.0.1:新端口` 更新地址，再启动 Runner。当前由 FunDeploy 启动用户进程，无开机自启。Hub 的 `--writes` 默认关闭。轻量包没有写入镜像，托管 Runner 只读，另行配置写入的限制见 [FunFleet 安装与恢复](https://github.com/farfarfun/funfleet-dev/blob/master/docs/project/project-governance/008-release.md)。

安装根目录为 `~/.farfarfun/funfleet`，配置为 `hub.json` 和 `runner.json`，仅当前用户可读写。日志在 `log/`，数据库在 `data/`。升级或回退前先等任务结束，依次停止 Runner 和 Hub，做 SQLite 一致性备份并单独保管凭据，再执行 `upgrade` 或 `rollback 版本号`。程序回退不会回退数据库。`uninstall` 停止两端并移除程序，保留配置、数据库和日志。

#### FRP

运行 `fundeploy service frp` 选择客户端（`client`，frpc）或服务端（`server`，frps），再选 `config`。也可以运行 `fundeploy service frp config` 直接选择要配置的角色。
服务端可设置监听地址、端口、代理监听地址和共享令牌。客户端可设置服务端地址、端口、首次连接失败时是否退出、共享令牌，以及新增、编辑或删除 TCP 映射。每次可操作一条映射。
`fundeploy service frp status` 同时查看两端状态。旧命令 `service frpc` 和 `service frps` 仍可用。

`frps` 和 `frpc` 分别从 [官方发布页](https://github.com/fatedier/frp/releases) 安装并校验 SHA-256。
默认安装最新可用版本，也可用 `install --version 0.72.1` 指定版本。首次安装只生成配置，不自动启动或创建映射。
新配置默认使用 `8700`。升级会保留已有端口。若另一端仍使用旧端口 `7000`，请在新增端的 `config` 中填入同一端口。

**同机试用**时，两端按默认地址安装会共用随机生成的令牌。若先把本机 `frps` 的监听端口改为其他值，首次安装的 `frpc` 会沿用该端口。假设本机已有 Web 服务监听 8817，下面将它映射到服务端的 18817。

```bash
fundeploy service frp server install
fundeploy service frp client install
fundeploy service frp client config --name courseware --local-port 8817 --remote-port 18817
fundeploy service frp server start
fundeploy service frp client start
fundeploy service frp client status
curl http://127.0.0.1:18817/
```

**跨主机部署**时，在服务端安装 `frps`，在运行本地应用的机器上安装 `frpc`。分别运行
`fundeploy service frp server config` 和 `fundeploy service frp client config`，按提示输入同一个强随机令牌。
服务端的监听 IP 填客户端能访问的本机网卡地址，客户端填写对应的 IP 或域名。
无人值守时可通过密钥管理工具在两台机器上为下列命令注入相同的 `FRP_TOKEN`。切换到新的远端地址时需重新提供令牌。

```bash
# 服务端，示例地址替换成实际网卡 IP
fundeploy service frp server config --bind-addr 192.168.1.10 --bind-port 8700 --proxy-bind-addr 127.0.0.1
fundeploy service frp server start

# 客户端
fundeploy service frp client config --server-addr 192.168.1.10 --server-port 8700 \
  --name courseware --local-ip 127.0.0.1 --local-port 8817 --remote-port 18817
fundeploy service frp client start
```

防火墙只允许受信任的客户端连接服务端 TCP 8700。映射端口默认只在服务端回环地址监听。
如需发布 Web 服务，可在服务端用 Caddy 或 Nginx 反向代理到 `127.0.0.1:18817`，配置 HTTPS 和访问控制。
更改 `--proxy-bind-addr` 会影响所有映射端口，请先限制其可访问来源。

重复使用同一个 `--name` 会更新对应的 TCP 映射。运行 `fundeploy service frp config client --remove courseware` 删除指定映射，使用 `--login-fail-exit false` 让客户端首次连接失败后持续重试。
两端参数分别见 `fundeploy service frp config server --help` 和 `fundeploy service frp config client --help`。
配置自动保存到 `~/.farfarfun/frps/data/frps.toml` 和 `~/.farfarfun/frpc/data/frpc.toml`。可以通过
`FRPS_SERVICE_HOME`、`FRPC_SERVICE_HOME` 指定各自的绝对根目录。配置文件权限为 `0600`，升级和回退保留原文件。
已安装时，`config` 先调用官方 `verify`，通过后才替换配置。修改后对运行中的服务执行 `restart`。
`frp client status` 检查客户端进程，实际连通性请在服务端访问映射端口验证。日志位于对应服务目录的 `log/main.log`。

### 开发工具链 `fundeploy dev`

```bash
fundeploy dev                 # 列出全部的当前状态
fundeploy dev uv install
fundeploy dev go upgrade
fundeploy dev python status   # Python 多版本虚拟环境
```

覆盖 `go`、`nodejs`、`pnpm`、`rust`、`uv`，动作是 `status`、`install`、`upgrade`、
`uninstall`。`status` 会把「官方包装在哪儿」和「PATH 上实际用的是哪个」分开列——
这两者不一致是最常见的「我明明装了」。

`fundeploy dev python` 管的是 `~/opt` 下按版本号分开的 Python 虚拟环境。版本号使用 `3.12` 这样的主次版本。卸载和强制重建前会检查 `pyvenv.cfg`、`bin/python` 及目录是否为符号链接。

### 换源 `fundeploy source`

```bash
fundeploy source              # 看全部工具当前配的是哪个源
fundeploy source pip test     # 测所有源的延迟
fundeploy source pip use      # 不给名字就自动选最快的
fundeploy source pip use tuna
fundeploy source pip reset    # 恢复官方源
fundeploy source pip add 自己的源 https://...
```

覆盖 `pip`、`npm`、`brew`、`cargo`、`go`。pip 换源同时更新 `pip.conf` 和 `uv.toml`，
遇到手写的 uv 默认源或格式冲突时会提示并跳过 uv 同步。重置保留 `extra-index-url` 和私有源。
包含用户信息、查询参数或片段的地址不会在换源输出中回显，也不会同步到 Homebrew 的 shell 配置。
自定义源文件和 pip、uv、npm 的用户配置写入时使用 `0600` 权限。

### 工具 `fundeploy tool`

`brew`（Homebrew 本身）、`cockpit-tools`（AI IDE 账号管理桌面应用）、
`open-pencil`（CLI + MCP 服务器，额外有 `install-desktop`、`mcp-config`）、
`funbuild`（构建发布）、`funget`（文件传输）。
后两个使用 farfarfun 的 apt 源或 Homebrew tap；先按上文安装说明添加包源，再运行
`fundeploy tool <名字> install`。
`upgrade`、`uninstall` 只管理 apt/Homebrew 安装的副本；通过 Cargo 等渠道安装的 CLI
仍由原渠道管理。

### AI 命令行 `fundeploy ai`

```bash
fundeploy ai                  # 所有 AI 工具的当前状态
fundeploy ai claude install
fundeploy ai antigravity install
fundeploy ai all upgrade
fundeploy ai codex config
fundeploy ai claude config
fundeploy ai cursor config
fundeploy ai antigravity config
```

四个工具默认走官方安装器，安装 Antigravity CLI 后使用 `agy` 命令。

`config` 会询问 API 地址和密钥，拉取模型并让你选择默认模型。模型列表不可用时可以手动输入模型 ID。也可以从主菜单进入「AI 命令行」选择「配置」。

- Codex 需要支持 OpenAI Responses API 的网关。配置写入 `~/.codex/config.toml`，之后直接运行 `codex`。
- Claude Code 需要支持 Anthropic Messages API 的网关。配置写入 `~/.claude/settings.json`，之后直接运行 `claude`。
- Cursor 使用 Cursor 协议端点和 Cursor API Key。配置后运行 `fundeploy ai cursor run`。
- Antigravity 使用 Gemini API（`v1beta`）和 Gemini API Key。配置后运行 `fundeploy ai antigravity run`。

配置文件权限为 `0600`。Cursor 和 Antigravity 的密钥由 `run` 通过环境变量传给上游 CLI。

### 诊断 `fundeploy doctor`

```bash
fundeploy doctor github         # 网页打得开、git clone 却卡住的那类问题
fundeploy doctor github --fix   # 按诊断结果自动挑一条通道改过去
fundeploy doctor github --undo  # 撤掉写进 git / ssh 配置里的东西
```

### 其它

```bash
fundeploy port-kill 8080 8081       # 查出谁占着端口，停掉它
fundeploy port-kill 8080 --list     # 只看不动手
fundeploy skills sync               # 同步 GitHub 上 farfarfun-skills 组织的公开技能仓库
```

技能默认放在 `~/workspace/github/farfarfun-skills`。同步会覆盖受管副本的本地改动。
手工克隆、旧版同步或已更换来源的同名目录会显示「目录冲突」，同步时会跳过，删除时也会保留。
要保留原来的目录并另存一份，可指定新路径，后续操作沿用同一设置。

```bash
export FUNDEPLOY_SKILLS_DIR="$HOME/.local/share/fundeploy/skills"
fundeploy skills sync
```

### 网络

查版本、取安装包都要走 GitHub。相关的环境变量：

| 变量 | 作用 |
| --- | --- |
| `FUNDEPLOY_GITHUB_HUB_PROXY_PREFIX` | 直连慢或不通时的加速前缀，必须 `https://` |
| `GITHUB_TOKEN` / `GH_TOKEN` | 调 GitHub API 时带上 |

匿名调 API 是每小时 60 次、按出口 IP 算，公司网和校园网很容易共用一个出口撞上限，
症状是「查不到最新版本」。需要提高限额时，可设置 `GITHUB_TOKEN` 或 `GH_TOKEN`。
token 只发往 `api.github.com`——配了加速前缀时不会跟着请求递给那个代理。

## 开发

```bash
cargo build
cargo test
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
```

目录结构：

```text
src/
  common/    外部命令、下载、解包、平台探测等公共件
  service/   服务域：spec 声明 + 三族通用生命周期
  dev/       开发工具链
  tool/      非常驻工具
  source/    换源
  ai/        AI 命令行
  doctor/    诊断
  cli/       命令行解析、分发与交互菜单
packaging/   .deb 打包脚本
install.sh   装机脚本
```

核心约定是**差异是数据，不是逻辑**：生命周期只写一遍，每个具体的服务/工具退化成一份
声明。加一个 PyPI + npm 的前后端服务通常只需要往 `src/service/registry/upstream.rs` 里加十几行并在 `src/service/registry/mod.rs` 登记。
装不进这套形状的（Paperclip 要直驱上游 CLI）才单独实现 trait。

发布：改 `Cargo.toml` 里的 `version`，提交，推同版本的 tag（`v0.3.1`）。CI 会核对 tag
与版本号、构建各平台附件、生成校验和与安装包、发 Release，用装机脚本真装一遍验证，然后
发 crates.io 并通知 [farfarfun/packages](https://github.com/farfarfun/packages) 重建
apt 索引和 Homebrew formula。

## 详细文档

- [packaging/README.md](packaging/README.md) —— 打包与发布
- [CHANGELOG.md](CHANGELOG.md)

---

## 关于 farfarfun

[farfarfun](https://github.com/farfarfun) 是一个专注于实用工具库的开源组织，
涵盖云存储、数据处理、AI、多媒体与开发工具链等方向。

- 🏠 组织主页：<https://github.com/farfarfun>
- 📧 联系：farfarfun@qq.com

本项目基于 [MIT](LICENSE) 协议开源。
