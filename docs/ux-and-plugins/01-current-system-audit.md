# Iris 快捷键系统、设置与预设系统及人机交互（HCI/UX）现状全景盘点

> [!NOTE]
> **历史调研归档**：本文为 `v0.0.7`（`a21766a`）阶段的现状盘点记录，仅供回溯设计背景；现行架构、设置/备份边界与插件接口（`API 0.1.0`）请以 [ARCHITECTURE.md](../ARCHITECTURE.md)、[DECISIONS.md](../DECISIONS.md) 与 [PLUGINS.md](../PLUGINS.md) 为准。

> 本文基于 Iris 当时 `main`（`a21766a`）全量源码盘点，所有数据结构、计数、行为边界与问题均对应当时实现文件，作为后续体验优化与架构决策的事实基线。

---

## 一、快捷键与输入系统设计（Keymap & Input）

### 1.1 四层架构与职责划分

Iris 将输入与快捷键拆分为严格的四层单向依赖，无头核心与 GPUI 绑定完全解耦：

| 层级 | 核心文件 | 核心符号 | 职责 |
|---|---|---|---|
| **核心动作与键位层** (`iris-core`) | `crates/iris-core/src/keymap/catalog.rs`<br>`crates/iris-core/src/keymap/mod.rs` | `ACTIONS` (54)、`KeymapScheme` (3)、`RESERVED_SHORTCUTS` (4)、`Keymap`、`CanonicalChord`、`effective_gpui_context_for_os`、`find_conflict` | 静态动作清单、3 套内置方案默认映射、跨平台修饰符折叠、`!TextInput`/`!Modal` 防火墙规则、3-bit 媒体作用域冲突检测、`keymap.json` 持久化 |
| **核心指针策略层** (`iris-core`) | `crates/iris-core/src/input.rs` | `InputContext`、`PointerInput`、`PointerCommand`、`resolve_pointer_input` | 纯函数指针状态机，与键盘 `KeyContext` 镜像同源状态 |
| **无头应用编排层** (`iris-app`) | `crates/iris-app/src/workbench/shortcuts.rs` | `WorkbenchController`、`ShortcutRecordOutcome` | 无头录制归一化、保留键拦截、冲突校验与域变更派发 |
| **GPUI 绑定与交互层** (`iris`) | `crates/iris/src/ui/actions.rs`<br>`crates/iris/src/ui/settings/shortcuts.rs`<br>`crates/iris/src/ui/mod.rs`<br>`crates/iris/src/ui/viewport.rs`<br>`crates/iris/src/ui/kit/text_field.rs` | `actions!(iris, [...])`、`rebind_keys`、`WindowShell::handle_shortcut_recorder_key`、`build_root_key_context`、`build_viewport_key_context`、`TextInputHub` | 将 `Keymap` 热编译为 GPUI `KeyBinding`；按 5 层优先级栈与中文 IME 状态分发按键；交互式录制 UI |

---

### 1.2 动作清单总量、保留键与内置方案

#### 1. 动作总量与 6 大分类

- **可绑定核心动作**：**54 项**（`keymap/catalog.rs:133-334`，由单测强制锁定数量）。
- **固定不可覆盖保留键**（`RESERVED_SHORTCUTS`，`keymap/mod.rs:16-21`）：**4 项**
  1. `secondary-i` → `toggle_info`（`Workspace && !Modal`）
  2. `secondary-shift-p` → `open_palette`（`Workspace && !Modal`）
  3. `escape` → `exit_fullscreen`（`Workspace && !TextInput`）
  4. `secondary-alt-shift-r` → `reset_appearance`（`Workspace || ShortcutRecorder`，强制逃生护栏）
- **GPUI Action 定义**：56 个（54 个无参动作，其中 `photo_prev`/`open_prev` 与 `photo_next`/`open_next` 共享 `OpenPreviousMedia`/`OpenNextMedia`，加上 `ExitFullscreen`、`ResetAppearance`，以及 2 个带载荷动作 `ActivatePreset { id }`、`TriggerPluginCommand { plugin_id, command_id }`）。

