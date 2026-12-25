# “Core 不可改，其余皆可自定义”：PotPlayer 皮肤架构调研与 Iris 下一版高自由度声明式 UI & 能力边界设计方案

> [!NOTE]
> **历史设计稿归档（非现行规范）**：本文为 2026-12-03（`GPUI 0.2.2` / `v0.0.7` 时期）的前期调研与方案讨论稿，文中的未决问题与早期槽位/兼容设想均已由后续 `GPUI 0.3.0` + `API 0.1.0` 实现取代并收敛为纯视觉 `UiThemeSpec` + `UiShellSpec`、正交 `WindowFrame × DockStyle` 与声明式 `workbench_view`；现行实现请以 [ARCHITECTURE.md](../ARCHITECTURE.md)、[DECISIONS.md](../DECISIONS.md) 与 [PLUGINS.md](../PLUGINS.md) 为准。

> **产品定调（2026-12-03 拍板）**：
> 1. **核心原则**：除 `core`（播放/色彩/安全/沙箱内核）不可更改外，其余 UI 形态、按钮位置、视觉样式、交互映射皆可高度自定义——作为下个版本的核心主题。
> 2. **架构范式**：**能力固定由软件本体定义，样式与位置通过“宿主原生声明式槽位表 + 主题样式引擎”自由修改**，且可由纯声明式主题插件或工作区预设整体分发。
> 3. **能力演进**：面向高自由度放开更多合理能力，但必须具备**清晰坚硬的边界取舍**——明确什么该放开、什么加护栏放开、什么绝不能放开。
> 4. **暂缓项**：插件生态推广/跨语言开发（JS/TS）以及 `#114` 实机验收暂不前置。

---

## 一、PotPlayer 皮肤架构深度拆解：为什么它强，Iris 该学什么、弃什么？

### 1.1 PotPlayer（`.dsf` / `VideoSkin.xml`）高自由度的四个本质原因

PotPlayer 的 `.dsf` 本质是一个重命名的 ZIP 包，内含 `VideoSkin.xml`（可通过 `#include` 拆分为 `Top.txt`、`BottomVideo.txt` 等片段）与 PNG 切图资源。它之所以能在不写一行插件代码的前提下，把同一个播放器变成“复古硬件面板”“极简无框影院”“专业审片双栏”等截然不同的形态，靠的是四条非常精准的架构设计：

1. **能力固定字典 + 视图彻底解耦（`SkinSupport.txt` 机制）**
   - 皮肤文件**绝不能发明新的底层命令**，每个 `<Button>` / `<Slider>` 必须绑定宿主预置的固定 `CmdID`（左键动作）与可选 `AltCmdID`（右键副动作），以及 `StateID`（根据播放/暂停/静音/置顶等宿主状态切换高亮与图标）：
     ```xml
     <Button CmdID="CMD_PLAY" AltCmdID="CMD_STOP" StateID="STATE_PLAYING" ... />
     <Slider CmdID="CMD_POSITION_TRACK" ... />
     ```
   - 这精准印证了 **“能力归宿主，样式与位置归声明式皮肤”** 的正确性：零代码执行风险、零内核注入风险，却能把表面形态改得天翻地覆。
2. **窗口外框与悬浮控制层分离（`MainSkinAreaOscFrame` / `MainSkinAreaOscInside`）**
   - 通过 `Align="Top | Bottom | Left | Right | Client"`，皮肤能自由决定控制条是停靠在底部、顶部还是悬浮在画面之上，决定进度条独立占一行还是与按钮同行，以及独立定义全屏/无框模式下的 HUD 排布。
3. **按钮微交互映射（主动作 + 右键副动作）**
   - 单个控件即可绑定左右键两种能力（例如左键播放/暂停、右键停止；或 Iris 现有的倍速按钮左键弹窗、右键复原 `1.0×`），极大地压缩了按钮占用的视觉面积，却保留了极客级操作密度。
4. **纯数据声明包，零门槛分发与替换**
   - 皮肤只是一个声明式资源包，不依赖编译环境，支持按“窗口/全屏/音频/迷你”不同模式切换布局片段。

