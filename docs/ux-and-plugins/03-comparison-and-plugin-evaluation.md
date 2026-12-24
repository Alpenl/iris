# Iris vs 主流社区播放器横向对比 & 插件系统（protocol: 2）深度评估

> [!NOTE]
> **历史调研归档**：本文为 `v0.0.7` 阶段的横向对比与插件评估归档，部分现状描述（如旧设置项与早期插件边界）已被后续版本更新；现行架构与插件契约（`API 0.1.0`）请以 [ARCHITECTURE.md](../ARCHITECTURE.md)、[DECISIONS.md](../DECISIONS.md) 与 [PLUGINS.md](../PLUGINS.md) 为准。

> 本文结合 [01-current-system-audit.md](01-current-system-audit.md) 与 [02-community-players-research.md](02-community-players-research.md)，从快捷键、设置、交互、UI 定制与扩展生态五个维度对 Iris 进行横向对标，并对 Iris 当时 `protocol: 2 / ABI: 2` 插件系统的质量、自由度及两个核心设计问题给出源码级解答。

---

## 一、Iris vs 社区主流播放器横向对比矩阵

### 1.1 快捷键、设置与人机交互对比

| 评估维度 | **Iris（当前 v0.0.7）** | **IINA (1.4/1.5)** | **mpv + uosc** | **PotPlayer** | **VLC** | **MPC-BE / mpv.net** |
|---|---|---|---|---|---|---|
| **平台覆盖** | macOS + Windows（统一 GPUI） | 仅 macOS | macOS / Win / Linux | 仅 Windows | 全平台 | 仅 Windows |
| **快捷键上下文隔离** | **极优**：纯函数 `KeyContext` + `!TextInput` 防火墙 + 中文 IME 组合态零吞键 + 13 级反 Z 序 `Esc` | 良（原生 AppKit 隔离） | 中（依赖脚本自律） | 中（主窗与播放列表热键行为不一致） | 中 | 良 |
| **快捷键录制与管理** | 录制顺手、3-bit 媒体域防误报；**缺搜索、缺解绑、缺冲突覆盖/定位、全部重置无确认** | 可搜索、支持 Duplicate 改键 + 原始 `input.conf` 逃生口 | 纯文本 `input.conf`，表达力最强但零 GUI | 全功能可绑 + 全局热键，界面杂乱 | 图形化绑定，缺脚本联动 | **极优**：全表实时搜索 + 冲突清理 |
| **内置快捷键方案** | 3 套（Iris / mpv / PotPlayer），**无 IINA** | 多套（IINA / mpv / VLC / Movist） | 仅 mpv 默认 | 仅 PotPlayer 默认 | 仅 VLC 默认 | 默认 + 自定义 |
| **鼠标 / 触控板自定义** | 弱（仅 3 项固定开关；Windows 缺捏合） | **极优**（点击/双击/双指横纵滑/捏合均可映射） | 强（`input.conf` 可绑鼠标键与滚轮） | **极优**（全按键+修饰键+滚轮可配） | 弱 | 良（MPC-BE 统一表） |
| **设置信息架构** | 7 Tab 克制清晰、100% 无需重启、零配置系统网络；**缺设置搜索、部分项归属错位、`settings.conf` 缺 Fail-Closed** | **极优**：带全局设置搜索、常规/高级分层 | 纯文本 `mpv.conf`（极客友好、普通人难上手） | 极度庞杂（4 层树、易迷路） | 简洁/全部双视图（全部视图带搜索） | mpv.net 带可搜索 GUI 配置编辑器 |
| **场景模式 / 预设** | **行业领先**：`1B+` 稀疏补丁 + 个人基线保护 + `· 已微调` 透明提示 | 无同等基线隔离预设（1.5 有布局侧栏） | 可写 `profile`，但无可视化基线隔离 | 配置方案切换较重 | 无 | 无 |
| **工具栏按钮自定义** | **弱**：仅 8 个底栏按钮可显隐，**不可重排** | **优**：原生配置 OSC 形态与按钮排布 | **极优**：`controls=` 一行声明任意增删排布 | 支持换肤重塑（制作成本高） | **极优**：内置拖拽式工具栏编辑器 | 仅开关栏位 / 换图标主题 |
| **命令面板与键盘导航** | 有命令面板但覆盖窄/仅子串匹配；**弹窗/浮层/菜单/侧栏几乎无键盘导航** | 原生菜单 + 快捷键（无统一命令面板） | **极优**：`uosc` 全键盘可搜索 OSD 菜单 | 右键瀑布菜单深但鼠标依赖重 | 常规菜单导航 | 常规菜单 |
| **照片 + 视频一体化** | **独特优势**：同内核看图（ICC 色彩 + EXIF/HEIF 方向 + 缩放平移 + 缩略图条） | 不主打看图 | 可看图但无原生看图工作流 | 可看图但非重点 | 弱 | mpv.net 可看图但无缩略图条 |

