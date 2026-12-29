# Iris 的 97 个内置动作如何响应

[当前结论和计划](README.md) · [入口、键位、验收场景](ACTION-TABLES.md)

> 历史评审快照。本文对工作簿的引用在公开版指向原表格转录。动作目录链接固定到评审基准 `69760eb4c356`。当时的工作树包含未提交改动，加载字幕（原第 640 行）、新建窗口、打开文件和打开文件夹（原第 1100、1109、1144 行）按函数定位到基准实现。其余相对路径沿用评审时的行号。

**第一阶段评审稿 · 2026 年 12 月 27 日 · 只读分析**

建议从**改键时到底改变了谁**开始。现有默认方案允许空格在音视频里暂停、在图片里翻页。这个设计值得保留。问题出在修改时，系统能判断两项是否相交，却可能按整个动作删除键位，用户也可能只看到部分影响。同样的分歧出现在按住与点击、当前媒体与选中项目、菜单文案与实际执行之间。

[打开工作簿表格转录](ACTION-TABLES.md)　｜　[逐项清单](#逐项清单)　｜　[改键复现](#改键复现)　｜　[评审顺序](#评审顺序)

| 本轮处理意见 | 动作数 | 含义 |
| --- | ---: | --- |
| 统一 | 34 | 收拢同一行为在不同入口的判断、执行或提示，保留原有用户能力。 |
| 验证 | 17 | 已找出可能出错的路径，仍需验证连发、异步回执、目标或跨窗行为。 |
| 待定 | 6 | 音频字幕的 5 项能力和图库返回方式，需要产品选择。 |
| 保留 | 40 | 保留现有意图和必要差异，同时服从公共的焦点与目标保护。 |

每个动作按首要意见只算一次。34 项可归并为少数共同问题，不能当成 34 个独立缺陷。工作簿按源码顺序编号，含 97 项单项验收、19 个跨动作场景、四套默认键和两套平台的键名。本文按范围分组，序号与工作簿一致。

## 两张表读懂范围和触发

先确认**谁有权接收这次输入**，再确认**操作会落在哪个对象上**。例如截图从工作区接收键盘输入，只有视频和满足条件的静图可截图。把它直接改到视频视口，会误伤静图和原来允许的工作区入口。

| 实际注册范围 | 单次 | 连发步进 | 持续调速 | 短按兼长按 | 按住生效 | 合计 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 视频和音频 | 16 | 7 | 2 | 1 | 1 | 27 |
| 仅视频 | 11 | 4 | 0 | 0 | 0 | 15 |
| 仅图片 | 18 | 2 | 0 | 0 | 1 | 21 |
| 视频和图片 | 5 | 2 | 0 | 0 | 0 | 7 |
| 通用视口 | 5 | 0 | 0 | 0 | 0 | 5 |
| 工作区 | 20 | 2 | 0 | 0 | 0 | 22 |
| **全部动作** | 75 | 17 | 2 | 1 | 2 | 97 |

上表左侧是实际键盘注册范围，右侧是**建议**的触发行为。工作区指 Iris 内的窗口上下文。“通用视口”没有写死媒体类型，空载、失败和加载中仍需检查对象。前四行都要求视口上下文。无默认键的动作按用户给它绑定后可用的范围归类。

| 源码中的现行处理 | 数量 | 当前差别和建议 |
| --- | ---: | --- |
| 常规分发 | 92 | 未统一声明是否接受系统自动重复。建议其中 75 项每次完整按压只触发一次，17 项允许重复步进。单次不妨碍用户松开后再按。 |
| 持续调速 | 2 | 加速、减速。按键首下与面板点击用设置步长，持续输入有专门计算，松手后保留新速度。 |
| 短按兼长按 | 1 | 快进。开启长按选项、正在播放非直播媒体、实际按下无修饰绑定时，短按松开跳一步，达到 300 毫秒后转临时倍速。组合键与按 ID 调用立即快进。 |
| 按住生效 | 2 | 独立临时倍速、临时查看图片。依赖可配对的按下与结束事件，普通点击不应该替代。 |

**建议允许重复步进的 17 项**包括普通快退、大幅快退和大幅快进、前后逐帧、音量增减、字幕偏移增减、音频延迟增减、照片前后翻页、画面放缩、界面大小增减。普通快进另列。当长按功能不适用时，保留其立即步进路径。章节、标记、字幕句和跨媒体切换建议每按一次只选一个目标，便于核对落点。单纯翻图可以持续浏览，带写入的评分和文件移除不能跟着自动翻页重复执行。

依据见 [动作目录](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L221)、[范围掩码](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L69)、[实际注册条件](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L111)、[窗口事件分发](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L811)、[按键结束](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/mod.rs#L651)、[快进判定](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L577)、[长按阈值](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/speed_boost.rs#L18)、[速度步进](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L396)。设置里的播放、音频与字幕、视图、窗口、照片、文件与列表只是查找分类。例如照片分类里的适应窗口、放大和缩小也支持视频，窗口分类的五种视频调窗仅从视频视口注册。

### 工作区 22 项还要看焦点

| 现有注册规则 | 数量 | 动作 |
| --- | ---: | --- |
| 排除文本输入与阻塞弹层 | 6 | 侧栏、全屏、指定屏幕 1 和 2、循环窗口大小、窗口置顶。 |
| 根据具体键决定能否在输入时匹配，均排除阻塞弹层 | 11 | 打开文件、文件夹、网络流、刷新、搜索、截图、新建窗口、无边框、命令面板、预设轮换、隐私模式。 |
| 部分安全键允许在弹层匹配，仍由执行端复核 | 5 | 界面放大、缩小、恢复标准大小、设置、退出。 |

这里的安全键沿用 [现有输入保护规则](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/mod.rs#L99)。主要是主修饰键组合及部分功能键，剪贴板、光标编辑、Alt 或 Option 等另有限制。换掉键位后，同一个动作在输入框内的行为可能改变。例如截图用默认 ⌘S 或 Ctrl+S 与 mpv 方案里的裸 S 就不同。注册允许匹配仍不代表允许覆盖更高层的对话框。

- [视口上下文](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/viewport.rs#L348) 让输入框和阻塞浮层优先。[图库和打开失败](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/viewport.rs#L488) 会改变上下文。图库不再拥有普通照片视口的全部快捷键，坏图仍可保留翻页能力。
- [侧栏导航保护](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L343) 按具体按键区分列表和网格。[工作台控件](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L493) 会保留滑杆方向键、按钮确认和焦点移动键。[Markdown 编辑器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L399) 有自己的保存和查找。验收条件是在同一输入上只发生一次预期操作。
- [根窗口和录制器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/mod.rs#L2334)、[设置窗口](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/settings_window.rs#L232) 不能与普通播放器视口等同。[设置中的范围标签](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/strings/settings/workspace.rs#L618) 把工作区的不同规则都显示为“全局”。建议优先改称“工作区”，仅在会影响用户选择时说明输入框和弹层限制。

## 改键复现

**可以先复现这一例。** 使用 Iris 默认方案，只将“下一帧”从句点改为空格并确认覆盖。切到音频后，播放或暂停的有效键列表变空。再仅重置下一帧，原来的空格仍未回来。用只含新绑定的配置导入后，音频同样失去空格，但重置下一帧后空格会回来。这里实跑的是内存键位结果，没有模拟播放器声音或写入个人配置。

| 将哪个动作改到哪个键 | 需要解决的交集 | 现行结果中额外丢失的能力 | 建议结果 |
| --- | --- | --- | --- |
| 下一帧 → 空格 | 视频的播放或暂停 | 音频也无法用空格暂停 | 仅视频逐帧，音频暂停，图片仍按图片规则。 |
| 切换字幕轨道 → M | 视频的静音 | 音频静音 | 在现有仅视频范围下，音频仍可按 M 静音。 |
| 上一张照片 → R | 图片的顺时针旋转 | 视频旋转 | 视频仍可按 R 旋转。 |
| 播放或暂停 → 等号 | 视频的放大 | 照片放大 | 照片保留等号，音视频按新绑定。 |
| 图片主操作 → PageUp | 图片的上一媒体 | 音视频上一媒体 | 保留其他媒体上原有的上一媒体能力。 |

另一个问题可以独立复现。给“打开设置”追加空格，或让测试插件命令、预设使用空格。[冲突查询](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/mod.rs#L1525) 先返回播放或暂停，[录制结果](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/workbench/shortcuts.rs#L101) 和 [设置确认](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/settings/shortcuts.rs#L490) 只携带一个冲突对象。[确认覆盖](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/mod.rs#L1019) 会循环清理，连图片主操作一起清掉。若用户确认的确是整个工作区占用空格，两个旧用途都可能需要让位，关键在于**点确认前必须看到两个后果**。

### 实际跑了哪些组合

直接抽取本地键位模块，在项目外以独立 Rust 程序运行。默认部分比较 97 个动作 × 4 套方案 × 2 个平台参数，共 776 项。762 项有默认键，14 项未绑定。已绑定项的有效键与方案一致，核心冲突检查没有报告同范围冲突。未绑定项用普通测试键核对范围。未把平台另外注册的系统键、具体焦点、GPUI 和业务条件算进默认键冲突检查。

| 方案／macOS 改键试验 | 独立改键组合 | 涉及已有冲突 | 一次影响两项 | 双媒体键部分范围丢失 |
| --- | ---: | ---: | ---: | ---: |
| Iris 默认 | 8,538 | 7,173 | 204 | 1,013 |
| mpv 经典 | 8,443 | 7,015 | 170 | 1,013 |
| PotPlayer | 8,441 | 7,139 | 238 | 1,013 |
| IINA | 8,538 | 7,173 | 204 | 1,013 |
| **合计** | 33,960 | 28,500 | 816 | 4,052 |

改键部分在 macOS 宿主规则下，每套方案从默认状态独立开始。枚举该方案所有不属系统或应用保留的不同默认键，交叉尝试每个尚未使用此键的内置动作。有原键时走确认替换，无原键时走确认设置。每次重新开始，核对原有者和改后有效键。多项受影响指同一次清掉两个原有动作的键。部分范围丢键只数原来覆盖两种媒体，且新动作只覆盖其中一部分的情况。两列有 112 次交集，不能相加。这些是刻意枚举的组合数，不能用来推断真实用户遇到问题的频率。

**默认方案中值得保留的同键复用**有 6 组。空格对应音视频暂停和图片主操作，左右方向键对应定位和前后看图，C 对应视频比例和图片比较，X 对应字幕延后和清除评分，Z 对应字幕提前和临时看图。恰好同键时，媒体范围互斥就能自然共存。

### 改键的最小统一原则

1. 冲突预览应列出旧动作、冲突范围、将移除的具体键、保留范围及其他按键。新增、替换、插件、预设共用同一解释。确认前状态改变就重新核对，取消没有副作用。
2. 默认键被局部占用时，先按来源和范围计算剩余有效用途。[当前默认键计算](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/mod.rs#L951) 把“有交集”直接转成整项不可用，[删除主键](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/mod.rs#L987) 又可能把这种情况固化为显式空绑定。建议把“默认键暂时被占用”和“用户明确解绑”分开。重置前者应恢复，后者继续为空。保留第二、第三、第四个有效键，不擅自改写其他槽位。
3. 两个用户显式绑定部分相交时，如现有模型不能只转移交集，应明确列出整键影响并让用户选择，或阻止这次覆盖。不能先静默删再靠重置猜意图。本阶段不要求改配置格式，也不为旧空值推断历史来源。
4. 保持当前焦点和已选动作的优先级。已经解析为播放控制的键，在当前媒体暂时不能执行时，不应偷偷改派给其他命令或插件。提示与实际执行都使用同一目标。

## 哪些入口会让用户误解

### 1. 同一标签对应不同结果

**按住临时查看图片时**，[快捷键的入口](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L918) 调用 [开始临时查看](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/photo_controls.rs#L122)，记录视图和实际按键，[松开](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/photo_controls.rs#L163) 恢复。[命令面板](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/palette.rs#L277) 排除了独立临时倍速，却仍列出临时看图。[按 ID 执行](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L674) 把它转成切换原始尺寸，松手不会自动复原。建议移除单次入口的这条映射和可执行条目，保留原本的切换原始尺寸。无需增加新的看图动作。

**取消置顶反而变成始终置顶**。当设置为“播放时置顶”且正在播放，[实际置顶结果](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/mod.rs#L1665) 为真，[右键菜单](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/context_menu.rs#L1018) 因此写“取消窗口置顶”。点击后经 [菜单调用](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/context_menu.rs#L1771) 到 [设置处理](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/workbench/settings_ops.rs#L561)，判断的是模式是否为“始终置顶”。此时会写成“始终置顶”。菜单向用户承诺的效果与执行后的设置方向相反。

建议将该动作定义为**开关始终置顶**，保持现有模式变换。菜单勾选和目标文案判断同一模式，当前是否因播放而临时置顶可以单独解释。若产品选择按当前效果取消，执行也必须真正取消，不能只改标签。

| 当前设置 | 是否正在播放 | 当前效果 | 目前菜单和执行 | 推荐让用户看到的下一步 |
| --- | --- | --- | --- | --- |
| 从不置顶 | 任意 | 未置顶 | 置顶，写入始终 | 开启始终置顶 |
| 始终置顶 | 任意 | 置顶 | 取消，写入从不 | 关闭始终置顶 |
| 播放时置顶 | 否 | 未置顶 | 置顶，写入始终 | 切为始终置顶 |
| 播放时置顶 | 是 | 置顶 | **显示取消，写入始终** | 切为始终置顶 |

**空格的含义取决于当前状态。** [图片主操作](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L543) 的顺序是暂停正在运行的轮播、切换动图播放、翻到下一张。[提示函数](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L531) 只要看到动图就把播放键换成图片主操作的键。[底栏按钮](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/dock/rows.rs#L377) 和 [右键动图项](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/context_menu.rs#L874) 直接切动图。轮播和动图同时存在时，按钮与空格指向的对象不同。建议保留现有空格顺序，只有按键与该按钮实际效果相同时才显示为它的快捷键。

### 2. 菜单借用了另一个动作的键

| 入口 | 单击结果 | 所标按键实际效果 | 建议 |
| --- | --- | --- | --- |
| 字幕与偏移 | 打开字幕选轨和偏移面板 | 循环字幕轨 | 从打开项去掉换轨键。需要提示时写明“切换字幕轨”。 |
| 音轨与输出 | 打开轨道和设备列表 | 切到另一个音轨 | 不能暗示按键会打开列表或切设备。 |
| 速度 | 打开倍速选择，底栏右击恢复原速 | 增减速度 | 只在标明增减或恢复原速的操作旁显示对应键。 |
| 播放模式 | 左击选择，底栏右击轮换 | 轮换播放模式 | 保留已有右击说明。窄窗口的打开项去掉轮换键。 |
| 工作区预设 | 打开预设选择或保存 | 跳到下一个预设 | 明写轮换用途，不能和打开、直达指定预设混用。 |

可对照 [底栏字幕和音轨](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/dock/rows.rs#L213)、[窄窗口更多菜单](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/popover/more/sections.rs#L100)、[播放模式和速度按钮](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/fields.rs#L277)、[标题栏预设提示](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/titlebar/controls.rs#L605) 与 [实际点击](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/titlebar/controls.rs#L639)。[主键提示](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/workbench/shortcuts.rs#L43) 只是从最多四个绑定中取第一个有效键，并不会判断当前焦点、媒体、操作目标和是否能点击。短提示只展示一个键可以保留，前提是这个键能做所说的事。

**快进的长按文案也要跟随改键**。[当前设置说明](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/strings/settings/media.rs#L416) 写死右箭头，[实际处理](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_playback.rs#L156) 根据命中的无修饰绑定决定。改为其他单键后，长按跟着新键走。若只剩组合键，说明应明确没有符合条件的绑定。独立临时倍速依旧可以绑定组合键。设置、快捷键页和速度弹出菜单应使用同一个结果。

### 3. 投屏控制窗只部分读取用户键位

[控制窗按键解析](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/presenter_control.rs#L178) 已按当前键位识别指定显示器、前后媒体和前后照片，共 6 个动作。播放或暂停、普通前后定位、音量增减和静音这 6 个动作仍按固定键识别。这段固定分支排除了 Control、Alt 和平台修饰键，遗漏了 Shift。下面用原解析函数、最小按键结构和内存键位作了核对，验证到函数返回值为止。

| 输入 | 主窗按方案匹配的意图 | 控制窗函数实际返回 |
| --- | --- | --- |
| mpv 视频，上箭头 | 大幅快进 | 加音量 5 |
| mpv 视频，数字 0 | 增大音量 | 没有匹配 |
| Iris 视频，Shift+右 | 大幅快进 | 普通快进 |
| Iris 视频，Shift+M | 添加时间标记 | 切换静音 |
| 静音从 M 改成 F8 | F8 静音，M 解绑 | F8 无匹配，M 仍静音 |
| 静图，空格 | 图片主操作 | 返回播放切换，未走图片主操作 |

建议控制窗只支持现有能力，读取当前方案全部有效绑定并完整匹配修饰键。若大幅快进或标记在控制窗不支持，忽略就好。保留 [控制窗执行时不打扰观众的处理](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/presenter_control.rs#L610)。单独验收改键、解绑和第二个绑定，避免“默认键碰巧一致”掩盖差异。

### 4. 键位、菜单、执行知道的范围不同

[命令面板构建](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/palette.rs#L153) 中，97 个动作最多 95 个能从面板找到。排除打开面板自身和独立临时倍速。其余条目里，四个旋转或翻转动作检查画面条件，文件、文件夹和网络流有独立组织，很多其他动作常列。[选择后](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/palette.rs#L794) 关闭面板再分发，不能直接把“面板当前抢占了焦点”当成底层命令不可执行的理由。

- **指定屏幕全屏时**，[标题栏](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/titlebar/mod.rs#L68) 在 Windows 且至少两块屏幕时展示按钮，[执行端](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L74) 在非 Windows 直接返回，在 Windows 缺目标时给提示。F11 和 F12 仍在两种平台规则里注册。建议非支持平台不提供可执行提示和无效占键，保留配置内容。Windows 单屏和双屏分别判断目标 1、2，不能把标题栏的双屏布局条件直接变成执行限制。
- **截图和视频缩放有额外条件。** [截图执行](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L551) 已区分音频、静图、动图、图库、比较和打开失败，[右键菜单](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/context_menu.rs#L926) 对原生图片还检查像素。[五个视频调窗动作](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/chrome/mod.rs#L1631) 需要有效视频尺寸、普通窗口且没有自定义工作台。建议由原业务函数给出当前是否可执行和具体原因，菜单与面板直接用。执行前再检查一遍，防止按下时目标已变。
- **选中坏图时要先核实目标。** [打开失败页](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/viewport_cards.rs#L762) 可能仍显示上一张成功图片。[收藏](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/catalog_ops.rs#L669) 取播放会话地址，[可旋转判断](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/view.rs#L115) 检查会话失败，[移除文件](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/photo_transfer.rs#L655) 用更严格的照片交互和本地身份。这里列为目标错位风险，尚无实机误写结论。应允许用户从坏图继续翻页，同时避免无意作用于旧图。
- **前后导航已有两种合理含义。** [底栏](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/fields.rs#L192) 已按混合队列和照片筛选区分照片与媒体。[媒体判断](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/catalog/navigation.rs#L852) 还处理插队返回、插件列表目标和队列边界。保留两组动作，只修正固定写“当前列表仅有一项”的错误归因。没有准确原因时，说明当前没有可去的上一项或下一项即可。

### 5. 系统键、插件和工作台都有边界

[固定入口](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/mod.rs#L28) 包括主修饰键+I 显示详情、主修饰键+Shift+P 打开命令面板、Esc 退出或逐层返回、主修饰键+Alt+Shift+R 恢复外观。前两项和可改键动作复用同一意图。macOS 还固定保留 ⌘Q。取消普通键后，这些入口仍然存在。建议在设置明确区分固定入口和可编辑键。恢复外观的菜单提示也不能仅查普通动作目录。

[录制器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/workbench/shortcuts.rs#L90) 会放过系统应用或窗口键。内存导入试验显示，在 macOS 规则下将新建窗口映射为主修饰键+W、Q、H、M，四项分别导入时都能成为有效新建窗口键。[运行时](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L382) 还会注册固定的关窗、退出、隐藏或最小化。此处确认的是两条规则可以并存，**未实测最终由操作系统或 GPUI 谁接收**。建议同一平台使用同一保留判断，跨平台导入保留原记录，在有冲突的平台禁止把该系统键派给无关动作。

[插件命令和直接预设绑定](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L455) 走工作区规则，不计入 97 个静态动作。[插件工作台的 6 个直接调用](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L2151) 包含播放切换、前后媒体、静音、模式轮换和全屏。[指针输入](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/viewport.rs#L736) 一部分复用 ID，一部分直接调用带参数的业务方法。[系统媒体键](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/mod.rs#L1317) 的明确播放和明确暂停有幂等语义，不能全改为反转。滚轮按预设速度档位、键盘按快捷键步长可以保留差异，[设置文案](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/strings/settings/media.rs#L383) 已明确是快捷键步长。统一这些入口时保留输入独有的焦点、参数和权限检查。

## 评审顺序

**第一批先过工作簿的验收场景 01 至 08。** 从改键副作用、按住与点击、置顶承诺、投屏按键和图片主操作入手。每条都能写出输入前的状态、发生的动作和允许改变的对象。确认修正这些行为时，不需要一次重写 97 个处理函数。

**第二批过 09 至 13。** 收拢菜单提示、可执行范围、导航对象和固定入口。检查宽窄窗口、改键与解绑、主键与附加键。改变用户设置后无需重启才能看见正确结果。

**第三批过 14 至 17。** 用临时配置和可丢弃副本检查长按、自动前进、失败媒体、文本编辑、弹层、拖动或切窗失焦。尤其要看一次操作前后哪些对象没有被改变。当前未进行真实文件移除、写用户配置或图形窗口实测。

**最后决定 18 和 19 的产品范围。**

1. **建议将音频字幕的五项能力成组评审。** 涉及切换字幕轨、提前、延后、偏移归零、加载主字幕。[现有产品记录](../../docs/DECISIONS.md#L90) 和 [字幕面板](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/popover/tracks.rs#L93) 支持音频显示、选轨和调整。建议先去掉不可达提示。随后只对音频已经具备同等业务能力的项开放对应按键，无法确认的先保持原范围。用核心冲突函数把五项分别按音频范围再查四套方案和两种平台共 40 次，默认键无新增冲突。已有自定义键、插件、具体媒体能力仍需重查。[逐句定位有专门的视频限定测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/mod.rs#L1838)，建议保留。
2. **建议图库沿用分层返回。** [进入图库](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/photo_gallery.rs#L196) 后，普通照片视口不再接收原键，[方向键和 Enter](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/photo_gallery.rs#L306) 属于图库，[Esc](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L998) 有按层返回逻辑。界面可直接写“打开图库，Esc 返回”。若要同键开关，单独允许该动作在图库接收原键，不能让整组图片快捷键穿透。

### 以后具体由谁管

| 决定 | 建议沿用的现有位置 | 可以合并或删除的重复判断 |
| --- | --- | --- |
| 动作在哪些媒体注册、哪些键生效 | [iris-core 的动作目录](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L50) 与 [Keymap](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/mod.rs#L890) | 34 个跨媒体动作的范围现在要在两份 ID 分支中同步。用一处范围声明派生冲突判断和注册条件。冲突预览和确认用同一组受影响项。 |
| 当前业务对象、可用性及执行结果 | 现有播放、目录、照片编辑和工作区设置函数 | 把执行函数已有的判断复用于展示，去掉 UI 猜出的对象数量和下一状态。只在实际改变成功后处理相关记忆、前进和反馈。 |
| 谁接收键、是否连发、何时结束 | [窗口动作注册](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L416)、[视口上下文](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/viewport.rs#L488)、[按键释放](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/mod.rs#L651) 和已有的临时动作处理 | 统一每次按压的规则，保留局部控件和系统键优先级。删除投屏控制窗对普通播放键的固定猜测，保留其能力限制。 |
| 菜单、面板、按钮和提示 | 已有动作分发、动作名称、主键提示和具体控件 | 只为相同结果附上相同键。移除临时查看的持久替代、借用别的动作的键和写死的长按键名。 |
| 退出和跨窗口操作 | [WindowManager 的退出检查](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager/draft_close.rs#L40)、窗口路由与原有平台实现 | 继续逐窗检查未保存内容。保留平台适配、设置录制、文本输入、插件宿主权限及文件身份复核。 |

这些是后续按真实问题收拢现有代码的建议。此次没有修改项目，没有引入新管理器、新动作、配置迁移或额外门禁。


## 逐项清单

编号对应动作目录顺序。动作 ID 指向目录声明，“依据”指向这条行为在当前工作树中的主要处理位置。下表的键使用 Iris 默认方案，主修饰键在 macOS 为 ⌘，在 Windows 为 Ctrl。两平台写法不同时按 macOS、Windows 顺序列出。打开选择器的文案随平台变化，移除原件在 macOS 为移至废纸篓，在 Windows 为移至回收站。

### 视频和音频（27 项）

| 序号 | 动作与 ID | 默认键 | 现行与建议触发 | 当前行为 | 处理意见 |
| ---: | --- | --- | --- | --- | --- |
| 01 | 播放 / 暂停 [`toggle_pause`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L223) | `Space` | 常规分发 → **单次** | 音视频切换播放。公共处理函数也会识别动图，投屏控制窗认固定空格。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_playback.rs#L120) | **统一**　音视频按有效绑定切换一次。动图的键和按钮按图片语义分别解释。 |
| 02 | 快退 [`seek_back`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L232) | `←` | 常规分发 → **连发步进** | 已加载且非直播时按设置步长后退。投屏控制窗直接识别左箭头。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L239) | **统一**　按有效键执行同一步长。持续按键才继续后退。 |
| 03 | 快进 [`seek_forward`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L233) | `→` | **短按兼长按** | 长按选项开启时，300 毫秒区分无修饰键的短按和长按。需正在非直播播放，按 ID 立即快进。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_playback.rs#L156) | **统一**　点击立即快进。键盘按命中的无修饰键计时，文案跟随改键。取消后不补跳。 |
| 04 | 大幅快退 [`seek_back_large`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L242) | `⇧← ／ Shift+←` | 常规分发 → **连发步进** | 按基础步长的 6 倍后退，限制在 15 至 120 秒。控制窗会把 Shift+左当普通左。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L258) | **统一**　保留大步与小步差别。控制窗不支持的大步键不能变成小步。 |
| 05 | 大幅快进 [`seek_forward_large`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L251) | `⇧→ ／ Shift+→` | 常规分发 → **连发步进** | 与大幅快退共用算法。mpv 的上箭头在控制窗会变成加音量。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L258) | **统一**　只认完整组合键。先确认支持的动作，再决定是否响应。 |
| 08 | 减速播放 [`speed_down`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L262) | `[` | **持续调速** | 键盘点按减一个设置步长，连续输入按时间调速。命令面板只减一步，松任意键会重置节奏。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L424) | **统一**　保留点按与持续调速。只让本次调速的结束或取消重置节奏。 |
| 09 | 加速播放 [`speed_up`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L263) | `]` | **持续调速** | 键盘按住会连续调速，命令面板只加一步。速度选择面板借用了增减键提示。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L424) | **统一**　调速和打开速度面板分开标明，按住结束后保留新速度。 |
| 10 | 恢复原速 (1.0×) [`reset_speed`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L264) | `⌫ ／ Backspace` | 常规分发 → **单次** | 将速度恢复为 1.0×，底栏速度按钮右键也调用重置。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_playback.rs#L463) | **保留**　保留显式重置。右键说明可显示重置键，不能写成增减键。 |
| 11 | 按住临时倍速 [`hold_speed_boost`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L273) | 未绑定 | **按住生效** | 四套方案均未绑定。用户绑定后按下立即临时加速，要求正在播放且非直播。无单次命令。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_playback.rs#L276) | **保留**　只允许有开始和结束的输入。用匹配的主键、修饰键或失焦结束。 |
| 12 | 切换单曲循环 [`toggle_loop`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L274) | `L` | 常规分发 → **单次** | 已加载非直播可用。进入单曲循环，再次触发恢复此前的非单曲模式。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/playback_ops.rs#L1235) | **保留**　保留与轮换模式的区别。主窗和菜单共用原来的模式记录。 |
| 13 | 切换播放循环模式 [`cycle_playback_mode`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L283) | `⇧L ／ Shift+L` | 常规分发 → **单次** | 非直播轮换播放模式。入口未像单曲循环一样要求已加载。底栏右键轮换，左键打开选择。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_playback.rs#L527) | **统一**　按键只轮换一次。选择菜单不要借用轮换键，空载时不暗改后续偏好。 |
| 14 | 设置或调整 A / B 点 [`cycle_ab_loop`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L292) | `⌃⇧L ／ Ctrl+Shift+L` | 常规分发 → **单次** | 依次取 A、B，区间已有时调整端点。处理代码直接读取时间和端点。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L102) | **验证**　保留调整端点。验证不能定位时的拒绝行为，按住不连续取点。 |
| 15 | 清除 A-B 循环 [`clear_ab_loop`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L301) | `⌃⌥⇧L ／ Ctrl+Alt+Shift+L` | 常规分发 → **单次** | 独立清除 A-B 区间，区别于设置或调整端点。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L163) | **保留**　只作用于当前区间。已经没有区间时不改变循环模式。 |
| 16 | 上一章节 [`prev_chapter`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L310) | `{` | 常规分发 → **单次** | 没有章节时提示，不调用切章。存在章节时向前切章。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L1106) | **保留**　是否有章和能否定位由播放层判断，保持章节与媒体切换独立。 |
| 17 | 下一章节 [`next_chapter`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L319) | `}` | 常规分发 → **单次** | 同一处理按方向选择下一章。mpv 方案用 PageDown。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L1106) | **保留**　沿用方案，不把 PageDown 固定解释为下一条媒体。 |
| 18 | 跳转到指定时间… [`jump_to_time`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L328) | `⌘G ／ Ctrl+G` | 常规分发 → **单次** | 需要已加载的音视频、非直播和有限正时长。已有模态时不打开。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L384) | **保留**　保留现有业务条件，命令面板展示和执行使用同一判断。 |
| 19 | 在当前时间添加标记 [`add_time_marker`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L337) | `⇧M ／ Shift+M` | 常规分发 → **单次** | 要求已加载、非直播、身份可保存且有媒体地址。同一时间能生成不同标记。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/timeline.rs#L202) | **验证**　一次主动操作只写一条。保留有意再次添加，禁止自动连发。 |
| 20 | 上一个时间标记 [`prev_time_marker`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L346) | `⌥[ ／ Alt+[` | 常规分发 → **单次** | 在非直播音视频的可见标记里按容差找上一条，不等同于上一章。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/timeline.rs#L287) | **保留**　保留相邻标记算法，边界不绕到别的媒体。 |
| 21 | 下一个时间标记 [`next_time_marker`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L355) | `⌥] ／ Alt+]` | 常规分发 → **单次** | 按相同条件向后查找标记。无标记时已有反馈路径。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/timeline.rs#L296) | **保留**　与上一标记共享判断和解释，清单变化后重新选目标。 |
| 22 | 增大音量 [`volume_up`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L365) | `↑` | 常规分发 → **连发步进** | 步长为 5。控制窗固定识别上箭头，主窗另有音量上限提示。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_playback.rs#L386) | **统一**　沿用同一步长和上限。控制窗使用当前方案，观众端可继续静默。 |
| 23 | 减小音量 [`volume_down`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L366) | `↓` | 常规分发 → **连发步进** | 主窗每步减 5，控制窗固定下箭头。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_playback.rs#L390) | **统一**　同一动作使用生效键和相同步长，不让方向键抢占其他方案。 |
| 24 | 静音 / 取消静音 [`toggle_mute`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L367) | `M` | 常规分发 → **单次** | 主窗查当前方案。控制窗固定识别 M，且未排除 Shift。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_playback.rs#L443) | **统一**　从有效绑定精确解析完整按键，取消绑定后旧键立即失效。 |
| 25 | 显示 / 隐藏字幕 [`toggle_subs`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L368) | `V` | 常规分发 → **单次** | 音视频均注册，音频额外同步歌词显示。写入可见性偏好。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_playback.rs#L540) | **保留**　保留音频歌词语义，区分显隐、换轨和打开字幕面板。 |
| 32 | 切换音轨 [`cycle_audio`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L399) | `A` | 常规分发 → **单次** | 少于两条时提示。有多条时切轨。音轨与输出设备按钮只打开选择面板。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L1088) | **统一**　换轨键只标在切轨动作。设备选择入口去掉该键或明确标注用途。 |
| 33 | 音频提前 (-0.05s) [`audio_delay_back`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L400) | `⌥Z ／ Alt+Z` | 常规分发 → **连发步进** | 音视频均注册，按步长减 0.05 秒，有上下限。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L957) | **保留**　沿用既有音视频范围，核实纯音频的实际效果，独立于字幕偏移。 |
| 34 | 音频延后 (+0.05s) [`audio_delay_forward`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L409) | `⌥X ／ Alt+X` | 常规分发 → **连发步进** | 音视频均注册，按步长加 0.05 秒。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L957) | **保留**　保留成对操作和边界，界面数值与实际命令同向。 |
| 35 | 重置音画同步 [`audio_delay_reset`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L418) | `⌥⇧Z ／ Alt+Shift+Z` | 常规分发 → **单次** | 恢复音频延迟至零，名称为重置音画同步。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L967) | **保留**　只重置这一项，不连带重置字幕偏移或播放速度。 |

### 仅视频（15 项）

| 序号 | 动作与 ID | 默认键 | 现行与建议触发 | 当前行为 | 处理意见 |
| ---: | --- | --- | --- | --- | --- |
| 06 | 上一帧 [`frame_back`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L260) | `,` | 常规分发 → **连发步进** | 按键只在视频视口注册。逐帧前取消临时倍速，随后发出逐帧命令。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L293) | **保留**　保留视频限定。命令面板也应要求当前视频可逐帧。 |
| 07 | 下一帧 [`frame_forward`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L261) | `.` | 常规分发 → **连发步进** | 与上一帧共用逐帧处理。将此键改为空格能连带清掉音频的暂停键。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L293) | **保留**　保持视频限定。解决改键范围问题，保留音频和图片上的空格。 |
| 26 | 切换字幕轨道 [`cycle_sub`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L369) | `J` | 常规分发 → **单次** | 仅视频注册。音频字幕面板也能选轨并引用该键。无轨时提示文字写作视频。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L814) | **待定**　建议音频具备同一换轨能力时也允许。决定前先撤掉无效或错配的提示。 |
| 27 | 跳到上一句字幕 [`sub_seek_prev`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L370) | `<` | 常规分发 → **单次** | 目录与现有测试限定视频。未选择字幕轨时会提示。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L887) | **保留**　保留视频限定，再要求有主字幕和可定位时间。 |
| 28 | 跳到下一句字幕 [`sub_seek_next`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L379) | `>` | 常规分发 → **单次** | 与上一句同属仅视频，不等同于下一章或下一条歌词。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L887) | **保留**　保留明确的测试边界，避免跟随其他字幕功能一并扩域。 |
| 29 | 字幕提前 (-0.1s) [`sub_delay_back`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L388) | `Z` | 常规分发 → **连发步进** | 仅视频注册。音频字幕面板已有减 0.1 秒的调节。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/popover/tracks.rs#L341) | **待定**　建议在已有音频偏移可用时同样放行，使用面板相同步长与下限。 |
| 30 | 字幕延后 (+0.1s) [`sub_delay_forward`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L389) | `X` | 常规分发 → **连发步进** | 仅视频注册。音频字幕面板已有加 0.1 秒的调节。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/popover/tracks.rs#L346) | **待定**　与字幕提前成对决定，禁止只扩大一个方向。 |
| 31 | 重置字幕偏移 [`sub_delay_reset`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L390) | `⇧Z ／ Shift+Z` | 常规分发 → **单次** | 仅视频注册。字幕面板也提供偏移归零。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/popover/tracks.rs#L351) | **待定**　与提前及延后采用同一范围。重置只归零字幕时间。 |
| 36 | 加载外挂字幕… [`load_subtitle`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L427) | `⌥⌘O ／ Ctrl+Alt+O` | 常规分发 → **单次** | 按键仅视频。调用主字幕文件选择器，加载中可排队，已有隐私与文件类型检查。 [依据](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris/src/ui/action_playback.rs#L611-L642) | **待定**　建议音频已有主字幕加载能力时适用。显式区分主槽和副槽。 |
| 37 | 切换画面比例 [`cycle_aspect`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L437) | `C` | 常规分发 → **单次** | 仅视频注册，循环切换宽高比。命令面板没有相同的媒体筛选。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L1175) | **保留**　保留与画面缩放和窗口大小的区别。无视频时不应发改比例命令。 |
| 42 | 视频窗口 · 适应屏幕 [`video_window_fit`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L458) | `⌥⇧0 ／ Alt+Shift+0` | 常规分发 → **单次** | 需有效视频尺寸、普通窗口且不处于自定义工作台。先适配画面再调窗。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/chrome/mod.rs#L1631) | **统一**　五项窗口缩放共用现有判断。无可用目标时面板不提供空操作。 |
| 43 | 视频窗口 · 0.5× [`video_window_half`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L467) | `⌥⇧1 ／ Alt+Shift+1` | 常规分发 → **单次** | 按有效视频物理尺寸取 0.5 倍，受显示器和最小窗口限制。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/chrome/mod.rs#L1631) | **统一**　统一五项的可用条件和边界，只传比例。 |
| 44 | 视频窗口 · 1× [`video_window_actual`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L476) | `⌥⇧2 ／ Alt+Shift+2` | 常规分发 → **单次** | 按旋转后的有效视频尺寸取 1 倍，区别于图片原始尺寸。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/chrome/mod.rs#L1631) | **统一**　沿用窗口几何算法。名称明确调整视频窗口。 |
| 45 | 视频窗口 · 1.5× [`video_window_one_half`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L485) | `⌥⇧3 ／ Alt+Shift+3` | 常规分发 → **单次** | 按有效视频尺寸取 1.5 倍，沿用工作区约束。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/chrome/mod.rs#L1631) | **统一**　与同组共用屏幕、缩放和窗口状态判断。 |
| 46 | 视频窗口 · 2× [`video_window_double`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L494) | `⌥⇧4 ／ Alt+Shift+4` | 常规分发 → **单次** | 按有效视频尺寸取 2 倍，无法调整时直接返回。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/chrome/mod.rs#L1631) | **统一**　保留动作和比例，五项同步禁用，避免菜单看似成功。 |

### 仅图片（21 项）

| 序号 | 动作与 ID | 默认键 | 现行与建议触发 | 当前行为 | 处理意见 |
| ---: | --- | --- | --- | --- | --- |
| 47 | 下一张 / 暂停动图或轮播 [`photo_advance`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L504) | `Space` | 常规分发 → **单次** | 先暂停正在播放的幻灯片，再按动图切换播放，其他照片或读取失败时请求下一张。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L543) | **统一**　按实际分支显示含义。只给结果相同的按钮附空格，按住不跨状态连做。 |
| 48 | 上一张照片 [`photo_prev`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L513) | `←` | 常规分发 → **连发步进** | 始终请求照片目标，底栏按钮在未筛选的混合队列可能改用上一媒体。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/viewport_cards.rs#L752) | **保留**　保留照片和媒体两种导航，按目标选择标签和键，网格优先。 |
| 49 | 下一张照片 [`photo_next`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L522) | `→` | 常规分发 → **连发步进** | 按照片序列向后，区别于空格的轮播和动图含义。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/viewport_cards.rs#L752) | **保留**　保留连续看图，松开停止发新请求。列表变更后按新目标处理。 |
| 50 | 切换 1:1 原始尺寸 [`toggle_image_size`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L531) | `⌥I ／ Alt+I` | 常规分发 → **单次** | 有几何尺寸时切换原始尺寸或返回，并丢弃临时预览。面板的临时查看也误走这里。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/viewport.rs#L697) | **统一**　这个动作保留持久切换，撤掉临时查看指向它的映射。 |
| 54 | 显示 / 隐藏缩略图条 [`toggle_filmstrip`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L543) | `G` | 常规分发 → **单次** | 要求照片序列至少两张且能定位所选项。失败提示固定要求本地列表。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/catalog_ops.rs#L1065) | **统一**　按真实可用条件提示，避免给归档或队列用户错误的本地限制。 |
| 55 | 开始 / 暂停照片幻灯片 [`toggle_slideshow`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L544) | `P` | 常规分发 → **单次** | 启动需照片或失败选中项，且可向后翻图。运行中可停，开始时可能恢复适应画面。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/popover/more/mod.rs#L463) | **统一**　保留独立开关。与空格、动图按钮共用当前实际状态，不互借提示。 |
| 56 | 随机播放照片 [`photo_shuffle`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L545) | `⇧P ／ Shift+P` | 常规分发 → **单次** | 有照片选择且不在图库时切换并记忆随机顺序，不直接启动播放。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/popover/more/mod.rs#L437) | **统一**　改清楚名称含义，说明切换的是幻灯片随机顺序。 |
| 57 | 照片图库 [`photo_gallery`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L554) | `⇧G ／ Shift+G` | 常规分发 → **单次** | 照片或读取失败且来源满足要求时可进。打开后进入图库层，原视口绑定不再匹配。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/photo_gallery.rs#L196) | **待定**　建议明确为打开图库，沿用 Esc 分层返回。若用原键关闭，需限定在图库层。 |
| 58 | 并排比较照片 [`photo_compare`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L563) | `C` | 常规分发 → **单次** | 退出优先。进入要求可交互、尺寸就绪、可固定参考图、非隐私且有比较目标。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/photo_controls.rs#L79) | **保留**　继续复用比较目标判断，进入限制不能堵住已有比较的退出。 |
| 59 | 翻页保持缩放和位置 [`photo_keep_view`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L564) | `K` | 常规分发 → **单次** | 遇到照片切换是否跨图保持缩放和位置，并更新记忆值。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/photo_controls.rs#L44) | **保留**　这是后续翻页策略，独立于当前画面缩放和临时查看。 |
| 60 | 按住临时查看原图或全图 [`photo_peek`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L565) | `Z` | **按住生效** | 键盘在可交互且尺寸就绪时保存视图并临时切换。按 ID 却调用持续切换的原始尺寸动作。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/photo_controls.rs#L122) | **统一**　从单次命令列表移除，删去按 ID 执行的替代动作。保留按键释放、失焦和主动修改规则。 |
| 61 | 清除照片评分 [`clear_photo_rating`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L567) | `X` | 常规分发 → **单次** | 与星级共用评分路径，值为零。自动前进只针对 1 至 5 星。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/photo_edits.rs#L289) | **验证**　保留清分不前进。写入前复核照片身份和权限。 |
| 62 | 照片评为 1 星 [`rate_photo_1`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L568) | `1` | 常规分发 → **单次** | 通过同一评分操作写 1 星。成功后满足设置与目标校验时可前进。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/photo_edits.rs#L289) | **验证**　一次主动按键只给一个对象评分。连发不能跟着自动翻页。 |
| 63 | 照片评为 2 星 [`rate_photo_2`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L569) | `2` | 常规分发 → **单次** | 写 2 星，完成时会复核打开代次、来源、当前目标和下一张。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/photo_edits.rs#L425) | **验证**　与其余评分共用防连发和异步目标复核。 |
| 64 | 照片评为 3 星 [`rate_photo_3`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L570) | `3` | 常规分发 → **单次** | 写 3 星，标记需指向有效照片，图库或打开失败会拦住。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_runtime/annotations.rs#L182) | **验证**　只处理原目标，失败页不借用上一张的身份。 |
| 65 | 照片评为 4 星 [`rate_photo_4`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L571) | `4` | 常规分发 → **单次** | 写 4 星。mpv 方案使用主修饰键加数字，其他方案用数字。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_runtime/annotations.rs#L112) | **验证**　统一评分入口，保留方案差异和输入框优先。 |
| 66 | 照片评为 5 星 [`rate_photo_5`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L572) | `5` | 常规分发 → **单次** | 写 5 星。完成后可按设置自动前进，成功写入和导航分开。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/photo_edits.rs#L425) | **验证**　保持评分和淘汰独立，提交失败不能前进或报告成功。 |
| 67 | 切换照片淘汰标记 [`photo_reject`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L573) | `⇧X ／ Shift+X` | 常规分发 → **单次** | 切换淘汰标记。按钮会对照先前显示值，快捷键按最新状态反转，不删除原件。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_runtime/annotations.rs#L126) | **验证**　保留旧按钮事件校验。按住不得反复切换，标记和移除原件严格区分。 |
| 68 | 移至废纸篓或回收站 [`photo_trash`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L582) | `⌦ ／ Del` | 常规分发 → **单次** | 键盘额外检查焦点。公共入口检查窗口、遮挡、可交互、隐私、本地身份和任务状态。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/photo_transfer.rs#L636) | **验证**　保留键盘额外保护。所有入口共用文件身份核验，长按一次不可波及下一张。 |
| 69 | 撤销照片标记 [`photo_undo`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L591) | `⌘Z ／ Ctrl+Z` | 常规分发 → **单次** | 仅可撤销标记操作，需可写、无待处理编辑且有历史。图库和失败页会拦截。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/photo_edits.rs#L213) | **验证**　保持标记撤销和文本撤销独立。不能把它描述为恢复删除文件。 |
| 70 | 重做照片标记 [`photo_redo`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L600) | `⇧⌘Z ／ Ctrl+Shift+Z` | 常规分发 → **单次** | 与撤销共享可重放条件和冲突校验，方向相反。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/photo_edits.rs#L222) | **验证**　撤销与重做分别判断是否有有效历史。失效后不能操作错误对象。 |

### 视频和图片（7 项）

| 序号 | 动作与 ID | 默认键 | 现行与建议触发 | 当前行为 | 处理意见 |
| ---: | --- | --- | --- | --- | --- |
| 38 | 顺时针旋转 90° [`rotate_cw`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L438) | `R` | 常规分发 → **单次** | 视频、图片共用可旋转判断，成功后重置视图。命令面板已有筛选。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L1183) | **验证**　保留共享判断，核实选中坏图仍显示旧图时能否误转旧图。 |
| 39 | 逆时针旋转 90° [`rotate_ccw`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L439) | `⇧R ／ Shift+R` | 常规分发 → **单次** | 与顺时针共用处理，角度为负。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L1183) | **验证**　共用可用性及失败目标判断，两方向只保留角度差。 |
| 40 | 水平镜像翻转 [`toggle_hflip`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L448) | `H` | 常规分发 → **单次** | 视频与图片共用显示轴翻转，返回平移轴调整。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L1200) | **保留**　保留显示坐标规则，复用现有可用性，按一下只切一次。 |
| 41 | 垂直镜像翻转 [`toggle_vflip`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L449) | `⇧H ／ Shift+H` | 常规分发 → **单次** | 与水平翻转共用处理，选择另一条显示轴。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L1200) | **保留**　同一可用性与状态来源，只区分所选轴。 |
| 51 | 适应窗口大小 [`fit_image`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L540) | `0` | 常规分发 → **单次** | 设置分组为照片，视频和照片均能重置视图，并清除待执行的原始尺寸请求。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L1024) | **保留**　保留跨媒体适应画面，不与适应屏幕的视频窗口合并。 |
| 52 | 放大画面 [`zoom_in`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L541) | `＝` | 常规分发 → **连发步进** | 几何有效时放大。图片考虑屏幕像素比例，视频按自身视图几何处理。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/viewport.rs#L671) | **保留**　统一键位范围和增减方向，保留各媒体的坐标换算。 |
| 53 | 缩小画面 [`zoom_out`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L542) | `−` | 常规分发 → **连发步进** | 缩小画面，手动缩放会结束临时查看的恢复记录。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/viewport.rs#L671) | **保留**　与放大共用条件，明确主动修改优先于临时查看的旧快照。 |

### 通用视口（5 项）

| 序号 | 动作与 ID | 默认键 | 现行与建议触发 | 当前行为 | 处理意见 |
| ---: | --- | --- | --- | --- | --- |
| 71 | 上一个媒体 [`open_prev`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L610) | `PgUp` | 常规分发 → **单次** | 按活动来源、队列和顺序规则向前。底栏会根据上下文切换到照片导航。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/catalog_ops.rs#L457) | **统一**　与纯照片导航分开，禁用原因按真实目标判断，避免一概称仅有一项。 |
| 72 | 下一个媒体 [`open_next`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L619) | `PgDn` | 常规分发 → **单次** | 使用媒体步进，可跨媒体类型。未筛选混合队列的底栏下一项走此动作。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/fields.rs#L192) | **统一**　底栏名称、可用条件、提示键和实际目标一起更新。 |
| 78 | 收藏 / 取消收藏 [`toggle_favorite`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L673) | `S` | 常规分发 → **单次** | 从播放会话取可分享的当前地址。读取新图失败时可能仍有上一张的地址。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L330) | **验证**　动作目标必须与用户能识别的当前对象一致。选中坏图时不得误收藏旧媒体。 |
| 91 | 媒体详情 [`toggle_info`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L783) | `I` | 常规分发 → **单次** | 常规键在视口，另有固定的主修饰键+I。动作直接开关，右键菜单要求有媒体地址。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L509) | **统一**　开时检查当前有效对象，已开时保留关闭。设置应说明固定入口和改键的边界。 |
| 92 | 统计信息浮层 [`toggle_stats_hud`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L784) | `⇧I ／ Shift+I` | 常规分发 → **单次** | 打开需媒体地址，且不在图库或失败页。已经打开可以走关闭分支。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L522) | **保留**　保留打开与关闭的不对称条件，作为有状态动作的参考。 |