### 1.2 PotPlayer 必须舍弃的历史包袱（以及 Iris 在 GPUI 上的现代升级）

| 维度 | PotPlayer `.dsf` / VLC Skins2 的旧时代做法 | 旧做法的痛点 | **Iris 的现代 GPUI 替代方案** |
|---|---|---|---|
| **视觉资产** | 位图雪碧图切片（`ImageLeft/ImageTop` PNG） | 高分屏模糊、改一个色号要重切整张图、字号缩放错位 | **语义化 Token 配色/圆角/边框/材质 + 矢量 SVG 图标**（支持主题包提供经静态校验的单色 SVG 图标覆盖），天生支持 Retina / 175% DPI 与 85–135% 缩放 |
| **定位方式** | 绝对像素坐标（`Left="-270" Top="-57"`） | 窗口缩窄时按钮互相重叠裁切、双平台字宽不一致直接崩 | **声明式 Flex 槽位表（Zone / Row / Spacer / Group / Separator）+ 响应式折叠优先级 `priority`**，借鉴 `uosc` `controls=` 与 VLC 工具栏编辑器 |
| **容错与安全** | XML 拼错静默回退；无对比度检查；无框皮肤可能藏掉关闭/设置导致困死用户 | 黑底黑字不可读、无路退出、调试困难 | **WCAG 4.5:1 对比度底线（兼容亮/暗色系）+ 三重逃生护栏 + 安全确认窗强制原生主题 + 结构化校验报错** |
| **配置协同** | 皮肤与用户个人偏好割裂，用户微调不方便 | 换皮肤就丢习惯 | **一套统一 Schema**：用户设置可视化微调、工作区预设（`1B+` 稀疏补丁）与皮肤插件三者共用同一套布局与主题结构 |

---

## 二、总体架构蓝图：“Core 不可改，Shell 全面可声明式定制”

在 Iris 现有的五层单向依赖中，边界划得极其自然：

