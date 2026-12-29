# Iris 插件系统架构评审

2026-12-23 · 设计评审快照 · [复验记录和四个可运行的探针](verification.md)

**建议保留现有 Wasm 宿主，先解决三类用户能直接遇到的问题，再扩大工作台和自动化接口。** 现在最容易出错的地方，是一个动作跨越几个生命周期时，下一层丢掉了做决定所需的信息。更新属于哪次安装，调速来自谁，哪一个界面还需要插件运行，这些事实都应跟着动作走到完成或取消。

评审对象是本地 `main@ba017465de3c`（工作区版本 0.0.57）及当时未提交的改动，含候选线协议 0.1.2 和 Rust 包 0.2.0。缓存的 `origin/main@5a85b371` 另有 10 次提交，未合入或切换。本报告按[现行插件指南](../PLUGINS.md)、[架构说明](../ARCHITECTURE.md#L273)和实现判断行为。[工作台产品草案](../plugin-workbench/01-product.md)只用来识别目标差距。建议均待决策。

**和 HEAD 的关系。** 对照源码，A 的窗口内更新队列、B 把受控播放命令送进自动化仲裁、C 的区域登记方式、D 先确认再交付等待中命令的顺序，均已存在于 HEAD。工作区完善了目录访问、显式规则归属、安装恢复和字幕选路。四个探针跑在工作区副本上，没有对原始 HEAD 重跑，不能据此给某次提交归因。

## 结论与优先级

| 顺序 | 用户场景 | 当前行为和证据 | 建议 |
| --- | --- | --- | --- |
| A · 高 | A 窗检查更新，B 窗还在播放，用户先关 A | **实测** 待安装包随 A 的控制器消失。B 停播后仍是旧版 | 让进程持有更新，窗口只负责展示和确认 |
| B · 高 | 原生控件手动调速后，再点插件的 1.5× 按钮 | **实测** 没有调速调用，仍收到插件成功提示 | 区分用户选定的具体动作与插件提出的自动化请求，按执行结果反馈 |
| C · 高 | 退出带章节刻度的工作台，继续播放同一媒体 | **实测** 装饰和控制实例超过待机期限仍被保留，切媒后才释放 | 按实际挂载持有区域请求、节点和运行依赖 |
| D · 需定产品承诺 | 升级后初始化成功，首次执行命令时失败 | **实测** 新版已确认，回滚记录已清，进入运行故障暂停 | 说清初始化保障和可用性保障的区别，定义恢复边界 |
| E · 扩展前处理 | 作者想把一个真实功能控件放进第三方工作台 | **静态核查** 工作台可组合宿主动作，插件自有业务交互另走 Widget。组件区域验证和调度的对象不一致 | 用一个真实功能检验组合能力，再决定是否扩充动作 |
| F · 发布前处理 | 旧插件在新宿主里仍能安装，是否仍然按原意工作 | **静态核查** 版本检查与社区包检查覆盖装载条件，行为兼容需单独举证 | 用冻结的代表性插件验证双向消息和原地升级 |

A、B、C 有独立可复现的后果，适合进入实现排期。D 涉及已确认数据的恢复承诺。E、F 决定下一轮对外承诺的范围。四个实测场景均为本机无界面测试，未运行 GPUI 实窗、Windows、真实 NAS 或线上社区插件。57 项相关原有测试通过，详见[样本和限制](verification.md)。

## 一、哪些边界已经划对了

| 作用范围 | 现有设计中值得保留的部分 | 评审时需要问的问题 |
| --- | --- | --- |
| 进程 | `WindowManager` 共享 `PluginHost` 和下载器，安全模式独立打开只读清单 | 普通窗口关掉会不会连带丢掉全局工作？ |
| 一次安装及其具体版本 | 安装 ID 维持数据身份，内容摘要标识版本，运行中的 `Binding` 可以失效 | 更新、撤权、重装后，旧请求还能代表用户吗？ |
| 控制与供流 | 一个安装共享控制实例，各条需要 Guest 读取的流有独立实例。流、任务和资源均有预算 | 目录或界面关闭时，正在播放的独立流还能否继续？ |
| 窗口与媒体 | 窗口令牌、媒体代次、seek 代次、上下文分开。普通跳转不需要打断所有工作 | 同一媒体上换界面，哪些回复仍然有效？ |
| 用户正在操作的对象 | 目录访问保存视图和请求编号，字幕同意绑定轨道修订、工作台实例及安装内容 | 目标关闭、替换或失去资格时，谁取消还没完成的操作？ |

这些边界各自对应实际失败模式。建议沿用[安全模式入口](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/product.rs#L118)、[事件作用域](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/scope.rs#L44)、[目录回包校验](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/catalog_visits.rs#L1039)和[字幕授予记录](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/subtitle_transfer.rs#L392)的做法。目录按访问编号接收结果，不随当前标签页变化，是区域生命周期可以借鉴的例子。

当前证据没有要求更换 Wasmtime、拆出独立插件进程、为每个窗口复制全部插件，或再造一层总管理器。这些改动都无法直接修复下列状态归属问题，还会增加启动、同步与回收成本。性能没有做本轮实测，不据此调整线程数、待机时间和缓存策略。

## 二、先解决三个可复现的问题

### A　一次安装的更新取决于哪扇窗口还开着

**现象。** 在共享宿主和下载器上开两个窗口控制器。A 手动发现 0.0.2，模拟 B 正在用 0.0.1。A 显示等待停播，同步后 B 看不到该项。关闭 A，再把播放集合清空，B 反复处理更新事件后仍为 0.0.1。用户可以重新检查，但上次要求安装的更新已无人继续处理。

**原因。** 下载器是共享的，接收下载结果的窗口却独占了后半程。

1. [窗口管理器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager/sync.rs#L271)挑一个目标窗口取走事件，汇总其他窗口正在播放的插件。
2. [应用层](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/github.rs#L692)把字节、来源和手动检查意图放进该窗口的 `DeferredIdle`。[跨窗镜像](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/github.rs#L76)只同步安装标签、检查状态和目录等信息。其他窗口无法从镜像恢复候选包。
3. [关窗](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager/lifecycle.rs#L1197)会清掉目标窗口编号。[停播后的检查](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager/sync.rs#L310)只遍历仍然存活的窗口。重新选择收件窗口能处理未来的事件，不能恢复已被消费的包。

还有一处独立的时序风险。[判断播放是否空闲](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/github.rs#L526)依赖当时的 `is_loaded` 和 `ended`。[提交后台更新](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/github_ops.rs#L40)后还要校验、编译和写安装记录，[应用新记录](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/jobs.rs#L936)时会停止旧控制实例。在这些步骤之间重新开始播放或仍处于加载中的情况，需要在最终替换处验证。**本轮没有复现播放中断。**

**建议。** 复用现有共享下载器与宿主，给每个安装的候选包一个进程内所有者。等待、待审核、应用中和结束状态从同一处读取。窗口持有审核对话框和回调，关窗让尚未确认的交互失效，候选仍可在其他窗口重新查看。不要把包字节复制到每个窗口，也没有必要为了关一扇窗而承诺跨进程续装。

开始替换前，由掌握实际供流和加载状态的一侧协调新播放准入与版本切换。界面收集的空闲快照可用于提示。把耗时的下载和编译留在这个临界区外，同时保留安装记录、来源、策略和撤权复核。

**验收。** A 发起、B 播放、C 后开，三窗都能看到同一个候选。关 A 后 B 播放不受影响，停播后只提交一次。再测等待期间锁版、卸载重装、重新起播、审核窗关闭。任何旧确认都不能跟到新安装。现有[手动更新测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/github.rs#L403)已覆盖其他窗占用，需补上持有候选的控制器先消失这一段。

### B　用户点了按钮，宿主按自动化处理，插件却提前宣布成功

[watch-stats 示例](../../examples/plugins/watch-stats/src/lib.rs#L350)的倍速按钮会同时返回调速命令和“倍速已切换为 1.5x”。复验用相同结构的 Wasm 回包，分别观察播放器调用与提示。

| 初始状态 | 播放器收到的操作 | 仲裁结果 | 成功提示 |
| --- | --- | --- | --- |
| 用户没调过倍速 | `SetSpeed(1.5)` | 记录为插件自动控制 | 到达 |
| 用户已手动接管倍速 | 无 | 保留手动接管 | 仍然到达 |

保护用户手动选择是正确的。困难在于，用户确实可能正通过插件选另一个倍速。宿主只知道“用户点过这个插件”，并不知道插件回包里哪些操作是用户亲自选定的，也没有把某条操作的成功与反馈绑定起来。

[控件入口](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L309)标记了用户发起的事件。[动作分类](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui/effects.rs#L205)展开 `ApplyAutoRule`，保留规则 ID。[应用层](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/dispatch.rs#L357)按控制键把调速、画幅、字幕选择、去隔行和音频均衡交给同一种仲裁。手动接管后，后续自动化会被[拒绝](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/ownership.rs#L231)，同批提示仍可独立执行。相比 HEAD 按清单顺序推断规则，工作区新增的显式规则 ID 已经解决“谁在控制”的一部分，仍缺“用户具体要求了什么”和“这次是否生效”。

**建议。** 利用已经存在的两条输入路径，分别定义语义。

- **用户直接操作。** 让作者能把一个明确值绑定到宿主提供的控件动作，优先用倍速验证。由宿主显示动作含义、核对目标并走与原生控件相同的手动接管路径。只赋予用户实际选定的那一步含义。同一次点击产生的其他 Guest 命令仍需各自经过现有判断。
- **插件主动提出的操作。** 保留规则归属、手动优先和冲突裁决。插件需要知道结果时，可按请求返回已接受、被手动接管阻止、待裁决或失败。对声称“已切换”的提示，优先由宿主在结果确定后发出。若只知道请求已受理，界面就只表达已受理。

**验收。** 原生调速后，后台规则不能抢回。用户经明确的 1.5× 动作可以改速，执行失败或被阻止时不显示成功。切换媒体后，迟到结果不改变新会话。用同一组用例检查另四个控制项，并逐项明确是一次选择还是退出时要撤销的临时覆盖。

### C　工作台已经退出，区域还有能力让插件保持运行

**现象。** 只装带一条动态装饰线的工作台，等待回复，再按应用的退出顺序关闭工作台实例并释放插件 UI。测试把待机时间缩至 80 ms。轮询至少 500 ms 后，宿主仍报告 `ActiveUi(1)`，还保留 1 条线和 1 个控制实例。推进媒体代次后，节点和实例都归零。这里连待机都没有进入，缩短正常的 30 秒待机期无效。

**原因。** 界面请求时知道当前工作台实例，下层只知道这次播放。

| 阶段 | 已知信息 | 丢失的信息或后果 |
| --- | --- | --- |
| [发起刷新](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L1059) | 工作台实例、媒体代次、章节指纹、时长 | 向应用调用时没有传工作台实例和刷新序号 |
| [冷启动排队](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L69) | 安装、内容摘要、媒体、区域、尺寸、章节 | [按工作台取消](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L572)只能识别字幕请求 |
| [登记区域](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L331)与[接收回复](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L719) | 插件 ID、区域 ID、媒体代次 | 同一媒体上重开同名区域，缺少区别前后请求的依据 |
| [退出工作台](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/workbench_ops.rs#L430) | 关闭目录、交互、辅助窗和工作台实例，释放 UI | [关闭实例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L375)撤销字幕。区域登记和[已有节点](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui/slots.rs#L232)仍会让宿主[保留实例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L744) |

**建议。** 让区域跟随实际挂载存在。请求、待发送项、结果和持有运行实例的理由指向同一次挂载。退出、卸载组件或替换版本时一起失效。已有区域内容可以作为缓存，但只有活着的使用者才能要求继续运行。异步回复若需要区分同一媒体上的两次刷新，必须有可核对的请求身份。先明确协议如何携带该身份，再作兼容性决策。只在退出时清空画面，无法处理已经发出的旧回复。

**验收。** 在加载中退出、收到节点后退出、同一媒体立即重开以及两次刷新逆序返回时，旧工作均不生效。A 关闭组件时，B 的独立流保持播放。最后一个真实依赖消失后经过待机再释放。保留现有字幕、目录、增强轨及流各自的有效期。

## 三、下一版契约需要作出的决定

### D　升级成功究竟承诺到哪一步

当前有三个用户可能理解为“更新好了”的时点。安装记录指向新包，控制实例完成初始化，用户依赖的入口第一次可用。三者有时相隔几天，尤其是按需启动的插件。

[安装器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/installation.rs#L583)对符合条件的 Wasm 原地更新保留上一版，纯声明包直接确认。[协调器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/worker.rs#L414)等待初始化成功并检查待处理工作，在排空待发送请求之前调用确认。[确认安装](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/installation.rs#L738)时取走 `previous_good` 并尝试删除旧对象，之后才进入[运行期故障处理](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/worker.rs#L925)。[暂存文件恢复](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/storage.rs#L159)已经处理了记录确认和状态提交之间的中断，不能把这两个步骤的先后顺序直接等同于数据丢失。

复验中，新版在第一条业务命令失败时已经是 `Confirmed`，没有上一版记录，宿主暂停了本次运行。这符合[现行初始化保障](../PLUGINS.md#L166)。[产品草案](../plugin-workbench/01-product.md#L344)还设想验证必要入口和纯声明作品首次应用。这里要先决定用户能依赖哪一级承诺。

**建议近期明确只保证初始化回滚。** 向用户分别表示“包已安装”“待初始化验证”“已初始化”和“运行已暂停”。入口执行失败后保留诊断、暂停有问题的功能、给出修复入口。这样不必把首次联网、登录或用户提交纳入回滚事务。

如果决定扩大保障，先为具体入口约定**可观察且不产生外部副作用**的就绪条件。例如声明工作台可完成首次布局并能退出，数据源能登记可用入口或显示配置页。把账号未登录和远端不可达作为独立状态。不能把整个用户操作当作探活，也不能自动重放首次提交。一旦新数据已经得到确认，旧版能否读取需有单独证据，无法证明时应保留数据并停止自动恢复。

**验收。** 区分初始化异常、入口结构无效、网络不可用、首次命令异常、已确认写入后异常和纯声明首次应用失败。每条都要能回答当前运行版本、旧包是否还在、谁能继续读写、下次启动会做什么。

### E　插件作者实际能组合什么

当前同时提供主题、预设、侧栏和弹窗、工作台、嵌入组件、装饰区域。它们各有合理用途，但作者不能从相似的“按钮”“面板”推断出相同的行为。

| 作者目标 | 当前可用方式 | 关键限制 |
| --- | --- | --- |
| 改默认外观或一次切换布局与播放设置 | 主题和预设 | 需要保持外观、设置基线和临时覆盖各自的含义 |
| 做账户配置、搜索参数或插件自有按钮 | [Widget 与表单](../../crates/iris-api/src/workbench.rs#L400) | 按钮回传插件的 `action_id`，需控制实例解释和反馈 |
| 做影院、唱盘和原生媒体控制 | [ViewNode、ViewBinding、ViewAction](../../crates/iris-api/src/workbench_view/schema.rs#L33) | 可组合宿主规定的数据和动作，不能直接绑定任意插件私有动作 |
| 把工具嵌入另一个工作台 | [组件槽](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/layout/mod.rs#L641) | 按 `slot_kind` 匹配，仍使用工作台动作集。匹配项会全部排列 |
| 用 Wasm 生成局部图形 | [DecorNode](../../crates/iris-api/src/workbench_view/schema.rs#L230) | 只返回非交互图元，命中、焦点和播放操作仍由宿主决定 |

**用真实作者场景检验。** 观影统计插件能在自己的侧栏里做“重置计时”，又能贡献一个声明式播放按钮。作者若想把“重置计时”原样放进影院工具槽，现有 `ViewAction` 没有相应动作，也没有指向组件提供者公开命令的声明。这会迫使作者把功能留在外部面板，或要求播放器每次新增一种业务动作。单纯增加更多布局节点解决不了它。

建议先确定工作台的定位。如果只承诺组合宿主动作，就在作者文档、模板和检查器中明确列出边界。若希望跨插件使用业务按钮，优先试验一个真实需求，让组件能调用**提供者自己已经公开的命令**。命令由宿主解析，保留提供者、挂载、用户操作和取消关系。外层工作台不接收私有数据，不代替提供者持有权限。宿主继续控制通用播放、布局、焦点和恢复。等这个场景可用后再判断是否需要数据绑定，不先建设通用插件间消息总线。

**现有接口里已有一处可验证的不一致。** [包校验](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/package/bundle.rs#L185)把组件视图中的区域合入提供者自己的集合，[节点校验器](../../crates/iris-api/src/workbench_view/validate.rs#L946)允许区域出现在组件中。[渲染器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/layout/mod.rs#L682)用组件提供者的上下文绘制，[刷新逻辑](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L1164)却只枚举主工作台所属包，并从主视图查画布。由此推断，独立供应组件的插件可能只有静态回退。该项为代码推演，未做实窗验证。

**验收。** 分开安装纯声明影院和有自己逻辑的工具插件。验证两个同类提供者同时出现时能辨认来源，窄窗口能操作，触发只到正确的提供者，卸载后旧回调失效。动态区域要么按真正的组件和画布调度，要么在校验阶段清楚说明能力边界。保留零 Wasm 的纯声明创作路径。

### F　兼容性要覆盖行为，尤其是从宿主发往插件的消息

分开管理应用版本、Rust 源码版本、插件最低 API 和 ABI 是合理的。当前工作区把 Rust 包升到 0.2.0、线协议最低能力演进到 0.1.2，协议和 ABI 仍为 2。[兼容函数](../../crates/iris-api/src/version.rs#L97)判断能否加载，[SDK 协商](../../crates/iris-plugin-sdk/src/client.rs#L40)判断某项可选能力能否使用。两个检查各有作用。

本次变更有两个值得在发布前固定证据的地方。

- **宿主下发。** [字幕路由](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/subtitle_transfer.rs#L309)为宿主中介模式生成端点序号，[事件](../../crates/iris-api/src/v2/wire.rs#L235)将其编码为可选字段。旧 Rust 事件类型允许忽略额外字段，不能据此断言旧包损坏。反过来，成功解码也不能证明旧插件知道如何选择第二个端点。应分别验证旧单端点插件、新多端点插件和不支持选路的组合，尤其要保证无法选路时不会假装成功。
- **插件上行。** HEAD 曾为普通控制命令查找第一个匹配规则。工作区[改为默认归插件，显式命令归规则](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/dispatch.rs#L1582)。这个方向消除了清单顺序依赖。同一个旧包的冲突归属和提示可能变化，需要确定原来的推断是否属于已承诺行为。用同一份旧包对照结果，若破坏已发布契约则按仓库策略切换不兼容系列，避免引入猜测旧意图的分支。

[发布工作流](../../.github/workflows/release-package.yml#L221)使用候选程序[检查社区归档](../../scripts/release/community_plugins.py#L62)。它能验证实际下载的包、版本、摘要与清单。它不执行第三方 Wasm，也不复现同一安装的历史状态。[官方包运行冒烟](../../scripts/release/package.py#L981)验证的是另外一组产品路径。

**建议把验证分成两组。** 继续对真实目录做全量归档检查。另用仓库可控的冻结插件样本，覆盖旧包在候选宿主启动、最低宿主拒绝新必需能力、同一安装原地升级、变更授权、首次交互与失败恢复。对每个样本记录请求、动作结果、状态和可见结果。无须在发布环境运行任意第三方业务，也不用把所有历史实现带回宿主。

## 四、细节问题备忘

以下先记录，均为静态核查。每项给出下一次值得做的最小验证，避免把尚未观察到的影响当作已发生的故障。

| 编号 | 发现与依据 | 最小验证 |
| --- | --- | --- |
| 01 | [预设激活](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L649)在冷启动时调用带 UI 占用的激活，已就绪时只发事件。[停用](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L669)未对称释放。宿主的[窗口集合](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/dispatch.rs#L218)也分不出同窗多个占用理由 | 冷、热启动分别切入切出同一预设，比较无其他依赖时的待机状态。再叠加一个需要继续保留的工具栏 |
| 02 | [待发意图](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L883)把普通命令绑定到媒体。[宿主已接收的 Command](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/scope.rs#L75)按窗口上下文处理。冷、热状态下点击相同命令可能出现不同的切媒行为 | 加载期间点击“打开设置”随即切片，与已就绪场景比较。只对确实依赖旧媒体的动作要求取消 |
| 03 | [区域刷新](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L1206)先登记已刷新，再忽略请求返回值。[应用层](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/reconcile.rs#L131)在章节非空且未授予读取章节时拒绝请求 | 测试无需章节的装饰遇到带章节媒体，以及队列繁忙后能否恢复。保持章节按授权投影 |
| 04 | [来源摘要](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/jobs.rs#L557)、[安装确认与故障记录](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/worker.rs#L562)有协调线程直接读写磁盘的路径。共享线程也负责其他插件通知 | 先测慢盘或安装锁竞争时另一插件的命令延迟。没有测量前不调整执行器 |
| 05 | [故障状态映射](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/plugin_state.rs#L368)将各类 `Failed` 都投影为 `SecurityBlocked`。[详情提示](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/strings/settings/workspace.rs#L244)称手动命令仍可用，[调度侧](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/dispatch.rs#L591)会拒绝自动暂停中的直接派发 | 对运行故障、安装 I/O 失败、版本隔离分别检查提示和可用按钮。明确是否须先手动重试 |
| 06 | [事件订阅校验](../../crates/iris-api/src/v2/manifest.rs#L207)验证标识和重复项。[运行时](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/runtime/events.rs#L34)识别固定事件名。普通订阅又不负责[唤醒待机实例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/dispatch.rs#L615) | 作者工具对拼错的已知事件名给诊断。演示订阅、唤醒、恢复快照的差异，避免把增量通知理解为完整历史 |
| 07 | [自动规则](../../crates/iris-api/src/v2/manifest.rs#L65)可以声明多条，默认唤醒以[整个插件是否有默认启用规则](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub.rs#L169)决定。[窗口选择](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/settings/plugins/detail.rs#L243)按媒体类型登记 | 同一插件有两条规则时验证设置页能否准确解释“允许唤醒”和“选择哪条规则控制” |
| 08 | [自动化提交](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/state.rs#L121)和[释放](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/state.rs#L840)明确保存、恢复倍速基线。其他键释放控制权未在这里还原先前值 | 按画幅、去隔行、均衡、字幕分别验证禁用与换片后的值。先明确哪些结果应保留，禁止盲目恢复已失效的轨道编号 |
| 09 | [工作台旧索引](../plugin-workbench/README.md)仍描述 GPUI 0.2.2 和待实施阶段，[后续记录](../plugin-workbench/12-acceptance.md)与[现行架构](../ARCHITECTURE.md#L275)已进入其他阶段 | 给历史材料注明适用版本与当前入口。版本矩阵指向[升级指南](../PLUGIN_API_0_0_1_MIGRATION.md)，避免把产品草案当成已交付契约 |

## 五、建议的交付顺序

1. **先收口已有状态。** 分别用 A 和 C 的复现建立回归测试。把候选更新从窗口移回共享范围，把动态区域从整段媒体缩回挂载范围。两项都能先在现有 crate 内做。明确旧回复如何识别后，再决定是否需要公开协议变更。
2. **再验证一种完整的作者交互。** 以 B 的倍速按钮为例，从声明、输入、手动接管、后台仲裁一直验证到反馈。用 E 的跨插件按钮复核这套设计能否复用。无需一次扩完控件库。
3. **定好恢复承诺后再冻结接口。** 用 D 定义每个确认点能保证的内容，用 F 的样本验证。涉及破坏已发布契约的改动，应连同 SDK、官方包、示例、社区包与文档安排升级。

本次没有修改产品、公开协议、测试树或历史决议。复验只在临时副本追加观察代码。优先级是评审建议，不代表已经立项或已修复。