| 分类 (`ActionCategory`) | 界面分组名 | 数量 | 涵盖动作 ID |
|---|---|---:|---|
| `Playback` | 播放与进度 | 15 | `toggle_pause`, `seek_back`, `seek_forward`, `seek_back_large`, `seek_forward_large`, `frame_back`, `frame_forward`, `speed_down`, `speed_up`, `reset_speed`, `toggle_loop`, `cycle_ab_loop`, `clear_ab_loop`, `prev_chapter`, `next_chapter` |
| `AudioSub` | 音频与字幕 | 11 | `volume_up`, `volume_down`, `toggle_mute`, `toggle_subs`, `cycle_sub`, `sub_seek_prev`, `sub_seek_next`, `sub_delay_back`, `sub_delay_forward`, `sub_delay_reset`, `cycle_audio` |
| `View` | 画面与变换 | 5 | `cycle_aspect`, `rotate_cw`, `rotate_ccw`, `toggle_hflip`, `toggle_vflip` |
| `Photo` | 照片浏览 | 7 | `photo_prev`, `photo_next`, `toggle_image_size`, `fit_image`, `zoom_in`, `zoom_out`, `toggle_filmstrip` |
| `Files` | 列表与文件 | 8 | `open_prev`, `open_next`, `open_file`, `open_url`, `refresh_directory`, `toggle_search`, `toggle_favorite`, `take_screenshot` |
| `Window` | 窗口与工作区 | 8 | `toggle_directory`, `toggle_fullscreen`, `toggle_always_on_top`, `toggle_info`, `open_palette`, `open_settings`, `cycle_preset`, `quit` |

#### 2. 跨平台修饰符与标点折算

- 持久化使用规范化便携前缀顺序：`secondary-` → `cmd-` → `ctrl-` → `alt-` → `shift-` + key。
- 录制时自动把当前平台主修饰键（macOS `Cmd` / Windows `Ctrl`）折叠为 `secondary-`，非主修饰键原样保留。
- `canonical_binding` 与 `gpui_binding` 专门消解 GPUI 对 Shift+标点返回已移位字符的平台差异（如 `Ctrl+?` 存为 `secondary-shift-/`，向 GPUI 绑定时还原为 `secondary-?`）。
- 界面展示自动按平台格式化：macOS 采用 `⌃⌥⇧⌘` + 符号（`⌫`/`⌦`/`←`）；Windows 采用 `Ctrl+Alt+Shift+Win+Key`。

#### 3. 三套内置方案（`KeymapScheme`）

当前提供 **3 套** 内置方案：**Iris 默认**（`iris_default`）、**mpv 经典**（`mpv_classic`）、**PotPlayer 风格**（`pot_player`），尚未内置 IINA 方案。3 套方案均通过单元测试验证在 macOS 与 Windows 上零冲突。

- **三套完全一致（17 项）**：`Space`（播放/暂停）、`Left`/`Right`（常规步进 & 照片上下张）、`M`（静音）、`0`/`=`/`-`（图片适应/放大/缩小）、`G`（缩略图条）、`Ctrl+Shift+L` / `Ctrl+Alt+Shift+L`（A-B 循环）、`secondary-u/r/f/p`（打开链接/刷新/搜索/命令面板）、`Alt+W`（切换预设）。
- **核心差异亮点（37 项）**：
  - 倍速：Iris/mpv 为 `[` / `]` / `Backspace`，PotPlayer 为 `X` / `C` / `Z`。
  - 逐帧：Iris/mpv 为 `,` / `.`，PotPlayer 为 `D` / `F`。
  - 音量：Iris/PotPlayer 为 `Up` / `Down`，mpv 为 `0` / `9`（`Up`/`Down` 留给大步进）。
  - 全屏 / 设置 / 侧栏 / 信息：Iris 为 `F` / `secondary-,` / `Tab` / `I`，PotPlayer 为 `Enter` / `F5` / `F7` / `Tab`。
  - 退出：Iris/PotPlayer 为 `secondary-q`，mpv 为单键 `Q`（受 `!TextInput && !Modal` 保护）。

