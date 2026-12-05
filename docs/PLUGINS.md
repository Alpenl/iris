# Iris 插件开发指南（protocol: 2 / ABI: 2）

当前源码使用 Wasm 插件协议 2。旧 Python/stdio 插件和 `BuiltinPlugin` 已退役；零调用方的外部工具（BYOB `external_tool` / `export_files`）、DASH 与受限 HLS 文本通道已于 `0.0.2` 精简移除。完整契约、配额与验收项见 [架构规范](PLUGIN_V2_ARCHITECTURE.md)，实际测试和未验证范围见 [实施证据](PLUGIN_V2_IMPLEMENTATION.md)。

## 1. 安装、GitHub 分发与自动更新

在「设置 → 插件」中提供三个子页：**已安装（Installed）**、**发现（Discover）**与**权限（Permissions）**，覆盖插件浏览、安装（含开发版侧载）、详情管理与权限审计：
- **只读社区插件与主题目录（`registry.json`）**：打开「设置 → 插件 → 发现」顶部即展示「社区目录」，自动从可信 GitHub CDN 拉取并按分类/关键词浏览社区主题皮肤与插件（默认索引见 [examples/registry.json](../examples/registry.json)，完整 Schema 与安全约束见 [社区目录规范](PLUGIN_REGISTRY.md)）。目录仅作只读发现，点击「安装…」100% 路由至下述 GitHub 安装校验与权限审核流，不引入任何新信任边界；同标签页下的「权限」子页提供按 5 类高敏感能力分组汇总的权限审计总览，点击插件条目可直接进入其详情页。
- **从 GitHub 安装（npm 风格）**：在「设置 → 插件 → 发现」下方的「手动安装」卡片点击「GitHub 仓库…」（或通过命令面板）输入 `owner/repo`、`github:owner/repo`、`owner/repo#v0.0.2`（或 `@v0.0.2` 锁定版本）及完整 GitHub 仓库/Release 链接。宿主优先读取 GitHub Releases 的 `SHA256SUMS` / `latest.json`（回退 `api.github.com` 资产 `digest`），流式校验 `.irisplugin` 的 `SHA-256` 摘要与 Wasm 模块后打开宿主权限审核弹窗，不在批准前执行模块。
- **从本地安装**：在「设置 → 插件 → 发现」下方的「手动安装」卡片点击「本地安装包…」选择 `.irisplugin` 包，经同样的快照校验与权限审核后安装。
- **本地开发目录侧载与热重载（仅 debug / `--features devtools` 构建，普通发布版彻底剥离）**：在「设置 → 插件 → 发现」点击「开发目录…」选择本地解压插件目录（或通过 `scripts/iris-plugin.py open` / `IRIS_CONTROL` 的 `plugin_dev_open` 触发），首次加载仍须经标准宿主权限审核与 Wasm 预编译；后续在「已安装」中点击该插件进入详情页并点击「热重载」（或运行 `scripts/iris-plugin.py reload` / `plugin_reload`）时，若权限与 `network` 声明未扩张则保留原 `installation_id`（凭据、Cookie 与插件状态不丢失）原地热替换生效，若新增能力或变更网络范围则自动升级回权限审核弹窗（`Review`）。

在「设置 → 插件 → 已安装」点击任一插件行进入**插件详情页**，可集中查看运行状态、提供的功能（主题/数据源/命令快捷入口）、GitHub 来源与更新策略、已授予权限、删除入口以及可展开的**运行诊断**抽屉：宿主为每个插件维护 64 条有界环形日志缓冲（统一经 `iris_core::logging::redact_text` 脱敏、剥离控制/双向字符并按 512B 截断，限流丢弃计入 `dropped_logs`），集中记录 `HostCommand::Log`、`GuestError`、命令校验失败与 Wasm trap；抽屉同步展示实时 `Ledger` 各类配额占用，并支持刷新、清空与一键复制脱敏诊断报告。

