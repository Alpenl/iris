# Iris 插件开发指南（protocol: 2 / ABI: 2）

> 写插件请从 [`iris-plugins`](https://github.com/iris-plugins) 组织开始：[插件文档](https://iris-plugins.github.io/iris-website/plugins/overview/)、[插件模板](https://github.com/iris-plugins/iris-plugin-template)、[主题模板](https://github.com/iris-plugins/iris-theme-template)。本文记录宿主侧契约与实现细节。

当前源码使用 Wasm 插件协议 2（接口版本 `PLUGIN_API_VERSION = "0.0.1"`）。旧 Python/stdio 插件和 `BuiltinPlugin` 已退役；零调用方的外部工具（BYOB `external_tool` / `export_files`）、DASH 与受限 HLS 文本通道已于 `0.0.2` 精简移除。完整契约、配额与验收项见 [架构规范](PLUGIN_V2_ARCHITECTURE.md)，API `0.0.1`、单插件单预设与 `iris-plugins` 迁移说明见 [迁移指南](PLUGIN_API_0_0_1_MIGRATION.md)，实际测试和未验证范围见 [实施证据](PLUGIN_V2_IMPLEMENTATION.md)。

## 1. 安装、GitHub 分发与自动更新

在「设置 → 插件」中提供三个子页：**已安装（Installed）**、**发现（Discover）**与**权限（Permissions）**，覆盖插件浏览、安装（含开发版侧载）、详情管理与权限审计：
- **只读社区插件与主题目录（`registry.json`）**：打开「设置 → 插件 → 发现」顶部即展示「社区目录」，默认从 `https://raw.githubusercontent.com/iris-plugins/.github/main/registry.json` 拉取并按分类/关键词浏览经审核收录的社区主题皮肤与插件，仓库由作者各自维护（兼容旧版 `<= v0.0.26` 的同源索引见 [examples/registry.json](../examples/registry.json)，完整 Schema、收录规则与安全规则见 [社区目录规范](PLUGIN_REGISTRY.md)）。目录仅作只读发现，点击「安装…」前校验 `min_iris_version` 与 `api_version`，随后 100% 路由至下述 GitHub 安装校验与权限审核流，不引入任何新信任边界；同标签页下的「权限」子页提供按 5 类高敏感能力分组汇总的权限审计总览，点击插件条目可直接进入其详情页。
- **从 GitHub 安装（npm 风格）**：在「设置 → 插件 → 发现」下方的「手动安装」卡片点击「GitHub 仓库…」（或通过命令面板）输入 `owner/repo`、`github:owner/repo`、`owner/repo#v0.0.2`（或 `@v0.0.2` 锁定版本）及完整 GitHub 仓库/Release 链接。宿主优先读取 GitHub Releases 的 `SHA256SUMS` / `latest.json`（回退 `api.github.com` 资产 `digest`），流式校验 `.irisplugin` 的 `SHA-256` 摘要与 Wasm 模块后打开宿主权限审核弹窗，不在批准前执行模块。
- **从本地安装**：在「设置 → 插件 → 发现」下方的「手动安装」卡片点击「本地安装包…」选择 `.irisplugin` 包，经同样的快照校验与权限审核后安装。
- **本地开发目录侧载与热重载（正式版需在「设置 → 插件 → 发现 → 开发者模式」手动打开，默认关闭；debug / `--features devtools` 构建始终可用）**：打开后在同一卡片点击「开发目录…」选择本地解压插件目录（或通过 `scripts/iris-plugin.py open` / `IRIS_CONTROL` 的 `plugin_dev_open` 触发），首次加载仍须经标准宿主权限审核与 Wasm 预编译；后续在「已安装」中点击该插件进入详情页并点击「热重载」（或运行 `scripts/iris-plugin.py reload` / `plugin_reload`）时，若权限与 `network` 声明未扩张则保留原 `installation_id`（凭据、Cookie 与插件状态不丢失）原地热替换生效，若新增能力或变更网络范围则自动升级回权限审核弹窗（`Review`）。

在「设置 → 插件 → 已安装」点击任一插件行进入**插件详情页**，可集中查看运行状态、提供的功能（主题/数据源/命令快捷入口，若清单声明了 `settings_command_id` 则额外呈现一键「插件设置 / Settings」按钮直接派发该命令）、GitHub 来源与更新策略、已授予权限、删除入口以及可展开的**运行诊断**抽屉：宿主为每个插件维护 64 条有界环形日志缓冲（统一经 `iris_core::logging::redact_text` 脱敏、剥离控制/双向字符并按 512B 截断，限流丢弃计入 `dropped_logs`），集中记录 `HostCommand::Log`、`GuestError`、命令校验失败、忽略的未知主题扩展键警告与 Wasm trap；抽屉同步展示实时 `Ledger` 各类配额占用，并支持刷新、清空与一键复制脱敏诊断报告。

从 GitHub 安装且未锁定 `#tag` 的插件默认开启后台自动更新（启动延迟与 12h 周期检查，也可在「已安装」顶栏全局或插件详情页「来源与更新」中点击「检查更新」、切换「自动更新：开/关」或「解除版本锁定」）：同源（同一 `owner/repo` + 同一 `plugin.id`）新版本通过 `SHA-256`、`api_version` 兼容性（`check_api_compatibility`）与 Wasm 编译校验且权限/静态网络声明未扩张时，自动保留原 `installation_id`（登录态 Cookie、系统凭据与插件配置完整继承）热重载生效；若新版本要求更高宿主接口版本，后台检查会静默跳过并保留现有工作版本（手动检查则提示需升级 Iris）；若插件当前正在播放媒体，自动暂存至播完或切集后无感切换；若新版本请求新增权限或变更网络范围，则挂起显示「审核新权限」，批准后再生效。更新失败保留已安装版本。禁用/卸载撤销该安装的窗口、流、网络和 UI 贡献，后台资源结束后释放配额。

社区插件仓库只需在 GitHub Releases 上传 `<id>-v<version>.irisplugin`（可选同时附 `<id>.irisplugin`）及标准 `SHA256SUMS` 校验文件，即可获得零 API 配额消耗的安装与自动更新支持。

| 包/功能 | 实现 |
|---|---|
| `iris.guides` | 官方 Rust/SDK Wasm：构图参考线与交互叠层（支持 `settings_command_id`） |
| `iris.webdav` | 官方 Rust/SDK Wasm：多连接、授权 Origin、凭据、分页目录、`playable_folder`、播放与外挂字幕（经 `SourceDescriptor.badge` 声明 `"WebDAV"` 徽标，支持 `settings_command_id`，宿主零硬编码） |
| A-B 循环 | 原生 Session 能力；不再依赖计时插件 |
| `example.watch-stats` | 窗口计时与媒体概览：演示 `Init::has_feature` 特性探测与优雅降级、opt-in `subscribe_events`（`workspace_changed`/`media_closed`/`media_ended`/`seeked`）、`settings_command_id`、单插件工作区预设（`Manifest.preset` + 单元事件 `PresetActivated`/`PresetDeactivated` + `ActivatePreset { active }`）、`Widget::{Row, Badge}`、矢量 HUD（`OverlayNode::{Circle, Polyline}`）、`SetPaused`/`ShowOsd`/`CopyToClipboard`；不持久化、不联网 |
| `example.virtual-audio` | 独立 StreamStore 的 RandomAccess PCM 示例：演示 `OpenSourceEntry`、`QueueAdd`、`SourceEntry.badge`/`actions`（`SourceEntryAction`）、内联 `EnhancementResource::Blob` WebVTT 字幕附加、连续滑块与列表缩略图占位，无外网请求 |
| `example.slate-minimal` | 纯声明式无边框极简 Theme v2 + 声明式工作区单预设（`preferred_chrome_style: minimal` + `UiShellSpec` 隐藏标题栏/底缘悬浮底栏/零分割线/侧栏底端入口条/视口拖拽/贴边 `dock_margin: 0`、`corner_radius: 0`、`line: #00000000` + `preset: { name: "石板无框观影", ... }`），无 Wasm 实例 |
| `example.cinema-ui` | 纯声明式暗琥珀 Theme v2（`preferred_chrome_style: floating`，保留半透明 `dock_bg` 与显式 `danger`），无 Wasm 实例 |
| `example.daylight-studio` | 纯声明式浅色 Theme v2（`preferred_chrome_style: standard`，显式 `danger` 与细线静态 SVG 图标包），无 Wasm 实例 |
| `example.nordic-glass` | 纯声明式冰蓝暗色 Theme v2（`preferred_chrome_style: floating`，保留半透明 `dock_bg`、显式 `danger` 与圆润静态 SVG 图标包），无 Wasm 实例 |
| `example.pot-studio` | 纯声明式高密度双行工作台 Theme v2（`preferred_chrome_style: dual_row`，显式 `danger` 与几何静态 SVG 图标包），无 Wasm 实例 |

官方包来自 `crates/iris-plugin-guides`、`crates/iris-plugin-webdav`，采用与宿主版本解耦的独立版本（`0.1.0`，目标接口 `api_version: "0.0.1"`），在构建前生成到 `Resources/Plugins/` 并嵌入宿主（宿主版本号递增不会改动 `Resources/Plugins/` 的源码哈希）。宿主使用编译时摘要验证身份；第三方包不能自称 `iris.*`。官方包遵守同样的能力与资源检查。社区扩展插件放在作者自己的仓库里（Bilibili、红果短剧、YouTube、百度网盘、Slate 等目前在 [`iris-plugins`](https://github.com/iris-plugins) 组织下），通过公开 `iris-plugin-sdk`（`0.0.1`）构建并发布 `.irisplugin` 归档包。

用户包存放于应用数据目录 `plugins-v2/`（开发时可用 `IRIS_PLUGINS_V2` 指定受管安装目录）；不要手工修改其中的安装授权记录。状态位于 `plugin-v2-state/`，临时产物位于 `plugin-v2-temp/`。敏感凭据按安装身份保存在系统凭据库，不降级写明文。旧 `plugin_state/` 仅作为官方迁移输入，成功前保留旧资料和凭据；第三方插件不能借同 ID 领取旧凭据。

## 2. 从公开 SDK 开始

外部作者从 [iris-plugin-template](https://github.com/iris-plugins/iris-plugin-template) 开始，SDK 走 crates.io：`iris-plugin-sdk = "0.0.1"`（它会带上同版本的 `iris-api`）。两个 crate 的版本跟随插件接口版本，不跟随宿主版本，由 `.github/workflows/plugin-sdk-publish.yml` 发布（推 `plugin-sdk-v<版本>` 标签或手动触发，只上传 crates.io 上还没有的版本；凭据走 crates.io Trusted Publishing，不存长期 token）。**发布后**，只要改了 `crates/iris-api` 或 `crates/iris-plugin-sdk` 里会进入发布包的内容，就要在发版前把对应 crate 的版本号加一（`0.0.x` 下每次加一都视为不兼容版本，外部插件需手动升级依赖），否则 crates.io 上的旧版本与仓库源码不一致。下面的脚本用于本仓库内开发：

```text
rustup target add wasm32-unknown-unknown
python -B scripts/iris-plugin.py init ./my-plugin --id vendor.demo --name "示例插件" --template basic   # 支持 basic | source | theme
python -B scripts/iris-plugin.py pack ./my-plugin --dev-dir ./my-plugin/dist/dev
python -B scripts/iris-plugin.py open ./my-plugin/dist/dev        # 需 debug / devtools 构建与 IRIS_CONTROL；正式版用「开发者模式」里的按钮
python -B scripts/iris-plugin.py reload vendor.demo ./my-plugin/dist/dev
python -B scripts/build-example-plugins.py
python -B scripts/test-plugin-v2-examples.py --release   # 默认即为 --release
```

示例输出为 `target/plugin-v2/examples/*.irisplugin`，源代码见 [examples/plugins](../examples/plugins/README.md)（宿主回归测试用，写新插件请用上面的模板）。零第三方依赖 CLI `scripts/iris-plugin.py` 提供项目脚手架（`init`，内置 `MockHost` 单测、`rust-toolchain.toml` 与 GitHub Release 打包工作流）、确定性打包（`pack`，校验符号链接、路径、Wasm 魔数与体积限制，生成 Stored ZIP `<id>-v<version>.irisplugin`、`SHA256SUMS` 及可选 `--dev-dir`）以及经 `IRIS_CONTROL` 触发的 `open`/`reload`。Rust Guest 使用 `iris-plugin-sdk` 的 `export_typed_plugin!`（兼容 `export_plugin!`）、`guest` 与 `client::{Host, WasmHost, ScopedBlob, Init, crypto}`（含 `Init::has_feature` 与宿主持有密码学便捷封装），并可直接复用高层辅助模块：`window::WindowMap`（4 窗口上限与 `Generation` 代次重置）、`ops::*`（`PendingOps` 及类型化 HTTP/WS/TCP/Auth/Artifact/Hash/StateList 辅助）、`ui::{ModalBuilder, SidebarBuilder, SectionBuilder, StatusBadgeBuilder, ToolbarButtonBuilder, OverlayBuilder, playback}`、`source::{PageBuilder, SourceEntryBuilder, StreamBuilder}`（内置 40 KiB JSON 与 128 条目分页预算，支持 `badge`/`description`/`watched_ratio`/`action`/`playable_folder`/`breadcrumbs`/`fallback_url`/`start_position`/`chapters`）以及原生单测替身 `testing::MockHost`（`#[cfg(not(target_arch = "wasm32"))]`）。目标为 `wasm32-unknown-unknown`，无 WASI。C 的最小 ABI 夹具见 `crates/iris-plugin-sdk/tests/fixtures/contract.c`。官方 WebDAV 展示完整异步任务、Origin 确认、凭据、状态保存和目录分页。

包为 ZIP（Stored/Deflate）：根目录 `plugin.json`、可选 `plugin.wasm` 和 `assets/`。可执行 entry 必须为 `plugin.wasm`；纯主题不需要 entry。包校验拒绝路径穿越、链接、重复路径、ZIP64、过大条目及不支持的 ABI。安装容量、压缩/展开限制以架构规范为准。

```json
{
  "id": "example.timer",
  "name": "窗口计时",
  "version": "0.1.0",
  "protocol": 2,
  "abi": 2,
  "api_version": "0.0.1",
  "entry": "plugin.wasm",
  "permissions": ["read_state", "ui_status"],
  "commands": [{"id":"reset","title":"重置计时","context_menu":true}]
}
```

命令面板、快捷键与当前视口右键共用声明的命令；每插件最多 16 个右键项，菜单总共最多 32 个。清单支持可选 `settings_command_id`（必须指向 `commands` 中已声明的命令 ID），宿主将在「设置 → 插件 → 详情页」渲染「插件设置 / Settings」按钮一键触发该命令。

**前向兼容、特性探测与事件订阅（`protocol: 2 / ABI: 2 / api_version: "0.0.1"`）**：
- **接口版本控制（`PLUGIN_API_VERSION = "0.0.1"`）**：`plugin.json` 在安装、审核、加载与自动更新阶段须声明兼容的 `"api_version"`（例如 `"0.0.1"`）；`Manifest::validate()` 仅作语法级校验以便 `read_prior_manifest()` 继续展示并原地升级旧插件，实际兼容性由 `iris_api::check_api_compatibility` 按 Cargo SemVer `^P` 语义判定（`0.0.x` 要求精确相等，`0.x.y` `x>=1` 同次版本向后兼容，`>=1.0.0` 同主版本向后兼容）。宿主在 `HostEvent::Init` 中同步携带 `api_version: String`。
- **运行期特性发现（`Init.features` / `Init::has_feature`）**：宿主在 `HostEvent::Init.features` 中广播全部已解锁能力标识：`window_scope`、`async_storage`、`ui_shell_v1`、`ui_widgets_v2`、`ui_overlay_v2`、`playback_v2`、`queue_control`、`workspace_events`、`source_v2`、`inline_subtitle_blob`、`clipboard`、`state_list`、`subdomain_cookies`、`settings_command`、`preset_v1`、`playback_modes_v1`。插件在发出新命令、新控件或新叠层原语前应通过 `init.has_feature(...)` 探测并在旧宿主上优雅降级，避免因旧宿主不认识新增变体而触发校验失败。
- **Opt-in 增量事件与 `HostEvent::Unknown`**：为确保既有已编译 `ABI: 2` Wasm 插件零破坏，宿主仅向在清单 `subscribe_events` 中显式声明订阅的插件派发增量事件：`media_closed`（`HostEvent::MediaClosed`）、`media_ended`（`HostEvent::MediaEnded`）、`seeked`（`HostEvent::Seeked`）、`workspace_changed`（`HostEvent::WorkspaceChanged`）、`queue_changed`（`HostEvent::QueueChanged`）；`HostEvent::SourceEntryAction` 仅派发给在自身 `SourceEntry.actions` 中声明了该动作的插件；单元事件 `HostEvent::PresetActivated` / `HostEvent::PresetDeactivated` 仅在用户进入或退出该插件自身的预设模式时单播给所属插件（无需 `read_state`）。`HostEvent<T>` 携带 `#[serde(other)] Unknown` 兜底变体（SDK 自动忽略），保障新版插件可前向容忍未来宿主事件。
- **主题与预设前向容错（`decode_exact_with_open_keys`）**：宿主解析 `Manifest` 与 `HostCommand` 时对安全敏感字段（`permissions`、`network`、`entry`、`sources`、`commands`、`HostCommand` 变体与 `VirtualHls`）保持严格 `deny_unknown_fields`（禁止字段夹带），仅对 `theme`（含 `theme.shell`）与 `preset` 下的未知未来字段安全忽略并写入插件诊断警告；`UiThemeSpec`/`UiShellSpec`/`PresetSpec` 中的可选枚举字段遇到未知未来字符串自动降级为 `None`（非字符串类型仍严格拒绝）。

**播放快照、回放、队列、源操作与剪贴板**：
- 没有 `read_state` 时，命令事件的播放快照为空；拥有 `read_state` 时，宿主对 `PlaybackSnapshot` 任一字段变化执行去重广播 `StateChanged`（覆盖音量、静音、轨道、字幕显示/偏移/位置/副字幕、章节列表、循环、比例、旋转/镜像、音频延迟、缓冲时长、`max_volume`、`video_fps`、编解码器、`ended`、置顶/侧栏/语言/主题与队列摘要；私密流下不泄露外挂轨标题）。
- `control_playback` 开放完整类型化控制命令（全用强类型枚举，绝不透传原始 mpv 字符串）：`TogglePlayback`、`SetPaused`、`StopPlayback`、`SeekRelative`/`SeekAbsolute`/`SeekPercent`、`FrameStep`/`FrameBackStep`、`NextChapter`/`PrevChapter`/`SelectChapter`、`SubSeekPrev`/`SubSeekNext`、`SetSpeed`、`SetVolume`（`0..=150`）、`ToggleMute`、`OpenNext`/`OpenPrevious`、`ToggleFavorite`、`SetAbLoop`/`ClearAbLoop`、`SelectSubtitleTrack`/`SelectSecondarySubtitleTrack`/`SelectAudioTrack`、`ToggleSubtitles`/`ToggleSecondarySubtitles`、`SetSubtitleDelay`/`SetSubtitlePosition`、`SetAudioDelay`/`SetAudioEqPreset`/`SetAudioChannels`、`SetLoop`、`CycleAspect`/`SetAspect`、`RotateMedia`/`ToggleHFlip`/`ToggleVFlip`、`SetVideoEq`/`ResetVideoEq`、`SetDeinterlace`、`TakeScreenshot`、`ToggleFullscreen`、`SetAlwaysOnTop`，以及队列管理 `QueueRemove`/`QueueClear`/`QueuePlayIndex`/`SetQueueOrder`。
- 拥有 `media_source` 的插件可发送严格限定在自身已声明 `source_id` 内的 `OpenSourceEntry`、`OpenSourceFolder`、`SwitchVariant`（同时授予 `control_playback` 时可发 `QueueAdd`，单次 ≤ 200 项）；`SourceEntry` 另支持 `badge`、`description`、`watched_ratio`、右键动作 `actions`（触发 `HostEvent::SourceEntryAction`）与 `playable_folder`，`SourcePage` 支持 `breadcrumbs`，`ResolvedMedia` 支持 `start_position_secs`/`chapters`/`heat`/`skip`。
- `notifications` 除 `ShowToast` 外另开放 `ShowOsd` 轻提示；`ui_sidebar` 开放 `FocusSidebar`；无需额外权限即可使用 `CopyToClipboard`（≤ 64 KiB UTF-8），但宿主强制校验当前事件回合为真实用户交互（`Command` / 点击 `Action` / `ModalSubmit` / `SourceEntryAction`），严禁 `Tick` / `ViewTimer` / `Completed` 后台静默写剪贴板。

**声明式 UI 槽位、增量控件与矢量叠层（两层自由度哲学）**：
- **侧栏与弹窗（`UiSidebar` / `UiModal`）**：单面板上限提升至 **64** 分区、**512** 控件、容器嵌套深度 **≤ 4**；共用 `Widget` 控件树新增布局与富媒原语 `Row`、`Column`、`Card`、`Badge`、`Image`（远端 `NetHttp` 缩略图或安全子集静态内联 SVG，二选一），并为 `Label`/`Stat`/`Progress`/`Button`/`ListItem`/`StatusBadge`/`ToolbarButton` 增加色彩、禁用、提示与次级操作等可选样式字段；`SidebarSection` 支持 `collapsible`/`collapsed` 折叠；`PluginModal` 支持自定义 `width`（`320..=920`）、`max_height`（`240..=820`）与 `hide_footer`；`ViewTimer` 最小间隔放宽至 `250..=300_000 ms`（隐藏面板自动停表）。侧栏仅在存在活跃插件面板时显示「插件」标签。
- **底栏状态与工具栏槽位（`UiStatus` / `UiToolbar`）** 随底栏可用宽度变化。`UiStatus` 显示 **2 至 6** 枚徽标，每个插件经 `SetStatuses` 最多声明 **8** 枚。`UiToolbar` 有独立的内联槽位，底栏过窄时所有按钮移入「更多」。槽位可用时，按实测底栏逻辑宽度除以界面缩放比例计算。归一化宽度小于 1120 时最多显示 **2** 枚，达到 1120、1440、1760 时分别增至 **4、8、12** 枚。多出的按钮和徽标由 `+N` 打开 `PluginOverflow` 浮层。按钮 ID 与 `plugin_id` 一起标识操作。
- **视口叠层（`UiOverlay` / `TimedOverlay`）**：解除大面积 `OverlayNode::Box` 透明度封顶与强制边框，上限提升至 **256** 节点、总元素成本 **2,048**、`Bars` **256** 柱，并对齐校验与渲染边界（`Box` 圆角 `0..=64` / 描边 `0..=16`、`Line` 线宽 `0.5..=16`、`Text` 字号 `8..=160`、`Grid` `1..=32`、`Crosshair` `0.005..=1.0`）；新增矢量折线/多边形 `OverlayNode::Polyline`（≤ 256 点）与正圆 `OverlayNode::Circle`，`TimedOverlay` 文本弹幕/字幕（`CueContent::Text`）支持独立 `opacity` 与 `bg` 背景色。为确保完全可恢复，全局逃生键 `⌘⌥⇧R` / `Ctrl+Alt+Shift+R`（`ResetAppearance`）除禁用主题插件与关闭弹窗外，会同步清空全部静态与时间轴叠层，并自动禁用持有大面积不透明视口遮罩（`w * h > 0.65 && fill && opacity > 0.75`）的非主题插件以阻断重绘循环（良性参考线插件如 `iris.guides` 保持启用）。

**纯声明式与运行期主题及壳层契约（`UiThemeSpec` + `UiShellSpec`）**：
- 插件通过 `Manifest.theme` 或运行期 `HostCommand::SetTheme { theme: Option<Box<UiThemeSpec>> }` 声明视觉主题与可选壳层提示：包含 `mode`、23 项组件级色彩（含 `accent_text` 与 `danger`，支持 `#RRGGBB` / `#RRGGBBAA` 及 `#00000000` 全透明无边框分割线）、放宽的栏高/行高/圆角指标（`titlebar_height` `20..=96`、`dock_height` `28..=120`、`row_height` `18..=72`、`corner_radius` `0..=32` 及独立 `corner_radius_md`/`corner_radius_sm`）、`ui_font`/`mono_font`、最多 **128** 枚安全静态 `<svg>...</svg>` 图标覆盖（同时支持宿主图标覆写与插件自定义图标名）、`preferred_chrome_style`（`standard` / `floating` / `dual_row` / `minimal`），以及可选 `shell: Option<UiShellSpec>`。栏高和行高按标准档理解，随用户「界面大小」按比例变化，`density` 宿主忽略。自 `v0.0.31` 起窗口结构拆分为用户正交设置 `WindowFrame`（`Standard` / `Frameless`）× `DockStyle`（`Standard` / `Floating` / `DualRow`）× `FitWindowToVideoPreference`，`UiShellSpec` 字段明确区分为两类：
  - **直接生效的外观提示**：`hide_dividers`（隐藏标题栏/底栏边框、侧栏分区与边线以及底栏控件组竖向分隔线并保留原有间距）、`floating_dock_max_width`（`0` 表示全宽，其余钳制至 `420..=1600`）、`dock_margin`（钳制至 `0..=48`）。
  - **仅作建议的结构字段（advisory）**：`preferred_chrome_style` 与 `shell.{titlebar, dock, sidebar_entries, viewport_drag_window, fit_window_to_video, sidebar_width}` 不再直接改变窗口形态或覆盖用户布局，仅经 `AppModel::theme_suggested_layout` 解析为 `(WindowFrame, DockStyle)` 并在「设置 → 外观」以「主题建议布局」一键按钮供用户主动应用；协议字段与 `Init.features` 中的 `"ui_shell_v1"` 保持兼容以支持既有主题清单。顶层 `Manifest.chrome` 仍保持禁用；纯声明式包无须 `entry`。
- **权限、布局分离原则与零家长式配色篡改**：选用或覆写主题均须已授予 `ui_theme`（`Capability::UiTheme`），未授权 `select_theme` 返回 `Err(ErrorCode::Denied)`。壳层布局在 `iris-app::EffectiveShellConfig::resolve` 中严格按**用户设置决定窗口结构（`WindowFrame` × `DockStyle` × `FitWindowToVideoPreference`），活跃主题仅叠加上述 3 项外观提示**解析，切换主题绝不意外改写用户的边框、底栏样式或贴合视频开关。内置 6 套配色仍受 WCAG AA 单测保护；插件主题不再被强制改写对比度或色相，宿主仅强制 `window_bg |= 0xFF` 守护原生视频底层合成。所有宿主权限审核弹窗（`HostConsent`）始终锁定内置 `"graphite"` 渲染。无边框模式（`WindowFrame::Frameless` / `TitlebarMode::Hidden`）下，宿主保持无边框并在双端窗口模式下按顶部热区悬停（无阻断浮层时）或停靠侧栏展开（无论左侧或右侧）对称显隐 4 枚角部窗口控件：macOS 左上角为 3 枚原生红绿灯 + 第 4 枚原生样式蓝色 `Pin` 灯（位置与尺寸运行时取自原生按钮；左侧停靠侧栏顶部预留无边框 `titlebar_h` 避让头条），Windows 右上角为统一齐高 40px 四连窗口控制条（原生样式 `Pin` 置顶格 + 原生 `Min`/`Max`/`Close`，右侧停靠侧栏顶部预留无边框 `titlebar_h` 避让头条，保留 Win11 Snap Layouts 与 4px `HTTOP` 缩放边），双端共用指针离窗轮询与同侧顶角 OSD 避让；有媒体时顶部热区悬停另展开与底部悬浮底栏同宽的顶部信息条（面包屑 + 媒体信息，可拖窗），同时启用视口/空态拖拽移动窗口、在底缘悬浮底栏提供 `SidebarToggle`，并在侧栏提供兜底入口条（`Presets`、`Frameless`、`Pin`、`Settings`、条件 `UpdatePill` 及动态锚定的 Windows `☰` 应用菜单），同时视口右键常驻恢复入口。
- **3 态运行期 `SetTheme` 语义**：`HostCommand::SetTheme` 受 500ms 限流，并在宿主内按 `Manifest` / `Runtime` / `Cleared` 三态管理——初始生效静态 `Manifest`；`SetTheme { theme: Some(spec) }` 切换为 `Runtime` 覆盖；`SetTheme { theme: None }` 进入 `Cleared` 彻底清空（不回滚到 `manifest.theme`）；仅在插件重绑或重载时恢复 `Manifest`。非当前选中主题的插件发送 `SetTheme` 仅更新自身槽位，不置脏也不触发主窗口重绘。

**工作区预设与单插件预设模式（`preset_v1`）**：
- 每个插件最多拥有 **1 个**工作区预设：可通过 `Manifest.preset` 静态声明（纯声明式包无须 `entry` 亦可提供预设），或在运行期探测 `init.has_feature("preset_v1")` 后使用 `HostCommand::SetPreset { preset: Option<Box<PresetSpec>> }` 动态设置或清空（500ms 限流，与 `SetTheme` 一致采用 `Manifest` / `Runtime` / `Cleared` 三态槽位）。`PresetSpec` 不再包含独立 `id` 字段，仅保留 `name` / `description` / `icon` / `layout` / `playback` / `open_source_id`。SDK 提供 `iris_plugin_sdk::preset::{PresetBuilder, PresetLayoutBuilder, PresetPlaybackBuilder, set_preset, activate_preset, deactivate_preset}` 辅助构造器（`PresetBuilder::new(name)`）。
- **单向安全隔离边界**：插件预设在结构上禁止启用/禁用其他插件，也禁止引用其他插件的主题；`layout.theme: "self"` 受 `Capability::UiTheme` 门禁（未授权时自动忽略），内置主题 ID 仅限 6 个宿主允许值（`graphite`/`oled`/`nord`/`warm`/`daylight`/`paper`）；`open_source_id` 受 `Capability::MediaSource` 门禁且严格限定在所属插件自身已声明的 `source_id` 内；特权实时播放与窗口置顶项（`speed`/`aspect`/`volume_boost`/`audio_eq_preset`/`audio_channels`/`deinterlace`/`sub_pos`/`always_on_top`）受 `Capability::ControlPlayback` 门禁。
- **专属侧栏（`layout.exclusive_sidebar: true`）**：插件预设激活期间，侧栏只显示该插件自己的面板，隐藏「文件/源/队列/插件」标签条与插件管理入口；其他插件的侧栏面板、工具栏按钮和状态徽章同时隐藏。空白视口也不再显示打开本地文件、管理数据源和最近播放，只留一句提示。需要 `Capability::UiSidebar`；该插件没有在显示的侧栏面板时（未就绪、崩溃或已清空）自动退回普通侧栏，避免空侧栏。只改变显示，不改写用户保存的侧栏标签，退出预设即恢复；预设菜单、设置和应用菜单入口始终保留作为退路。旧宿主按开放键规则忽略该字段。
- **生命周期协作与用户交互门禁**：用户从标题栏右上角预设下拉菜单、命令面板、快捷键或插件详情页切入/切出插件预设（规范 ID `plugin:<plugin_id>`，与主题 `plugin:<plugin_id>` 对称）时，宿主自动单播单元事件 `HostEvent::PresetActivated` 与 `HostEvent::PresetDeactivated` 供插件同步开关弹幕/HUD/侧栏状态；插件在响应真实用户交互（`Command` / `Action` / `ModalSubmit` / `SourceEntryAction`）时可通过 `HostCommand::ActivatePreset { active: true | false }` 激活自身预设或退回 `"default"`，后台 `Tick`/`ViewTimer`/`Completed` 调用将返回 `ErrorCode::Denied`，且程序化激活同样校验对应权限（`ControlPlayback` / `UiTheme` / `UiSidebar`），禁止零权限插件借 `SetPreset` + `ActivatePreset` 越权改动播放或窗口状态。切回 `"default"` 始终完整恢复用户的个人基线配置，不污染 `settings.conf`。

插件可无需额外权限发送 `HostCommand::Log { level, message }`，由宿主统一 20 条/秒限流、脱敏后写入结构化日志及每插件 64 条诊断环形缓冲（超限丢弃记入 `dropped_logs`），与 `GuestError`、命令校验失败、Wasm trap 和实时 `Ledger` 配额一并呈现在插件诊断抽屉中。

### 升级插件接口前如何检查兼容性

`api_version`、协议与 ABI、`min_iris_version`、插件自己的发布版本分别检查。仓库索引满足最低应用版本时，宿主仍要验证接口兼容、权限和事件订阅。遇到不支持的接口，在加载 Wasm 前指出需要更新的是插件还是 Iris。版本缺失的旧清单按现有迁移规则处理。

`iris-plugin-host` 的 `released_guides_api_0_0_1` 回归固定了 `v0.0.27` 发布的 Guides 包和摘要。只要当前内嵌包与它逐字节相同就复用。将来更新内嵌包时，保留该发布归档作为独立测试夹具，分别验证旧包的实际装载结果和新包的审核结果。如果要改变兼容范围，同步更新迁移说明与测试预期。已发布的 API 和 SDK 需要先升版本，再更新官方包与摘要。

## 3. 运行时、ABI 与异步生命周期

每个安装身份共享一个 ControlStore；进程级 `WindowManager` 持有共享 `Arc<PluginHost>`，支持最多 `MAX_PLUGIN_WINDOWS = 4` 个并发插件窗口会话（第 5 个及以上窗口优雅降级为原生播放、不打开新插件会话），线协议按单调递增的 `window: Id` 会话纪元令牌与 `WindowOpened`/`WindowClosed` 事件隔离多窗及关窗重开。每路需要 Guest 读取的播放会话有独立 StreamStore，共享已编译 Module；目录或配置等待不占播放 Store。

控制面采用有界、严格 JSON；宿主导入 `host_submit` 立即返回请求 ID，后台完成以事件交付。回调不能阻塞等待网络或用户。64 位 ID/长度以十进制字符串编码，`u64(ptr,len)` 为高 32 位指针、低 32 位长度。消息上限 64 KiB、单次 Blob 1 MiB，错误表及导出签名见 [ABI 规范](PLUGIN_V2_ARCHITECTURE.md#4-abi-v2控制编码字节与所有权)。

Guest 输出和 Blob 需遵循转移/关闭约定；任何跨 Guest 调用保存 `Memory` 借用的实现都不符合契约。`memory.grow` 后必须重新取得范围。短读、EOF、取消各有明确返回值，不能把空缓冲当作未完成轮询。SDK 负责基础编解码与内存交接，但业务请求和资源仍须正确结束。

请求、窗口、媒体、seek、流上下文分别有作用域与代次。普通 seek 取消旧流读取，保留同窗口的目录/配置请求；切集或关闭撤销媒体作用域（`Role::Stream` HTTP、WS/TCP 套接字与私有临时产物），而控制面（`Role::Control`）HTTP 请求（`OriginLookup`/`HttpStart`/`HttpRead`/`HttpWrite`）、安装级状态读写（`StorageExecutor`）、OAuth 浏览器登录（`AuthExecutor`）与 `RequestOrigin` 仅绑定 `(window, generation.context)`，切视频不再误杀正在同步的侧栏/目录/配置或登录流程（`SourceResolve` 等可取消请求仍通过 `request_cancel` 立即中止并回收配额）。状态存储配额提升至单插件 **1 MiB** 总量 / **512** 键 / 单值 **48 KiB**，并开放 `Task::StateList { prefix }` 枚举键名。晚到结果在交付和应用前复核；取消中的作业仍占账本，直到实际退出。Epoch 是执行中断的墙钟机制，不能代替宿主 I/O 超时与取消。

## 4. 网络、登录和文件权限

网络同时需要传输能力（`net_http`/`net_ws`/`net_tcp`）与目的地授权（`net_hosts` 或 `net_public`）。`net_public` 仅允许公网，不自动允许私网。初始请求、每次重定向、DNS 解析后实际连接及宿主代发流/字幕/缩略图都使用所属插件的策略；公网请求不能借 NAS 授权跳进内网。

NAS 等私有服务经宿主确认具体 Origin 与地址集合（每插件持久化 `OriginStore` 上限提升至 **64** 条；`RequestOrigin` 仅需 `net_http`/`net_ws`/`net_tcp` 不再强绑 `ui_modal`，`BeginAuth`/`OpenAuth` 允许 `net_http` 或 `ui_modal` 触发）。HTTP 明文凭据另行确认，DNS 改变不能悄悄扩大授权。跨源时剥离敏感头；凭据、Cookie、OAuth state/PKCE 均受各自作用域、配额和期限约束：私网 `ConfirmedOrigin` CookieJar 保持严格精确源匹配，公网 `NetworkExecutor` CookieJar 支持受 `NetworkGrant`、≥ 2 级非公共后缀及 `Secure`/`__Secure-`/`__Host-` 不变量约束的 RFC 6265 `Domain=` 子域共享（绝不泄露至私网）。插件表单和域名匹配声明本身不算授权。

`read_state` 仅授予播放快照及当前授权媒体指纹（`HashCurrentMedia`），不授予任意文件读取。`annotations` 仅操作用户选定媒体的应用标记；私有临时产物（`ArtifactBegin` / `ArtifactWrite` / `ArtifactRead`）受配额目录隔离，仅作为惰性数据句柄使用。

## 5. 三种流源与媒体增强

| 流源 | 约定 |
|---|---|
| DirectHttp | 宿主拉取授权 HTTP 流（含远端 HLS 自动重写），校验备用表示与范围语义，可附独立音轨 |
| RandomAccess | Guest 根据 offset/len 提供有界字节，宿主处理 Range/HEAD/EOF |
| VirtualManifest | 结构化 `VirtualHls`；宿主生成仅含本会话能力 URL 的清单 |

原始 `.m3u8` 不能直接交给 libmpv；不支持的标签/格式明确失败，不回退未经清洗文本。会话令牌支持合法的重复 Range，不能跨会话复用。插件只负责字节和元数据，实际解复用、解码和硬件加速依赖媒体库与驱动。

`media_enhance` 允许受限字幕（支持远端 `RemoteResource`、私有产物 `Artifact` 或 ≤ 1 MiB 内联 UTF-8 `EnhancementResource::Blob`，支持 SRT/VTT/ASS 并严格拦截 `[Fonts]`/`[Graphics]`）、音轨、监看 LUT 与时间轴元数据。时间轴包含最多 1,000 个章节、256 个热力区间、64 个跳过区间；区间有序、不重叠，最多覆盖 7 天。跳过是用户点击操作，不会因提交元数据自动 seek。

TimedOverlayTrack 使用宿主播放时钟和驻留窗口，默认过去 30 秒至未来 120 秒；每插件至多 10,000 条/4 MiB，窗口外提交返回明确错误。长节目通过窗口分页加载；暂停/空轨道不持续驱动自身动画。标记、评分和颜色写应用数据库，不修改媒体文件。60/120Hz 与 4K 吞吐需另有实测报告。

## 6. 验证与贡献

```text
python -B scripts/check-project.py
cargo test --locked --workspace --future-incompat-report   # 含默认启用的纯 WAT ABI v2 契约测试
cargo clippy --locked --workspace --all-targets -- -D warnings
python -B scripts/test-plugin-v2.py --zig <Zig-0.14.1可执行文件>
python -B scripts/test-plugin-v2-official.py
python -B scripts/test-plugin-v2-examples.py
python -B scripts/plugin-ui-harness.py --bin target/release/iris   # 需 --features devtools，实窗几何与主题视觉回归
iris --check-plugin-runtime
```

`iris --check-plugin-runtime` 校验嵌入包并在实际宿主进程执行 JIT、实例化和回调，输出 JSON，不启动 UI 或读取用户插件。CI 在 Windows、macOS Intel/ARM 上运行真实 Guest。发布脚本对签名后的实际产物重复执行冒烟检查。配置了流水线不等于平台已验证，详见实施证据与 [总 issue #2](https://github.com/Alpenl/iris/issues/2)。

### 工具栏实窗验证

运行方法见[实窗交互测试](TESTING.md#键盘工具栏和跨窗口预览)。实窗脚本从 `ui_json.bounds.dock.w` 读取已考虑侧栏和浮动边距的底栏宽度，按 `ui_size` 独立换算，Small、Standard、Large、XLarge 的比例依次为 12/12、13/12、15/12、17/12。脚本同时核对宿主报告的 `layout_scale`。例如底栏宽 1440 且界面为 XLarge，归一化后约为 1016，最多显示两枚按钮。

`plugins.toolbar_total` 是符合显示条件的按钮总数，`toolbar_inline` 表示底栏是否开放内联槽位，`toolbar_visible` 是布局预计显示的数量。底栏隐藏或整组移入「更多」时预计数量为零。调试构建及 `devtools` 构建另外记录当帧的 `toolbar_buttons`、`toolbar_overflow_buttons` 和 `bounds.plugin_overflow`。两组按钮分别属于底栏和已打开的 `+N` 浮层，包含 `plugin_id`、`id`、`action_id` 和裁剪后的 `bounds`。验证交互时点击矩形中心并检查插件响应，几何测量本身无法证明点击生效。

旧快照没有按钮探针时仅检查数量上界。若还缺少 `ui_size`，按最宽松的 1× 比例估算上界。旧版隐藏底栏的预计数量可能非零，此时只检查总数和全局上限。可见底栏缺少有效实测矩形时，脚本报告未测量，避免用窗口宽度代替。