---

### 1.3 上下文、五层优先级栈、焦点纪律与中文 IME 隔离

#### 1. 纯函数推导的 `KeyContext`

所有输入上下文在 `render()` 时由当前状态纯函数推导，彻底避免手动切换模式引发的状态失步：

- **根节点 `#root`**（`ui/mod.rs:556-606`）：
  - 录制快捷键时：`ShortcutRecorder TextInput`（**移除** `Workspace`，阻断所有常规快捷键）。
  - 常规状态：`Workspace`，存在任意阻塞浮层时附加 `Modal`，任一文本输入聚焦时附加 `TextInput`。
- **视口节点 `#video`**（`ui/viewport.rs:28-54`）：
  - 有浮层 / 悬浮目录 / 文本输入聚焦时切为 `Overlay`（直接切断全部 `Viewport` 绑定）。
  - 否则挂载 `Viewport` + `media=video|image|audio|none` + 可选 `zoomed` 标签（注：`zoomed` 目前尚无动作消费）。
- **文本框节点**（`ui/kit/text_field.rs:260-299`）：聚焦时挂载 `SearchInput` / `CommandPalette` / `FormInput` + `TextInput`。

#### 2. `!TextInput` 打字安全防火墙

`safe_while_typing()`（`keymap/mod.rs:58-87`）判定哪些键允许在打字时穿透：
- 含 `Alt`（Option / AltGr 产生死键或特殊符号）→ 一律不安全。
- 含主修饰键（`Cmd`/`Ctrl`）时，排除 `a/c/v/x/y/z/backspace/delete/left/right/up/down/home/end/insert` 文本编辑与导航键，其余放行。
- 裸功能键 `F1..=F12` 放行。
- 声明在 `Workspace` 的动作若绑定了不安全键（例如 mpv 方案的单键 `q`），自动降级为 `Workspace && !TextInput && !Modal`；仅 `quit` 和 `open_settings` 在安全键下允许穿透 `Modal`。

#### 3. 五层输入优先级栈与 13 级反 Z 序单步 `Esc`

优先级固定为：`ShortcutRecorder` > `TextInput` > `Modal / Overlay Esc` > `Workspace / Viewport Keymap` > `Fullscreen Esc`。

每次按下 `Esc`，`OverlayState::dismiss_next_escape`（`state.rs:265-316`）仅剥离最顶层，严格遵循 13 级顺序：
`HostConsent` → `CancelRecording` → `CancelPluginModal` → `CloseBuiltinDialog` → `ClosePalette` → `CloseSettings` → `CloseContextMenu` → `ClosePopover` → `CloseInfo` → `CloseDirPopup` → `BlurSidebarForm` → `ClearSearchText` → `CloseSearch` → `ExitFullscreen`。

#### 4. 焦点纪律与中文 IME 保护

- **极简 5 焦点设计**：全窗仅有视口主焦点 `WindowShell.focus` + `TextInputHub` 的 4 个专用输入焦点（`search_focus`、`palette_focus`、`form_focus`、`recorder_focus`）。工具栏/标题栏按钮点击一律不夺取键盘焦点；4 个子焦点均绑定 `on_focus_out` 自动校验可见性并把焦点回收至主视口，消除“看不见的输入框吞键”顽疾。
- **原生级 IME 支持**：`WindowShell` 直接实现 GPUI `EntityInputHandler`，通过 UTF-8/UTF-16 换算与 `unicode_segmentation` 字素簇边界处理 CJK/Emoji/密码掩码，并借 `bounds_for_range` 精准定位系统候选词浮窗。`handle_text_field_key` 首行检查 `marked_range.is_some()`，中文拼音组合态期间所有方向键/`Enter`/`Backspace`/`Esc` 全部交还系统 IME，零误触。

