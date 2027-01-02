# Iris Next 架构

本页先定义重写目标。分隔线后的[基线实现](#基线实现)供复用和回归定位，描述[冻结源码](https://github.com/Alpenl/iris/tree/a0453e7320117f7a67bff1612b89a83cf6a1cd97)。按[产品范围](PRODUCT.md)和[验收表](ACCEPTANCE.md)核对交付状态。重写在独立分支完成，桌面版本统一切换，保留 Git 历史、用户原件及已发布契约。

## 目录与编译依赖

M0-3a 的最小可执行路径为 `apps/desktop` → `iris-app` → `iris-core`。桌面检查输入、持有进程临时目录与文件锁，应用编排打开与关闭，领域负责加载代次和最终关闭状态。重开同一路径也分配新代次。保留的独立更新器、旧 SDK、随附包与示例供对照和契约检查。旧宿主及原桌面整套源码由冻结提交保管。下表给出最终允许边，未接入的能力按需建立。

M0-3c/d 的桌面还直接装配 `iris-media`，引用 `iris-base` 的共享文本规则处理标题和单行输入。真实路径仅用于打开文件，标题过滤控制字符与双向格式标记。应用层把意图变成带加载代次的命令，只有对应的后端观测才能推进时间、切换暂停或确认结束。每次打开都有新的进程内唯一代次。连续调节音量和倍速时以上次成功入队的目标计算下一步，显示值仍以实际观测为准。窗口保留音量，打开新文件前先应用，倍速按新加载重置。迟到回执不能影响新文件。媒体组件不依赖 GPUI，绑定只处理原生句柄、回调和缓冲区。

- 每个已加载窗口最多一条 `ThreadRole::MpvEventPump` 线程，持有客户端、渲染上下文与命令接收端。每个命令带有加载代次和独立序号。已入队、执行中以及等待读取回执的命令总量最多 8 条，同一时间只发一条原生控制命令。合并画面和状态时保留全部回执，拥塞时提示重试。打开或可见首帧超时应报告失败，普通操作失败保留会话。受控 HLS 直播在既有 `MpvEventPump` 上注册一次性只读 `irislive://media` `mpv_stream_cb` 管道（容量为 1 的同步通道提供背压，回调内不发起网络 I/O，不新增 OS 线程）；分轨音频通过结构化 `MPV_FORMAT_NODE_ARRAY` `audio-files` 节点附加，不拼接命令字符串。
- [视频缩略图](../crates/iris-media/src/preview.rs)使用 `ThreadRole::VideoPreviewWorker`，跨窗共用一个低优先级解码名额，不移动主播放器时钟。远端 WebDAV 图库缩略图复用图库在 GPUI 后台执行器上的 3 槽有界异步管线（不新增 OS 线程），仅按可见视口经可撤销 `ReadHandle` 内存解码单张不超过 4 MiB 的静图，滚动或断开即取消在途读取。Windows 将用户选定照片送往回收站时用 `ThreadRole::PhotoRecycle`，同一进程最多一个工作线程。
- 明确选择普通资料的 Windows、macOS 和 Linux 普通版进程可通过[本机打开入口](../apps/desktop/src/startup/forward.rs)转发本地媒体。持锁实例最多一条 `ThreadRole::SingleInstanceIpc`（`iris-open-files`）线程，一次只接收一个有时限的批次。双方核对系统用户、可执行文件和资料，接收窗收下批次后才确认，退出先撤销收件并回收线程，再释放资料锁。无法验证的平台保留资料占用错误。
- 每份已打开的普通资料由一个 [资料工作线程](../apps/desktop/src/profile.rs) 负责，登记为 `ThreadRole::ProfileWriter`（`iris-profile`）。同一进程的窗口共享客户端。通道排队上限为 16，满时立即报告失败。任务和回执绑定资料、打开身份及所属窗口或媒体代次。正常关闭先停止接收、排空已接受的工作、提交退出状态，再等待线程结束和释放目录锁。取消或异常退出要结束未完成的等待，不得在渲染过程中等待 SQLite。
- 启动层只清理本次会话的临时文件。普通窗口默认使用 Next 独立持久资料，只有全新目录能初始化。默认、显式与便携资料共享同一启动记录和单写者规则，退出保留。普通资料通过 `iris_data::config::DeviceFile` 在本机保存 `window-layout.json` 与 `playback-controls.json`（后者仅记录已确认的非默认音频设备 SHA-256 指纹、输出策略与自定义鼠标手势，自动输出在下次加载前清除直通，失联具名设备以静音和关闭直通启动；解析失败阻断覆盖写回并可由安全模式隔离）。安全模式、隐私窗口和视频探针不创建普通资料客户端。安全模式仅在手动检查时独占已有资料，核对原文件与安装选择后才能隔离损坏偏好、设备与手势、窗口布局或启动记录、停用指定插件版本或保留数据卸载。桌面负责装配 `iris-data`、`iris-plugin-host`，两者不能直接互调。`--update-status` 只通过 `iris-updater` 读取独立安装或恢复记录，不创建更新任务、重写资料或隐式重试。领域层保留观看区间、媒体键、时间链接和颜色，应用层在[标记与文本导出](../crates/iris-app/src/resume/markers.rs)复用 `iris-base` 的字符检查。
- 窗口通过[平台适配器](../apps/desktop/src/platform/video.rs)装配显示端。macOS 先确认 GPUI 原生视图、专用 CGL 上下文和 IOSurface 帧缓冲可用，再请求 VideoToolbox，解码器可自行回退。媒体线程按源比例在 3840×2160 以内绘制 BGRA，等写入完成才交给主线程的 CALayer。此路径有颜色转换和同步成本。通用控件、覆盖层和命中区域由 GPUI 管理。
- Windows、Linux 及原生端不可用的 Mac 走 libmpv 软件渲染 → BGRA → GPUI 图像，按源比例限制在 1280×720。实际收到的帧决定显示方式。窗口替换图像时退还旧纹理。原生显示在运行中断开时终止本次播放，清空旧画面并提示重新打开。该窗口后续使用软件显示，不擅自从头播放。
- 两种路径在媒体线程用 `NEXT_FRAME_INFO` 区分首个解码画面与空重绘。非阻塞渲染设置 `video-timing-offset=0`。普通窗口的待取槽只保留最新画面和状态，单独的状态更新不能抹去未显示的帧。隐藏时跳过提交，恢复可见时即使已暂停也要重绘。原生池最多四面，窗口或合成器仍持有时不复写，清除已闲置的其他尺寸。槽满时有界重试，持续占满 15 秒报告输出失败，不能据此断言驱动内部阻塞也能中断。
- 重新打开或关窗先撤销当前代次并取消工作，在后台等待回调解除、渲染器与客户端释放、线程退出。正常关窗在完成后才移除窗口，两秒后仍未完成则在窗口说明。回收失败只能阻断当前这次打开。意外断联须报告失败，过期通道不能结束新一轮播放。会话目录随退出清理。回收延迟和跨窗口误投均有[复验入口](TESTING.md#m0-本地复验)。

相对跳转在队列中保留增量。媒体线程等待上一条定位的回执和真正的播放重启，再处理下一条。暂停时切轨可能令后端的相对定位起点偏离画面，执行时改用最近观测的画面时间计算绝对目标。播放时仍由后端以运行中的时钟处理增量。命令目标不得提前写入显示进度。

关闭一窗仅撤销该窗的代次与命令。退出时先向所有播放器发出取消，再等待释放，最后清理进程目录。窗口数和正在创建的窗口都归进程管理。窗口焦点和队列独立，系统媒体键归属另验。

跳转弹层随窗口和加载代次失效。输入实体仅保留本次草稿、选区和系统组合文本，提交时按最新媒体时钟解析。复用[冻结版的纯时间规则和反例](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-core/src/player/time_parse.rs)，由领域层转换为 `Action::Seek`，应用层校验目标后提交。

本仓承载三个桌面平台、公共契约、SDK、开发与发行工具、随附插件、示例和文档。其他插件由作者仓库独立发布，可信原生组件在专用流程构建。插件目录只聚合元数据。大型二进制、模型和发行物放在带摘要的发布存储。

- 桌面通过[独立离线 PDF 工作进程](../crates/iris-pdf-worker/src/main.rs)（`iris-pdf-worker`）按页隔离渲染 PDF，主进程不直接解析 PDF 字节。应用启动仅初始化空的 `PdfEngine::default()`（零启动期 `discover_installed()` 或进程拉起）；本地与 WebDAV 打开均无宿主硬编码 PDF 旁路或包 ID 特判，`.pdf` 与无后缀 `%PDF-` 统一走查看器核对流程（`.pptx` 保持 `PPTX_DISABLED`）。仅当经 `InstallStore` + Ed25519 `LocalTrust` 核验、已启用且获用户授权的查看器通过能力匹配（`ViewerSpec::matches(None, b"%PDF-")`）并经 `Runner::submit_viewer` 校验后，才将 `(PluginLease, ReadSource)` 交接给 `Desktop::open_plugin_pdf(...)` 按需探测 `iris-pdf-worker`：宿主只接受位于主可执行文件同目录的常规文件（不检索 `PATH`、当前目录或符号链接），核对 `FileStamp` 与 `iris-pdf-worker.sha256`（macOS `.app` 包封存于 `Contents/Resources/iris-pdf-worker.sha256`）后按页拉起隔离进程，缺失或校验失败一律关闭为不可用；停用、卸载或撤销权限/版本信任时通过 `PluginLease` 与双向 `ReadSource` 取消立即终止在途进程、释放图像并关闭文档视图。macOS 使用 `sandbox-exec` 配合系统 PDFKit；Windows 使用零权限一次性 AppContainer 与 Job Object 配合系统 WinRT `Windows.Data.Pdf`；Linux 预加载系统 `libpoppler-glib.so.8` 与 `libcairo.so.2` 后立即启用 Landlock 空规则集、`PR_SET_NO_NEW_PRIVS`、seccomp-bpf 与 `setrlimit` 自封闭，验证读写与网络均被拒绝后才输出 `IRISPDF1` 就绪握手。
- [沙箱脚本引擎](../crates/iris-script/src/lib.rs)（`iris-script`，`#![forbid(unsafe_code)]`，仅依赖 `serde`/`serde_json`）以纯 Rust 虚拟机执行 `PackageEntry::Script`（`"entry": "plugin.js"`，与 `"plugin.wasm"` 互斥，共用 Ed25519 `SHA256SUMS` 与 `LocalTrust` 核验；Deno 2.9.9 仅用于离线构建/转译 TS/JSX/TSX，宿主运行期零 Deno 依赖）。[插件宿主](../crates/iris-plugin-host/src/runner/script.rs)在既有 `Lane`（`ThreadRole::PluginPoolWorker` 与 `ThreadRole::WasmEpochTimer`，纯 JS 包不初始化 Wasmtime，不新增 OS 线程）上执行脚本命令、面板与查看器，并按 `(plugin_id, window_id, load_gen)` 维护有界 `MediaStateStore`（同次加载跳转保留、重开复位、多窗隔离、关窗或撤权清空）；声明式工作区预设（`workspace-*`）与已验证脚本面板（`script-panel` / `script-control-*`）共用实时 [`SemanticControlSet`](../apps/desktop/src/ui/semantic_control.rs) 执行一致的无障碍名称、ARIA 角色、焦点、键盘、权限与失效窗口守卫。
- [受控只读认证 WebDAV 栈](../crates/iris-base/src/net/http_auth.rs)跨三层协作且不新增包依赖边或 OS 线程：`iris_base::net::http_auth`（`#[forbid(unsafe_code)]`）提供 `SecretString`（销毁清零、`Debug` 输出 `"[REDACTED]"`）、`HttpAuth::{Anonymous, Basic, Digest, Auto}`（RFC 7617 Basic 与 RFC 7616 Digest，优先 `SHA-256`/`SHA-256-sess`、回退纯 Rust `MD5`/`MD5-sess`，拒绝 `qop=auth-int` 与注入头）、`account_fingerprint` 及日志/URL 脱敏函数；公网严格限制 `https://`，仅 `HttpDestination::ConfirmedLocal` 允许明文 `http://` 认证。[`iris-plugin-host::webdav::Folder::list_with_query`](../crates/iris-plugin-host/src/webdav.rs) 与 [`iris-app::resources::http::Remote`](../crates/iris-app/src/resources/http.rs) 均在同一 `NetworkScope` 上最多执行一次 `401` 质询重试（维护 Digest `nc` 并响应 `stale=true` 刷新 nonce，不重发被拒 Basic），严禁重定向（`3xx` 返回 `Denied`）且零后缀预筛，认证来源对 `local_vod_target()` 与 `resume_binding()` 保持 fail-closed。桌面[会话层](../apps/desktop/src/ui/sources/session.rs)将不透明凭据信封写入 `CredentialVault`/`SystemVault`（`Authority::External(External::Source { .. })`），仅在 `VaultError::Unavailable` 时退回会话内存（`ChangedOrUnreadable` 拒绝），绝不暴露明文至磁盘、URL、日志、ARIA、书签或 M3U8；断开、切换账号、关闭、30 分钟到期或 `Drop` 立即取消 `CancelToken`、清零内存凭据并按槽位比对删除凭据库记录。[`Session::open_related`](../apps/desktop/src/ui/sources/session.rs) 负责逐项显式授权同目录 SHA-256 命名关联依赖；[查看器读取器](../apps/desktop/src/ui/plugins/viewers/input.rs)通过 `iris_app::resources::related::RenewingReader` 在总有效期内有界续租（120 秒切片、15 秒余量、最多 16 次，全程守卫 `!source.is_revoked()`），插件始终隔离于地址与凭据之外。

```text
apps/desktop/                  iris，GPUI、平台桥接、原生画面与装配
crates/iris-app/               窗口、会话编排、用户意图、账号、同步、反馈
crates/iris-core/              内容、队列、会话规则和领域类型
crates/iris-media/             图片、播放与后台媒体处理
crates/iris-mpv/               libmpv 原生绑定
crates/iris-data/              SQLite、配置、作品索引、同步变更记录
crates/iris-editor/            独立的多光标 Markdown 编辑器控件（只依赖 GPUI，不认识 Iris）
crates/iris-script/            纯 Rust 沙箱 ES JS 与轻量 JSX（createElement）执行器（仅依赖 serde/serde_json）
crates/iris-plugin-host/       清单索引、执行、授权执行点、服务与按需运行进程
crates/iris-pdf-worker/        独立 OS 隔离离线 PDF 按页渲染进程（零 GPUI/libmpv/Wasmtime/领域依赖）
crates/iris-updater/           独立更新及恢复
crates/iris-base/              受管任务、取消、受控 HTTP 认证、日志与脱敏
contracts/                     公共契约源与兼容夹具
sdk/{api,rust,typescript}/     iris-api、iris-plugin-sdk 和 TS 绑定
tools/{cli,import}/            iris-cli 和 iris-import
scripts/                       Python 维护入口、选测、验收和发行编排
plugins/bundled/  examples/    独立打包的随附插件与示例
build/  tests/  docs/          构建配方、验收样本和文档站
Resources/  third_party/       主程序资源、第三方补丁与许可
```

以下是主工作区的直接包依赖约束。左列使用右列，横线表示无其他工作区常规依赖。编译依赖与运行时进程分开统计。独立进程可由同一包内不同可执行目标生成。

```text
iris             iris-app, iris-media, iris-data, iris-editor, iris-plugin-host, iris-updater, iris-base
iris-app         iris-core, iris-base
iris-core        —
iris-media       iris-core, iris-base, iris-mpv
iris-mpv         —
iris-data        iris-core, iris-base
iris-editor      —
iris-script      —
iris-plugin-host iris-core, iris-api, iris-base, iris-script
iris-api         —
iris-updater     iris-base
iris-pdf-worker  —
iris-base        —
iris-plugin-sdk  iris-api
iris-cli         iris-api, iris-script
iris-import      iris-data, iris-core, iris-base
```

表中列出允许的依赖。[M0-3a](ACCEPTANCE.md#m0-3a) 只接通最小装配和无头测试，媒体 SDK、实窗与视频首帧在 [M0-3c](ACCEPTANCE.md#m0-3c) 验证。桌面入口可直接使用 `iris-base` 初始化脱敏日志与受管任务，领域请求默认经应用层。只有出现明确的复用、独立编译测试、发行或隔离需求才拆包。若需新增直接依赖，先列出真实调用者及理由，同步修改表格、依赖检查和正反例。不得预建空壳或保留两套包图。

Rust 业务包名用 `iris-` 前缀和短横线，入口、维护工具按表命名。模块与文件名用 `snake_case`。插件、示例和 TypeScript 工程独立构建。播放器进程的生产线程按角色登记。独立工具不引入播放器调度器，按实际并发需求检查任务上限、取消、退出回收与日志脱敏。锁定的平台配方、源码补丁与许可分别归档，构建输入保留精确路径和大小写，测试输入与运行输出分开。

桌面入口负责组装和平台转换，界面不持有播放器、数据库或者插件的内部对象。应用层接收用户意图，依据领域规则判断和提交状态。跨边界通过少量类型化请求、结果和事件连接，具体媒体、资料和插件实现由装配层接入。纯计算直接调用。应用层应能以模拟时钟和结果在没有 GPUI、mpv、SQLite、账号网络与插件引擎的环境测试。公共 API 由契约生成，宿主负责与领域值转换。SDK 仅依赖公开接口。更新器只依赖基础设施。

## 所有权与生命周期

| 范围 | 唯一负责的状态 | 结束时与不能越过的边界 |
| --- | --- | --- |
| 进程 | 平台入口、窗口登记、资源预算、只读包目录、系统媒体键目标 | 默认一个桌面进程。多个窗口不共用一个“当前文件”。明确退出时先停止接受工作，再取消、保存和回收。 |
| 资料 Profile | 账号会话、授权、包启用、设置、资料变更和同步队列 | 同一资料一个协调写入口。普通窗口可共享，隐私窗口独立临时域。切换资料或账号使旧回调失效。 |
| 主窗 | 一个活动工作区、一个主播放会话、可选参考会话、窗格与焦点 | 附属窗口绑定来源主窗与作用域。视图关闭只结束自己的请求，不能停止另一窗口或有独立授权的任务。 |
| 工作区、标签与 View | 导航历史、滚动锚点、阅读位置、布局、临时输入、查看器实例 | 默认空窗，用户可选恢复。浏览标签默认共享主会话。第二个标签才显示切换入口，按需分屏。恢复不得重建失效授权。 |
| 播放会话 | 主队列、插播、来源续播、活动项、加载代次、目标位置、播放意图 | 每次重新打开均换代。浏览、聚焦、热重载和静音预览不夺取播放。 |
| 引擎与任务 | 当前解码、呈现资源、在途工作与检查点 | 只报告观测值。按会话、请求和设备代次验证，不能直接改 UI、私人资料或主队列。 |

1. **处理输入。** 键盘、控件、系统媒体键与授权插件共享命令语义。决定作用域后生成操作。触发时和异步执行前都复核目标、版本、用户意图、会话和权限，不能依靠焦点猜测播放目标。用户显式改动优先于旧自动化。
2. **提交结果。** 只让匹配当前请求代次的结果进入状态。A→B→A 时第一次 A 的结束消息不能推进新队列。失败或取消保持最后一次成功内容和清晰的失败状态。旧画面、字幕、封面和歌词不可混入下一项。视图只读已提交快照，渲染时无 IO、命令分发或写入。
3. **维持队列。** 行 ID、内容 ID、修订与位置分别建模。同一内容可以在列表出现多次。按明确行与列表修订提交，失效索引丢弃。手选来源后优先播完临时插播，再返回原位置。主动选择队列行、替换整队和浏览目录分别处理。持久列表与状态由新资料层写入。
4. **区分阅读与播放。** 文档翻页、图片切换与媒体切集按前台内容和意图裁决。阅读时可继续听音乐。原生信息流与音频附件交接（[`ui/feed/clip.rs`](../apps/desktop/src/ui/feed/clip.rs)、[`ui/feed/transport.rs`](../apps/desktop/src/ui/feed/transport.rs)）完全离线且零 WebView 依赖：附件读取经有界 `.no_store()` `pulse_reader`/`prepare` 并随取消立即撤权，`Trip::matches` 严格绑定 `(lane, occurrence, post, attachment)` 身份，`MediaTargets::release` 守卫退出状态 `state.stops`；主动播放帖子附件时自动暂停后台音乐并保存来源锚点，返回后仅恢复本次自动暂停且此后未经用户修改或手动暂停的会话，禁止误恢复被用户提前暂停、播放附件期间手动暂停或已替换的队列。
5. **退出和恢复。** 先收集未保存作品、活跃音频、授权后台任务与草稿，区分关页、关窗和退出。最后一窗默认停在可恢复点，可由用户选择本次后台继续。安全模式只加载原生播放器与修复界面，不恢复第三方实例、工作流或账号任务。

主窗在初始化、状态通知和窗口尺寸变化时同步相应的显示状态。焦点变化和笔记独立窗口的开合也要通知受影响的主窗。右栏挂载、主题同步、字幕避让、图片定位和全屏时钟任务不由重绘触发。

### 系统媒体键与续播位置

窗口默认可独立播放。用户选择互斥后，开始新播放时暂停原播放，保留原队列和位置。媒体键在进程内选择一个目标，不向多个窗口广播。

| 操作 | 目标与状态 |
| --- | --- |
| 用户明确播放或控制会话，包括主动暂停 | 最近一次成功的用户操作决定目标。暂停后仍可用媒体键继续。主动播放参考画面或帖子附件时也按此规则处理。 |
| 聚焦另一窗口、阅读、静音预览、被动刷新或自动暂停 | 不转移控制。已有会话被临时打断时，按上面的恢复条件处理。 |
| 目标关闭或失效 | 按最近显式控制顺序回退到仍在播放的有效会话。没有此类会话时解除目标。先前已经发给失效目标的命令作废，不改投。 |

续播位置按资料和内容独立保存。两个窗口播放同一内容时，最后明确选择播放、定位或暂停的会话决定首选进度。保存时核对会话、加载代次、内容修订和用户操作顺序。后台自动保存、旧窗关闭和迟到的回调均不能覆盖较新的观看意图。片头跳过只在本次打开时比较有效续播点与片头终点，主动重看可回到更早位置。多个窗口或设备各自有无法判定先后的有效进度时，按[同步与冲突](PRIVACY.md#同步与冲突)保留候选供用户选择。隐私窗口不写入普通资料。

## 内容、资源与查看器

| 概念 | 稳定部分 | 变化部分 |
| --- | --- | --- |
| Content | 宿主管理的可打开、可收藏的内容。来源键按账号与来源隔离。 | 修订、清晰度、传输地址和临时转换结果不产生新收藏。不同剪辑不能默认为同一进度。 |
| Media | 视频、音频、图片这三类原生可播放表示 | 轨道、码率与设备由媒体管线处理，插件可直接提供媒体表示。 |
| Resource | 一次已授权的数据访问，以不透明句柄传递 | 一个内容可无资源或有多个资源。句柄受范围、内容版本、用途和期限约束。 |
| Viewer 和 View | Viewer 是声明的查看能力，View 是单次打开的实例 | 多窗格可读同一内容的不同位置。公共定位可跨兼容查看器，私有状态按查看器和版本保存。 |

打开流程先分出目录、插件安装、媒体与配套文件，再按独立打开、附加、预览、播放或入队意图筛选。仅静态查看类型、后缀和受限特征，无需运行插件。混合投放字幕、媒体和 PDF 时保留用户的每个目标。字幕同名优先配对，只有可播放项按明确意图进入队列。独立查看 SRT 可以选择对应查看器。

候选先满足平台、服务和可用性，再依次考虑本次选择、已保存的类型与意图偏好、原生三类查看器、唯一合适候选。其余列出选择。偏好须绑定来源和查看器 ID。既有候选消失或增权时说明原因，不向其他插件静默转交数据。源插件只列资源，由宿主决定是否可打开。完成[首次交接](PLUGINS.md#首次切换的旧包交接)后，安装 PDF 或其他新查看器无需发布新版 WebDAV。

各类内容共用收藏、历史、标签与基础搜索。当前查看器解释页内位置、帖子锚点和相机状态，宿主保管用户选择保存的定位。帖子和附件可各自收藏，附件换序不改标识。远程信息流默认只记录主动打开的内容，全文索引另选。多窗格按最后主动交互保存位置，旧标签关闭不覆盖。文档渲染复用同版本的可见页与分块，提供独立文本语义。若启用 PPTX，临时 PDF 仍指向原件，限制嵌套与资源开销。3D 路径独立验收，在隔离网页视图用自包含 GLB 验证 WebGL，外部纹理逐项授权。

### 内容定位与恢复

[决定 0004](decisions/0004-extensibility-and-harness.md)要求书签、历史和作品链接能够重新打开目标。一次定位（Locator）描述内容身份、创建时的修订、定位方式及版本、目标和可选的回退提示。它不携带权限、临时地址、凭据或活动句柄。打开时重新解析内容并验权。视图的临时滚动、展开和焦点状态不随书签传播。

- 宿主提供可复用的位置语义，如媒体时间、页、稳定子项。格式特有的位置由查看器解释，带命名空间和版本。换查看器只交付双方声明支持且获准读取的部分。私有位置不可识别时保留原记录，可回到已知章节或内容入口。
- 同一修订可直接复用有效定位。修订变化先尝试稳定对象匹配，再由兼容查看器重新定位。歧义、对象移除或只能近似恢复时，标明原因与候选，由用户决定是否更新原定位。不得将原来的行号、像素偏移或相邻同名文件当成同一目标。
- 例如电子书调整字号后按章节和段落锚点恢复，原页码仅作提示。漫画页可按归档内稳定条目标识恢复。插件卸载后，用户保存的引文、批注和原链接仍可导出。信息流中的同一附件可出现多次，收藏指向内容，返回位置指向[列表中的那一次出现](UI-CONTROLS.md#虚拟列表与增量更新)。

## 原生媒体与呈现

- 桌面使用 GPUI 控件和平台原生画面层。libmpv 负责实时音视频、音轨字幕与时钟，后台媒体处理复用 FFmpeg 库。静态照片以原生预览和细节加载优先，验证 ICC、旋转与透明度，受限格式、尺寸或色彩不支持时回退。动图时钟独立，不能改视频循环配置。
- 本机文件按授权走直接访问。网络或插件资源以受控流、范围或中继接入。视频帧和音频块留在媒体路径，状态快照、采样与文字走控制路径。专用分析仅在可见或明确需求时计算，优先返回摘要。播放、预取、下载和分析可共享合规读取，各自有独立取消权和保存权。
- 用户定位、缓冲、重新打开、自然结束和切流区分处理。只统计实际观看区间，暂停或拖动不填补足迹。跳片头片尾尊重续播位置、明确定位、循环和有效时长。排队的预览结果不可盖住真实提交。
- 原生画面由平台桥接，宿主控制有限的在途帧、提交完成、显示与释放。设备丢失、换屏、旧纹理晚到或窗体缩放时复核视图与设备代次。确认设备不再使用后回收，必要时按契约退到分块图像或低分辨率预览。跨平台零拷贝、任意着色器和插件直接操作 GPU 均非默认能力。详见[插件数据传递](PLUGINS.md)。

### 媒体时间与轨道

切换硬解时，libmpv 接受设置不等于已经启用硬解。先读回 `hwdec` 策略，再独立读回 `hwdec-current`。解码器重配期间，若后者暂不可用（`MPV_ERROR_PROPERTY_UNAVAILABLE`），等重配、播放重启或相关属性变化后从策略重新读起，不重发设置，不延长三秒期限。换轨、其他读回错误或超时均拒绝确认。自动策略下读到 `no` 表示实际使用软件解码。

公开操作绑定内容及修订、媒体表示、轨道身份和本次加载代次。区分持久的轨道选择依据与只在本次打开有效的后端序号。切清晰度或重开时重新核对轨道，无法唯一匹配则说明并重新选择。识别片段、字幕、标记与导出共用内容时间轴，明确时间原点、时间戳单位、区间起止和舍入规则。保留源时间基与到内容时间的映射，按实际时间戳处理变帧率和不连续区间，不能只用帧号除以平均帧率。

本地播放线程按本次加载的实际音轨列表循环，不保存后端序号。正在定位时先等其结束再切轨。命令回复只代表受理。音频重配置后核对目标轨、有效输出，异步读回解码采样率和音频时间戳。复用同格式输出时可能缺少第二次采样率通知。暂停时允许时间戳暂缺，仍须拿到本次配置的采样率。消费完整批次再确认，重配置会作废在途读回。若暂停切轨时未取得时间戳，恢复播放后须在三秒内核实目标音轨的有限时间戳。等待不阻塞后续控制，暂停、定位和片尾不计入这段时限。超时向用户报告切轨未能确认。

已显示画面的暂停视频临近片尾切轨时，解码器可能已无数据可读。仅在返回采样率不可用时尝试一次原位重同步。临时让解封装器提前 0.5 秒读取，定位目标保持不变。等待播放重启和命令回复，再确认恢复默认设置后重新验证音轨。普通跳转不增加预滚。换轨总时限三秒，超时拒绝操作，无法保证已还原时关闭该媒体实例。关窗可直接取消。

纯音频须有解码采样率和输出才能就绪，中途短暂失音从失效时单独计时。媒体时钟不接受命令值推算。片尾事件使进度条走满，跳转、摘录仍以实际位置为准。不能统一从容器时长扣减起点。

定位请求受理、解码到达和画面实际显示分别报告。跳转、换轨、重开后丢弃失效的预览与回调。独立分析任务只处理启动时固定的输入，完成后不得自动附加到另一条轨道。缺少可靠时间映射时允许独立查看，并说明联动不可用。

普通构建的[学习转写控制器](../apps/desktop/src/ui/study/transcription.rs)已接入单调递增的音轨绑定代次 `TrackGeneration { track: Option<AudioTrack>, generation: u64 }`，并通过[`study_tick`](../apps/desktop/src/ui/study/playback.rs) 的 `observe_study_transcription_tick` 实时消费播放回执：同一音轨上的定位、逐帧与倍速回执调用 `Controller::observe_playback_seek_or_speed` 保留按媒体 PTS 锚定的活跃进度；任何切轨（`CycleAudio`/`SelectAudio`）、音轨列表重排（`AudioTrack::revision` 变更）、启动、取消或切换本地提供者均递增代次并取消在途任务；`Controller::confirm_progress` 对旧音轨、重排修订、过期代次、非运行态或回退进度以 `ErrorCode::StaleHandle`（负 PTS 为 `ErrorCode::RangeInvalid`）零修改拒收。`LocalProvider` 默认缺省且拒绝全零摘要，`CloudTranslationApproval`/`request_cloud_translation` 在三项必需权限与显式外发确认缺失时一律 fail-closed 拒绝。

**同步组另行启用。** [M3-2l](ACCEPTANCE.md#m3-2l) 先验证双路视频和 RGB 视频配 C3D 动作捕捉数据。用户显式选主时钟及跟随对象，宿主管理播放、暂停、定位、对齐偏移、速率差与退出。插件提供采样时间、数据解读和呈现。记录每路有效区间、对齐依据及缺口。跟随端迟到、断段或失效时标出不同步，不能让过期画面冒充当前样本或阻塞主播放。解除联动保留各自位置，不改变普通多窗和媒体键规则。基础时序验证不依赖同步组实现。

[双路实测](../tests/probes/sync_group/README.md)使用媒体层的 `SyncMaster`、`SilentFollower` 和 `FollowerFrames`。启动时无声跟随端预播 200 毫秒，主路按原策略播放。两路从确认恢复播放的位置和 libmpv 单调时钟出发，按每帧的呈现目标时间估算媒体位置，避免异步会话通知将相邻帧标成同一时刻。重绘和时钟合并保留原画面时刻，暂停、定位和变速会重置时间基准。跟随端关闭 libmpv 的主动丢帧，按主画面时刻和相对速率选择到期画面，交付槽和呈现队列各自最多保留 12 张软件帧。一次唤醒前连续到达的画面保留各自时刻，超过上限先释放最旧画面。暂停或定位时清空呈现队列。该路径只供显式同步使用。普通窗口不预播，原生表面不进入队列。

## 用户资料与持久化

| 存储 | 唯一事实与约束 |
| --- | --- |
| 本地 SQLite | 每份资料隔离。保存媒体库、位置映射、收藏、记录、队列、结构化标记、恢复检查点与同步变更。仅对用户选择的目录增量索引、搜索与筛选。 |
| TOML 与 JSON | 主偏好 TOML，普通资料的 `keymap.json` 只保存键位、场景与冲突归属，设备手势保存在 `playback-controls.json` 中。独立 JSON 交换文件沿用原有导入和导出限制。高频临时值与长期偏好分开，只写本次改变的字段，不以旧窗口快照覆盖并发修改。 |
| 用户作品 | 默认置于资料内，可另选媒体旁或独立目录。通用格式，作品正文与可重建索引分别保存。卸载插件仍能读取和导出。 |
| 系统凭据服务 | 凭据不写明文文件，不进入普通备份、日志和同步。不可用时仅保留本次会话。 |
| 可重建与离线数据 | 缓存、模型、离线副本和下载临时文件分别记账与清理。卸载归档插件私有设置与数据，撤销授权，区分暂不恢复和永久删除。 |

默认一份资料，支持多份。设备路径、资源身份和授权分别解析。移动、复制、同路径替换、不同剪辑、失联盘符与文件修订分别核对，不能只看文件名、大小或临时 URL。匹配不明时保留待关联记录。解析失败时禁止覆盖，未知字段和扩展列无法无损保留时拒绝写回。配置分享、个人完整备份、跨设备迁移和记录同步分别处理。SQLite 与外部作品不承诺跨介质原子提交，记录文件修订并能重新扫描补漏。

最近播放记录附带当时的媒体版本。首页显示前、取帧前后以及点开时均复核媒体键与文件版本。不能核实的记录保留在磁盘上，不用于展示进度或取帧。笔记跳转只交付核实过的单个文件，同名目录不得展开。

旧版导入器在独立资料副本中读一致快照，复核 URI 摘要对应的旧笔记，报告重复、遗漏、冲突与孤立原件。验证完成后才提交，失败可重试。新旧程序不双写，回退不得重置安全决定或覆盖新作品。见[同步、恢复与删除](PRIVACY.md)和[旧客户端切换](RELEASE.md)。

笔记正文、已存图片附件、字幕与转写摘录、时间链接均随用户作品保留。导入与备份记录附件引用，恢复或导出后核对图片可读、引文完整、时间链接指向原内容。缺失附件或无法关联的媒体保留引用并提示，不按相似文件名替换。

导出笔记 ZIP 时，`original.md` 保留所选修订的原文。`note.md` 使用相对图片路径，只给可核对的时间链接补内容摘要。`note.json` 记录未能关联的裸时间在正文中的行号，从 1 开始。目录或所选笔记变化时停止，不覆盖已有文件。

笔记窗口属于本体，代码在 [`ui/notes`](../apps/desktop/src/ui/notes.rs)，可以单独成窗，也可以作为播放窗口右栏的一个标签。它提供搜索、编辑、分屏预览、草稿恢复、冲突另存、找回原文和 ZIP 导出，并能插入当前时间、画面、字幕和图片位置。点击时间或图片位置会跳转，目标文件没有打开时先打开它。从视频、音频或图片也能反向查看提到它的笔记。文字编辑由 `iris-editor` 完成，媒体关联、读写和跳转由桌面装配层接入。停用全部插件不影响这些功能和已保存内容。转写跟随、专业学习布局和协作仍由插件提供。

## 资源与调度

按[交付边界](decisions/0003-delivery-boundaries.md)分别验证桌面必需能力和独立交付项。首发验证受控读取、基本下载、离线文件、任务取消及资源回收。大型模型管理、推理优化、完整 HLS 离线包和直播录制可独立交付。下文的授权、资源限制和恢复要求在相关能力启用前逐项验收。

### 资源包、模型与任务

- **资源包**　插件提供功能，原生组件负责执行，资源包只装数据。包索引记录来源、包标识、版本、变体、许可、依赖文件、逐文件大小及摘要、兼容的服务与引擎。按需安装，先预留下载与展开峰值空间，完整验证后切换。资源包不能携带执行入口、安装脚本或动态库。用户可在选定的受支持格式内导入本地私有模型，外部引用随包校验，要求额外代码的模型单独走组件审核。
- **模型选择与可复现性**　普通插件请求转写、OCR 等服务以及语言、能力和本地处理要求。宿主选择兼容的服务、模型变体和设备。默认推荐兼容的本地方案，首次下载提示大小、许可和设备开销。允许用户手动指定。离线或资源不足不自动切云。任务启动后固定输入版本、模型摘要、引擎、参数和必要的处理环境，变更需重验，不混合结果。
- **存储与加载**　同一设备用户的资料间只对允许共享的公开只读文件按摘要去重，安装引用、授权和本地记录仍按资料隔离。私有模型与结果按资料或账号隔离。只有同一信任范围、兼容引擎、模型、精度和设备才可复用已加载只读权重。上下文、提示词、输入和推理结果按任务隔离。使用中固定旧版本，空闲时按内存压力释放。清缓存不删模型或离线内容，卸载解除引用，回收前展示实际可释放空间。
- **任务和重启**　实时播放不排入普通作业队列。临时请求随窗口、视图或会话取消。用户发起的独立任务可在关页后继续。只有获准持久化的任务写入资料内 SQLite。宿主保存任务定义、输入修订、已确认区间、服务和包身份、检查点及输出意图，禁止持久化活动句柄、登录凭据或短期下载地址。重启时重新解析与验权。下载可按策略恢复，分析按片段恢复，不可续做的步骤从头重做前说明代价。写入、上传和计费结果未知先核对。隐私任务不留恢复记录。
- **资源调度**　沿用[线程预算和取消机制](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-base/src/rt/mod.rs#L1-L59)，按设备统一管理 CPU、GPU、内存、磁盘和网络额度。播放与前台交互优先。每张 GPU 初始只准一项后台重推理，按片段交还资源。检测播放缓冲、音画同步、持续掉帧和内存压力，先缩减预取与后台并发，再暂停重任务，稳定后逐步恢复。无法安全分片且争用明显的任务等待空闲。不同插件公平排队，退出或取消中的资源实际释放后再归还额度。
- **工作流与任务入口**　首版配置支持有类型的顺序步骤，运行前检查契约、资源包、空间、处理位置和授权，逐步提交结果。任务在等待输入时释放闲置设备。保留主线布局，在有任务时显示简洁入口，详情展示等待原因、依赖、进度、暂停、取消和可恢复性。关闭最后一个窗口时可选暂停退出或本次继续后台运行。明确退出需要正确收尾，默认不注册开机服务。

### 网络、下载与虚拟文件系统

- **文件与内容来源**　分开 Source 的信息流、播放列表和搜索语义，与虚拟文件系统的目录和节点语义。两者可产出受控 Resource。文件节点用来源内稳定标识和修订号，支持按能力列目录、查询元数据、打开、区间读取和关联文件解析。宿主只读 WebDAV 适配器（`Folder::list_with_query`）不根据宿主支持的媒体后缀丢弃文件，`.pdf`、无后缀文件及 `.cards` 等未知格式均交由宿主按查看器和打开意图过滤。延续分页、目录与内存预算。原生本地访问保留直接路径，首版虚拟挂载只读，写入使用显式授权的目标操作。ZIP/CBZ 先做受限只读容器，远端具备随机读取能力时按目录与条目取数，整包暂存需考虑成本和授权。
- **网络职责**　来源插件处理账号、目录、业务和续期。宿主处理代理、连接、目的地校验、凭据隔离、超时、重试、限流和流量计量。网络授权按资料、账号（认证 WebDAV 绑定 `account_fingerprint` 到 `ResourceId.account`）、安装身份、用途及目标约束：`HttpAuth::{Anonymous, Basic, Digest, Auto}` 强制公网 `https://` 或显式 `ConfirmedLocal` 本地 HTTP，同一 `NetworkScope` 最多一次 `401` 重试并严禁重定向（`3xx` 直接拒绝），认证凭据由 `CredentialVault`/`SystemVault` 保管（不可用时仅存本会话内存，零明文落盘/URL/日志/ARIA/书签/M3U8），网盘凭据绝不交给查看器。提供离线、按系统网络和受限网络策略，模型自动更新与预取默认让位。保留[不同播放器中继的独立生命周期](https://github.com/Alpenl/iris/blob/a0453e73/docs/ARCHITECTURE.md#L352-L365)。
- **共享读取**　仅在授权域、来源实例、稳定资源、版本、字节表示、范围和响应缓存规则均匹配时合并读取。每个消费者独立持有权限、游标与取消权。播放跳转抢占预取。按资源和用途计算仍有权使用它的读者。最后一位退出或失去授权时取消该项请求，释放共用的临时缓存、续期状态与锁。其他视图仍开着也不能保留失权项。不把临时凭据、URL 或文件大小当作长期身份。尊重 Vary 与 no-store。预览缓存不能自动转为可保存副本。
- **关联文件**　宿主以已授权根资源、修订、用途和请求方为上下文解析依赖。核实来源、账号、容器与路径边界，再对所需子资源逐项判定，可汇总展示给用户确认（如 WebDAV 会话中通过 `Session::open_related` 逐项勾选同级 SHA-256 命名依赖，未勾选条目传 `None` 保持未授权）。只返回获准对象的限时只读句柄。外部来源另验，不传递原始凭据。限制层数、文件数、累计字节与展开成本，检测循环引用。依赖同一版本的文件须由根文件绑定的修订清单或可信快照证明一致。逐个核对 ETag 无法排除枚举或最后一次核对途中的替换。只验证已获准集合，无法确认时停止组合并说明原因，可选项可标明缺失后省略。打开单个模型不授予目录浏览权。
- **续期与取消**　传输地址或短期读租约到期时，宿主沿原来源绑定重新解析并验权（查看器对已授权远端资源经 `RenewingReader` 在总有效期内有界续租，每次核对 `!source.is_revoked()` 与对象/修订一致性）。仍为同一表示与修订才能继续。断开、切换账号、会话到期、服务端返回 `401` 或修订不匹配时立即停止旧请求并清理认证缓存，不能自动切换账号。来源负责续期细节，查看器和转换器只读宿主交付的资源。按[服务边界](PLUGINS.md#按功能声明依赖)处理需要完整输入或可能循环等待的调用。
- **断点与交付**　下载前确认保存权、空间、目标和冲突策略。普通 HTTP 续接验证同一表示的强验证器、206 与准确 Content-Range。等长 200 不接到旧尾部，412、416、来源修订变化或重新登录后先复核。不能确认同版时完整重新获取。先写独立临时文件，再核对完整性、已承诺的摘要及最终目标，同卷安全提交。重启时核对实际落盘区间和已交付结果。默认保留原有文件。网络限流与磁盘不足分别进入等待状态。
- **点播与直播**　HTTP 单文件、分段点播和直播使用不同下载策略。只在来源许可和实现支持时为 HLS 点播创建固定版本的离线包，保存所选画质、音轨、字幕、初始化段、分片、时间线和必要的离线授权。单独验证断网播放。导出通用文件需独立保存授权及兼容性检查。直播录制需用户主动启动，指定时长或空间边界，记录断档，不声称可以回补已消失的片段。
- **缓存、离线与用户文件**　自动缓存有预算且可淘汰，离线副本经用户选择并按来源授权使用，另存为生成独立用户文件。离线资源、已安装模型、任务临时空间和用户作品分类计量。断网或凭据过期按有效离线许可处理。主动退出账号停止关联任务并撤权，清理会话缓存，离线内容按来源规则锁定或在退出前说明删除影响。独立导出文件和作品不随账号或插件删除。普通清理不静默删除受保护内容。

首版虚拟目录只在 Iris 内部使用。导出、上传、覆盖必须走独立写入授权，不提供系统挂载盘和通用双向管理。模型仅允许兼容的纯数据文件，可以复制到受管目录或引用原位置。平台无法满足所需隔离时禁用相关步骤，保留本地播放。

## 平台边界

[M0-3e](TASKS.md#m0-3e) 只冻结原生播放、输入和无障碍下限。网页按需调查，原生组件隔离由 M0-6e 验证，两者均不阻塞原生画面试验。各端先选择最低候选环境与日常回归设备，结合 M0-3c 原生画面、M0-3d 输入与读屏的实测结果确定下限，再锁定对应媒体 SDK 配方。下表列出需填报的内容，系统版本和硬件下限均待实测。不能把旧脚本的编译参数当作支持承诺。

| 首发目标 | 下限与设备证据 |
| --- | --- |
| Windows x64 | 最低系统版本、图形设备和驱动、窗口叠层、输入法、UIA 与真实读屏 |
| macOS arm64 和 x86_64 | 分架构记录最低系统版本、GPU、显示缩放与合成、输入法、AX 与真实读屏 |
| Linux x86_64 | 参考发行版、最低系统库、图形栈和驱动。Wayland、X11 分别验证窗口合成、输入法、AT-SPI 与真实读屏 |

若 GPUI 阻断必要能力，先提供最小复现，再评估升级、上游修复或局部补丁，记录版本、原因、移除条件与三端复验。每行记录测试责任人、机器与系统版本、采样条件、硬件解码与 HDR 支持、最低图形能力、软件回退及实测链接。另表记录 WebView 缺失和原生组件隔离。用禁用硬解、缺少网页环境和试启动失败等反例核对可用范围。可选能力失效应给出原因与回退入口，基础播放或首发必需能力缺失时保留阻断，不能以静默禁用代替交付。完整界面按[分阶段验证](UI-CONTROLS.md#ui-gallery-与分阶段验证)补齐。

Windows、macOS、Linux 共用业务模型、资料、播放规则、授权语义与 GPUI。平台分别处理窗口、合成、输入法、系统媒体键、文件选择、凭据、回调、读屏和安装。Wayland、X11 独立验证。设备能力、渠道准入与用户授权分别判断。单个贡献缺失不妨碍同包独立贡献。移动端留待桌面完成，Apple 移动端采用 SwiftUI、Android 采用 Compose 的方向，优先验证 libmpv，再按平台选播放后端。届时复核 [Apple 审核规则](https://developer.apple.com/app-store/review/guidelines/)与 [Google Play 动态代码规则](https://support.google.com/googleplay/android-developer/answer/9888379?hl=en)。现在不搭建移动工具链或复制桌面布局。

<a id="iris-架构"></a>

## 基线实现

以下记录 a0453e73 的运行代码与平台经验。旧模块名、Wasm ABI、文件格式和两平台历史结论只适用于该基线；其中[第 6 节线程登记表](#6-并发模型线程清单与预算)同时作为现行 Next 分支 `IRIS-ARCH-009` 强校验的唯一真源（明确区分 9 类现行 Next 生产活跃线程与 14 类基线保留枚举）。替换某项实现时，同步迁移对应检查和现行说明，历史证据沿用原提交。

**文档勘误 · 2026-12-29。** 以下两处基线概览原记接口 0.1.5、SDK 0.4.0。复核冻结源码的[接口常量](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-api/src/lib.rs#L66)及 [SDK 清单](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-plugin-sdk/Cargo.toml#L3)，该提交两者均为 0.0.9。历史发布记录与协议代次不变。

---

### 基线说明

本文记录 Iris 的分层设计、macOS / Windows 原生视频合成、色彩管线、插件隔离架构与安全边界。决策和路线图见 [DECISIONS.md](DECISIONS.md)，历次决议讨论与取舍逻辑见 [DISCUSSIONS.md](DISCUSSIONS.md)，插件开发规范见 [PLUGINS.md](PLUGINS.md)，测试方法与实测数据见 [TESTING.md](TESTING.md)。

## 1. 分层

```
crates/
  iris-mpv/            libmpv 的手写 FFI（不用 bindgen）：client API + mpv_node 结构化传参 + RenderHandle 窄能力封装
  iris-api/            无头插件协议（protocol: 2 / ABI: 2）：根模块公共值类型与 v2/ 版本化线协议契约（仅依赖 serde）
  iris-base/           通用并发与网络底座：rt（CancelToken/Deadline/ThreadRole 受管线程与预算）+ net（HTTP/HTTPS 客户端、系统 DNS 与代理跟随、回环 HTTP、WebSocket/TCP 双工帧）
  iris-plugin-sdk/     Wasm 插件 Guest 侧 SDK：导出宏、类型化事件分发、异步任务/Blob 辅助与有界 JSON 校验（宿主零反向依赖）
  iris-plugin-guides/  官方构图辅助线插件（iris.guides）：使用公开 SDK 编译的可复现 Wasm 包
  iris-plugin-webdav/  官方 WebDAV 数据源插件（iris.webdav）：使用公开 SDK 编译的多实例远程存储 Wasm 包
  iris-core/           无头领域核心：纯状态机播放器会话、统一目录与独立队列、配置与 WindowFrame × DockStyle 模型、键位引擎、照片探测、凭据库与日志脱敏；不依赖 GPUI、iris-api 或插件运行时
  iris-updater/        客户端自动更新：Ed25519 签名 latest.json 清单校验、流式 SHA-256 下载、安全解压暂存与跨平台原地替换；不依赖 GPUI、iris-core、插件运行时或 iris-mpv
  iris-plugin-host/    Wasm 插件宿主运行时（pulley64）：显式 PluginHost、单窗口 WindowSession 门面、能力授权、有界网络/私有产物与三模流中继；不依赖 GPUI、iris-mpv 或 Session
  iris-app/            无头应用编排层：PlaybackController 播放控制纵切、CatalogController 目录/队列/书签/持久化纵切、PluginController 插件纵切、WorkbenchController 工作台设置/外观风格仲裁/键位纵切与全字段非 pub 的统一 AppModel 编排宿主（含两阶段停机与窄 devtools 诊断门禁）；传递依赖零 GPUI，不直接依赖 iris-mpv
  iris/                GPUI 应用：WindowShell 窗口壳与 5 层输入优先级栈、ThemeTokens/ThemeFonts 动态令牌、ui/kit 共用原语、强类型标题栏与纯媒体底栏、统一 VideoSurfaceBackend 平台视频层与系统桥接、单实例、调试管道
```

依赖方向严格单向：`iris` → `iris-app` → `iris-plugin-host` → `iris-core` → `iris-base`（`iris-app` 同时直接依赖 `iris-core`、`iris-base`、`iris-api` 与 `iris-updater`，`iris-updater` → `iris-base`），`iris-core` → `iris-mpv`，且 `iris` / `iris-app` / `iris-plugin-host` → `iris-api`；`iris-plugin-sdk` 仅由 Wasm Guest 插件（含 `iris-plugin-guides`、`iris-plugin-webdav` 及 `examples/plugins/*`）引用，宿主零反向依赖（`iris` 仅在 `src/video/` 中通过 `clippy.toml` 豁免使用窄能力 `iris_mpv::RenderHandle` 与 `Session::video_recovery`，业务与 UI 代码由编译器强制禁止触碰 `iris_mpv` 或构造 `RenderHandle`）。`scripts/check-project.py` 与 `clippy` 自动检查：

1. Cargo 依赖图强制隔离：`iris-base` 零领域依赖，`iris-core` 不依赖 GPUI、`iris-plugin-host`、`iris-app`、`iris-api` 或 `wasmtime`，`iris-plugin-host` 不依赖 GPUI、`iris-app`、`iris-updater` 或 `iris-mpv`，`iris-updater` 不依赖 GPUI、`iris-core`、`iris-plugin-host`、`iris-app`、`iris-api`、`wasmtime` 或 `iris-mpv`，`iris-app` 直接依赖禁止 `iris-mpv` 且全目标传递依赖零 `gpui` / `gpui-macros` / `gpui_*`（无头 crate 直接依赖同样全量禁止所有 `gpui_*` 拆分 crate）；
2. `iris-api` 常规依赖仅限 `serde`（不依赖 GPUI 或 `iris-mpv`）；
3. `crates/iris/clippy.toml`、`crates/iris-app/clippy.toml`、`crates/iris-core/clippy.toml` 与 `crates/iris-plugin-host/clippy.toml` 通过 `disallowed-types` / `disallowed-methods` 强制约束 `iris_mpv::*`、`Session` 与 `RenderHandle::new` / `Session::{render_handle, video_recovery}` 的调用边界（UI 拿不到 `&Session`，只经 `AppModel::playback_view()` 读取 `iris_app::PlaybackView` 中已缓存在内存里的状态，音频设备列表由 `SessionEvent::AudioDevices` 推送并缓存在 `PlaybackOrchestrator`），`scripts/check-project.py` 扫描全仓 `crates/*` 的 `src/` 与 `tests/` 禁止越权 `allow/expect(clippy::disallowed_*)`（以及宽泛的 `clippy::style` / `clippy::all` 豁免；仅显式豁免 `crates/iris/src/video/` 与 `crates/iris-core/src/player/mod.rs` 的 `render_handle` / `video_recovery` 两处，`iris-app` 与 `iris-plugin-host` 零豁免）；
4. `scripts/check-project.py` 禁止 `crates/iris/src/ui/` 散落 `target_os` 条件编译（架构约定同时保持播放写操作经 `AppModel` / `PlaybackOrchestrator` 下发而非直接构造 `iris_core::player::Command`；通用组件库 `crates/iris/src/ui/kit/` 零 `impl WindowShell`、不引用根窗口 `IrisWindow` 或直接持有 `AppModel`，`EntityInputHandler for WindowShell` 胶水归属 `ui/focus.rs`）；
5. `scripts/check-project.py` 禁止 `crates/iris-base/src/rt/mod.rs` 以外的全仓生产代码直接调用 `std::thread::spawn`、`std::thread::Builder` 或 `std::thread::scope`，所有 OS 线程必须通过 `iris_base::rt::{spawn_thread, spawn_thread_named}` 按 `ThreadRole` 登记，并按 `AGENTS.md` §2 在本文第 6 节同步记录；
6. `devtools` 控制管道与开发侧载门禁（`iris`、`iris-app`、`iris-core`；开发侧载不再是编译特性，`check-project.py::check_devtools_gates` 拒绝 `iris-plugin-host` 重新定义 `devtools` 特性，见 DECISIONS 4.18）与 `iris-plugin-host` 的 `test-support` 测试辅助特性均未被默认特性或普通发布版绕过；
7. `crates/*/src` 顶层模块环单向棘轮（默认零环，例外须登记至 `KNOWN_MODULE_CYCLE_EDGES`）、`crates/iris/src/ui/` 二级子模块环单向棘轮（`KNOWN_UI_CYCLE_EDGES`，只减不增）、锁中毒守卫、工作区 crate 登记与 `rust-version` 同步、图标双向登记与零未引用校验、`third_party/gpui_renderer_d3d11` 与根 `Cargo.toml` 锁定 `gpui` 版本同步守卫、官方嵌入插件确定性源码摘要隔离与示例插件清单一致性（早期静态行数上限已按 `AGENTS.md` §1.4 退役，门禁聚焦架构红线而非行数洁癖）；
8. Guest 插件不能依赖宿主基础库，所以复制的宿主策略由 `check-project.py` 比对防漂移：`iris-plugin-webdav/src/media.rs` 的视频 / 图片 / 音频扩展名必须与 `iris-core::library` 完全一致，字幕扩展名必须是宿主可加载集合的子集；`iris-plugin-sdk/src/json.rs` 与 `iris-base/src/bounded_json.rs` 的重复键 / 嵌套深度 / 有限数值 / 字节上限校验逐行一致（仅错误类型名不同），两边 `JSON_DEPTH_LIMIT` 必须相等；`iris-base/src/text.rs` 的 `is_bidi_format` 与 `iris-api/src/manifest.rs` 的 `is_bidi_control` 必须匹配完全一致的 14 个 Unicode 双向格式码位且禁止在其余生产模块中重复定义。

### 核心模块职责

- `crates/iris-mpv/src/{lib,event,render,sys}.rs`：纯手写 C 声明（`sys` 与 `Mpv::raw` 均为 `pub(crate)`，零常规依赖）与薄安全封装，不包含任何平台恢复或业务状态机。短属性名通过栈缓冲避免热路径堆分配。`Mpv::loadfile_with_options` 使用结构化节点传递单文件选项，不拼接 mpv 命令字符串；渲染层仅暴露 OpenGL 与 D3D11 共用的 `RenderHandle`。
- `crates/iris-mpv/build.rs`：优先使用 `MPV_LIB_DIR`。Windows x64 MSVC 开发构建回退到工作区 `target/deps/mpv/mpv.lib`；macOS 按目标架构查找对应 Homebrew 目录。始终动态链接。
- `crates/iris-api/src/`（根模块公共类型 vs `v2/` 协议子模块边界）：常规依赖仅 `serde`，零宿主 I/O 与零中文 UI 文案，保持无环子模块组织（根共享模块汇聚至 `v2/`）。
  - **根模块（`lib.rs`、`workbench_view/{schema,validate,geometry}.rs` 及 `{i18n, integer, manifest, overlay, preset, source, svg, version, workbench, workbench_view}.rs`）**：承载不绑定单版线协议帧外壳的共享声明式值类型与纯校验函数，供宿主侧（`iris`、`iris-plugin-host`）与 Guest SDK 直接经 `iris_api::*` 复用，包括 `PROTOCOL_VERSION = 2`、接口版本控制与 SemVer 兼容规则（`PLUGIN_API_VERSION = "0.0.9"`、`ApiVersion`、`ApiCompatibility`、`check_api_compatibility`）、共享静态安全 SVG 子集校验器（`svg.rs`：`MAX_SVG_BYTES`、`validate_safe_svg`、`validate_safe_svg_str`，由 `iris-plugin-host`、`validate-manifest` 与工作台包加载器单一复用）、包内本地化契约（`i18n.rs`：`PluginLocalesSpec`、`LocaleCatalog`、BCP-47 与 CLDR 字形感知匹配 `resolve_locale_tag` 及严格非递归有界格式化 `format_message_strict`/`format_message_with_fallback`）、声明式自定义工作台视图与规范校验（`workbench_view.rs` + `workbench_view/{schema,validate,geometry}.rs`：`WorkbenchSpec`、`WorkbenchWindowSpec`、`AuxiliaryWindowSpec`、`WorkbenchViewDoc`、`ViewNode`、`RangeShape`/`ArcSpec` 弧形拖动数学、`GridMetrics` 虚拟化网格计算、`DecorClock`、`DecorNode` 纯非交互矢量图元、`validate_workbench_view`、`DerivedWorkbenchScope` 与 `WorkbenchDiagnostic`）、十进制/数值编码整数句柄（`integer.rs`：`Id`、`WireU64`，重导出于 `v2::*`）、命令与数据源声明规格（`CommandSpec`、`SourceProviderSpec` 含可选 `short_name` 与 `display_short_name()`、`is_bidi_control` 14 码位单一真源、`has_forbidden_encoded_path_chars`、`is_valid_id`、`is_safe_asset_path`、`is_reserved_official_id`、`validate_package_path` 及共享包配额常量 `PACKAGE_LIMIT`/`EXPANDED_LIMIT`/`WASM_LIMIT`/`ENTRY_LIMIT`）、媒体与远端资源值类型（`source.rs`：`RemoteResource` 重导出于 `v2::stream::RemoteResource`、`MediaKind`、`SourceEntryKind`、`SourceErrorKind`、`SourceManageAction`、`StreamVariant`）、视口矢量叠层节点（`OverlayNode` 含 `Polyline`/`Circle` 与样式字段、`TextAlign`）、单插件工作区预设规格（`preset.rs`：`PresetSpec`、`PresetLayoutSpec` 含正交 `PresetWindowFrame`/`PresetDockStyle`（`Standard`/`Floating`）与 `fit_window_to_video: Option<bool>`、`PresetPlaybackSpec`、`PresetThemeSpec`、`validate_preset_spec`，全量 `deny_unknown_fields`、每插件至多 1 个、结构上禁用跨插件启停或跨插件主题引用）以及参数化工作台组件树与 Theme/Shell v2 规格（`Widget` 含 `Row`/`Column`/`Card`/`Badge`/`Image` 及 7 类控件的声明式条件显隐 `visible_when: Option<FieldCondition>`、带可选远端 `thumbnail`/`secondary_action` 的 `ListItem`、连续拖拽 `Slider` 与 `PixelGrid`、`PluginModal` 含 `width`/`max_height`/`hide_footer`、`secondary_actions: Vec<ModalAction>` 与页脚 `status: Option<ModalStatus>`、`SidebarPanel`、`SidebarSection` 含 `collapsible`/`collapsed`、`SidebarTab::{Browse, Playlist}`、`UiThemeSpec`（`deny_unknown_fields`，含 `accent_text`、`danger`、`corner_radius_md`/`sm` 与仅含 3 项外观覆盖 `hide_dividers`/`floating_dock_max_width`/`dock_margin` 的 `shell: Option<UiShellSpec>`）、`validate_theme_spec`、`ThemeMode`、`ViewTimer`（`250..=300_000 ms`）、`Color`、`is_valid_hex_color`）。
  - **`v2/` 协议子模块（`src/v2/{mod, manifest, wire, source, stream, task, task_result, enhance, crypto}.rs`）**：收敛 `ABI_VERSION = 2` 的宿主↔Guest 版本化线协议契约与配额常量（`MESSAGE_LIMIT`、`CHUNK_LIMIT`、`JSON_DEPTH_LIMIT`、`COMMAND_LIMIT`、`ErrorCode`），包括包清单与权限/网络规则（`Manifest` 含 `api_version: Option<String>`、`preset: Option<PresetSpec>`、`workbench: Option<WorkbenchSpec>`、`locales: Option<PluginLocalesSpec>`、`subtitle_transfer: Option<SubtitleTransferSpec>`、`component_slots: Vec<ComponentSlotSpec>`、`auto_rules: Vec<AutoRuleSpec>`、opt-in `subscribe_events` 与 `settings_command_id`，禁止顶层 `Manifest.chrome` / `presets`；`Capability` 新增 `ReadChapters` 与强制与原始网络互斥的 `SubtitleTranslate`；`NetworkDeclaration`、`HostRule`）、双向控制消息（`HostEvent` 含 `Init { protocol, abi, api_version, ... }`、带可选 `action: Option<String>` 的 `ModalSubmit`、opt-in `MediaClosed`/`MediaEnded`/`Seeked`/`WorkspaceChanged`/`QueueChanged`、`SourceEntryAction`、单元事件 `PresetActivated`/`PresetDeactivated` 及定向单播 `WorkbenchRegionRequest`/`SubtitleTranslateRequest`/`SubtitleTransferCompleted`；`HostCommand` 含完整类型化播放/音视频/队列/源控制、结构化 `SourceError { request_id, message, kind, focus_field }`、`SetStatuses`、`ShowOsd`、`FocusSidebar`、`CopyToClipboard`、`Log`、`SetTheme { theme }`、`SetPreset { preset }`、`ActivatePreset { active }`、`SetWorkbenchRegion`、`PublishSourceSummaries`、`ExecuteScopedSubtitleTransfer` 与 `SubmitTranslatedSubtitle`，`Generation`）、目录分页与富播放快照（`SourcePage` 含 `breadcrumbs`、`SourceEntry` 含 `badge`/`description`/`watched_ratio`/`actions`/`playable_folder`、轻量不透明 `SourceEntrySummary`、`PlaybackSnapshot`、`ResolvedMedia` 含 `start_position_secs`/`chapters`/`heat`/`skip`）、三模流契约（`DirectHttp` / `RandomAccess` / `VirtualHls`）、异步任务请求与结果载荷（`Task` 含 `StateList` 等）、媒体增强（含 `EnhancementResource::Blob` 内联字幕、`SubtitleTransferSpec`/`SubtitleTransferMode`、轨道、LUT、章节、标注）及密码学原语规格。
- `crates/iris-plugin-sdk/src/{lib,client,json,ops,preset,window,ui,source,workbench_view,testing,guest}.rs` 与 `crates/iris-plugin-sdk/examples/validate-manifest.rs`（含 `validate-manifest/{decode,package_fs,hints}.rs`）：Wasm Guest 侧公开 SDK（Rust 包版本 `0.0.9`，宿主零反向依赖，线协议遵循 `PLUGIN_API_VERSION = "0.0.9"`），提供 `export_typed_plugin!` 导出宏、`client::{Host, WasmHost, ScopedBlob, Init, crypto}`（含 `Init.api_version` 与密码学便捷封装）、与 `iris-base` 逐行同步的有界 JSON 校验（`json.rs`）、有界在途异步任务路由与类型化任务辅助（`ops.rs` `PendingOps` 及 HTTP/WS/TCP/Auth/Artifact/Hash/StateList 构造器）、单插件预设构建与激活辅助（`preset.rs` `PresetBuilder::new(name)`/`PresetLayoutBuilder`（`window_frame`/`dock_style`/`fit_window_to_video`）/`PresetPlaybackBuilder`/`set_preset`/`activate_preset`/`deactivate_preset`）、4 窗口上限与 `Generation` 重置表（`window.rs` `WindowMap` / `WindowLease`）、声明式 UI 与控制命令构建器（`ui.rs` `ModalBuilder`（含 `*_when`、`secondary_action`、`status`）/`SidebarBuilder`/`SectionBuilder`/`StatusBadgeBuilder`（产出 `SetStatuses`）/`ToolbarButtonBuilder`/`OverlayBuilder` 及 `ui::playback`）、工作台装饰区与受限字幕翻译构建器（`workbench_view.rs` `DecorRegionBuilder`/`set_workbench_region`/`clear_workbench_region`/`ScopedSubtitleTransferBuilder`/`execute_scoped_subtitle_transfer`/`submit_translated_subtitle`）、带 40 KiB / 128 条分页预算的数据源与流构建器（`source.rs` `PageBuilder`/`SourceEntryBuilder`/`StreamBuilder`/`source_error`/`publish_source_summaries`）、非 wasm32 原生单测替身（`testing.rs` `MockHost`），以及供 `scripts/iris-plugin.py check|pack` 调用的与宿主共享同一 `iris-api` 校验规则的结构化规范校验器 `crates/iris-plugin-sdk/examples/validate-manifest.rs`。
- `crates/iris-base/src/{rt/,net/,bounded_json.rs,bounded_json/exact_check.rs,fs_util.rs,semver.rs,text.rs}`：`rt` 收纳统一的取消令牌 `CancelToken`（无锁原子轮询快路径 + 嵌套子令牌与跨对象 `link` + TCP `shutdown(Both)` / `mio::Waker` / `Condvar` 唤醒回调）、单调截止时间 `Deadline` 与受管 OS 线程注册表（`ThreadRole`、`budget`、`spawn_thread` / `spawn_thread_named`）；`net` 收纳跟随系统代理与 DNS 的有界 HTTP 客户端、共用本地回环 HTTP 监听/Range 响应与零网络解析 `fuzz_net` 入口；`text.rs` 提供宿主侧统一的 14 码位 Unicode Bidi 与控制字符校验原语（`is_bidi_format` / `has_control_or_bidi` / `has_disallowed_multiline_char`）；并承载无业务依赖的共用原语（严格有界 JSON `decode_exact`/`decode`、原子文件写与文件锁、严格 `SemVer`）。
- `crates/iris-core/src/player/`：
  - `machine.rs` + `machine/reduce.rs` + `model.rs` + `backend.rs` + `inspect.rs`：不依赖 `libmpv` 即可独立单测的纯状态机 `PlayerMachine`、穷尽生命周期变体 `MediaSourceState::{Idle, Opening, Loaded, Failed}`（收拢 `entry_id`、`OpeningTransport` / `LoadedTransport` / `FailedTransport`、`in_flight_adds`、`deferred_local_subs`、`dirty`、`reattach_on_load`、`FailedEnhancements` 与 `eof_paused`，令非法标志位组合不可表达）、双字幕（`secondary-sid` / `secondary-sub-visibility`）、`sub-pos`、可读文本字幕轨判定（`Track.{external_path, is_text_codec, is_readable_text_subtitle()}`，明确排除 PGS/VobSub/DVD/DVB/XSUB 位图字幕）与有界实时 `sub-text` 观测（`MAX_SUB_TEXT_BYTES = 4 KiB`、`SessionEvent::SubTextChanged`、`PlaybackState.current_sub_text`，副字幕对应 `secondary-sub-text` 与 `secondary_sub_text`）、容器标签 `PlaybackState.tags`（歌名、歌手、专辑、内嵌歌词）、`audio-delay`、软音量增益 `volume_boost`（`volume-max` 100/150）与 `audio_pitch_correction` 状态控制、声明式副作用 `MpvOp` 与批次属性合并纯函数 `coalesce_updates`。
  - `time_parse.rs`：无状态跳转时间解析器 `parse_jump_timestamp`（支持秒/`MM:SS`/`H:MM:SS`、`P%` 百分比与相对 `+`/`-` 偏移并严格拦截 NaN/溢出/越界）。
  - `subtitle_repair.rs`：本地旧式 SSA/ASS 缺少 `[Script Info]` 段时的修复暂存 `SubtitleRepairStaging`；只在会话临时目录放置带段头的副本交给 mpv，源字幕文件不变。
  - `recovery.rs`：跨平台视频轨恢复状态机 `VideoRecoveryHandle`（由 `EventPump` 驱动异步 `vid` 查询，供渲染层在设备重建后恢复活跃视频轨）。
  - `relay.rs` + `scoped.rs` + `enhance.rs`：会话级 HTTP(S) 密封回环中继（按 `RelayWorkerBudget` 限流）、`ScopedStream` / `MonitorLutFilter` 窄接口挂载及插件增强生命周期。
- `crates/iris-core/src/{safe_mode,ownership}.rs`：
  - `safe_mode.rs`：安全模式启动模式判定（`LaunchMode`、`SafeModeReason::{CliFlag, ShiftKey, CrashLoopPrompt}`、`resolve_launch_mode`）与零 PII 崩溃循环防护存储 `StartupHealthStore`（`<config_dir>/startup-health.json`，`STARTUP_CRASH_LOOP_THRESHOLD = 2`，原子写入与损坏文件 Fail-Closed 保护）。
  - `ownership.rs`：每会话播放状态所有权与自动化冲突仲裁（`SessionOwnership`、`ControlledStateKey`、`AutomationOwner`、`StateChangeSource`、`AutomationOutcome`），确保用户任何主动修改（含设置同值）立即获得当前媒体手动接管权，竞争规则显式呈报冲突而非静默后写覆盖，卸载插件仅释放仍归该插件拥有的键。
- `crates/iris-core/src/{media_uri,catalog,store,vault}.rs`：
  - `media_uri.rs`：三元正交寻址 `MediaUri`（`Local` | `HttpUrl` | `Plugin`，统一经严格 `MediaUri::parse` 解析 `iris-plugin://`）。
  - `catalog.rs`：跨本地、插件源与收藏统一的 `CatalogItem` 排序/过滤纯函数、侧栏模式 `SidebarMode`（`Browse` / `Playlist`，序列化为 `"browse"` / `"playlist"`），以及与当前浏览文件夹彻底解耦的独立播放队列 `PlayQueue`（支持 `QueueOrder::{Sequential, RepeatAll, Shuffle}` 确定性洗牌排列、插队、重排与单步推进）。
  - `store.rs`：以稳定媒体身份保存收藏、续播和最近记录（严格校验必需列，按媒体身份保留有界的 TSV 尾部扩展列）。写入时取得文件锁，重读磁盘、合并修改字段并原子替换；读盘损坏或写入失败保留原件与待保存变更。
  - `vault.rs`：系统安全凭据库 `CredentialVault`（macOS Keychain / Windows Credential Manager，单条上限 2048B，失败显式报错）。插件凭据严格按安装身份 `plugin-v2.<installation_id>` 隔离，Windows 下采用 `app.iris.vault.v2:` 小写十六进制编码目标名以消除大小写不敏感碰撞并保护作用域/键名边界。`credential_index.json` 只保存作用域与键名，测试可用 `in_memory()`。
- `crates/iris-plugin-host/src/`：显式 `PluginHost` 与 `WindowSession` 根部窄门面（`lib.rs` 顶层实现模块全部私有并开启 `#![deny(unreachable_pub, unnameable_types, private_interfaces, private_bounds)]` 由编译器守卫公开面；零全局单例，零 `Session` 依赖，支持同进程多宿主并行测试）、**安全模式零运行时保障**（`PluginHost::open_safe_mode` + `installation/safe_mode.rs`：零 `Hub`/`RuntimeEngine`/`IoPool`/`PluginCoordinator`/Wasm 线程，仅提供只读 `SafeModeInventory`、Fail-Closed 损坏保护、安全卸载与原生照片标注 `begin_host_annotation`）、**静态发现与按需懒激活/待机回收**（`hub/` + `diagnostics.rs`：启动零 Wasm 编译/实例化、多窗激活合并、不可由插件配置的 `STANDBY_TTL = 30s` 依赖归零回收并保留已编译 `Module` 缓存且永不中断活跃流/增强附件、结构化 `RuntimeState`/`RuntimeReason`/`RuntimeDependency` 与原子 `PluginLifecycleTelemetry` / `PluginLifecycleSnapshot`）、**版本级故障隔离与 `PendingFirstUse` 提交边界**（`installation/faults.rs` `FaultStore` 2 次可归因初始化失败持久化挂起 + 1 次更新候选失败丢弃暂存状态并合规回滚至 `PreviousGoodRecord`、`installation/summaries.rs` `SourceSummaryStore` 不透明源条目摘要持久化）、**内容寻址包资源与工作台预校验**（`package.rs` + `package/{assets,bundle}.rs`：`AssetStore` 按 `(installation_id, content_digest)` 严格隔离包资产、`ValidatedWorkbenchBundle`、`ArchiveCheckReport` 与离线校验入口 `check_archive_path`/`check_archive_bytes`/`check_archive_path_with_options`/`check_archive_bytes_with_options`，并直接复用 `iris-api` 的安全 SVG / 主题 / 预设 / 网络 / 路径校验单一事实来源）、**宿主中介受限字幕翻译防火墙**（`subtitle_transfer.rs`：`SubtitleTransferRegistry`/`SubtitleTransferGrant`/`BeginSubtitleTranslationParams`，强制与原始网络互斥、`LocalOnly` 与 `HostMediated` 分流、宿主内存 `{{subtitle}}` 替换、单次禁重定向公网 IP 固定 HTTPS 投递、全绑定复核与零明文日志）、有界 Wasmtime Pulley64 字节码运行时（严格 `bounded_json::decode_exact` 解码、`Init.api_version` 与安装/审核/加载/自动更新阶段 `check_api_compatibility(PLUGIN_API_VERSION)` 校验、opt-in `subscribe_events` 过滤、`ReadChapters` 窄章节过滤、`user_initiated` 剪贴板与 `ActivatePreset { active }` 门禁、`WindowSession::submit_modal(..., action)` 通用模态框次级动作派发、`Notice::SourceError` 结构化源错误、`WindowSession::clear_all_overlays` 与大面积不透明遮罩检测）、安装/能力授权（含 `UiTheme` 主题激活鉴权与 3 态覆盖槽位 `OverrideSlot<T>::{Manifest, Runtime, Cleared}`、单元事件 `PresetActivated`/`PresetDeactivated`、`SetStatuses` 多徽标槽位、递归深度 ≤ 4 的 512 控件树校验含 `visible_when` / `secondary_actions` / `status`）、发现目录（不限仓库 owner，收口在 `registry.json` 审核，默认拉取 `iris-plugins/.github/main/registry.json` 并严格校验 `api_version`）、网络（私网精确源 CookieJar + 公网受限 RFC 6265 子域 Cookie、`OriginStore` 64 槽位）、三模流（`DirectHttp` / `RandomAccess` / `VirtualHls`）、1 MiB / 512 键 / 48 KiB 状态存储与 `StateList`（按 `(window, generation.context)` 隔离，切集不中止）、轻量私有文件产物与哈希（`FileExecutor`）、媒体增强（含内联 `EnhancementResource::Blob` 字幕）、受 `NetHttp` + `UiSidebar|UiModal` 门禁的组件缩略图拉取（`ui/overlay_rt.rs`）、每插件 64 条单路径脱敏日志环与带 `report_name` 的实时 `Ledger` 配额快照（`diagnostics.rs` + `ui/diagnostics.rs`），以及本地开发目录侧载/热重载（`installation/dev.rs` + `hub/dev_ops.rs`，权限扩张自动升级为 `Review`；正式版入口由 `iris-app` 的 `AppModel::plugin_developer_mode_enabled` 按设置 `plugin_developer_mode` 放行，debug / `devtools` 构建始终放行）；`hub/plugin_state.rs` 将每个插件的故障隔离、待机回收、运行时槽位与窗口租约收敛为强类型状态枚举（`FaultState` / `StandbyState` / `RuntimeSlot` / `PluginWindows`）；`iris-plugin-sdk` 和两个官方插件 crate（独立版本，目标 `api_version: "0.1.3"`）使用同一套公开 Guest 入口。
- `crates/iris-app/src/{catalog,model,playback,plugins,workbench}/`：无头应用编排层——`playback/`（`PlaybackController` + 无 OS 线程纯状态机 `playback/slideshow.rs` `SlideshowState`）单一拥有 `Session`、`PlaybackClaimState` / `EofAdvanceGuard`、`SessionOwnership`（每会话手动接管与自动化冲突仲裁，含防止自动化倍速覆写持久化基线）、可读文本字幕轨列表与 `current_sub_text`（隐私模式脱敏）、`load_generation`、`PendingSubtitles`、加载态、统计缓存、延后 OSD 播报标志、NowPlaying 节流快照、一次性窄 `VideoAttachSlot` 令牌与幂等两阶段停机协调器 `WindowShutdownCoordinator`；`catalog/`（`CatalogController`）单一拥有本地与远程目录条目、筛选/排序/搜索状态、单调递增异步请求代数栅栏、跨源 `PlayQueue`（含 `QueueOrder`、重排与插队）、`LocationStore` 书签以及 `Store` 周期落盘意图/完成回执与退出同步刷盘状态机；`plugins/`（`PluginController` + `plugins/{queries,reconcile,diagnostics,presets,custom_workbench,catalog_visits}.rs`）单一拥有 `PluginHost`、`WindowSession`、严格窗口本地隔离的自定义工作台状态（`ActiveCustomWorkbench` 统一收口 `WorkbenchDialState`、`WorkbenchBarDragState` 与 `WorkbenchButtonState`，不参与 `WorkbenchSyncSnapshot` 与 `persist_shutdown_baseline`）、多标签/多页目录访问管理 `CatalogVisitManager`（由 `AppModel.catalog_visits` 持有，实现 `(provider_installation_id, source_id, entry_id)` 严隔离、失效游标有界重查 `MAX_STALE_REQUERY_PAGES = 2`、单飞 `play_entry` 与历史无副作用防重放、接入 `GridMetrics` 列数重排焦点保持）、作用域化懒激活意图队列（`ScopedPendingIntent`，按摘要/代次/权限复核并至多交付一次）、不透明源条目摘要、字幕翻译授权与修订同步、插件预设聚合与能力鉴权（`UiTheme`/`MediaSource`）、模态框提交与通用 `Notice::SourceError` 结构化源错误恢复、远程目录浏览与流解析请求表、全字段去重 `StateChanged` 与 opt-in `WorkspaceChanged`/`QueueChanged`/`MediaClosed`/`MediaEnded`/`Seeked`/`SourceEntryAction`/`PresetActivated`/`PresetDeactivated` 派发、加固的 `ResetAppearance`（清空全部静/动态叠层并自动禁用大面积不透明遮罩循环插件）、插件播放列表与清晰度元数据、安装审核/Origin 授权状态、媒体增强/时间轴叠层、插件诊断快照/报告转发与共享 LRU 远程缩略图缓存（兼管数据源与 `Widget::{ListItem, Image}` 缩略图）；`workbench/`（`WorkbenchController` + 启动期 `StartupWorkbench` + `workbench/{presets,settings_ops,backup}.rs`）单一拥有 `Settings`（含 `active_preset`、`ResetAppearance` 与独立正交的 `WindowFrame × DockStyle`（`Standard`/`Floating`））、`PresetManager` / `PresetRuntime`（稀疏覆盖与干净基线写回隔离，含跨窗活跃流预设保护 `try_switch_preset_guarded`）与 `Keymap`；`model/`（`AppModel<S>`，内部子控制器字段全部为 `pub(crate)` 禁止外部越界直改）统一收敛跨领域命令、安全模式启动编排（`LaunchMode`：安全模式下关闭插件自动更新器与插件外观并保留原生照片标注与 Fail-Closed 禁用/卸载）、内置/插件/自定义三类预设生命周期编排（`model/presets_ops.rs`）、权威壳层配置真源 `EffectiveShellConfig`（结构完全由用户 `WindowFrame × DockStyle × FitWindowToVideoPreference` 决定，插件主题仅贡献 `UiShellSpec` 3 项外观覆盖）、侧栏「播放列表 / 浏览」两页（`SidebarMode`；页面数据由 `sidebar_pages.rs` `PlaylistPage` 纯函数组装，来源短名直接读取 `SourceProviderSpec::display_short_name()`）、`set_theme_id` 未授权错误反馈与受 `#[cfg(any(debug_assertions, feature = "devtools"))]` 保护的窄诊断快照（`DebugUiSnapshot`）及开发插件热重载入口（`model/debug.rs`）。全 crate 对外仅输出纯领域变化摘要与最小平台副作用描述（不接收窗口可见性、不感知 GPUI 重绘策略）。
- `crates/iris-core/src/photo/{mod,containers,heif,exif,icc,version}.rs`：魔数优先单遍照片头解析（JPEG/PNG/WebP/HEIF/TIFF 尺寸、方向、EXIF 摘要与内嵌 ICC 原色匹配，BMP 尺寸及像素格式）。
- `crates/iris-core/src/{write_guard.rs,keymap/,preset.rs,preset/,settings/{mod,types,parse}.rs,backup.rs,bookmarks.rs,logging/,input.rs,geometry.rs,library.rs}`：统一原子 Fail-Closed 写保护原语 `write_guard.rs`（`WriteGuard` / `WriteBlock::{None, LoadError, RestoreConflict}`，供键位、预设、书签、安全模式、队列与标注共用）、四方案键位目录与结构化 `ConflictTarget`（含 `cycle_preset` 与 `preset:*` 直达热键，保留 `reset_appearance`）、稀疏覆盖型工作区预设模型（`preset.rs` + `preset/runtime.rs`：`WorkspacePreset` 含内置双语 `localized_name`/`localized_description`、`PresetOrigin::{Builtin, Custom, Plugin}`、`PresetManager` 严格 Fail-Closed 持久化、`PresetRuntime` 基线保护与 `u64` 位图脏追踪）、拆分为读写/解析与类型常量的持久化 `Settings`（`settings/{mod,types,parse}.rs`，单一现行 schema + Fail-Closed 保护，含 `active_preset`、`WindowFrame` / `DockStyle`（`Standard` / `Floating`）、`DEFAULT_WINDOW_SIZE`、`directory_open` 默认 `false`、字幕位置、截图格式/目录、软音量增益、变速变调校正）、四段式便携备份 `backup.rs`（`settings_conf` / `keymap_json` / `presets` / `bookmarks`）、常驻位置书签、单一集中脱敏日志与结构化事件流（`iris.log` + `events.jsonl`）、支持缩放后视频与照片一致拖拽平移的指针手势策略（`input.rs`）、几何变换与慢速共享盘优化扫描（并重新导出 `iris_base::{bounded_json, fs_util, semver, text}`）。
- `crates/iris-updater/src/{lib,manifest,signature,apply,windows_swap}.rs` + `src/bin/iris-updater.rs`：客户端自动更新引擎——基于编译期内嵌 Ed25519 公钥（`update-signing.pub`）校验 `latest.json.sig` 清单签名（支持 GitHub Releases CDN 与 REST API 双通道验签回退；无有效签名仅提醒不自动下载安装）、流式 `SHA-256` 校验下载、安全解压暂存与跨平台原地无感替换（Windows 端使用独立零第三方 DLL 原生 Rust 替换助手 `iris-updater.exe`，交接时复制至更新缓存目录脱离运行并由下次启动自动回收，不调用 PowerShell）。
- `crates/iris/src/video/{mod,mac,windows}.rs` 的 `VideoSurfaceBackend` 由 macOS 的 `MacVideoSurface` 和 Windows 的 `WinVideoSurface` 共同实现。窗口层通过 `VideoSurface` 挂接媒体，每次布局由 `set_frame` 同时传递逻辑矩形和显示比例。`sync_display` 刷新显示器相关资源，`set_photos` 提交原生照片。
- `crates/iris/src/main.rs` + `theme/{mod,contrast}.rs` + `assets.rs` + `ui/`：主入口 `main.rs` 解析 `--safe-mode`、离线包校验 `--check-plugin-archive [--allow-official] <path>` 与 `--check-plugin-runtime`（并在加载任何插件前完成 Shift/崩溃循环/单实例冲突判定）；GPUI `Global` `ThemeTokens` 引擎（内置 6 套配色由单测守卫 WCAG AA；插件主题零审美篡改、保留 `#00000000` 透明边框与半透明表面，仅守 `window_bg |= 0xFF`）与全局 `ThemeFonts`（私有化静态字体常量，编译期杜绝绕过）、图标覆盖与版本化内容寻址插件资产注册表（`assets.rs`：内置 `icons/{name}.svg`、严格核对代次的 `theme-icons/{ver}/{name}.svg` 最多 128 枚主题 SVG 覆写，以及 `ScopedAssetLease` 按 `(scope_token, digest_hex, normalized_path)` 寻址的 `plugin-assets/` 作用域资产表，卸载/重载/关窗释放租约后旧 URI 绝不回退或串读其他插件或新版本的同名文件）、通用控件库（`ui/kit/`）、按领域归集的中文文案表（`ui/strings/`），以及围绕持有无头 `iris_app::AppModel` 的 `WindowShell` 窗口壳、5 层输入优先级栈（`ShortcutRecorder > TextInput > Modal/Overlay Esc > Workspace/Viewport Keymap > Fullscreen Esc`）、全键盘导航与可拖拽虚拟滚动条控制器（`ui/nav.rs`，严格服从中文 IME `marked_range` 守卫）；`ui/workbench_view/{mod,canvas,auxiliary}.rs` + `ui/workbench_view/layout/{mod,flow,grid,modals}.rs` 提供基于 GPUI 0.3.0 原生 AccessKit 的声明式自定义工作台渲染器（完整支持 13 类 `ViewNode`、`DecorNode` 装饰区、`DecorClock` 旋转、`WorkbenchUiState`、`AuxiliaryWorkbenchWindow`、`SubtitleTransferPromptState` 及由单一 `TrustedModalStack` 统一驱动渲染层序、`Esc` 退出与 `Enter` 确认且全部使用固定内置 `"graphite"` 令牌渲染的宿主可信模态框 `render_trusted_workbench_modals`，覆盖工作台授权、跨窗活跃流预设确认、单次字幕翻译传输授权与自动化规则冲突仲裁）；`ui/window_manager.rs` + `ui/window_manager/{placement,lifecycle,sync}.rs` 负责多窗路由、布局定位与跨窗状态同步。
- `ui/chrome/{geometry,mod,pointer,shell}.rs` 把 `EffectiveShellConfig` 和当前的全屏、媒体、侧栏状态解析为 `ShellPresentation`（内部 `TitlebarState::{Docked, OverlayHover, Hidden}`）。`ui/titlebar/{mod,app_menu,controls,chrome}.rs` 只构建一套顶栏，首页、标准窗口和停靠侧栏使用 `Docked`，单独播放媒体的无边框窗口和 Windows 全屏播放时使用 `OverlayHover`，macOS 全屏使用 `Hidden`。Windows 窗口化时使用原生标题栏命中测试，全屏时 GPUI 跳过该测试，最小化、退出全屏和关闭通过客户区按钮处理。窗口按钮、工作区、边框切换、设置和侧栏入口一起显隐。菜单打开时保留锚点。macOS 沿用原生三色灯和置顶灯，Windows 保留应用菜单、系统缩放边与连续的 `Pin / Min / Max / Close` 窗控。
- `ui/workbench_ctrl.rs` 统一处理当前窗口与其他窗口收到的布局变更。切入无边框或收起停靠侧栏时，普通视频窗口按目标尺寸重新计算侧栏宽度和顶栏高度，一次性贴合画面。预设指定尺寸优先，抽屉不参与宽度计算，手动持续贴合由用户单独选择。渲染、鼠标热区与几何计算共用侧栏布局规则。`ui/sidebar/{mod,files/{mod,banner,rows},playlist,sources,queue}.rs` 负责停靠侧栏和抽屉。
- `ui/controls/{mod,dock/{mod,rows},fields,timeline}.rs` 与 `ui/popover/{mod,actions,menus,more/{mod,sections}}.rs` 负责媒体控制栏和窄窗溢出。控制栏样式（标准 / 悬浮）独立于窗口模式，音视频和照片共用收藏、详情、插件、更多及全屏入口。`UiStatus` 按宽度显示 2 至 6 项并提供可点击的 `+N`，`UiToolbar` 最多显示 2、4、8 或 12 项，其余归入 `PluginOverflow`。
- 每个播放器通过 `ui/settings_window.rs` 打开一个可独立移动和缩放的设置窗口。重复打开聚焦现有窗口，播放器关闭时同步关闭。设置窗口弱引用所属播放器，共享 `WindowShell`，不创建播放会话。设置和播放器各自处理焦点与 Esc，设置变更涉及的置顶、布局和预设尺寸仍由播放器应用。
- UI 包含 7 标签设置中心（`ui/settings/{general,appearance,playback,tracks,shortcuts,plugins/{mod,installed,detail,permissions},about}.rs` 含独立的「窗口」与「控制栏」开关、`settings_command_id` 快捷按钮与插件诊断抽屉 `ui/settings/plugin_diagnostics.rs`）、插件控件树与矢量叠层渲染（`ui/plugin_ui/{mod,svg_cache,overlay,widgets/{mod,layout}}.rs` 与 `ui/plugin_runtime/{mod,overlay}.rs`：零特定插件硬编码，通用解析 7 类控件 `visible_when` 条件显隐、`PluginModal.secondary_actions` 次级提交与 `PluginModal.status` 页脚状态行、递归渲染 `Row`/`Column`/`Card`/`Badge`/`Image`、可折叠分区、可调尺寸弹窗、`OverlayNode::{Polyline, Circle}`、`CueContent::Text.{opacity, bg}` 与 `250ms` `ViewTimer`；`HostConsent` 固定内置 `"graphite"` 隔离渲染）及单根视图 `IrisWindow` 构建的零副作用渲染树——每帧经 `LayoutProbes::reset_frame_anchors()` 清零陈旧锚点坐标，1–4Hz 播放进度与插件批处理更新经 `views.rs` 的纯布尔谓词过滤掉隐藏态无效帧后再经 `notify_ui` 通知根视图重绘。
- `crates/iris/src/instance.rs`：Windows 单实例与跨平台安全模式单实例冲突守卫，见第 9 节。macOS 由系统把打开请求发给已运行进程，经 GPUI `on_open_urls` 进来，只接受 `file://`；安全模式冷启动若检测到已有常规实例运行则拒绝转发/并发写盘并提示退出旧实例。
- `crates/iris/src/platform/{mod.rs,macos/{mod,imageio,drop_target}.rs,windows/{mod,dialogs,appearance,drop_target,subclass,smtc,wic,window_ops,synth,pipe,photo,photo_transfer}.rs}`：按 OS 拆分的原生系统桥接——GPUI 0.3.0 平台初始化 `platform::application()`（`gpui_platform_macos` / `gpui_platform_windows`）、安全模式平台入口（冷启动 Shift 键检测 `is_safe_mode_shift_held`、2 次启动崩溃循环原生弹窗 `prompt_safe_mode_choice`、单实例冲突提示 `show_safe_mode_instance_conflict` 与正常重启 `relaunch_normal`）、全屏光标显隐、Windows 媒体宿主窗口 `WinVideoHost`、macOS 原生 `set_native_titlebar_visibility` / `set_traffic_light_position` / `set_window_appearance` 适配，以及配合 `WindowOptions.app_owns_titlebar_drag = true` 的最小 `-[NSWindow performWindowDragWithEvent:]` 拖动封装（已删除 0.2.2 伪造 `NSLeftMouseUp` 绕过；不直接调用 `window.start_window_move()` 以规避 `gpui_platform_macos-0.3.0` 持非重入 `parking_lot::Mutex` 触发 `windowDidMove:` 死锁且缺少事件类型/窗口守卫的上游缺陷；Windows 保留最小 Win32 窗口拖动、最大化切换、DWM 深浅色与 `WM_SETICON` 适配）、窗口置顶、播放期显示防休眠 `SleepPreventer`、媒体键与系统播放中心桥接 `MediaKeyBridge`（macOS `MediaPlayer.framework` / Windows WinRT `SystemMediaTransportControls`，Iris 自身 Windows FFI 统一使用 `windows 0.61` 绑定）、默认截图目录与照片内存缩略图解码 `decode_thumbnail`。触控板走 GPUI 0.3.0 的 `PinchEvent`。Windows 触摸屏的 `GID_ZOOM` 通过同一窗口过程转换为 `PinchEvent`，经每窗有界队列送回 UI，复用相同的焦点、视口和浮层判断。Windows 主窗口的 OLE 拖放目标由 `windows/drop_target.rs` 接管：GPUI 0.3.0 只在拖入时解析 `CF_HDROP` 磁盘路径，而浏览器图片/链接拖拽把 URL 放在 `UniformResourceLocatorW`、`text/uri-list`、`text/x-moz-url` 或 `CF_UNICODETEXT` 文本中（Chromium 的 `CF_HDROP` 是拖入时仍为空的延迟虚拟下载），因此该目标优先读取并校验 `http(s)` URL 走既有网络媒体打开链路，真实文件携带逻辑客户区坐标交回 GPUI 的 `FileDropEvent`，由播放列表行、面板标签和画面分别处理，网址悬停经 `UrlDropEvent` 驱动拖放遮罩；macOS 由 `macos/drop_target.rs` 在 `GPUIWindow`/`GPUIPanel` 的拖放 selector 上补充 `public.url` 支持：非文件 URL 拖入时校验 `http(s)` 并走同一 `ExternalDropEvent` 链路，本地文件拖拽原样转发给 GPUI 原生实现。
- `crates/iris/src/debug.rs`：调试控制管道（`IRIS_CONTROL`），见第 8 节。

### 控件与窗口状态

业务值由模型持有。`WindowShell` 通过 `OverlayState` 协调菜单和对话框，通过 `TextInputHub` 管理输入焦点与草稿。行悬停和复制反馈随 GPUI 元素的生命周期结束。[界面控件开发规范](UI-CONTROLS.md)说明事件归属、稳定 ID、焦点归还和隔离预览。

### 一次设置修改从哪里生效

1. `WorkbenchController.settings` 是本窗当前值，`PresetRuntime` 保存个人基线、预设覆盖和 `settings.conf` 的写入状态。发起窗先算出新值，再把本次赋值应用到当前值和个人基线。音量和静音成组更新，插件只修改指定 ID。只有实际修改的字段脱离预设。重试保存、关窗和备份导出都从个人基线出发。
2. `WindowManager::sync_workbench` 在下一笔编辑前将已接受的 `WorkbenchSyncSnapshot` 交给所有在用的同配置窗口。接收方保留本窗的实际音量、速度、侧栏开合、置顶和几何状态，逐次处理隐私切换，不回写或转发快照。原生窗口与插件通知可延后，回调读取当前值。创建副窗时继承最新偏好，不继承发起窗的预设前来源。普通关窗同步最后的保存结果和写保护。整体退出时只由最近活跃的窗口写入共享偏好与允许记忆的窗口几何。
   同一预设内，其他窗口的编辑保留本窗最初由预设设置的字段和用户随后改过的字段。其他窗口切换预设时，本窗解除旧预设对窗口尺寸的控制。仍显示的临时尺寸只用于排除退出时的误存，手动调整后的尺寸可正常记忆。
3. 普通保存遇到 I/O 失败时，本次修改仍生效。设置页显示重试入口，后续修改和退出也会重试。读盘或解析失败，或导入后无法还原原件时，按 Fail-Closed 保护受影响的文件（保留磁盘原件、阻断写回）。编辑成功与写盘成功分别判断。
4. 备份导入在配置目录持有 `.iris-profile-restore.lock`，写入首个文件前先保存私有撤销记录 `.iris-profile-restore`。记录按设置、快捷键、书签、预设四个固定位置绑定目标，保存原始字节或原先缺失的状态，以及待写内容的摘要。导入逐项校验实际内容，删除记录才算提交。只有提交后才应用新的内存状态。普通保存、退出与书签保存也受同一把锁和未完成记录约束。
5. 导入时退出进程后，启动代码在读取配置、应用快捷键、加载插件和处理系统最近记录之前先尝试恢复。已经还原的文件可重复核对。目标改变、内容与原件及导入结果都不符，或记录损坏时，保留现场并停止启动。不要把记录作为缓存清理。记录仅用于本机恢复，含原始配置，不应上传到诊断报告。
6. 这里保证的是进程中断后的恢复流程。摘要用于发现意外损坏。未参与锁定的外部程序仍可能在最后一次比对与系统替换之间修改文件。未承诺断电时的跨文件原子性，也未承诺还原原始 ACL。

### 用户数据与插件接口

- 设置、快捷键、书签和预设各自选择备份范围。导出时拒绝把读取受阻的选中项写成空值。恢复先检查整包长度、结构和重复键，再校验所选内容。未选中某一项时不触碰它的目标文件。快捷键页只接受独立的快捷键 JSON。
- `presets.json` 使用稳定的侧栏值 `files` 和 `queue`。插件接口使用 `browse` 和 `playlist`，由应用在边界转换。每种格式各有唯一拼写。预设列表里有无效条目时，独立有效的条目仍可读取，整份文件禁止覆盖。
- [Keymap](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/mod.rs) 依据键位来源和媒体范围计算每个键的实际用途。不可用的插件命令和预设不占键，已保存的绑定不随之删除。[工作台](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/workbench/shortcuts.rs) 将候选修改及全部影响交给设置页，在写入前重算。目标键已被换走时拒绝提交，影响清单改变时要求重新确认。按键派发、投屏控制和入口提示使用当前有效绑定，焦点、模态层和媒体能力仍由窗口复核。
- [预设切换](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/presets_ops.rs) 用同一个预设转换计算停用项。提示绑定原始请求、目标内容、安装身份和各窗受影响的播放来源。确认只能消费当前提示一次。目标已替换则取消，新增或替换的播放来源需再确认，已消失的来源不扩大授权。其他窗口收到停用通知后，要再核对当前禁用状态、安装、播放会话和条目。即使重新打开相同地址，也不会把较早的停用通知用在新播放上。插件请求只允许操作自身有权使用的预设，不能代用户同意中断播放。
- [工作台导航](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/catalog_visits/navigation.rs) 在页面转移前检查工作台、挂载、来源、安装与可见路径。当前页和前进、后退栈共同决定哪些访问仍被引用。GPUI 记录绘制、滚动和焦点，回到原页时依据访问与条目恢复。文档提交按会话、提交号和修订核对回执，关闭确认还绑定当前草稿，较早的成功回执不能关闭较新的草稿。
- 原生照片切换至 mpv 属于同一次打开操作。只接受当前加载代次的结果，保留旋转、翻转和历史记录限制。远程媒体先按 URL 路径判定类型；路径没有明确媒体扩展名时（例如图床以 `/png` 结尾的无扩展名直链接口），后台用有界 Range 读取响应首部，按图片魔数识别并进入照片查看流程，不能把这类直链误判为视频。缺失的标题在展示时本地化，占位文字不写入历史。

### 可选账号、私有插件与遥测

- [WindowManager](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager/online.rs) 跨窗口持有一个 [Account](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/account/mod.rs) 和一个 [Telemetry](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/telemetry.rs)。凭据与网络工作由 GPUI 后台执行器调度，等候浏览器时让出执行器。私有包下载沿用已有的 `PluginUpdater` 线程。退出、撤销和策略变化由 `CancelToken` 中断。未新增系统线程。
- 发行时固定 `IRIS_SERVICE_ORIGIN`，只接受规范 HTTPS 来源，禁止网络重定向。没有配置时不启用服务。打开账号页才读取系统凭据库。登录用[系统浏览器和临时回环端口](https://www.rfc-editor.org/rfc/rfc8252#section-7.3)，绑定一次性状态、PKCE S256、身份提供商和发起时的会话。仅账号服务持有 OAuth 客户端密钥。Go 服务端在独立私有仓库维护。桌面端按服务来源保存 Iris 会话及短期 GitHub 用户令牌，插件不能访问该凭据作用域。
- [私有插件发现](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/github/private.rs) 限用户本人或所属组织的私有仓库，仓库需同时授权给 GitHub App 和当前用户。凭据仅发送到固定 GitHub API，资产跳转限制到下载域名并移除请求头。公开下载的持久化来源只适用于公开仓库，私有包不进入公共更新检查。GitHub 用户令牌按提供商给出的有效期限制列表、安装及凭据恢复，过期后保留 Iris 登录和绑定关系。
- 遥测使用 `iris_core::logging` 已脱敏的结构化事件，再按白名单提取错误种类及受限的 libmpv 或 HTTP 错误码。关闭时只等待策略变化，已完成当日统计后等待下一个 UTC 日或首条新诊断。首次启动和诊断汇总保留一分钟等待，失败后遵守十五分钟重试间隔。单独的随机安装标识和上次成功日期保存在 `telemetry.json`。自动摘要和用户主动提交的有序报告使用独立接口。账号、插件身份、原始日志和媒体信息均不进入请求。配置读取受阻、保存待重试、隐私模式和安全模式会暂停遥测，关闭开关立即丢弃待发送内容。重新开启时按日志事件序号排除开启前的记录。新窗口在实际创建时继承当前策略，设置备份恢复保留本机遥测选择。

### 本地目录的片头片尾

`iris-core::store` 在配置目录的 `folder-skips.json` 中按所在目录保存秒数（`deny_unknown_fields` 严格单一 schema）。每次编辑在专用文件锁内重读，只合并一个目录，拒绝覆盖同一目录的过时值。清除两个秒数后即移除该路径条目。这些本机路径不进入便携备份。

`iris-app::playback` 只把规则绑定到当前加载代次的本地视频。片头只处理一次，已有更靠后的续播位置优先。自然播放跨过片尾起点时请求跳到结尾，下一步交给真实的后端结束事件和既有播完策略。手动定位、单曲循环、A-B 循环、隐私模式、直播和未确认可用的时长都限制自动跳转。两个切点之间不足一秒时整条规则不生效。设置页编辑只影响当前目录，其他窗口收到通知后重读各自的规则。

### 隐私切换与图片资源

- 隐私模式的两个切换方向都要让旧预览失效。本地开关、备份导入和接收其他窗口的设置共用同一清理入口。隐私模式仍可以为当前媒体生成新预览。清除历史只在最近记录成功清空后通知其他窗口丢弃旧的待写记录和本窗预览，保留书签和播放进度。
- 视频工作线程负责解码和有界队列。取任务和交付结果在同一把锁内核对请求代次，解码在锁外。换片只使悬停请求失效，保留目录封面工作。隐私切换或清空历史使两类请求都失效，并允许同一地址立即重新请求。过期的成功、失败和延迟批次都不能改变新请求的结果。
- `VideoPreviewUiState`、`ThumbCache` 和 `InlineSvgCache` 均构建在共享的泛型 LRU 图像缓存 `BoundedImageCache<K, V>`（`ui/state.rs`）之上，分别持有视频预览、照片缩略图和插件 SVG（GPUI 0.3.0 `SvgRenderer::render_parsed` 已原生输出 BGRA，宿主不再手工交换 RGBA→BGRA 通道）。`IrisWindow` 经 `LiveImageSet` 按图像 ID 对上次和本次使用的缓存取差集，在渲染时直接调用 `Window::drop_image`（GPUI 0.3.0 `WindowImageAtlasCache` 已原生延迟驱逐至前后端帧均不再引用为止）。同一图像还用于最近预览、封面或相片列表时继续保留。插件重载后，迟到的旧回调不能移除同键的新请求。缓存项数、图集纹理和进程物理内存是三种不同的测量。

### 进度条样式

- 外观设置提供传统和高能两种样式。传统样式显示播放和缓冲轨道。高能样式只绘制一条可拖动的曲线，主题色表示已看区间，圆点沿曲线轮廓指示当前播放位置。

- 开启续播后，本体按可持久化的实际播放项累计观看足迹。每项分成 1024 个等时段，播放时仅累计在内存中，跳转、拖动、缓冲和暂停不填补间隔。随进度保存到 records.tsv 的 watched= 十六进制列，后续扩展列原样保留。损坏时停止写入。重置进度同时清除足迹。隐私模式不记录。
- 高能点按强度选出最多十个彼此分离的局部峰值，再按时间排序。快捷键 Ctrl+Alt+J 跳至下一个峰，Ctrl+Alt+H 启停片段连播，Ctrl+Alt+N 将最近的峰值时间链接插入当前媒体笔记。Mac 使用 Control 和 Option。可在快捷键设置中修改。本地分析保留实际测得的 RMS 峰值时间。显示曲线的 256 个采样点不参与定位。重新分析得到有效静音结果时清除同一音轨的旧高光。
- 本地悬停沿用解码预览。网络视频只在实际经过高能点时采样，最多缓存 12 张 240×136 以内的缩略图。换片、清缓存及隐私切换会丢弃图片。不会把视频帧发给插件或写入磁盘。

- 曲线固定为 256 个等间隔采样点。优先显示平台原生 heat，其次由本体将分时弹幕数与 ln(1 + 点赞数) 求和，平滑后按峰值归一化。缺少观众数据时，本地文件扫描所选音轨，网络点播仅按实际播放位置记录音轨 RMS。直播和未知时长沿用原有指示器。高能模式下无数据时显示平坦曲线，音视频与直播始终预留同样的高度，不随数据到达改变布局。
- 响度由 `iris-core` 的 `LoudnessScan` 采用两级单实例隔离引擎计算（零全局 `av_log` 依赖）：
  - **纯 Rust 直读快路径**（零 `libmpv` 启动、零临时文件、零重采样、跳过 100% 视频负载）：支持 `WAV/RF64`、`AIFF/AIFC`、原生 `FLAC`（RFC 9639 完整帧解码 + `SEEKTABLE`/CRC-8 同步）、`MP3`（`nanomp3-core` + ID3/Xing TOC 稀疏探测），以及 `MKV/WebM`（`SeekHead -> Tracks + Cues`）和 `MP4/M4A/MOV`（`moov -> stbl`）内的 PCM/FLAC/MP3 音轨。2 小时 MP3/FLAC 与 2 GiB 视频均可在数毫秒内完成，磁盘读取仅 ~0.2–3 MiB。
  - **`libmpv` 兜底路径**（覆盖 AAC、Opus、Vorbis、AC-3、DTS、ALAC 或无索引容器等）：短小音频（`<= 32 MiB` 且 `<= 15 min`，或 `< 60 s`）单次 4–8 kHz 单声道低码率 PCM 解码；长音频与大视频在单个持久 headless `libmpv` 实例上以 `ao=null` + `pause=yes` + `hr-seek=no` 沿时间轴单调前向关键帧稀疏探测（32–96 探针，每次收到 `Seek` 和随后的 `PlaybackRestart` 后从 `af-metadata/loud` 读取 `astats` RMS，批次间保持暂停，零临时文件写入）；不可 seek 的中小型容器（`<= 256 MiB`）回退线性解码。
- `ui/timeline_curve.rs` 在换片稳定 150 ms 后于 GPUI 后台执行器启动计算（多批 `libmpv` 稀疏探测间插入短暂节拍让出磁盘与 CPU），每个窗口同时最多一个，换片、换音轨、停止、关闭开关、隐藏进度条和关窗都会取消。不计算网络卷、直播、外挂音轨、超过 4 GiB 的文件和超过 4 小时的媒体。
- 渲染侧对插件 heat 曲线按内容与时长记忆化缓存，并将生效曲线预光栅化为固定宽度 `1024 × phys_h` 的两张直通 BGRA `RenderImage`（已播/未播），仅在曲线、主题色或 DPI 变化时重建；每帧由 GPUI GPU 纹理着色器（Windows D3D11 / macOS Metal）直接合成，窗口缩放、播放、悬停和拖动时零重建且通过 `LiveImageSet` 接入 `PresentedImages` 随帧回收 GPU 图集纹理。
- 结果只存内存，每个窗口最多 64 条，按路径、大小、修改时间和音轨区分。隐私切换和清除历史会同时清空。

### 播放器加载、切换与挂载状态机

`PlayerMachine` 在入口丢弃带有过期 `playlist_entry_id` 的事件。打开本地照片时，`FILE_LOADED` 可以早于首帧解码。此时同步查询轨道、尺寸和信息面板统计会让界面等候 mpv。状态机等到当前条目的第一次 `PLAYBACK_RESTART` 才交付 `SessionEvent::Loaded`，并忽略此前的输出重配通知。同尺寸切换也会各自就绪，后续重配照常生效。视频、音频和远程媒体沿用 `FILE_LOADED`。

主/副字幕是否画进画面分别由 `sub_visibility_op` 与 `secondary_sub_visibility_op` 决定。`subs_visible` / `secondary_subs_visible` 保存用户的槽位显示选择，`withhold_subtitles` 表示宿主正在画面外显示字幕文字并同时抑制双槽画面渲染；后者期间忽略 mpv 回报的主/副字幕可见性，避免把宿主的临时隐藏当成用户关闭字幕。外挂副字幕经 `sub-add <path> auto` 挂载并在 `PendingExternalSubtitle` 按路径解析槽位，`track-list` 解析仅以 `main-selection == 0` 识别主槽选中态。

```mermaid
stateDiagram-v2
    [*] --> Idle

    Idle --> Opening: begin_load(entry_id, OpeningTransport)<br/>若 eof_paused 则自动解除 pause
    Opening --> Opening: 快速切歌 begin_load(new_id)<br/>取消旧 Relay / 停止异源 ScopedStream<br/>旧 entry_id 事件全部被栅栏丢弃
    Loaded --> Opening: 切换媒体 begin_load(new_id)<br/>回收活跃 LUT 并重置单文件后端状态
    Failed --> Opening: 重试或 GPU 重建恢复<br/>恢复 FailedEnhancements 快照并装填 reattach_on_load

    state Opening {
        [*] --> AwaitHooks
        AwaitHooks --> DemuxerOpen: on_load（HLS 临时开启 access-references=yes）
        DemuxerOpen --> AwaitLoaded: on_preloaded（立即恢复严格 file-local-options 默认值）
    }

    Opening --> Loaded: SessionEvent::Loaded (entry_id 匹配)<br/>promote_opening_to_loaded：<br/>DirectRemote 派发 pending_subs；<br/>PluginScoped 恢复挂载策略并发送带回执轨道挂载 -> in_flight_adds；<br/>重挂 reattach_on_load
    Opening --> Failed: SessionEvent::Error / 空闲溢出<br/>取消 DirectRemote 中继，保留可恢复源描述
    Opening --> Idle: stop() / 已取消 ScopedStream 失败

    state Loaded {
        [*] --> TracksSettling
        TracksSettling --> Ready: 无在途挂载 或 最后一个 CommandReply 到达<br/>自动冲刷 deferred_local_subs 并恢复受限挂载策略
        Ready --> TracksSettling: attach_plugin_track 发送新回执<br/>期间本地 LoadSubtitle 同步校验 UTF-8 后排入 deferred_local_subs
    }

    Loaded --> Loaded: Ended(true) 置 eof_paused=true；<br/>TogglePlayback(EOF) 推进 scoped seek 并回零续播
    Loaded --> Failed: SessionEvent::Error<br/>捕获 LUT/轨道/时间轴弱引用至 FailedEnhancements
    Loaded --> Idle: stop()<br/>保留 eof_paused 供下次打开自动续播
    Failed --> Idle: stop() / release_scoped()
```

### 工作台、来源列表与按需音频分析

来源行键标识一次目录出现，稳定媒体 URI 用于解析、历史和临时队列。来源的重复位置另由播放列表修订和位置确定。`iris-app` 的 [playback_group](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/catalog_visits/playback_group.rs) 使用原有浏览请求及资源账本收集有限快照，`plugins/dispatch.rs` 在实际加载确认后交给当前播放会话。原生侧栏与工作台消费同一个 `PlaylistView`。流切换沿用单个 `ScopedStart`，一次确定位置和暂停状态。

[同步文本](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui/timed_text.rs)使用已有增强任务和覆盖层时钟。整轨按媒体生存，定位改变查询时间。滚动、跟随及译文显示按渲染窗口保存。[分析视图](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/media.rs) 汇总当前可见需求，由 `iris-app` 再检查工作台声明和隐私状态。[播放器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/player/audio.rs) 在现有事件泵进入常规队列前合并最新一次分析，不创建线程，不向 Wasm 转发样本。详见[播放工作台](PLUGIN_PLAYBACK.md)。

### 音频卡片与歌词

`iris-core::lyrics` 把 LRC、SRT/VTT 和纯文本解析成 `Lyrics::{Timed, Plain}`，单文件上限 1 MiB，不限句数。LRC 的同一句可对应多个时间戳，复制前检查整首展开后的歌词正文总量，超过 1 MiB 时放弃全文解析。`ui/audio_card.rs` 负责卡片布局、滚动跟随和点句跳转，只布局可见的句子。

- 歌词没有单独的选择状态：选中主字幕轨时读取该轨的文件、`memory://` 内容或宿主自己的本机中继地址（`127.0.0.1`，不跟随跳转），未选中时用内嵌歌词。同名 LRC 由 mpv 自动加载为字幕轨，插件歌词走现有字幕通道。
- 字幕的显示开关、延迟和字号同样作用于歌词。只读取 LRC、SRT 和 VTT 的全文，其他格式和其他网络地址仍按 mpv 的单行文字显示。
- 能读全文的副字幕轨作为译文，显示在时间最近的一句下面。读不了全文时（如 ASS），把 mpv 给出的副字幕当前句（`secondary_sub_text`）显示在正在唱的一句下面。
- 打开下一首时保留上一首的版面，读到标签后一次更新，不先显示文件名。
- 封面和歌词按 `committed_generation` 归属当前媒体，准备下一首时不会清空。

### 主/副字幕槽位与拖放分区

- **单一槽位模型**：`iris_core::player::SubtitleSlot::{Primary, Secondary}` 贯穿命令、状态机与 UI。主槽对应 mpv `sid` / `sub-visibility`（画面底部），副槽对应 `secondary-sid` / `secondary-sub-visibility`（画面顶部）；两槽互斥。把已在另一槽的轨道选到本槽时两槽互换，若换走后另一槽为空就清掉它（`secondary-sid no` / `sid no`）。
- **外挂字幕进槽**：`Command::LoadSubtitle { path, slot }` 进入 `deferred_local_subs`，插件异步挂轨完成后按各文件最后请求的顺序提交。主槽用 `sub-add <path> select`，副槽和已被新选择取代的文件用 `sub-add <path> auto`。已提交的路径保存在 `PlayerMachine::pending_external_subtitles` 中，每个槽位最多保留一个选中请求。重复请求复用已提交或已有的轨道，单个提交失败仅撤销对应路径。菜单选轨、关闭或轮换字幕会撤销对应槽位的待选请求，文件仍可在轨道列表中选择。`inspect::refresh_tracks` 按 `Track.external && Track.external_path` 匹配 mpv 轨道 id，应用当前选择并清理已被取代的记录。
- **全局开关与单槽操作**：`ToggleSubtitles` 同时开关主副两槽；`SetSubVisibility` 和 `SelectSubtitle(None)` 只控制主槽，`SelectSecondarySubtitle(None)` 只清副槽。`current_sub_text` 与插件接口维持只反映主字幕。副字幕位置是独立设置 `secondary_sub_pos`（默认 20%，`0` 顶、`100` 底、范围 `0–150`，对应 mpv `secondary-sub-pos`），与主字幕 `sub_pos` 互不影响；延迟与样式仍沿用主字幕设置，设置页与字幕弹层副字幕分区各提供步进（±5）与重置控件并持久化。
- **副字幕紧跟主字幕（#371）**：布尔设置 `secondary_sub_follow_primary`（默认关）开启后，副字幕不再使用 `secondary_sub_pos`，而是在有效位置 = `(sub_pos - secondary_sub_gap).clamp(0, 150)` 处紧贴主字幕上方，并随主字幕步进、重置、预设切换与设置快照一起移动；`secondary_sub_gap` 为百分点间距（默认 10，范围 `0–50`，步进 ±1，重置回 10），字号放大或主字幕换行时由用户调大（libass 实测一行中英文字幕约占画面高度 7–10%）。译文/原文的上下顺序由轨道分配到主/副槽决定，不另设方向开关。`AppModel::effective_secondary_sub_pos()` 是唯一有效位置来源：紧跟模式下忽略独立位置与顶栏避让，其他模式 = `secondary_sub_pos + 顶栏避让`；`session_settings()` 把有效位置写入 `secondary_sub_pos` 供 `apply_settings` / 预设 / 兄弟窗口同步使用。设置页字幕页新增「副字幕紧跟主字幕」分段开关，紧跟时把「副字幕垂直位置」行换成「副字幕间距」步进；字幕弹层副字幕分区同样在两种控件间切换。
- **全屏顶栏避让**：`AppModel::secondary_sub_titlebar_clearance` 是不持久化的百分点偏移（默认 0），只在独立位置模式下叠加。UI 以不含临时偏移的名义位置计算副字幕上边界与实际浮出顶栏的交叠：没有交叠即为 0，有交叠只取交叠高度，按视频高度换算并向上取整到 mpv 的整数百分点，上限 `MAX_SUB_POS`。判断不使用已叠加偏移的有效位置，避免收起又触发的抖动；`sync_secondary_subtitle_titlebar_clearance` 仅在值变化时下发无 OSD 的 `SetSecondarySubPos`（`IrisWindow::render`、`sync_viewport_effects`、`minimize_window` 调用）。持久化 `secondary_sub_pos`、主字幕 `sub-pos` 与底部 dock 的 `set_subtitle_inset` 均不改动；紧跟主字幕模式完全不参与顶栏避让。
- **应用层待补字幕**：`iris_app::playback::PendingSubtitle { path, slot }` 随 `load_generation` 传递，打开计划中的字幕默认进入主槽；字幕弹层与直接拖放可指定副槽。
- **字幕弹层两分区**：`ui/popover/tracks.rs` 依次渲染「主字幕」标题、关闭主字幕行、全部字幕轨（按主槽选中态打勾）、加载外挂字幕行，再渲染「副字幕」同样四行；两分区共用同一轨道列表，不再在单行尾部放「副」按钮。
- **字幕半区拖放**：平台的 `NativeDropEvent` 只承载 GPUI 文件拖放表达不了的两类反馈：浏览器 URL 拖入/投放（沿用既有打开流程），以及本地字幕文件拖动会话的窗口逻辑指针（`SubtitleHover(Option<Point<Pixels>>)`，顶左原点；`Some` 表示会话仍在窗口内，即使尚未命中半区）。Windows 的 OLE 目标用 `position(pt)`（`ScreenToClient` + `GetDpiForWindow`）上报指针，macOS 的拖放包装读取 `draggingLocation` 并换算为顶左坐标（尚未实机验证）。`ui/viewport.rs` 的 `DropSurface` 是悬停、绘制与投放的唯一几何来源：以 `#video` 探针为视频矩形，扣掉与浮出顶栏实际相交的顶部得到内容矩形，再在垂直中线处分成上、下两个等高半区——上半区投副槽，下半区投主槽。半区只由内容矩形决定，不接收主/副字幕位置、间距或 #371 参数。指针落在顶栏、视频外或布局探针尚未就绪时没有目标，也没有整窗回退。本地文件投放仍走 GPUI 的 `FileDropEvent` → `WindowShell::open_dropped_paths`：全部为字幕文件且目标（当前或正在加载）为视频/音频时，只有落点在内容区内才把第一个文件投到所在半区对应的槽，其余位置忽略；媒体或混合批次保持原有打开流程。
- **拖放反馈不覆盖界面外壳**：字幕半区反馈与普通媒体拖放反馈都渲染在 `#video` 的内容平面，先按同一内容矩形让出浮出顶栏，再排在浮动侧栏遮罩和底栏之前，外层顶栏始终绘制在其上。字幕拖动会话存在且目标为视频/音频时，在整个内容矩形上始终绘制遮罩与上下两个标签（上副下主）；只有指针所在半区使用橙色边框、淡橙底与橙色标签，跨中线实时切换，无活动目标时两个半区都保持默认灰暗样式。副字幕拖动会话存在时不进入通用 `has_active_drag` 分支，因此不会出现中央打开提示、整窗描边或整片视频着色。普通媒体与 URL 拖放的提示也只出现在视频内容矩形内，根层不再绘制拖放遮罩。

### libmpv 升级检查清单

`crates/iris-core/src/player/relay/tests.rs` 中的契约测试 `hls_hook_contract_pins_mpv_version_restores_reference_policy_and_keeps_segments_readable` 将当前经过验证的 `mpv-version` 锁定在 `0.40..=0.42`。升级 `libmpv` 版本前必须逐项核对以下内部行为，确认无误后再同步更新版本区间：

1. **`on_load` / `on_preloaded` HLS 引用策略捕获时序**：确认 `on_load` 设置 `file-local-options/access-references=yes` 并在 `on_preloaded` 立即重置为 `no`（同时清空 `demuxer` / `demuxer-lavf-format` / `demuxer-lavf-o`）后，已打开的 HLS demuxer 仍能继续拉取后续分片，且加载完成后的外挂 `.m3u8` 字幕无法跟随远端引用。
2. **`loadfile` 结构化 `MPV_FORMAT_NODE_MAP` 参数名**：确认当前 client API 版本下 `loadfile` 的参数键名（`url`、`flags`、`index`、`options`）未发生破坏性变更。
3. **`playlist_entry_id` 事件围栏与溢出恢复**：确认 `StartFile`、`EndFile` 携带的 `playlist_entry_id` 与 `playlist-playing-pos` / `playlist/{pos}/id` 属性一致。
4. **Windows D3D11 设备丢失恢复**：在 Windows 实机执行 `sim_device_reset`，确认 `VideoRecoveryHandle` 的异步 `vid` 查询与 `reselect_after_surface_rebuild` 仍能无缝恢复硬解视频画面。

## 2. macOS 视频合成（已验证）

```
NSWindow contentView
├── GPUI 视图（Metal，非不透明，每帧清成透明）  ← 标题栏、目录、工具栏、浮层、插件矢量叠层
└── IrisVideoLayer 视图（CAOpenGLLayer）          ← mpv render API（OpenGL）
```

代码在 `crates/iris/src/video/mac.rs`（实现 `VideoSurfaceBackend`）。

- 窗口采用 `WindowBackgroundAppearance::Transparent`（GPUI 0.3.0 的 Metal 渲染器在 `Opaque` 下会以 `alpha = 1.0` 清屏并设 `CAMetalLayer.opaque = YES`，改用 `Transparent` 后以 `alpha = 0.0` 清屏并以 `sRGB(0,0,0,0.0001)` 保留原生窗口阴影；不启用 `use_display_p3` 以免 sRGB UI 主题色在 P3 屏过饱和）。
- 视频视图用 `addSubview:positioned:NSWindowBelow relativeTo:gpui_view` 插在 GPUI 视图下面。视频帧不经过 GPUI，界面重绘也不影响视频。
- 视频视图的 frame 等于 GPUI 布局里量出来的视频区矩形（canvas 探针），并设置宽高自动伸缩以跟随实时缩放。字幕和 OSD 因此永远落在画面内。曾试过用 `video-margin-ratio-*` 定位视频，结果字幕跑到目录栏下面，已放弃。
- mpv 的 render 更新回调通过容量 1 的有界通道唤醒 `iris-video` 渲染线程，绘制循环包在 `autoreleasepool` 中避免 60fps 长期播放泄漏 Objective-C 临时对象；关闭时严格按“释放 render context → join 渲染线程 → 清空 ivar 并移除视图”顺序执行，消除关窗数据竞争。
- advanced control 模式下，渲染线程在窗口不可绘制时仍服务 mpv 更新。Windows 和 macOS 恢复显示时会重新绘制当前帧。
- 时间显示按秒变或进度条像素步进触发重绘（短视频上限 4 Hz，长视频降至 1 Hz，全屏隐藏工具栏与空状态为 0 Hz）。
- GPUI 0.3.0 的 `surface()` 仍只接受 `CVPixelBuffer`（且 `NativeView` 会接管命中测试与输入焦点且仅支持 macOS），所以继续保留原生下层视图方案。

**尚未人工验证**：拖动窗口边缘实时缩放时，视频层和界面会不会错位几帧。程序模拟不出真实拖动，需要人手动测。这和 Windows 的同步风险是同一类问题。

## 3. 色彩管线

### 原则

- 用 render API 时，交换链和图层归 Iris 管，不归 mpv 管。mpv 的 `target-colorspace-hint` 管不到 Iris 的图层，色彩空间要 Iris 自己设置。
- **图层标注的色彩空间必须和 mpv 的输出目标一致**。不一致或不标注，就会少转一次或多转一次。
- GPUI 的 Metal 图层本身有色彩管理（强调色 `#FF5B1F` 在 P3 屏上测得 (236,103,54)，转换正确）。

### macOS 现状

| 项目 | 状态 | 做法 |
|---|---|---|
| 视频层色彩空间 | 已完成 | `CAOpenGLLayer` 标注为 Display P3；mpv 设 `target-prim=display-p3`、`target-trc=srgb`。Core Animation 再转换到实际屏幕，和 GPUI 图层走同一条路（`video/mac.rs`，`setColorspace:` 和 `target-prim`/`target-trc` 两处）。|
| sRGB / BT.709 内容 | 已验证 | 与系统色彩转换的预期值相差不超过 3 个色阶；CPU 无变化。修复前图层未标注，系统把 mpv 输出当成屏幕原始值，sRGB 内容在 P3 屏上过饱和。|
| 照片内嵌 ICC | 已完成 | mpv 的 libmpv OpenGL 路径忽略内嵌 ICC。`crates/iris-core/src/photo/` 只读文件头，从 JPEG / PNG / WebP / HEIC / AVIF / TIFF 取出配置文件（HEIC 也认 nclx），由 `icc.rs` 按 D50 原色坐标和曲线匹配 sRGB、Display P3、Adobe RGB、BT.2020、ProPhoto；`player/` 的 `prepare` / `load` 把结果作为 `loadfile` 单文件选项（`vf` 里 mpv 自带的 `format` 滤镜带上 `primaries` / `gamma`，外加 `gamut-mapping-mode=clip`）传给 mpv，换文件时自动撤销。照片超出 P3 的颜色直接裁剪，和 ColorSync 一致（mpv 默认的压缩会让 Adobe RGB 纯绿偏青）；视频保留 mpv 默认的映射。识别不了的配置文件仍按 sRGB。|
| 换屏 | 无需额外处理（当前方案） | 显示器转换由 Core Animation 按窗口所在屏幕完成。如果以后改成把显示器 ICC 交给 mpv（`MPV_RENDER_PARAM_ICC_PROFILE = 6`，`sys.rs` 里尚未声明），就必须在窗口换屏时重新读取。|
| HDR / EDR | 未开始 | 需要换到支持 EDR 的图层（如 `CAMetalLayer`）和 mpv 的对应输出，属于后续版本。|

### 照片显示与标记

- 默认主视口由 mpv 绘制。`iris-core/src/photo/` 从文件头提取方向、颜色和尺寸。`hflip` / `vflip` 和 `format=rotate=…` 组合文件方向与用户操作。用户翻转恰好抵消源文件镜像时，先移除解码器遗留的显示矩阵，再恢复旋转和颜色参数。分块 HEIC 不能只靠 `video-rotate` 处理。
- 在 mpv 路径上，长边超过 8192 像素时，`scale` 先生成缩小的预览。缩放百分比和双击锚点按原图尺寸计算，详情面板标明预览已缩小。拍摄时间只取有效的 `DateTimeOriginal`。
- 单次翻页立即准备文件。上一张本地照片尚在准备或解码时，方向键每次都移动胶片条选中框，停下后只准备最后一个目标。mpv 默认等待 150 毫秒，原生路径等待 32 毫秒。后台准备前和提交前各核对一次加载代次。无法读取照片时，保留失败路径与可用的目录列表。旧画面可以留作参照，但不能代表失败条目就绪，不能给它评分或复制它的像素。下一次翻页从失败位置继续，整轮均失败时停止幻灯片。
- 本地照片等当前条目的首次 `PlaybackRestart` 再同步读取属性。首帧前又切换到本地照片时，只沿用已收到的 EOF 状态，避免同步查询 `eof-reached` 等待解码。幻灯片从每张照片就绪时计算停留时间，计时任务仍绑定启动时的目录或队列。加载时的选中框只表示浏览目标，评分和插件仍绑定实际播放的文件。切换结果确定前，旧图迟到的解码事件不能占用新一代的 `MediaOpened` 通知。
- 同目录的本地照片和视频共用 `Arc<LocalDirectory>`。准备任务重新核对解析后的父目录。刷新目录时发布新快照，已有加载代次和目录代次阻止迟到的刷新覆盖新列表。取消插件浏览仍推进代次，来源未变时保留本地行索引。
- `ui/photo_gallery.rs` 在主视口按行虚拟化。只有布局实际给出的可见区才会申请缩略图，测量首行不触发解码。图库与胶片条互斥，共用窗口的 `ThumbCache`，160 px 缩略图容量取 80 和当前一屏需求的较大值，同时解码最多 3 张。清空缓存后，之前已开始的任务在返回时释放名额，失效结果不入缓存。滚轮优先于同帧里先前按键留下的待定位请求。
- 胶片条和详情面板共用 `AppModel::can_access_photo_annotations`。隐私模式或不可共享的媒体身份会隐藏照片标记，并拒绝读取和写入。加载过程中不接受新标记。已经接收的本地照片评分、色标和淘汰标记绑定原文件 URI，普通翻页保留这次保存，切换隐私模式和关闭窗口会请求取消在途任务。

筛选和评分后自动前进属于当前窗口。详情面板或默认快捷键 `Shift-X` 切换淘汰标记，`X` 仍只清除评分。淘汰仅在本地标记中保存 `rejected: true`，缺省为未淘汰。插件的标记页结构保持不变。开启「隐藏已淘汰」后，淘汰标记与星级、色标共同决定哪些照片参与浏览和导出。当前照片被筛掉后仍可立即撤销或从原位置翻页。文件和原队列始终保留。

`iris-app/src/model/photo_edits.rs` 按 URI 和编辑字段分别管理历史。在文件锁内先比对旧值再写入，保留不相关字段。其他窗口或磁盘刷新已观察到的同字段修改会使旧步骤失效，即使值随后又改回来。未观察到中间变化时，字段值本身无法证明有没有人改过它。自动前进还要确认保存成功、原媒体和候选项仍匹配，不能把用户从后来的选择带走。

### 本地目录排序和复制

- `catalog/taken.rs` 在确认本地目录、排序字段和方向后创建可取消的拍摄时间任务。后台逐个读取有界文件头，检查文件版本，跳过慢速网络路径。只向界面交付排序后的位置，缺少时间的媒体保持自然顺序排在最后。过期任务不能重排新目录，队列保持原序。
- `ui/photo_transfer.rs` 只在媒体身份可共享且隐私模式关闭时接受复制。复制文件交给系统文件粘贴板，复制图片在后台按显示方向生成去除元数据的像素。提交前校验文件版本、活动任务和剪贴板版本。Windows 序列号为零时，只有成功打开剪贴板且枚举确认无任何格式才接受，发布时在持有剪贴板的情况下重新检查。单图导航取消上一张的剪贴板任务。原生照片截图沿用本地文件版本检查，比较视图和仅有内嵌预览的照片不可截图。
- `iris-core/src/photo/transfer.rs` 在打开目标目录选择器前冻结筛选结果和源文件版本。每个文件先写入目标目录的临时文件，提交前核对原件，再以禁止覆盖的方式发布。名称冲突时递增编号。翻页不改变已选批次，取消、关闭或进入隐私模式会停止后续复制，已完成的副本保留。

### 原生照片显示

受支持的本地静态照片默认使用原生显示管线；仅当格式、尺寸预算或显示器 ICC 不被原生解码器支持时自动回退至 mpv。并排比较复用同一原生显示管线：A 固定当前像素和方向，B 是活动媒体，承接翻页、标记和播放事件。进入比较前检查队列实际下一项是否同目录本地照片。两边共享缩放和平移，按各自朝向和裁剪矩形投影。

1. `ui/events.rs` 通过既有后台执行器准备文件，`ui/native_photo.rs` 在读取文件头前、解码前后核对文件版本。除长度和修改时间外，还核对文件标识和变更时间。旧请求排队时被取消，已进入系统解码器的调用可能跑完，提交前需再核对代次。UI 不同步读文件。
2. `MediaSourceState::NativePhoto` 持有当前媒体身份，不绑定 mpv 播放列表条目。旧条目的解码事件无法接管新图。原生模式拒绝 mpv 截图和监视器 LUT。
3. `platform/photo.rs` 在分配前预留解码预算，按实际行字节修正。单张最高 200 MiB，所有窗口共用 400 MiB。最后一个像素所有者释放后返还额度。这些数字约束解码表面和预留量，不包含系统解码器的工作区或 GPU 副本。`iris-app/src/catalog/photo_prefetch.rs` 另以 150 MiB 规划当前图及前后邻图，优先翻页方向。大图补充细节时先让邻图让出预算。隐私模式取消预取，清除邻图和参考图，保留的可见帧不能回填缓存。
4. 首次原生请求的长边上限为 1024 像素。后续请求按物理显示比例和源图尺寸决定，长边最多 8192 像素。主视口在 macOS 始终采样原图，ImageIO 处理文件方向，`CALayer` 保留 `CGImage` 的色彩空间。Windows 对受支持的单帧 JPEG、PNG、BMP 和 TIFF 使用 WIC。TIFF 的第一个目录必须是主图。带缩略图标记、SubIFD 或 DNG 版本标记的文件不能走这条路径。解码时复核单页、尺寸、像素格式和颜色配置，旋转和镜像使用文件方向。BMP 按文件签名和 DIB 头读取尺寸，负高度只表示扫描行顺序。两端原生路径都接受 40 字节 BITMAPINFOHEADER、未压缩 BI_RGB 的 1、4、8、16、24 位图。Windows 也直接读取这种头的 32 位像素，避免系统 BMP 解码器丢失透明度。第四字节全部为零时按不透明处理，否则先预乘再缩放。正高度的倒序扫描行由已有的 GPU 变换翻转。原始缓冲和 WIC 副本都计入原生内存预算。Windows 主视口的 JPEG、静态 PNG、上述未压缩 BMP 和单页 TIFF 共用同一尺寸预算。源长边超过 16384 像素时，长边最多 65535，按四通道展开最多 200 MiB。缩略图仍保留 16384 像素上限。扩展头、通道掩码、超预算的 BMP 及 macOS 的 32 位 BMP 仍由 mpv 显示，输出长边上限 8192 像素。Windows 对无内嵌 ICC 的 RGB 和 RGBA 静态 WebP 使用静态链接的 libwebp，复核实际尺寸和动画标志，在解码时直接缩放。不透明图直接输出 BGRA，带透明度的 RGBA 在目标尺寸上预乘并调整通道。压缩输入、按原始四通道估算的解码工作区和实际输出均计入预算，单块最多 200 MiB，跨窗口共享 400 MiB。带 ICC 或超限时交给 mpv。DirectComposition 在渲染线程组合方向和位置。显示器 ICC 不可确认或不受支持时回退到 mpv。切换显示器和静帧期间都要重新检查。
5. 打开文件夹时，先选出实际目标，再从读取文件头的同一文件句柄获取版本。缓存命中、解码前后和清晰度升级均复核版本，避免同名替换后复用旧表面的方向与像素。
6. macOS 将遮住未就绪媒体的纯色层放在媒体表面上，与照片图层一起交给 Core Animation 管理。就绪时移除遮罩，避免 GPUI 的 Metal 浮层停留在旧帧时仍遮住照片。同尺寸静态图可能已在上一轮图层事务内完成绘制。首次露出 mpv 静态照片时，在下一帧回调复核加载代次、显示路径和就绪状态，再通知渲染线程重新提交保留帧。每次打开只安排一次，视频和原生照片不触发。Windows 沿用 GPUI 视口背景。直接打开、原生照片切回 mpv、连续打开 mpv 静态图时，DComp 提交完成后 GPU 可能仍在绘制当前照片。按加载代次请求一次首帧确认。首帧已提交且布局不变时只等本次提交完成，避免重复绘制。渲染线程用 DXGI 事件等本次绘制结束，检查设备状态，经过 DwmFlush 后才确认交接并允许撤下遮罩。等待期间不持有请求锁，只有仍匹配的请求才能得到确认。常规视频帧不等待这个事件。
   本地打开静态 AVIF 时，若完整的文件类型盒以 avif 为主品牌、不含 avis 和 msf1 序列品牌，且 pitm 指定的主图关联了有效的 av1C 配置头与非零 ispe 尺寸，才通过本次 loadfile 的结构化选项关闭额外的流信息探测，避免首帧前重复处理 AV1 图像。远程输入、序列和元数据不完整的图片沿用 mpv 的默认探测。此选项不改变方向、颜色和缩放滤镜，也不写入播放器全局设置。
   Windows 上，mpv 绘制 8K 以上的静态图可能在解码就绪后仍耗时超过一秒。在长边限制到 8192 后仍超过 4194304 像素的图片，适窗时按 Windows 虚拟桌面面积等比缩放。面积预算下限为 1048576 像素，上限为 4194304 像素（BGRA 约 16 MiB），无法查询桌面尺寸时使用上限。小图与窄长图不额外缩小。放大时恢复长边 8192 的细节上限，回到适窗时重新按面积缩放，等 mpv 输出尺寸实际缩小再改变视图比例（重配通知可能仍携带旧尺寸），避免把旧的高分辨率纹理整帧缩放而阻塞下一张原生照片。平移和同一档内的缩放不重建滤镜。尺寸、旋转与 100% 的计算始终使用原图。动图候选不套用首帧面积限制。
7. 应用报告的选中项、已提交项和解码就绪项各自有明确含义。实际呈现要靠[实窗像素检查](TESTING.md#照片实测脚本)确认。原图超出预算或只得到缩小的预览时，100% 仍表示视图的几何比例。

### 本地动图

文件夹、单文件和多选队列的首项共享同一个 `Prepared`，保留打开时读取的文件版本。后台按 GIF 签名、PNG 的 `acTL` 和 WebP 的 `VP8X` 动画位检查候选，只有多帧才启用独立播放时钟。动图直接使用原生表面，播放期间不设置 mpv 循环选项。默认图片快捷键 Space 在轮播时停止轮播，单看动图时暂停或继续，普通静态图前进一张。原始尺寸使用独立的 1:1 按钮或 Alt+I（mpv 键位为 1）。

`ui/native_photo/animation` 只使用 GPUI 的后台执行器和窗口持有的可取消任务。解码器按顺序保留一块合成画布，最多提前解码一帧。局部帧独立处理混合与清除，APNG 的封面不计入循环。暂停保存这一帧剩余的显示时间。打开和预取按作用域和加载代次复核。清理历史或切换隐私模式会撤销这些任务并清空可复用缓存。正在显示的动图只从自身的内存快照继续播放，保留暂停状态，不重新打开文件，也不进入相邻照片缓存。成功换片、原生表面失效或窗口关闭时撤销该动图的解码和计时任务。Windows 按整段动画识别异步显示失败，避免新帧遮蔽上一帧的失败通知。动图切回 mpv 静态图片时先停止动画。在同一非隐私会话中，加载遮罩下的最后一帧保留到静态图加载完成或失败，避免提前露出空交换链。

压缩快照最多 32 MiB，最长边 4096 像素，每帧最多 8,388,608 像素，每轮最多 4096 帧。原生预算同时预留压缩数据、合成画布和转换工作区，已发布的表面按真实字节数单独计费。未能启动时继续尝试普通查看器。中途解码失败保留最后一帧并提示，不循环重试损坏数据。

### 本地 RAW 和 JPEG XL 预览

主视口、网格和胶片条使用同一个 `platform/preview` 解码入口。后台通过 `LocalPhoto` 打开已核验的本地文件，发布前复核文件版本。扩展名只选择解码入口。打开失败会交给通用坏图处理，避免把普通 TIFF 缩略图当作已打开的 RAW。预览不参与相邻图片预解码，也不在放大时反复尝试获取更高分辨率。

- RAW 限于能确认相机或格式标识、主传感器目录和数据范围的经典 TIFF 结构。DNG、CR2、NEF、ARW 的其余变体不保证可读。最多检查 16 个目录，每个目录最多 512 个字段。macOS 先尝试用 ImageIO 解码单条未压缩 16 位 Bayer DNG，文件上限 32 MiB，最多 8,388,608 像素，方向与传感器尺寸必须吻合。其余情况只能读取有明确偏移和长度的 JPEG，最多 16 MiB 和 12,582,912 像素。界面标注“内嵌预览”，保留传感器和实际显示像素两组尺寸。
- JPEG XL 用单线程 jxl-oxide 接收裸码流或完整容器内的连续图像分片，跳过压缩的辅助元数据，要求完整载入一张静图。支持普通颜色编码和非预乘透明通道，拒绝嵌入 ICC、动画及其他额外通道。文件最多 8 MiB，图像最多 8,388,608 像素，跟踪的解码网格上限 128 MiB，压缩数据和转换缓冲区另计。输出按行转换为已定向的 sRGB RGBA。
- 两种格式均受跨窗口照片预算约束。合成验收样本和重建方式在 [tests/fixtures/preview](../tests/fixtures/preview/README.md)，传感器、内嵌 JPEG 和普通 TIFF 缩略图的图案刻意不同。

## 4. Windows 原生视频层

`crates/iris/src/video/windows.rs`（实现 `VideoSurfaceBackend`）已实现 D3D11 + DirectComposition。独立渲染线程拥有 D3D immediate context 和 mpv render context；设备丢失恢复时的活跃视频轨追踪由 `iris_core::player::VideoRecoveryHandle` 维护；UI 只更新合并后的布局并唤醒线程，视频帧不经 CPU 或 GPUI。实机已验证 `d3d11va`、设备重置恢复、透明控件叠加、窗口／最大化／全屏、鼠标实时缩放及正常退出；不能由此保证所有 GPU 和系统版本。

### GPUI 0.3.0 在 Windows 上的事实（`gpui_platform_windows-0.3.0` + `gpui_renderer_d3d11-0.3.0`）

- 窗口仍带 `WS_EX_NOREDIRECTIONBITMAP`（`gpui_platform_windows-0.3.0/src/window.rs:522`），交换链用 `CreateSwapChainForComposition`（`DXGI_ALPHA_MODE_PREMULTIPLIED`）。
- 与早期 GPUI 0.2.2 相比的两处关键变更（历史迁移说明）：
  1. `gpui_renderer_d3d11-0.3.0/src/directx_renderer.rs:1085` 改为 `CreateTargetForHwnd(hwnd, false)`（占用了顶层 HWND 的 `topmost = false` 槽位，同一 HWND 上不能再创建第二个 `topmost = false` 目标）。
  2. `directx_renderer.rs:424-428` 在 `WindowBackgroundAppearance::Opaque` 下改为清成不透明白色 `[1.0; 4]`，仅 `Transparent` 等非不透明外观清成 `[0.0; 4]`。
- 设了环境变量 `GPUI_DISABLE_DIRECT_COMPOSITION`（`gpui_platform_windows-0.3.0/src/platform.rs:255`）时，GPUI 仍会改走不透明的普通交换链，下面的视频层透不出来。
- `WindowBackgroundAppearance::Transparent` 建窗时仍会调用 `SetWindowCompositionAttribute(ACCENT_ENABLE_TRANSPARENTGRADIENT, accent_flags = 2)`（Windows 11 系统强调色染色，Zed #65402）；Iris 在 `WinVideoHost::attach` 中经 `disable_window_composition_accent` 请求重置为 `ACCENT_DISABLED (state = 0)`，保持 GPUI 内部 `Transparent` 透明清屏 `[0.0; 4]` 同时消除 Win11 强调色底色。

### mpv render API 的 D3D11 事实（mpv 0.42，`/opt/homebrew/include/mpv/render_d3d11.h`）

- 后端是 `MPV_RENDER_API_TYPE_D3D11`，参数是 `MPV_RENDER_PARAM_D3D11_INIT_PARAMS`（21）和 `MPV_RENDER_PARAM_D3D11_FBO`（22）。**没有** BACKEND 之类选择 gpu-next 的参数。不需要 ANGLE。
- mpv 用设备的 immediate context 渲染，**不恢复**设备上下文状态。
- 用 `D3D11_CREATE_DEVICE_SINGLETHREADED` 创建的设备不支持 d3d11va 直接硬解（只能 copy-back）。

### 一个窗口内的两层 DirectComposition 目标

- `third_party/gpui_renderer_d3d11` 来自 crates.io 的 0.3.0，来源、摘要与修改记录见目录内的 `NOTICE`。上游渲染器占用了唯一的下层目标，且 Windows 的 `draw_surfaces` 没有绘制实现。Iris 通过 Cargo 的 `[patch.crates-io]` 让 GPUI 以 `CreateTargetForHwnd(hwnd, true)` 创建上层目标。该参数只控制窗口内部的图层顺序。更新 GPUI 时需复核创建和设备恢复两条路径。发布归档包含修改后的源码及 Apache 许可。
- `video/windows.rs` 为同一个 HWND 创建下层目标 `CreateTargetForHwnd(hwnd, false)`。黑底、mpv 交换链、原生照片与透明控件共用客户区，系统负责整窗动画、Z 序、圆角和虚拟桌面可见性。首页和播放页使用同一套窗口操作。视频仍由独立的 D3D11 设备和受管渲染线程处理。
- `platform::WinVideoHost` 在 UI 线程挂接主窗口的输入和尺寸消息。关闭时先停止渲染线程并释放媒体目标，再解除窗口过程。主窗口先收到 `WM_NCDESTROY` 时也会移除登记。
- 窗口离散变大或缩小时，在 `WM_WINDOWPOSCHANGING` 中等待 DWM 完成上一帧，避免裁剪边界恰好在合成中途改变。隐藏、纯平移、尺寸不变与实时拉伸均跳过等待。窗口过程在 GPUI 调整自己的交换链前处理 `WM_SIZE`。仅当上次布局中的完整居中视频覆盖整个客户区时，系统消息才能直接给出新的物理视口。侧栏、分栏、图片和裁切画面继续使用 GPUI 的测量。两处通知写入同一个 `Layout`，渲染线程消费最新值。
- GPUI 经 `VideoSurface::set_frame` 同时传入矩形、DPI 和适用于居中画面的显示尺寸。更换视频尺寸时，保留正在显示的交换链。仅当旧画面是已提交的同一比例、完整居中的视频且布局仍有效时，按新视口预缩放并裁去溢出的黑边。预缩放和换链各自只在核对最新布局、修改视觉树和异步提交时持有布局锁。新交换链首帧呈现后在渲染线程用 `IDXGIDevice2::EnqueueSetEvent` 等本设备完成绘制，再一次提交新画面、偏移和变换。若这时布局已过期，下次唤醒须重绘 mpv 保留的帧，即使尺寸已经变回原值。等待重绘时保留已绑定画面的显示尺寸，连续过期也能继续缩放。图片分栏裁剪范围与视口不匹配时等待成对的新布局，保留上一次合成，不将图片标记为解码失败。只有隐藏播放器视口时才移除画面。常规播放复用已有交换链。
- 原生 `WM_SIZING` 期间记录实时缩放状态，Fit-to-Video 和延迟 `SetWindowPos` 任务在 `WM_EXITSIZEMOVE` 后再重试，避免与系统拖动同时改写边框。异步边界任务执行时重新读取 `GetDpiForWindow`，而不是使用排队时的缩放因子，避免跨显示器 DPI 变化后按旧比例换算客户区。这两项适配只作用于 Windows 原生窗口调整路径。
- Iris 的 Win32/COM 绑定使用微软 `windows` / `windows-sys` 0.61，GPUI 渲染器依赖的 0.62 接口不跨 crate 传递。
- `crates/iris/app.manifest` 启用 Common Controls v6、PerMonitorV2 与 `longPathAware`；通过直连 `gpui_platform_windows`（禁用默认 `gpui/windows-manifest`）避免与 GPUI 内置 `gpui.rc` 产生 MSVC `CVT1100` 重复 `RT_MANIFEST` 冲突。

### 已验证边界与剩余风险

1. **同窗合成**。两台 D3D11 设备仍有独立提交队列。验收需要观察动画中每次合成的可见边缘，并分别验证播放和暂停。仅检查 HWND 的目标尺寸无法判断过渡帧是否正确。实机范围见 [测试记录](TESTING.md)。
2. **透明背景**：GPUI 0.3.0 改用 `WindowBackgroundAppearance::Transparent` 并在建窗后立即经 `SetWindowCompositionAttribute(ACCENT_DISABLED)` 清除 Win11 强调色底色，待 Windows 实机复核无染色且视频与照片正常透出。
3. **环境变量**：`main` 在创建线程前清掉 `GPUI_DISABLE_DIRECT_COMPOSITION`，避免环境把 GPUI 切换成不透明普通交换链。
4. **截图**：Windows 调试 `snap` 捕获 `top_hwnd` 所在可见桌面矩形，可同时看到 GPUI 与媒体层的合成结果；要求窗口可见、未被遮挡，不是离屏／后台窗口截图。macOS 仍为只截本窗口。
5. **调试流**：Windows 当前用户 SID 的保护 DACL、拒绝远程命名管道；macOS Unix socket 权限 0600 并检查 peer uid。单行 16 KiB、待处理队列最多 256 条。普通 release 不创建监听。
6. **SDR 色彩**：D3D 目标为 BGRA8；读取所在显示器的系统 ICC 交给 mpv / Little CMS，移动到另一显示器后更新。无配置文件时使用 SDR sRGB。HDR/EDR、任意 ICC 与 Windows ACM 全组合未验证，不宣称 HDR 支持。

## 5. Wasm 插件、授权网络与媒体管道

GPUI 0.3.0 异步开窗。进程取得配置锁、完成安全启动判定和配置恢复后，首个播放器的 `Session::new` 使用 GPUI 现有后台执行器，与应用启动回调、菜单和插件目录初始化重叠。新窗口收到单个本地媒体目标时，同一后台执行器也并行执行目录扫描、探测和首帧解码，不等 GPUI 首次绘制。路径批次仍由 `plan_open_paths` 统一划分。建窗失败会取消解码，视频挂接成功后由窗口接管取消标记和解码锁。只有匹配当前加载代次、解码未取消且文件版本与帧匹配的结果才能进入原生显示。后续播放器也在后台准备会话。窗口 ID 和待开窗计数在等待会话前登记。会话就绪后在主线程重新检查退出状态，读取窗口与显示器信息并创建原生窗口，视频挂接仍在主线程完成。会话准备或建窗失败都释放同一笔待开窗计数。

Windows 的每窗媒体控制桥仅在首次发布已加载的音频或视频时，在窗口线程创建 WinRT 系统媒体控件。空窗和照片无需同步激活系统媒体会话。已创建的会话在停播或切回照片时清除元数据并禁用，关窗时注销回调并释放。

应用选择 `QuitMode::Explicit`，由 `WindowManager` 跟踪已发起、尚未返回结果的开窗请求。在根视图构造时登记已挂接视频的窗口，首帧后才向调用方确认激活。GPUI 的 `on_window_closed` 负责注销。普通关窗要等实际窗口和开窗请求都清零才退出，开窗失败也会重新判断。显式退出和更新交接统一经 `shutdown_all_for_quit`，先关闭窗口会话，再停止共享插件宿主与更新服务。

`iris-api::v2` 定义包和控制消息，`iris-plugin-sdk` 提供 Guest ABI；独立的 `iris-plugin-host` 负责 Pulley64 字节码执行、安装、资源账本、网络与流。进程级 `WindowManager` 显式持有共享 `Arc<PluginHost>`（无全局静态单例）供多个独立播放器窗口复用，支持最多 `MAX_PLUGIN_WINDOWS = 4` 个并发插件窗口会话（第 5+ 窗口优雅降级为原生播放），每安装身份一个 ControlStore，每路 Guest 流独立 StreamStore；插件内联 SVG 光栅缓存（`InlineSvgCache`）归各自 `WindowShell` 持有并在关窗时随窗口释放纹理。所有耗时 I/O 返回请求 ID 后在后台完成，UI 不等待线程退出。

官方 `iris.guides` 与 `iris.webdav` 使用公开 SDK 编译成可复现 Wasm 包，构建时嵌入并校验摘要，遵守同样的授权与配额。A-B 循环归原生 Session；旧 BuiltinPlugin/stdio/Python 插件运行时已移除。用户包经设置中的宿主审核安装，更新增权不静默通过。

网络将传输能力与目的地范围分开（统一收口在 `iris-base::net` 的策略层），全链路检查初始 URL、重定向和实际连接地址。任意公网权限仍拒绝私网；NAS 使用用户确认的具体 Origin 与固定地址集合。播放、字幕与缩略图复用所属插件授权，跨源剥离敏感头。

DirectHttp、RandomAccess、VirtualManifest 共用受控播放准入。远端及虚拟 HLS 经结构化 `VirtualHls` 解析并生成本会话密封回环引用，拒绝未知必要语义且不向 libmpv 回退原始清单（零调用方的 DASH 与受限 HLS 文本通道已在 `0.0.2` 移除）。绑定资源持续到异步 mpv 加载确认和实际 I/O 结束，取消中的资源仍占额度。

主题（`UiThemeSpec` + 声明式 `UiShellSpec`）、自定义工作台（`WorkbenchSpec` / `WorkbenchViewDoc` + 本地化 `PluginLocalesSpec` + 受限非交互 `DecorNode` 区域）、侧栏、弹窗（含布局容器 `Row`/`Column`/`Card`、`Badge`、`Image`、可选远端缩略图 `ListItem`、连续拖拽 `Slider`、正交 `PixelGrid`、可折叠分区、可调尺寸弹窗与 `250ms` `ViewTimer`）、时间轴、矢量叠层（含 `Polyline`/`Circle`）使用受限声明式数据（遵循两层自由度哲学，由固定 `"graphite"` 的 `HostConsent` 与清空全部静/动态叠层并禁用大面积不透明遮罩循环插件的 `ResetAppearance` 逃生网守底），插件可通过 `HostCommand::Log` 写入经宿主 20 条/秒限流与统一脱敏的结构化事件流及每插件 64 条诊断环形缓冲（与 `GuestError`/校验/trap 及实时 `Ledger` 配额一并呈现在插件诊断抽屉）；标记写应用数据库。`scripts/iris-plugin.py` 提供脚手架（含 `workbench` 模板）/规范校验（`check`）/确定性打包（`pack`）/隔离配置预览（`preview`）/热重载（`open`/`reload`）CLI；本地开发目录侧载与热重载在正式版由持久化设置 `plugin_developer_mode`（默认关闭，入口位于「设置 → 插件 → 发现」）控制，debug / `devtools` 构建始终启用（权限扩张自动升级为 `Review`；`IRIS_CONTROL` 管道仍仅在 debug / `devtools` 构建启用）。零调用方的外部原生工具（BYOB）与文件导出模块已在 `0.0.2` 裁剪，当前仅保留受控私有产物读写与 `HashCurrentMedia`。

**安全模式、按需生命周期与受限字幕翻译防火墙（API `0.0.3`）**：安全模式经 `PluginHost::open_safe_mode` 彻底跳过 `Hub`/`RuntimeEngine`/`IoPool`/`PluginCoordinator` 构造与一切 Wasm 编译/执行，仅做同步只读清单核查（`SafeModeInventory`）与 Fail-Closed 修复。常规模式下启动仅静态扫描包清单、预校验工作台与不透明 `SourceEntrySummary`，按首次用户交互懒激活并合并多窗请求；全部 UI/流/请求/后台任务依赖归零后经宿主固定 `STANDBY_TTL = 30s` 回收控制面实例（保留已编译 `Module` 缓存，活跃流与增强附件存在时绝不回收）。可归因初始化失败按 `(version, content_digest)` 计次 2 次挂起隔离（`FaultStore`），原地更新以 `UpdateCommitState::PendingFirstUse` 守卫首用 1 次失败即丢弃暂存数据并合规回滚（绝不复活已撤销权限或覆写已确认新数据）。字幕翻译（`Capability::SubtitleTranslate` + `Manifest.subtitle_transfer`）与原始网络能力强制互斥，`HostMediated` 模式下字幕明文不进 Wasm 内存，由宿主内存替换 `{{subtitle}}` 后向用户同意的单一 HTTPS 端点发起单次禁重定向请求，提交前全量复核会话/媒体代次/轨道修订/包摘要/工作台存活与一次性状态。详细权限/ABI/生命周期/配额见 [插件规范](PLUGIN_V2_ARCHITECTURE.md)，开发入口见 [插件指南](PLUGINS.md)，验证范围见 [TESTING.md](TESTING.md) 与 [实施证据](PLUGIN_V2_IMPLEMENTATION.md)。

### 两条回环中继

播放链路里有两条各自独立的 `127.0.0.1` HTTP 中继。它们都把请求解析、客户端计数和非阻塞读体交给 `iris_base::net::loopback_http`（`ClientHub`、`read_request`、`parse_http_request`）；在此之上的职责、预算和回收方式不同，**刻意不合并**：

| | 宿主媒体中继 | 插件流中继 |
|---|---|---|
| 代码 | `iris-core/src/player/relay.rs`（`playlist.rs` / `transfer.rs`） | `iris-plugin-host/src/stream/relay.rs`（`range.rs` / `session.rs`） |
| 服务对象 | 需要凭据的远端 HTTP(S) 媒体与远端 HLS：凭据留在 Iris，libmpv 只拿到按播放会话加密的资源 URL；HLS 清单经 `VirtualHls` 改写为本会话密封引用 | 插件 Guest 提供的 `RandomAccess` / `VirtualManifest` 流：按 Range 从 `StreamSession` 读取 Guest 数据 |
| 监听 | `mio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))`，系统分配临时端口，不用固定端口（`playlist.rs` 里 `fuzz_hls` 用的 `127.0.0.1:9898` 只是构造路由的占位地址，不会监听） | 同左：`Ipv4Addr::LOCALHOST` + 端口 0 |
| 生命周期所有者 | `Session`，切换媒体或 `Service::drop` 时取消 | 插件 `StreamSession`，`Relay::stop` 取消，`is_quiescent` 确认强引用归零 |
| 线程预算 | `RelayWorkerBudget`：`MediaRelayListener` / `MediaRelayReaper` / `MediaRelayWorker`（见第 6 节） | 插件 `Ledger` 的 `Resource::Relay`：`PluginRelayListener` / `PluginRelayWorker` |
| 超限行为 | 监听 `WouldBlock`；请求线程不足时由 `transfer.rs` 的 `reject_busy` 回状态码 503，原因短语 `Service Unavailable` | 账本预留失败拒绝；请求线程不足时回状态码 503，原因短语 `Busy` |
| 回收 | 独立 `iris-relay-reap` 回收线程非阻塞 `join` | 无回收线程；丢弃 `Relay` 只取消，不 `join` |

两边的约束来源不同：宿主中继受 `Session` 与 libmpv 加载时序约束，插件中继受每插件配额和 Guest 取消语义约束。只有当两边**再次为同一原因一起改动**时，才把监听、预算或回收抽成共享助手；不新建统一的 `RelayEngine`。

## 6. 并发模型、线程清单与预算

本节为现行 Next 分支受 `IRIS-ARCH-009` 强校验的唯一真源。所有生产环境的 OS 线程均在 `crates/iris-base/src/rt/mod.rs` 中由 `ThreadRole` 集中登记，并通过 `spawn_thread` / `spawn_thread_named` 创建。`scripts/check-project.py` 在静态检查阶段禁止 `crates/iris-base/src/rt/mod.rs` 以外的生产代码直接调用 `std::thread::spawn`、`std::thread::Builder` 或 `std::thread::scope`，并通过 `IRIS-ARCH-009` 核对本表与 `crates/iris-base/src/rt/mod.rs` 的全部 23 项 `ThreadRole` 登记保持一一对应（其中 9 类为现行 Next 生产活跃线程，14 类标注为“基线保留（Next 生产零创建）”）：

| `ThreadRole` | 线程名 / 前缀 | 局部上限 | 全局上限 | 超限与背压策略 | 生命周期与回收所有权 |
|---|---|---|---|---|---|
| `SingleInstanceIpc` | `iris-open-files` | 1 | 1 | `WouldBlock` 拒绝重复监听 | 现行 Next（`apps/desktop/src/startup/forward.rs`）：Windows 使用本机命名管道，macOS 与 Linux 使用 Unix 域套接字。释放资料锁前结束 |
| `ProfileWriter` | `iris-profile` | 1 / 普通资料 | 已打开普通资料数 | 通道排队上限 16，满时立即报告失败 | 现行 Next（`apps/desktop/src/profile.rs`）：同一进程窗口共享客户端；正常关闭先排空已接受工作、提交退出状态并 `join`，再释放资料锁 |
| `PhotoRecycle` | `iris-recycle` | 1 | 1 | 并发回收请求受单槽全局上限约束，超限立即返回失败 | 现行 Next（`apps/desktop/src/platform/photo_actions/win32.rs`）：仅 Windows 将用户选定照片移入回收站时按需启动，完成后退出并归还槽位 |
| `VideoSurface` | `iris-video` | 1 / 视口 | 视口数 | 基线保留（Next 生产零创建）；原每视口单实例构造 | 基线保留（Next 生产零创建）；基线视口关闭时先释放 render context 并同步 `join` |
| `MpvEventPump` | `iris-mpv-events` | 1 / 已加载窗口 | 已加载窗口数 | 现行 Next（`crates/iris-media/src/lib.rs`）：单窗口单实例，严禁在泵线程执行阻塞网络 I/O；受控 HLS 直播直接经泵上的 `irislive://media` `mpv_stream_cb` 管线运行，不派生 `HlsProbeWorker` | 唯一持有客户端、渲染上下文与命令接收端的线程；关闭或重开先撤销加载代次并取消工作，排空回调、释放渲染器与客户端后同步 `join` |
| `HlsProbeWorker` | `iris-hls-probe` | 按需短生命周期 | 16 | 基线保留（Next 生产零创建）；原超限时回退非 HLS | 基线保留（Next 生产零创建）；Next 受控 HLS 直播改为 `MpvEventPump` 上的 `irislive://media` 管线，不再派生该线程 |
| `MediaRelayListener` | `iris-media-relay` | 8 / `Session` | 无独立全局上限 | 基线保留（Next 生产零创建）；原 `WouldBlock` 快速失败 | 基线保留（Next 生产零创建）；基线由 `Service::drop` 触发取消并由 `iris-relay-reap` 回收 |
| `MediaRelayReaper` | `iris-relay-reap` | 8 / `Session` | 无独立全局上限 | 基线保留（Next 生产零创建）；原超限时回退同步 `join` | 基线保留（Next 生产零创建）；基线负责非阻塞回收监听与在途请求线程 |
| `MediaRelayWorker` | `iris-media-request` | 8 / 中继 | 32 / `Session` | 基线保留（Next 生产零创建）；原超限时回 `503 Service Unavailable` | 基线保留（Next 生产零创建）；基线由 `CancelToken` 触发关闭并由 `MediaRelayReaper` `join` |
| `SystemDnsWorker` | `iris-http-dns` | 16 并发查询 | 64 | 现行 Next（`crates/iris-base/src/net/http_client/connection/dns.rs`）：`ACTIVE_DNS_LOOKUPS` 超限拒绝新建 | 受 `Deadline` 约束，解析完成后自动退出并归还信号量 |
| `WasmEpochTimer` | `iris-wasm-epoch` | 1 / 活跃 `Lane` | 上限 4（`LANES = 4`） | 现行 Next（`crates/iris-plugin-host/src/runner/lane.rs`）：按每个活跃授权持有者的 `Lane` 创建，起线程失败返回 `ErrorCode::Internal` | 无活跃调用时 `Condvar` 挂起，`Lane` 关闭或释放时唤醒并同步 `join` 退出 |
| `ArtifactCleanup` | `iris-artifact-cleanup` | 1 / `PluginHost` | `PluginHost` 数 | 基线保留（Next 生产零创建）；原起线程失败回退同步清理 | 基线保留（Next 生产零创建）；基线宿主关闭时有界排空并 `join` |
| `PluginCoordinator` | `iris-plugin-coordinator` | 1 / `PluginHost` | `PluginHost` 数 | 基线保留（Next 生产零创建）；原起线程失败返回 `Internal` | 基线保留（Next 生产零创建）；基线在 `PluginHost` 释放后退出 |
| `PluginStoreActor` | `iris-plugin-` (`Control` / `Stream`) | Control 1/插件、Stream 2/插件 | Control 64、Stream 8 | 基线保留（Next 生产零创建）；原 `Ledger` 预留失败返回 `QuotaExceeded` | 基线保留（Next 生产零创建）；基线由 `Actor::stop` 取消并确认排空 |
| `PluginPoolWorker` | `iris-plugin-` (`control`，线程名 `iris-plugin-control`) | 1 / 活跃 `Lane` | 上限 4（`LANES = 4`） | 现行 Next（`crates/iris-plugin-host/src/runner/lane.rs`）：每条活跃 `Lane` 单条串行工作线程，同时承载 Wasm 与 `iris-script`；通道容量有界，空闲 30s 回收非保活 `Lane` | 按活跃授权持有者懒启动，起线程失败时立即关闭配套 `WasmEpochTimer` 并 `join`；`Lane` 关闭或释放时退出 |
| `PluginAuthCallback` | `iris-plugin-auth` | 1 / 插件 | 4 | 基线保留（Next 生产零创建）；原 `Ledger` `Resource::Auth` 超限拒绝 | 基线保留（Next 生产零创建）；基线单次 OAuth 回调或取消后退出 |
| `PluginOriginDns` | `iris-origin-dns` | 6 / 插件 | 16 | 基线保留（Next 生产零创建）；原 `Ledger` `Resource::Dns` 超限拒绝 | 基线保留（Next 生产零创建）；基线受 10s `Deadline` 与取消约束 |
| `PluginSocketPump` | `iris-plugin-socket` | 每类 4 / 插件 | 每类 16（WS + TCP 共 32） | 基线保留（Next 生产零创建）；原 `Ledger` 超限拒绝 | 基线保留（Next 生产零创建）；基线随 `Socket::close` / 吊销退出 |
| `PluginRelayListener` | `iris-plugin-relay` | 4 / 插件 | 12 | 基线保留（Next 生产零创建）；原 `Ledger` `Resource::Relay` 超限拒绝 | 基线保留（Next 生产零创建）；基线由 `Relay::stop` 取消退出 |
| `PluginRelayWorker` | `iris-plugin-range` | 8 / 中继 | 32 | 基线保留（Next 生产零创建）；原超限时回 `503 Busy` | 基线保留（Next 生产零创建）；基线随 Range 结束或取消退出 |
| `AppUpdater` | `iris-updater` | 1 | 1 | 现行 Next（`crates/iris-updater/src/lib.rs`）：`WouldBlock` 合并重复检查与下载请求 | 策略取消立即通知 `CancelToken`。旧任务收尾时，同一线程最多接续一个有效请求。应用退出时等待线程结束 |
| `PluginUpdater` | `iris-plugin-updater` | 1 / `PluginUpdaterHandle` | — | 基线保留（Next 生产零创建，仅 `crates/iris-updater/src/tests.rs` 单元测试引用） | 基线保留（Next 生产零创建）；基线用于社区目录与插件更新巡检 |
| `VideoPreviewWorker` | `iris-video-preview` | 1 / 进程 | 1（跨窗共用单解码槽位） | 现行 Next（`crates/iris-media/src/preview.rs`）：单无头 `libmpv` 缩略图解码线程，槽位占用时返回 `Error::Busy`，不移动主播放器时钟 | 完成后自动退出；活动解码由 `Playback::shutdown` 及进程退出排空屏障在非 UI 线程 `join` |

### 统一取消与截止时间原语

- **`CancelToken`**：内部采用 `AtomicBool`（`Acquire` 无锁轮询快路径，供 Wasm 宿主导入门禁、事件泵与紧循环零锁检查）配合受互斥锁保护的唤醒表（已注册 `TcpStream` 的 `shutdown(Shutdown::Both)`、`mio::Waker`、`Condvar` 唤醒回调及弱引用子令牌树 `child()` / `link()`）。取消动作在锁外触发回调与级联子令牌，消除锁反转风险；`HttpCancel` 即 `CancelToken` 的类型别名。
- **`Deadline`**：基于单调时钟 `Instant` 的统一截止时间封装，提供 `remaining()` / `remaining_capped(limit)` 与 `CancelToken::check(deadline)` / `remaining_timeout(deadline, limit)`，统一驱动 HTTP 连接/读写、OAuth 回环监听、Origin DNS 审查、WebSocket/TCP 泵、串行存储票据与 Wasm Guest 执行超时判定。

## 7. 依赖

| 依赖 | 用途 | 规则 |
|---|---|---|
| `gpui = "=0.3.0"` + `gpui_platform_macos` / `gpui_platform_windows` (`"=0.3.0"`) | UI | crates.io 版，全部 `default-features = false`：macOS 启用 `gpui_platform_macos` 的 `["font-kit", "runtime_shaders"]`（只需 Command Line Tools），Windows 启用 `gpui_platform_windows` 的 `["d3d11"]`（不经由 `gpui_platform` 避免激活 `gpui/windows-manifest` 与 `crates/iris/app.manifest` 冲突）。锁死版本，主动升级，不引第三方 GPUI 组件库。|
| `iris-mpv`（本仓库） | libmpv FFI | 手写声明，零常规依赖，不用 bindgen。|
| `iris-api`（本仓库） | 插件协议 | 仅依赖 `serde`（测试用 `serde_json`），零 UI/媒体依赖。|
| `iris-base`（本仓库） | 并发与网络底座 | `rt` 并发原语 + `net` 网络协议，仅依赖网络/TLS/同步基础库，零领域依赖。|
| `iris-plugin-host`（本仓库） | Wasm 插件宿主 | 依赖 `wasmtime`（仅开 `pulley` 字节码解释器）、`iris-core` 与 `iris-api`，不依赖 GPUI、`iris-app` 或 `iris-mpv`，零 `Session` 引用。|
| `iris-app`（本仓库） | 无头应用编排层 | 依赖 `iris-base`、`iris-core`、`iris-plugin-host` 门面与 `iris-api`，直接依赖禁止 `iris-mpv` 且全目标传递依赖零 `gpui` / `gpui-macros` / `gpui_*`。|
| `windows = "0.61"` / `windows-sys = "0.61"` | Windows 原生绑定 | Iris 自身 Win32/COM 绑定统一使用 `0.61`（与 `gpui_platform_windows 0.3.0` 内部的 `windows 0.62` 共存，`deny.toml` 已允许 `multiple-versions`）。|
| `objc 0.2`、`cocoa =0.26.0`、`block 0.1.6` | macOS 原生调用 | GPUI 0.3.0 已迁至 `objc2`/`block2`；Iris 仅余非 GPUI 的媒体/系统桥接暂留旧绑定，待 GPUI 0.3.0 双端验收后再独立迁至 `objc2`/`block2`。|
| `futures` | 通道 | 用 GPUI 自带执行器（`gpui_scheduler`）；升级至 GPUI 0.3.0 后 `Cargo.lock` 已彻底零 `tokio`、零 `bindgen`（`deny.toml` 全图禁用 `bindgen`）、零 `gpui_media` 与零 `proc-macro-error2`。|

`deny.toml` 约束 RustSec 公告、许可证、依赖选型和来源。C 媒体库配方另外检查锁定源码的 HTTPS 来源、摘要和 SPDX 许可。

## 8. 调试控制管道

`crates/iris/src/{debug.rs,ui/debug_cmd.rs,ui/window_manager.rs}`与 `crates/iris-app/src/model/debug.rs`：仅在 debug 或显式 `--features devtools` 构建中编译启用（普通 `--release` 构建彻底剥离），`IRIS_CONTROL` 由应用级 `WindowManager` 持有单条监听（`ControlPipe` 上限 1），指向本地流端点（macOS Unix socket、Windows `\\.\pipe\iris-...`）。除支持全局窗口管理指令 `windows`、`new-window [path]`、`focus-window <ix>`、`open-external <path>` 外，其余 `key`、`move`、`click`、`snap`、`resize`、`open`、`sidebar`、`filter`、`state`、`ui`、`ui_json`、`interaction`、`set_theme`、`set_window_frame`、`set_dock_style`、`get`、`mpv`、`sim_device_reset`、`plugin_dev_open`、`plugin_reload`、`quit` 均路由至当前 MRU 焦点窗口。客户端为 `scripts/control-client.py`（实窗外观与插件 UI 回归可由 `scripts/plugin-ui-harness.py` 驱动，插件热重载也可由 `scripts/iris-plugin.py open|reload` 调用）；回复保留在 stderr，运行日志另外走 `log`。

- 合成鼠标事件必须在 GPUI update 之外发出：macOS 发送 NSEvent，Windows 发送原生窗口消息，均经 GPUI 正常命中测试。
- `snap` 只在调试或 `devtools` 构建中可用。macOS 14.4 及以上用 ScreenCaptureKit 异步枚举当前进程可捕获的窗口，核对窗口编号和所属进程，仅捕获目标窗口，完成 PNG 编码后才回复。目标消失或采集失败时直接报错。缺少当前进程接口的旧系统沿用 `CGWindowListCreateImage`。Windows 捕获窗口占据的可见桌面区域，要求无遮挡。

## 9. 安全边界

- 外部文件路径和网络地址以数据参数传给 mpv。插件只能发送预定义的 `HostCommand`，由宿主校验权限。`RenderHandle` 限制 UI 能调用的渲染接口。
- **插件边界**：包、Guest 输出和网络输入均校验；凭据按安装身份分桶，网络和文件能力逐请求检查，取消中资源持续计账，插件日志经宿主限流与统一脱敏。
- 任意 mpv 控制仅用于 debug／显式 `devtools` 构建，同用户访问，普通 release 不监听；不得把性能测试二进制当发行包。
- 媒体和所在目录只读；设置（`settings.conf`）、快捷键（`keymap.json`）、常驻书签（`locations.json`）、持久化播放队列（`queue.json`）、媒体标注（`annotations.json`）、日志、收藏进度（`records.tsv`）、最近打开（`recent.tsv`）与外部插件（`plugins-v2/`）全部保存在系统应用数据目录，不往媒体目录写隐藏文件或缓存（缩略图底条仅驻留内存）。读盘或解析失败时锁定写回并保留磁盘原件。保存及恢复设置时，目标文件中的未知键随文件保留，不参与运行时配置。导入的备份若含无法识别的设置则拒绝恢复。
- 设置、快捷键、预设、书签、队列、播放记录、最近记录、媒体标注和文件夹跳过配置在读盘时从同一文件句柄取得 `iris_base::fs_util::FileStamp`。缺失文件与零字节文件分开处理。临时文件同步后、每次重命名前检查目标的文件标识、大小、修改时间和状态变更时间。检测到外部改动即放弃本次提交并清理临时文件。队列从已发布的句柄获取新基线。图片与压缩包解码复用文件标识，媒体读取遵循链接，持久化目标拒绝末级链接。
- 多窗口仍通过同目录的锁文件串行提交。版本检查和重命名是两次系统调用，忽略锁的外部写入者若恰好在两次调用之间修改文件，仍可能发生冲突。
- 单条重置与批量清除播放进度都在持有 `records.lock` 时重读并提交。失败不排队重放清除操作。后台进度写入按本批次逐项确认，冲突项采用磁盘基线，另一窗口清除的进度不能被旧样本恢复。解析失败时保留原件并阻断写入，重新读取成功后才恢复。
- 快捷键和书签先提交文件，再更新窗口状态和广播结果。快捷键导入与还原按最终格式化后的 UTF-8 字节数执行与启动读取相同的 256 KiB 限制。
- 便携配置备份与还原（`crates/iris-core/src/backup.rs`、`crates/iris-app/src/workbench/backup.rs`）以有界 JSON（`<= 2 MiB`、`deny_unknown_fields`）打包四段配置：`settings`（`settings.conf`）、`keymap`（`keymap.json`）、`presets`（`presets.json` 自定义工作区预设）与可选 `locations`（`locations.json`），**严格排除** `CredentialVault`、插件凭据/Cookie、`records.tsv`、`recent.tsv`、`annotations.json` 与 `queue.json`，并在导出时抹除本机 `screenshot_dir`。导入前对所有目标存储执行全量 Fail-Closed `write_blocked` 检查，任一受保护即中止且零改动。
- Windows 用 `Local\Iris.Player.Batch.<用户 SID>` 互斥量识别当前登录会话的播放器。后启动的进程通过同用户双向管道 `\\.\pipe\iris-open-batch-v2-<会话号>-<用户 SID>` 发送绝对路径并授予前台窗口权限。消息使用有界 UTF-16LE 路径批次，两端核对会话号。主窗口在路由前丢弃超过管道截止时间或已取消的排队请求，路由成功后才确认。连接、读写或确认超时后，后启动的进程以失败状态退出。`IRIS_SETTINGS` 实例独立运行。
- 命令行参数、Finder 的本地文件 URL、Windows 单实例 IPC 转发、文件选择器、打开 URL、最近记录与视口拖放均经 `iris-app::window_routing` 与 `WindowManager` 路由：当目标窗口处于受保护占用态（视频加载/播放/暂停/播完、音频播放中或媒体加载中）时，新打开的媒体/文件夹在层叠偏移（`+28px`）的新窗口中打开而绝不覆盖当前窗口；纯外挂字幕仍挂载至当前/目标窗口，`.irisplugin` 安装包在目标窗口触发权限审核。同时 `WindowManager` 与 `PlaybackOrchestrator` 在进程内维护**独占活跃播放**不变量（#268）：任一窗口开始或恢复 `Kind::Video | Kind::Audio` 播放时立即静默暂停其他正在播放或加载中的兄弟窗口（并保留原窗口进度与队列、不弹后台 OSD），静态/动态 `Kind::Photo` 不打断也不抢占音视频播放。每个窗口内部沿用 `open_paths` 规则：单个媒体同目录浏览，多个媒体按序排队，目录展开一层，混选字幕等待本次媒体加载后依次挂载。应用退出时先收口后台窗口（仅刷盘 `Store` 进度，不覆盖 `settings.conf`），最后由 MRU 焦点窗口落盘权威窗口几何与音量/倍速。

### 应用更新与插件更新

应用进程只有一个 `UpdaterController`，由 `WindowManager` 持有。设置页、备份恢复和便携导入提交偏好后，从同一个入口应用更新策略。窗口只发起操作和读取 `UpdaterState`。检查和下载各有独立任务编号，检查结束时按最新策略决定是否下载。切到仅提醒会撤销策略发起的下载，关闭更新会撤销当前任务。再次收到相同的关闭策略时，保留用户后来主动发起的检查。过期编号的进度和终态均丢弃。手动操作的完成提示只发给仍在的发起窗。

撤销任务时，前台立即更新状态并发出取消信号。若平台校验尚未返回，用户可立即请求下一次检查。更新线程完成旧任务的清理后执行新请求，期间重复请求不会再启动线程。只有应用退出才同步等待在途任务完成。

Windows 目录增量与便携更新交接时，由与 `iris.exe` 同目录分发的独立原生 Rust 助手 `iris-updater.exe` 复制至更新缓存目录后脱离执行（避免调用隐藏 PowerShell，也支持原地替换 `iris-updater.exe` 自身）。目录增量更新在缓存命中和交接时核对删除清单；替换助手等待旧进程退出后，按启动时传入的长度和 SHA-256 核验并使用同一份内存快照，无删除项时跳过清单文件。

应用包和插件包各有一条独立的更新通道。两者的信任模型不同，**不合并**。`scripts/check-project.py` 禁止 `iris-plugin-host` 依赖 `iris-updater`；GitHub 插件安装（`github/`）暂留在宿主内。

| | 应用更新 | 插件更新 |
|---|---|---|
| 入口 | `iris-updater`，经 `iris-app` 的 `UpdaterState` 驱动（线程 `AppUpdater`） | `iris-plugin-host` 的 `PluginUpdaterHandle`（`github/{spec,remote,registry,updater}.rs`，线程 `PluginUpdater`，同线程承载只读社区目录 `registry.json` 拉取） |
| 清单来源 | 先走 CDN `releases/latest/download/latest.json`；REST `releases/latest` 作为回退 | 先走 CDN `SHA256SUMS` / `SHA256SUMS.txt` / `latest.json`；REST Release JSON 作为回退 |
| 真实性 | **发布者签名**：用编译期内嵌的 Ed25519 公钥校验 `latest.json.sig`，没有有效签名只提示、不自动下载 | **同源哈希**：信任根是 TLS + GitHub 仓库源，清单本身没有签名，没有 Ed25519 |
| 完整性 | 下载时流式计算 SHA-256，对照已签名清单里的摘要 | 下载时流式计算 SHA-256，对照 `SHA256SUMS` 或 `latest.json` 里的摘要；资产文件名、下载 URL 也必须通过可信 GitHub 地址校验 |
| 安装门禁 | 原地替换前确认平台资产与版本；不能原地替换时改为打开更新设置 | 首次安装要用户确认权限；更新若扩大能力或网络范围，不会静默通过；锁定版本（`#tag` / `@tag`）时不自动更新（已知例外：已暂存的更新目前会绕过 `auto_update` / `pinned_tag`，见 #71） |

两条通道共用的约定：
- **版本比较**：`iris_base::semver`，由 `iris-updater` 和 `iris-core` 重新导出。
- **原子写入**：`iris_base::fs_util` 的原子写函数族（应用更新用 `atomic_write`，插件安装多用 `atomic_write_private`）。
- **元数据大小上限**：都是 512 KiB。两边都共用 `iris_base::net::http_client::read_bounded` 读取有界响应体；应用清单通过 `iris_base::bounded_json::decode` 解码；插件包内清单走有界 JSON。
- **URL 与摘要校验**：可信 GitHub URL 解析和 SHA-256 规范化目前**两边各有一份实现**（`iris-updater` 的 `parse_trusted_update_url` / `normalize_sha256_hex`，宿主的 `parse_trusted_github_url` / `normalize_sha256`）。
  - SHA-256 规范化等价：去掉 `sha256:` 前缀，要求 64 位十六进制，转小写。
  - 生产路径的域名白名单相同：`github.com`、`api.github.com`、`objects.githubusercontent.com`、`release-assets.githubusercontent.com`。
  - URL 解析**不对等**，以下是已知差别，不能当成可以无差别对拍的两份副本：

    | | 应用 `parse_trusted_update_url` | 插件 `parse_trusted_github_url` |
    |---|---|---|
    | URL 带 userinfo 凭据 | 拒绝 | 拒绝 |
    | 输入预处理 | 先 `trim`；主机名去掉末尾的点再比较 | 不 `trim`；主机名原样比较（忽略大小写） |
    | 回路例外（仅测试开启） | 只允许 IPv4 回路，且端口 ≥ 1024 | 允许 `127.0.0.1`、`localhost`、`[::1]`，不限端口 |

  改动其中一份时，必须对照上表核对另一份。只有当两边需要一起改动时，才下沉为共享助手；届时每一项都取较严格的一侧：拒绝凭据、规范化主机名（`trim` 并去掉末尾的点）、回路例外只允许 IPv4 且端口 ≥ 1024。

## 10. 规划目录树与实际代码

2026-11-20 规划讨论稿提出分层结构并展望插件扩展；经过 MVP 验证、核心体验完善与架构演进后，实际结构与规划对照如下：

| 规划稿 | 实际 | 原因 |
|---|---|---|
| `iris-core` 不依赖 GPUI | 已拆分为 `iris-base` + `iris-core` + `iris-plugin-host` 并由 `check-project.py` 强制约束 | 核心领域、并发/网络底座与 Wasm 宿主各自独立编译单测 |
| `iris-api` crate 与控制面插件 | 已落地：`iris-api/src/v2/` + `iris-plugin-host/src/` + `ui/{palette.rs,plugin_ui/}` | 坚持不接触像素数据，同时保留高自由度 UI/数据源扩展并将官方 WebDAV 统一纳入 `iris.webdav` 插件 |
| `engine/` 下的 `MediaBackend` trait | 仍没有；由 `player::machine` 将状态转移与 `MpvOp` 纯函数化，`Session` 薄适配 `iris-mpv` | 只有 mpv 一套实现，纯状态机已让播放逻辑脱离 `libmpv` 独立可测 |
| `command.rs` / `state.rs` / `event.rs` 分文件 | `player/{mod,machine,model,prepare,backend,events,inspect,recovery,relay,scoped,enhance}.rs` | 按纯状态机、模型、准备、后端、事件、恢复、转发与增强拆分 |
| `viewport.rs`、`playlist.rs`、`config.rs` | `geometry.rs`、`library.rs` + `catalog.rs`、`settings/{mod,types,parse}.rs` | `catalog.rs` 统一跨源条目与独立 `PlayQueue` |
| `platform/` 下按 OS 分目录，加 `VideoUnderlay` trait | `video/{mod,mac,windows}.rs`（共用 `VideoSurfaceBackend` trait）+ `platform/{mod,macos/,windows.rs}` | 编译期统一跨平台视频层接口签名，内部实现按 OS 隔离 |
| `ui/` 拆成 workspace / titlebar / toolbar / sidebar / osd | `ui/` 下按区域与共用 `ui/kit/` 原语拆分 | `ui/kit/` 提供无宿主耦合原语，`check-project.py` 统一守卫分层依赖与模块零环棘轮 |
| `control.rs`（原 `debug.rs`） | 仍叫 `debug.rs` | 只在 debug / `devtools` 构建启用 |

## 本地 PDF 与 PPTX

单文件、拖放和新窗口启动参数都由 `iris-app::catalog::plan_open_paths` 分流。插件包按原有流程审核。其余路径中，第一个非字幕文件决定打开方式。文档优先时只打开这一份，媒体优先时保留媒体顺序和配套字幕。界面提示跳过的数量。文件夹即使以 `.pdf` 或 `.pptx` 结尾也按文件夹处理。

`iris-core::document` 校验输入并持有本次 PPTX 转换的临时目录。转换调用本机 LibreOffice 的 `soffice --headless`，可用 `IRIS_LIBREOFFICE_PATH` 指定可执行文件的绝对路径。关闭、替换文档或退出应用会触发 `CancelToken` 的回调，回收本次启动的转换进程和临时目录。转换成功后由最后一个使用临时 PDF 的渲染任务或窗口释放目录。

`iris/src/ui/document_viewer.rs` 用独立的窗口占用状态表示文档，沿用窗口的 `RenderImage` 生命周期。后台渲染成功后才一起更新图像、页码和页数。翻页失败保留当前页，旧文档的结果不再提交。播放键沿用用户绑定，页码编辑和侧栏导航优先。切换媒体成功或失败时都退出查看器。