```text
┌─────────────────────────────────────────────────────────────────────────────┐
│  【高自由度可自定义层：Shell / Appearance / Layout / Input】                   │
│  crates/iris (UI 渲染与交互) + iris-app (工作台状态) + iris-api (声明式契约)    │
│                                                                             │
│  ✓ 窗口布局与区域形态（标题栏/单双行控制栏/顶底悬浮/全屏独立HUD/侧栏/OSD位置）  │
│  ✓ 声明式槽位表（全部按钮与组件任意增删、排序、分组、跨区摆放、左右键动作映射）  │
│  ✓ 深度主题样式（明/暗配色、组件级Token、进度条样式、圆角密度、安全SVG图标集）  │
│  ✓ 全量输入定制（快捷键搜索/解绑/交换/IINA方案 + 鼠标按键/滚轮/触控板手势）     │
│  ✓ 受控扩展能力（更丰富的只读播放元数据 + 安全高层控制命令 + 更好用的控件）     │
└───────────────────────────────────────┬─────────────────────────────────────┘
                                        │ 严格语义命令 / 只读快照 / 能力校验
┌───────────────────────────────────────▼─────────────────────────────────────┐
│  【不可更改的硬核底座：Immutable Core & Security】                            │
│  crates/iris-core + crates/iris-base + crates/iris-mpv + iris-plugin-host   │
│                                                                             │
│  ✗ 播放状态机 / libmpv 零命令注入 / 硬件解码 / 色彩空间与 ICC 渲染管线         │
│  ✗ 零配置系统网络 / DNS 钉扎 / 私网防穿透 / OS 凭据库隔离 / 日志统一脱敏       │
│  ✗ Wasmtime pulley64 零 JIT 沙箱 / 无 WASI / 21 维资源账本 / 权限审核流       │
│  ✗ 输入安全基座（!TextInput / IME 组合态 / 13 级 Esc / 逃生键 / 原生确认窗）   │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## 三、强边界取舍清单：什么放开、什么加护栏放开、什么绝不能放开

> 这是本方案最核心的纪律文件。凡未来新增自定义能力或插件 API，必须先对照此表定级。

### 🟢 绿区：全面放开（下个版本核心交付）

| 域 | 放开的具体能力 | 为什么应该放开 |
|---|---|---|
| **1. 窗口与控制栏形态** | • 标题栏：常规停靠 / 无边框顶部悬停唤醒（**补为原生开关**）/ 极简模式<br>• 控制栏位置：底部停靠 / 底部悬浮胶囊 / 顶部停靠 / **独立全屏 HUD 形态**<br>• 控制栏行数：**单行**（现行紧凑风）vs **双行**（进度条独立占满上行，按钮在下行居中或左右对齐——类似 PotPlayer/IINA/YouTube）<br>• 进度条样式：跨缝细线 / 内嵌标准条 / 胶囊圆角条、轨道粗细、是否常显手柄圆点<br>• 侧栏：左/右停靠、宽度、停靠推挤 vs 悬浮覆盖、4 个 Tab（文件/来源/队列/插件）排序与按需隐藏<br>• OSD / Toast：锚点位置（顶中 / 顶左 / 顶右 / 底中），拆离“持久加载态”与“瞬态 OSD/Toast” | 决定播放器“顺不顺手”的 80% 直观体感都来自布局形态，纯声明式数据结构完全不触碰 Core 稳定性。 |
| **2. 全部按钮声明式槽位表** | • **覆盖全部区域**：标题栏（`titlebar`）、视频底栏（`dock_video`）、音频底栏（`dock_audio`）、看图底栏（`dock_photo`）、全屏底栏（`dock_fullscreen`，默认继承视频底栏，可独立定制）<br>• **全部内置原子控件开放增删重排**（约 30+ 项，不再限于旧的 8 项显隐）：播放/暂停、上一项、下一项、快退、快进、逐帧前后、时间读数、进度条（可放单行内嵌或独立行）、A-B 循环、画质选择、截图、单曲循环、画面比例、字幕、音轨、倍速、更多、音量条、静音、命令面板、媒体信息、收藏、置顶、预设切换、侧栏切换、设置、全屏、品牌 Logo、面包屑、编码元信息、照片缩放/1:1/适应/旋转/翻转/缩略图条<br>• **布局原语**：`spacer`（弹性空白，轻松实现居中播放组！）、`separator`（分割线）、`group`（视觉胶囊分组）、`plugin_status` 槽、`plugin_toolbar` 槽<br>• **自定义动作按钮**：任意核心 54 动作或已安装插件命令都可直接挂为槽位按钮，支持可选 `alt_action`（右键副动作，借鉴 PotPlayer `AltCmdID`） | 精准回应“重排所有按钮”诉求；同时把 `LayoutProbes` 锚点从硬编码节点解耦为按 `ControlId` 注册，按钮拖到哪 Popover 就跟到哪。 |
| **3. 深度视觉主题（Theme v2）** | • **支持浅色 + 暗色双基调**（打破目前仅限暗色主题的限制）<br>• **组件级 Token 扩展**：窗口底色、标题栏底色、底栏/悬浮栏底色与透明度、侧栏底色、卡片/浮层底色、边框粗细与色值、主/次/弱文字色、按钮悬停/激活色、进度条轨道/缓冲/播放/A-B/标记色、圆角阶梯、控件密度（紧凑/标准/宽松）<br>• **字体偏好**：允许切换安全系统字体族（UI 字体 / 等宽数字字体，缺失自动回退） | 纯样式令牌扩展零安全风险，让“PotPlayer 风格”“IINA 悬浮玻璃风”“Zed 极简直角风”“明亮日间审片风”全部可一键切换。 |
| **4. 完整快捷键与鼠标/手势映射** | • 快捷键：设置与快捷键页实时搜索、支持解绑清空、冲突一键覆盖/定位、「全部恢复默认」二次确认、新增 `IINA` 预设方案、配置/键位 JSON 导入导出<br>• 鼠标与触控板：左键单击/双击、中键、侧键、滚轮（及 `Ctrl/Cmd/Shift + 滚轮`：调音量 / 寻址 / 缩放 / 调倍速）、全平台捏合缩放<br>• 命令面板：自动收录全部 54 核心动作 + 英文/action_id/拼音首字母模糊匹配 | 输入手感与自定义自由度是桌面工具软件留存的核心。 |
| **5. 插件高价值受控能力增量** | • **只读 `PlaybackSnapshot` 扩容**：补充音轨/字幕轨/视频轨摘要列表、分辨率/帧率/编码/色彩元数据、窗口全屏状态、A-B 循环起止点<br>• **新增安全高层 `HostCommand`**：`SelectSubtitleTrack`、`SelectAudioTrack`、`ToggleSubtitles`、`SetSubtitleDelay`、`CycleAspect`、`TakeScreenshot`、`ToggleFullscreen`、`ActivatePreset`（归入 `ControlPlayback` 能力）<br>• **现有 UI 控件补强**：`Widget::Slider` 升级为真正可拖拽滑块；修复 `PixelGrid` 96px 截断与动态 `SetTheme` 激活入口；`ListItem` 评估复用现有缩略图管线支持安全图标/封面 | 零破坏安全模型的前提下，把“自动选轨/字幕助手/画质信息板/追番联动/遥控插件”等高需求场景全部打通。 |

---

### 🟡 黄区：有条件放开（必须配套硬护栏）

| 能力 | 放开形式 | 强制护栏（缺一不可） |
|---|---|---|
| **隐藏逃生类控件（`settings` / `palette` / 窗口关闭 / 标题栏）** | 允许皮肤或用户在底栏/标题栏里隐藏任意按钮（做到真正的“极致极简无按钮纯画面”） | ① 窗口顶缘悬停永远可唤出原生标题栏与关闭/恢复控制；<br>② 视口右键菜单底部**强制保留**「设置」与「恢复默认外观」不可隐藏；<br>③ 全局保留键 `⌘⌥⇧R` / `Ctrl+Alt+Shift+R` 永远不可被覆写。 |
| **主题包自定义图标集（SVG Icon Pack）** | 允许主题包按内置 `Icon` 枚举名覆盖单色矢量图标（改变播放器图标气质，如 Material / Fluent / 极细线条） | 仅接受**纯静态安全 SVG 子集**（白名单 `<svg>`/`<path>`/`<circle>`/`<rect>`/`<line>`/`<polyline>`/`<polygon>`，严格拒绝 `<script>`、`<foreignObject>`、`<image>`、外部 `href`、事件属性，大小限 ≤ 16 KiB/个、总数 ≤ 64 个）；渲染色值由宿主 `ThemeTokens` 驱动确保对比度。 |
| **Wasm 插件动态更新主题/布局（`SetTheme` / `SetChrome`）** | 仅当用户在外观页显式选中该主题插件时生效（例如随封面主色动态换强调色，或随昼夜切换明暗主题） | ① 维持**全局互斥单选槽**（绝不多插件合并打架）；<br>② 强制过亮/暗双基调 WCAG 4.5:1 对比度底线校验；<br>③ 频控限流（如最高 2 次/秒，防高频闪烁攻击或重绘卡死）。 |
| **视口 `OverlayNode` 矢量增强** | 后续按需补充斜线、圆/圆弧、折线路径（解决当前 `Line` 只能横竖画的局限） | 依然严格有界（节点数、展开元素数与内存上限受 `Ledger` 监管），不暴露任意像素帧缓冲或通用鼠标移动轨迹高频回调。 |
| **自定义控件参数（如按钮仅显示图标 / 图标+文字 / 仅文字）** | 允许在槽位项上配置极简展示模式（`icon_only` / `label` / `compact`） | 由宿主统一计算最小可点击热区（如 ≥ 24×24px）与窄窗自动折叠优先级，防止按钮挤爆或点不到。 |

---

### 🔴 红区：绝对不能放开（不可妥协的架构与安全底线）

| 红线领域 | 绝不放开的具体项 | 为什么必须锁死 |
|---|---|---|
| **1. Core 播放与色彩管线** | 禁止向主题或插件透传原始 `mpv` 命令/选项字符串；禁止插件读取实时视频帧像素；音频 PCM 只能经用户单独授权的 `read_media_audio` 从本地文件分段读取，不接触播放管线；禁止干扰主视口 ICC / 色彩空间渲染管线 | 防重演 IINA CVE-2026-47114 命令注入；守住 Iris“色彩准确 + 硬解低功耗”的内核立身之本（`DECISIONS.md` §1.3、§3.5）。 |
| **2. 零 JIT 沙箱与系统边界** | 禁止开启 Wasm JIT 可执行页；禁止引入 WASI、任意本机子进程 `exec()`、任意本地文件系统扫描/写盘；禁止绕过 DNS 钉扎与私网 Origin 确认 | 维持全进程无 `PROT_EXEC`、macOS 零高危 entitlement 与免受供应链投毒的核心安全壁垒。 |
| **3. 安全弹窗与异常 UI 免疫** | 宿主权限审核弹窗、私网 Origin 确认弹窗、Fail-Closed 损坏保护提示、系统更新签名警告**永远使用宿主原生高对比度主题与固定布局** | 防止恶意主题插件通过“透明字/改文案位置/把拒绝按钮画成同意”进行点击劫持与权限欺骗。 |
| **4. 输入防火墙与焦点纪律** | 禁止任何主题/布局/插件绕过 `!TextInput`、`!Modal` 防火墙、破坏中文 IME 组合态、劫持 13 级 `Esc` 剥离或占用 `RESERVED_SHORTCUTS` | 保证用户永远不会“打字误退出”或“被恶意布局锁死在窗口里”。 |
| **5. 拒绝在主窗口引入 WebView 或任意可执行前端脚本** | 不做 HTML/CSS/JS WebView 替换主控栏 | 避免内存/启动膨胀、避免焦点与合成层失步、避免重演跨版本主题脚本大面积崩溃。 |

---

## 四、统一声明式布局与主题 Schema 设计草案

这套设计最省力、最不制造重复抽象的关键在于：**用户自定义、工作区预设、声明式皮肤插件三者共用同一套数据结构**（定义在 `iris-api`，被 `iris-core` / `iris-app` / `iris` 直接消费，**零额外转换适配层**）。

### 4.1 声明式槽位表结构（`ShellLayoutSpec`）

```rust
/// 宿主提供的全部原子控件清单（能力固定由本体定义，外观与位置可任意编排）
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostControlId {
    // ── 窗口与标题栏类 ──
    Brand,                  // "IRIS" 标识
    Breadcrumb,             // 文件夹 / 文件名面包屑（含弹性截断）
    MediaMeta,              // 分辨率 / 编码 / 帧率元信息
    UpdateBadge,            // 客户端更新提示胶囊
    PresetSwitcher,         // 工作区预设切换胶囊（自动带 Popover 锚点）
    AlwaysOnTop,            // 窗口置顶
    SidebarToggle,          // 展开/收起侧栏
    CommandPalette,         // 命令面板
    Settings,               // 设置中心
    Fullscreen,             // 全屏切换

    // ── 媒体播放传输类 ──
    PrevMedia,              // 上一个媒体
    NextMedia,              // 下一个媒体
    PlayPause,              // 播放/暂停
    SeekBack,               // 快退
    SeekForward,            // 快进
    FrameBack,              // 上一帧
    FrameForward,           // 下一帧
    Timeline,               // 进度条（可内嵌在单行中，或独立占据一行）
    TimeReadout,            // 当前时间 / 总时长（点击切换剩余时间）
    AbLoop,                 // A-B 循环状态与切换

    // ── 视听与控制类 ──
    StreamVariant,          // 清晰度/码率切换（带 Popover 锚点）
    Screenshot,             // 截图
    LoopToggle,             // 单曲循环
    AspectCycle,            // 画面比例
    Subtitles,              // 字幕（带 Popover 锚点）
    AudioTrack,             // 音轨与输出设备（带 Popover 锚点）
    Speed,                  // 倍速（左键弹窗/右键1.0x/滚轮调速，带锚点）
    MoreMenu,               // 更多（均衡器/旋转/章节等，带锚点）
    Volume,                 // 静音 + 音量条 + 数值
    MuteOnly,               // 仅静音按钮（给极简皮肤用）
    MediaInfo,              // 媒体统计/详情
    Favorite,               // 收藏星标

    // ── 照片专属类 ──
    PhotoCounter,           // 1 / 24 计数
    PhotoFilmstrip,         // 底部缩略图条开关
    PhotoFlipH,             // 水平翻转
    PhotoRotateCw,          // 顺时针旋转
    PhotoZoomControls,      // 缩小 / 百分比 / 放大组合
    PhotoFit,               // 适应窗口
    PhotoActualSize,        // 1:1 原始像素
}