---

### 1.4 录入、冲突检测、插件接入与指针协同

- **录制与冲突检测**：点击快捷键右侧键帽进入录制态；冲突检测基于 **3-bit 媒体作用域位掩码**（`video` / `audio` / `image`），允许互斥媒体域复用同键（例如视频 `Left` 步进与照片 `Left` 上一张不冲突），但会按宿主机物理等价键校验全局保留键、`ACTIONS` 与 `overrides`。**冲突策略为严格拒绝**（红条警告+Toast，保持录制态），不支持一键覆盖/交换或跳转冲突项。
- **重置与持久化 (`keymap.json`)**：增量存储 `{ "scheme", "overrides" }`，使用 `atomic_write` + Fail-Closed `write_blocked`（读盘损坏绝不覆盖原文件）。单行可「重置」回当前方案默认；顶部「全部恢复默认」立即清空所有覆盖（含预设与插件，无二次确认）。底层虽支持 `""` 空串解绑核心动作，但录制 UI 未提供解绑入口。
- **插件命令接入**：插件在 `plugin.json` 的 `commands` 声明命令，自动进入命令面板与「设置 → 快捷键」（目标键 `plugin:<pid>:<cid>`），由用户手工录制绑定。**插件声明的 `shortcut_hint` 仅在命令面板显示，不会自动绑定也不出现在快捷键页**。
- **高级能力现状**：完整支持**单键多义（按媒体类型）**；**不支持**多键序列（chord，如 `g g`）、长按/短按区分、自定义鼠标手势或通用滚轮映射。
- **指针与键盘协同**：
  - `resolve_pointer_input` 与 `build_viewport_key_context` 共享完全相同的 `InputContext`（`media` / `zoomed` / `overlay`）。
  - 单击视频暂停采用 **200ms 延迟消歧**（移动 > 5px 或 200ms 内触发双击立即作废单击），兼顾单击暂停与双击全屏/1:1。
  - 触控板像素滚动内置小数累加与阻尼（照片缩放 `×0.45`，音量调节 `×0.14` 限幅 `[-8, 8]`）。
  - macOS 通过原生 `NSMagnificationGestureRecognizer` 接入双指捏合缩放；Windows 侧为空实现。
  - 全屏支持 4px 侧边边缘热区呼出悬浮目录、`<2px` 抖动防误唤醒、停留在底栏/浮层上时暂停自动隐藏；无标题栏模式支持顶部 `titlebar_h + 8px` 悬停浮现标题栏与视口拖拽移窗。

---

## 二、设置系统与工作区预设设计

### 2.1 个人数据文件全景与可靠性矩阵

Iris 恪守“媒体目录永远只读”原则，所有个人数据统一存入系统应用数据目录（`IRIS_SETTINGS` 等环境变量可隔离覆盖）：

| 文件 / 存储 | 负责范围 | 格式与读写实现 | 原子写 | 未知键/列保留 | Fail-Closed 写保护 |
|---|---|---|---|---|---|
| `settings.conf` | 35 项用户偏好与预设个人基线 | 手写 `key = value`，单一 `FIELDS` 静态表驱动（单测锁定全字段覆盖） | 是 | 保留未知键（≤256 条），主动清理 4 个退役网络键 | **缺失**（读盘失败静默回退默认，无 `write_blocked`） |
| `presets.json` | 仅用户自定义工作区预设 | JSON 数组 + 清洗越界值 | 是 | 宽松忽略未知字段 | **有** (`write_blocked`) |
| `keymap.json` | 快捷键方案 + 增量覆盖表 | JSON 对象 + 键位规范化 | 是 | 宽松忽略未知字段 | **有** (`write_blocked`) |
| `locations.json` | 侧栏固定书签（本地/插件/URL） | JSON 对象 + 旧 `webdav://` 迁移 | 是 | 忽略历史废弃键 | **有** (`write_blocked`) |
| `records.tsv` + `.lock` | URI 收藏与续播进度（≤4096 条） | 流式 TSV + 跨进程锁 + 后台 CAS 落盘 | 是 | 保留第 5 列起扩展尾列 | 读盘 I/O 失败拒写 |
| `recent.tsv` | 最近打开（≤20 条，含远端标题） | 流式 TSV（共享 `records.lock`） | 是 | 保留第 3 列起扩展尾列 | 读盘 I/O 失败拒写 |
| `annotations.json` + `.lock` | 评分/颜色标签/时间轴标记 | 严格 `bounded_json` + `0600` 权限 | 是 | 严格拒绝未知字段 | **有**（读错中止事务） |
| `plugins-v2/` + `plugin-v2-state/` + OS 凭据库 | Wasm 包、授权记录、插件 KV（≤256KiB）、Origin 钉扎、系统密文 | `bounded_json` + 文件锁 + Keychain/Win 凭据管理器 | 是 | 严格校验 | **有**（零明文降级） |

