# #338 工作台工具组合实施与验收记录

依据 [Issue 正文](https://github.com/Alpenl/iris/issues/338) 和[统一设计](https://github.com/Alpenl/iris/issues/338#issuecomment-7996580379)，实现首轮 0、1A、1B、2A、2B。原方案与历次审视保留为讨论记录。开发者使用[组件作者指南](../PLUGIN_COMPONENTS.md)。

验收基线为 `origin/main` 的 [93c2a5de](https://github.com/Alpenl/iris/commit/93c2a5de)，首轮双平台实窗测试使用[候选提交 8032a48d](https://github.com/Alpenl/iris/commit/8032a48d52b1ca77e847b94cd379395afec098df)。程序版本字段仍是 0.0.59，清单接口为 0.1.2，Rust 包为 0.2.0。下文记录候选构建，不代表已发布的 v0.0.59。未执行应用或 SDK 发布。

同轮 Windows 实窗通过，macOS Intel 作业在插件重试测试中超时。修复见 [宿主提交 4a058445](https://github.com/Alpenl/iris/commit/4a0584456e24f70093989b929271d2cd59b04d68)。修复后本地工作区、专项和八组实窗再次通过，另行触发[包含 Windows 实窗的三平台复验](https://github.com/Alpenl/iris/actions/runs/51404508054)。下表的首次实窗观察值与复验链接分开列出，便于追踪失败及修复。

## 交付边界

| 责任 | 代码与裁决 |
| --- | --- |
| 声明与审核 | [视图校验](../../crates/iris-api/src/workbench_view/validate.rs)、[清单](../../crates/iris-api/src/v2/manifest.rs)、[归档](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/package/bundle.rs)和[作者工具](../../crates/iris-plugin-sdk/examples/validate-manifest.rs)按角色及每份贡献分别推导字段与命令。全包合并只用于一致性检查和完整快照。无跨包命令寻址 |
| 请求归属 | [窗口使用集合](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui/components.rs)保留实际挂载、独立原生使用、预设和已接纳 HUD。[Hub](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/dispatch.rs)核对安装、摘要、窗口与代次。按键释放复核按下时语义，窗口按实际挂载清理 |
| 结果与状态 | [Actor 回执](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor/component.rs)在进入 Guest 前取得执行权。回执和待投影的最新状态置于同一使用期，队列只搬运一次可执行负载。按提供者和窗口保留一个在途操作。通知丢失时仍有终态及截止时间，刷新状态不重放操作 |
| 呈现 | [宿主工具区](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/layout/tools.rs)负责信任来源、选择、容量、确认状态和退出。只显示当前贡献需要的字段。插件不能扩展宿主动作权限。无组件时保留原布局 |
| 使用期 | [计时示例](../../examples/plugins/watch-stats/src/lib.rs)按窗口持有自然时间、手动偏好和预设状态。首次选用开始，重置、徽标、侧栏和 HUD 使用同一份数据。停止与待机分开，保留独立使用时不会因关闭影院而停用 |
| 既有风险 | 本轮处理原评审 B 的虚假操作反馈、C 的区域释放及 E、F 的组合和契约问题。A 的跨窗更新候选归属与 D 的初始化确认策略仍按[统一设计第十节](https://github.com/Alpenl/iris/issues/338#issuecomment-7996580379)单独处理。初始化成功不能保证首个业务动作成功，业务失败不能自动回滚已写入数据 |

## 自动化与实窗

本地与 Windows 的工作台实窗验收使用逐字节相同的测试包，见 [Checks](https://github.com/Alpenl/iris/actions/runs/51401915704) 的 `v2-wasm-fixtures`（12 份示例归档、C/Rust 契约样本及 100 秒测试视频）。本地执行工作台套件时指定其 `examples` 与 `workbench.mp4`。首次运行遇到 Zig 工具链冷缓存且下载缓慢。修复后，单次下载达到时限会删除部分文件，瞬时故障才换源。镜像也必须匹配仓库锁定的 SHA-256，错误内容不重试。工作台视频摘要匹配才复用缓存。两轮工作流下载的测试包和视频逐一比较，内容相同。

候选宿主的运行回执报告接口 `0.1.2`。旧验收脚本将其和 Rust 包版本 `0.2.0` 比较，曾误拒正确回执，导致实窗步骤无法启动。[报告校验](../../scripts/acceptance_report.py)现读取宿主接口常量，仍核对可执行文件、归档、同次运行记录和样本摘要。[反例](../../scripts/test_dev.py)确认即使重算记录摘要也不能用 Cargo 版本代替清单接口。

| 运行项 | 验收记录 |
| --- | --- |
| `python3 -B scripts/check-project.py`、`cargo fmt --all -- --check`、严格工作区 Clippy | 均通过。Clippy 使用 `--locked --workspace --all-targets --features iris/devtools -- -D warnings`。Cargo 仍提示上游 `block 0.1.6` 的未来兼容性警告 |
| `cargo test --locked --workspace` | 1,772 项通过，0 项失败，默认忽略 21 项 |
| `scripts/run-plugin-v2-ci.py`，工作区复用模式 | 专项通过 17 项，其中 16 项在全仓测试中默认忽略，1 项重复运行。另有 5 项手动性能、传输与 HLS 测试未运行。14 份有效归档及 11 份反例在宿主、SDK、CLI 上结论一致 |
| 内嵌官方包 | [固定 Linux/amd64 容器重建](https://github.com/Alpenl/iris/actions/runs/51389130055)生成 Guides 0.1.2 和 WebDAV 0.1.4。将产物写入仓库，执行 `--check`、`--verify-embedded --verified-dir`，再由 Checks 独立重建逐字节比较 |
| macOS 实窗 | 本地 arm64 执行[脚本](../../scripts/test-window-interactions.py)的 `--workbench-suite` 八组通过，包括恢复、50 包生命周期、两套表盘、影院、字幕、组件和多窗口。使用隔离测试配置和真实播放器。组件计时及回执来自宿主测试探针，HUD 检查目标值和宿主接纳的节点 |
| Windows x64 实窗 | [Windows 作业](https://github.com/Alpenl/iris/actions/runs/51401915704/job/158823975089)通过。环境报告为 `eligible`，照片测试和工作台八组均实际执行。两套表盘的 UI Automation 写值记录均为 12.5。复验见[最终代码的 Windows 作业](https://github.com/Alpenl/iris/actions/runs/51404508054/job/158832953427) |
| macOS 托管环境 | [Apple 芯片](https://github.com/Alpenl/iris/actions/runs/51401915704/job/158823975085)作业通过，托管桌面缺少加速 OpenGL 3.2。Intel 在[工作区测试](https://github.com/Alpenl/iris/actions/runs/51401915704/job/158823974960)超时，修复见下文及[Intel 复验](https://github.com/Alpenl/iris/actions/runs/51404508054/job/158832953485)。托管 macOS 作业均不计作实窗通过 |

### 验收暴露的故障

- [原生照片](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/native_photo.rs)在首次加载途中收到重绘。旧会话仍是空闲或视频状态，清理视图会一并取消刚开始的照片解码，让合法 PNG 回退到 mpv。修复后，等待本地文件打开期间保留解码，真正离开照片或清除历史仍使它失效。本地连续三轮检查空配置、50 个无关包、单个规则、安全模式、第二窗口和重启，18 次打开都观察到原生照片。
- [队列容量测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/tests.rs)使用的插件在收到窗口事件后会发一条通知。目录已就绪时它可能尚未入队，测试原本提前清空了信箱。现在先等到这条真实通知，再断言普通通知 24 条、生命周期保留位 8 条、溢出标记以及排空后的 32 条记录。生产限额未变。
- [Windows 自动化](../../scripts/test-window-interactions.py)初次在表盘滑块就绪前超时。现在使用进程的主窗口句柄取得 UI Automation 元素并核对归属，区分助手提前退出和启动超时。回归检查替换媒体后旧元素失效、新元素可聚焦、值可写和仅定位一次。各组使用隔离配置，出现失败会继续执行其他组，在报告列出失败组并返回失败。
- [标准窗口的工具区](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/layout/tools.rs)在 Windows 的 960×640 窗口原先只排下两项。本地复现时又发现，把第三项放回横排后，单列列表的第六项会被裁掉。现在先留出 72 个逻辑像素给“更多”，每项占 274 个逻辑像素，另留 6 个像素的间距，工具区可用宽度达到 912 时能排三项。展开列表在可用宽度达到 844 时分两列，窄窗保留单列和滚动。测试在打开工作台后设置并读取实际窗口尺寸，仍要求六个候选、三个可见位置、窄窗保留置顶项和非重叠命中区。
- [控制实例的回收](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/plugin_state.rs)原来先查退出状态、再查线程是否已经结束。Intel 作业卡在手动重试后等待再次暂停。本地用临时同步延迟复现，读到 `Stopping` 后，线程转入 `Failed(InvalidArgument)` 并结束。宿主仍按第一次读到的状态回收，漏记初始化失败。两个回收入口现在共用一次判断，先确认线程结束，再检查最终状态。相同交错重测通过，临时延迟已移除。[重试测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/tests/lifecycle_and_safe_mode.rs)同时确认只实例化一次、目录重新暂停和磁盘故障计数回到 2，避免把重试前的目录当作本次完成。未放宽超时或重试次数。

### T01–T14 证据与限制

| 编号 | 已观察到的结果 | 证据边界 |
| --- | --- | --- |
| T01 | 当前示例仅同步清单版本。另用 v0.0.54 未改动的 Deep Cinema 归档跑通新组件，操作前后 SHA-256 一致。只装影院再装工具，发现阶段 Wasm 实例数为 0。禁用、重新启用、卸载及同包重装后旧挂载或安装身份失效 | 实窗验证安装和退出，禁用与重装在宿主测试验证 |
| T02 | 拒绝未注册目标、跨包目标、私有动作、同字段异型、回退交互、缺少订阅、低版本及缺少 Overlay 声明。主视图与辅助窗不能借组件权限。旧静态样本通过 | [API 测试](../../crates/iris-api/src/workbench_view/tests.rs)检查文件和路径，[归档矩阵](../../scripts/run-plugin-v2-ci.py)检查三端判定。未逐字符比较全部本地化消息 |
| T03 | 两个同名提供者、同窗两挂载和第二窗口独立。冷启动和已有实例接入分开。错挂载、私有命令和重复输入被拒绝，确认只出现在发起处 | [受控 Wasm](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/tests/lifecycle_and_safe_mode.rs)记录回调完成时的窗口 ID，[真实示例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/tests/plugin_v2_examples.rs)另验计时、重置和 HUD |
| T04 | Hub 开始分发和 Actor 领取前分别关掉发起工作台，立即在同窗重挂。两次原请求均未进入业务回调。另一次在 Actor 已出队时由另一个窗口禁用，目标窗口未轮询，执行权仍被拒绝 | 使用测试构建中的暂停点。退出和禁用通过窗口接口触发，未用系统鼠标精确控制线程交错 |
| T05 | 在 Wasm 返回且回执尚未提交、回执已确认但窗口未轮询两个位置退出。发起窗口和另一窗口各执行一次。保留的侧栏有结果，第二挂载与重挂入口均无旧确认 | 同一条命令的业务事实和一次性提示分别断言。由[回执测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor/tests/windows.rs)另验超时后仍可推进合法修订，终态仍为未知 |
| T06 | 空回复、重复结果、错误使用期、错误字段、重复快照、缺快照、相同修订不同值均无虚假成功。102、103、104、103、102 最终保留 104。业务拒绝与执行故障分开 | Actor 单测、队列拒绝和超时测试。超时不证明写入失败 |
| T07 | 按真实时钟计时，暂停、倍速、定位、换片、长间隔及重置由 Guest 单测覆盖。两个实窗布局均从 0 开始、播放增长、暂停重置为 0 | 长间隔用可控时钟，不宣称经过整机休眠测试 |
| T08 | 显式目标值、重复开启、预设前后的手动偏好、原生关闭、独立保留和无权限拒绝有测试。另验开启 HUD 的执行中、拒绝、等待窗口接纳和取走投影四个状态。两个实窗均观察到 HUD 值和已接纳槽位同步开关 | 接纳不等于屏幕像素可见。遮挡、撤权和预设组合未逐一做人工视觉验收 |
| T09 | 组件命令只带使用期、本地贡献、命令及有限输入。夹带调速或剪贴板被拒。原生 1.5× 同值手动接管沿用[应用层测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/tests/wave3.rs)。示例不再提前报告播放器动作成功 | 没有新增通用跨包数据读取或替用户接管自动规则的入口 |
| T10 | 960×640 六项争三位，564×640 保留一项。长英文标题下实际点击区不交叠。优先显示后 Enter 打开列表，Tab 进入首项，Esc 回到“更多”，空格重开。隐藏、恢复、置顶、拖动退出均有记录。选择器前后实例数、回调数不变 | 开发阶段在 macOS 2× 窗口核对了实际 AccessKit 树。尚缺读屏软件实际朗读、真机触控及不同系统缩放的核对 |
| T11 | 同片关开区域不恢复旧节点。暂停 Hub，在另一窗口排入命令后填满剩余 63 位，重挂入口的新请求收到背压且没有等待项。另一窗口先取到确认。原生使用保留侧栏，最后理由移除后节点清空、使用期弱引用失效 | 慢窗口、队列满和重挂在同一测试覆盖。独立供流及区域回收在各自路径验证，未把持续网络传输纳入同一压力运行 |
| T12 | [一次授权的受控接收者](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/subtitle_transfer.rs)记录实际载荷。拒绝授权、同名键换安装、换摘要、旧轨道修订均无交付。写入后模拟丢失响应，第二次请求被拒，只交付一次 | 使用现有字幕传输授权与请求边界做模型验证，未交付词典、生词本或远端写入查询 |
| T13 | 最低宿主、冻结包、候选宿主、保持安装身份升级、替换摘要、重装、初始化故障、首命令故障、安全模式均有分项证据 | 见下节。没有以安装校验替代第三方账号登录与播放 |
| T14 | 独立归档的同一统计工具分别进入底栏与顶栏。另一个声明包复用局部 ID 且能直接控制播放，`study.tools` 不混入 `media.tools` | 两种布局由仓库示例模拟独立作者。macOS 与 Windows 记录见下表。没有证明两个独立团队可互换任意业务数据 |

### 可复验的观察值

以下数据取自 `8032a48d` 两次实窗运行的 `components` 记录。两个布局测试结束后，每个平台各跑一次独立的容量测试。修订只要求有序，具体序号、坐标和调用数随环境变化。

| 实窗平台 | 工作台 | 重置按钮左上角（逻辑像素） | 就绪 → 重置 → HUD 开 → HUD 关的修订号 | 选择器前后回调数 |
| --- | --- | --- | --- | --- |
| macOS arm64 | Deep Cinema 底栏 | (665, 675.5) | 1 → 5 → 6 → 7 | 27 → 27 |
| macOS arm64 | Skyline 顶栏 | (937, 45) | 8 → 12 → 13 → 14 | 27 → 27 |
| Windows x64 | Deep Cinema 底栏 | (248, 676) | 1 → 5 → 6 → 7 | 27 → 27 |
| Windows x64 | Skyline 顶栏 | (755, 41) | 8 → 12 → 13 → 14 | 27 → 27 |

- 两次退出后均观察到 `active=1`、`standby=1`，说明已分配的控制实例全部待机。媒体仍已加载。重启同片不依赖等待实例逐出。
- 实窗曾发现待机恢复后，旧会话状态先于新一轮使用送达，导致工具被停用。结束通知不再触发预先待机检查，失效会话的输出会被丢弃。选择器压力用例还等待安装通知退出命中区域后再发送输入。
- 追加长英文标题后，曾出现控件文本跨列、用户在一列点击却启用相邻工具的问题。现在宿主在各自的宽度中显示省略号，保留完整辅助标签，按键区域受容器裁剪。回归用例在横排、隐藏后和窄窗展开时检查命中区没有交叠。

### 交错执行与辅助功能复核

压力测试发现并修正了三个会影响真实操作的时序问题。

- 最后一个挂载在重置回调已经完成、结果尚未交付时退出，同片立即重开。修复前，测试两次读到同一使用期 ID，旧侧栏有机会进入新工作台。修复后，[最后一个使用者释放](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui/components.rs)会立即关闭临时投影。新挂载获得独立使用期，旧回包不再生成侧栏或确认，旧使用期引用随回调释放。明确开启 HUD 的操作仍可完成，等待期间新入口收到忙，拒绝后结束等待，成功后由窗口接纳展示节点并决定独立使用。
- 禁用可能发生在 Actor 出队之后、领取执行权之前。原先这时会把尚未进入业务回调的操作算作“结果未知”。[领取执行权](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor/component.rs)时会在同一临界区复核 Actor 的取消标志。另一窗口已禁用时，本窗口不用先轮询目录。
- 定位可能刚好发生在取出消息与选择窗口代次之间。切换中的窗口暂时没有准备好，原先会丢弃仍然有效的重置请求。复现时，播放定位序号从 0 变为 1，窗口上下文没有改变。[回调选择](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor/mailbox/windows.rs)现在等当前切换结束后再使用最新代次。关闭、停用或作用域失效仍会终止交付。状态查询和输出交付保持非阻塞。

在修复后的整合分支上用同一份测试二进制连续执行 100 轮，每轮 9 项，共 900 次通过。用例覆盖双窗口与禁用、四个退出时间点、最后一个挂载退出后立即重开、窗口代次切换、取消、HUD 接纳、快照原子性、信箱预留容量，以及初始化失败后的回滚与手动重试。按测试名复跑可使用以下命令。

```bash
cargo test --locked -p iris-plugin-host --lib -- component_ mailbox_next_holds inbox_reserves_lifecycle_slots_and_tracks_overflow fault_isolation_two_strike
```

早期开发快照的辅助功能检查在隔离配置下读取本进程 AppKit 窗口的 AccessKit 树，没有修改系统辅助权限。两个工作台均观察到带提供者名称的 `Timer`、重置 `Button`、有 `Click` 与 `Focus` 动作的 `Switch`。开启与关闭时开关值分别为 `True` 和 `False`。收起时焦点原先会跳回播放器，现在返回同一“更多”按钮。面板项的辅助名称包括提供者和贡献标识。临时树采样代码在测试后移除，键盘路径保留在实窗自动化中。

## 升级与拒绝

从 [v0.0.43](https://github.com/Alpenl/iris/releases/tag/v0.0.43) 获取 macOS arm64 发行归档并核验其发行摘要。用该标签的源码、锁文件及构建脚本重建 11 份冻结示例，在原版 0.0.43 和本轮宿主分别验证，均通过。旧宿主拒绝包含新节点的 Watch Stats 0.2.0，报告 `assets/watch-tools.json` 无法解析。另用 v0.0.44、v0.0.54 标签各自的锁文件和打包脚本重建两组 11 份冻结示例。候选宿主对三个历史版本共 33 份归档全部检查通过。线上目录核验采用 [community_plugins.py](../../scripts/release/community_plugins.py)，两套宿主均接受以下六个 API 0.0.3 归档。

| 包 | 版本 |
| --- | --- |
| community.bilibili | 0.2.4 |
| hongguo.drama | 0.3.2 |
| community.youtube | 0.0.8 |
| community.baidupan | 0.0.7 |
| community.slate | 0.1.4 |
| community.aurora-glass | 0.1.0 |

另用候选宿主的公开 `WindowSession` API 在三个隔离目录分别安装三个标签的 Watch Stats 0.1.0（接口依次为 0.0.3、0.1.0、0.1.1），逐个启动，核对状态徽标并打开 HUD。通过审核保持身份原地升级为 0.2.0，观察安装 ID 相同、内容摘要改变、旧键被拒绝、旧 HUD 消失。使用同一次 Actions 构建的 Watch Stats 归档（SHA-256 为 `1605830beefb6ff6c09654932989b27156ad1a349831a35713bd980b7ab68113`）重复三次升级，新包重置均得到 `Confirmed(Applied)`，退出后无残留使用。这条路径与卸载重装不同，后者应得到新安装身份。该示例没有持久化业务数据，不能把它当作数据库迁移证明。

## 对照统一设计复审 PR #341

复审起点为 [482e0767](https://github.com/Alpenl/iris/commit/482e0767a12bb3cf70d0cf7ae6e9050cbcd574c7)。前文链接记录当时的候选版本。复审追加的回归由本分支后续提交的 Checks 执行。

| 场景与原实现问题 | 修正及可复验断言 |
| --- | --- |
| 两个提供者在同一窗口复用挂载编号，按编号卸载会误伤另一家 | 窗口内同一编号只归一个挂载。相同挂载重复登记安全，冲突返回 `StaleHandle`，不同窗口可独立使用相同编号 |
| 命令仍在排队时关闭入口，或收到旧订阅的迟到请求 | 取消后唤醒剩余入口。Actor 先校验订阅再取得执行权，未执行的请求不占用已执行但结果未知的语义 |
| 第一次缺回执后可恢复，同一使用期第二次缺回执却永久不可用 | 每次缺失只读回一次。重复缺回执仍报告未知，读回也缺字段则停在不可用。保留原生入口时手动重试只发送 `Refresh`，使用期 ID 不变 |
| 队列只剩一个位置，接收了 `Begin` 却拒绝预设激活。队列已满时退出预设又会卡住其他挂载 | 分别暂停 Hub 分发和 Actor 取执行权，填满两级队列。断言冷启动失败后无残留使用者，退出恢复后其他挂载可用。仅保留未交给 Actor 的退出意图，复用窗口定时器及安装、摘要和取消校验。拒绝的重置没有待处理回执 |
| 同一安装更新后丢失隐藏与优先展示 | 布局按安装和节点关联，执行同意仍校验双方摘要。原地升级保留布局并要求重新选用，重装两者都不继承 |
| 同片连续定位每次清空时钟，实际播放 1,200 毫秒却累计为零 | 只在媒体或上下文切换时重建时钟锚点。验证连续定位、暂停、结束使用后的快照及再次启动 |

核对入口为[宿主生命周期测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/tests/lifecycle_and_safe_mode.rs)、[工作台布局测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/layout/tools.rs)和[计时示例测试](../../examples/plugins/watch-stats/src/lib.rs)。队列边界由受控调度复现，时钟使用可控输入，实窗另验真实归档与交互。

保留按窗口和提供者共享的状态与单个回执槽。每个挂载各建一份业务状态会让原生入口和工作台计时分叉，给每个按钮增加重试队列又会重复执行重置。现有 Hub 和 Actor 足以承担调度，本轮没有引入通用插件互调、跨包数据通道或额外线程。

## 后续阶段决策

| 阶段 | 结论与重新启动条件 |
| --- | --- |
| 3 弹幕多形态 | 保留方向，延后通用形态协商。等简洁播放器和影院都需要同一服务的不同呈现，再验证切换不重启、拖动取消、密度与采样单位。当前使用提供者自己的视图 |
| 4 WebDAV 资料 | 继续对象级、小范围试验，延后真实资料服务接入。先确定可见对象修订、临时引用及用户同意字段。路径不能当作可公开的永久 ID，匹配失败不改原播放目标 |
| 5 查词与保存 | 继续验证按用途独立授权，延后产品交付。查询与保存分别核对接收方、选区和目标本。接收方有稳定操作身份、查询与去重能力后再允许受控重试 |
| 6 社区契约 | 暂缓冻结。需要独立出题方和使用方、同一套版本化的 Unicode 测试向量、受控数据范围与资源预算。当前不引入通用消息总线或自由 JSON 透传 |

## 验收结论与未覆盖范围

按 [#338 的五项关闭条件](https://github.com/Alpenl/iris/issues/338)核对首轮交付。条件 1 对应作者指南、独立示例与 T01、T02、T14。条件 2 和 3 对应 T03–T09、T11 的执行归属、真实结果、窗口状态与最后使用者释放。条件 4 对应声明检查、背压、降级、冻结包和原地升级。条件 5 对应两平台实窗、受控故障、T12 的受控传输和阶段 3–6 的决策。适用范围仍为首轮组合能力，未改动关闭条件。

实窗使用开发构建与隔离配置。没有用 VoiceOver 或讲述人逐项朗读，没有真机触控、完整缩放及多显示器矩阵、整机休眠与全部遮挡恢复记录。第三方登录、真实 NAS 和远端写入未联调。macOS Intel 没有实窗结论。SDK 消费者检查使用本地包，正式发布仍须独立执行 SDK、应用和更新门禁。
