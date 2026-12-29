# 插件工作台与宿主验收记录

> [!NOTE]
> **历史验收归档**：本文记录 2026-12-15 `gpui-0.3.0` 候选分支期间针对 Issue #269 的阶段性验收状态与结论；该分支已合入 `main` 并自 `v0.0.43`（API `0.0.3`）持续发版至 `v0.0.56`（API `0.1.0` → `0.1.1`，兼容 `0.0.3` / `0.1.0`；`iris-api` 与 `iris-plugin-sdk` 三版均已发布至 crates.io，`0.1.1` 见 [run 50814710353](https://github.com/Alpenl/iris/actions/runs/50814710353)）。后续双平台复测与 2026-12-22 Issue #269 关闭条件修订同步见 [15-platform-verification.md](15-platform-verification.md)（§9–§10）及文末状态同步；现行架构、插件契约与日常测试基线以 [ARCHITECTURE.md](../ARCHITECTURE.md)、[PLUGINS.md](../PLUGINS.md) 与 [TESTING.md](../TESTING.md) 为准。

2026-12-15 · `gpui-0.3.0` · [#269 原始关闭条件](https://github.com/Alpenl/iris/issues/269) · [当前插件规范](../PLUGINS.md)

**后续验证**　[双平台实测与剩余项目](15-platform-verification.md)更新了下文的待验收项，包含 Windows 桌面、同机对照、原生进度调节、双源视频和字幕验证。下文保留各轮验证当时的状态。

**审查结论**　保留候选分支，暂缓冻结公共契约、替换默认基线和关闭 #269。验收顺序沿用 Issue 的七项条件。每项都区分自动化、桌面实测和剩余风险。计划中的《最小契约》§1–7、§8–11、§12–15 分别对应下文 4、5、6，§16–18 适用于所有场景。恢复路径另按《安全启动与恢复》和第二轮审查复核。

## 1. 默认播放器基线

[同机发布构建对照及逐次样本](13-gpui-performance.md)把迁移和工作台实现分开测量。进程可查询、mpv 参数可读、截图出现视频和显示器真正呈现是不同时间点。[第二轮对照](14-performance-followup.md)记录了播放会话初始化与界面启动重叠、鼠标切换到键盘时的同步绘制，以及 macOS 分发副本的精简结果。首帧及输入目前只有软件观测值。窗口、照片、插件和真实 mpv 控件另有下文的 macOS 实窗证据。

**待验收**　Windows 同机发布构建、原生视频合成和窗口交互，两端 GPU 呈现、端到端输入、安装包体积及未解释的性能变化。通过编译不能解除切换限制。

## 2. 安全启动、恢复与宿主生命周期

- [启动健康记录](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/safe_mode.rs)、[单实例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/instance.rs)、[应用恢复测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/tests/wave3.rs)覆盖连续两次启动失败、损坏记录保护、禁用及重启。测试只释放自己持有的文件锁或命名互斥量，避免 Windows 并发用例相互解锁。
- [宿主测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/tests/lifecycle_and_safe_mode.rs)检查只读清点与普通执行路径隔离。安全模式下不启动普通 Hub、执行会话、Wasm 或插件 I/O。归因不足时不能自动停用任意插件。重建视图不得重发播放、字幕发送等一次性操作。
- macOS 临时配置启动 `--safe-mode`，同配置普通进程返回 1，重复安全模式请求返回 0，原窗口仍可查询。退出后用相同配置正常重新打开。另见下表的零执行计数。

**待验收**　两端真实 Shift 启动和连续失败后的系统弹窗，Windows 已有实例、禁用后重启、退出与锁交接。需要记录最终窗口、后台请求和原始损坏文件是否保留。

## 3. 按需激活与授权

本窗默认关闭自动唤醒。用户可为符合条件的 Wasm 插件选择视频、音频或照片。授权绑定会话、安装身份和包摘要，启用状态、故障、换包与排队后身份变化都要复查。该选择只改变唤醒时机，不增加权限、不冒充用户手势。关闭唤醒不会强制销毁正在服务的实例。见[设置入口](https://github.com/Alpenl/iris/blob/fc17161bf900f61d802df192e87cee15b03d15cb/crates/iris/src/ui/settings/plugins.rs#L1255-L1286)和[宿主派发](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/dispatch.rs)。

macOS 在 `36183366` 的隔离观测构建中读取生命周期计数。用独立配置安装 50 个有效的空操作 Wasm 包，打开真实 PNG 和菜单。授权调用与设置界面相同的方法，未模拟勾选动作。观测命令只存在于本次临时构建。

| 场景 | 发现数量 | 编译 | 实例化 | 来宾入口调用 |
|---|---:|---:|---:|---:|
| 无用户插件，含两个内置包 | 2 | 0 | 0 | 0 |
| 50 个无关包与两个内置包 | 52 | 0 | 0 | 0 |
| 只允许 sample.auto02 命中照片 | 52 | 1 | 1 | 3 |
| 重开后未授权 | 52 | 0 | 0 | 0 |
| 安全模式 | 0 | 0 | 0 | 0 |

[生命周期套件](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/tests/lifecycle_and_safe_mode.rs)另测双窗并发启动合并、类型不符、旧摘要与撤权、流和增强依赖、待机、模块缓存与回收。修复了连续被动通知掩盖空闲的问题。派发前复用[同一依赖判断](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/worker.rs)，保留任务、授权和待处理工作保护。待机用例本机连续通过 8 次。

**待验收**　真实双窗长时间供流、续签、取消、换包和末窗退出的组合场景。上表为短时计数，不能推断长时间内存上限。

## 4. 琥珀唱盘与真实播放

[真实播放回归脚本](../../scripts/test-window-interactions.py)使用 100 秒媒体，经 GPUI 输入和真实 mpv 属性核对[绘制与命中](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/canvas.rs)、[焦点与键盘](https://github.com/Alpenl/iris/blob/fc17161bf900f61d802df192e87cee15b03d15cb/crates/iris/src/ui/workbench_view/layout.rs)及[工作台状态](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/custom_workbench.rs)。

- 环内空白点击无跳转。按下 20%，拖到 50% 仅预览，在 75% 松手只提交一次，mpv 实际落点约 75 秒。修复前使用了最后一次移动位置。
- 右方向键步进 5 秒，Tab 和 Shift+Tab 移出再返回，左方向键退回 5 秒。合计三次提交，无全局快捷键重复触发。另测中心按钮、空格暂停和恢复、上下键步进与弧形缺口。
- Esc、改变窗口大小、退出工作台分别取消拖动，随后释放鼠标均不再提交。无视频视口的工作台仍可取得焦点。

**待验收**　真实 VoiceOver 与 Windows 讲述人的角色、值、调节和焦点恢复。增强中断、旧节点失效后基础控件在两端仍可操作，需留端到端记录。键盘和进程内辅助功能动作不能证明实际播报。

## 5. 双窗、关联窗与资源归属

macOS 实窗使用两个独立暂停位置。A 在 1000×672 进入琥珀唱盘，临时缩为 680×360。此时创建 B，进入深海影院。修复前 B 继承 A 的临时尺寸。[窗口管理](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager.rs)现在按 A 进入工作台前的正常尺寸决定新窗口大小。

| 操作 | A | B | 总窗数 |
|---|---|---|---:|
| B 打开 | 唱盘 680×360，4 秒 | 影院 1000×672，15 秒 | 2 |
| A 缩至宽 559，重复请求两次歌词 | 唱盘 559×412，4 秒 | 影院不变 | 3 |
| A 退出工作台 | 恢复 1000×672，4 秒 | 影院不变 | 2 |
| B 关闭 | 普通窗口，4 秒 | 关闭 | 1 |

本轮 [UI 脚本](../../scripts/plugin-ui-harness.py)的 132 组界面组合全部通过，隐藏面板观察期根视图绘制计数 334 → 334。两窗试验使用同一内置显示器。仍需在实机覆盖运行中切换、隐藏、图标包更换与旧地址失效、共享偏好和本窗覆盖的组合，跨 DPI、全屏、拔屏、恢复与退出时记录视口和资源归属。

## 6. 多插件影院

### 目录、动作与 WebDAV

- [目录状态测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/catalog_visits.rs)使用 10,000 条确定数据，在宽 1140 与 564 间从 6 列切到 3 列，检查焦点恢复、分页游标不前进、最多两页重查、独立标签页和同名对象来源隔离。双击播放合并请求，重访历史不重放操作。这里测的是模型，未把 10,000 个卡片同时画到屏幕上。
- [操作菜单与字幕确认](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs)要求用户明确选择条目动作。确认时复核工作台、访问、包摘要、来源、对象和候选项，任一变化均拒绝旧选择。
- [官方 WebDAV 集成测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/tests/support/official_webdav.rs)用真实 Wasm、回环 HTTP 和合成 XML。正常目录一次 PROPFIND、共 79 页，顺序与条数一致。10,001 项明确返回 `QuotaExceeded`，定位到 `base_path`，之后仍能读取普通目录。XML、节点数及缓存字节各有独立上限，长名称可能更早触发限制。
- [目录解析](../../crates/iris-plugin-webdav/src/protocol.rs)减少逐项 URL 解析和临时分配，保留直接子项、路径分隔符和来源校验。[边界测试](../../crates/iris-plugin-webdav/src/tests.rs)覆盖路径与 URI 的不同写法。原有 2 秒回调预算保持不变。隔离计时下，单次万条回调从约 1,031 ms 降到 529 ms，但 [Intel Mac](https://github.com/Alpenl/iris/actions/runs/49453921906/job/152234462889) 上读完 79 页后仍在超限场景遇到超时。后续仅对含百分号的路径段执行解码，统一去除查询和片段，按路径实际长度分配字符串，按响应数预留有上限的去重空间。仅降低分配开销仍不足以稳定通过 [Intel 回归](https://github.com/Alpenl/iris/actions/runs/49457756488/job/152247357030)。

[浏览](../../crates/iris-plugin-webdav/src/browse.rs)与[连接测试](../../crates/iris-plugin-webdav/src/probe.rs)共用一个增量解析器，单次读取上限 64 KiB。仅插件依赖 xmlparser 来识别完整的一级子元素边界，roxmltree 继续校验命名空间、实体、标签匹配及 DTD 禁令。分块保留根标签和未完成的后缀，跨批累计 16 MiB、131,072 节点和 10,000 项上限，统一去重。最终收到真实结束标签并验证完整响应后才排序和交付。测试覆盖逐字节切分 UTF-8、注释、CDATA、同名元素、损坏后缀和跨批超限。极大单个元素仍可能触及单回调限制。

M4 上交替运行普通和万条回环用例各三次。用 `/usr/bin/time -l` 直接测同一集成测试二进制的进程峰值，未计 cargo 编译。分页含宿主轮询，大目录测试进程包含宿主、回环服务器、Wasm 及超限场景。

| 内嵌包所在提交 | 首页中位数 | 79 页中位数 | 大目录峰值 RSS 中位数 | 普通用例峰值 RSS 中位数 |
|---|---:|---:|---:|---:|
| 7d6defbc | 559 ms | 2.502 秒 | 80.83 MiB | 72.98 MiB |
| 7e9c6948 | 426 ms | 2.345 秒 | 81.30 MiB | 73.56 MiB |
| 2309ed77 | 548 ms | 2.477 秒 | 78.70 MiB | 74.33 MiB |

最终包三次首页为 531、548、550 ms，比上一个版本的中位数多 122 ms。隔离观测构建按 `instance.invoke` 单次计时，最终标准包的万条正常目录主要解析回调约 34–50 ms，超限目录最慢约 103 ms。分块以额外扫描换取单次回调更短和更低的进程峰值，时间限制与容量上限均未放宽。

**待验收**　真实只读 WebDAV 库的网络与服务端延迟、峰值内存、游标失效后的两页重查和用户可见的唤醒时间。实窗还需组合两种来源、字幕协作与主视口，观察播放期间的交互。

### 字幕授权

宿主列出提供方和目的地。只有唯一可用路线时才预选，用户明确选择目标语言并确认。发送前复核工作台、播放会话、轨道版本和已确认内容。宿主代理模式下不向来宾新增目的地传参，实际请求与授权不符即拒绝，不能将请求转发给另一地址。多目的地插件需要自己构造匹配的请求。

[字幕回环测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/tests/subtitle_transfer_e2e.rs)使用合成字幕，授权 A 只收到一次，B 为零，错误代际未发出请求，重复使用授权未产生第二次发送。普通跳转后仍能挂载一次，撤权、换轨、关闭工作台、更换媒体、摘要变化和重放均拒绝挂载。本轮没有把真实字幕发到外部服务。

## 7. 工具、归档和发布边界

在同一批归档上执行宿主 `iris --check-plugin-archive`、解包后的 SDK `validate-manifest --dir` 以及 `scripts/iris-plugin.py check --require-verified --validator …`。只有官方包使用 `--allow-official`。三条路径的通过或拒绝判断均一致，错误码取自宿主。SDK 只检查解包内容，压缩包格式另由 CLI 与宿主负责。

| 样本 | 数量 | 结果 |
|---|---:|---|
| 当前示例与内置包 | 11 + 2 | 通过 |
| [v0.0.42](https://github.com/Alpenl/iris/releases/tag/v0.0.42) 原始内置包，核对索引摘要，API 0.0.2 | 2 | Unsupported |
| 设置命令悬空、字幕翻译与普通 HTTP 权限冲突、300 条命令 | 3 | InvalidArgument |

当前 API 和 SDK 沿用分支的 0.0.3。WebDAV 升至 0.1.1，[固定 Linux 环境重建](https://github.com/Alpenl/iris/actions/runs/49460269260)后核对产物 SHA-256，Guides 逐字节相同，更新 [WebDAV 与索引](../../Resources/Plugins/index.json)。未发布 crate 或安装包。旧包明确拒绝，版本切换前须告知作者重新构建，并核对发布范围。18 份样本的对照是本机记录，CI 覆盖仓库已登记的测试与官方包校验。

## 复核与决策

[代码提交 2309ed77](https://github.com/Alpenl/iris/commit/2309ed773635908623a88e46457c98b1d877547b) 在 macOS 上通过边界门禁、格式、严格 Clippy 和工作区测试，1,355 项通过，0 失败，21 项默认忽略。另显式运行其中 5 项官方包集成测试，并在 7d6defbc 上单独复测 1 项来宾并发测试。来宾死循环和控制 I/O 未阻断四路流读取。计数不与默认套件相加。

```sh
python3 -B scripts/check-project.py
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings
cargo test --locked --workspace
python3 -B scripts/build-official-plugins.py --check --output Resources/Plugins
IRIS_V2_WEBDAV_PACKAGE="$PWD/Resources/Plugins/iris.webdav.irisplugin" \
IRIS_V2_GUIDES_PACKAGE="$PWD/Resources/Plugins/iris.guides.irisplugin" \
  cargo test --locked -p iris-plugin-host --test plugin_v2_official -- --ignored --nocapture
cargo build --locked -p iris --features devtools
# 将下行参数替换为本机打包后的琥珀唱盘示例路径
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --workbench-dial example.amber-dial.irisplugin
```

[Windows 打包检查的首次失败](https://github.com/Alpenl/iris/actions/runs/49453921906/job/152234462846)暴露出无障碍组件的系统依赖漏项。AccessKit 调用 [UiaReturnRawElementProvider](https://learn.microsoft.com/en-us/windows/win32/api/uiautomationcoreapi/nf-uiautomationcoreapi-uiareturnrawelementprovider)，对应 Windows 的 UIAutomationCore.dll。[0fb3686c](https://github.com/Alpenl/iris/commit/0fb3686cea0f8372eb24f878140708aecc4833f9) 只改[发布检查](../../scripts/release/package.py)和[测试](../../scripts/test_package.py)。同名未验证的 SDK 副本、近似名称和带目录的名称仍被拒绝。7 项打包安全测试通过。

[2309ed77 的 Checks](https://github.com/Alpenl/iris/actions/runs/49460877870) 最终通过。按提交摘要核对了每个平台的运行产物。首次 Intel 任务在编译阶段达到 CI 的 15 分钟限制，原运行只重试了失败项。插件的 2 秒回调限制未改。

| 平台 | 有效证据 | 范围限制 |
|---|---|---|
| [macOS ARM64](https://github.com/Alpenl/iris/actions/runs/49460877870/job/152257943752) | 工作区、插件运行时、严格 Clippy、release 检查通过 | 托管机缺少加速 OpenGL 3.2，照片桌面探测为 blocked。实窗记录来自本地 M4 |
| [macOS Intel](https://github.com/Alpenl/iris/actions/runs/49460877870/job/152266015233) | 第二次尝试的工作区及插件运行时通过，日志确认万条分页和超限恢复用例实际执行成功 | 同样缺少加速 OpenGL 3.2。该平台的工作流跳过 Clippy 和 release 检查 |
| [Windows x64](https://github.com/Alpenl/iris/actions/runs/49460877870/job/152257943831) | 工作区、插件运行时、DLL 导入、严格 Clippy、release 检查通过。托管桌面有 9 份通过的照片测试记录，涵盖筛选、管线、矩阵、详情、阅读、预览、动画、图库和传输 | 不涵盖原生安全恢复、工作台读屏、视频合成或显示器热拔插 |

该次手动运行跳过独立的 advisories 任务。通过上述检查只说明所列场景已验收。

**架构取舍**　继续由插件作者定义布局和业务，宿主负责窗口、权限、输入、播放和数据交付。没有为自动化加入宿主规则编辑器，也没有开放任意网络或原生视图接口。优先把剩余实机证据补到各自条件下。发现未解释的退化时保留原基线，改动验收范围须先在 Issue 中明确记录。

## 2026-12-22 状态同步

- **合入与发版**：`gpui-0.3.0` 与工作台首版契约已合入 `main`，自 `v0.0.43`（API `0.0.3`）演进至 `v0.0.56`（API `0.1.0` → `0.1.1`，兼容冻结的 `0.0.3` / `0.1.0`）；`iris-api` 与 `iris-plugin-sdk` `0.0.3` / `0.1.0` / `0.1.1` 均已发布至 crates.io（`0.1.1` 发布与独立消费者验证见 [run 50814710353](https://github.com/Alpenl/iris/actions/runs/50814710353)），首版工作台公开字段已在 `0.1.1` 上定型。
- **关闭条件修订（`AGENTS.md` §1.6）**：Issue [#269](https://github.com/Alpenl/iris/issues/269) 已于 2026-12-22 明确修订范围——条件 1 收口为已发版双端软件基线（残留启动/首键微小软件差值明确接受为非阻断）；将插件自定义字体隔离、RTL 布局与 CLI watch/模拟面板拆入 [#315](https://github.com/Alpenl/iris/issues/315)，将硬件仪器级输入到屏幕延迟测量与 Intel Mac 实机桌面验收拆入 [#316](https://github.com/Alpenl/iris/issues/316)。
- **后续实测与剩余缺口**：2026-12-21 与 2026-12-22 双平台实测、已发布 Windows `v0.0.56` 发布包核验及本地 `main`（`0ccc7a5d`，待推送与 CI）契约三实窗字幕/组件槽回归见 [15-platform-verification.md](15-platform-verification.md)（§9–§10）；Issue #269 仍保持开放，待补齐双端物理 Shift、macOS 正式包完整恢复流程、真实 VoiceOver 与人工 Windows 讲述人、物理拔屏重连、macOS 外接屏/非活动空间与实窗图标包热换/覆盖组合，以及真实远程只读 WebDAV 服务（含外部凭据自然过期）。