### 1.2 扩展与插件体系横向对比

| 评估维度 | **Iris (`protocol: 2` Wasm)** | **IINA (1.4+ JS/WebView)** | **mpv (Lua / JS)** | **PotPlayer (皮肤/滤镜)** |
|---|---|---|---|---|
| **运行时与隔离** | **顶级**：Wasmtime `pulley64` 无 JIT 可执行页 + 无 WASI + 10 导入白名单 + Epoch 中断 + 21 维 `Ledger` 账本 | 中等：JS 运行时 + `Info.json` 声明，允许 `exec()` 与宽泛 `file-system` / `*` 域名 | **无沙箱**：直接本机进程权限，可执行任意命令与读写任意文件 | 本地 DLL/COM，无沙箱 |
| **网络安全与凭据** | **顶级**：传输与目标正交、DNS 钉扎防重绑定、宿主原生主题 Origin 确认窗、OS 凭据库按安装隔离 | 基础域名白名单（允许 `*`），无 DNS 钉扎与宿主独立 Origin 钉扎流 | 无隔离 | 无 |
| **分发与升级安全** | **顶级**：GitHub `owner/repo` 零配额校验 SHA-256、权限扩张拦截人工审核、播放中自动延迟热更新 | 优：内置插件中心 + GitHub 安装 | 差：手工拷脚本或第三方管理器 | 手工下载包 |
| **UI 扩展自由度** | **强受控（声明式）**：13 种 Widget（侧栏/弹窗）+ 7 种 OverlayNode + 固定底栏槽 + 18 字段配色/5 字段 Chrome | **极高**：WebView（任意 HTML/CSS/JS/WebGL）挂侧栏、视口叠层、独立窗 | **极高**：Lua 经 ASS/OSD 直接画任意像素/矢量 UI（可整套替换 OSC） | 皮肤包可完全重画界面 |
| **播放内核控制自由度** | **强受控**：仅 11 条高层 `HostCommand` + 14 字段只读快照，零原始 mpv 参数透传 | **极高**：`iina.mpv` 可直接读写 mpv 属性、发原生命令、挂 Hook | **完全开放**：直接操控 libmpv 全量属性、命令、Hook 与 GLSL Shader | 依赖 COM/滤镜链 |
| **开发者体验（DX）** | **偏硬核（当前短板）**：Rust `wasm32-unknown-unknown`、无 `async/await`、手写状态机、无热重载/脚手架/DevTools | **极优**：JS/TS + 完整 `.d.ts` + Web 开发者零门槛 + 浏览器调试生态 | **优**：单文件 Lua 即写即跑，文档与社区样本海量 | 门槛高 |

---

## 二、Iris 插件系统（`protocol: 2 / ABI: 2`）质量深度评估

### 2.1 综合评价：安全与架构是“准生产级标杆”，但 DX 处于“早期极客版”