---

### 2.2 设置项全景统计（35 个结构体字段 / 7 个设置 Tab）

`Settings`（`crates/iris-core/src/settings.rs:124-187`）共有 **35 个字段**：**29 项**直接映射到设置弹窗 Tab 1–6，**6 项**为隐式持久状态（`window_width`、`window_height`、`volume`、`speed`、`sort_by`、`sort_order`）。

**所有设置项均无需重启应用即可生效**（`remember_window_size` / `resume_playback` / `photo_default` / `sub_lang` 等属于下次打开或下次启动生效策略，本身无需手动重启；倍速、音量、静音、字幕显隐与看图偏好默认全局自动记忆）。

| Tab | 中文名 | 覆盖的核心配置与工具项 | 关键实现备注 |
|---|---|---|---|
| 1 | **外观与常规** (`Appearance`) | 4 套内置主题 + 恢复默认外观；9 项布局/常规开关（字号缩放 85–135%、侧栏位置/宽度/显隐、悬浮控制栏、紧凑模式、标题栏编码元信息、记住窗寸、窗口置顶）；8 个底栏按钮显隐复选框；客户端版本与自动更新策略；文件关联与默认播放器；配置/日志定位与最近/进度记录清理 | 承载内容最重，横跨外观、窗口、底栏、更新、系统集成与数据清理 6 大区块 |
| 2 | **工作区预设** (`Presets`) | 保存新预设、5 套内置 + N 套自定义预设卡片（应用 / 更新 / 删除 / 快捷键徽标） | 支持查看每个预设触及的补丁域标签 |
| 3 | **播放** (`Playback`) | 播完行为、跳转步长（3/5/10/15/30s）、单击暂停、硬解开关、记住进度、长按临时倍速、截图含字幕 | 有活跃 monitor LUT 时硬解自动降级 `auto-copy` |
| 4 | **字幕与音频** (`Tracks`) | 字幕优先语言、字幕字号（0.5–2.5×）、**视频画面滚轮行为**、默认音频输出设备动态列表 | 滚轮行为归属在此略反直觉 |
| 5 | **看图** (`View`) | **全屏界面隐藏时间**（1.5–5s）、照片默认视图、看图双击行为、照片底部缩略图条 | 全屏隐藏时间同时影响视频全屏，却藏在「看图」Tab |
| 6 | **插件** (`Plugins`) | GitHub 安装 / 本地安装 / 检查更新 / 重扫 / 打开目录；插件启停、应用主题、卸载、GitHub 自动更新/版本锁定/权限审核、数据源添加与管理 | 播放中自动更新暂存至播完无感热重载 |
| 7 | **快捷键** (`Shortcuts`) | 3 套方案切换 + 全部恢复默认 + 54 核心动作 + N 预设 + M 插件命令录制表 | 无搜索过滤框 |

