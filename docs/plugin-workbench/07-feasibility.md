# 工作台可行性验证与 GPUI 升级评估

2026-12-14 · 第一轮 · Iris `35c1f80ff944` · macOS 27.2.1 / Apple Silicon · Rust 1.100.0

**GPUI 0.3.0 是下一阶段重构的候选基础。先单独验证默认播放器升级，达到验收条件后再接入工作台。** 正式工程仍执行[决议 2.1](../DECISIONS.md)，精确锁定 0.2.2。本文记录实验和升级建议，未变更该决议、插件协议、SDK 或正式依赖。

**后续证据**　基础进度环所需的路径绘制在 0.2.2 已有。0.3.0 的原生辅助功能动作、原生视图嵌入和定时 SVG 已在 macOS 分别跑通。连续运行出现过采样尺寸异常，真实读屏、Windows 和完整播放器尚未验收。详见[专项实验与限制](09-gpui-macos.md)及[第二轮审查复核](10-review-check.md)。下表仅列首轮结果。

| [最小契约 §18](06-minimal-contracts.md) | 本轮得到的证据 | 还不能开放的部分 |
| --- | --- | --- |
| 原生退路与性能 | 现有调试程序在插件目录不可用时能进入本地照片状态并退出。记录了五次普通启动 | 显式安全启动、原生管理、无关 Wasm 零启动、正式构建性能及 Windows 均待验证 |
| 进度环 | 0.3.0 实窗绘制路径，注入指针和按键，检查预览、提交和取消 | 实际解码与跳转、完整手势、读屏、作者 JSON 装载 |
| 两个窗口 | 两窗同时异步创建，各自持有独立进度环。现有资源加载器可复现旧地址读到新图标 | 跨窗共享规则、独立外观、资源生命周期、视频合成、关联窗和故障恢复 |
| 多插件影院与归档 | 本轮未测 | 按契约 §15–18 验证，不从绘制结果推断权限或服务可用性 |

## 1. 版本依据与升级方式