### 工作区（22 项）

| 序号 | 动作与 ID | 默认键 | 现行与建议触发 | 当前行为 | 处理意见 |
| ---: | --- | --- | --- | --- | --- |
| 73 | 打开文件（按平台支持混选） [`open_file`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L628) | `⌘O ／ Ctrl+O` | 常规分发 → **单次** | 已有模态时拒绝。按平台能力选择文件或混合目录，返回后复核隐私代次再路由。 [依据](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris/src/ui/action_view.rs#L1141) | **保留**　沿用窗口路由与平台文案。一次只弹一个选择器，不改打开策略。 |
| 74 | 打开文件夹… [`open_folder`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L637) | `⇧⌘O ／ Ctrl+Shift+O` | 常规分发 → **单次** | 独立目录选择入口。macOS 的原生菜单省略独立文件夹项，打开文件入口按平台能力混选。 [依据](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris/src/ui/action_view.rs#L1176) | **保留**　保留动作和独立绑定，沿用相同的取消、隐私及路由规则。 |
| 75 | 打开网络流… [`open_url`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L646) | `⌘U ／ Ctrl+U` | 常规分发 → **单次** | 按键经打开网络流动作。命令面板有独立入口，直接打开同类对话框。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L372) | **统一**　保留面板的搜索词和说明，执行复用已有打开动作与模态判断。 |
| 76 | 刷新目录 [`refresh_directory`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L655) | `⌘R ／ Ctrl+R` | 常规分发 → **单次** | 插件源发刷新请求，本地走刷新任务并校验版本，未必每个来源都支持。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L737) | **保留**　保留不同来源实现，按来源能力给相同结果，旧任务不能覆盖新列表。 |
| 77 | 搜索目录 [`toggle_search`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L664) | `⌘F ／ Ctrl+F` | 常规分发 → **单次** | 可展开侧栏并聚焦搜索，已有模态或自定义工作台会拦截。Markdown 编辑器另有查找。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L693) | **统一**　目录只在拥有焦点决定权时响应。编辑器查找优先，提示跟随当前对象。 |
| 79 | 保存当前帧截图 [`take_screenshot`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L674) | `⌘S ／ Ctrl+S` | 常规分发 → **单次** | 工作区注册。执行排除音频、空载、图库、比较、坏图和动图。菜单对原生图片另看像素可用性。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L551) | **统一**　保留工作区入口，使用当前可截帧判断。编辑器保存优先，别占用不可执行的提示。 |
| 80 | 新建窗口 [`new_window`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L684) | `⌘N ／ Ctrl+N` | 常规分发 → **单次** | 有活动模态时拒绝，否则请求新建窗口，与打开文件的目标选择分离。 [依据](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris/src/ui/action_view.rs#L1132) | **保留**　一次新建一窗。改键导入和录制应同样处理系统保留键。 |
| 81 | 展开 / 收起侧栏 [`toggle_directory`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L693) | `Tab` | 常规分发 → **单次** | 页视图、全屏浮层、停靠侧栏走不同布局。模态或自定义工作台会拦截。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L638) | **保留**　保留按当前布局选择对象的规则。Tab 先服从文本、表单和控件导航。 |
| 82 | 切换全屏 [`toggle_fullscreen`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L702) | `F` | 常规分发 → **单次** | 经手动全屏准备后切换，涉及置顶和平台窗口状态。Esc 另有逐层退出。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L845) | **保留**　保留切换与退出两种语义。只操作目标窗口一次。 |
| 83 | 在显示器 1 全屏 [`fullscreen_display_1`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L711) | `F11` | 常规分发 → **单次** | 两平台均有 F11 绑定。执行只在 Windows 支持，先按主显示器排序。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L74) | **统一**　按平台决定是否提供动作，目标切换前重新确认屏幕。保留跨平台配置内容。 |
| 84 | 在显示器 2 全屏 [`fullscreen_display_2`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L720) | `F12` | 常规分发 → **单次** | F12 同样跨平台注册。Windows 无第二目标时现有路径会提示。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L74) | **统一**　平台限制和暂时缺屏分开。显示器拔出时重算，不能悄悄投到主屏。 |
| 85 | 放大界面 [`ui_size_up`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L729) | `⌘= ／ Ctrl+=` | 常规分发 → **连发步进** | 步进改变界面尺寸，安全键可在部分弹层上下文匹配。mpv 默认无键。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L555) | **保留**　保留与画面、窗口分开的界面缩放，按尺寸档位限幅。 |
| 86 | 缩小界面 [`ui_size_down`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L738) | `⌘- ／ Ctrl+-` | 常规分发 → **连发步进** | 步进减小界面尺寸，结束后按当前重置绑定生成提示。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L560) | **保留**　沿用同一尺寸档位。改键后只提示实际可用的重置键。 |
| 87 | 恢复标准大小 [`ui_size_reset`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L747) | `⌘0 ／ Ctrl+0` | 常规分发 → **单次** | 使用标准界面尺寸，独立于恢复外观的保留命令。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L565) | **保留**　重置只作用于界面大小，不能清掉主题、窗口样式或画面缩放。 |
| 88 | 循环切换窗口大小 [`cycle_window_size`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L756) | `↩ ／ Enter` | 常规分发 → **单次** | 窗口计划可安排新边界、进出全屏或不操作，阻塞浮层时返回。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/chrome/mod.rs#L2018) | **保留**　继续由窗口几何判断当前步骤，不能统一成视频缩放。 |
| 89 | 切换窗口置顶 [`toggle_always_on_top`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L765) | `T` | 常规分发 → **单次** | 播放时置顶且正在播放，菜单按实际效果写取消置顶，执行却切换为始终置顶。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/workbench/settings_ops.rs#L561) | **统一**　建议快捷键和菜单都切换是否始终置顶，菜单写出目标模式，勾选与动作使用相同条件。 |
| 90 | 切换无边框窗口 [`toggle_window_frame`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L774) | `⇧⌘B ／ Ctrl+Shift+B` | 常规分发 → **单次** | 走既有窗口样式切换，根据新状态显示无边框或标准窗口。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L479) | **保留**　保留独立动作，区分边框开关和完整的恢复外观。 |
| 93 | 打开命令面板… [`open_palette`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L793) | `⌘P ／ Ctrl+P` | 常规分发 → **单次** | 工作区有普通绑定和固定主键+Shift+P。面板不列自己，打开还要过弹层判断。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L820) | **统一**　保留固定入口，展示与改键分开。命令执行前按关闭面板后的目标重新判断。 |
| 94 | 打开设置… [`open_settings`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L802) | `⌘, ／ Ctrl+,` | 常规分发 → **单次** | 部分安全组合键可匹配模态上下文，能否打开仍由宿主弹层优先级决定。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/action_view.rs#L805) | **保留**　保留设置专属处理，已有更高层对话框时不覆盖，不重复创建。 |
| 95 | 循环切换工作区预设 [`cycle_preset`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L811) | `⌥W ／ Alt+W` | 常规分发 → **单次** | 按键激活下一预设。标题栏预设按钮打开选择列表，提示却引用轮换键。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_ctrl.rs#L1198) | **统一**　轮换、选择、直达指定预设各自说明。标题栏不把轮换键标成打开列表。 |
| 96 | 切换隐私模式 [`toggle_privacy_mode`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L820) | `⇧⌘N ／ Ctrl+Shift+N` | 常规分发 → **单次** | 执行切换并协调隐私状态。设置落盘失败时有单独反馈，旧操作还要检查隐私代次。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_ctrl.rs#L660) | **验证**　防止自动连发，沿用当前跨窗处理。状态已改变和写盘失败分别表达。 |
| 97 | 退出 Iris [`quit`](https://github.com/Alpenl/iris/blob/69760eb4c356a20cdafe1b30a1f4518c91150f1d/crates/iris-core/src/keymap/catalog.rs#L829) | ⌘Q ／ Ctrl+Q | 常规分发 → **单次** | 经 WindowManager 逐窗检查草稿。macOS 固定保留 ⌘Q，mpv 方案另有裸 Q。 [依据](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager/draft_close.rs#L40) | **验证**　保留应用退出与关窗的区别。普通键遵守文本保护，系统退出仍走草稿检查。 |

## 证据与复核边界

- 范围按当前工作树核对，基线提交为 `69760eb4c356`，包括读取时已存在的本地变更。源码链接对应这次快照，未来行号可能移动，动作 ID 可用来定位。动作主表与目录按顺序一一比对，6 个评级动作按星数展开，5 个视频窗口倍率各用独立 ID。
- 只统计内置可配置目录。保留键、编辑器局部键、平台菜单项、直接预设、运行时插件命令、导入导出等其他命令均作为相关入口分析，不额外凑数。同一动作可以有多个入口。
- 工作簿的“入口对照”中，菜单定义来自 `app_menus`，右键和主菜单提示来自 `context_menu.rs` 和 `titlebar/app_menu.rs` 的直接引用。破折号只表示该列检查的代码没有对应直接映射。具体展示仍受平台、宽度、状态和上层菜单影响。指针输入列包括可配置鼠标和滚轮意图，工作台列只记录直接调用动作 ID 的六个入口。系统播放和暂停为显式输入，列出的是相关产品意图。
- 核心实跑使用实际键位目录、有效键、冲突、覆盖、导入、重置与导航条件函数。内存模拟不读取或写入用户个人配置。投屏检查使用原按键解析函数，替换窗口和按键结构为只含所需字段的输入，未启动真实投屏。默认方案的 Windows 结果来自纯函数平台参数。
- 未编译和运行整个播放器，未验证 GPUI 真实事件顺序、系统连发、键盘布局、菜单拦截、跨屏窗口、libmpv 和原生照片处理。工作簿中的单项验收和跨动作场景是建议通过条件，不代表这些检查已在 macOS 或 Windows 完成。