从 GitHub 安装且未锁定 `#tag` 的插件默认开启后台自动更新（启动延迟与 12h 周期检查，也可在「已安装」顶栏全局或插件详情页「来源与更新」中点击「检查更新」、切换「自动更新：开/关」或「解除版本锁定」）：同源（同一 `owner/repo` + 同一 `plugin.id`）新版本通过 `SHA-256` 与 Wasm 编译校验且权限/静态网络声明未扩张时，自动保留原 `installation_id`（登录态 Cookie、系统凭据与插件配置完整继承）热重载生效；若插件当前正在播放媒体，自动暂存至播完或切集后无感切换；若新版本请求新增权限或变更网络范围，则挂起显示「审核新权限」，批准后再生效。更新失败保留已安装版本。禁用/卸载撤销该安装的窗口、流、网络和 UI 贡献，后台资源结束后释放配额。

社区插件仓库只需在 GitHub Releases 上传 `<id>-v<version>.irisplugin`（可选同时附 `<id>.irisplugin`）及标准 `SHA256SUMS` 校验文件，即可获得零 API 配额消耗的安装与自动更新支持。

| 包/功能 | 实现 |
|---|---|
| `iris.guides` | 官方 Rust/SDK Wasm：构图参考线与交互叠层 |
| `iris.webdav` | 官方 Rust/SDK Wasm：多连接、授权 Origin、凭据、分页目录、播放与外挂字幕（经 `SourceDescriptor.badge` 声明 `"WebDAV"` 徽标，宿主零硬编码） |
| A-B 循环 | 原生 Session 能力；不再依赖计时插件 |
| `example.watch-stats` | 窗口计时、富播放快照概览、安全回放控制和右键重置；不持久化、不联网 |
| `example.virtual-audio` | 独立 StreamStore 的 RandomAccess PCM 示例，演示连续滑块、列表缩略图与 SDK 构建器，无外网请求 |
| `example.cinema-ui` | 纯声明式暗琥珀 Theme v2（`preferred_chrome_style: floating`，保留半透明 `dock_bg` 与显式 `danger`），无 Wasm 实例 |
| `example.daylight-studio` | 纯声明式浅色 Theme v2（`preferred_chrome_style: standard`，显式 `danger` 与细线静态 SVG 图标包），无 Wasm 实例 |
| `example.nordic-glass` | 纯声明式冰蓝暗色 Theme v2（`preferred_chrome_style: floating`，保留半透明 `dock_bg`、显式 `danger` 与圆润静态 SVG 图标包），无 Wasm 实例 |
| `example.pot-studio` | 纯声明式高密度双行工作台 Theme v2（`preferred_chrome_style: dual_row`，显式 `danger` 与几何静态 SVG 图标包），无 Wasm 实例 |

官方包来自 `crates/iris-plugin-guides`、`crates/iris-plugin-webdav`，在构建前生成到 `Resources/Plugins/` 并嵌入宿主。宿主使用编译时摘要验证身份；第三方包不能自称 `iris.*`。官方包遵守同样的能力与资源检查。社区扩展插件（如 YouTube、Bilibili、百度网盘等）在各自独立仓库中通过公开 `iris-plugin-sdk` 构建并发布 `.irisplugin` 归档包。

用户包存放于应用数据目录 `plugins-v2/`（开发时可用 `IRIS_PLUGINS_V2` 指定受管安装目录）；不要手工修改其中的安装授权记录。状态位于 `plugin-v2-state/`，临时产物位于 `plugin-v2-temp/`。敏感凭据按安装身份保存在系统凭据库，不降级写明文。旧 `plugin_state/` 仅作为官方迁移输入，成功前保留旧资料和凭据；第三方插件不能借同 ID 领取旧凭据。

## 2. 从公开 SDK 开始

```text
rustup target add wasm32-unknown-unknown
python -B scripts/iris-plugin.py init ./my-plugin --id vendor.demo --name "示例插件" --template basic   # 支持 basic | source | theme
python -B scripts/iris-plugin.py pack ./my-plugin --dev-dir ./my-plugin/dist/dev
python -B scripts/iris-plugin.py open ./my-plugin/dist/dev        # 需 debug / devtools 构建与 IRIS_CONTROL
python -B scripts/iris-plugin.py reload vendor.demo ./my-plugin/dist/dev
python -B scripts/build-example-plugins.py
python -B scripts/test-plugin-v2-examples.py --release   # 默认即为 --release
```