**刻意不暴露的配置**：
- **网络代理 / DoH 零配置**（`DECISIONS.md` §2.13）：退役旧 4 键，自动跟随系统代理与 TUN Fake-IP / NAT64，界面永不暴露代理开关。
- **无标题栏 (`hide_titlebar`)**：仅可通过主题插件声明，未暴露为原生用户开关。
- **会话级临时态**：画面均衡器（亮度/对比度/饱和度/伽马）、字幕延迟、A-B 循环仅驻留「更多」/「字幕」浮层，不落盘。

---

### 2.3 工作区预设系统（`1B+` 稀疏补丁与基线保护）

`PresetManager` + `PresetRuntime`（`crates/iris-core/src/preset.rs` & `preset/runtime.rs`）是 Iris 设置架构中最具巧思的设计：

1. **三域稀疏模型**：预设仅声明需覆盖的字段子集——`LayoutPatch`（12 项，刻意排除 `ui_font_scale` 保护个人可读性）、`PlaybackPatch`（7 项）、`PluginPatch`（插件启停与进入/退出命令钩子）。
2. **17-bit 归属位掩码 + 基线隔离**：`settings.conf` 永远只落盘干净的 `baseline` 与 `active_preset` ID。切换预设时按旧预设的 `active_mask` 精准回滚后再叠新补丁，切回「默认工作区」无损复原。
3. **所有权动态移交与 `· 已微调` 透明提示**：若用户在非默认预设期间手动修改了某项设置，系统自动剥离预设对该字段的归属位、把修改写入 `baseline`，并在标题栏预设胶囊高亮 `「预设名 · 已微调」`，支持一键把微调吸收进自定义预设或切回默认。
4. **5 套内置预设**：`default`（默认工作区）、`cinema`（沉浸观影：OLED + 收起侧栏 + 悬浮底栏 + 播完下一项）、`review`（审片与选片：暖灰 + 右侧 360px 侧栏 + 缩略图条 + 播完停末帧）、`study`（精听与学习：左侧插件侧栏 + 3s 步进 + 1.25× 字幕）、`pip`（小窗置顶：560×320 + 置顶 + 紧凑底栏 + 隐藏 5 个按钮）。

---

## 三、当前人机交互（HCI / UX）优点与弱点总结

### 3.1 核心优点（值得坚持并放大的护城河）

1. **播放器界少见的严谨输入纪律**：纯函数上下文推导 + `!TextInput`/`!Modal` 防火墙 + 中文 IME 组合态零吞键 + 5 焦点回收机制 + 13 级反 Z 序单步 `Esc`，交互确定性极高。
2. **克制精准的“专业工具感”视觉与安全底线**：4 套精选暗色主题、85–135% 反裁切缩放、第三方主题 WCAG 4.5:1 对比度护栏、无边框模式三重安全逃生机制（顶缘悬停 + Alt/主修饰键拖窗 + 全局 `⌘⌥⇧R`/`Ctrl+Alt+Shift+R`），且宿主权限/安全弹窗强制使用原生主题防 UI 欺骗。
3. **高水准的核心播放微交互**：60fps 跟手 14px 跨缝时间轴（叠加缓冲/章节/标注/A-B/插件区间 + 350ms 防回跳）、200ms 单击/双击消歧、触控板像素滚动阻尼、全屏 `<2px` 抖动防误唤醒、两级窄窗响应式折叠、全站统一的 3 秒行内二次点击破坏性确认。
4. **不污染个人基线的 `1B+` 稀疏预设**：显著优于传统播放器“切一次模式就毁掉自己调了半天的全局配置”的体验。
5. **动态同步的全站快捷键提示**：Tooltip、右键菜单、命令面板、弹窗标题栏的快捷键提示均实时联动 `Keymap` 最新值，无硬编码过期提示。

---

### 3.2 现状弱点、缺口与摩擦点清单（均经源码实锤）

#### A. 设置与快捷键系统摩擦点