| 质量维度 | 综合评级 | 核心实证（源码级） |
|---|---|---|
| **安全边界与防逃逸** | **A+（9.5/10）** | 零 JIT `pulley64`（无 `MAP_JIT`/`PROT_EXEC`）、无 WASI、严格 10 导入白名单、17 项最小能力、DNS 钉扎防重绑定、宿主原生 Graphite 渲染 Origin 确认防钓鱼、OS 凭据按 `installation_id + origin` 分桶、21 维 RAII `Ledger` 防资源耗尽、严格防重复键 `bounded_json`、GitHub 升级权限扩张强制 `Escalated` 审核。对比 IINA CVE-2026-47114，Iris 的安全底座明显领先同类开源播放器一个身位。 |
| **运行时架构与稳定性** | **A（8.8/10）** | `ControlStore` 与 `StreamStore` 双 Store 故障隔离（控制面 Trap 不中断已批准的 `DirectHttp` 播放）；`Generation { media, seek, context }` 严格拦截晚到结果且 Seek 不杀目录长任务；单锁 `Inbox` 预留生命周期槽防背压死锁；Fail-Closed 状态存储；播放中更新自动 `PendingPlaybackIdle` 播完热替换。 |
| **业务能力覆盖（数据/流/增强）** | **A-（8.3/10）** | `DirectHttp`（含远端 HLS 重写 + 块级校验）、`RandomAccess`（加密盘/私有分片）、`VirtualHls`（直播动态续期）、HTTP/WS/TCP + 宿主硬件密码学 + OAuth PKCE + CookieJar + `TimedOverlayTrack`（滑窗 10k Cue 弹幕）+ `SetTimelineMeta`（章节/热度/跳过）+ `MonitorLut` + `HashCurrentMedia` + `Annotations`，覆盖了视频站、网盘、NAS、弹幕、字幕、追番同步等 80%+ 高价值场景。 |
| **开发者体验（DX）** | **C+（5.8/10）** | 无 `async/await` 与 WASI，必须手写多阶段状态机、`operation_id` 路由、64 KiB 消息分片与背压重试（连官方 `iris-plugin-webdav` 都需 6 阶段手工状态机）；非 Rust 语言无官方 SDK；无热加载开发模式、无 `iris plugin new` 脚手架、无插件事件/配额 DevTools，错误仅显示泛型错误码。 |
| **UI 表现力与细节完成度** | **B-（6.8/10）** | 13 种 Widget 保证宿主风格绝对统一，但表现力偏基础（`Slider` 实际渲染成 `- / 数值 / +` 步进器、`Link` 仅复制不打开浏览器、`OverlayNode::Line` 不支持斜线、无图片卡片/网格）；且存在两处代码级缺口（见下表）。 |

### 2.2 源码排查发现的具体实现缺口（需修）

1. **纯动态 `SetTheme` 插件无法被用户激活（且外观页高亮误判）**：
   - `crates/iris/src/ui/settings/presets_and_plugins.rs:370, 465-478` 仅在 `manifest.theme.is_some() || manifest.chrome.is_some()` 时显示「应用主题」按钮；`appearance.rs` 与 `palette.rs` 均不列出插件主题。因此只申请 `ui_theme` 并在运行期发 `HostCommand::SetTheme` 的 Wasm 插件，用户完全没有入口选中它。另外当选中插件主题时，`appearance.rs:182-187` 会把内置 `graphite` 误标为当前选中。
2. **`Widget::PixelGrid` 校验与渲染尺寸口径冲突**：
   - `crates/iris-plugin-host/src/validation/ui.rs:120-124` 允许最大 `177 × 177`（QR Version 40），但渲染侧 `crates/iris/src/ui/plugin_ui/widgets.rs:190-195` 硬编码 `.take(96)`，超过 96×96 的二维码会被静默裁切而无法扫码。
3. **文档与代码轻微漂移**：
   - 宿主已收敛为单活跃窗口（`hub.rs:463-465`），但 `docs/PLUGINS.md:57` 及官方/示例插件仍残留 `windows.len() >= 4`；`docs/PLUGIN_V2_IMPLEMENTATION.md:231` 写“4 个示例插件”，实际仓库有 3 个（`cinema-ui`、`watch-stats`、`virtual-audio`）；`variants` 上限在校验层为 32、在 `stream/prepare.rs` 为 64。

---

## 三、自由度全景：为什么呈现“哑铃形态”？

Iris 插件系统的自由度不是笼统的“高”或“低”，而是刻意设计的 **“哑铃分布”**：