示例输出为 `target/plugin-v2/examples/*.irisplugin`，源代码见 [examples/plugins](../examples/plugins/README.md)。零第三方依赖 CLI `scripts/iris-plugin.py` 提供项目脚手架（`init`，内置 `MockHost` 单测、`rust-toolchain.toml` 与 GitHub Release 打包工作流）、确定性打包（`pack`，校验符号链接、路径、Wasm 魔数与体积限制，生成 Stored ZIP `<id>-v<version>.irisplugin`、`SHA256SUMS` 及可选 `--dev-dir`）以及经 `IRIS_CONTROL` 触发的 `open`/`reload`。Rust Guest 使用 `iris-plugin-sdk` 的 `export_typed_plugin!`（兼容 `export_plugin!`）、`guest` 与 `client::{Host, WasmHost, ScopedBlob}`（RAII Blob 句柄），并可直接复用高层辅助模块：`window::WindowMap`（4 窗口上限与 `Generation` 代次重置）、`ops::PendingOps`（有界在途任务路由与撤销安全清理）、`ui::{ModalBuilder, SidebarBuilder, SectionBuilder, StatusBadgeBuilder}`、`source::{PageBuilder, SourceEntryBuilder, StreamBuilder}`（内置 40 KiB JSON 与 128 条目分页预算）以及原生单测替身 `testing::MockHost`（`#[cfg(not(target_arch = "wasm32"))]`）。目标为 `wasm32-unknown-unknown`，无 WASI。C 的最小 ABI 夹具见 `crates/iris-plugin-sdk/tests/fixtures/contract.c`。官方 WebDAV 展示完整异步任务、Origin 确认、凭据、状态保存和目录分页。

包为 ZIP（Stored/Deflate）：根目录 `plugin.json`、可选 `plugin.wasm` 和 `assets/`。可执行 entry 必须为 `plugin.wasm`；纯主题不需要 entry。包校验拒绝路径穿越、链接、重复路径、ZIP64、过大条目及不支持的 ABI。安装容量、压缩/展开限制以架构规范为准。

```json
{
  "id": "example.timer",
  "name": "窗口计时",
  "version": "0.0.2",
  "protocol": 2,
  "abi": 2,
  "entry": "plugin.wasm",
  "permissions": ["read_state", "ui_status"],
  "commands": [{"id":"reset","title":"重置计时","context_menu":true}]
}
```

命令面板、快捷键与当前视口右键共用声明的命令；每插件最多 16 个右键项，菜单总共最多 32 个。右键命令不自动获得文件列表选择或额外权限。没有 `read_state` 时，命令事件的播放快照仍为空；拥有 `read_state` 时，只读 `PlaybackSnapshot` 还向后兼容地附带 `tracks`、`video_width`/`video_height`、`hwdec`、`subs_visible`/`sub_delay`、`fullscreen` 与 `ab_start`/`ab_end` 字段（私密流下不泄露外挂轨标题）。`control_playback` 另开放高阶安全指令：`SelectSubtitleTrack`、`SelectAudioTrack`、`ToggleSubtitles`、`SetSubtitleDelay`、`CycleAspect`、`TakeScreenshot`、`ToggleFullscreen`（已移除 `ActivatePreset`）。