/// 单个槽位条目：既可以是宿主原子控件，也可以是布局原语或任意动作/插件按钮
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LayoutItem {
    /// 宿主内置原子控件（自带状态高亮、Tooltip 与 Popover 锚点）
    Control {
        id: HostControlId,
        /// 窄窗自动折叠优先级：0 = 永不折叠，数字越大越优先收起（可选默认由宿主决定）
        #[serde(default)]
        priority: Option<u8>,
        /// 展示密度：icon / label / full
        #[serde(default)]
        style: ControlDisplayStyle,
    },
    /// 绑定到任意 54 个核心动作 ID 或 `plugin:<pid>:<cid>` 的自定义按钮（借鉴 PotPlayer CmdID + AltCmdID）
    ActionButton {
        action: String,
        #[serde(default)]
        alt_action: Option<String>, // 右键副动作
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        priority: Option<u8>,
    },
    /// 弹性空白（一个 spacer = 左右两端对齐；两个 spacer = 中间控件组居中！）
    Spacer,
    /// 细分割线
    Separator,
    /// 视觉胶囊分组（把多个按钮包进一个带背景/圆角的小容器，轻松做出 PotPlayer/IINA 风格分组）
    Group {
        items: Vec<LayoutItem>,
        #[serde(default)]
        pill: bool,
    },
    /// 插件状态胶囊插槽（可自由挪到标题栏、底栏左、底栏右）
    PluginStatusSlot,
    /// 插件工具栏按钮插槽（可自由挪到任意行任意位置）
    PluginToolbarSlot,
}

