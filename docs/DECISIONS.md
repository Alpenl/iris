# 决策记录与路线图

## Iris Next 生效决定

2027-01-01 播放窗口改为画面加右边一栏内容，标题栏和控制栏沿用主线样式，去掉左侧栏、停靠左右的选择和悬浮控制栏。文件（含播放列表）、笔记和插件面板都是这一栏的标签，新增面板只多一个标签。右栏不盖住画面，窄窗时移到画面下方。具体行为见[界面控件](UI-CONTROLS.md)。

2026-12-31 笔记改为本体的独立窗口，可贴在播放器右侧，取代原来的笔记对话框。插入时间、画面、字幕和图片位置，点击跳转，以及从媒体反查笔记，都由本体提供，不再归媒体笔记插件。转写跟随、专业学习布局和协作仍归插件。旧对话框及其逐行修改、撤销追加一并删除，作品格式不变。

2026-12-31 笔记编辑器自己手写，放在独立的 [`iris-editor`](../crates/iris-editor/src/lib.rs)。它是除桌面外唯一可以使用 GPUI 的包，不依赖任何 `iris-*` 包：颜色、字体、文案和可点文字的规则由宿主传入，点击以事件交回。目前只有笔记一个使用方，这是“单一使用方不提前拆包”的例外，由用户明确要求，理由是可以单独编译、测试和试用。[Zed](https://github.com/zed-industries/zed) 的编辑器采用 GPL，只参考交互，不使用其代码。

2026-12-29 通过[决定 0007](decisions/0007-execution-and-evidence.md)。保留 0006 四条原则，调整旧端依赖、网页调查、验收取证、工具交付与主线切换顺序。

2026-12-29 通过[决定 0006](decisions/0006-scope-and-verification.md)。调整首发范围、维护工具、风险验证、复验关系与候选登记，保留四条产品和工程原则。

2026-12-29 通过[决定 0005](decisions/0005-change-and-recovery.md)。明确基线封存、不可整项豁免、文档发布与更正、原生平台下限、重复导入、格式边界、旧端支持与联合恢复。

2026-12-29 通过[决定 0004](decisions/0004-extensibility-and-harness.md)。采用冻结宿主、SDK 和来源的独立作者验证，明确[本地 Harness](HARNESS.md)、四个首批 Skills、[检查与格式化工具](ENGINEERING.md)和自动修复边界。

2026-12-29 通过[决定 0003](decisions/0003-delivery-boundaries.md)。按[任务依赖](TASKS.md#开工与签收)分开核验桌面与独立启用能力。首次切换保护旧包与资料，以[架构场景](ARCHITECTURE-ACCEPTANCE.md)复核跨模块效果。

2026-12-29 通过[决定 0002](decisions/0002-open-source-maintenance.md)。[开源治理](COMMUNITY.md)规定团队与独立作者分工、外部 PR、自动修复和受控合并。许可范围与实际运行情况分别核对。

2026-12-29 已确认[决策 0001](decisions/0001-iris-next.md)，在 `codex/iris-next` 上采用新的[产品范围](PRODUCT.md)与[架构](ARCHITECTURE.md)。Windows、macOS、Linux 同期交付。配置、JS 和 Wasm 共用公开契约，TS 与轻量 JSX 编译为 JS。结构化用户资料使用 SQLite。目标决策与工程文档从[这里](README.md)进入，交付状态按[验收表](ACCEPTANCE.md)核对。

## 旧版决策档案

下列章节记录基线及此前版本的结论。“当前”“已完成”和“待决”均对应当时的实现，不对重写版作承诺。旧限制的替代关系见决策 0001。

来源：2026-11-20 的长期规划讨论稿、对其逐条复核（对照本机 mpv 0.42 头文件、GPUI 源码、仓库代码和 `Cargo.lock`）、2026-11-22 的播放器体验完善与控制面插件系统落地、2026-12-04 的宿主 UI 壳层收口（A1 + B2）、2026-12-06 的插件能力与壳层自由度解绑（#141 / #142），以及 2026-12-14 的 GPUI 0.3.0 升级与 Issue #269 插件生态与可定制工作台收口（API `0.0.3`）。这里只记录复核后成立、或明确拍板的结论；**每次决议背后的核心考量、候选方案对比与为什么这样取舍详见 [DISCUSSIONS.md](DISCUSSIONS.md)**；被复核否定的说法单独列在第 8 节，避免以后再被当成依据。

状态：**已完成** / **进行中** / **计划**（已同意，未开始）/ **待决**（需要用户决定）。

## 1. 宏观方向

| # | 结论 | 状态 |
|---|---|---|
| 1.1 | 定位：高性能本地照片 / 视频 / 音频播放器内核 + 高自由度控制面、界面形态与虚拟数据源插件扩展。本体默认保持克制与视觉一致，解码与色彩渲染由内核独占；本地内核只留通用网络流传输与安全凭据底座，所有具体远程存储协议（含官方标配 WebDAV）一律由插件实现。 | 方向已定 |
| 1.2 | 插件系统演进：MVP 阶段先把播放器本体做扎实；v1 曾验证 JSON-lines stdio 原型，现已由 [PLUGIN_V2_DECISIONS.md](PLUGIN_V2_DECISIONS.md) 取代并统一升级为 **`protocol: 2 / ABI: 2`（Wasmtime 沙箱 + 官方 Wasm 包 `iris.guides` / `iris.webdav` + 宿主单向隔离边界）**，同时 `A-B 循环` 回归播放内核原生能力。 | 已被 `PLUGIN_V2_DECISIONS.md` 取代（现为 `protocol: 2`） |
| 1.3 | 插件只在控制面、虚拟数据源与参数化工作台工作，**不经手实时像素数据**；像素管线由内核独占。 | 已落实 |
| 1.4 | 遵循**两层界面与插件哲学（#141 / #142）**：**本体默认界面**保持克制、高完成度与稳定交互（内置 6 套配色经 WCAG AA 单元测试守卫，空态隐藏纯媒体底栏，首启默认收起侧栏，7 标签设置中心与窄窗 `MoreMenu` 动态溢出）；**插件能力层**在不动摇底层安全前提下最大化视觉、壳层与控制自由度，取消家长式审美钳制（移除插件色板对比度/色相篡改与大面积叠层透明度封顶，仅保留 `window_bg |= 0xFF` 守护原生视频底层合成）。真正的硬边界严格收口在两处：① **宿主计算机 / OS / 用户数据 / 其他应用安全红线**（Wasmtime `pulley64` 零 JIT 沙箱、10 导入零 WASI、`Ledger` 防 DoS 账本、正交 `OriginGrant`/私网/TLS 校验、隔离 `CredentialVault`、只读媒体与私有 `TempRoot`、类型化 `MpvOp` 零注入、`HostConsent` 固定内置 `"graphite"`、`CopyToClipboard` 强制用户交互门禁）；② **加固的全局 `⌘⌥⇧R` / `Ctrl+Alt+Shift+R`（`ResetAppearance`）逃生网**（禁用 `UiTheme` 插件、关闭弹窗、清空全部静态与时间轴叠层，并自动禁用持有大面积不透明视口遮罩 `w * h > 0.65 && fill && opacity > 0.75` 的非主题插件以防 `Tick`/`ViewTimer` 重绘死循环，同时视口右键常驻恢复入口）。外观由 `Theme`（`UiThemeSpec` + 仅含 3 项外观覆盖 `hide_dividers`/`floating_dock_max_width`/`dock_margin` 的 `UiShellSpec`）与用户正交布局设置 `WindowFrame`（`Standard` / `Frameless`）× `DockStyle`（`Standard` / `Floating`）× `FitWindowToVideoPreference` 分离驱动：`iris-app::EffectiveShellConfig::resolve` 仅按用户设置决定窗口结构，并叠加 `UiShellSpec` 外观覆盖；全仓遵循零历史兼容铁律与严格 `bounded_json::decode_exact` / `deny_unknown_fields` 契约，增量事件继续通过 opt-in `Manifest.subscribe_events` 显式订阅，通用声明式表单条件显隐（`visible_when`）、模态框次级动作与状态行（`secondary_actions`/`status`）及结构化源错误（`Notice::SourceError`）于 `API 0.0.2` 彻底取代宿主内针对特定插件的硬编码。 | 已落实 |
| 1.5 | 不做多轨合成的非线性剪辑；mpv 是单管线前向播放，做不了。 | 方向已定 |
| 1.6 | UI 发语义化命令 → 会话改状态 → 语义事件 → UI 重绘；UI 不直接使用 mpv 属性（渲染层仅持窄能力 `RenderHandle`）；坐标换算显式建模；机制和策略分开。 | 已收口到 `Session` / `RenderHandle` / `geometry.rs` / `input.rs` / `plugin_v2/` |
| 1.7 | 旧版暂缓 Lua、JS、SQLite 媒体库和 Linux 移植，采用 [Wasmtime 沙箱](PLUGIN_V2_DECISIONS.md)，取消无沙箱 Python/stdio 模型。重写版纳入 JS、SQLite 与 Linux，继续排除无沙箱脚本。 | 已由[决策 0001](decisions/0001-iris-next.md)替代 |
| 1.8 | 默认直角，支持小、标准、大、特大四档界面大小。标准档标题栏在 macOS 为 36pt、Windows 为 32px。`ThemeTokens` 和 `ThemeFonts` 统一控件外观。内置配色守卫 WCAG AA，插件保留原色、透明线与半透明表面，窗口背景保持不透明。`WindowFrame`（标准、无边框）与 `DockStyle`（标准、悬浮）独立选择。主题仅指定分隔线、悬浮控制栏最大宽度及边距三项外观提示，不改变窗口结构。窗口模式共用完整顶栏，边框开关固定在工作区与设置之间，侧栏按钮随侧栏方向排列。首页和停靠侧栏始终显示顶栏，单独观看媒体时无边框顶栏悬浮，移到上沿即可唤出。Windows 全屏播放时鼠标到达上沿也会显示同一顶栏，可最小化、退出全屏和关窗。macOS 全屏保留原生控制。切入无边框和收起停靠侧栏时，普通视频窗口按画面比例贴合一次，保持预设指定尺寸和用户的持续贴合偏好。照片的缩放比例按原始像素算，1:1 即 100%。 | 已在 Windows 10 实测，见 [测试记录](TESTING.md)。Windows 11 待复核。 |

## 2. 技术栈与依赖

| # | 结论 | 状态 |
|---|---|---|
| 2.1 | 保留 GPUI，精确锁定 crates.io 的 `gpui` / `gpui_platform_macos` / `gpui_platform_windows = "=0.3.0"`（均 `default-features = false`，禁用默认 `gpui/windows-manifest` 以免与 `crates/iris/app.manifest` 冲突），主动升级，不跟上游 main。 | 已完成 |
| 2.2 | 不引第三方 GPUI 组件库（如 gpui-component），控件全部手写（含设置弹窗、右键菜单、命令面板、锚定浮层、虚拟目录滚动条）。 | 已遵守 |
| 2.3 | 保留手写的 `iris-mpv`，不换社区 libmpv crate，不用 bindgen。 | 已完成 |
| 2.4 | macOS 自身非 GPUI 的媒体/系统 FFI 暂留 `cocoa` / `objc` / `block`：GPUI 0.3.0 已迁至 `objc2`/`block2` 且已随 `v0.0.43`–`v0.0.56` 合入发版，类型互通阻断已解除；迁至 `objc2`/`block2` 并拆除 `Cargo.toml` 的 `cargo-clippy` check-cfg 与 `block@0.1.6` 例外保留为独立后续任务。 | 已更新（待后续独立迁移） |
| 2.5 | Windows 使用微软 `windows` crate 管理图形／窗口 COM 与防休眠（`Win32_System_Power`），命名管道使用 `windows-sys`（Iris 侧维持 `0.61`，与 GPUI 0.3.0 内部 `windows 0.62` 并存）。 | 已完成 |
| 2.6 | Iris 自己不直接引 tokio，用 GPUI 自带执行器（`gpui_scheduler`）。注：升级至 GPUI 0.3.0 后 `Cargo.lock` 中已彻底无 `tokio`、`bindgen`、`gpui_media` 与 `proc-macro-error2`。 | 已遵守 |
| 2.7 | 设置文件继续用手写的 `key = value`（原子替换写回）；插件清单 `plugin.json` 与 stdio 协议使用 `serde` / `serde_json`（已在依赖树中，MIT/Apache-2.0）。 | 已遵守 |
| 2.8 | 文件对话框用 GPUI 自带的 `prompt_for_paths`。 | 已遵守 |
| 2.9 | 目录按自然顺序排序（`ep2` 在 `ep10` 前），手写比较器、不加依赖，并支持按修改时间与文件大小升降序切换。 | 已完成（`library.rs`，含单元测试）|
| 2.10 | 运行日志统一走 `log` + 结构化本地 JSONL 事件流（`logging/`），GUI 发布版写入系统应用日志目录（4 MiB × 5 份按大小轮转），全部文本与事件经 `redact_text`/`redact_json` 单一脱敏收口。 | 已完成（`logging/`）；控制协议回复仍写 stderr |
| 2.11 | 调试控制使用跨平台本地流：macOS Unix socket，Windows 同用户命名管道。 | 已完成；普通 release 忽略 `IRIS_CONTROL`，测试需 `devtools` |
| 2.12 | `deny.toml` 检查 RustSec 公告、许可证和依赖来源。C 依赖由锁定的 HTTPS 源码、SPDX 许可表和发布清单约束。 | CI `Release recipe policy` 持续检查 |
| 2.13 | 内核网络层（`iris-base::connect_transport`）采用零用户配置的原生跟随系统架构（界面与 `settings.conf` 不暴露任何代理或 DoH 开关）：自动跟随系统桌面代理（macOS `scutil`、Windows 注册表、Linux `kioslaverc`）与标准环境变量（`HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`/`NO_PROXY`），私网 IP、本机回环、`.local` 及插件已确认私网 `OriginGrant` 强制绕过代理直连，`Proxy-Authorization` 仅限隧道握手绝不透传源站，且本机回环死代理端口自动回退系统直连；系统 DNS 解析域名时原生放行本地 TUN 虚拟网卡 Fake-IP（`198.18.0.0/15`、`2001:2::/48`、`fc00::/18`）与包裹公网 IPv4 的 RFC 6052 NAT64（`64:ff9b::/96`），同时对 URL 裸 IP 字面量及私网/回环继续保持严格拦截。 | 已完成（`proxy.rs` + `address.rs` + `connection.rs` + `grant.rs`） |
| 2.14 | 客户端内置正式版自动更新（`iris-updater` + `iris-app::UpdaterController`）：启动延迟与 12h 周期后台非阻塞探测 GitHub Releases（优先走无速率限制的 CDN `latest.json` + `latest.json.sig`，自动回退 GitHub REST API 定位签名清单），使用内嵌 Ed25519 公钥校验清单签名后流式下载并执行 `SHA-256` 摘要与可执行头预检（macOS 另做 `codesign --verify --deep --strict` 完整性预检，Windows 仅校验 PE 头并依赖 Ed25519 签名清单与 `SHA-256`；无有效签名仅提示新版本不自动下载安装），完成后在标题栏与设置页提供一键重启更新（支持切换 `自动下载 / 仅提醒 / 关闭`）；macOS 自动解压替换当前 `Iris.app` 并清理隔离扩展属性（免手动 `xattr -cr`），只读磁盘映像或无写权限目录自动降级为定位更新包；Windows 自动区分 Inno 安装版（`unins000.exe` 存在时静默运行 `setup.exe`）与便携版目录覆盖替换并在主进程释放单实例锁后重启。替换前再确认旧进程已退出（macOS 最多等 15 秒，Windows 最多等 20 秒），仍在运行就放弃替换、不动安装目录、保留已下载的更新包；Inno 安装程序返回非零同样视为失败；失败原因写入更新缓存目录下的 `swap.log`。 | 已完成（`iris-updater` + `build-latest-manifest.py` + `sign-latest-manifest.py`） |
| 2.15 | 插件系统支持 npm 风格 GitHub 安装与同源自动更新（`iris-plugin-host::github` + `iris-app::plugins::github`）：支持 `owner/repo`、`github:owner/repo`、`#tag`/`@tag` 版本锁定及完整 GitHub Release/仓库链接，优先从 GitHub Releases CDN 读取 `SHA256SUMS` / `latest.json`（零 API 配额消耗）并自动回退 `api.github.com` 资产 `digest`，流式校验 32 MiB 上限与 `SHA-256`；首次安装走完整宿主权限审核弹窗，后续后台 12h 周期与启动检查对未锁定且开启自动更新的同源插件执行零下载摘要短路比对，能力与静态网络规则未扩张（`<=` 原授权）时自动保留 `installation_id`（不丢失登录 Cookie、凭据库与本地配置）静默升级——若该插件正在活跃播放则暂存待播完或切集后热重载，若请求新增权限或变更网络范围则拦截挂起，待用户在插件页确认审核后再升级。 | 已完成（`iris-plugin-host/src/github/` + `iris-app/src/plugins/github.rs`） |

## 3. 五个“单向门”

| # | 结论 | 状态 |
|---|---|---|
| 3.1 | **每个窗口独立会话 + 独占活跃播放**。`WindowShell` 的 `AppModel` 通过 `PlaybackController`（`PlaybackOrchestrator<Session>`）持有独立会话与进度。`Viewport` 负责原生画面层、矩形、图片变换和手势。进程级 `WindowManager` 负责窗口路由、跨窗独占活跃播放协调（同一时刻最多一个窗口播放视频或音频）、共享插件宿主和单实例服务。 | `v0.0.26` 已支持多窗口；独占活跃播放（#268）已收口；#321 起支持在「设置 → 播放」中经 `simultaneous_playback` 关闭独占以允许多窗口同时播放（默认关，见 4.21）。单窗多视口同屏对比尚未实现。 |
| 3.2 | **上下文驱动的输入**：键盘按 `Workspace` / `Viewport` / `SearchInput` / `CommandPalette` 与 `media` 匹配；指针与捏合手势经同样的状态策略解析。 | 已完成（`input.rs` + `platform/`） |
| 3.3 | **完全开源，主程序只用 `MIT`**（2026-12-31 改定，此前为 `MIT OR Apache-2.0`）；媒体动态库独立遵守 LGPL。 | 已落实，见第 5 节 |
| 3.4 | **媒体非破坏性默认 + 路径做主键**：浏览、标记与导出不修改或覆盖源文件（用户明确导出时仅在选定目录新建副本，遇重名保留双方）。允许用户主动将已校验的**本地媒体原文件**移至系统回收站 / 废纸篓（如照片模式 `Delete` 键或右键菜单）；**严格禁止静默/自动删除、永久删除（unlink/rm）、插件删除以及删除远程/WebDAV/插件流**。个人数据（设置、收藏、进度、最近打开、插件）全放应用数据目录，照片缩略图仅驻留内存。内容指纹重新匹配尚未做。 | 已修订落实（#331）；收藏、进度与最近打开已实现（`store.rs`） |
| 3.5 | **色彩准确是内核的硬指标**：视频层与照片内嵌 ICC 色彩管理归内核独占，插件与缩略图条不干扰主视口色彩管线。 | 进行中（SDR 完成，HDR 待后续版本） |

### 3.2 输入上下文细则

- 输入先区分 `Workspace`、`Viewport` 和 `Document`，再区分视频、音频、图片、空窗口与缩放状态。搜索框、命令面板、表单和浮层优先处理自己的输入。
- 自定义按键只在适用范围内遮蔽方案默认键。把视频「下一帧」改为空格后，音频仍能暂停，图片仍能翻页。重置该自定义绑定会恢复原方案在视频中的空格行为。主窗口、投屏控制台和按键提示共用当前媒体的生效范围，包括附加键。
- 上下文由当前状态在 `render()` 里纯函数推导，不手动 `set_mode`。
- GPUI 的 `KeyBinding` 只管键盘。滚轮、拖拽、单击、双击、双指捏合统一由 `resolve_pointer_input(event, context) -> Option<PointerCommand>` 解析；触控板像素滚动增加阻尼与累加，避免滑过头。
- 侧栏、浮层、设置弹窗、右键菜单、命令面板和缩略图条均阻断滚轮与点击冒泡，避免误触发画布缩放或单击暂停。
- 动作按意图命名，不按按键命名；跨平台快捷键用 GPUI 的 `secondary-*` 修饰符（macOS 是 ⌘，Windows 是 Ctrl）。
- **改键按生效范围解释**。视频逐帧占用空格只遮蔽视频暂停。重置后默认键恢复，明确解绑保持为空。同一个键可能影响多项，确认前列出每项的来源、丢失和保留范围及其他有效键。两项自定义键的范围只部分交叉且无法表达局部转移时，明确提示会移除整个旧键，允许取消。手写导入有多个同等优先级的显式绑定时，暂停冲突交集，保留原键供重录或重置。
- **按住与单击**。按住临时查看图片或临时倍速需要有对应的结束事件。菜单不把它们当作单击命令。评分、淘汰、移除和确认不会因按住而重复执行。音频保留已有字幕界面，切换字幕轨、偏移增减与复位、加载字幕这五个快捷动作及逐句定位仍限视频。Shift+G 默认打开图库，选图后 Esc 先返回图库，再按一次退出。
- **面板尺寸**。空间不足时只临时压缩偏好。有效拖动松手后保存该边当时的可见尺寸。偏好 342 被压到 258，拖小 1 后松手，放大仍为 257。取消、无位移和回到起点均保留 342 和原来的分配顺序。
- 复核补充的约束与落实（GPUI 0.3.0 收口）：
  - **窗口与绘制**。使用 GPUI 的标题栏、红绿灯、窗口明暗、显示器工作区、最大化查询、文件拖出清理、文本截断和 SVG BGRA 光栅化接口。macOS 设置 `app_owns_titlebar_drag`。GPUI 0.3.0 的 `start_window_move` 持锁进入 AppKit 拖动循环，`windowDidMove:` 可能重入同一把锁。因此保留校验事件类型及来源窗口后的原生拖动调用。
  - **全屏光标**。GPUI 0.3.0 的按移动恢复会绕过 Iris 的 2 逻辑像素唤醒阈值，Windows 后端也没有主动恢复接口。设置 `CursorHideMode::Never`，由活动窗口按显隐变化配对调用 AppKit `hide/unhide` 或 Win32 `ShowCursor`。指针离窗、打开模态界面、退出全屏和窗口销毁时释放隐藏状态。
  - **窗口退出**。使用 `QuitMode::Explicit`，将尚未完成的开窗纳入末窗判断，见[宿主生命周期](ARCHITECTURE.md#5-wasm-插件授权网络与媒体管道)。
  - **焦点纪律**。工具栏、标题栏和浮层按钮操作结束后恢复当前窗口的有效输入目标。关闭覆盖表单的菜单后，仍在编辑的字段保留草稿和焦点。没有活动输入目标时，按键回到视口。
  - 单击视频暂停采用 200ms 延迟触发并在双击全屏到达时自动取消，消除单击/双击冲突。

## 4. 推进顺序

| # | 步骤 | 状态 |
|---|---|---|
| 4.1 | 在 Mac 上实测照片走 mpv 的五项边界（EXIF 方向、HEIC 分块、内嵌 ICC、超过 16384 像素、翻页延迟）。 | 已完成，结果见 TESTING.md |
| 4.1a | 顺带：在 Mac 上手动拖动窗口边缘，看视频和界面有没有错位（和 Windows 同步风险同类）。 | 待用户手测 |
| 4.2 | v0.1 MVP 验收范围与目录/收藏/续播收口。 | 已完成 |
| 4.3 | mpv 控制和事件翻译收口到 `player::Session`，会话归视口，绝对路径作身份，交互后焦点回视口。 | 已完成 |
| 4.4 | 在拆分 `iris-core` 之前验证 Windows 原生视频合成。 | 已完成首轮：D3D11 硬解、窗口/最大化/全屏/实时缩放/退出已实测 |
| 4.5 | 拆出 `iris-core`（无头内核）；UI 只发语义命令，不定义假想 `MediaBackend`。 | 已完成 |
| 4.6 | 成熟播放器细节打磨：可调宽虚拟目录、搜索与排序、子目录导航、设置面板、60fps 跟手进度条与章节标记、连续音量条、音频支持、字幕自动加载与偏移、画面比例/旋转/翻转/截图、防休眠、窗口置顶、独立轻量 OSD、右键菜单、媒体信息与 EXIF、照片缩略图底条、macOS 捏合缩放与媒体键。 | 已完成（2026-11-22，CI 双端通过） |
| 4.7 | 落地统一控制面与矢量叠加面插件运行时：`iris-api` 无头协议 crate（`PROTOCOL_VERSION = 1`）、`PluginManager` 与外部 stdio 子进程运行时、内置官方插件与外部参考插件。 | 已完成（2026-11-22） |
| 4.8 | 中期方向校准与全远程协议插件化收口（见 `DISCUSSIONS.md`）。HTTP(S) 播放通过会话专属 `PlaybackRelay`，内部仍用结构化 libmpv 命令。WebDAV 按标准插件协议实现，凭据按作用域存入系统安全凭据库，统一 `MediaUri`、`CatalogItem`、`PlayQueue` 和 `Store`（同期引入的工作区预设子系统已于 4.9 退役；早期基于行数的硬阻断门禁后续亦依 `AGENTS.md` §1.4 精简为纯架构红线校验）。 | 已完成 |
| 4.9 | 宿主 UI 壳层与插件外观收口（A1 + B2）及两层自由度演进（#141 / #142）：A1 + B2 退役 `PresetManager`/`PresetRuntime`、`layout.json`、`ShellLayoutSpec`、`ChromeLayoutSpec` 与 `layout_editor`，保留 `RETIRED_KEYS` 零报错前向兼容；随后 #141 / #142 在不放松任何 OS/主机/数据安全红线的前提下确立“本体克制 + 插件能力最大化”两层原则：引入 `ChromeStyle::Minimal` 与声明式 `UiThemeSpec.shell: Option<UiShellSpec>`（由 `iris-app::EffectiveShellConfig` 统一仲裁）、剥离插件审美钳制（仅保留 `window_bg |= 0xFF`）、加固 `ResetAppearance` 逃生网（清空全部静/动态叠层并禁用大面积不透明遮罩循环插件）、开放响应宽度槽位（`UiStatus` 2..=6 + `SetStatuses`、`UiToolbar` 按归一化宽度取 2/4/8/12）、增量布局/媒体控件与矢量叠层（`Row`/`Column`/`Card`/`Badge`/`Image`、`Polyline`/`Circle`、可调尺寸弹窗与可折叠分区）、补全播放/队列/源条目/内联 Blob 字幕/剪贴板/状态列举/公网子域 Cookie 与 `settings_command_id` 能力，并以 `decode_exact_with_open_keys`、`HostEvent::Unknown`、`Init.features` 与 opt-in `subscribe_events` 保障 `protocol: 2 / ABI: 2` 双向兼容。 | 已实现（待 macOS / Windows 实机验收） |
| 4.10 | 工作区预设与插件模式（后于 4.14 收口为单插件单预设 `preset_v1`）：在现代 `Theme × ChromeStyle` 模型上以稀疏覆盖（`1B+` 基线隔离，不复活已退役的 `layout.json` / `layout_editor` 及 4 个旧布尔键）恢复右上角标题栏预设下拉菜单、5 套内置场景预设（默认/沉浸观影/极简无框/精听学习/小窗置顶）、自定义预设保存（窗口尺寸为默认关闭的独立勾选项）与「设置 → 外观 → 工作区预设」管理页，同步纳入 `backup.rs` 便携备份与快捷键录制（`cycle_preset` + `preset:*`）；向插件协议 2 开放受用户交互门禁的工作区预设能力（含 `layout.exclusive_sidebar`），结构上禁止插件跨插件启停或引用其他插件主题，`theme: "self"` 与 `open_source_id` 分别受 `UiTheme`/`MediaSource` 能力约束。 | 已实现（自动化测试通过，待 macOS / Windows 实机验收） |
| 4.11 | 多窗口媒体播放与独占活跃播放（`v0.0.26`，#268 收口播放状态唯一化）：引入进程级 `WindowManager` GPUI 全局协调器与无头路由模块 `iris-app::window_routing`，当当前窗口正在观看视频、播放音频或加载媒体时，外部系统打开（macOS `on_open_urls`/Windows 单实例 IPC）、`文件 → 打开`/`打开 URL`/最近记录与视口拖放媒体自动在层叠新窗口中打开而不覆盖当前窗口（纯外挂字幕与 `.irisplugin` 安装包仍作用于原窗口；窗内翻页/目录/队列/书签留在当前窗口并新增右键「在新窗口中打开」与 `Cmd/Ctrl+N` 新建窗口）；各窗口保留独立会话、进度与队列，同时由 `WindowManager` 与 `PlaybackOrchestrator` 强制**独占活跃播放（播放状态唯一化）**：同一时刻最多一个窗口处于视频/音频播放态，任一窗口打开或恢复播放视频/音频时立即静默暂停其余正在播放或加载中的兄弟窗口（不弹后台 OSD，原窗口画面、进度与队列完整保留，由用户在播完新文件后自行决定是否切回继续播放），静态及动态照片（`Kind::Photo`）绝不打断或抢占音视频播放；共享进程级 `Arc<PluginHost>`（恢复 `MAX_PLUGIN_WINDOWS = 4` 并发会话，第 5+ 窗口优雅降级原生播放）、`Arc<PluginUpdaterHandle>`、`UpdaterController`、macOS `MediaKeyBridge`（活跃/播放窗口仲裁）与 `ControlPipe`，Windows 防休眠改用进程引用计数，`InlineSvgCache` 迁回每窗 `PluginUiState`，跨窗同步设置/书签/收藏并在多窗退出时由 MRU 焦点窗口独占落盘 `settings.conf`。 | 已实现（待 macOS / Windows CI 与实机验收） |
| 4.12 | **Discover 目录限定 `iris-plugins` 组织**（历史决策，已被 4.16 与 4.19 取代）：曾限定仅 `iris-plugins/*` 并省略 `examples/registry.json` 的 `api_version`。现行目录不限 owner，且要求所有条目声明与 `PLUGIN_API_VERSION` 一致的 `api_version`。 | 已被 4.16 / 4.19 取代 |
| 4.13 | **插件契约独立于本体版本**。API 0.1 系列冻结 v0.0.43 的 0.0.3 契约。插件声明最低 API，宿主按同一契约和版本次序校验。应用更新不要求插件重编译。详见[升级指南](PLUGIN_API_0_0_1_MIGRATION.md)。 | 已落实 |
| 4.14 | **单插件单预设（奇异化契约）**：将 `Manifest.presets: Vec<PresetSpec>`、`MAX_PLUGIN_PRESETS` 与 `PresetSpec.id` 收敛为单数 `Manifest.preset: Option<PresetSpec>`、`HostCommand::SetPreset { preset }`、`HostCommand::ActivatePreset { active }` 及单元事件 `HostEvent::{PresetActivated, PresetDeactivated}`；规范 ID 简化为 `plugin:<plugin_id>`（与主题 `plugin:<plugin_id>` 完全对称），消除标题栏下拉膨胀与本地 ID 混淆问题。 | 已落实 |
| 4.15 | **Windows 标题栏右上角四控一体布局**：在 `crates/iris/src/ui/titlebar/` 的所有带标题栏模式（Docked / OverlayHover，含 `480px` 窄窗）中，将 `[Pin, Min, Max, Close]` 固定置于分隔线右侧的 `flex_none` 尾部四控条（`win_controls`，四格同为 40px 宽、共用悬停与失焦变灰，置顶只把图钉换成实心），`Side::Right` 时的 `SidebarToggle` 放入分隔线左侧 `right_tools`，杜绝被插队或挤压；无边框悬停顶栏使用同一条（160px）。 | 已落实（待 Windows 实体机走查） |
| 4.16 | **社区目录不再限定 `iris-plugins` 组织（取代 4.12 的组织收口）**：删除 `PLUGIN_REGISTRY_ORG` 与 owner 校验，`registry.json` 可收录任意 GitHub owner 的仓库。原因：收录必须把仓库转进组织，外部作者不愿交出所有权，组织里的插件全部落到一位维护者身上；而 owner 校验并不提供安全边界——目录「安装…」与手动 `owner/repo` 安装走同一条 SHA-256 校验和权限审核路径。收口点改为 `iris-plugins/.github` 的 `registry.json` PR 审核（该仓库 CI 按宿主规则校验条目）。卡片照常显示 `github_spec`，作者署名不作身份依据。 | 已落实 |
| 4.17 | **`iris-api` / `iris-plugin-sdk` 发布到 crates.io**：外部作者此前只能用 git 依赖拉整个 iris 仓库，宿主每发一版还要跟着改 tag。两个 crate 改为 `publish = true`，补齐元数据与 README，`iris-plugin-sdk` 对 `iris-api` 声明同系列依赖并同步发布；`.github/workflows/plugin-sdk-publish.yml` 只上传 crates.io 上缺失的版本，凭据走 crates.io Trusted Publishing（信任本仓库、该工作流文件与 `crates-io` 环境，经 GitHub OIDC 换取短期 token），仓库不保存长期 token。版本跟随插件接口版本（4.13），兼容变更递增 patch，破坏性变更切换兼容系列并同步社区包。crate 名与已发布版本不可撤回。 | 已落实（0.0.3 / 0.1.0 / 0.1.1 均已发布至 crates.io；0.1.1 发布见 [run 50814710353](https://github.com/Alpenl/iris/actions/runs/50814710353)） |
| 4.18 | **正式版开发者模式**：本地开发目录侧载与热重载原先只在 debug / `devtools` 构建里编译，外部插件作者要么自己编译宿主，要么每次改完都重新打包安装。现在 `iris-plugin-host` 不再有 `devtools` 特性，侧载代码进正式版；入口由持久化设置 `plugin_developer_mode`（默认关）控制，开关在「设置 → 插件 → 发现」，说明写明只载入自己写或信任的代码。安全边界不变：每次侧载仍走标准权限审核，热重载在权限或 `network` 扩张时重新审核，开发源路径只存内存、重启即失效；`IRIS_CONTROL` 仍只在 debug / `devtools` 构建监听。这个开关与「安装本地 .irisplugin」同一信任级别，只是省去打包。 | 已落实 |
| 4.19 | **零补丁堆叠与零历史兼容统一收口（`API 0.0.2`）**：确立 `AGENTS.md §0` 零历史兼容铁律，将 `iris-api` / `iris-plugin-sdk` 升版至 `0.0.2` 切断全部历史兼容垫片（删除 `RETIRED_KEYS`、`legacy/`、`decode_exact_with_open_keys`、`Init.features`、`SetStatus`、`preferred_chrome_style`、`density`、`DualRow`、`theme_suggested_layout`、旧 `webdav://` / `plugin://` / TSV / Windows Vault v1 / `official/migration.rs` 迁移、离线基准 `<= v0.0.35` 兼容与 `IRIS_NATIVE_PHOTOS` 实验开关），同时新增通用声明式表单条件显隐（`visible_when`）、模态框次级提交动作与状态行（`secondary_actions`/`status`）、结构化 `SourceError` 与 `SourceProviderSpec.short_name`，彻底拔除宿主内跨 6 文件的 `iris.webdav` 硬编码；受支持的本地静态照片正式默认启用原生照片管线（不支持格式/尺寸/ICC 自动回退 mpv）；数据安全 Fail-Closed（读盘/解析失败阻断覆盖写回）与在线更新契约（`verify_upgrade.py`）保持不可逾越底线。 | 已落实 |
| 4.20 | **插件生态与可定制工作台收口（[#269](https://github.com/Alpenl/iris/issues/269) · API `0.0.3` → `0.1.1`）**：首轮将 `iris-api` / `iris-plugin-sdk` 与官方内置插件同步升级至 `PLUGIN_API_VERSION = "0.0.3"`（`v0.0.43`），随后在兼容系列内演进至 `0.1.0`（`v0.0.44`–`v0.0.53`）与 `0.1.1`（`v0.0.54`–`v0.0.59`，兼容冻结的 `0.0.3` 与 `0.1.0`；三版均已发布至 crates.io，`0.1.1` 见 [run 50814710353](https://github.com/Alpenl/iris/actions/runs/50814710353)），首版工作台字段在 `0.1.1` 上定型，在零历史兼容前提下统一收口六项架构边界：① **每窗自定义工作台与所有权仲裁**：支持纯声明式或局部 Wasm 非交互矢量增强（`ViewNode::Region` + `DecorNode`）的 `Manifest.workbench`（`WorkbenchSpec` / `WorkbenchViewDoc`），由规范校验器（`validate_workbench_view`）推导直接操作告知范围（`DerivedWorkbenchScope`）；工作台激活态与几何覆盖严格为**窗口本地状态**（不写入全局共享偏好、不经 `WorkbenchSyncSnapshot` 同步、不落盘基线）；支持声明式辅助窗（`AuxiliaryWindowSpec` / `ViewAction::OpenAuxiliary`，至多 8 个、禁止嵌套开窗与放置媒体视口）；与 3.1 / 8.10 保持一致——播放会话仍挂在视口上，首阶段每个主工作台布局至多 1 个原生矩形 `ViewNode::Viewport`；引入每会话播放状态所有权与手动接管仲裁（`iris_core::ownership::SessionOwnership`），用户主动调整（即使设为同值）立即接管当前媒体，多规则竞争显式呈报冲突而绝不静默后写覆盖，自动化倍速绝不覆写持久化基线。② **安全模式（Safe Mode）**：支持 `--safe-mode`、冷启动按住 Shift 键及连续 2 次未完成正常启动触发的原生崩溃循环恢复弹窗（`STARTUP_CRASH_LOOP_THRESHOLD = 2`，零 PII 的 Fail-Closed `startup-health.json`）；单实例冲突守卫在已有常规实例运行时拒绝转发或并发写盘并提示先退出旧实例（绝不强杀旧进程）；安全模式经 `PluginHost::open_safe_mode` 严格维持零插件执行环境（零 `Hub`/`RuntimeEngine`/`IoPool`/`PluginCoordinator`/Wasm 执行），禁用插件主题/预设/工作台/自动更新，仅提供原生只读插件清单（`SafeModeInventory`）、Fail-Closed 禁用与安全卸载并保留损坏文件原件。③ **按需懒激活、待机回收与故障隔离**：启动仅静态发现包清单、已校验工作台与不透明 `SourceEntrySummary`（零 Wasm 编译/实例化），多窗对同一插件的激活合并为单次加载；依赖归零后由宿主固定 `STANDBY_TTL = 30s`（插件不可配置）回收控制面实例，同时保留已编译 `Module` 缓存且绝不中断活跃流/增强附件；可归因初始化故障按 `(version, content_digest)` 持久化于 `FaultStore`，正常包连续 2 次可归因失败进入 `FaultSuspended`（非可归因网络/取消/配额/撤销失败不计次，多窗共享初始化失败仅计 1 次）；原地更新采用 `UpdateCommitState::PendingFirstUse` 提交边界，首次激活 1 次失败即丢弃暂存数据并仅在旧包合规未封禁时回滚至 `PreviousGoodRecord`，不覆写已确认新数据、不复活已撤销授权。④ **宿主中介受限字幕翻译传输**：`Capability::SubtitleTranslate` + `Manifest.subtitle_transfer`（`SubtitleTransferMode::{LocalOnly, HostMediated}`）在清单层与原始网络能力（`NetHttp`/`NetWs`/`NetTcp`）强制互斥，联网共享 Wasm 实例永不接触字幕明文；`HostMediated` 下字幕明文驻留宿主并经不透明 `transfer_ref` 与宿主侧 `{{subtitle}}` 模板替换，向用户批准的唯一声明 HTTPS 端点 Server A 发起单次、禁重定向固定投递（Server B 接收 0 字节），交付前全量复核会话/媒体代次/轨道 ID 与修订号/安装身份/包摘要/工作台存活/过期与一次性状态（普通 seek 不失效；轨道修订变更、切集、撤销、重放或摘要变更均 0 交付，日志与诊断零明文）。⑤ **版本与分发策略边界**：首轮执行 2.15（GitHub 同源自动更新与增权挂起重审）及 4.13 / 4.17（`0.0.3` 冻结后于 `0.1.x` 系列按兼容补丁演进并随社区目录门禁校验）；「SDK 独立于协议发版」与「第三方插件默认签名且仅提醒更新」仅记录为**未来目标方向**，分别以出现真实独立 SDK 交付需求、以及完成密钥托管/吊销威胁模型与修复延迟评估为显式触发条件。⑥ **GPUI 0.3.0 升级动因与首版范围收口（2026-12-22 依 `AGENTS.md` §1.6 修订 #269 关闭条件）**：升级 `gpui 0.3.0` 主要服务于原生 AccessKit 无障碍接入与 `Window::paint_svg` / `PathBuilder` 矢量绘制基础；`paint_image` / `paint_glyph` 旋转与非矩形原生视频裁剪在双端实机核验前不作承诺。`0.2.2` vs `0.3.0` 双端软件配对基线与包体积对照已完成归档（残留启动/首键微小软件差值明确接受为非阻断）；插件自定义字体隔离、RTL 布局与 CLI watch/模拟面板（[#315](https://github.com/Alpenl/iris/issues/315)），以及硬件仪器级呈现延迟测量与 Intel Mac 实机桌面验收（[#316](https://github.com/Alpenl/iris/issues/316)），均已移出 #269 首版范围拆入独立后续跟踪 Issue。 | 已合入 `main` 并自 `v0.0.43`（API `0.0.3`）起持续发版至 `v0.0.56`（API `0.1.0` → `0.1.1`，crates.io 均已发布）；双端 CI、官方包与社区目录门禁常态运行；#269 剩余物理/人工/外部 WebDAV 验收项见 [#269](https://github.com/Alpenl/iris/issues/269) 与 [15-platform-verification.md](plugin-workbench/15-platform-verification.md) |
| 4.21 | **多窗口路由与可选同时播放（[#277](https://github.com/Alpenl/iris/issues/277) / [#321](https://github.com/Alpenl/iris/issues/321) / [#326](https://github.com/Alpenl/iris/issues/326) / [#327](https://github.com/Alpenl/iris/issues/327) / [#336](https://github.com/Alpenl/iris/issues/336)）**：新增持久化设置 `simultaneous_playback`（默认 `false`，「设置 → 播放 → 允许多窗口同时播放」）与 `single_window`（默认 `false`，「设置 → 播放 → 单窗口模式」），均经 `WorkbenchSyncSnapshot` 跨窗同步。默认多窗口模式下，静态照片窗口纳入受保护会话（`WindowOccupancy::Photo.is_protected() == true`），外部双击、`文件 → 打开`、最近记录与视口拖放打开媒体时不再替换正在展示照片的窗口而级联开新窗（窗内翻页/目录/队列仍就地切换），Windows 无参数外部启动在聚焦窗口受保护时级联开新空主窗（或激活已有空闲后台窗）；开启 `single_window` 后上述外部/显式/拖放打开均复用当前或最近聚焦窗口（显式 `新建窗口` 仍开新窗）。开启 `simultaneous_playback` 后 `WindowManager::claim_active_playback` 跳过兄弟窗口 yield，允许多个窗口同时播放视频/音频，macOS Now Playing 仲裁仍跟随最新 claimant。 | 已落实 |
| 4.22 | **统一全局状态记忆、倍速步进、音频字幕与便携模式（[#336](https://github.com/Alpenl/iris/issues/336) / [#339](https://github.com/Alpenl/iris/issues/339) / [#340](https://github.com/Alpenl/iris/issues/340)）**：① **统一全局状态记忆**：彻底移除旧 `remember_speed` 开关（遵循零历史兼容红线），将常用会话设置（倍速 `speed`、音量 `volume`、静音 `muted`、字幕显示 `sub_visible`、手动选轨自动同步的 `sub_lang`、图片透明底色 `photo_background`、跨图视图保持 `photo_keep_view`、幻灯片间隔/随机 `slideshow_interval` / `slideshow_shuffle`）统一为单一全局记忆基线，跨窗仅同步新打开基线而不打断兄弟窗口当前播放，高频操作走 350ms 防抖落盘并与设置报错重试隔离。② **倍速快捷键步进**：新增 `speed_step`（`0.01×` / `0.05×` / `0.10×` / `0.25×`，默认 `0.01×`），`0.01×` 保持原三段长按加速，其余档位按所选步进精准增减。③ **音频模式字幕闭环**：音频底栏开放字幕按钮与溢出菜单项，音频播放卡片渲染实时 `current_sub_text`（尊重 `subs_visible` 与 `sub_scale`），`should_repaint_playback` 在音频模式下随 `sub_text_changed` 立即重绘。④ **零注册表自包含便携模式**：在 `iris.exe` 同级（Windows）或 `Iris.app` 同级（macOS）创建真实非符号链接目录 `portable_data/`（或设置 `IRIS_DATA_DIR`）即可启用便携模式，全部数据与日志（`<portable_data>/logs/`）收口到该目录，Windows 单实例互斥锁与命名管道按便携目录隔离，便携版自更新保留 `portable_data/`，凭据保险箱仍走系统钥匙串/凭据管理器以守住零明文密钥红线。 | 已落实 |

## 5. 许可：MIT

用户于 2026-12-31 决定项目完全开源，之后的版本只按 MIT 发布，不再以闭源或商业版为目标。已发布的版本仍按当时的 `MIT OR Apache-2.0` 授权，不追溯。落地要求：

| # | 结论 | 状态 |
|---|---|---|
| 5.1 | 主仓库、`iris-api` 与 `iris-plugin-sdk` 只采用 `MIT`，全文见 `LICENSE-MIT`。第三方代码保留各自许可，例如 `third_party/gpui_renderer_d3d11` 仍为 Apache-2.0。 | 已落实 |
| 5.2 | 分发用的 libmpv / FFmpeg **自行源码构建为 LGPL**：关闭 GPL/version3/nonfree/Chromaprint，不引 FFTW。 | `scripts/release/` 和 CI 已实现 |
| 5.3 | **不用 mpv 官方的 LGPL 预编译包**：官方 LGPL 包启用了 Chromaprint 并配 GPL 的 FFTW3，必须自建并关掉 Chromaprint。 | 已定 |
| 5.4 | Homebrew 的 libmpv 是 GPL 构建，**只能开发时用**，不能拿去分发。 | 已定 |
| 5.5 | 只能动态链接：macOS 放 `Iris.app/Contents/Frameworks/*.dylib`，Windows 放主程序同级 `*.dll`。绝不静态链进 `iris`。 | 已遵守 |
| 5.6 | 每个安装包内置完整 `compliance/` 目录（含第三方许可证全文、`sources.lock.json` 锁定修订、构建配置与校验清单），可复现构建脚本随仓库 Tag 发布。每个目标平台的三类对应源码包（`*.corresponding-source.tar.gz` 媒体 C 库、`*.rust-corresponding-source.tar.gz` Rust 依赖、`*.iris-corresponding-source.tar.gz` Iris 本体）与安装包挂在同一个 GitHub Release，安装程序和 ZIP 共用；包内 `CORRESPONDING-SOURCE.txt` 列出其 SHA-256。Release 页面不附加冗余的 `.licenses.tar.gz`。保留动态库替换权。 | 构建和打包脚本强制产出 |
| 5.7 | `deny.toml` 检查 Rust 依赖的安全公告、许可证、依赖选型和来源。 | CI 持续检查 |
| 5.8 | 维护两套平台的 LGPL 构建流水线是**持续成本**，要计入里程碑。为避免每次发版重复编译全部 C/C++ 上游，采用独立版本化预构建 `media-sdk` 策略（`#124` 方案 A）：仅在升级上游源码或构建脚本时通过 `.github/workflows/media-sdk-release.yml` 重建并发布非最新预构建包（`media-sdk-v*`，`--prerelease --latest=false`，不干扰 `iris-updater`），经 `scripts/release/media-sdk-prebuilt.lock.json` 锁定配方与产物的 SHA-256；常规 CI 与发版直接验签复用，`sources.lock.json` 或 `build-media.py` 任一变更即自动失效回退源码编译；PR 的 `validate` 离线新鲜度检查要求在同一 PR 构建新预编译包并刷新 lock，且 `package.py` 照常做全量 LGPL 源码与动态链接审计。 | 已落地（`fetch-media-sdk.py` + `media-sdk-release.yml`） |
| 5.9 | 不要求 CLA 或版权转让，贡献按 MIT 提交。 | 已定 |

## 6. 色彩

| # | 结论 | 状态 |
|---|---|---|
| 6.1 | render API 下 `target-colorspace-hint` 管不到 Iris 的图层，色彩空间由 Iris 自己设置。 | 已定 |
| 6.2 | 视频层标注色彩空间，且与 mpv 输出目标一致：macOS 上图层标 Display P3，mpv 输出 `target-prim=display-p3`、`target-trc=srgb`。 | 已完成；sRGB / BT.709 误差 ≤ 3 色阶，CPU 无变化 |
| 6.3 | 照片内嵌 ICC 逐张覆盖；超出目标色域裁剪。 | 已完成；Windows P3／Adobe RGB 的 PNG／WebP／TIFF 六组截图误差 ≤ 2 色阶 |
| 6.4 | macOS 换屏由 Core Animation 处理；Windows 读取当前显示器 ICC，跨显示器时更新 mpv 配置。 | 已实现并完成 Windows 双屏跨显示器切换实测；广色域/HDR 多屏组合待后续扩展验证 |
| 6.5 | HDR / EDR。 | 计划（后续版本） |
| 6.6 | 本地静态照片默认使用原生显示管线：macOS 以 ImageIO 解码交给 `CALayer` 显示，Windows 使用 WIC 和 DirectComposition。超出原生解码尺寸预算或显示器 ICC 不受支持时自动回退至 mpv，不再保留手动切换开关。 | 已转正为默认（4.19） |
| 6.7 | 两个平台持续用同一批素材核对方向、颜色、透明度、换屏、缩放、快速切换和资源占用，分别记录预览首次可见与原始像素出现的时间。 | 持续由照片桌面测试与实机验收守卫（无头编译、属性就绪、缩小的预览都不能证明原图已显示） |

### 6.8 看图和挑片的边界（[#259](https://github.com/Alpenl/iris/issues/259)）

- 图库使用主画面，目录和搜索继续留在侧栏。图库、胶片条和复制操作都沿用本地目录或队列的当前筛选结果。打开大图后，Esc 返回选中位置。图库和胶片条复用缩略图预算。
- 评分、色标和淘汰都是个人标记。淘汰可撤销，隐藏已淘汰只影响列表。遵守 3.4 的非破坏性导出原则，批量操作仅向用户选定的目录复制原文件，遇到重名保留双方。隐私模式下不提供这些外发操作。
- 照片模式下允许用户主动触发「移至回收站 / 废纸篓」（默认 `Delete` 键，无二次确认，亦提供视口右键入口）：仅限已校验的本地常规照片文件，拒绝远程/WebDAV/插件流、网络共享路径、目录与符号链接/重解析点，且绝不执行永久删除（卷不支持回收站或权限不足时失败并保留原文件）；隐私模式下不提供。删除成功后从当前目录、队列与图库视图移除并驱逐缓存缩略图/预览，平滑切至下一张照片（若为末张则切至上一张，无剩余照片时回到空态）；失败时保持目录与视图不变并提示错误。
- 「设为桌面背景」只把原图路径交给系统，不转换、不另存。系统不能直接显示的格式不提供该入口，隐私模式下也不提供。
- 普通竖拍不自动放大。用户主动选「适应宽度」时从长图顶部开始阅读。透明区域的底色是查看偏好，复制图片时保留原有透明度。
- 本地 GIF、APNG 和动态 WebP 使用照片播放时钟，默认循环，空格暂停或继续。复用锁定的解码依赖，不修改媒体 SDK 或全局视频循环设置。
- RAW 和 JPEG XL 的范围限于本地预览，当前支持的本地预览扩展名严格限定为 `dng`、`cr2`、`nef`、`arw` 与 `jxl`（见 `crates/iris-core/src/library.rs` 的 `LOCAL_PREVIEW_EXT`，不向流式插件广播）；其余 RAW 容器（如 CR3 / RAF / ORF / RW2）不在当前范围内，如需新增须另行按平台实测。只有验证过的内嵌图才能作为降级预览，界面标明其局限。保留每个文件独立的标记和复制结果，不按文件名推断 RAW、JPEG 或实况照片的关联。
- 继续执行 6.7 的逐平台验收。托管 Windows 桌面和单显示器上的 macOS 测试覆盖不了实际换屏。受支持的静态照片默认使用原生管线，仅不支持的格式/尺寸/ICC 自动回退 mpv。

### 6.9 主/副字幕两槽位

- 拖动纯字幕文件到**视频**播放窗口时，视频内容区（扣除实际浮出顶栏）按垂直中线分成上下两个等高半区：上半区投放副字幕，下半区投放主字幕。区域只由内容几何决定，不随字幕实际位置、字号、间距或 #371 参数变化。拖动期间两个半区与标签（「松开以打开副字幕」/「松开以打开主字幕」）始终显示，未活动半区保持默认灰暗样式；指针进入哪个未被悬浮面板/抽屉/控制栏遮挡的半区就只点亮哪个半区（橙色边框、淡橙底、橙色标签），跨中线实时切换。纯音频窗口（含封面页）及无 `#video` 视口的自定义工作台/折叠笔记页仅使用单区主字幕投放（不拆分上下半区）；空闲欢迎页或看图模式拖入字幕保持提示「请先打开视频或音频，再加载字幕」。
- 一次投放只取第一个字幕文件，其余文件合并为同一条 Toast 提示忽略，隐私模式下同步清理系统最近文档记录。主、副槽互斥；把已在另一槽的轨道选到本槽时两槽互换，搬走唯一轨道或点击弹层「关闭主字幕 / 关闭副字幕」仅清空当前媒体的对应槽位（`sid=no` / `secondary-sid=no`），不修改持久化的全局 `sub_visible`。
- 副字幕位置是独立设置 `secondary_sub_pos`：默认 `0%`（利用 libass 底边锚定贴齐画面上边缘），与主字幕共用 `0–150` 坐标但互不影响，持久化保存；设置页与字幕弹层副字幕分区各提供步进（±5）与重置控件。全屏或无边框窗口顶栏实际浮出遮挡 `#video` 上沿时，按 libass 底边锚定的单行渲染高度（随 `sub_scale` 缩放）与顶栏底边计算所需下移百分点并在事件/布局变更边界同步到 mpv（不在 `render()` 内产生副作用、不持久化、不弹 OSD、不改主字幕与底部 dock 避让，顶栏收起/失焦/退出全屏/最小化后恢复 `0%`）。避让始终从名义位置重算，紧跟主字幕模式不参与顶栏避让。字幕延迟（`sub-delay` / `secondary-sub-delay`）、字号缩放（`sub-scale` / `secondary-sub-scale`）与画面外遮蔽（`withhold_subtitles`）双槽同步生效，副字幕 `secondary-sub-ass-override` 在默认 `No` 下映射为 `scale` 以保留 ASS 字体/颜色同时响应 `secondary-sub-pos`；字幕位置只通过设置/弹层控件调整，不支持画面内拖动。`current_sub_text` 与插件接口继续只反映主字幕，插件 preset 的 `sub_pos` 契约不变。
- 双字幕紧邻排列（[#371](https://github.com/Alpenl/iris/issues/371)）：设置 `secondary_sub_follow_primary`（默认关）开启后副字幕紧贴主字幕上方，位置跟随主字幕（`sub_pos`）移动并忽略独立的 `secondary_sub_pos` 与顶栏避让，同时在会话内将主字幕 `AssOverride::No` 自动提升为 `Scale`（不改动磁盘 `sub_ass_override` 配置），使内封 ASS 软字幕保留原有字体与配色的同时支持主副双轨紧贴同步移动，关闭紧跟后恢复用户原配置；间距由 `secondary_sub_gap`（百分点，默认 10，范围 `0–50`，步进 ±1）控制，默认值来自 libass 对一行中英文字幕 7–10% 画面高度的实测，字号放大或主字幕换行时由用户调大。译文与原文谁在上由轨道分配到主/副槽决定，因此不设方向开关；设置页与字幕弹层副字幕分区在紧跟模式下显示间距步进而不是独立位置步进。
- 字幕弹层分为主字幕/副字幕两个完整分区，每区各自关闭槽位、选择轨道和加载外挂文件，不再保留轨道行尾的单独「副」按钮。

## 7. 照片走 mpv 的修补

| # | 问题 | 做法 | 状态 |
|---|---|---|---|
| 7.1 | 视频层没有色彩管理 | 见 6.2 | 已完成 |
| 7.2 | HEIC 的方向被忽略，竖拍照片横着显示 | 读出 HEIF 的 `irot` / `imir`，用 `vf=format=rotate=…` + `hflip` / `vflip` | 已完成（`photo.rs`） |
| 7.3 | 超过 16384 像素的图蓝屏、着色器报错 | 长边超过 8192 先经 `vf=scale` 缩小 | 已完成（`photo.rs`） |
| 7.4 | 照片内嵌 ICC 被忽略 | 见 6.3 | 已完成 |
| 7.5 | 大照片连续翻页慢 | 默认路径合并被后续按键替代的加载。原生路径按翻页方向预取相邻预览，再按实际显示要求补充细节。 | 用 [照片基准](PERFORMANCE.md#照片翻页与原图细节)分开观察输入和画面 |

## 8. 被复核否定的说法（不是共识）

| # | 讨论稿的说法 | 复核结论 |
|---|---|---|
| 8.1 | D3D11 渲染要设 `MPV_RENDER_PARAM_BACKEND = "gpu-next"`，且 libplacebo ≥ 7.387 | `render.h` 没有 BACKEND 参数，是编的。真正要注意的是不恢复设备状态、不能用 SINGLETHREADED。|
| 8.2 | 用 GPUI 的 `window.start_window_move()` 拖窗口 | 0.2.2 双端均为空函数；GPUI 0.3.0 在 Windows 仍为空函数，在 macOS 虽已实现但 `gpui_platform_macos-0.3.0/src/window.rs:2460-2472` 持有非重入 `parking_lot::Mutex` 调用 `performWindowDragWithEvent:` 会在 `windowDidMove:` 触发主线程死锁且缺少事件类型/窗口守卫。现启用 `app_owns_titlebar_drag = true` 并删除 0.2.2 伪造 `NSLeftMouseUp` 绕过，macOS 侧经最小带守卫的直接 `-[NSWindow performWindowDragWithEvent:]` 触发拖动（不持有 `MacWindow` 锁），Windows 保留最小 Win32 回退。|
| 8.3 | GPUI 视口层自带双指捏合缩放 | GPUI 0.3.0 在 macOS 和 Windows 支持触控板捏合。Windows 的 Direct Manipulation 只登记 `PT_TOUCHPAD`，因此触摸屏由已有的主窗口过程接收 `WM_GESTURE / GID_ZOOM`，换算到本窗逻辑坐标后共用 `PinchEvent` 处理。|
| 8.4 | 立刻从 cocoa / objc 迁到 objc2 | 0.2.2 阶段因上游用旧库导致类型不互通而暂缓；GPUI 0.3.0 已迁至 `objc2`，阻断已解除，Iris 剩余非 GPUI FFI 留作 0.3.0 验收后的独立后续迁移（见 2.4）。|
| 8.5 | `deny.toml` 只放行 MIT / Apache / BSD / ISC / Zlib / Unicode | 现有依赖树会直接报红，必须加 MPL-2.0 等。|
| 8.6 | 用 `target-colorspace-hint` 透传 HDR 和色彩空间 | render API 下管不到 Iris 的图层。|
| 8.7 | IINA 漏洞编号是 CVE-2026-5433 | IINA 的是 CVE-2026-47114。漏洞教训本身成立（外源输入与插件消息绝不拼接为 mpv 参数）。|
| 8.8 | `MediaId` 用“文件大小 + 头尾各 64 KB 哈希”做主键，“不到 0.1 ms” | 只在 SSD 且已缓存时成立；改 EXIF 或旋转照片 ID 就变。改为路径主键（3.4）。|
| 8.9 | 内核里定义 `MediaBackend` trait | 抽象层级不对：以后图片不走 mpv 时，要换的是底层画面层，不是内核里的后端接口。不写假想接口。|
| 8.10 | 一个窗口对应一个会话 | 应挂在视口上（3.1）。|
| 8.11 | 打包用 `codesign --deep -s -` | 这种临时签名无法稳定沿用钥匙串授权。先逐个签 dylib，再签应用。固定自签证书只用于维持身份，Apple 认可的分发仍需 Developer ID、hardened runtime 和公证。|
| 8.12 | “Windows 方案有 90% 以上把握” | 是估出来的数字。缩放不同步只能上机验证（ARCHITECTURE.md 第 4 节）。|
| 8.13 | 放弃 Intel Mac、最低 Win10 1903、商业模式走 Open-Core | 未拍板，列入待决。|
| 8.14 | 长期照片主视图用系统解码后当 GPUI 纹理上屏 | GPUI 图片元素是 8 位 sRGB、无色彩管理。主视图应改用原生图层（6.6）；GPUI 图片元素仅可用于低成本缩略图底条预览。|
| 8.15 | MVP 阶段把滤镜栈仲裁、插件插槽、命令面板、HDR/ICC、反向逐帧全部塞进内核 | 违反分阶段原则。实际按顺序先完成 MVP 与成熟播放器打磨，再以独立 `iris-api` + 控制面/矢量叠加面边界落地插件插槽与命令面板；滤镜栈仲裁、HDR 与反向逐帧仍不塞入当前内核。|

## 9. v0.1 验收范围与扩展交付

- **v0.1 基础内核验收**（2026-11-21）：打开方式、视频精确跳转与重播、照片缩放平移与色彩/方向/超大图修补、音轨字幕、自然排序目录、全屏字幕避让、设置落盘、Windows D3D11 原生合成、LGPL 源码自建 SDK 与未签名本地包。
- **成熟播放器体验完善**（2026-11-22）：可调宽虚拟化目录、搜索/排序/子目录导航、窗内设置中心、60fps 跟手时间轴与章节刻度、连续音量条、音频播放卡片、外挂字幕模糊自动加载与延迟调节、画面比例/旋转/镜像/截图、防休眠、窗口置顶、独立轻量 OSD、右键上下文菜单、媒体详情与 EXIF、照片内存缩略图底条、macOS 原生捏合缩放与媒体键。
- **全插件化远程数据源与中期工程收敛**（2026-11-22，后于 `0.0.2` 统一演进为 `protocol: 2`）：`Keymap` 多方案与 `!TextInput` 打字安全防火墙、`ThemeTokens` GPUI 全局令牌、三元 `MediaUri`（`Local | HttpUrl | Plugin`）+ 统一 `CatalogItem` + 独立 `PlayQueue` + 单表 `Store`、慢速共享盘免 `stat` 扫描、`mpv_command_node_async` 零注入远程流直通、`CredentialVault` 系统凭据分桶托管、`photo::probe_bytes` 远程照片色彩与方向探测、音频输出设备切换、画面均衡器、缓冲条/直播状态 UI；原 v1 插件底座与示例已于 `0.0.2` 统一切换为 Wasm `protocol: 2`（官方包 `iris.guides`、`iris.webdav`，原生 `Session` A-B 循环，以及 `examples/plugins/{cinema-ui,daylight-studio,nordic-glass,pot-studio,watch-stats,virtual-audio}`）；同期试验的 `PresetManager`/`PresetRuntime` 与 `hide_titlebar` 无边框方案已于下方 A1 + B2 阶段退役。
- **宿主 UI 壳层收口与插件能力自由度解绑（A1 + B2 → #141 / #142，2026-12-04 – 2026-12-06）**：先在 A1 + B2 退役 `PresetManager`/`PresetRuntime`、`layout.json`、`ShellLayoutSpec`、`ChromeLayoutSpec` 与 `layout_editor`（`settings.conf` 将 6 个旧键记入 `RETIRED_KEYS` 保持零报错前向兼容），确立单顶栏侧栏、6 标签设置中心与窄窗 `MoreMenu` 溢出闭环；随后在 #141 / #142 校准为两层哲学——本体内置 6 套配色继续守卫 WCAG AA，插件侧彻底解除家长式审美钳制并解锁 `ChromeStyle::Minimal` + 声明式 `UiShellSpec`（隐藏标题栏/macOS 红绿灯、零分割线、底缘热区悬浮底栏、视口与空态拖拽、侧栏兜底入口条）、响应式多槽位（`UiStatus` 2..=6 + `SetStatuses`、`UiToolbar` 按归一化宽度取 2/4/8/12）、增量 `Widget`/`OverlayNode`/可调尺寸 `PluginModal`/可折叠分区、全量播放/队列/数据源/内联 Blob 字幕/剪贴板/`settings_command_id` 与 1 MiB 状态存储，同时以加固的 `ResetAppearance` 逃生网（清空全部静/动态叠层并自动禁用大面积不透明遮罩循环插件）、`decode_exact_with_open_keys`、`HostEvent::Unknown`、`Init.features` 与 opt-in `subscribe_events` 守住安全与双向兼容；新增 `examples/plugins/slate-minimal` 无边框示例并升级 `watch-stats`、`virtual-audio` 与 `scripts/plugin-ui-harness.py`。

### 9.1 可选依赖与用户授权（#395 本地候选）

插件可以声明哪些功能依赖其他插件，但主插件始终可以单独安装和启用。目录只提供发现页预览，安装包清单提供审核依据。依赖状态从当前安装记录、来源、版本和运行状态计算，避免为停用、回退或重装另存一套容易过期的关系数据。

声明本身不触发下载、启用、授权或跨插件数据传输。跨插件交付需由用户点击并按[交付规范](PLUGIN_DEPENDENCIES.md)确认。正式切换须等宿主、已有客户端、SDK、示例及真实社区包通过升级验收，并另行确认发布。

Iris 已提供通用笔记和按媒体保存的笔记。为避免让用户维护第二份笔记，取消独立学习笔记社区包。影音纪要经确认直接向 `iris.notes` 追加纯文本。每次写入单独确认，宿主复用本体笔记的容量限制、冲突检查和原子保存。SDK 保留 `example.study` 与 `example.minutes` 验证两插件协作。

## 10. 待决问题

- **双平台新功能实机走查**：Windows 11 双屏实体机曾于 2026-11-23 完成历史 72 项测试、原生 D3D11（含连续 3 次设备丢失重置自愈并恢复 `d3d11va` 硬解与看图状态）/跨屏 ICC/WIC 缩略图/窗口控制与 `WM_CLOSE` 落盘/单实例转发及 `iris.webdav` 实测核销（见 `TESTING.md`）；A1 + B2 及 #141 / #142 的初版无边框布局（现行行为见 1.8）以及 macOS 触控板双指捏合、系统媒体键仍待在实体 Mac / Windows 设备上人工点验。
- **最低系统版本**：打包脚本当前以 macOS 11 为构建目标；实际支持下限仍需对应系统验证。
- **商业模式**：是否走 Open-Core，仍未决定。
- **正式分发签名**（`--mode release`）需要正式凭据，macOS 使用 Developer ID 和 `notarytool` 公证装订，Windows 使用 Authenticode。`--mode local` 下 Windows 不签名，macOS 默认临时签名。通过门禁的 macOS 发布可选用[固定自签证书](MACOS-SIGNING.md)保持跨版本钥匙串身份，不改变 Apple 信任或公证状态。更新清单继续使用独立的 Ed25519 签名。
- **跨显示器**：窗口移到另一块屏幕时刷新率和任意多屏 ICC 组合尚未完整验证。
- **控制协议边界**：仅 debug 或显式 `devtools` 构建启用，限定同用户；普通 release 不监听。
- **未复现的问题**：早期一次全新启动后先开图片黑屏的历史记录，此后未能复现。

## 工作台目录和可选依赖（#355、#395，本地候选）

目录、筛选、换季和翻页由宿主按访问记录管理。来源给出同级文件夹，当前季的身份和条目动作沿用目录条目。集号用于定位，实际播放仍以来源和条目标识为准。

依赖只描述可选功能。主包完成安装后，宿主按用户选择逐个审核配套包。文本交付按窗口、安装身份、摘要和约定授权。接收事件没有点击权限。超时不能证明写入失败，所以宿主不重试。详见[交付规范](PLUGIN_DEPENDENCIES.md)。

## 本地文档的支持范围

PDF 使用 macOS 的 PDFKit 或 Windows 的 Windows.Data.Pdf，避免另外分发渲染库。PPTX 由用户安装的 LibreOffice 导出为静态 PDF。动画、转场、触发器、嵌入媒体和演讲者注释不在静态演示范围内。原件只读，查看器不保存最近文档或上次页码。

输入上限为 512 MiB。PPTX 最多 20,000 个 ZIP 条目，声明解压总量最多 1 GiB。转换超时为 90 秒，输出 PDF 上限为 1 GiB。PDF 最多 10,000 页，每页渲染长边不超过 2,048 px。详见[打开流程和资源生命周期](ARCHITECTURE.md#本地-pdf-与-pptx)。