**声明式 UI 槽位与多插件可见上限**：
- **侧栏与弹窗（`UiSidebar` / `UiModal`）**：共用 `Widget` 控件树（含支持可选远端缩略图 `thumbnail: Option<RemoteResource>` 的 `ListItem`——需同时声明 `net_http` 与 `ui_sidebar`/`ui_modal`，经宿主 URL/头校验后复用共享 LRU 缩略图缓存与 `Ledger` 租约并在禁用/卸载/重载时自动失效；支持点击与左键连续拖拽且带吸附去重的 `Slider`；二次域名确认打开的 `Link`；通用 `PixelGrid` 矩阵网格）与 `ViewTimer`（`1_000..=300_000 ms` 视图级定时回调，适用于二维码状态轮询或看板刷新）。侧栏仅在存在活跃插件面板时显示「插件」标签，最后一个面板移除时自动切回「文件」。
- **底栏状态与工具栏槽位（`UiStatus` / `UiToolbar`）**：多插件并发时，宿主对底栏可见数量强制封顶——`UiStatus` 最多同时显示 **2** 枚（超出合并为 `+N` 提示），`UiToolbar` 最多同时显示 **4** 枚（超出自动收纳至 `+N` 溢出按钮打开的 `PluginOverflow` 浮层），且所有槽位元素 ID 均绑定 `plugin_id` 消除跨插件错位。
- **视口叠层（`UiOverlay` / `TimedOverlay`）**：`OverlayNode::Line` 支持任意角度斜线绘制；大面积 `OverlayNode::Box`（`w * h > 0.65` 且含填充色）自动将有效填充透明度封顶至 `≤ 0.75` 以防遮死画面；`OverlayNode::Button` 坐标钳位在 `x ∈ [0.02, 0.94]`、`y ∈ [0.02, 0.92]` 防贴边裁切；`TimedOverlay` 矢量节点在全视口归一化 `[0..1]` 坐标系内直接渲染，消除外层叠加偏移。

**纯声明式与运行期主题契约（`UiThemeSpec`）**：
- 插件仅通过 `Manifest.theme` 或运行期 `HostCommand::SetTheme { theme: Option<Box<UiThemeSpec>> }` 声明纯视觉皮肤，包含明暗极性 `mode`、22 项组件级配色与显式危警示色 `danger`（`#RRGGBB` / `#RRGGBBAA`）、栏高/行高/圆角/密度、`ui_font`/`mono_font` 字体提示、大小写不敏感校验的静态安全子集 `<svg>...</svg>` 图标覆盖，以及可选 `preferred_chrome_style`（`standard` / `floating` / `dual_row`）界面样式建议。已移除 `UiThemeSpec.border_width`、`Manifest.chrome`、`ChromeLayoutSpec` 与 `ShellLayoutSpec`；纯声明式主题包无须 `entry`，清单校验要求 `entry` 与 `theme` 至少存在其一。
- **权限与单一优先级**：选用或动态覆写主题均须已授予 `ui_theme`（`Capability::UiTheme`）权限——未授权插件在「设置 → 外观」中被过滤，宿主对未授权 `select_theme` 返回 `Err(ErrorCode::Denied)` 并提示错误。界面样式遵循唯一优先级 `用户显式选择 > 活跃主题 preferred_chrome_style > Standard`，宿主永久保留不可变锚点（左上 `SidebarToggle`、右上 `Settings`）、`⌘⌥⇧R`/`Ctrl+Alt+Shift+R` 恢复默认外观、全局 `ThemeFonts` 渲染管线及分层对比度与保色相护栏（`text`/`text_muted` ≥ 4.5、`text_dim` ≥ 3.0、`text_faint` ≥ 1.8 且亮度单调；`accent`/`danger` 保色相搜索 ≥ 3.0；`dock_bg` 与 `overlay` 保留半透明，仅过低透明度钳位至 ≥ 0.85）。
- **3 态运行期 `SetTheme` 语义**：`HostCommand::SetTheme` 受 500ms 限流，并在宿主内按 `Manifest` / `Runtime` / `Cleared` 三态管理——初始生效静态 `Manifest`；`SetTheme { theme: Some(spec) }` 切换为 `Runtime` 覆盖；`SetTheme { theme: None }` 进入 `Cleared` 彻底清空（不回滚到 `manifest.theme`）；仅在插件重绑或重载时恢复 `Manifest`。非当前选中主题的插件发送 `SetTheme` 仅更新自身槽位，不置脏也不触发主窗口重绘。

插件可无需额外权限发送 `HostCommand::Log { level, message }`，由宿主统一 20 条/秒限流、脱敏后写入结构化日志及每插件 64 条诊断环形缓冲（超限丢弃记入 `dropped_logs`），与 `GuestError`、命令校验失败、Wasm trap 和实时 `Ledger` 配额一并呈现在插件诊断抽屉中。

