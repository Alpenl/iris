# Iris 工程治理与状态所有权重构计划

[总单 #473](https://github.com/Alpenl/iris/issues/473) · [先做 #474](https://github.com/Alpenl/iris/issues/474) · [验收矩阵](ACCEPTANCE.md) · [97 项动作评审](ACTIONS.md) · [19 个跨动作场景](ACTION-TABLES.md#验收场景)

> **实施记录**　四个阶段的复现、修复、验收命令和未覆盖平台见[测试记录](../TESTING.md)。后续的[用户结果验证](OUTCOMES.md)列出了跨入口、真实桌面和更新交接的验证方法。当前的[操作约定](../DECISIONS.md)及[状态归属](../ARCHITECTURE.md)已纳入项目文档。下文保留立项时的判断和代码位置。动作评审中的 97 项及后来新增的 3 项均有[按 ID 列出的预期](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions/catalog_tests.rs)。

**先用两条真实用户操作证明测试能发现回归，再改决定这些行为的写入路径。** 每次改动都要说清用户要求改变什么，谁能批准，哪些状态必须保持，下一次输入或重启能观察到什么。实现只应改动获准的范围。第一阶段只治理现有行为，不扩充产品能力。

## 一、从哪里开始

先在临时配置中完成两条对照。测试作者拿到这张表和对应代码就能开始，无需阅读对话归档。

| 操作 | 预期与独立观察值 | 现有证据 | 改动落点 |
|---|---|---|---|
| 用户只把视频「下一帧」改为空格，随后播放音频、切到图片、重置该键 | 视频逐帧，音频仍能用空格暂停，图片保持原命令。确认内容应覆盖实际变更范围。记录重置、导入、重启后的有效键 | 历史内存实验发现音频绑定丢失，录制和导入后重置的结果不同。必须在实施基线上再现 | [冲突查询](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/workbench/shortcuts.rs#L80)、[冲突清除](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/mod.rs#L1071)、[运行时绑定](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs#L346) |
| 总宽 900，左右偏好各 342，中间至少 300，右侧先分配。左栏可见 258，向左拖小 1，再取消并放大 | 左栏不得反向增大。取消后左中右仍为 258、300、342，优先级不变。放大到容得下两侧时，偏好仍为 342、342 | 历史纯布局实验得到 341、300、259。总宽正确仍然反向增加 83。没有据此认定原生手势已复现 | [手势](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ui/panels.rs#L352)、[放置与布局](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/kit/dock_panel.rs#L122)、[实窗脚本](../../scripts/test-panel-windows.py) |

先检查今天的版本。如果问题已消失，保留能区分正确与错误行为的最小回归证据并解释保护来自哪里。若预期有争议，分开记录现状和待定选择。禁止把错误结果当长期预期，也不把未决设计写成强制门禁。

## 二、审查结论和证据边界

讨论基于 `69760eb4c356` 及当时工作树的修改。立项时另对照了 [main 的 c4b2c2e1](https://github.com/Alpenl/iris/tree/c4b2c2e1973ffc99854d738a7cc82ff9ef3c8a0f)。两份代码不同，文中的实现定位指向立项基线，历史讨论沿用原行号。本文是工作计划，不能据此声称已修复、已跑 CI 或已做平台验收。

| 判断 | 证据级别 | 应采取的行动 |
|---|---|---|
| 同一动作的冲突预览、修改、重置、派发与提示分开判断 | 源码及早期内存实验 | 复核录制、导入和实际焦点，按目标及作用范围统一判断 |
| 新窗口重置置顶，普通编辑从本窗生效设置重建个人基线 | [副窗初始化](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/workbench/mod.rs#L584)、[普通编辑](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/preset/runtime.rs#L713)、[退出提交](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/preset/runtime.rs#L342) 显示路径不同。最终磁盘表现待测 | 先跑 A 置顶、B 只改语言，检查备份和重启，无需假定并发 |
| 有待发编辑的窗口略过收到的整包设置，仍需继承写保护 | [广播](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager/sync.rs#L65) 与 [接收](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/workbench/mod.rs#L672) 可见条件风险 | 分别测试自然输入和受控交错。普通点击、滚轮是否能同批进入 GPUI 更新尚未证实，不能把隐私回滚称为已复现缺陷 |
| 预设确认丢弃先前展示的影响集合 | [确认入口](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_ctrl.rs#L1090) 与 [保护判断](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/presets_ops.rs#L355) | 让另一窗口在确认期间改变播放来源，验证提交不会扩大授权 |
| 更新策略由窗口模型和进程服务各处理一次 | [进程更新器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager.rs#L162)、[模型中的控制器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/mod.rs#L228)、[恢复协调](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/workbench_ops.rs#L1214) | 对比手动关闭与导入关闭时真实任务的取消次数，不能只看设置页 |
| 页面切换和访问回收在 UI 串联多步 | [change_page](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/layout/catalog.rs#L78) | 用历史返回、插件替换与迟到回执验证，再收窄跨层修改权限 |

历史修复提供两个测试教训。激活请求返回时，下一条指令可能仍指向旧窗口。窗口被遮挡时，业务和磁盘可以已更新，探针仍属于旧帧。分别声明请求已接受、目标已生效、用户已看到、状态已保存中的哪些条件必须满足。不要靠延长等待掩盖选错观察对象。

## 三、状态和修改权限

**一个业务事实由一个位置作最终决定。** 用户、菜单、快捷键、插件可以提出同类请求。执行者负责向系统提交和报告结果。持久化方只接收获准记忆的部分。只读视图、后端观测和临时草稿可以各自存在。

| 业务事实 | 谁决定 | 谁执行或读取 | 必须守住的边界 |
|---|---|---|---|
| 个人偏好、语言、主题、字体、键位、预设定义 | iris-app 的工作台业务维护进程共享决策，PresetRuntime 维护个人基线和覆盖 | WindowManager 管进程生命周期，窗口读取结果，core 负责格式与写保护 | 显式提交本次编辑范围。别窗的临时值不得混进保存、导出、重试 |
| 预设应用、重应用、退出 | AppModel 对照目标、在播来源和用户授权 | WorkbenchController 应用明确覆盖，窗口执行自己的布局要求 | 只脱离用户明确接管的内容，不能用任意一次确认批准新影响 |
| 隐私、安全模式与遥测 | 启动模式及共享隐私选择，AppModel 计算本次可用能力 | 各会话处理切换，Telemetry 执行已允许的策略 | 开再关也必须撤销旧工作。导入不替本机开启数据分享，读失败不覆盖 |
| 媒体打开、暂停、定位、结束推进 | AppModel 协调来源，PlaybackOrchestrator 拥有请求，PlayerMachine 确认媒体 | Session 执行，UI 读取 PlaybackView，WindowManager 仲裁窗口播放 | A→B→A 仍是三次打开。旧回执不提交新目标，片尾与 EOF 不能双重推进 |
| 倍速、音量、字幕、临时控制 | 播放会话与 SessionOwnership 决定控制权 | 工作台仅记忆获准内容，插件接收对应轨道修订 | 用户选相同倍速也可接管。关联的音量与静音一起处理，保留其他窗口实际播放 |
| 目录、队列、历史、书签、进度、片头尾 | CatalogController 持有当前来源，PlayQueue 持有本窗队列 | Store、LocationStore、QueueStore 各按数据语义提交 | 区分播放行、选中行和焦点。保留独立编辑合并、写保护、迟到确认和隐私隔离 |
| 照片、动画、评分、幻灯片、导出 | NativePhotos 持有显示和解码，PhotoEdits 决定编辑和自动前进，SlideshowState 管本轮播放 | Store 提交标注，PhotoTransfer 管导出与取消 | 保存原照片不授予改变当前照片的权利。使用可丢弃副本验证文件操作 |
| 命令、菜单提示与输入 | Keymap 负责绑定，业务动作判定目标，窗口按当前焦点路由 | 菜单、命令面板、按钮呈现对应能力，GPUI 派发 | 区分按住、单击、连发、打开列表与立即修改。局部编辑与平台保留键保留边界 |
| 窗口、面板、侧栏、视频表面 | WindowManager 管实例，WindowGeometryState 管本窗尺寸，PanelWorkspace 管面板，Catalog 管业务页面 | UI 执行，OS 确认，VideoSurface 按有效视口呈现 | 激活、移动、调尺寸与偏好提交分开。用户选择页面和临时展示分开。隐藏主窗侧栏不能关闭独立窗草稿 |
| 浮层、焦点、文本、拖动 | 覆盖层确定当前输入对象，TextInputHub 持有输入会话，各手势持有原始目标 | GPUI 报告焦点、窗口和几何 | 失焦不等于放弃草稿。清除字段时处理所属窗口和捕获。旧手势不能在新对象上提交 |
| 安装、能力、插件窗口与贡献 | PluginHost 管真实生命周期与授权，WindowSession 管本窗实例，PluginController 管业务条件 | 插件请求，宿主裁决，UI 只呈现当前可用贡献 | 可显示、可唤醒、可执行、可交付结果分别判断。禁用、重装和权限变化必须使过期身份失效 |
| 插件页面、目录访问、文档 | CatalogVisitManager、ActiveCustomWorkbench 和文档修订状态各负责自己的提交 | UI 管滚动和选区，存储或插件确认保存 | 访问回收看历史引用。旧保存成功只能确认对应修订。本地笔记保留锁与并发检查 |
| 应用更新、插件更新、账户、退出 | 进程持有实际更新器、插件宿主和账户，WindowShutdownCoordinator 管每窗退出 | 窗口展示状态，发起窗接收独立操作回执 | 相同策略变更只执行一次。关窗不得转交旧审核。退出只提交明确记忆字段和已接受的待保存变更 |

## 四、重构顺序和删除目标

| 顺序 | 跟踪项 | 本阶段交付 | 可以删掉的重复职责 |
|---|---|---|---|
| 1 | [#474 工程治理](https://github.com/Alpenl/iris/issues/474) | 两个样本、错误对照、已有测试入口、合并后组合验证 | 重复的测试准备和靠记忆补断言的步骤 |
| 2 | [#475 偏好与多窗](https://github.com/Alpenl/iris/issues/475) | 先验串行保存，再验实际事件与受控交错，验证失败恢复 | 从整个窗口反推个人编辑范围 |
| 2 | [#480 更新策略](https://github.com/Alpenl/iris/issues/480) | 以进程服务为小样本验证设置生效责任 | 镜像控制任务和设置页额外补调的双重策略 |
| 3 | [#476 动作](https://github.com/Alpenl/iris/issues/476) · [#477 预设确认](https://github.com/Alpenl/iris/issues/477) | 先展示完整影响，再按相同范围提交，覆盖实际输入与命令 | 录制、覆盖、提示的重复判断及无限制确认 |
| 4 | [#478 窗口交互](https://github.com/Alpenl/iris/issues/478) · [#479 插件导航](https://github.com/Alpenl/iris/issues/479) | 统一预览、释放、取消、焦点恢复和访问回收 | 跨模块写字段和由 UI 重做的历史引用判断 |

顺序表示优先级。一个高风险流程没有验收前不继续在其上叠加修改。已确认的数据保护问题可以直接带回归测试修复。找不到现行故障或真实重复调用方时，记录对照后停止结构扩张。每项关闭以自己的 Issue 为准。

**实现约束。** 维持现有 crate 依赖方向，iris-app 不依赖 GPUI。只收窄能绕过必要联动的写入口，不对调用次数设指标。保留独立会话、实际观测和必要缓存。淘汰路径时同步清理旧逻辑、测试、文档，不加兼容开关。不要新增全局状态中心、事件总线、每字段版本系统、全仓行为注册表或只转发的接口。保持配置损坏保护、未知键和可安全保留的扩展列、已发布 SDK 和升级契约。

## 五、如何让后续 AI 找到且维护得起

- 从要改的用户操作搜索现有命令、测试名称和领域方法。先看对应 Issue 的复现与关闭条件，再读相关实现。长篇归档只在追溯分歧时打开。
- 在现有 [PR 模板](../../.github/pull_request_template.md) 的改动和验证段说明允许变化、必须保持、下一次操作，以及和其他分支修改的共享状态。两份修改都影响焦点、隐私、队列或同一偏好时，在最终整合树补一次组合验证。
- 长期约定归 [DECISIONS.md](../DECISIONS.md)，职责归 [ARCHITECTURE.md](../ARCHITECTURE.md)，测试入口归 [TESTING.md](../TESTING.md)。本页固定立项时的判断，执行状态归总单，自动化预期靠行为测试维护。发生有意改变时，同一 PR 解释旧预期为何不再成立。
- 首阶段评估真实的新会话能否从操作找到负责代码及测试。先复用现有入口，再决定是否要补极短索引。暂缓自动加载整份讨论、额外 Hook、规则生成器和按行数或命名设门禁的方案。

## 六、讨论原文和待定选择

[上卷](DISCUSSION-1.md) 收录最初 71 条消息，含 Zed 对照、面板产品评审、AI 查找方案及样张。[下卷](DISCUSSION-2.md) 续录第 72–108 条，含粘贴提案、复核、职责总表和立项请求。[动作明细](ACTIONS.md) 与 [工作簿五张表](ACTION-TABLES.md) 保留评审时的输入、建议和产品选择。

仍需产品判断的例子包括受限拖动产生有效变化后记忆最终可见尺寸还是相对偏好、音频字幕的五项操作范围、图库的返回方式、幻灯片运行中如何采用其他窗口修改的默认值。先用真实任务验证用户能否预测结果、恢复操作、理解重启后的值。未确认前不把讨论里的备选方案作为实现要求。
