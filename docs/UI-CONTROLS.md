# Iris Next 桌面界面、控件与无障碍

本节定义重写版目标。M0 已有[播放器控件](../apps/desktop/src/ui/controls.rs)与[实窗复验](TESTING.md#m0-本地复验)。下方的[基线控件指南](#iris-界面控件开发规范)保留冻结版的代码、接口与回归路径。功能范围见[功能清单](FEATURES.md#窗口交互与个人设置)，实施进度和证据分别见[开发任务](TASKS.md)与[验收标准](ACCEPTANCE.md)。

## 默认工作区与视觉基准

当前播放按钮、[M0-6a 示例](../apps/desktop/examples/plugin_ui_probe.rs)、声明式工作区预设（`workspace-*`）以及已验证挂载的脚本插件面板（`script-panel` / `script-control-*`）均经实时 [`SemanticControlSet`](../apps/desktop/src/ui/semantic_control.rs) 与[命令按钮](../apps/desktop/src/ui/controls/command_button.rs)共享名称、ARIA 角色、焦点、点击、键盘（`Enter`/`Space`）、权限与失效窗口校验。按键与辅助技术操作分别只执行一次。同一控件重绘时保留焦点和系统节点身份。卸载后再挂载可沿用公开名称和布局标识，但须重建焦点与节点身份，旧系统引用和迟到的命令不得触发新控件。音轨和倍速作为状态公开。滑块用数值与上下限表达当前位置，可读时间或百分比放入说明。当前 macOS AccessKit 同时收到字符串值和数值时会优先把前者交给系统，验证须从原生树读回实际数值。系统滑块可按步长调整，也可直接设值。播放进度的单位为秒，音量使用百分比。拒绝缺失、类型错误与非有限数值，有限数值限制在控件范围内。GPUI 的动作载荷和 AccessKit 文本节点只在桌面层使用，应用和媒体层仍只接收播放命令。

M0-3d 用[跳转弹层](../apps/desktop/src/ui/jump.rs)验证一条完整的输入路径。时间按钮有可访问名称和当前值。弹层声明为模态，暂时从系统树排除背景控件，Tab 在输入、取消和跳转之间循环。输入法组合期间按键不得改变播放。焦点进入、光标移动或窗口调整改变光标矩形时，在布局完成后通知输入法更新候选位置。静止光标不随视频帧反复通知。取消候选应保留已提交文字和正在编辑的弹层。系统树通过单行文本节点公开文字、光标和选区，保留选区方向。辅助技术使用的字素位置与输入法使用的 UTF-16 位置分别转换。组合期间外部改写不得覆盖草稿。非组合选区按完整字素向外对齐，光标落在字素内部时移至该字素末尾。拒绝换行（含 U+2028 和 U+2029）、双向控制和超长粘贴时保留原文、选区并提示，不能截取前缀执行。取消或提交归还焦点，换片或关闭丢弃草稿。每次弹层的节点路径绑定本次输入框实体。重开后用前次系统树保留的取消按钮操作，弹层须保持打开，Escape 仍能关闭并还原焦点。

### 当前候选的桌面操作

下表对应当前检出的[桌面控件](../apps/desktop/src/ui/controls.rs)。macOS 的文件、窗口、跳转和复制快捷键用 `⌘` 代替 `Ctrl`，`Alt` 对应 `Option`。区间循环在各平台均用 `Ctrl`。弹层优先处理输入。`Tab` 和 `Shift+Tab` 在可操作控件间移动，按钮获得焦点时按空格或回车只激活该按钮。倍速和音轨设置也可用上下键移动焦点，`Escape` 关闭并归还焦点。

| 场景 | 操作与结果 |
| --- | --- |
| 打开与多窗 | `Ctrl+O` 选文件，`Ctrl+Shift+O` 选文件夹。按 `Ctrl+N` 或在命令面板选“新建窗口”打开空窗。各窗独立维护队列、焦点与播放，可同时播放。`Ctrl+W` 只关当前窗，`Ctrl+Q` 退出整个应用。全屏按钮切换显示模式，`Escape` 可退出全屏。 |
| 播放与队列 | 空格暂停、继续或重播。`PageUp`、`PageDown` 切上一项、下一项。`L` 切换单项循环，`Shift+L` 轮换播完暂停、按顺序播放、列表循环、单项循环和随机播放。 |
| 定位 | `←`、`→` 默认后退、前进 5 秒，加 `Shift` 改为 30 秒。文件条有焦点时左右键只浏览列表。支持逐帧的视频用 `,`、`.` 退一帧、进一帧。时间轴聚焦时 `Home`、`End` 到起点、终点。点击时间或按 `Ctrl+G` 可输入秒数、`分:秒`、`时:分:秒`、百分比或带正负号的相对时间。 |
| 章节与区间 | `Shift+[`、`Shift+]` 切上一章、下一章。时间轴的 A-B 按钮依次设起点、设终点、清除区间。`Ctrl+Shift+L` 设点，已有区间时调整离当前位置较近的端点。`Ctrl+Alt+Shift+L` 清除标记，包括只设了起点的情况。 |
| 倍速 | `[` 减速，`]` 加速，按住连续调整，`Backspace` 恢复 1×。范围 0.25× 至 4×。点倍速值可直接选常用倍速，把默认步长 0.10× 改为 0.01×、0.05× 或 0.25×，也可切换“变速时保持音调”，默认开启。 |
| 临时加速 | “长按 → 加速”和“按住 D 立即加速”分别启用，默认均关。播放已知时长的媒体时，开启前者可短按 `→` 松手前进 5 秒，按住满 300 毫秒临时切到 3×，也可选 2×、2.5×。开启后者可按住 `D` 直接切到同一临时倍速。时间轴或音量滑块聚焦时 `→` 仍操作滑块。松手、失焦、暂停、打开弹层或按 `Escape` 恢复原速，显式改速和换片会使旧恢复请求失效。 |
| 音量与静音 | `↑`、`↓` 每次调 5 个百分点，音量滑块聚焦时也可用左右键。`M` 切换静音，音量为零时恢复上次非零音量。默认上限 100%，在音轨菜单开启增益后上限 200%，此时轨道前 70% 对应 0 至 100%。关闭增益后超出部分回落到 100%。 |
| 选轨与同步 | `A` 循环切轨，也可在音轨菜单里选择。`Alt+Z` 让声音提前 50 毫秒，`Alt+X` 延后 50 毫秒，范围为 ±10 秒。`Alt+Shift+Z` 归零。换片保留本窗音量、静音和增益开关，重新确定音轨，同步偏移归零，恢复 1× 和默认保调。 |
| 音频输出 | 从音轨菜单的“输出与音效”打开，切换输出设备、声道布局、直通与下混参数；仅完成核实后的路由会延续到本窗下一次加载。普通资料退出时将非默认设备的 SHA-256 指纹与策略保存到本机 `playback-controls.json`（不落盘原始设备标识或标签）。系统自动输出仅在当前播放允许直通，下次加载恢复关闭；已保存的具名设备不可用时，下次静音并关闭直通，提示重选设备。 |
| 视频画面 | `R` 顺时针旋转，`Shift+R` 逆时针旋转。`H` 水平镜像，`Shift+H` 垂直镜像，`C` 轮换显示比例和填充裁剪。视频支持视口缩放（25% 至 400%，默认 `Ctrl+滚轮`，macOS 可用 `⌘滚轮`），不改变原始像素或窗口尺寸，非 100% 时在状态中显示缩放百分比。 |
| 视频输出中断 | 在 macOS 普通主窗口播放本地视频时，若原生输出中断且仍选中原队列项，Iris 会尝试在中断位置解码一帧。核对成功后，可在输入栏点“软件恢复至”及其后的时间，也可用 `Tab` 选中并回车。恢复后暂停在该处，按空格继续。队列顺序和当前项保持不变。文件已变更、没有可核对的画面或来源需要重新授权时，请重新选择媒体。 |
| 视频颜色 | 按视频流显示颜色标记。源未声明或当前轨道无法核实时保留未知。切换轨道或停止播放后清空旧值。 |
| 视频解码 | 在设置或命令面板切换自动硬解、软件解码和去隔行选项。仅当前视频生效。硬解偏好与实际解码分别显示，无法确认时不报成功。 |
| 媒体键 | 系统播放、暂停和切换命令作用于持有播放控制权的普通窗口。Linux 使用本机会话的 MPRIS，隐私窗口和安全模式不发布。 |
| 窗口与隐私 | `Ctrl+Shift+N` 新开空白隐私窗口，原窗口保持不变。显式普通资料或便携资料可在设置中保存短跳步长与多窗播放策略。游客可在本窗口暂停和恢复本机诊断，关闭窗口后清除状态。 |
| 参考窗与静音预览 | 在普通主窗的命令面板搜索“参考窗”或“静音预览”。主窗关闭会回收它的附属窗。静音预览不抢媒体键，也不读写自动续播。取消静音或调高音量生效后，预览可参与播放控制。 |
| 命名列表 | 在图库添加本地目录，选中媒体后打开“播放列表”，可新建、追加、调序或选播。用“记位置”保存本列表最近确认播放的那一行和播放方式。再次打开同一份持久资料时，重新授权目录后点“继续”。 |
| 插播 | 在“播放列表”点“插播”，将所选媒体排在当前项之后。插播不写入主列表，也不替换“记位置”保存的行。主队列只有一项时，最后一段插播自然结束后会尝试重新打开原项一次。返回时仍需有权访问原文件，之后按原播放模式处理。 |
| 旧版收藏与队列 | 用[资料维护命令](DEVELOPMENT.md#维护已选资料)导入后，从侧栏“更多”打开“资料库”，在“收藏”中查看收藏，在“播放列表”查看 `Iris 0.0.67`。失联媒体的收藏和列表条目仍会保留，播放前需重联并授权。 |
| WebDAV 认证与关联依赖 | 在“浏览 WebDAV 来源”中可直接点选认证模式（`Anonymous` / `Auto` 优先 Digest / `Digest` / `Basic`），公网仅允许 `https://`，仅显式确认的本地直连（`ConfirmedLocal`）允许 `http://` 认证，且禁止自动重定向与 URL 内嵌凭据。无障碍控件包括：`source-auth-mode-status`（`Role::Status`，显示当前模式）、`source-auth-username`（`Role::TextInput`，单行 ≤256 字节，拒绝控制与 BiDi 字符）、`source-auth-password`（`Role::PasswordInput`，Windows UIA 暴露 `IsPassword=true`，绘制/AccessKit/IME 仅显示圆点掩码、禁用复制剪切，编辑/提交/断开/销毁时清零内存）、`source-review-auth`（`Role::Status`，确认页展示认证模式摘要且不暴露凭据）及 `source-session-auth-status`（`Role::Status`，会话中显示系统凭据库或仅本会话内存留存状态）。原有 `source-address`、`source-action-{slot}` 与 `source-notice` 保持不变；凭据优先经 `CredentialVault`/`SystemVault` 保存，不可用时仅存本会话内存（零明文落盘/日志/书签/M3U8），断开、“切换账号”（`SwitchAccount`）或 30 分钟到期立即撤销句柄并比对删除凭据槽。选中文件后可通过“选择关联依赖”（`Session::open_related`）逐项勾选同目录 SHA-256 命名依赖，未勾选条目不获授权。 |
| 来源点播 | 在 WebDAV 中选择版本可核实的单个文件，确认临时读取后播放，支持至多 32 MiB 的标准 16 位 PCM WAV 和自含 MP4。已同意的匿名局域网直连目录另支持受控 HLS 点播（最多 32 段、30 分钟）、受控 HLS 直播（先读清单再确认定期刷新，每窗最多 6 段、120 秒，仅首窗写临时盘，不提供进度拖动与跳转，底栏显示“直播”计时，断档或断开即停）以及分轨播放（选 SHA-256 命名单视频 MP4 后配对同目录 SHA-256 命名单音轨 M4A 或 PCM WAV，合计最多 16 MiB，任一轨撤权即停播并清理）；认证来源对此类本地直连点播与跨重启断点保持 fail-closed 拒绝。 |
| 远端图库 | 在 WebDAV 目录中授权后，仅按图库当前可见范围在内存中按需加载单张不超过 4 MiB 的 JPEG、PNG、WebP 缩略图，滚动离开取消在途读取；按回车打开完整图片。收起图库、断开来源、切换目录或会话到期立即撤权并清理。 |
| 归档 | 在来源中打开 ZIP 或 CBZ 后，先读取目录，再选择单项。远端必须支持精确范围与稳定版本。拒绝整包替代、超限解压或授权失效的读取。 |
| 核验随附包 | 普通窗口从命令面板打开“插件中心”，在本机列表选择“核验随附包”。焦点进入首个结果组，`Tab` 或 `F6` 切换，上下键滚动。“返回”将焦点交还核验按钮。此页只查[随附包与本机记录](PLUGINS.md#离线安装与撤销)，不会安装、授权或运行插件。隐私窗口和安全模式没有此入口。 |
| 查看器核对 | 在普通资料中，本地 `.pdf`、无后缀 `%PDF-` 及未知文件选“核对查看器”，或选定匿名/认证 WebDAV 文件（零后缀预筛）后点“核对查看器（不读取内容）”（均无宿主硬编码 PDF 旁路；`.pptx` 保持 `PPTX_DISABLED` 拒绝且不触碰 `PdfEngine` 或插件）。用左右键切换候选，选“核对此候选”。仅已安装并通过核验的[实验查看器](PLUGINS.md#单份资源的实验查看器)可选“允许读取此文件并打开”；已授权 WebDAV 条目经 `RenewingReader` 在总有效期内有界续租且不向插件暴露地址或凭据；匹配 `%PDF-` 能力的查看器交接后才按需探测 `iris-pdf-worker` 并绑定 `PluginLease`，断开来源、切换账号、会话到期、服务端 `401` 或停用/卸载/撤权立即关闭文档并中止渲染。普通文本页每次翻页另行授权，`Escape` 撤权并返回。 |
| 挑片 | 已安装并确认适用的挑片命令后，在至少有两张照片的目录中锁定左图，左右键切换右图。默认联动缩放。选“分开缩放”先调整右图，用“调整左图”或“调整右图”切换操作对象。`+` 和 `-` 缩放，`Shift+方向键` 平移，`Home` 适窗。选“按左图联动”或“按右图联动”让两图沿用该侧的缩放和位置。评分、筛选和复制需要另行许可，数字键 `0` 至 `5` 始终给右图评分，复制前再次确认。 |
| 查找命令 | 点“命令面板”或按 `Ctrl+P`（macOS 用 `⌘P`），输入名称后用上下键选择、回车执行。设置提供快捷键方案和冲突检查。切换媒体时撤销旧命令的执行目标。 |
| 鼠标与手势 | 仅在活动窗口的媒体画面生效，弹层、图库聚焦及歌词覆盖区左键与滚轮不触发。视频默认：单击播放/暂停、双击全屏、中键全屏、侧键上下一项、滚轮音量、`Ctrl+滚轮`（macOS 为 `⌘滚轮`） 缩放、`Shift+滚轮` 快退/快进；音频同上但 `Ctrl+滚轮`（macOS 为 `⌘滚轮`） 默认未绑定；图片默认侧键上下一项。单击与双击可同时设置，双击只执行双击动作。可在快捷键设置按内容类别自定义、预览冲突，并按全量或单类别导入导出 JSON（省略 `gestures` 恢复该类默认，`"gestures":{}` 显式停用全部手势，单类文件不可跨类导入）。普通资料退出时按槽位合并保存手势。首次激活点击、移动超过 5 像素、按键、换片、失焦、切修饰键、触控滚动或取消阶段均中止未提交手势；触控板像素滚动仅在同目标未取消抬起且累计满 24 像素时触发一步。 |
| 标题栏 | Windows 与 Linux 的标题栏依次是命令面板、图库侧栏和设置，`Tab` 按此次序经过，`Shift+Tab` 相反。macOS 标题栏只有后两个，命令面板用 `⌘P` 打开。窗口置顶在 macOS 是红黄绿灯右边的蓝灯，在 Windows 位于最小化左边，默认键 `T`，`Tab` 在设置之后经过。Linux 暂不能置顶，不显示此按钮。Windows 的最小化、最大化和关闭由 Iris 绘制，点击和拖动仍交给系统处理。打开的文件能直接播放时，标题显示文件名，读屏另读序号和状态。打开失败、可恢复画面、放映中、尚未选定要播放的项，或同一批含文档时，标题栏下方才出现文件条。打开文件、文件夹或网址在侧栏“更多”里，也可用快捷键或命令面板。 |
| 设置窗口 | 点击标题栏设置按钮或命令面板中的“设置”打开独立设置窗口（默认 880×660，居中可缩放），包含常规（语言含跟随系统、启动窗口，及账号与本机诊断、文件关联与缩略图、按设置/快捷键/工作区预设/书签勾选的备份与还原、含“清理失效记录”的历史与数据子页）、外观（实时窗口预览、6 套内置主题与已授权插件主题色卡、布局/精修工具/OSD/全屏时钟、自定义字体及工作区预设子页）、播放（播放、窗口、截图含目录与 WebP/剪贴板、鼠标与手势、照片设置）、字幕与音频（实时字幕样式预览、字幕优先语言/字体/描边/阴影/背景/ASS 覆盖/副字幕位置、音调保持/透传/增益/下混参数）、快捷键（搜索、只看改过的、按键方案、适用范围、行内录制与冲突改用、全部恢复默认、导入导出，并在普通资料自动保存）、插件（已安装列表、启用/撤销/卸载确认、权限总览、添加离线包、复制诊断信息、目录打开与重扫）和关于（版本与离线模式说明、项目/安全链接、离线诊断导出、运行日志与诊断事件位置）七页。左侧搜索框支持中英文、选项名、说明、主题名、别名（如“硬解”）、快捷键、插件与子页跨页检索，`Esc` 清除，`Enter` 跳转首条结果并自动展开“高级”高亮约 1.6 秒。普通资料即时生效并串行落盘，失败或冲突时回滚并在顶部提示；隐私或临时窗口仅对当前窗口生效，不写入资料。 |
| 右键菜单 | 在播放画面、侧栏播放列表/队列项或文件/文件夹项上右击打开统一上下文菜单，支持方向键、`Enter`/`Space` 选择与 `Escape` 或外部点击关闭并自动避让窗口边缘。画面菜单含播放/暂停、静音、上下项、倍速、字幕/音轨、旋转/翻转（视频与静态图片均生效）、收藏、无边框、置顶、截图、复制画面、媒体信息与设置；侧栏菜单含播放、加入队列、收藏、移位/移除、在文件管理器中显示与复制路径。 |
| 控制栏 | 播放、时间、进度、音量、字幕、音轨、倍速和全屏留在控制栏。章节切换、清除 A-B 循环、截图、画面比例、旋转、翻转、画面调节、解码、笔记和媒体信息在“更多”里。画面调整过时，“更多”显示缩放和旋转状态。字幕、音轨、倍速和“更多”的菜单都贴在控制栏上方右侧，`Escape` 关闭菜单并把焦点交还原按钮。字幕和音轨菜单按文件里标注的语言和标题命名轨道，没有标注时显示序号。内嵌字幕与主字幕文件互相替换，副字幕可以同时显示。 |
| 无边框窗口 | 任何内容下都可按 `Shift+Ctrl+B`（macOS 用 `⇧⌘B`），或在“更多”和命令面板中选择。标题栏和控制栏浮在画面上并默认隐藏，播放、暂停、看图和首页都一样：指针移到上缘只出标题栏，移到下缘只出控制栏，离开即收起，停住不动超过“自动隐藏延迟”也收起。全屏看片时相同。用键盘在按钮间移动或打开菜单时保持显示。视频窗口贴合画面比例。控制栏显示时，内嵌和外挂字幕抬到它的上方，全屏时相同。拖动画面可移动窗口。设置随资料保存。 |
| 侧栏 | 停靠时与画面、控制栏并排，通到窗口底部。“文件”列出当前打开的文件夹或批次，“播放列表”列出保存的列表，“播完后”选择播放结束后的动作。侧栏“更多”可切换列表、封面或胶片条，只看图片或影音，停靠左侧或右侧，打开资料库，或把文件夹添加到资料库。选定一项后菜单关闭，焦点回到“更多”。本地视频取片头附近的一帧作封面，读不出时保留图标。 |
| 动图 | 多帧 GIF、APNG 或 WebP 可用“暂停动图”和“播放动图”控制。有限循环停在末帧，可重新播放。损坏时保留最后有效帧并提示。 |
| 工作区预设 | 普通窗口用 `Alt+W` 或命令面板依次切换浏览、逐帧对照、可选个人预设与本窗默认。预设控制栏接入实时 `SemanticControlSet`（`workspace-bar`、`workspace-restore`、`workspace-<cmd.id()>`、`workspace-<preset-action>`），释放或重绑时关闭旧控件集。启用后焦点落在“恢复”，用 Tab 逐个访问按钮。在播放器中可用 F6 或 Shift+F6 切换到工作区，图库展开时保留原有的图库焦点切换。可改侧边、时钟、按钮、来源、参考窗和内置主题。主题默认跟随本窗，恢复工作区后回到本窗当前配色。导入 JSON 先填编辑草稿，须再应用。导出创建新文件。切换不授予文件或来源权限。 |
| 脚本插件面板 | 经 Ed25519 `LocalTrust` 核验且获用户授权的 `plugin.js` / 编译后 JSX/TSX 面板挂载在播放内容区内，与工作区预设共用同一实时 [`SemanticControlSet`](../apps/desktop/src/ui/semantic_control.rs)（`script-panel` `Role::Group`、`script-panel-close` `Role::Button`、`script-panel-toast` / `script-panel-stale` `Role::Status`、`script-control-<id>` 对 `ui.Button`/`ui.Toggle` 公开 `Role::Button`、对 `ui.Text` 公开 `Role::Status`）。统一校验非空无障碍标签、角色、焦点、`Enter`/`Space` 与 `AccessibleAction::Click` 及能力授权；卸载、关窗、媒体重开、停用、卸载插件或撤权立即关闭控件集与 `ScriptSessionToken`，拒收一切迟到回调。 |
| 学习转写与原生信息流 | 普通构建学习面板保留 `study-transcription-status`（`Role::Status`，实时展示绑定音轨序号/总数/修订号、所选本地模型与已确认进度）及 `study-transcribe-*` 按钮；快进或倍速保持当前音轨的 PTS 锚定进度，切轨或重排轨道列表递增 `TrackGeneration` 并取消在途任务，过期回调以 `ErrorCode::StaleHandle` 零修改拒收；默认未显式选择已核验本地模型时不启动、不切云。原生合成信息流与音频附件完全离线、零 WebView 依赖，播放附件自动暂停后台音乐并在返回后恢复，附件前或附件中手动暂停则保留暂停态不误恢复。 |
| 双图挑片 | 用加减键缩放，两图联动平移用 `Shift` 加方向键，`Home` 适窗。撤销或重做只操作本面板上次实际修改的那张图。复制前核对清单，确认后如遇重名则停在冲突项，保留已经写出的副本。选“查看上次复制结果”核对目标文件夹、实际副本名、停止项和未开始项。左右键翻页，按 `Esc` 返回。遇到可重试的冲突或空间不足时，返回后按 `R` 重新核对剩余照片，再确认复制。关闭面板清除结果清单。 |
| 轮播 | 在图库标记起止照片，重复选择起点可以取消。未配对的选区不能自动扩大。放映时可暂停、前后翻页或停止，内容区按 `Esc` 结束。先呈现首帧，再计算停留时间。 |
| 照片标记 | 普通窗口中已载入的本地资料库静态照片可选一至五星、清评分、标为淘汰以及设置或清除色标。切换照片后撤销历史不能转给下一张。 |
| 目录跳过 | 在命令面板确认目录和秒数，`Esc` 取消。自动片头只比较一次，手动回看不再跳过。片尾需要连续播放经过切点，手动跳入片尾不会触发。 |
| 静图 | 左右键翻页，空格下一张，也可点工具栏页码两侧的箭头。`=` 或 `+` 放大，`-` 缩小，`0` 适窗，`Alt+I` 切换实际大小。按住 `Z` 临时切换全图与实际大小。放大后上下键平移，加 `Shift` 横移，`K` 切换翻页保持视图。 |
| 静图色彩 | JPEG、PNG 和 WebP 静图会按支持的内嵌 ICC 色彩配置转换到 sRGB。遇到“无法读取图片的 ICC 色彩配置”时可继续翻页。缩略图加载失败时，可在修复文件后选中图库里的对应项，按 `R` 重试。 |
| DNG 预览 | 部分 DNG 可显示内嵌 JPEG。工具栏标出“内嵌预览”和预览尺寸。切换到实际大小或按住 `Z` 时，看到的仍是预览图。图像的无障碍名称和“媒体信息”另列传感器尺寸，当前未解码传感器原始图像。 |

**章节阅读。** 查看器返回纯文本页后，焦点进入“查看器正文”。用 `Tab` 或 `F6` 移到“从首段阅读”并按回车。正文有焦点时，用左右键逐段移动。可调整字号或选“显示整页”。宿主按换行分段，长段每 512 个字符分开显示。切换段落和调整字号只用本页文字，不触发翻页或再次运行插件。

**本地书签和批注。** 仅本地文件提供“在本窗口记住本段”和“转到本机笔记批注”。每窗只保留一个书签，关窗清除。重新打开原件后，须用同一查看器包自行翻到原页，再选“在本页找回书签”。原件修订后，只有本页唯一匹配原文的段落才能重新定位。转到批注时会关闭查看器。核对摘录、输入最多 4,000 字的单行批注并点“保存作品”后，两者才写入一份通用笔记。可从“本机笔记与导出”搜索并选“导出 ZIP”。

**找回原文。** 普通窗口在“本机笔记与导出”选择“找回原文”，可以查看未收录的原文和旧修订。正文获得焦点后用左右键切换，按 `Esc` 返回。用 `Tab` 或 `F6` 移到“确认另存为新草稿”，按回车后才会复制文字。通用草稿不继承旧媒体关联或帧图访问权。原件保留，同一原文已有找回记录时请查看“全部历史与草稿”。此功能在关闭全部插件后仍可用。

**时间轴。** 悬停显示目标时间，拖动只更新预览，播放时钟和系统滑块仍反映实际进度。在命中区内松手才提交一次定位。区外松手、`Escape`、失焦、窗口尺寸变化、打开弹层或换片都取消拖动。常规轨道标出已确认的 A-B 端点。精细时间轴、缓冲、曲线和已看区间等目标另见 [F07](FEATURES.md#f07)。

**帮助与反馈。** 打开设置，搜索“帮助与入门”，再选“离线反馈”，无需登录。填写最多 4,000 字的单行文字后按回车预览。预览会拦截部分路径、联系方式和凭据特征，仍需本人核对全文。可手选一张不超过 2 MiB 的静态 PNG，先预览再添加。按 `Escape` 返回修改，可移除截图或错误摘要。预览中 `Ctrl+C` 仅复制文字。“选择文件夹并导出”新建 `iris-feedback.txt`，含截图时新建 `iris-feedback.zip`，同名文件不会被覆盖。手动保存的草稿只含填写的文字。普通资料重启后可恢复已保存的文字，隐私窗口与安全模式不保存草稿。当前反馈不会外发或自动补交。[反馈入口](ACCEPTANCE.md#m2-2i)与[离线导出](ACCEPTANCE.md#m4-2b)分别验收。

**本机诊断。** 从“离线反馈”打开“本机诊断”。普通窗口和安全模式可在此暂停、恢复与清空本窗口的错误计数。暂停保留已有计数，恢复后不会补记。附加前可以查看类别、代码和次数。清空或关闭窗口会使相关预览失效，已导出的文件由用户管理。隐私窗口不记录，也不能附加会话记录。“自动上报与隐私”分别显示使用统计、自动错误摘要的状态与字段示例。两者各自默认关闭，当前没有接收方，不能开启，不积压待发内容。[客户端诊断](ACCEPTANCE.md#m4-2a)和真实服务分别验收。

### 默认工作区目标

打开媒体时直接进入内容。空窗保留拖入、打开文件或文件夹、命令面板等入口。发现旧资料时才提供可关闭的导入提示。首次遇到缺少查看器的格式时再说明对应插件、来源、大小和权限。账号、同步与反馈按需从设置和帮助进入。播放区不增加常驻账号栏或教学遮罩。提示状态按本机资料保存，隐私窗口不写入进度。

标题栏、控制栏和侧栏按[精简稿](https://github.com/Alpenl/iris/issues/501)排布。保持主线紧凑的标题与路径、画面占比、橙色时间轴、左右侧栏、全屏自动隐藏和浮动模式。默认单画面，出现第二个标签时才显示切换入口。按可用空间调整布局，窄窗将低频操作收进菜单，同一操作在当前布局只出现一次。允许用户排序、隐藏或固定命令，选择插槽和布局预设。首版不提供自由拖放布局编辑器。

以下为默认比例下的逻辑像素。按界面大小、系统缩放和字体调整，分别核对实际绘制与命中区域。

| 元素 | 基准 | 依据 |
| --- | --- | --- |
| 标题栏 | 标准档 32，三个平台相同（小、大、特大依次为 30、36、40） | [界面尺寸](../apps/desktop/src/ui/kit/model.rs) |
| 间距 | 4、8、12、16 | [主线主题参数](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris/src/theme/mod.rs#L30-L51) |
| 底栏与普通行 | 高度分别为 36、28 | 同一套主题参数 |
| 时间轴 | 静止轨道高 4，交互时高 6，基础命中区高 18，整行高 20 | [主线时间轴](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris/src/ui/controls/timeline.rs#L25-L35) |

Iris 统一维护颜色、间距、字体、图标和控件状态，延续六套内置主题、四档界面大小、界面与等宽字体选择、简中与英文。通用控件按需复用 GPUI 组件，时间轴、画面区和媒体叠层由 Iris 维护。大字体、长路径和多语言下要能识别当前值、焦点及动作，不得裁掉必需的返回与确认入口。

## 控件语义与状态所有权

原生界面、官方插件和社区插件使用同一套控件语义。纯配置工作区预设（`workspace-*`）与单文件 JS / 轻量 JSX / TSX 脚本面板（`script-panel`、`script-control-*`）在桌面层统一经实时 [`SemanticControlSet`](../apps/desktop/src/ui/semantic_control.rs)（`ControlSource::{Declarative, Scripted}`、`ControlKind::{Button, Toggle, Text}`）校验并由 `render_semantic_button` / `render_semantic_text` 绘制，执行一致的无障碍名称、ARIA 角色、焦点、键盘、`PermissionDenied` 与 `StaleWindow` 守卫。布局、绘制、系统无障碍桥接和自动化测试从同一份状态读取信息。[应用层](ARCHITECTURE.md)提交业务变更，窗口维护菜单、焦点与输入草稿。控件读取快照、发出用户意图，渲染期间不发起网络请求、调用插件、写数据库或解码媒体。

- **身份。** 以稳定的对象和控件标识关联名称、角色、值、选中态、可用状态、动作及子项。重排、虚拟列表复用和跨面板移动后，焦点、草稿与短期反馈仍跟随原对象。不要以行号代替身份。
- **动作。** 指针、键盘和读屏操作经过同一可用性判断，提交前复核当前目标。禁用与忙碌要说明原因，选中态独立表达。事件只处理一次，点击行内按钮不能同时打开该行。
- **媒体。** 例如时间轴同时提供当前位置、可调整范围、可用动作与实际焦点。切换媒体后旧缩略图、章节和异步结果不能写入新视图。画面、预览和装饰元素不得重复产生可操作焦点。
- **授权。** 系统辅助技术、开发测试与经用户授权的自动化分开控制。可信确认框支持键盘和读屏，插件与自动化不能替用户批准授权。开发检查不得返回凭据或敏感输入正文。

### 虚拟列表与增量更新

信息流、长目录和大图库复用同一套列表行为。来源负责分页、业务筛选与稳定条目标识，宿主负责可见区、布局、焦点、选择与资源回收。列表中两次出现同一内容时，每个位置有独立的稳定行标识。分页游标和行号不能替代它。

- 视图按可见范围和有限预取窗口请求数据，按需生成行与缩略图。离开范围后取消无用取数并回收控件，保留需要恢复的焦点、选择与草稿。读屏和键盘能移动到尚未绘制的项目，滚入后接续同一目标。
- 初次取快照，后续可按列表修订增删、移动或更新条目。合并同批变更后再布局。重复投递不得重复插入，漏序、修订不符或游标过期时重新取快照。切来源、筛选或账号后拒收旧结果。
- 以可见行标识和行内偏移维持视口。顶部插入新帖、迟到图片撑高、字体或列数变化时，原阅读对象尽量保持可见。迟到图片改高后同时核对锚点和相邻行的实际位置，避免保住偏移却覆盖下一行。主动回到顶部才切到新内容。锚点删除后选邻近仍在的条目并提示，不替用户修改收藏或[持久定位](ARCHITECTURE.md#内容定位与恢复)。

阅读器换字号或换列宽后，按原文位置重新排版。引文恰好从软换行处开始时，上一行末的插入点与下一行首字可能共用同一文本位置。用目标字形的位置反查原文，确认高亮与读屏命中同一引文。

## 键盘、输入法与跨视图焦点

完整工作区要求 `Tab` 与 `Shift+Tab` 按可操作控件顺序移动焦点，用 `F6` 切换区域。当前候选的键位见[桌面操作](#当前候选的桌面操作)，尚未接入 `F6` 区域导航。快捷键按当前焦点范围分派。输入焦点、当前内容和[系统媒体键目标](ARCHITECTURE.md#系统媒体键与续播位置)分别维护。阅读文档、移动侧栏焦点或切换文本框不应抢走正在播放音乐的媒体键。

逐一核对旧方案。Iris、mpv 和 IINA 用 [Tab 显示目录](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-core/src/keymap/catalog.rs#L396-L401)，PotPlayer 用 [Tab 显示详情](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-core/src/keymap/catalog.rs#L446)和 [F6 切换画面比例](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-core/src/keymap/catalog.rs#L298)。迁入自定义绑定时按场景预览冲突，保留原命令、原绑定记录及命令面板入口。未经确认不改派，焦点遍历与区域切换始终可用。替代键位在 M2 验证后确定。

打开菜单或模态框前记录焦点来源。关闭时仅在目标仍可见有效且用户尚未移到其他控件时归还。输入法组合期间让输入法处理候选确认与取消，避免提交表单或触发播放。隐藏字段不参与遍历与提交。全屏、停靠切换及独立窗口关闭后，核对实际可见的目标。

[插件工作区](PLUGINS.md)可以重新组织内容或隐藏播放栏。退出工作区、权限确认及恢复默认界面由宿主掌握。[独立启用的 WebView](ACCEPTANCE.md#m3-2m) 只占宿主分配的矩形区域，网页保留内部语义。宿主与页面明确交接进入、离开与关闭时的焦点，避免重复遍历网页子树。导航、来源改变或停用时回收旧桥接，外部页面没有插件桥接权限。

### 分级呈现

按用户操作选择满足需求的最简单途径。同一插件可以组合多种贡献，缺少一项能力时仅停用受影响的贡献。宿主始终保留窗口、权限确认、退出、焦点返回和恢复默认布局。

| 路径 | 适用场景 | 验证要求 |
| --- | --- | --- |
| GPUI 原生控件与宿主画面 | 信息流、媒体目录、图库、时间轴叠层和可分块的文档页 | 语义控件、键盘、读屏与主线一致。滚动和缩放不在渲染时调用插件。 |
| 受限 WebView，独立启用 | 复杂排版、自包含 GLB 的 WebGL 预览 | 仅获准的包内页面可访问本视图桥接。支持键盘操作和可读的对象说明，缺网页环境可退出或改选适用查看器。 |
| 受信专业呈现，独立启用 | 需要专门计算的高分辨率图像分块或大型模型视图 | 先测可用普通路径的瓶颈。[M3-2k](ACCEPTANCE.md#m3-2k) 验证隔离组件产出受控图像或表面，宿主合成、处理设备丢失并回收。操作提供语义等价入口。 |

不同路径共用[资源授权与回收规则](PLUGINS.md#原生组件资源和数据传输)。专业呈现不开放任意原生窗口、GPU 指针或直接绘制到主播放管线的权限。

### 资料库焦点与确认

在普通窗口从侧栏“更多”进入“资料库”。全部、收藏、失联三种筛选共用列表。方向键移动，空格切换收藏，回车打开或选择重联文件。F6 切换焦点，Esc 取消。断开前显示目录和受影响条数，重联前显示新旧路径。两种操作都先聚焦取消。选择目录只检查该项同名文件，改名后须直接选文件。重联保留原条目身份，播放时重新核对目录授权。

## UI Gallery 与分阶段验证

UI Gallery 和本地预览共用真实控件与场景，支持切换宽度、主题、字号、语言、权限拒绝和模拟账号。隔离预览用于核对控件状态与动作，真实窗口另验组合输入、视频合成、焦点与系统读屏。

1. **M0 固定对照。** [主线中英文截图](https://github.com/Alpenl/iris/tree/a0453e73/docs/images)只作风格参考。M0-2 在 Windows、macOS 分别固定提交、素材、字体、窗口尺寸与缩放，重拍空窗、视频、全屏、侧栏、命令面板、照片、音频、设置、窄窗和浮动样本。Linux 没有同版主线，先在 Wayland、X11 分别记录 M0-3c 与 M0-3d 的最小窗口、原生画面、输入和读屏首样。
2. **M1 和 M2 补齐实窗。** M1 验三类媒体和双窗，M2 验完整桌面。在 Linux 按功能首次可运行的阶段逐场景补样并由产品负责人审定。其余两端与各自主线同机对照。覆盖宽 824 逻辑像素的窄窗、398 集长目录、中文输入、双屏和大字体。分别记录截图、裁切后的控件几何、键盘路径、读屏语义与实际呈现。
3. **M3 扩展联验。** 用纯配置和轻量 JSX 分别构建同一个带开关与按钮的面板。输入相同状态和按键，对照名称、角色、值、禁用原因、焦点顺序、动作次数和实际朗读。实测插件工作区、停靠面板和停用扩展后返回内置界面的焦点与资源释放。若启用网页视图，在 [M3-2m](ACCEPTANCE.md#m3-2m) 另验键盘进出、读屏不重复、撤权和缺环境降级。

Windows 核对 UIA 和 Narrator、NVDA，macOS 核对 AX 和 VoiceOver，Linux 在 Wayland 与 X11 上分别核对 AT-SPI 和 Orca。仅通过截图或模拟控件树时，系统读屏仍标为待验。

---

## Iris 界面控件开发规范

**现行实现基线。** 下文保留主线控件和隔离预览的实际实现，用于行为对照与选择性复用。

控件要让用户看得出当前值、知道能否操作，并且一次输入只执行一次动作。改动前先确定谁保存状态、谁接收事件、执行时还要检查什么。改完用[隔离预览](#隔离预览)和对应的[实窗回归](TESTING.md#控件交互回归)分别检查组件与业务流程。

## 状态放在哪里

| 状态 | 归属 | 变更方式 |
|---|---|---|
| 播放、队列、设置、插件任务 | `AppModel` 与各领域控制器 | [窗口壳](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/mod.rs)读取当前值，通过命令请求变更。下一次渲染以模型结果为准 |
| 当前窗口的页面、列表键盘位置、菜单和对话框 | `WindowShell` 内对应的[窗口状态](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/state.rs) | 用 `OverlayState` 管菜单互斥和关闭顺序，触发按钮从已打开的菜单推导选中态 |
| 面板停靠边、用户偏好尺寸、同边标签和独立窗口 | [PanelDeck 与 DetachedPanel](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/dock_panel.rs) | 容器按可用空间从偏好计算显示区域，内容按实际宽度重排。切换位置沿用原模型，详见[面板指南](PLUGIN_PANELS.md) |
| 面板展开成大界面、左栏和画面是否收起 | [Page](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ui/panels/page.rs) | 不改面板保存的停靠布局。渲染前由 `sync_page_surface` 统一决定画面是否隐藏、字幕画在画面里还是左栏。全屏、照片墙和自定义工作台暂时接管，退出后恢复 |
| 输入焦点、文本草稿、选区、输入法组合文本和撤销记录 | [TextInputHub](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/text_field.rs) 和 [TextInputBuffers](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/text_buffer.rs) | 用字段键区分编辑会话。重绘时保留草稿，提交、取消或离开时按字段的生命周期清理 |
| 悬停、按压、短期复制反馈 | GPUI 元素或[有稳定 ID 的控件](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/copy.rs) | 样式跟随命中区域。只在连续挂载期间保留的反馈可用 `window.use_keyed_state` |

[控件库](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/mod.rs)负责绘制和派发事件，不直接持有 `AppModel`。普通控件接收当前值和回调，调用处用 [`model_listener`](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/views.rs) 访问仍然存活的窗口壳。输入框和弹窗沿用现有窗口接口。涉及平台差异时复用 [platform](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/platform/mod.rs) 提供的能力，分层边界见[架构说明](ARCHITECTURE.md#1-分层)。

## 外观基线

Next 的数值统一来自 `apps/desktop/src/ui/kit/tokens.rs`，界面里不另写一套。

- **圆角随尺寸分级。** 勾选框和徽标用 `r_xs`（3px），按钮、输入框和列表行用 `r_sm`（4px），分段控件等外框用 `r_md`（6px），弹窗和预览图用 `r_lg`（10px）。外框的圆角等于内层圆角加两者的间隙。时间线保持细条和竖条滑块，不随圆角变化。
- **间距取 4、8、12、16、24、32、48。** 组内小于组间。设置页的分组相隔 24px，行与行之间不画分隔线。
- **边框只留给输入框、浮层和键盘焦点。** 次要按钮、分段控件、步进器和开关靠底色区分。弹窗标题和底栏不加横线。
- **选中项只用一层内缩底色。** 当前值另有文字或勾号，不只靠颜色表达。
- **每页一个视觉重点。** 设置页用大标题，正文用常规字重，说明文字用 `text_dim`。数值用等宽字体，含中文的值用界面字体。

## 选择按钮和事件

在 [`kit/button.rs`](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/button.rs) 选外观，再配置状态、说明和事件。最后绑定动作会消耗 `Button` 并返回 `AnyElement`。尺寸调整和子元素装饰放在绑定之前。

| 用途 | 入口 |
|---|---|
| 主操作、次操作、危险操作 | `Button::text(id, label, variant, size, t)`，使用 `Primary`、`Secondary` 或 `Danger`，尺寸有 `Xs`、`Sm`、`Md` |
| 普通或紧凑图标 | `Button::icon(id, glyph, t)`、`Button::compact_icon(id, glyph, t)`。只有图标时提供动作说明和适用的快捷键 |
| 小型操作或选项 | `kit::form::chip_button(id, label, active, t)` 复用 `Button` 的选中态 |
| 等宽数值或定制内容 | `text_button(id, label, t, cx)` 用于倍率等短文本。已有样式无法容纳的复合内容可用 `Button::surface` |

**让外观与交互共用一个判断。** `Button` 以 `!disabled && !busy` 决定是否绑定业务回调、显示悬停与按压效果、使用手形光标，以及 Tab 能否停在控件上。`selected` 独立表达当前选择，可以与禁用同时成立。用 `disabled_with_tip` 或 `busy_with_tip` 说明禁用原因或正在执行的动作，避免只调透明度。[弹窗提交](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/modal.rs)用 `with_submit_busy` 表达处理中，危险操作仍须保留原有确认流程。

[更新检查](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/settings/updates.rs)在渲染时显示忙碌状态，也在事件到达时重新检查任务状态。两次渲染之间可能已有其他入口启动了检查。

```rust
Button::text("upd-check-btn", label, ButtonVariant::Secondary, ButtonSize::Md, t)
    .busy_with_tip(matches!(state, UpdaterState::Checking { .. }), label)
    .on_click(model_listener(model, |this, _, _, cx| {
        if matches!(
            this.app.updater_state(),
            UpdaterState::Idle | UpdaterState::UpToDate { .. }
        ) {
            this.trigger_manual_update_check(cx);
        }
    }))
```

- 普通激活用 `on_click`。有焦点的按钮由 GPUI 将 Enter 和空格送到同一回调，避免再绑一次快捷键。预览用 `tab_index` 显式加入焦点组，该接口只在测试、调试或 `devtools` 构建中提供。禁用后即使焦点还在，操作也应无效，Tab 和 Shift-Tab 能继续移动。播放控件保留原有焦点和快捷键策略。
- 滚轮与触控板滚动事件统一使用 `.on_scroll(...)` 与 `ScrollEvent`（GPUI 0.3.0 已弃用 `on_scroll_wheel` / `ScrollWheelEvent`）。
- 行内独立动作使用 `on_click_in_row`，禁用时也截住冒泡。左右键共用可用条件时用 `on_click_and_right_down`。菜单需要按下即定位时用 `on_left_down`。标题栏的 `stop_mouse_down` 只隔离拖动等父级行为。
- 文本单行/多行截断统一复用 [`kit::ellipsis_text` / `kit::ellipsis_text_lines`](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/mod.rs)（底层调用 GPUI 0.3.0 原生 `.truncate()` 与 `.text_ellipsis().line_clamp(n)`，并保留换行符规范化；切勿将 `.truncate()` 与 `.line_clamp(...)` 串联，否则 `whitespace_nowrap` 会关闭多行换行）。
- GPUI 0.3.0 在布局阶段烘焙文本颜色：任何包含文字且使用 `.hover(|s| s.text_color(...))` 或 `.group_hover(..., |s| s.text_color(...))` 的容器必须带有 `.id(...)`（`Stateful<Div>`），否则悬停变色不会在重布局时生效。
- GPUI 0.3.0 默认按输入模态在按键后抑制 `.on_hover(...)` 回调；若控件需要在快捷键操作期间持续跟踪指针悬停（如[时间轴](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/timeline.rs)），必须显式标注 `.hover_listener_mode(HoverListenerMode::InputModalityIndependent)`。
- 从当前 [ThemeTokens 和 ThemeFonts](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/theme/mod.rs) 取颜色、字号和几何尺寸。文案用 `UiLocale` 和现有文案表。普通提示用 `tip`，局部主题用 `tip_in(t, label, key)`。窄窗让长标签换行，检查中英文提示和完整点击区域。

## 表单上报目标值

[`toggle` 和 `checkbox`](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/form.rs) 接收当前布尔值和可选的禁用原因。可用时回调收到 `&bool` 表示目标值。禁用时只保留提示和事件隔离。[`checkbox` 的备份选项](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/settings/backup.rs)直接保存目标值。

```rust
let selection = m.overlays.backup_selection;
let mut remaining = selection;
remaining.bookmarks = false;
checkbox(
    "backup-toggle-bookmarks",
    selection.bookmarks,
    s_bk::bookmarks_label(loc),
    t,
    (!remaining.any()).then(|| s_bk::keep_one_section(loc).into()),
    model_listener(&model, |this, &next, _, cx| {
        let mut selection = this.overlays.backup_selection;
        selection.bookmarks = next;
        if selection.any() && selection != this.overlays.backup_selection {
            this.overlays.backup_selection = selection;
            this.overlays.pending_confirm = None;
            this.notify_ui(cx);
        }
    }),
)
```

- 含图标、文字和空白的整行使用 `checkbox_row(row, checked, t, on_change)`。让行接收一次点击，尾部勾选标记只负责显示。互斥选项用 `segmented`，重复点击当前选项不派发变更。
- 若命令的语义是翻转最新状态，如[记住播放速度](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/settings/playback.rs)，让控制器读取执行时的值。用旧渲染值反推并写回会丢掉连续操作。
- [步进控件](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/form.rs)的两个方向分别由 `StepAvailability::between` 判断可用性。上下限取自执行操作时使用的同一组常量或插件声明。到达边界的方向不响应点击，另一个方向和重置仍按当前值独立判断。插件步进还要在量化后比较新旧值，结果相同就不派发。
- [插件控件](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ui/widgets/controls.rs)沿用插件、页面或弹窗和字段的作用域。提交前复核活动弹窗身份，交给 [`dispatch_widget_value`](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ui/widgets.rs) 区分草稿更新和插件动作。弹窗内没有显式动作时只更新草稿，保留宿主授权和提交边界。

## 身份、重排与短期反馈

**让 ID 跟着对象移动。** 行号可能在按下与松开之间变更。队列和最近播放用 [`media_row_id`](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/list_row.rs) 将列表作用域和媒体身份组合成进程内的键，避免路径和 URL 出现在 ID 中。[删除队列项](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/sidebar/playlist.rs)或[重置最近播放进度](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/sidebar/sources.rs)前，仍要从模型核对当前位置、媒体和操作条件。

- 尾部动作使用 `with_hover_actions` 和 GPUI 的 `group_hover`。隐藏时用 `invisible` 排除点击，显示时为动作留出空间，移出后还原标题、进度和角标。避免把悬停行号存进窗口，再在滚动和切页时逐处清空。
- [`CopyButton`](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/copy.rs) 用 `RenderOnce` 和按 ID 保存的一个可取消任务显示两秒反馈。[插件诊断](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/settings/plugin_diagnostics.rs)按插件区分，备份按操作区分。生成内容并发出剪贴板写入请求后才返回成功。GPUI 不提供系统写入确认。连击重新计时，失败清掉旧成功并保留错误提示，卸载时取消任务。反馈状态不保存报告正文。
- 切换主题、语言、尺寸或选中态时沿用原 ID。确实需要结束旧生命周期时才换键。例如重置预览会清理样例，照片[缩放按钮](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/dock/rows.rs)仅在边界提示变化时换键，以清除 GPUI 仍在显示的旧提示。

## 底栏空间和窗口尺寸

- [底栏布局](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/dock/mod.rs)根据媒体、停靠方式、可用宽度和界面缩放统一分配插件工具栏与状态组。两组独立计算。`Some(n)` 表示前 n 项在底栏，其余进入 `+N`。`None` 表示整组进入「更多」。[菜单](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/popover/mod.rs)和底栏使用同一份规则，单个动作只出现一次。只读状态保留说明，不占用键盘动作序号。
- [无边框贴合](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/chrome/geometry.rs)在进入无边框或收起停靠侧栏时记录当前视频的加载代次。解码器延后给出尺寸时仍可执行一次，按目标窗口重新计算侧栏占位。换片、离开无边框、用户主动调整大小或进入全屏和最大化时放弃旧请求。单次贴合不改变持续贴合偏好。
- [窗口回归](../scripts/test-window-interactions.py)使用独立测试插件，按 `ui_json` 中控件经裁切后的实际坐标点击。核对插件回复、`status_visible` 和 `status_buttons`，覆盖状态在底栏、整组移入「更多」、工具栏 `+N` 同时可用三种情形。总数只能说明插件已声明控件。

## 菜单和输入焦点

1. 打开阻挡输入的界面时记录[焦点来源](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/focus.rs)。新对话框设置字段键前调用 `begin_overlay_focus`。菜单互换保留最初来源。
2. 关闭时只清理自己拥有的字段。内置对话框共用 `close_dialog`，Esc 按 `dismiss_next_escape` 等已有路径逐层退出。调用 `reconcile_input_focus` 核对当前焦点、字段键和可见性。只有原界面仍拥有焦点且目标有效时才归还。
3. 多个输入框共用 `form_focus`。临时菜单打开时，单击另一个可见输入框应直接关闭菜单并把光标放到点击处。用 `active_form_key` 区分目标，刷新后继续在新字段输入。菜单内容、模态遮罩和清除按钮要拦住自己的事件，不能把点击传给下层文件或播放动作。
4. 沿用 [`TextFieldSpec` 和 `render_text_field`](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/text_field.rs) 的选区、拖动和输入法处理。输入法组合期间保留候选确认和取消按键，防止误提交或触发播放器快捷键。避免用定时器、下一帧强制聚焦或重放点击补救焦点冲突。

## 插件内容面板

- [富文本](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ui/rich_text.rs)由同一份排版结果决定绘制、命中与复制范围。重复链接按出现位置区分，拖选或滚动后释放不能触发动作。图片预留几何，复制时使用替代文本。
- [变高集合](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ui/collection.rs)按稳定行键与偏移保持阅读位置。首屏、刷新、翻页和重试只在可绘制的当前面板发起。暂停播放也要根据面板数据变化重绘。
- [多行编辑器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/text_field/multiline.rs)使用原有文本缓冲、输入法与撤销。预编辑时禁止提交。清稿前核对插件归属、窗口、面板、目标和修订。完整示例与授权见[内容面板开发指南](PLUGIN_CONTENT.md)。

## 插件表单

- 侧栏表单和浮动对话框共用 [提交回调与次要按钮](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ui/mod.rs)。按钮身份由插件 ID、表单 ID 和操作 ID 组成。点击时再次核对当前表单和操作声明，避免重排或换页后触发其他操作。主提交的 `action` 为 `None`，次要操作使用插件声明的 ID。提交期间两者都进入忙碌状态，取消仍可用。
- [字段缓冲区](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/text_buffer.rs) 根据 `visible_when` 判断可见性，渲染、Tab、焦点恢复和提交使用同一条件。隐藏字段保留当前草稿，提交时排除。本地编辑和插件刷新都要立即重算可见字段。焦点仍在原字段时保留，原字段隐藏后优先转交给原位置附近新出现的输入框。已经离开表单的焦点不应被刷新拉回。
- 侧栏和浮窗都将 `modal_scroll` 挂到表单内容本身。副标题和每个可见顶层控件分别作为直接子项，嵌套输入框使用所属顶层项的滚动索引。Tab、Shift+Tab、条件切换和错误定位都应把目标滚入可视范围。
- [表单状态](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/modal.rs)把本次提交与当前草稿分开处理。当前插件重复返回相同表单也表示本次提交已收到回复。其他插件的安装或刷新不能解除忙碌状态。编辑任意字段立即作废上次的成功或错误提示，异步请求仍在执行时继续禁止重复提交。只有当前草稿的结果才能作为验证反馈。
- 插件通过 `status`、`SourceError.kind` 和 `focus_field` 表达结果与纠错目标。宿主只聚焦当前表单中可见的输入框。协议细节见[插件接口指南](PLUGIN_API_0_0_1_MIGRATION.md)。

## 隔离预览

按[本地开发步骤](DEVELOPMENT.md#打开控件预览)构建调试版或启用 `devtools` 的开发版。运行 `python3 -B scripts/preview-controls.py --bin target/debug/iris`，Windows 使用 `target/debug/iris.exe`。[脚本](../scripts/preview-controls.py)用临时配置、隐私模式和独立控制端点打开空闲窗口，只挂载[真实控件样例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/control_preview/examples.rs)，不挂载工作区动作。

| 页签 | 手动复现 | 看什么 |
|---|---|---|
| 按钮 | 用 Tab、Shift-Tab、Enter、空格和鼠标把缩放调到 50% 或 150%，再点适应。切换校验和忙碌后提交 | 到边界后同向操作无效。校验通过且空闲时每次提交只加一 |
| 表单 | 锁定两项再点开关和长标签。分别点整行的图标、文字和空白，再重复选择同一分段 | 禁用操作不触发父行，整行每次只切换一次，长标签两端都可点 |
| 输入与菜单 | 输入一个字符，打开菜单，用 Esc 返回触发按钮。再打开菜单，直接点输入框继续输入 | 菜单关闭后新焦点不被抢回，原有草稿仍在 |
| 复制反馈 | 点 A 后换序，再点 B。重复点 A，打开模拟失败后点 B | 反馈跟着各自的报告，B 的失败不清掉 A。示例只返回成功或失败信号，不写剪贴板 |
| 图文 | 在多行框输入五行文字，用方向键跨行移动，再按 ⌘/Ctrl + Enter。拖选下方富文本并展开引文 | 前四行随内容增高，此后内部滚动。每次提交只计数一次，草稿不外发。选中内容和链接使用模拟动作 |

切换外观应保留样例值。重置应清除计数、编辑历史和复制反馈。用 Esc 逐层退出或点关闭按钮，也可以在启动脚本的终端按 Ctrl-C。增加样例时复用现有控件，在[预览协议](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/control_preview/protocol.rs)暴露必要的几何、焦点和计数，按实际渲染结果断言，不返回输入正文或凭据。

## 提交前复核

- 鼠标、键盘、悬停、说明和 Tab 顺序是否使用同一可用条件？测试应检查监听实际收到的次数，防止业务拒绝掩盖错误派发。
- 快速连击、换序、删除首项、切换插件和重置后，操作与反馈是否仍属于原对象？输入法组合、菜单关闭和字段切换是否保留正确的草稿与焦点？
- [自动化回归](TESTING.md#控件交互回归)覆盖表单的 2 种主题 × 4 档尺寸 × 2 种语言 × 2 种窗口宽度。真实相册和插件输入另有专项。记录实测构建和平台，未运行的专项单列。提交检查沿用 [AGENTS.md](../AGENTS.md)，这里的建议不增加仓库硬门禁。

## 设计参考

参考 Zed 固定版本的 [ButtonLike](https://github.com/zed-industries/zed/blob/7257a97d6b22b1f1c3776c5c7f1348bce1b1fcf9/crates/ui/src/components/button/button_like.rs#L757-L905)、[CopyButton](https://github.com/zed-industries/zed/blob/7257a97d6b22b1f1c3776c5c7f1348bce1b1fcf9/crates/ui/src/components/button/copy_button.rs#L94-L149)、[Checkbox](https://github.com/zed-industries/zed/blob/7257a97d6b22b1f1c3776c5c7f1348bce1b1fcf9/crates/ui/src/components/toggle.rs#L275-L286)、[菜单焦点归还](https://github.com/zed-industries/zed/blob/7257a97d6b22b1f1c3776c5c7f1348bce1b1fcf9/crates/ui/src/components/popover_menu.rs#L282-L316)和[控件样例](https://github.com/zed-industries/zed/blob/7257a97d6b22b1f1c3776c5c7f1348bce1b1fcf9/crates/ui/src/components/button/icon_button.rs#L306-L445)。[Iris 锁定的 GPUI 0.3.0](../Cargo.toml) 已原生提供所需的元素状态、悬停组、截断与焦点接口。沿用现有窗口树和调试管道即可，无需引入 Zed 的组件注册机制。