/// 单条工具栏定义（支持单行或双行，例如：row[0] = 独立进度条，row[1] = 居中主控按钮）
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BarSpec {
    pub rows: Vec<Vec<LayoutItem>>,
    pub placement: Option<BarPlacement>, // BottomDocked / BottomFloating / TopDocked / TopFloating
    pub floating_max_width: Option<f32>, // 如 IINA 风格 680px 居中悬浮胶囊
    pub timeline_style: Option<TimelineStyle>, // Seam / Embedded / Pill
}

/// 整体壳层布局声明（由用户设置、工作区预设、主题插件三方共用）
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShellLayoutSpec {
    pub hide_titlebar: Option<bool>,
    pub compact_controls: Option<bool>,
    pub titlebar: Option<Vec<LayoutItem>>,
    pub dock_video: Option<BarSpec>,
    pub dock_audio: Option<BarSpec>,
    pub dock_photo: Option<BarSpec>,
    /// 全屏专属控制栏；None 时自动沿用对应媒体类型的 dock（并强制悬浮）
    pub dock_fullscreen: Option<BarSpec>,
    pub osd_anchor: Option<OsdAnchor>, // TopCenter / TopLeft / TopRight / BottomCenter
    pub sidebar_tabs: Option<Vec<SidebarTabId>>, // 调整 Files/Sources/Queue/Plugins 顺序或隐藏
}
```

### 4.2 用这套 Schema 就能轻松拼出截然不同的播放器风格（零插件代码！）

1. **Iris 默认风格**（1 行底栏 + 跨缝时间轴）：
   - `rows: [[SidebarToggle, Separator, PrevMedia, PlayPause, NextMedia, TimeReadout, AbLoop, Spacer, PluginStatusSlot, PluginToolbarSlot, StreamVariant, Screenshot, LoopToggle, AspectCycle, Subtitles, AudioTrack, Speed, MoreMenu, Separator, Volume, Separator, CommandPalette, MediaInfo, Favorite, Settings, Fullscreen]]`
2. **IINA 悬浮居中风格**（双行居中悬浮胶囊，无标题栏）：
   - `hide_titlebar: true`、`placement: BottomFloating`、`floating_max_width: 640`
   - `rows[0]: [TimeReadout, Timeline]`（或仅 `[Timeline]` 粗圆角条）
   - `rows[1]: [Volume, Spacer, PrevMedia, SeekBack, PlayPause, SeekForward, NextMedia, Spacer, Subtitles, AudioTrack, Settings, Fullscreen]`
3. **PotPlayer 经典双行密集风格**：
   - `rows[0]: [Timeline]`（独立高点击区进度条）
   - `rows[1]: [PlayPause, ActionButton(stop/prev), PrevMedia, NextMedia, ActionButton(open_file), Separator, TimeReadout, Spacer, Volume, Separator, Subtitles, AudioTrack, Speed, MoreMenu, SidebarToggle, Fullscreen]`
4. **极致审片暗房风格**：
   - 标题栏只保留 `[Breadcrumb, MediaMeta, PresetSwitcher]`；底栏放上 `[FrameBack, PlayPause, FrameForward, TimeReadout, Spacer, Screenshot, AspectCycle, MediaInfo, Favorite]`，其余全收进右键与命令面板。

### 4.3 宿主如何优雅承接（不引入脆弱复杂性）

1. **统一 Popover 锚点注册表**：将 `LayoutProbes` 中原本硬编码的 6 个字段（`anchor_sub` / `anchor_audio` / `anchor_speed` / `anchor_more` / `anchor_presets` / `anchor_variants`）依然保留或映射至 `render_host_control(id)` 内部——无论 `HostControlId::Subtitles` 被排在标题栏左边还是底栏中间，渲染函数都会自动给它包上 `anchor_wrap`，Popover 弹出方向根据按钮 `bounds.center().y` 在窗口上半区还是下半区自动向下/向上弹出！
2. **声明式渲染分发器 `render_layout_item`**：一个清晰的无状态纯函数，把 `LayoutItem` 映射为现有 `kit::*` / `fields::*` 原语，完全复用现有的动态快捷键 Tooltip、禁用状态和主题 Token。
3. **用户编辑体验（GUI + JSON 双轨）**：
   - 普通用户在「设置 → 外观与布局」中直接选择布局模板（Iris 默认 / IINA 悬浮居中 / PotPlayer 双行 / 极简纯享），并在可视化槽位编辑器里勾选增删、点 `↑/↓`（或拖拽）调序、插入弹簧与分割线；
   - 极客与皮肤作者支持一键导出/导入纯 JSON（或打包成零 Wasm 的 `.irisplugin` 主题包）。
4. **覆盖优先级规则清晰单一**：
   - `内置默认布局` ← `激活的主题插件 ChromeLayout/ShellLayout` ← `激活的工作区预设 LayoutPatch` ← `用户显式微调`（同时复用现有的 `1B+` 基线保护机制，切预设或试皮肤绝不弄脏用户个人配置！）。

---

## 五、下一版本（v0.0.8）建议分阶段落地节奏

为控制改动风险并遵守 [AGENTS.md](../../AGENTS.md) 的小步验证原则，建议拆为 **4 个独立可编译、可单测的阶段 PR**：

| 阶段 | 核心交付 | 验收标准 |
|---|---|---|
| **Milestone 1：底座修补与设置/快捷键大升级** | • `settings.conf` Fail-Closed `write_blocked` 修复<br>• 设置弹窗全局搜索 + 快捷键页实时过滤 + 解绑按钮 + 冲突覆盖/定位 + 全部重置二次确认 + `IINA` 方案 + 键位导入导出<br>• 命令面板自动收录全 54 动作 + 英文/拼音模糊搜索<br>• 修正设置 Tab 错位、`review` 预设文案、动态 `SetTheme` 入口与 `PixelGrid` 177px 截断 | 全部 `iris-core` / `iris-app` / `iris` 契约单测通过；CI 全平台绿 |
| **Milestone 2：宿主原生声明式槽位表（按钮与控制栏全可重排）** | • 在 `iris-api` / `iris-core` 落地 `ShellLayoutSpec`、`BarSpec`、`LayoutItem`、`HostControlId`<br>• 重构 `titlebar.rs` + `controls/mod.rs` + `controls/fields.rs` 改由槽位表驱动渲染，支持单/双行控制栏、悬浮居中胶囊、全屏独立 HUD、Popover 上下自适应弹出与逃生护栏<br>• 设置页新增「工具栏与布局」可视化配置 + 3–4 套内置布局风格（Iris / IINA 悬浮 / PotPlayer 双行 / 极简）<br>• 与 `PresetRuntime` 打通并保留旧 `hidden_dock_buttons` 向前兼容 | 既有 `ui/contract_tests.rs` 全过 + 新增槽位渲染、逃生护栏、窄窗折叠与 `PresetRuntime` 往返单测 |
| **Milestone 3：Theme v2 深度样式引擎 + 鼠标/手势全面映射** | • 扩充 `UiThemeSpec`（明/暗双基调 + 组件级 Token + 进度条形态 + 安全 SVG 图标集校验 + 字体选择）并自带 1–2 套精致浅色主题与 PotPlayer/IINA 风格示范主题<br>• 新增原生 `hide_titlebar` 开关与分离式 OSD/Toast 锚点<br>• 统一鼠标按键/修饰键+滚轮映射表（单/双击、中键、侧键、滚轮动作）与 Windows 捏合手势补齐 | 亮/暗双基调对比度校验单测 + 恶意 SVG 拒收单测 + 指针策略全组合单测 |
| **Milestone 4：插件受控高自由度增量（协议 v2 向后兼容扩展）** | • `PlaybackSnapshot` 补齐轨道摘要/视频元数据/全屏/A-B 字段<br>• `ControlPlayback` 补齐切轨/字幕开关与偏移/画面比例/截图/全屏/切预设命令<br>• `Widget::Slider` 升级真滑块、`ChromeLayoutSpec` 正式接入 `ShellLayoutSpec`、纯声明式主题包一键导出与热切换 | `iris-api` 向后兼容现有 Wasm 插件（官方 `iris.guides`/`iris.webdav` 零破坏通过）+ 全套 `test-plugin-v2` 契约绿灯 |

---

## 六、进入编码前只需和你最后对齐的 4 个细节点（历史讨论记录，已结项）

> [!NOTE]
> 以下 4 项为 2026-12-03 `GPUI 0.2.2` 编码前的历史讨论问题，均已随后续版本拍板并收口（已升级至 `GPUI 0.3.0`，零历史兼容准则见 [AGENTS.md](../../AGENTS.md) §0，现行声明式工作台与主题契约见 [ARCHITECTURE.md](../ARCHITECTURE.md) 与 [DECISIONS.md](../DECISIONS.md)）。

1. **旧版 `hidden_dock_buttons` 的兼容方式**：Milestone 2 落地后，老 `settings.conf` 和老主题里的 `hidden_dock_buttons` 是自动转换成槽位表的过滤兼容层（推荐，无缝无痛），还是直接迁移重写？
2. **自定义 SVG 图标包优先级**：Milestone 3 中“主题包支持覆盖矢量 SVG 图标集”是否纳入下个版本，还是先做「布局槽位重排 + 深度配色/圆角/双行/悬浮/亮暗主题」，SVG 图标覆盖放到后续小版本？
3. **按钮视觉编辑器的交互形态**：在 GPUI 0.2.2 下，第一版设置里的槽位编辑器你是更倾向于 **列表勾选 + `↑/↓` 移动 + 预设模板一键套用 + 导入/导出 JSON**（开发快、键盘友好、零拖拽坑），还是第一版就要做 **鼠标拖拽排序**？
4. **鼠标自定义范围**：除了左键单/双击、中键、滚轮（+修饰键）、侧键之外，你有没有特别想在下个版本直接内置的 PotPlayer / IINA 招牌交互（例如“长按空格临时 2× 倍速”或“右键长按/边缘滑动调进度”）？