| 维度 | 自由度 | 允许做什么 | 明确禁止 / 缺失什么 |
|---|---|---|---|
| **网络协议与媒体流接入** | **很高** | HTTP/WS/TCP、OAuth PKCE、Cookie/OS 凭据、3 种流模型（含虚拟 HLS 直播与加密随机读）、动态多源与分页浏览 | 禁止绕过宿主直连未授权私网；不能直接把未清洗 `.m3u8` 喂给 mpv |
| **视听附加信息（增强层）** | **高** | 外挂字幕（SRT/VTT/ASS）、外挂音轨、`.cube` 监看 LUT、章节/热度/跳过区间、宿主时钟滑窗弹幕（10k Cue）、媒体评分/标点 | 不能碰实时视频像素与音频 PCM；不能加载自定义 mpv GLSL Shader；跳过区间不能静默强制 seek |
| **播放控制与状态感知** | **中低** | 11 条高层播放控制命令（播放/跳时/倍速/音量/静音/切集/收藏/A-B 循环）+ 14 字段 5Hz 播放快照 | 不能切音轨/字幕轨/画面比例/旋转/全屏/截图/改队列；快照无轨道列表、编码/分辨率/HDR、窗口几何、全屏态 |
| **UI 界面与布局定制** | **低（强受控）** | 侧栏固定 Tab 垂直控件树、460×540 弹窗、1 个底栏状态胶囊、固定槽位按钮、基础矩形/横竖线/文字/柱状图视口叠层、18 字段配色与 5 字段 Chrome 开关 | **不能重排宿主按钮**、不能改标题栏/侧栏结构、不能画自定义进度条/斜线/圆形/图片卡片、不能监听鼠标悬停/移动/拖拽、不能改字体族或安全弹窗样式 |
| **本地文件与系统工具** | **极低（安全红线）** | 当前授权媒体的哈希指纹（`HashCurrentMedia`）、私有临时 Artifact（1 GiB）、私有 KV（256 KiB） | 零任意目录读取/扫描、零磁盘导出（`export_files` 已移除）、零本机 CLI 调用（`external_tool` 已移除） |

---

## 四、两个核心专题问题的源码级深度解答

### Q1：「我想使用一个插件重新排列界面上的所有按钮，可以做到吗？」

**明确答案：完全不能做到。**（无论直接配置，还是“隐藏原按钮再自己画按钮”的绕路方案，均被当前代码彻底阻断。）

#### 1. 宿主 UI 拓扑全硬编码的源码铁证
- **标题栏**（`crates/iris/src/ui/titlebar.rs:40-108`）：顺序写死为 `[mac交通灯] | IRIS | 分割线 | 媒体面包屑 | 元信息? | 更新胶囊? | 预设胶囊 | 置顶按钮 | [win窗口按钮]`，插件无权增删或重排其中任何一项，只能整体 `hide_titlebar: true`。
- **侧栏**（`crates/iris/src/ui/sidebar/mod.rs:62-255`）：顶栏按钮与 4 个标签页（`Files` / `Sources` / `Queue` / `Plugins`）顺序写死；连左右停靠边（`directory_side`）都未向 `ChromeLayoutSpec` 开放。
- **底栏 Dock**（`crates/iris/src/ui/controls/mod.rs:124-159, 291-394` & `fields.rs:359-591`）：固定为：
  ```text
  [侧栏按钮(左)] → [播放/上下集/时间/AB] → [弹性空白] → [plugin_status] → [plugin_toolbar] → [画质/截图/循环/比例/字幕/音轨/倍速/更多/音量] → [命令面板/信息/收藏/设置/全屏] → [侧栏按钮(右)]
  ```
- `ChromeLayoutSpec.hidden_dock_buttons` 在整个 UI 代码中**只检查 8 个固定 ID**（`screenshot`, `loop`, `aspect`, `subtitles`, `audio`, `speed`, `info`, `favorite`），并且是与用户设置做**纯并集叠加**（只能藏得更多，不能覆盖显示）。其余全部核心按钮（播放、上下集、音量、更多、命令面板、设置、全屏、侧栏切换、照片模式全部按钮）都不受其影响。