1. **检索缺失**：`700×532` 设置弹窗无全局搜索框；快捷键 Tab 54+ 行无过滤框，查找某项设置或键位全靠人工盲翻。
2. **快捷键编辑闭环不完整**：
   - 底层支持 `""` 解绑核心动作，但 UI **无解绑按钮**（按 Backspace/Delete 会直接绑成按键）；
   - 冲突时仅拒绝并报错，**无“覆盖/交换”或“定位到原冲突项”**；
   - **「全部恢复默认」无二次确认**，与全站 3 秒二次确认规范违背，误点即清空所有核心/预设/插件键位；
   - 插件声明的 `shortcut_hint` 仅在命令面板渲染却未实际绑定，容易误导用户以为按该键就能触发；
   - 缺少 IINA 快捷键预设方案，也无配置/快捷键导入导出。
3. **设置分类归属错位 & 文案漂移**：
   - `全屏界面隐藏时间` 放在「看图」Tab，但实际同时控制视频全屏；
   - `视频画面滚轮行为` 放在「字幕与音频」Tab 而非「播放」Tab；
   - `review`（审片与选片）预设文案写着 `"并开启三分构图线"`（`strings/presets.rs:48`），但实际 `preset.rs:295-297` 中 `plugins: None` 并未触发 `iris.guides`；
   - 缺少全局“恢复全部默认设置”与单步撤销。
4. **数据安全缺口（违反 `AGENTS.md` 红线）**：`settings.conf` 的 `Settings::load_from`（`settings.rs:247-293`）缺少 `write_blocked` Fail-Closed 保护，读盘失败会静默回退默认值并在下次保存时覆写原配置，与其他 4 个配置文件不一致。

#### B. 命令面板、导航与无障碍（a11y）短板

5. **命令面板检索弱、覆盖窄**：仅做子串 `contains`（无模糊匹配、无拼音首字母、无英文/ID 检索，搜 `loop` 或 `sub` 找不到中文动作），且仅内置约 25 条入口，漏掉逐帧、倍速、音量、字幕偏移、章节、缩放、全屏、置顶、收藏等半数以上核心动作。
6. **非文本控件几乎零键盘导航与无障碍语义**：设置弹窗左侧 Tab、开关/分段器、右键菜单、侧栏文件/队列/数据源列表、`Subtitles`/`Audio`/`More`/`Presets` 浮层均不支持键盘方向键/`Tab`/Enter 导航，缺少视觉焦点环与屏幕阅读器语义标注。
7. **列表交互偏基础**：侧栏虚拟列表的 3px 细滚动条仅为视觉指示器、**不可鼠标拖拽**；播放队列不支持拖拽重排。

#### C. 布局自由度、反馈与跨平台断层

8. **底栏布局高度刚性**：仅 8 个视频/窗口按钮可显隐（照片模式按钮及主控按钮不可隐藏），完全不支持调整按钮顺序；无边框模式（`hide_titlebar`）没有本体开关；全屏时因无标题栏，缺少直观的预设切换点击入口。
9. **顶部单槽反馈胶囊互相覆盖与截断**：Toast、OSD、`缓冲中`、`加载中` 共用唯一顶部居中单行胶囊（`max_w(560px)` + `truncate()`），Toast 期间会遮挡缓冲与调音 OSD，长报错被截断且无法复制。
10. **右键菜单扁平无分组折叠**：主视口右键菜单固定为单层列表（最高 420px 滚动），当多个插件注入命令时（上限 32 条）显得冗长，且缺乏二级子菜单归类。
11. **跨平台与国际化断层**：
    - Windows 缺失触控板双指捏合缩放（`PinchMonitor` 为空实现）；
    - 全站硬编码简体中文，尚无 i18n 架构与英文界面；
    - macOS 原生菜单栏的「Iris」与「视图」中重复列出了 `切换工作区预设` 与 `恢复默认外观`；
    - 首次打开无轻量快捷引导（空状态虽提供了本地/URL 按钮与最近记录，但未揭示预设、命令面板或插件生态入口）。