Zed 在[官方公告](https://zed.dev/blog/gpui-own-repository)中说明 GPUI 已迁到[独立仓库](https://github.com/zed-industries/gpui)，Zed 继续维护核心。此次核对的 [crates.io 发布版](https://crates.io/crates/gpui/0.3.0)是 **0.3.0**，发布于 2026-12-09 17:39 UTC，即新加坡时间 12 月 10 日 01:39。`gpui` 和 `gpui_platform` 包内的源码提交均与 [v0.3.0 标签](https://github.com/zed-industries/gpui/tree/v0.3.0)一致，短提交号为 `531fd5df2f7f`。本次下载的 `gpui` 包 SHA-256 与 Cargo 索引一致。

截至 12 月 14 日，主干已合入 [SVG 依赖更新](https://github.com/zed-industries/gpui/commit/f797b64ac943b492604dd169a34f38c58a6c3ee7)和[迁移说明整理](https://github.com/zed-industries/gpui/commit/7717f5aa73b1d4f0b39bc0c61b05ef2ed82a7da4)。这些提交晚于本次发布。官方 [README](https://github.com/zed-industries/gpui/blob/v0.3.0/README.md) 明示仍在 1.0 之前，发布可能破坏 API，跟随稳定版 Rust，不保证最低 Rust 版本。本轮未找到 0.3 系列的长期支持期限或补丁回移承诺。

**建议持续跟进正式发布，每次只维护一个生产版本。**

- 每月检查一次正式包、标签和[迁移说明](https://github.com/zed-industries/gpui/blob/main/release_notes/README.md)。遇到影响 Iris 的崩溃、输入、渲染或安全问题立即评估。当月无新发布就不动锁文件。此处是建议，未配置定时任务。
- 每个候选都先在独立目录验证。核心与平台包使用该发布配套的精确版本，保留锁文件，检查实际启用的目标特性和 Rust 工具链。补丁版也跑回归。候选出现回归就保留已验收版本，记录阻塞条件，下一次复查。
- 若官方建立 LTS，核对具体分支、维护截止日、修复范围及 macOS / Windows 覆盖。能满足播放器需求时优先跟随受支持分支，及时验证补丁，提前验证下个支持分支。未发布的主干仅用于定位问题。
- 工作台只向作者描述几何、语义、动作和资源。GPUI 对象、窗口句柄、回调与 AccessKit 节点留在 `crates/iris`。升级不要求插件作者跟随 UI 框架编译，也无需新增通用渲染框架、第二套组件库或旧版兼容路径。

## 2. 将当前 Iris 换到 0.3.0 会发生什么

对同一份源码做临时复制。候选仅把根清单中的 `gpui` 换成 `=0.3.0`，加入同版 `gpui_platform`，两者均关闭直接依赖的默认特性。将 [iris 清单](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/Cargo.toml)中的 `font-kit`、`runtime_shaders` 移到平台包，把[程序入口](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/main.rs)改为 `gpui_platform::application()` 并移除旧导入。其余源码不改。在副本内重新解析依赖，两次都用 `CARGO_INCREMENTAL=0 cargo check --locked -p iris --message-format=short`，候选开 3 个编译任务，对照因磁盘空间限制以 2 个任务续跑。范围限 macOS 默认开发配置。

| 检查 | 结果 |
| --- | --- |
| 0.2.2 与原锁文件 | 通过。Cargo 提示 `block 0.1.6` 和 `proc-macro-error2 2.0.1` 有未来 Rust 版本不兼容的警告 |
| 0.3.0 与候选锁文件 | 依赖和下层 crate 进入检查，最终 `iris` 二进制目标失败。97 条错误分布在 28 个文件，56 条为 E0061 参数数量变化。含连带诊断，不能按 97 个独立缺陷估算工时 |

最值得先解决的是窗口生存期。其余不少调用可以机械调整，但编译通过只能说明类型匹配。

| 影响面 | 已观察到的变化 | 迁移时怎样判定可用 |
| --- | --- | --- |
| [窗口管理](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager.rs) | [新版开窗](https://github.com/zed-industries/gpui/blob/v0.3.0/crates/gpui/src/app.rs#L1768)返回任务。当前 `open_window_inner` 同步创建会话、取得句柄、登记窗口，再返回 ID。异步上下文更新与关窗回调签名也有变化 | 发起时标记正在打开，完成时核对请求仍有效，成功才登记。失败、退出、取消都释放预留和会话。连续打开两个不同文件、连点同一辅助窗、启动中退出各测一次。等待期间不重复建会话，不遗留孤窗 |
| [按键](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs)、焦点与菜单 | 动态键名不能再借给静态 `Keystroke::parse`。[上游解析入口](https://github.com/zed-industries/gpui/blob/v0.3.0/crates/gpui/src/platform/keystroke.rs#L120)提供 `parse_with_os`。焦点移动需要上下文，菜单须明确禁用状态 | 核对用户改键、两端 `secondary-`、IME、焦点回退、禁用项和 Esc。一次按键只能触发一个动作 |
| [文字省略](https://github.com/Alpenl/iris/blob/35c1f80ff9442a1125f4d7657c8439171f0b80ac/crates/iris/src/ui/kit/ellipsis.rs#L36-L43)、[输入框](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/text_field.rs)、[插件覆盖层](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_runtime/overlay.rs) | 换行、截断、文字区段及绘制参数变化，`IntoElement` 实现冲突 | 中英混排、组合输入、长标题、高 DPI、截断及选区按实际像素和命中验收 |
| 滚动、指针与列表 | 滚动偏移由尺寸变为点，列表句柄借用变化，滚轮接口出现弃用警告，原隐藏光标枚举项不可用 | 触控板和鼠标分别测。确认拖动不穿透、长列表定位正确、视频空闲隐藏光标只影响目标窗口 |

另外有两个编译检查覆盖不到的风险。macOS [视频层](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/video/mac.rs)依赖 NSView 层级与透明合成。Windows [视频层](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/video/windows.rs)依赖同一 HWND 上的 D3D11 与 DirectComposition。分别验证播放、暂停、缩放、全屏、跨屏、照片切视频、窗口关闭和图形资源恢复。重新核对[决议 2.4](../DECISIONS.md)中关于旧 Objective-C 依赖的理由，不能由框架升版直接推出 Iris 也应同时替换原生桥接。

## 3. 双窗进度环实验

[实验源码](../../scripts/probes/gpui_workbench.rs)独立于工作区。启动两个 GPUI 原生窗口，各自持有独立控件状态。通过 `Window::dispatch_event` 和 `dispatch_keystroke` 注入事件，等到画布的绘制回调记录实际传入的进度。只把跳转意图追加到本窗列表，播放事实固定为 80 秒，允许各组输入独立复用同一初值。

| 固定输入 | 连续三次运行的结果 |
| --- | --- |
| 同一轮发起两次开窗请求 | 两个不同窗口 ID，均绘制了 80 秒状态 |
| A 从右侧按下，拖至顶部 (120, 24) | 松开前 A 绘制 120 秒，B 保持 80 秒。A 的跳转列表为空 |
| 在顶部松开两次，随后点击右侧 (216, 120) 和缺口 (120, 216) | A 的列表依次为 120、200，重复释放和缺口都没有额外提交 |
| 再按下顶部，Esc 取消后松开，按一次右方向键 | A 最终为 `[120, 200, 85]`，B 为空。两窗的临时值均已清除 |

**结果的边界**　验证了路径构造、GPUI 绘制回调、事件分发与窗口局部状态。两个窗口各自持有独立的 `Dial`，没有共享偏好、资源或供流。没有读回 GPU 像素。此实验固定画布尺寸与坐标原点，只做进度环。拖动仍限制在半径 82–110 内，进入缺口时保留上次值。[契约 §5](06-minimal-contracts.md#5-把一次拖动算清楚)要求的跨带拖动、端点锁定尚未验证。中央键、失焦和窗外捕获、媒体切换、遮挡时取消、mpv 回执与超时也需另测。后续要在真实音频上复核实际落点，不能直接复用[已有时间轴](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/controls/timeline.rs)按下时可能立即跳转的行为。

**无障碍**　0.3.0 提供[原生辅助功能接入](https://gpui.rs/docs/app/accessibility/)。实验已注册滑块角色、名称、范围、步长及增减动作。三次均为 `enabled=true, active=false`。读屏器未接入，没有验证实际树、系统调节回调、朗读顺序和焦点。下一轮用 VoiceOver 和 Windows 讲述人分别从 80 秒加一步，核对每次只提交 85 秒一次。

**绘制上限**　对照 [0.3.0 的 Window](https://github.com/zed-industries/gpui/blob/v0.3.0/crates/gpui/src/window.rs#L5672)，`paint_svg` 可传矩阵，`paint_image` 与 `paint_glyph` 没有同等参数，`ContentMask` 仍以矩形表示。此次只绘制路径。基础版保留静态彩色封面和直立文字。彩色封面旋转、文字旋转和任意形状裁剪保持未承诺，需另测实际效果、命中、帧时间与资源释放。

### 复跑方式

下列 macOS 命令仅用于在仓库根目录重建独立的 GPUI 0.3.0 进度环实验。该实验未纳入 CI，也未保留当时的传递依赖锁。后续专项实验的独立锁文件只对应其自身。需要可显示窗口的桌面和足够的构建空间。实验会自动开两窗并在断言通过后退出。初次解析会在临时目录生成独立锁文件，比较两次结果时保留该锁文件及工具链信息。本轮为节省磁盘，先由 Cargo 构建依赖，再由同一工具链的 rustc 直接链接该批产物运行源码。下列步骤未在当时逐字执行。

```sh
probe=$(mktemp -d)
mkdir "$probe/src"
cp scripts/probes/gpui_workbench.rs "$probe/src/main.rs"
cat > "$probe/Cargo.toml" <<'TOML'
[package]
name = "iris-gpui-probe"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
gpui = { version = "=0.3.0", default-features = false }
gpui_platform = { version = "=0.3.0", default-features = false, features = ["font-kit", "runtime_shaders"] }

[profile.dev]
debug = 0
incremental = false
TOML
cargo +1.100.0 run --manifest-path "$probe/Cargo.toml"
```

## 4. 按窗外观的两个前置约束

**共享偏好会同步到其他窗口。** 用仓库现有的调试程序创建 A、B 两窗。按稳定窗口 ID 确认 A 在查看照片、B 空闲。在 A 选用内置 daylight，切到 B 后也读到 daylight，两窗占用状态保持原样。这符合当前共享设置的设计。以后切换本窗工作台时，不能经过同一个共享主题写回入口。

**旧图标地址可读到新包的字节。** 在独立进程中直接编译本次源码的 [assets.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/assets.rs) 与 `iris-api`，链接 GPUI 0.3.0，依次调用 `set_theme_icon_overrides` 装入名称均为 `play`、内容分别带 A 和 B 标记的 SVG。每次用 `custom_icon_path("play")` 取得地址，通过 `AssetSource::load` 读取。结果如下。

| 请求时间 | 地址 | 读到的内容 |
| --- | --- | --- |
| 仅装入 A | `theme-icons/1/play.svg` | A |
| 再装入 B | `theme-icons/2/play.svg` | B |
| 用 A 的旧地址再读一次 | `theme-icons/1/play.svg` | **B** |

[主题同步](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_ctrl.rs)替换进程级图标表。加载时忽略路径中的版本，只查当前表内的文件名。此处直接测了加载器，未模拟 GPUI 缓存命中率或声称用户已看到错图。

建议由宿主按工作台实例和资源代次解析地址。仍持有合法引用时读回原内容，释放后旧地址失效，绝不回退到当前同名文件。相同资源可共享不可变字节。验收时让 A 连续重载两次，B 保持原样，最后再送达 A 的旧请求。退出后复核引用和内存是否释放。

## 5. 原生退路和启动观测

使用已有的 `target/debug/iris`（12 月 12 日产物，SHA-256 `d75e9d309b93f125e12cf6bac833ae44a595188b3a76867227947de8f18de93a`）和 [IrisHarnessSession](../../scripts/plugin-ui-harness.py)。该程序早于本次源码基线，缺少当前照片脚本要求的完整状态字段。以下数据只描述这个程序，不能用来宣称当前提交的首帧性能或比较两个 GPUI 版本。

- 每次使用新临时配置、独立控制端点、插件目录、日志和测试凭据库，隐私模式开启、自动更新关闭。由脚本生成 640 × 360 PNG。
- 用普通文件占据应为目录的 `plugins-v2` 路径。控制端看到一窗进入 `Photo`，已装插件列表为空，发送退出后进程返回 0，原文件字节未变。正常目录对照有 `iris.guides` 和 `iris.webdav` 两个内嵌插件，同样能进入 `Photo` 并退出。
- 另做五次正常目录启动。控制端连接后发出打开命令，轮询 `windows`，未就绪时等 10 ms。首次看到 `Photo` 后再等 1 秒采样 RSS，随后比较两秒内 `ui_json.renders` 的变化。未清系统缓存。

| 观测量 | 五次原始值 | 中位数 |
| --- | --- | --- |
| 启动进程前到观测到 Photo，ms | 840.2、554.0、543.8、549.4、543.5 | 549.4 |
| 发出打开命令到观测到 Photo，ms | 454.1、311.1、329.2、306.5、321.5 | 321.5 |
| 进程 RSS，MiB | 193.6、192.9、194.8、194.5、192.5 | 193.6 |
| 两秒内界面渲染计数增量 | 0、0、0、0、0 | 0 |

占用状态包含 IPC 与轮询耗时，不能说明画面已经上屏。渲染计数不反映 CPU 唤醒次数。损坏目录也不能充当无插件基线。

**仍有两项前置风险。**

1. [启动入口](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/main.rs)尚未实现[专题 07](01-product.md#07--性能故障隔离与恢复)确定的三种入口。[窗口初始化](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager.rs)会建立插件宿主与更新器，[宿主开窗](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/product.rs)还可能再建 Hub。应在启动文件转发和预设恢复前决定本次进程模式，验证后续开窗、恢复和更新都不会绕过选择。用损坏插件、已有实例、本地文件、原生管理和退出分别验收。不要用本次目录故障代替显式安全启动。
2. [扫描登记](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/jobs.rs)会把启用状态用于初始化 `restart`。[工作线程](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/worker.rs)有窗口后可以提交加载任务，同时加载上限为二。并发上限不能证明无关插件启动数为零。下一轮分别统计发现、读包、编译、Wasm 实例化和入口调用，区分内嵌插件与测试插件。使用同一正式配置测无插件和 50 个无关插件，排除恢复和授权后台任务后，要求无关实例化与入口调用均为零。

## 6. 下一步的通过条件

[安全启动、故障恢复与宿主生命周期](11-recovery.md)三轮设计已确认。先在现有插件行为不变的条件下对照默认播放器，再单独核对[生命周期验收条件](11-recovery.md#5-三轮设计的验收条件)，避免把按需激活的收益计入 GPUI 升级。

1. **单独验证依赖升级。** 在独立候选中先解决异步开窗与关闭，再改焦点、键位、文本、列表和绘制。复查工具链、依赖许可、编译警告、包体积和 [边界检查](../../scripts/check-project.py)。保留一套实现。若其间有新正式版，先读差异，按同一组实验选定一次迁移的目标版本。
2. **对照默认播放器。** 同一硬件、同一媒体和配置，比较 0.2.2 与候选正式构建。记录首次可见画面、输入到反馈、RSS、空闲唤醒、播放下溢。复跑 [控件、照片、视频及插件测试](../TESTING.md)，两端实测全屏、跨屏、双窗、原生视频层和辅助输入。单列专项实验的连续采样稳定性，采样尺寸与实际窗口不一致时该次不能通过。出现未解释的回归就暂缓切换。
3. **放开工作台前。** 完成安全启动和按需加载对照，消除旧图标地址串用。让进度环连接真实播放，再做双窗外观和视口，最后验证多插件影院。仅在相应验收通过后承诺作者能力。现阶段保持公开 API 未冻结。

---

[返回专题目录](README.md)　|　[上一篇 · 最小契约](06-minimal-contracts.md)