#### 2. 为什么“先藏掉再靠 `ToolbarButton` / `OverlayNode::Button` 自己画”也不行？
1. **核心按钮藏不掉**：强行自画只会出现双份重复按钮。
2. **插槽位置锁死**：`ToolbarButton` 只能挤在底栏右侧 `plugin_toolbar` 一个子槽中（跨插件按 `plugin_id` 字母序排列，窄窗直接隐藏）；`OverlayNode` 仅覆在视口区内，碰不到标题栏与底栏。
3. **缺少对应 `HostCommand`**：插件没有命令能弹出宿主的字幕/音轨/倍速/更多/预设 Popover，也不能执行截图、单曲循环、画面比例、信息面板、设置、命令面板、全屏或侧栏开关。

---

### Q2：「大部分插件需要更改主题软件吗？」

中文里的“主题软件”存在两种常见含义——**① 更改软件主题/外观（Theme / Chrome）** 与 **② 更改主体软件（宿主本体源码）**。下面分别给出基于源码与社区生态的明确结论：

#### 维度一：大部分插件需要更改「软件主题 / 外观（`ui_theme`）」吗？

**答案：完全不需要。**

- **仓库内实证**：5 个官方与示例插件中，只有 `example.cinema-ui`（零 Wasm 纯 JSON 皮肤包）申请了 `ui_theme`；其余 4 个功能型插件（`iris.guides`、`iris.webdav`、`example.watch-stats`、`example.virtual-audio`）全部零触碰主题。
- **社区生态实证**（见 [02-community-players-research.md](02-community-players-research.md) 第二节）：在现代原生 UI 完善的播放器（如 IINA）生态中，**95% 以上的高人气插件（网盘/视频站/字幕/弹幕/SponsorBlock/追番同步/书签）都不改外观，也不应该改外观**。功能插件改主题反而会破坏用户偏好的配色，造成多插件样式冲突。
- **Iris 的正确隔离机制**：Iris 刻意把 `ui_theme` 设计为**互斥的全局单选槽**（`Settings.theme_id = "plugin:<id>"`），只有用户显式点选的那一个皮肤插件生效，避免多插件打架；且支持一键 `⌘⌥⇧R` / `Ctrl+Alt+Shift+R` 瞬时回退原生 `graphite`。

#### 维度二：大部分插件需要更改「主体软件（Iris 宿主核心代码）」吗？

**答案：分两类——常见“内容接入 + 观看辅助 + 配色皮肤”插件 80% 以上无需改动一行宿主代码；但“深度界面改造 / 像素音频流处理 / 调用本机工具”类插件会直接撞上协议硬墙，必须改宿主。**

| 无需改宿主，纯靠 `iris-plugin-sdk` 即可完成 | 必须改宿主（`iris-api` / `iris-plugin-host` / `iris`）才做得出来 |
|---|---|
| • 视频站与媒体库：B 站、YouTube、Emby、Jellyfin、Plex、OpenList<br>• 网盘与私有协议：WebDAV、S3、阿里云盘/百度网盘、加密盘、纯 Wasm SMB/SFTP<br>• 弹幕与直播聊天（WS 实时 + 滑窗 `TimedOverlayTrack`）<br>• 外挂字幕搜索、本地哈希匹配下载与在线翻译<br>• SponsorBlock / 跳过片头 / 章节 / 进度条热度图<br>• 观看历史同步 / 追番打卡（Trakt/Bangumi，支持扫码与 OAuth PKCE）<br>• `.cube` 监看 LUT 预设切换<br>• 媒体批注同步（评分/颜色标签/时间点）<br>• 纯配色 / 紧凑 / 无边框皮肤包 | • **重排界面所有按钮 / 修改标题栏或侧栏结构**<br>• **自定义进度条/缩略图预览条或图片瀑布流卡片 UI**<br>• **可交互画布叠层**（框选裁切、画斜线/圆/曲线、拖拽控制点）<br>• **截图二次处理 / 视频帧 OCR / 实时音频波形频谱**<br>• **调用本机 CLI 或写用户磁盘**（FFmpeg 剪辑、本地 Whisper 语音识别、yt-dlp、导出 `.srt`/`.edl`）<br>• **细粒度播放与窗口脚本**（按规则自动切音轨/字幕轨、读取分辨率/HDR/编码、自动去黑边、加载自定义 GLSL Shader）<br>• **原生 DASH (`VirtualDash`) 或 Widevine DRM 流** |