## 3. 运行时、ABI 与异步生命周期

每个安装身份共享一个 ControlStore；宿主按窗口封装事件，最多四个活跃窗口。窗口共享同一插件内存，不是不同插件之间的隔离边界。每路需要 Guest 读取的播放会话有独立 StreamStore，共享已编译 Module；目录或配置等待不占播放 Store。

控制面采用有界、严格 JSON；宿主导入 `host_submit` 立即返回请求 ID，后台完成以事件交付。回调不能阻塞等待网络或用户。64 位 ID/长度以十进制字符串编码，`u64(ptr,len)` 为高 32 位指针、低 32 位长度。消息上限 64 KiB、单次 Blob 1 MiB，错误表及导出签名见 [ABI 规范](PLUGIN_V2_ARCHITECTURE.md#4-abi-v2控制编码字节与所有权)。

Guest 输出和 Blob 需遵循转移/关闭约定；任何跨 Guest 调用保存 `Memory` 借用的实现都不符合契约。`memory.grow` 后必须重新取得范围。短读、EOF、取消各有明确返回值，不能把空缓冲当作未完成轮询。SDK 负责基础编解码与内存交接，但业务请求和资源仍须正确结束。

请求、窗口、媒体、seek、流上下文分别有作用域与代次。普通 seek 取消旧流读取，保留同窗口的目录/配置请求；切集或关闭撤销媒体作用域。晚到结果在交付和应用前复核；取消中的作业仍占账本，直到实际退出。Epoch 是执行中断的墙钟机制，不能代替宿主 I/O 超时与取消。

## 4. 网络、登录和文件权限

网络同时需要传输能力（`net_http`/`net_ws`/`net_tcp`）与目的地授权（`net_hosts` 或 `net_public`）。`net_public` 仅允许公网，不自动允许私网。初始请求、每次重定向、DNS 解析后实际连接及宿主代发流/字幕/缩略图都使用所属插件的策略；公网请求不能借 NAS 授权跳进内网。

NAS 等私有服务经宿主确认具体 Origin 与地址集合。HTTP 明文凭据另行确认，DNS 改变不能悄悄扩大授权。跨源时剥离敏感头；凭据、Cookie、OAuth state/PKCE 均受各自作用域、配额和期限约束。插件表单和域名匹配声明本身不算授权。

`read_state` 仅授予播放快照及当前授权媒体指纹（`HashCurrentMedia`），不授予任意文件读取。`annotations` 仅操作用户选定媒体的应用标记；私有临时产物（`ArtifactBegin` / `ArtifactWrite` / `ArtifactRead`）受配额目录隔离，仅作为惰性数据句柄使用。

## 5. 三种流源与媒体增强

| 流源 | 约定 |
|---|---|
| DirectHttp | 宿主拉取授权 HTTP 流（含远端 HLS 自动重写），校验备用表示与范围语义，可附独立音轨 |
| RandomAccess | Guest 根据 offset/len 提供有界字节，宿主处理 Range/HEAD/EOF |
| VirtualManifest | 结构化 `VirtualHls`；宿主生成仅含本会话能力 URL 的清单 |

原始 `.m3u8` 不能直接交给 libmpv；不支持的标签/格式明确失败，不回退未经清洗文本。会话令牌支持合法的重复 Range，不能跨会话复用。插件只负责字节和元数据，实际解复用、解码和硬件加速依赖媒体库与驱动。

`media_enhance` 允许受限字幕、音轨、监看 LUT 与时间轴元数据。时间轴包含最多 1,000 个章节、256 个热力区间、64 个跳过区间；区间有序、不重叠，最多覆盖 7 天。跳过是用户点击操作，不会因提交元数据自动 seek。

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

最后一个命令校验嵌入包并在实际宿主进程执行 JIT/实例化/回调，输出 JSON；不启动 UI 或读取用户插件。CI 在 Windows、macOS Intel/ARM 上运行真实 Guest；发布脚本对签名后的实际产物重复执行冒烟检查。配置了流水线不等于平台已验证，详见实施证据与 [总 issue #2](https://github.com/Alpenl/iris/issues/2)。
