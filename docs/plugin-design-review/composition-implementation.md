# 插件组合的具体设计与落地方案

[GitHub 上的设计补充与原文](https://github.com/Alpenl/iris/issues/338#issuecomment-7991761925) · [组合能力总览](composition.md) · [架构评审](README.md) · [复验记录](verification.md)

**先让一个现有工作台用上另一个插件的真实业务。** 深海影院保留原有的 `media.tools` 工具槽和零 Wasm、零权限的清单。观影统计独立安装后，用户可以在影院里重置当前窗口的计时、开关 HUD，随后看到与统计侧栏一致的观影时长。移除统计组件或切回原生播放器，独立播放继续。

本文补充 [#338](https://github.com/Alpenl/iris/issues/338) 的工程设计，沿用原有关闭条件。**首轮验收聚焦命令和状态。** 弹幕、媒体资料、字幕学习、社区听写用于检验后续扩展，逐项决定投入。文末完整收录本轮提问和 18 节答复，含图示、接口草案、代码位置与取舍。

> **阅读时请区分三个范围**
>
> - 源码分析基于 `ba017465de3c` 加当时未提交的工作区。该快照的清单接口为 `0.1.2`，Rust API 和 SDK 为 `0.2.0`，Protocol 与 ABI 均为 `2`。
> - [首轮架构评审和复验记录](https://github.com/Alpenl/iris/issues/338#issuecomment-7991172559) 中的无界面观察只说明当时的行为。下文中冷、热启动差异及组件区域调度的风险来自源码推演。
> - 新动作、事件、状态类型、JSON 和分阶段交付均为提案。本次未改产品代码，未执行这些新接口的运行验证。

### 1. 将首版边界落到作者能独立交付的两个包

| 参与方 | 自己负责 | 不应承担 |
| --- | --- | --- |
| 深海影院 | 保留[工具槽](../../examples/plugins/deep-cinema/assets/cinema.json#L110)，决定位置、空间、页面和导航 | 不写统计插件的 ID，不复制计时器，不解析侧栏文字 |
| 观影统计 | 保留[窗口状态](../../examples/plugins/watch-stats/src/lib.rs#L47)和[已有命令逻辑](../../examples/plugins/watch-stats/src/lib.rs#L320)，提供自己的组件视图和确认结果 | 不操作影院的页面历史，不为每套工作台维护一个分支 |
| Iris | 发现贡献、验证输入和接收方、按需唤醒、跟踪请求、投递确认、回收挂载 | 不增加统计、弹幕或听写专属宿主动作，不共享插件私有存储 |

已有[组件测试包](../../scripts/tests/subtitle_fixtures.py#L561)在槽内执行播放和字幕等宿主动作。新的证明要更进一步。拿同一份未改动的影院包，先单独安装，再装统计提供者。通过可观察的计时归零和 HUD 变化，证明点击已到达正确的 Wasm 实例与窗口。只看到新按钮出现，尚不能证明业务组合成立。

#### 同一功能可以向外开放到四种程度

| 公开项 | 首个场景 | 执行与确认 | 何时引入 |
| --- | --- | --- | --- |
| 命令 Command | 重置计时、切换 HUD | 用户触发，提供者确认自己的业务结果 | 阶段 1 |
| 组件 Component | 在 `media.tools` 嵌入统计控件 | 提供者定义内部呈现，工作台给出空间，宿主管输入和生命周期 | 复用现有组件，阶段 3 再做多形态 |
| 状态 State | 显示时长、同步 HUD 开关 | 提供者持有真值，宿主维护获准字段的快照与订阅 | 阶段 2 从组件自身字段开始 |
| 服务 Service | 查影片资料、查词、生成听写题 | 双方约定有界输入输出，宿主核对用途和对象并交付 | 有独立提供方和消费方后按场景验证 |

一个插件可以担任多种角色。沿用现有 crate、Wasm 控制实例、声明式工作台和按需激活机制。首轮不引入新的通用调度层、插件间直接调用、全局事件广播、递归组件、工作流引擎或界面编辑器。

### 2. 从清单到按钮，公开范围只声明一次

由统计作者在自己的包中增加一份 `component_slots` 贡献，使用 `id = watch_tools`、`slot_kind = media.tools` 和独立视图。视图中的一个按钮可以这样表达。

```json
{
  "kind": "button",
  "id": "reset_timer",
  "action": "invoke_component_command",
  "target": "reset",
  "label": { "value": "重置计时" }
}
```

**公开范围取同包命令声明与该组件显式引用的交集。** `reset` 和 `toggle_hud` 可以挂载。`copy_summary` 即使出现在命令面板中，也不会自动暴露给影院。私有 `Widget.action_id`、外部包加命令名、未声明命令、纯声明包冒充命令提供者均应在校验时拒绝。

1. **区分视图角色。** [包校验](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/package/bundle.rs#L185)目前用 `is_auxiliary: true` 同时表达辅助窗和组件。建议将[校验上下文](../../crates/iris-api/src/workbench_view/validate.rs#L19)改成主视图、辅助窗、组件三种角色。仅组件可用 `InvokeComponentCommand`，主视图仍负责槽位和媒体视口。装饰回退禁止交互，组件不能再开辅助窗或嵌套组件。
2. **保留每份贡献的校验范围。** 在[按钮目标检查](../../crates/iris-api/src/workbench_view/validate.rs#L728)核对引用，在每个已校验组件旁保存自己的命令、绑定、区域及资源范围。整包的 [DerivedWorkbenchScope](../../crates/iris-api/src/workbench_view/validate.rs#L53) 用于安装审核。运行时只能在本次挂载对应的组件范围内解析目标。
3. **静态发现。** [WindowSession::component_slots](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L1172) 可从已启用包发现贡献。列菜单、量布局和展示静态按钮不唤醒 Wasm。宿主区分启动中、不可用和未安装，向用户保留可信的提供者名称。允许同类工具并列，单选服务由用户指定。

### 3. 让一次点击从挂载到回包始终可核对

**先区分安装、运行实例、业务任务、界面挂载。** 同一安装可以服务多个窗口，同一窗口可以挂载同一组件多次。业务任务可以与挂载一同结束，也可以由用户明确独立开启。组件消失只能结束它持有的依赖。

| 要回答的问题 | 宿主保留的身份 | 复核时机 |
| --- | --- | --- |
| 由哪个包执行 | 提供者安装 ID、内容摘要、有效运行绑定 | 发现、唤醒后、交付和回包 |
| 用户点了哪里 | 窗口上下文、工作台实例、槽位、组件、本次挂载 ID、可见页面 | 按下、释放、键盘或辅助功能触发、排队结束 |
| 操作针对什么 | 已校验命令及其参数。依业务增加媒体代次、轨道修订、选区修订或目录条目 | 派发和接收结果，范围只覆盖必要对象 |
| 哪次操作仍有效 | 请求 ID、期限、取消状态。持续展示另有订阅 ID 和修订号 | 完成、取消、撤权、超时、重新挂载 |

[组件渲染](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/layout/mod.rs#L641)在进入槽位时切到提供者上下文。本地的 `SlotMount`、`PageTarget` 与 `mount_history` 能区分重挂和隐藏页面。建议在实际挂载时关联宿主分配的 `Id`，由 `WindowSession` 持有权威记录。GPUI 实体和弱引用留在 `iris`。每帧重绘不创建新挂载，真正卸载再重开同一路径才更换身份。

| 步骤 | 现有落点 | 建议行为 |
| --- | --- | --- |
| 输入 | [统一按钮交互](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L827)、[ButtonMeaning](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/custom_workbench.rs#L989) | 鼠标按下和释放核对同一语义。键盘与辅助功能复用相同的可见性、挂载和模态检查 |
| 受理 | [工作台动作入口](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L1350) | 仅将挂载 ID 和校验过的命令引用交给应用层。由宿主分配请求 ID，不让外层指定提供者 |
| 激活 | [ScopedPendingIntent](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L87) | 插件休眠时按需唤醒。待发项引用同一请求和挂载，保留现有有界队列及超时原则。Ready 后复核本窗口确已接入 |
| 执行 | [WindowSession](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L73)、[Actor](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor.rs#L586) | 控制实例接收有窗口范围的组件事件。只交付本次必要字段，不自动携带普通菜单命令的标注授予或完整播放快照 |
| 回包 | [Hub](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/dispatch.rs)、[应用层分发](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/dispatch.rs#L259) | 核对来源、对象、请求与有效范围。每个请求只接受一次终态，重复和迟到回包不能污染新挂载 |
| 退出 | [退出工作台](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/workbench_ops.rs#L430)、[关闭实例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/reconcile.rs#L31) | 单组件卸载释放自身依赖。退出工作台批量撤销下属挂载。保留拥有其他独立使用者的播放、任务和记录 |

#### 冷启动与热启动必须给出相同的业务结果

当前[等待项校验](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L870)对普通命令检查媒体代次，[已派发事件的范围](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/scope.rs#L75)则把 `Command` 放在窗口上下文中。[等待项替换规则](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L114)还可能合并同插件、同 ID 的命令。需要让排队和立即派发共用同一份有效范围与重复提交规则。

- 窗口级重置遇到换片，只要原挂载、窗口和意图仍有效就可以继续。字幕查询遇到换轨、改选词则取消。页面消失后，原组件未派发请求作废。
- 首版相同挂载、同一命令在途时禁用重复触发。每个已受理请求最多派发一次。其他窗口和挂载的操作不能被合并。队列拒绝、超时和取消要结束等待状态。
- 后续有确认状态后，开关优先提交明确目标值。连续拖动留在宿主预览，释放后提交。新查询可替换旧查询，持久化写入不自动重放。

### 4. 区分宿主直接操作、插件业务和自动化

| 操作 | 接收方与确认依据 | 失败或被阻止时 |
| --- | --- | --- |
| 用户在明确标值的控件选择 1.5× | [原生播放操作](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L88)校验数值，播放器接受后才记手动接管 | 不显示已调速，不转移控制权 |
| 用户重置观影时长 | 统计提供者确认本窗口状态已变更 | 保持原显示或重新取快照，提示实际结果 |
| 插件自己提出调速 | [自动化仲裁](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/dispatch.rs#L349)判断手动接管、冲突与规则归属 | 保留真实仲裁结果，不能由同批 Toast 宣布成功 |

[普通交互发送入口](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L825)的用户发起标记会影响[剪贴板与预设等命令校验](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor/mailbox.rs#L682)。组件点击仅证明用户触发了眼前的操作，不能让整批附带命令获得同样的权限。第一版建议用专门的组件事件和显式完成消息，继续经过现有 Wasm 宿主。

```text
用户点击 → 校验并受理 → 等待激活（如需）→ 再校验 → 派发一次
    HostEvent::ComponentCommand { request_id, component_id, command_id }
    HostCommand::CompleteComponentCommand { request_id, outcome }
提供者可确认 Applied / Rejected / Failed
宿主另行判断拒绝授权、目标失效、取消、超时和结果未知
```

[Actor 处理回复](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor.rs#L619)时，空的成功列表不会生成更新。[有界轮询](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/client.rs#L461)还可能拆开同一批命令。因此，收到 Toast、观察到一帧 UI 变化、Wasm 正常返回都不足以证明业务完成。首版只接收能在一次事件处理内完成的提供者操作，缺少对应完成结果时不得显示成功。状态和结果需要能按请求与修订核对，不能靠到达顺序。操作已派发后失去确认，界面可放弃等待，但不能推断外部写入已撤销。

### 5. 让多个界面读到同一个确认状态

现有统计插件会从 [WindowState 生成状态栏、侧栏和 HUD](../../examples/plugins/watch-stats/src/lib.rs#L111)。保留这份业务状态，先公开窗口级 `watched_ms` 和 `hud_enabled`。计时单位固定为毫秒，HUD 采用布尔值。影院不解析任何本地化字符串。

| 解决的问题 | 建议做法 |
| --- | --- |
| 绑定如何表达 | 保留宿主原有的 [ViewBinding](../../crates/iris-api/src/workbench_view/schema.rs#L35)。新增组件自有字段引用，宿主先保留类型，再在[展示环节](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L610)应用时间格式和语言。等外部作者重绘有真实需求时，再增加按局部依赖名引用其他能力 |
| 如何订阅 | 首次实际使用时创建有界订阅，`ObserveComponentState` 指明订阅、组件与字段。提供者通过 `PublishComponentState` 返回完整快照及修订号，后续仅在相关值变化时更新 |
| 如何处理逆序 | 修订只在对应提供者、窗口和有效订阅内比较。重置后的 103 先到，旧的 102 不能覆盖零值。重挂取得新快照，不能把旧订阅的数字直接与新订阅比较 |
| 如何控制开销 | [现有 Tick](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/dispatch.rs#L89)可用于计算时长。按秒显示的控件只在展示值改变时刷新，不在 GPUI 每次绘制时进入 Wasm。不为预留空间、隐藏工具或枚举目录唤醒无关插件 |
| 统计从何时开始 | 首次使用才激活的插件只能记录此后的实际观看。用户希望从播放开始就统计时，单独启用自动统计。用独立的运行理由表达这一选择 |
| 如何处理多个入口 | 侧栏、组件和 HUD 操作落在同一份窗口状态。原生展示仍可使用现有 UI 命令。重置和 HUD 切换后由提供者发布确认值，其他界面不保存第二份业务配置 |

#### 动态区域与退出清理

[区域请求](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L291)按插件、区域和媒体代次登记，而[当前刷新逻辑](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L1164)主要从主工作台查区域和画布。首轮复验已经观察到退出后有区域继续保留实例。独立组件的画布是否会因此缺少动态更新，还需要实窗验证。

建议调度时使用实际挂载的提供者、区域和画布，关联本次刷新请求。卸载时一并释放待发请求、拖动预览、订阅、区域节点和保留理由。同一媒体上重开同名区域也不能接收旧回复。暂时无法支持的组合应在校验阶段给出明确诊断。

检查回收时先核对[会话保留的依赖](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L744)，再核对[实际 UI 内容](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui/slots.rs#L232)。统计插件在 [WindowOpened](../../examples/plugins/watch-stats/src/lib.rs#L183) 就可能发布侧栏和状态栏。应分别验证移除组件后仅该挂载的依赖清零，以及最后一个真实使用者离开后实例能待机回收。保留独立 WebDAV 流、用户开启的弹幕、授权仍有效的已交付字幕和已保存笔记，取消只为旧页面服务的查询与未完成交互。

### 6. 用四个场景决定后续契约

#### 阶段 3 · 同一个弹幕插件，三种交互深度

极简播放器只留开关，影院提供完整抽屉，动漫工作台按获准字段重绘密度旋钮和时间轴分布。组件提供者声明同一贡献的图标、紧凑、标准或面板形态及最小尺寸，工作台给出方向、容量和溢出方式，宿主每次只选一种可用形态。窄槽放不下完整面板时保留菜单入口或移到“更多”。用户在允许的区域调整顺序和隐藏，隐藏控件不关闭独立业务。

排序偏好可按工作台安装、槽位、提供者安装、组件 ID 关联。包摘要用于运行时验真，普通升级不应无故重置布局。偏好不产生授权。键盘、辅助功能、触控和鼠标应共享焦点恢复及取消语义。

只有确实需要重绘时，才引入提供者的 `provides` 和消费者的 `uses`。消费方通过局部名称 `danmaku` 引用精确版本的契约，由用户选择提供者。首次可验证 `enabled`、`opacity`、`density` 与显式设值操作。热度查询只传时间范围及有上限的采样数量。[现有 Range 校验](../../crates/iris-api/src/workbench_view/validate.rs#L599)绑定定位动作，应分别定义数值预览、提交和确认，避免沿用媒体定位的业务假设。

#### 阶段 4 · WebDAV 与独立影片资料

以 [CatalogEntryKey](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/catalog_visits.rs#L49) 的提供者安装、来源和条目三元身份关联资料，沿用[目录访问记录与分页](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/catalog_visits.rs#L358)。先显示原目录，再为可见项请求已获准的片名、年份匹配。元数据服务拿不到连接配置、完整路径、凭据和播放地址。海报由受控引用交付。翻页和更换来源时取消失效请求，防止同名影片串图。

WebDAV 拥有目录，资料提供者拥有查询和服务缓存，宿主保存用户确认的候选选择。更换工作台后仍能使用已确认的匹配。断网、误匹配和海报失败均保留原始条目及播放入口。全库扫描需要单独发起并能取消。

#### 阶段 5 · 字幕、词典与生词本

参考 [SubtitleTransferGrant](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/subtitle_transfer.rs#L70) 和[撤销机制](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/subtitle_transfer.rs#L228)，由宿主维护含媒体、轨道、修订和选择身份的文本对象。查词只交付词与必要语言。改选词时撤销旧查询，换轨或换片使旧选择失效。在线服务单独确认接收方和用途，不能隐式转交整条字幕。

用户确认单词及例句后，另发保存请求。写入确认要关联目标生词本、操作 ID 和记录身份。未确认时先查询结果，有重复提交保护才考虑按同一身份重试。关闭学习页面不删除已保存记录，查询或翻译失败仍可重播原句。

#### 阶段 6 · 社区听写契约

用一份有命名空间和精确版本的契约，让两个独立包约定选中句子、语言、难度、题型及返回的挖空范围、提示、可接受答案。共同样例明确字符计量方式、边界、大小上限和错误。双方同名同版但结构不一时拒绝连接。单位改变需要升级业务契约，宿主不猜测语义。

仅接受有界标量、枚举、列表、记录与宿主已有的受控资源引用。发现时比对契约，交付和回包时核对授权、来源、对象、结构与预算。先采用一次请求、一次结果，下一步由新的明确操作发起。社区契约不能创建系统权限、加载任意代码、读取私有存储或扩展资源类型。

### 7. 实施顺序和证据

| 顺序 | 代码与作者工具落点 | 要交付的证据 |
| --- | --- | --- |
| A · 固定边界 | `iris-api` 视图角色、命令目标、事件和完成结果，`iris-plugin-host` 包校验，SDK 和 CLI 诊断 | 真实统计包通过。缺入口、未知命令、跨包目标、错误视图和回退交互均被拒绝，诊断指出文件与字段 |
| B · 完成阶段 1 | `iris` 输入与挂载、`iris-app` 意图和仲裁、`WindowSession` 与 Actor 的受限交付，统计示例 | 原影院包不变。不同窗口与两个同名提供者分别执行，冷热启动各一次。受理、执行、确认各有记录 |
| C · 完成阶段 2 | 组件状态和快照、订阅、区域与挂载回收，统计侧栏和 HUD | 原生入口与影院双向操作后显示一致。逆序、重挂、撤权、更新、卸载重装不串状态。最后使用者退出可待机 |
| D · 回归与发布 | [现有实窗套件](../../scripts/test-window-interactions.py#L1438)、SDK 测试、官方包、示例、模板、目录、CLI、文档与社区验收 | macOS 和 Windows 各附实窗记录。最低宿主、候选宿主、冻结样本、原地升级分别给出加载与行为结果 |
| E · 阶段 3–6 决策 | 弹幕、资料、学习、听写逐项核对真实作者和消费者 | 记录继续、延期或放弃的理由，维持本单原有关闭范围 |

#### 首轮最容易遗漏的验收用例

| 注入条件 | 观察什么 |
| --- | --- |
| 无统计包、无关包很多、安全模式 | 原生播放和退出可用。静态发现不执行无关 Wasm，安全模式零插件执行 |
| 同窗同名挂载、双窗同名提供者 | 一次点击只改对应窗口和提供者，另一个挂载不丢请求 |
| 按下后换页、激活中退出、同片重开或换包 | 旧动作没有被改派，迟到回包不覆盖新状态 |
| 冷启动时双击、队列满、拒绝或超时 | 不重复执行、不永久等待、不误报成功。提交结果未知时不自动再写一次 |
| 空成功回复、乱序状态、拆批送达或重复完成 | 无明确结果不显示成功，同一请求只完成一次，旧修订不回写 |
| 手动调速后插件自动调速、用户再明确选值 | 后台规则不能抢回控制权。用户有效选值走原生路径，播放器拒绝时不显示成功 |
| 移除组件但保留侧栏、HUD 或另一窗口的流 | 该挂载的占用归零，独立业务不受影响。移除最后一项独立依赖后再检查待机 |

协议发布前分别评估清单最低版本、Rust 源码兼容性、通信协议与 ABI。新事件仅交付给明确支持的包，旧宿主明确拒绝未满足的必需能力。破坏已发布 Rust 契约时按仓库规则升版切断，同步官方包和生态验证。具体版本取决于届时已发布基线，本提案不预占版本。

**最终的判断依据是用户可观察的结果。** 两位作者按文档分别打包，安装组合后状态可信、操作可确认、卸载可恢复。任何一方都不需要为了另一方硬编码插件 ID。

---

下方保留本轮提问与答复全文，包括原文中的时点、示意代码与未验证说明。原文中的本机绝对路径已改为仓库相对链接，行号对应本轮评审时的工作区。

<details>
<summary><strong>第三轮讨论原文 · 具体设计与落地（提问、完整 18 节答复、示例与图表）</strong></summary>

**提问**

详细展开，结合现有的代码，谈谈具体应该怎么设计和落地。先不改代码。

**答复原文**

结合当前 Iris 的代码重新梳理了一遍，我认为 [#338](https://github.com/Alpenl/iris/issues/338) 中提出的组合能力，有相当不错的落地基础。

尤其是当前工作区尚未提交的这部分改动，已经解决了不少工作台内部的身份、导航、输入和自动化归属问题。接下来完全可以在现有架构上继续发展。

但我会在上一轮方案的基础上，进一步明确一个核心设计原则。

> **Iris 应该允许插件公开自己的功能、数据和界面，并允许其他插件独立消费这些公开内容。整个组合过程由宿主管理，业务状态始终由实际提供者负责。**

这个原则听起来简单，真正落地时，需要贯穿插件清单、声明式 UI、Wasm 协议、运行时调度、生命周期和权限系统。

下面我从现有代码出发，具体展开。

---

# 一、先看现有架构已经走到了哪里

本次以本地 `main@ba017465` 加当前工作区改动为基线。当前工作区中的插件接口为 `0.1.2`，Rust API 和 SDK 包为 `0.2.0`。这里讨论的是这份源码，不能直接等同于线上已发布版本。

## 1.1 当前已经存在的组合基础

| 模块 | 已有能力 | 我的判断 |
|---|---|---|
| `iris-api` | 插件清单、声明式视图、动作、数据绑定、组件槽 | 适合继续扩展公开契约 |
| `iris-plugin-sdk` | Wasm 开发、事件处理、UI 构造、宿主调用 | 应进一步降低发布与消费能力的开发成本 |
| `iris-plugin-host` | 安装身份、权限、实例管理、请求、取消、资源限制 | 适合承担跨插件组合的执行边界 |
| `iris-app` | 工作台状态、用户操作、媒体对象、自动化仲裁 | 适合承担组合业务的协调 |
| `iris` | GPUI 渲染、交互、布局、焦点、辅助功能 | 负责组合后的最终呈现 |
| `iris-core` | 播放会话、控制权、播放器状态 | 继续保持与具体插件业务无关 |

现有的依赖方向也非常适合这个目标。

```mermaid
flowchart TB
    A["iris<br/>原生界面、布局、交互"]
    B["iris-app<br/>工作台、用户意图、业务协调"]
    C["iris-plugin-host<br/>发现、授权、调度、执行、取消"]
    D["iris-core<br/>播放会话、控制权、媒体"]
    E["iris-api<br/>公开数据契约"]
    F["iris-plugin-sdk<br/>插件开发工具"]

    A --> B
    B --> C
    C --> D
    A -.-> E
    B -.-> E
    C -.-> E
    F --> E

    C --> G["媒体源插件"]
    C --> H["功能插件"]
    C --> I["工作台插件"]
```

我没有看到需要引入新的独立运行时、跨进程插件通信、额外插件管理服务或者新公共 crate 的理由。

现有结构的主要缺口，是**跨插件协作的表达能力和运行语义**。

---

## 1.2 现在的组件系统实际是怎样工作的

目前的组件声明位于 [ComponentSlotSpec](../../crates/iris-api/src/v2/manifest.rs#L43)。

```rust
pub struct ComponentSlotSpec {
    pub id: String,
    pub slot_kind: String,
    pub view: String,
    pub title: Option<String>,
}
```

例如深海影院目前已经提供了一个工具区域。

[deep-cinema/assets/cinema.json](../../examples/plugins/deep-cinema/assets/cinema.json#L110)

```json
{
  "kind": "slot",
  "id": "tools",
  "accept": "media.tools"
}
```

其他插件可以声明。

```json
{
  "component_slots": [
    {
      "id": "quick_tools",
      "slot_kind": "media.tools",
      "view": "assets/tools.json",
      "title": "快捷工具"
    }
  ]
}
```

现在的运行路径大致如下。

```text
深海影院声明 media.tools
          │
          ▼
工作台视图解析与校验
          │
          ▼
WindowSession::component_slots()
          │
          ▼
按 slot_kind 查找所有可用贡献
          │
          ▼
render_slot()
          │
          ▼
切换到组件提供者的渲染上下文
          │
          ▼
渲染该提供者的声明式视图
```

对应的几个关键实现。

- [组件发现](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L1172)
- [组件包校验](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/package/bundle.rs#L185)
- [组件渲染](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/layout/mod.rs#L641)
- [组件作用域切换](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L529)

这里已经做对了很多事情。

1. 组件可以由独立插件提供。
2. 组件与外部工作台可以分别安装。
3. 组件使用自己的资源和视图。
4. 内部控件 ID 有独立作用域。
5. 组件不能递归嵌套其他组件。
6. 组件发现能够利用尚未启动的插件声明。
7. 当前工作区已经为组件挂载建立了独立的生命周期身份。

这些都应该保留。

## 1.3 真正的结构性限制

现在所有声明式工作台按钮使用的都是 [ViewAction](../../crates/iris-api/src/workbench_view/schema.rs#L84)。

```rust
pub enum ViewAction {
    SeekAbsolute,
    TogglePlayback,
    ToggleFullscreen,
    OpenAuxiliary,
    BrowseSource,
    OpenEntry,
    PlayEntry,
    EntryActions,
    ChooseSubtitle,
    TranslateTrack,
    NavigateBack,
    NavigateTo,
}
```

数据绑定同样由宿主预定义。

[ViewBinding](../../crates/iris-api/src/workbench_view/schema.rs#L35)

```rust
pub enum ViewBinding {
    PlaybackPosition,
    MediaTitle,
    LyricsCurrentLine,
    MediaSources,
    SourceEntries,
    SelectionName,
    ItemName,
    ItemThumbnail,
}
```

因此，一个组件插件可以贡献播放按钮、字幕按钮、全屏按钮。

但它无法自然地声明以下内容。

```text
显示我自己的统计时间
调用我自己的重置计时
展示我自己的下载进度
打开我自己的业务设置
调整我自己的弹幕密度
```

现有的 [组件槽测试夹具](../../scripts/tests/subtitle_fixtures.py#L561) 也能说明这个问题。

测试组件实际嵌入的是 `toggle_playback`、`translate_track` 等宿主动作。这证明了独立组件可以挂载和交互，但还没有验证独立插件的业务能力可以被组合。

与此同时，普通插件自己的 [Widget::Button](../../crates/iris-api/src/workbench.rs#L412) 已经支持 `action_id`，可以把操作送回自己的 Wasm 实例。

所以目前形成了两套能力。

| 能力 | Widget | Workbench / Component |
|---|---|---|
| 插件自有业务按钮 | 支持 | 缺少 |
| 声明式自由布局 | 有限 | 支持 |
| 宿主数据绑定 | 由插件构造数据 | 支持 |
| 插件业务数据绑定 | 插件自行生成 UI | 缺少 |
| 被其他工作台嵌入 | 缺少标准路径 | 支持 |
| 静态展示无需启动 Wasm | 有限 | 支持 |

**接下来最有价值的工作，是把插件的业务能力接入声明式组合体系。**

---

# 二、我建议建立的完整组合模型

我会把插件可以公开的内容分成四类。

| 公开内容 | 举例 | 使用者获得什么 |
|---|---|---|
| Command · 命令 | 重置计时、打开设置 | 一个可以触发的操作 |
| Component · 组件 | 统计卡片、弹幕控制器 | 一段可以嵌入的界面 |
| State · 状态 | 已观看时长、弹幕密度 | 可以持续展示的业务状态 |
| Service · 服务 | 查询词典、获取影视资料 | 有输入输出的业务请求 |

上一轮讨论的三种组合深度仍然成立。这里把能力组合拆成了状态和服务，因为两者的运行方式差异很大。

```mermaid
flowchart TB
    subgraph Consumer["消费者"]
        W["深海影院"]
        L["学习工作台"]
        M["极简播放器"]
    end

    subgraph Host["Iris 宿主"]
        D["声明发现与提供者选择"]
        P["用户授权与对象身份"]
        R["请求交付与结果校验"]
        S["状态订阅与组件生命周期"]
    end

    subgraph Provider["提供者"]
        A["观影统计<br/>命令、组件、状态"]
        B["弹幕插件<br/>命令、组件、状态、服务"]
        C["WebDAV<br/>媒体源"]
        E["词典插件<br/>服务"]
    end

    W --> D
    L --> D
    M --> D
    D --> P
    P --> R
    P --> S
    R --> A
    R --> B
    R --> C
    R --> E
    S --> A
    S --> B
```

这里的四种公开内容是产品和协议层面的分类。我不会一开始就为它们分别建立四套 Manager、Registry 和执行器。

首先利用已有的清单、组件、事件分发和请求机制解决真实场景。

---

# 三、第一阶段：让组件能够调用提供者自己的命令

这是我认为目前最应该做的事情。

## 3.1 使用现有的观影统计插件验证

现有的 [watch-stats/plugin.json](../../examples/plugins/watch-stats/plugin.json) 已经声明了这些命令。

| 命令 | 现有功能 |
|---|---|
| `reset` | 重置当前窗口观影计时 |
| `toggle_hud` | 切换 HUD |
| `toggle_subs` | 切换字幕 |
| `copy_summary` | 复制媒体摘要 |
| `open_settings` | 打开设置 |

插件内部也有明确的状态模型。

[WindowState](../../examples/plugins/watch-stats/src/lib.rs#L47)

```rust
struct WindowState {
    last_tick_ms: Option<u64>,
    watched_ms: u64,
    // ...
    hud_enabled: bool,
    // ...
}
```

具体业务逻辑已经集中在 [handle_action](../../examples/plugins/watch-stats/src/lib.rs#L320)。

这意味着，它非常适合成为第一位真实的组件提供者。

期望效果如下。

```text
┌─────────────────────────────────────────────────────────────┐
│  深海影院                              已观看 02:16:38    ⋯  │
│                                                             │
│                                                             │
│                           视频                              │
│                                                             │
│                                                             │
├─────────────────────────────────────────────────────────────┤
│  ▶  01:23:45 ━━━━━━━━━━━━━━━━━   字幕  翻译  统计  HUD  全屏 │
└─────────────────────────────────────────────────────────────┘
```

第一阶段可以先只实现底部的两个按钮。

- 重置计时。
- 切换 HUD。

深海影院保持现有工具槽，观影统计增加自己的组件声明。

以下 JSON 和 Rust 均为**建议设计**，尚未写入源码。

```json
{
  "component_slots": [
    {
      "id": "watch_tools",
      "slot_kind": "media.tools",
      "view": "assets/watch-tools.json",
      "title": "观影统计"
    }
  ]
}
```

`watch-tools.json` 可以写成。

```json
{
  "kind": "flow",
  "direction": "row",
  "gap": 6,
  "children": [
    {
      "kind": "button",
      "id": "reset_timer",
      "action": "invoke_component_command",
      "target": "reset",
      "label": {
        "value": "重置计时"
      }
    },
    {
      "kind": "button",
      "id": "toggle_overlay",
      "action": "invoke_component_command",
      "target": "toggle_hud",
      "label": {
        "value": "HUD"
      }
    }
  ]
}
```

新增一个通用动作。

```rust
pub enum ViewAction {
    // 现有动作

    InvokeComponentCommand,
}
```

这里最关键的设计是 `target` 的含义。

`reset` 只能解析为**当前组件所属插件已经在清单声明、又由该插件自己的组件视图明确引用的命令**。

不允许出现下面这样的调用。

```json
{
  "action": "invoke_component_command",
  "target": "another-plugin:delete_record"
}
```

也不允许外层工作台通过字符串指定任意安装的插件。

第一阶段，组件提供者同时编写业务命令和组件描述，因此它自己的按钮引用就是明确的公开选择。无需再要求它重复填写一份相同的命令列表。

将来如果允许其他作者完全重绘这个按钮，才需要独立声明可供外部消费的操作。

---

## 3.2 安装阶段应该如何校验

这里需要调整现有的工作台校验上下文。

现在 [WorkbenchValidationContext](../../crates/iris-api/src/workbench_view/validate.rs#L19) 主要通过 `is_auxiliary` 判断视图类型。

而在 [bundle.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/package/bundle.rs#L185) 中，组件也采用了 `is_auxiliary: true`。

这在现有能力下可以复用一部分限制，但加入组件自有命令之后，两者的语义已经不同。

我建议将其收敛为明确的视图类型。

```rust
pub enum ViewRole {
    Main,
    Auxiliary,
    Component,
}
```

各类视图的行为单独定义。

| 能力 | 主工作台 | 辅助窗口 | 嵌入组件 |
|---|---|---|---|
| 媒体视口 | 允许 | 禁止 | 禁止 |
| 嵌入其他组件 | 允许 | 禁止 | 禁止 |
| 宿主播放动作 | 允许 | 允许 | 允许 |
| 内部分页 | 允许 | 允许 | 允许 |
| 打开工作台辅助窗 | 允许 | 禁止 | 禁止 |
| 调用组件自身贡献命令 | 禁止 | 禁止 | 允许 |
| 访问其他插件私有命令 | 禁止 | 禁止 | 禁止 |

现有 [validate_button_target](../../crates/iris-api/src/workbench_view/validate.rs#L728) 就是适合增加此类约束的位置。

至少校验以下条件。

- 当前视图确实属于组件。
- 提供者存在 Wasm 入口。
- `target` 是合法命令 ID。
- 命令已经在同一份 manifest 中声明。
- 命令引用不能跨包。
- 动作不能出现在装饰区域的静态回退节点中。
- 使用该动作的包声明了相应最低接口版本。

同时扩展 [DerivedWorkbenchScope](../../crates/iris-api/src/workbench_view/validate.rs#L53)，记录组件实际使用的命令和数据范围。

这里需要保留**每个组件自己的校验结果**。

目前 `ValidatedWorkbenchBundle` 会把主视图、辅助视图和组件的部分信息合并进同一份 `derived_scope`。

加入业务动作后，宿主需要知道某个命令究竟来自哪个组件。只保留整包范围会丢掉这层信息。

我倾向于让已校验的组件记录同时保存视图与自身范围。

```rust
struct ValidatedComponent {
    view: WorkbenchViewDoc,
    scope: DerivedWorkbenchScope,
}
```

整包摘要仍可用于安装审核，组件实际执行时使用自身校验范围。

---

# 四、运行时设计：一次点击究竟应该怎样执行

这里是整个方案中最重要的部分。

如果只是新增一个 `ViewAction`，然后在按钮点击时调用现有的 `invoke_command()`，很多真实场景仍然会出现问题。

## 4.1 现有代码已经有了良好的组件身份基础

当前工作区中新增的 [SlotMount](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L321) 很有价值。

```rust
struct SlotMount {
    generation: u64,
    pages: Weak<RefCell<WorkbenchPages>>,
    host_path: String,
}
```

[PageTarget](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L328) 已经能够核对工作台实例、所在页面、宿主路径和组件是否仍然存在。

[mount_history](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/layout/mod.rs#L607) 使用 GPUI 的实体身份区分真正的挂载生命周期。

这意味着下面两个组件即使路径相同，也有机会被正确区分。

```text
第一次进入影院
    统计插件 / watch_tools / 挂载 101

退出影院

第二次进入影院
    统计插件 / watch_tools / 挂载 208
```

第一次挂载的旧回调不应该影响第二次。

目前这套机制主要解决了 GPUI 层的交互有效性。

我建议把它的有效范围进一步延伸到 `iris-app` 和 `iris-plugin-host`。

## 4.2 建立贯穿运行时的挂载身份

建议每一次实际挂载都有一份宿主持有的记录，概念上包含以下字段。

```rust
struct ComponentMount {
    id: Id,
    workbench_instance_id: Id,

    installation_id: String,
    content_digest: [u8; 32],

    component_id: String,
    slot_id: String,
}
```

窗口由所属 `WindowSession` 隐含确定。

这里需要注意，GPUI 的实体 ID 和宿主配发的挂载 ID 可以在挂载时建立对应关系。`iris-app` 和 `iris-plugin-host` 不应依赖 GPUI，也不需要接收 GPUI 对象。

每个字段都对应一个明确的失效场景。

| 身份 | 防止的问题 |
|---|---|
| 安装 ID | 卸载后安装同名插件，旧请求错误交付 |
| 内容摘要 | 插件升级后旧版本操作继续执行 |
| 工作台实例 ID | 退出影院后旧控件继续操作 |
| 挂载 ID | 同一影院移除组件再重新添加 |
| 组件 ID | 同一插件有多个不同功能组件 |
| 槽位 ID | 同一组件在多个位置独立出现 |
| 请求 ID | 同一按钮的不同操作与回复混淆 |

这些身份绝大多数已经存在于 Iris 的不同位置。

现在需要做的是把它们在组合流程中连接起来。

实际执行可以只传宿主分配的挂载 ID 和请求 ID。其他信息在宿主记录中查找，避免由插件反复提交整套身份。

---

## 4.3 完整的按钮执行链路

```mermaid
sequenceDiagram
    participant U as 用户
    participant UI as GPUI 工作台
    participant A as iris-app
    participant H as iris-plugin-host
    participant P as 观影统计 Wasm

    U->>UI: 点击重置计时
    UI->>UI: 检查控件、页面、挂载和输入
    UI->>A: 提交挂载 ID 与命令引用
    A->>H: 校验提供者和公开范围
    H->>H: 分配请求 ID

    alt 插件尚未启动
        H->>P: 按需启动
        H->>H: 再次校验挂载与安装身份
    end

    H->>P: 交付受限组件命令
    P->>P: 修改当前窗口计时
    P-->>H: 返回业务结果与最新状态
    H->>H: 校验请求、来源和有效期
    H-->>A: 已确认结果
    A-->>UI: 更新显示
    UI-->>U: 计时归零
```

具体落到代码中，至少涉及以下几个位置。

| 位置 | 应承担的职责 |
|---|---|
| [组件渲染](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/layout/mod.rs#L641) | 拿到提供者身份，建立挂载关系 |
| [按钮交互](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L827) | 绑定挂载、检查用户输入 |
| [按钮语义](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/custom_workbench.rs#L989) | 判断按下和释放是否仍是同一操作 |
| [执行工作台动作](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L1350) | 将已验证的操作交给应用层 |
| [插件生命周期](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L269) | 处理按需启动、排队和取消 |
| [窗口宿主](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L73) | 校验贡献归属并管理实际请求 |
| [Wasm Actor](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor.rs#L586) | 执行插件代码、校验回复 |
| [结果分发](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/dispatch.rs#L259) | 处理结果及用户反馈 |

现有工作台按钮已经统一了 Canvas、Flow、鼠标、键盘和辅助功能输入。

这条统一路径应继续保留。新增组件动作接入相同的执行入口。

---

# 五、必须解决的一个问题：冷启动和热启动语义一致

这部分是阅读当前源码后，我认为必须提前处理的事情。

## 5.1 当前已有的排队机制

[ScopedPendingIntent](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L87) 已经包含。

```rust
pub struct ScopedPendingIntent {
    pub plugin_id: String,
    pub installation_id: String,
    pub content_digest: [u8; 32],
    pub generation: Generation,
    pub kind: PendingIntentKind,
    pub created_at: Instant,
}
```

当前还规定了每窗口最多 32 个等待项，以及 30 秒的等待期限。

这套机制可以继续利用。

但是存在两个值得注意的地方。

### 第一，命令的有效范围存在不一致

当前 [validate_pending_intent](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L870) 中，普通排队命令默认会检查媒体代次。

而宿主 [event_scope](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/scope.rs#L75) 对已经交付的 `HostEvent::Command` 使用的是 `ContextScoped`。

这样就存在行为差异。

假设用户点击打开观影统计设置，然后立即切换视频。

| 插件状态 | 按现有路径可能发生的行为 |
|---|---|
| Ready | 命令已经进入窗口上下文，可以继续执行 |
| Dormant | 等待激活期间媒体变化，命令可能被丢弃 |

对于一个窗口级设置动作，切换媒体本身通常没有理由让它失效。

### 第二，同名命令可能被合并

当前 [intent_replaces_existing](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L114) 会对同一插件、同一命令 ID 的等待项进行替换。

假设用户快速点击两次 HUD 开关。

```text
第一次点击    打开 HUD
第二次点击    关闭 HUD
```

热启动情况下可能执行两次。

冷启动情况下，两个等待项可能被合并成一次。

最终结果可能不同。

## 5.2 我建议按操作性质决定行为

| 操作 | 等待期间的处理 |
|---|---|
| 打开设置 | 可合并重复打开请求 |
| 设置弹幕密度为 80% | 保留最后一个目标值 |
| 查询选中的单词 | 新选择取消旧查询 |
| 切换 HUD | 首次提交后暂时禁用，或明确排队执行 |
| 重置计时 | 等待确认期间阻止重复提交 |
| 加入生词本 | 使用独立请求身份，防止重复持久化 |
| 请求某媒体字幕 | 换媒体后取消 |

第一阶段甚至无须公开复杂的操作分类。

对组件命令直接规定一个简单行为即可。

> 相同挂载中的同一命令存在未完成请求时，不接受重复触发。每个已接受请求最多交付一次。

第二阶段有可读取的 HUD 状态后，可以进一步使用明确的目标状态。

```text
SetHudEnabled(true)
SetHudEnabled(false)
```

这比多次发送 `ToggleHud` 更适合跨界面协作。

对于两个窗口、同一窗口中多个组件同时操作的情况，提供者仍需按自己的状态顺序确认结果。

---

# 六、业务命令、用户直接操作和自动化必须区分

这也是之前架构评审第二项与第五项汇合的地方。

## 6.1 不能直接复用所有现有用户命令权限

当前 [invoke_command_ref](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs#L269) 会处理当前标注授权、播放快照，并通过 `send_user_event()` 发送命令。

[send_user_event](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L825) 对用户发起的交互有特殊处理。

当前 [命令校验](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor/mailbox.rs#L682) 中，还有依赖 `user_initiated` 的操作，例如复制到剪贴板和激活预设。

这就产生一个设计问题。

假设一个工作台里有一个按钮显示为“查看统计”。

用户点击后，插件同时返回。

```text
重置计时
复制媒体信息到剪贴板
修改倍速
激活另一个预设
```

用户点击行为本身，无法证明这些操作都是用户的真实意愿。

因此，我不会把组件点击简单地转发成一个拥有现有全部用户交互语义的普通命令。

## 6.2 我建议明确三种执行路径

| 类型 | 示例 | 谁判断结果 |
|---|---|---|
| 宿主直接操作 | 用户选择 1.5×、播放、暂停 | 宿主播放会话 |
| 提供者业务命令 | 重置统计、调整弹幕过滤规则 | 功能提供者 |
| 插件自动化 | 根据内容自动调整倍速 | 宿主自动化仲裁 |

例如用户想在统计组件里提供 1.5× 按钮。

建议未来这样表达。

```json
{
  "kind": "button",
  "id": "speed_15",
  "action": "set_playback_speed",
  "value": 1.5
}
```

这个动作由宿主解析，参数由宿主校验，调用现有原生倍速操作。

当前 [playback/actions.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/actions.rs#L88) 已经实现了非常合适的行为。

- 播放器接受调速后才记录用户接管。
- 调速失败时不产生成功 OSD。
- 同一数值的明确选择也可以接管自动化。

应该直接利用这套逻辑。

如果统计插件自己在 Wasm 回复中发送 `SetSpeed`，依旧走 [自动化仲裁](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/dispatch.rs#L349)。

这样，组件作者可以设计控件，宿主仍能理解用户真正选择了什么。

---

# 七、操作结果必须成为正式契约

这一点尤其重要。

如果组合能力没有明确的结果通道，最终很容易出现大量界面显示成功、实际操作失败的问题。

## 7.1 当前的 Wasm 协议缺少什么

现有 [HostEvent::Command](../../crates/iris-api/src/v2/wire.rs#L63) 的结构大致是。

```rust
Command {
    id: String,
    snapshot: Option<PlaybackSnapshot>,
}
```

插件处理后返回一批 `HostCommand`。

现有 [Actor 的回复处理](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor.rs#L619) 还有几个非常关键的特点。

- 只有非空命令列表会生成 `Update`。
- 成功返回空列表并不会产生业务完成通知。
- `Update` 有窗口、代次和用户发起标记，缺少具体组件请求的业务身份。
- [Hub 的有界轮询](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/client.rs#L461) 还可能将同一批命令拆分到不同轮次交付。

这意味着宿主收到一个 Toast，或收到一批 UI 更新，都不足以推断某个具体操作已经完成。

## 7.2 建议增加明确的组件请求与结果

我倾向于新增受约束的组件事件，沿用现有的事件传输和 Wasm 执行机制。

```rust
HostEvent::ComponentCommand {
    request_id: Id,
    component_id: String,
    command_id: String,
}
```

提供者通过明确的结果回复完成操作。

```rust
HostCommand::CompleteComponentCommand {
    request_id: Id,
    outcome: ComponentCommandOutcome,
}
```

业务结果可以从一个很小的集合开始。

```rust
enum ComponentCommandOutcome {
    Applied,
    Rejected,
    Failed {
        code: ErrorCode,
    },
}
```

超时、取消、目标失效、权限拒绝等由宿主判断。

用户在界面层最终见到的状态可以更完整。

| 状态 | UI 应怎么表现 |
|---|---|
| 等待启动 | 显示加载状态 |
| 已提交 | 禁止重复提交 |
| 已完成 | 更新状态并显示必要反馈 |
| 用户拒绝 | 保留原值 |
| 被手动接管阻止 | 明确说明当前由用户控制 |
| 等待冲突裁决 | 打开宿主已有的冲突界面 |
| 目标失效 | 放弃旧界面操作 |
| 执行失败 | 显示错误 |
| 结果未知 | 保留待核实状态，避免自动重复写入 |

这里需要遵守一个非常重要的边界。

**提供者只能确认自己拥有的业务结果。**

观影统计可以确认“计时已经归零”。

它不能通过回复 `Applied` 就证明 mpv 倍速已经修改。

mpv 相关操作必须由播放会话确认。

### 组件命令的第一版限制

我会先将其限定在能够在一次事件处理内完成的业务操作。

例如重置计时、修改插件内存状态、打开插件控制面板。

需要联网的搜索、长时间翻译、持久化提交等，等后面的服务请求模型成熟再接入。避免第一版就需要解决所有异步任务和链式调用问题。

对于重置与 HUD，要求请求结果和相关状态投影具备可核对的关联，不能靠同批命令的排列顺序推断操作成功。

---

# 八、第二阶段：开放插件自身的状态

如果第一阶段让工作台获得了操作能力，那么第二阶段才真正允许工作台作者重新设计功能体验。

## 8.1 观影时长应该怎么开放

现有统计插件通过 [render_ui](../../examples/plugins/watch-stats/src/lib.rs#L111) 生成状态栏、侧栏和 HUD。

它的业务状态由 `WindowState` 保存。

我不会让影院解析状态栏文字。

例如从下面一段文字中提取时间。

```text
已观看 2 小时 16 分钟 · 4K
```

这种做法会依赖语言、格式和插件内部 UI 设计。

应当由统计插件明确提供结构化的状态。

概念上的声明如下。

```json
{
  "states": [
    {
      "id": "watched_ms",
      "type": "duration_ms",
      "scope": "window"
    },
    {
      "id": "hud_enabled",
      "type": "boolean",
      "scope": "window"
    }
  ]
}
```

提供者自己的组件可以使用。

```json
{
  "kind": "text",
  "id": "timer",
  "bind": {
    "state": "watched_ms"
  },
  "format": "time"
}
```

宿主负责数值转换、格式化、国际化和无障碍朗读。

同一份数据可以呈现为。

```text
02:16:38
```

```text
已观看 2 小时 16 分钟
```

```text
今日目标  ▰▰▰▰▰▰▰▱▱▱  68%
```

最后一个例子需要另有目标值与相应计算能力，但不需要统计插件为每种外观重新编写 UI。

---

## 8.2 现有 ViewBinding 应该怎样演进

目前 `ViewBinding` 是一个固定枚举，并且被定义为 `Copy`。

现有 [build_binding_map](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L610) 返回的是。

```rust
BTreeMap<ViewBinding, String>
```

这对于宿主已有的绑定非常方便。

但是如果继续给 `ViewBinding` 添加下面这些成员。

```rust
WatchDuration
DanmakuDensity
DictionaryMeaning
MovieRating
AudioEqualizerGain
```

未来每出现一种插件业务，都要修改 Iris。

我建议保留现有宿主绑定的明确语义，同时允许声明式控件引用受校验的外部状态。

概念上可以这样划分。

```rust
enum BindingRef {
    Host(ViewBinding),

    ComponentState {
        field: String,
    },

    CapabilityState {
        dependency: String,
        field: String,
    },
}
```

其中第一版只需要前两种。

第三种等到确实有工作台需要直接消费其他插件状态时再实现。

状态值也应该有明确类型。

```rust
enum StateValue {
    Bool(bool),
    Integer(i64),
    Number(f64),
    Text(String),
    DurationMs(u64),
}
```

文字长度、数值范围、非法浮点值和字段数量均由宿主限制。

建议将数据解析与显示格式化拆开。

```text
提供者业务状态
        │
        ▼
宿主校验的有类型数据
        │
        ▼
当前挂载允许展示的数据
        │
        ▼
Text / Button / Range
        │
        ▼
本地化与格式化
```

这样未来可以自然支持数值滑杆、布尔开关、进度条和状态颜色。

不需要从字符串反向解析业务数据。

---

## 8.3 状态更新应该采用订阅机制

现有插件有 [Tick 事件](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/dispatch.rs#L89)，当前设计最高约为 5Hz。

观影统计可以继续使用它计算时长。

但影院显示 `02:16:38` 时，没必要每隔 200ms 更新一次文本，更没有必要每次 GPUI 绘制去调用 Wasm。

我建议使用下面的行为。

```text
统计组件第一次实际挂载
          │
          ▼
请求 watched_ms、hud_enabled 的初始快照
          │
          ▼
宿主缓存经过校验的值
          │
          ▼
统计插件仅发布发生变化的状态
          │
          ▼
宿主通知实际订阅者
          │
          ▼
最后一个订阅者退出，解除订阅
```

概念上提供两类消息。

```rust
HostEvent::ObserveComponentState {
    subscription_id: Id,
    component_id: String,
    fields: Vec<String>,
}
```

```rust
HostCommand::PublishComponentState {
    subscription_id: Id,
    revision: u64,
    values: /* 有类型的字段集合 */,
}
```

解除订阅也由宿主明确通知提供者。

第一版可以采用完整状态快照，只有两个字段，没有必要提前设计复杂增量协议。以后遇到大规模状态再决定采用增量更新。

状态在宿主侧需要携带修订号。

例如。

```text
revision 101    watched_ms = 8,200,000
revision 102    watched_ms = 8,201,000
revision 103    watched_ms = 0
```

如果重置后的 `103` 已经到达，迟到的 `102` 必须丢弃。

### 多个组件共享同一份状态

```mermaid
flowchart LR
    P["统计插件<br/>WindowState"]
    H["宿主当前窗口<br/>已校验状态快照"]

    P --> H

    H --> A["原生状态栏"]
    H --> B["影院顶部计时器"]
    H --> C["统计详情卡片"]
    H --> D["HUD"]
```

这张图表示这些呈现应共享相同的业务含义。第一版原生状态栏和 HUD 仍可以由提供者使用现有 UI 命令更新，不必为此重写全部展示路径。

所有展示都以插件内部 `WindowState` 为最终事实来源。

---

## 8.4 一个容易被忽略的问题：谁保证计时持续进行

这里需要给观影统计定义清楚产品语义。

当前它通过 `WindowMap<WindowState>` 保存每个窗口的计时信息，而且没有持久化。

[WindowOpened](../../examples/plugins/watch-stats/src/lib.rs#L183) 发生时，插件会初始化并发送自己的 UI。

如果未来插件按需启动，用户播放了两小时才第一次打开统计组件，它无法凭空知道之前真实观看了多久。

我会明确区分两种产品行为。

| 行为 | 应该如何实现 |
|---|---|
| 从用户打开统计功能开始计时 | 第一次使用时启动插件 |
| 从用户开始播放就自动统计 | 用户单独启用自动统计，宿主按相应条件激活它 |

不能为了让一个工具栏计时器显示数字，就默认启动所有安装的统计插件。

如果统计插件需要在组件退出后继续计算，就应该有独立于组件的运行理由。

这里同样适用于弹幕、学习记录和后台同步。

---

# 九、组件系统本身应该怎样升级

前面解决的是组件能做什么。

接下来还要解决多个组件怎样共同使用有限的界面空间。

## 9.1 当前插槽缺少布局协商

现有 `render_slot()` 会枚举所有匹配的组件，并将它们依次放入区域。

假设用户安装了以下插件。

```text
弹幕
字幕搜索
字幕翻译
观影统计
截图增强
音效
章节标记
学习工具
```

一个工具槽如果全部展开，播放器很容易变成这样。

```text
▶ ━━━━━  字幕 翻译 弹幕 统计 截图 音效 章节 学习  更多……
```

这会破坏工作台作者精心设计的布局。

## 9.2 由工作台声明可用空间

我建议允许插槽提供有限的布局约束。

```json
{
  "kind": "slot",
  "id": "tools",
  "accept": "media.tools",
  "layout": {
    "direction": "row",
    "max_visible": 3,
    "overflow": "menu",
    "allow_reorder": true
  }
}
```

其中最重要的三个属性是容量、溢出方式和用户是否可以调整。

工作台原有的 Flow、Canvas、Pages 等布局仍然决定整体结构。

## 9.3 功能插件可以贡献多种形态

弹幕插件可以提供同一组件的不同表现。

| 形态 | 参考最小宽度 | 展示内容 |
|---|---:|---|
| Icon | 32 | 单独开关 |
| Compact | 96 | 开关、设置入口 |
| Standard | 220 | 开关、透明度、密度 |
| Panel | 320 | 完整设置和过滤规则 |

这里的宽度只是设计示意，实际值应由作者声明并经过布局验证。

关键区别在于，这四种形态应当属于同一项组件贡献。

宿主从其中选择一种适合当前空间的形态。

不能把它理解成四个互相独立的组件，最后全部挂载。

## 9.4 实际效果

**空间充足**

```text
▶ ━━━━━━━━━━━  弹幕 ●  字幕翻译  已观看 02:16  音效  ⋯
```

**窗口变窄**

```text
▶ ━━━━━━━  弹幕  翻译  统计  ⋯
```

**极窄窗口**

```text
▶ ━━━━━  ⋯

更多工具
 ├─ 弹幕
 ├─ 字幕翻译
 ├─ 观影统计
 └─ 音效
```

提供者没有适合当前空间的组件时，可以保留它公开的菜单命令。

连可用命令都没有时，就不显示这项贡献。

不应将大型面板强行缩放成不可操作的控件。

---

## 9.5 用户可以调整到什么程度

建议在现有工作台设置中增加类似这样的区域。

```text
深海影院

播放工具栏                       恢复默认

已显示                         3 / 3
  ⠿  弹幕                    开关
  ⠿  字幕翻译                紧凑
  ⠿  观影统计                自动

更多工具
  ⠿  音效
  ⠿  截图增强

已隐藏
  ○  章节标记
```

排序和隐藏的偏好可以由宿主保存。

持久化时使用稳定身份。

```text
工作台安装身份
    + 插槽 ID
    + 提供者安装身份
    + 组件 ID
```

运行时继续验证内容摘要，但不建议将内容摘要直接作为用户界面偏好的永久主键。否则插件每次普通升级都可能导致用户的排列设置全部失效。

如果插件被卸载重装，新的安装身份不会自动继承旧安装的敏感授权。布局偏好的恢复也要与业务授权分开考虑。

---

# 十、第三阶段：允许工作台完全重新设计其他插件的功能

前两个阶段已经允许功能插件把自己的 UI 放进其他工作台。

但是还有一个更高层的需求。

**工作台作者想完全控制视觉和交互。**

例如动漫工作台想把弹幕密度做成一个圆环，而弹幕插件只提供传统滑块。

这种情况就需要让工作台消费公开能力。

## 10.1 能力依赖应该如何声明

假设弹幕插件公开了一套控制契约。

```json
{
  "provides": [
    {
      "contract": "community.danmaku.control",
      "version": "1.0.0"
    }
  ]
}
```

动漫工作台可以声明。

```json
{
  "uses": [
    {
      "id": "danmaku",
      "contract": "community.danmaku.control",
      "version": "1.0.0",
      "optional": true
    }
  ]
}
```

这里的 `danmaku` 是工作台作者在自己包内使用的局部名称。

没有绑定任何具体插件 ID。

宿主负责把这个依赖解析到用户选择的提供者。

```text
动漫工作台
    │
    └── danmaku
           │
           ├── 弹幕插件 A
           ├── 弹幕插件 B
           └── 弹幕插件 C
```

用户当前选择 B，工作台读取 B 的状态、提交 B 的公开操作。

B 被禁用时，相关功能显示不可用。原请求不能自动转交 A 或 C。

## 10.2 契约本身应该包含什么

以弹幕控制为例。

| 字段 | 类型 | 权限 |
|---|---|---|
| `enabled` | Boolean | 展示 |
| `opacity` | 0–1 的数值 | 展示 |
| `density` | 有界数值 | 展示 |
| `match_status` | 枚举 | 展示 |
| `total_count` | 非负整数 | 展示 |
| `distribution` | 有界时间序列 | 查询 |

独立操作。

| 操作 | 输入 | 返回结果 |
|---|---|---|
| `set_enabled` | Boolean | 实际生效状态 |
| `set_opacity` | Number | 实际生效值 |
| `set_density` | Number | 实际生效值 |
| `rematch` | 当前媒体的受控引用 | 匹配结果 |
| `get_distribution` | 时间范围、采样数量 | 热度序列 |

这套契约让工作台知道数据的业务含义。

它就可以把密度展示为旋钮、滑杆或者分级按钮。

```json
{
  "kind": "range",
  "id": "density",
  "bind": {
    "from": "danmaku",
    "state": "density"
  },
  "action": {
    "from": "danmaku",
    "operation": "set_density"
  }
}
```

这是未来语法示意。

当前 `Range` 的校验与播放定位直接关联，[validate.rs](../../crates/iris-api/src/workbench_view/validate.rs#L599) 还明确要求其动作为 `SeekAbsolute`。

所以不能仅修改一个 JSON 字段就完成这种扩展。这里确实需要重新定义范围控件的数据来源和提交动作。

## 10.3 交互预览与业务提交要分开

假设用户连续拖动密度滑杆。

```text
20% → 25% → 34% → 50% → 66% → 80%
```

如果每次鼠标移动都触发 Wasm、写配置、重新匹配弹幕，效率会非常差。

我建议沿用现有播放进度条的交互思想。

```text
按下
  └─ 读取当前已确认状态

拖动
  └─ 宿主计算局部预览

释放
  └─ 提交目标值

提供者确认
  └─ 更新正式状态
```

如果提供者明确支持实时预览，可以允许有频率限制的预览事件。

取消拖动、切换页面、组件卸载时，未提交预览直接丢弃。

这里可以借鉴现有 [WorkbenchRangeState](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/custom_workbench.rs#L619)，保留几何计算、拖动、取消和提交确认的经验。播放专属的媒体时长、Seek 代次和播放器确认逻辑则继续由播放控件负责。

---

# 十一、从界面组合走向真正的业务组合

前面的设计主要解决用户操作和状态展示。

下面两个场景，需要进一步设计插件之间的数据合作。

## 11.1 家庭影院：WebDAV 加影片资料插件

这是我认为 Iris 最有价值的实际应用之一。

目前 Iris 已经有不错的媒体对象身份基础。

[CatalogEntryKey](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/catalog_visits.rs#L49)

```rust
pub struct CatalogEntryKey {
    pub provider_installation_id: String,
    pub source_id: String,
    pub entry_id: String,
}
```

这非常适合用作影片资料关联的基础。

现有 [CatalogVisitManager](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/catalog_visits.rs#L358) 也已经处理了访问记录、分页、选择和请求归属。

所以我不会要求 WebDAV 在返回 `SourceEntry` 时就包含所有海报和影视资料。

我会采用独立的元数据补充流程。

```mermaid
sequenceDiagram
    participant W as 深海影院
    participant H as Iris 宿主
    participant D as WebDAV
    participant M as 影片资料插件

    W->>H: 打开电影目录
    H->>D: 请求目录
    D-->>H: 返回原始媒体条目
    H-->>W: 立即展示目录

    W->>H: 请求可见条目的影片资料
    H->>H: 检查授权及允许交付的字段
    H->>M: 提交有限匹配信息
    M-->>H: 返回候选资料
    H->>H: 核对条目和请求有效期
    H-->>W: 更新海报、标题与评分
```

### 影片资料请求

例如用户拥有一个文件。

```text
Interstellar.2014.2160p.mkv
```

在用户允许的匹配方式下，可以向影片资料插件交付。

```json
{
  "title_hint": "Interstellar",
  "year_hint": 2014,
  "language": "zh-Hans"
}
```

无须交付以下信息。

- NAS 的服务器地址。
- 连接用户名。
- 认证信息。
- 完整目录路径。
- 实际播放 URL。
- WebDAV 的私有资源句柄。

影片资料插件返回。

```json
{
  "title": "星际穿越",
  "year": 2014,
  "genres": ["科幻", "冒险"],
  "duration_ms": 10140000,
  "poster": {
    "resource": "poster_01"
  }
}
```

其中图片引用需要由宿主管理，并严格限制可访问范围。

### 元数据应该保存在哪里

我会把三类数据分开。

| 数据 | 所有者 |
|---|---|
| 原始目录与媒体条目 | WebDAV |
| 元数据查询、服务缓存 | 影片资料插件 |
| 当前条目采用哪个资料候选 | 宿主保存的用户选择 |

工作台只读取最终组合结果。

一个用户更换影院工作台后，不应该重新匹配全部电影。

### 几个实现细节

- 首次打开目录，原条目立即展示。
- 优先请求可见区域，配合现有虚拟化列表。
- 翻页后取消不再需要的请求。
- 结果绑定条目身份、请求版本和元数据来源。
- 同名影片需要用户纠正时保留候选。
- 刮削失败不影响播放。
- 用户关闭联网资料时，停止后续交付。

如果用户希望离线批量整理整个媒体库，那是独立的后台任务，需要明确的授权、进度和取消入口。

不能由海报墙的显示行为隐式启动全库扫描。

---

## 11.2 字幕学习：多个插件共同创造一项新功能

这个场景可以验证服务组合是否真正成立。

当前 Iris 已经具备一个很值得复用的具体实现。

[SubtitleTransferGrant](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/subtitle_transfer.rs#L70)

它已经考虑了窗口、媒体、轨道、修订、安装、内容摘要和工作台实例等身份。

现有 [SubtitleTransferRegistry](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/subtitle_transfer.rs#L228) 还处理了撤销、过期和提交校验。

这一套机制对于学习场景非常有参考价值。

### 我设想的使用流程

```text
┌───────────────────────────────────┬──────────────────────────┐
│                                   │  字幕                    │
│                                   │                          │
│              视频                 │  01  Where are we?       │
│                                   │  02  I don't know.       │
│                                   │ ▸03  Let's go home.      │
│                                   │  04  Wait a minute.      │
├───────────────────────────────────┼──────────────────────────┤
│           Let's go home.          │  home                    │
│             我们回家吧            │  家，住所，故乡           │
│                                   │  /həʊm/                  │
├───────────────────────────────────┤                          │
│  上一句   重播    下一句   0.75×    │  ＋ 加入生词本           │
└───────────────────────────────────┴──────────────────────────┘
```

需要的协作关系。

| 用户行为 | 参与者 | 允许交付的数据 |
|---|---|---|
| 播放字幕句子 | 工作台、播放会话 | 对应时间区间 |
| 查询单词 | 宿主、词典插件 | 单词、语言 |
| 翻译句子 | 宿主、翻译插件 | 用户选择的句子或获准轨道 |
| 保存生词 | 宿主、生词本插件 | 用户确认的单词及例句 |
| 生成练习 | 宿主、听写插件 | 选中句子、语言、难度 |

这里有一个很重要的设计机会。

### 引入宿主管理的内容选择对象

用户点击字幕中的 `home` 时，宿主可以持有类似这样的记录。

```rust
struct TextSelection {
    id: Id,
    media_generation: Id,
    track_id: i64,
    track_revision: u64,
    selection_revision: u64,
    // 选中的实际内容由宿主管理
}
```

学习工作台可以请求。

```text
查询当前选择
```

宿主重新确认当前选择仍然有效，并将获准的数据交付给词典。

如果用户迅速又选中了另一个词，先前的查询结果不会覆盖当前词义。

对于在线词典，还要确认服务接收方及允许发送的内容。可沿用已有字幕传输的宿主中介原则，避免把敏感正文和不受约束的网络能力同时交给提供者。

### 保存生词应当是独立写入操作

查询单词和保存单词有不同性质。

查询可以随时取消。

保存可能已经产生持久化记录。

因此，一次完整保存至少需要有。

```text
宿主发起请求
    │
    ├─ 写入请求 ID
    ├─ 用户确认的数据
    ├─ 目标生词本
    └─ 操作有效范围
    │
    ▼
提供者确认保存
    │
    ▼
返回记录身份与结果
```

如果写入后响应超时，不能简单地显示失败再自动重试。

对于支持重复提交保护的服务，可以用同一个操作身份查询或重试。无法确认实际结果时，应该告诉用户当前结果尚未确认。

这一点需要在真正引入持久化业务组合之前设计清楚。

---

# 十二、社区自定义能力契约应该怎样落地

这部分是我认为 Iris 能否长期形成生态的关键。

现有 [插件产品设计第六节](../../docs/plugin-workbench/01-product.md#L168) 已经明确了支持标准能力和受约束社区契约的方向。

我赞同这个方向，但建议把社区契约限制在宿主真正能够校验的范围内。

## 12.1 以听写题生成为例

社区作者可以共同定义。

```json
{
  "id": "community.study.dictation",
  "version": "1.0.0",
  "operations": [
    {
      "id": "generate",
      "kind": "query",
      "input": {
        "sentence": {
          "type": "text",
          "max_bytes": 2048
        },
        "language": {
          "type": "text",
          "max_bytes": 32
        },
        "difficulty": {
          "type": "integer",
          "min": 1,
          "max": 5
        }
      },
      "output": {
        "masked_sentence": {
          "type": "text",
          "max_bytes": 2048
        },
        "hint": {
          "type": "text",
          "max_bytes": 512
        }
      }
    }
  ]
}
```

实际完整契约还应包含答案、挖空范围及其单位、错误结果、资源预算等。这里仅展示结构。

提供者和消费者各自随包携带契约定义。

宿主安装检查时确认双方匹配。

| 检查条件 | 处理 |
|---|---|
| 标识不同 | 不匹配 |
| 版本不同 | 不匹配 |
| 同名同版本、数据结构不同 | 拒绝连接 |
| 输入超限 | 拒绝调用 |
| 输出不符合契约 | 拒绝结果 |
| 未获得必要数据授权 | 不交付 |
| 服务不可用 | 当前功能降级 |

现有产品讨论中已经提出了精确版本和结构匹配，我建议继续沿用。

时间单位从毫秒改成秒，即使两边都是整数类型，也必须升级业务契约版本，并提供共同的验证样例。

## 12.2 我会限制第一版支持的数据类型

| 类型 | 用途 |
|---|---|
| Boolean | 开关 |
| Integer | 数量、等级 |
| Number | 密度、比例 |
| Text | 有长度限制的文字 |
| Enum | 有限业务状态 |
| List | 有数量限制的列表 |
| Record | 固定字段对象 |
| ResourceRef | 宿主管理的特定资源引用 |

暂时不支持。

- 任意嵌套的无限 JSON。
- 远程执行脚本。
- 跨插件共享内存。
- 任意文件句柄传递。
- 原始认证信息传递。
- 动态注册新的宿主权限。
- 插件之间直接调用 Rust 或 Wasm 内部函数。

社区契约可以定义新业务。

只有 Iris 本体才能定义新系统权限和新的宿主资源类型。

例如听写插件完全可以自定义题目生成规则，但不能通过声明一种 `raw_file_access` 类型，就获得本地文件访问能力。

## 12.3 不建议第一天就开放任意链式调用

假设未来存在以下关系。

```text
插件 A 调用插件 B
插件 B 调用插件 C
插件 C 调用插件 A
```

会立即产生递归、预算、取消传播和权限来源的问题。

我建议第一版支持明确的单次服务请求。

```text
使用者 → Iris → 提供者 → Iris → 使用者
```

用户执行多步骤操作时，由新的明确操作发起下一步。

例如查词完成后，用户点击保存。

等出现必须由插件主动编排的真实需求，再考虑调用深度、循环检测、总预算和父子请求取消。

---

# 十三、生命周期是所有组合能力的基础

我认为这部分应当和第一阶段同时落地。

否则，组合能力越丰富，已存在的生命周期问题会越明显。

## 13.1 当前代码中已经存在一个具体问题

目前 [request_workbench_region](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L291) 会将区域记录为类似以下关系。

```rust
(plugin_id, region_id) -> media_generation
```

[close_workbench_instance](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L375) 主要负责关闭工作台实例和撤销字幕授权。

而 [sync_retained_dependencies](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs#L744) 会把活跃区域视为保留实例的理由。

[Slots::has_active_content](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui/slots.rs#L232) 同样将已经生成的区域节点纳入活跃内容。

此前的复验已经观察到了一个结果。

用户退出工作台后，媒体没有切换，动态区域仍然让插件保持 `ActiveUi`。

此外，当前的 [工作台区域刷新](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs#L1164) 主要枚举主工作台所属包，并从主视图查询区域尺寸。

而组件的渲染上下文已经切换到组件提供者。

因此，**独立插件组件中的动态区域，还存在校验范围、渲染归属和实际调度对象不完全一致的问题**。这一项是静态源码推演，尚未实窗验证。

如果未来一个工作台加载五个带动态状态的插件，现有的区域身份不足以管理这些对象。

## 13.2 建议建立四种明确寿命

| 层级 | 存在时间 | 典型对象 |
|---|---|---|
| 安装 | 安装至卸载 | 配置、用户数据、静态声明 |
| 运行实例 | 激活至待机回收 | Wasm 控制实例、运行内存 |
| 业务任务 | 请求至完成或取消 | WebDAV 供流、字幕翻译、查询 |
| 界面挂载 | 挂载至卸载 | 组件、区域、订阅、拖动 |

关系大致如下。

```mermaid
flowchart TB
    I["插件安装"]
    R["Wasm 运行实例"]

    W["当前影院工作台"]
    C1["弹幕控制组件"]
    C2["统计组件"]

    T1["独立 WebDAV 播放流"]
    T2["已启用的弹幕业务"]
    T3["统计状态订阅"]
    T4["组件装饰区域"]

    I --> R
    W --> C1
    W --> C2

    C1 --> T4
    C2 --> T3

    T1 --> R
    T2 --> R
    T3 --> R
    T4 --> R
```

图中的运行实例表示各提供者对应的运行依赖，实际由不同插件分别管理。

关闭工作台以后，应当只清理与该工作台绑定的部分。

## 13.3 一个完整的退出场景

假设用户执行了这些操作。

1. 进入深海影院。
2. 播放 WebDAV 电影。
3. 开启弹幕。
4. 开启观影统计。
5. 查询影片资料。
6. 请求字幕翻译。
7. 切回原生播放器。

预期结果如下。

| 对象 | 退出影院后的行为 |
|---|---|
| 深海影院界面 | 立即释放 |
| 统计组件 | 释放 |
| 统计组件的数据订阅 | 取消 |
| 弹幕控制面板 | 释放 |
| 用户独立开启的弹幕 | 继续运行 |
| 电影播放 | 继续 |
| WebDAV 供流 | 继续 |
| 已交付的字幕 | 授权有效时保留 |
| 仅供影院展示的未完成查询 | 取消 |
| 已独立确认继续的后台任务 | 继续 |
| 尚未提交的滑杆预览 | 取消 |
| 组件动态装饰 | 清理 |
| 已持久化的用户记录 | 保留 |

当前 [exit_custom_workbench](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/workbench_ops.rs#L430) 已经是合适的退出总入口。

[PluginController::close_workbench_instance](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/reconcile.rs#L31) 也已经处理部分待发请求。

我建议沿用这条路径，把组件挂载纳入其中。

工作台退出时统一使其全部挂载失效。单个组件消失时仅解除自身依赖。

### 额外需要注意观影统计示例

目前统计插件会主动发布侧栏和状态栏。这些内容本身就是宿主保留插件运行的理由。

因此未来验证组件卸载时，不能简单地要求统计插件一定进入 Dormant。

正确的验证应分两步。

1. 确认这次组件挂载产生的所有依赖都已经消失。
2. 确认不存在其他独立运行理由时，插件能在待机期限后回收。

否则容易将正常保留误判为泄漏，也可能为了通过回收测试而误杀用户仍在使用的功能。

---

# 十四、具体应该怎样分配到现有代码

我建议维持当前 crate 划分，按下面的职责实施。

| 模块 | 具体落地内容 |
|---|---|
| [iris-api/workbench_view/schema.rs](../../crates/iris-api/src/workbench_view/schema.rs) | 组件自有命令动作、后续有类型的数据绑定和布局声明 |
| [iris-api/workbench_view/validate.rs](../../crates/iris-api/src/workbench_view/validate.rs) | 明确视图角色、引用校验、组件实际能力范围 |
| [iris-api/v2/manifest.rs](../../crates/iris-api/src/v2/manifest.rs) | 组件贡献、状态声明，后续能力提供与依赖声明 |
| [iris-api/v2/wire.rs](../../crates/iris-api/src/v2/wire.rs) | 请求、完成结果、状态订阅及发布 |
| [iris-plugin-host/package/bundle.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/package/bundle.rs) | 将独立组件的声明、视图与已验证范围绑定 |
| [iris-plugin-host/ui.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui.rs) | 窗口级挂载、请求、订阅及实际使用依赖 |
| [iris-plugin-host/scope.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/scope.rs) | 声明不同事件的有效范围 |
| [iris-plugin-host/actor](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor.rs) | 组件事件执行、命令限制和结果来源校验 |
| [iris-plugin-host/hub/dispatch.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/hub/dispatch.rs) | 结果交付、失效判断、请求关联 |
| [iris-app/plugins/lifecycle.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/lifecycle.rs) | 冷启动排队、重复操作、失效和取消 |
| [iris-app/plugins/custom_workbench.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/custom_workbench.rs) | 用户操作语义、组件相关交互状态 |
| [iris-app/model/workbench_ops.rs](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/workbench_ops.rs) | 工作台进入退出、挂载整体回收 |
| [iris/ui/workbench_view](https://github.com/Alpenl/iris/tree/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view) | 组件布局、状态呈现、真实交互、溢出和焦点 |
| [iris-plugin-sdk](../../crates/iris-plugin-sdk/src) | 提供者开发辅助、类型化结果构造、测试工具 |
| [iris-plugin.py](../../scripts/iris-plugin.py) | 作者工具、清单检查、组合诊断 |

特别强调几个边界。

- GPUI 不承担插件业务调度。
- `iris-app` 不直接执行 Wasm。
- `iris-plugin-host` 不理解弹幕密度、电影评分或生词本业务。
- `iris-core` 不增加具体社区业务动作。
- SDK 不掌握最终授权判断。
- 宿主不硬编码 Deep Cinema、WebDAV、观影统计等具体插件 ID。

只要仍然可以保持这些边界，组合能力的发展就不会破坏 Iris 已有的分层。

---

# 十五、我建议的工程实施顺序

如果现在决定启动这项工程，我会把它拆成六个可以独立验收的阶段。

## 阶段一：打通真实的组件业务按钮

**交付内容**

- 组件视图角色和命令校验。
- 组件挂载身份贯穿 UI、应用和宿主。
- 命令请求与明确结果。
- 冷启动与热启动一致。
- 观影统计贡献重置和 HUD 按钮。
- 深海影院无需了解统计插件的实现。

**验收标准**

| 场景 | 预期 |
|---|---|
| 只安装深海影院 | 正常播放，工具槽为空 |
| 再安装统计插件 | 新按钮出现 |
| 首次点击 | 正确激活并执行一次 |
| 两个窗口同时打开 | 只操作目标窗口 |
| 两个插件都叫 `reset` | 各自进入正确提供者 |
| 鼠标按下后卸载插件 | 释放时不执行 |
| 冷启动期间退出影院 | 尚未交付的操作取消 |
| 插件回复失败 | 不显示成功 |
| 插件升级 | 旧挂载和旧请求失效 |
| 安全模式 | 不执行插件 |

现有 [test-window-interactions.py](../../scripts/test-window-interactions.py#L1438) 已有深海影院、组件槽与字幕翻译的端到端测试基础。

我建议在这个真实工作台中增加业务提供者验证，避免只靠静态 Schema 测试。

---

## 阶段二：统计状态展示与生命周期闭环

**交付内容**

- 只读组件状态。
- 首次状态快照。
- 修订号与有界更新。
- 观影时长及 HUD 状态。
- 原侧栏和影院组件共同操作。
- 统一清理挂载依赖。
- 解决组件和动态区域的归属问题。

**关键验收**

```text
打开影院
  → 显示统计时间
  → 原生侧栏重置
  → 影院同步归零
  → 影院操作 HUD
  → 原生界面同步状态
  → 退出影院
  → 不影响独立播放
  → 清理所有组件依赖
```

前两个阶段完成后，Iris 就已经拥有相当实用的跨插件组合能力。

---

## 阶段三：组件形态与布局协商

使用真实弹幕插件进行验证。

- 紧凑开关。
- 完整控制面板。
- 用户排序和隐藏。
- 插槽容量。
- 更多工具菜单。
- 不同工作台共享业务状态。
- 键盘和辅助功能。
- 工作台作者重新呈现部分公开状态。

这一阶段再决定是否正式引入跨提供者的状态与操作契约。

观影统计和弹幕作为两种独立业务，可以验证抽象是否真的具有复用价值。

---

## 阶段四：媒体数据组合

使用 WebDAV 和独立影片资料提供者进行验证。

- 按宿主媒体对象查询。
- 有限字段投影。
- 元数据候选。
- 海报资源。
- 用户选择资料来源。
- 大目录虚拟化。
- 取消和缓存。
- 联网授权。

这个阶段可以检验数据查询服务与 UI 组件组合之间的边界。

---

## 阶段五：字幕学习业务流程

使用翻译、词典、生词本验证。

- 文本选择。
- 受限查询。
- 跨插件数据交付。
- 独立服务选择。
- 单次授权。
- 持久化写入确认。
- 撤销与迟到结果。

---

## 阶段六：开放社区自定义契约

等前面的真实场景积累足够经验后，再抽取真正稳定的通用部分。

用听写题插件作为第一次验证。

最终验收标准是，两位独立作者可以仅依据共同发布的业务契约实现互操作，无需 Iris 为听写业务新增专属代码。

---

# 十六、协议与 SDK 应该怎样发布

这一点需要结合 Iris 当前的版本管理方式。

当前涉及三个不同的版本概念。

| 版本 | 当前工作区 | 负责内容 |
|---|---|---|
| Manifest `api_version` | `0.1.2` | 插件要求的最低接口能力 |
| Rust API / SDK | `0.2.0` | Rust 源码与开发接口 |
| Protocol / ABI | `2 / 2` | 宿主和 Wasm 的基础通信约定 |

如果未来新增组件事件、动作枚举和状态消息，不能简单地统一修改一个版本号码。

应该逐项判断。

- 旧插件是否能够继续运行。
- 旧宿主是否能够明确拒绝新必需能力。
- 新事件是否只会发送给声明支持它的插件。
- Rust 枚举和结构体变更是否破坏既有 SDK 源码。
- 既有协议字段的行为含义是否改变。
- 线上社区插件是否能够正常原地升级。

如果是可选新增能力，按现有插件接口策略提供新的最低版本。

如果破坏已发布的 Rust 契约，则按照仓库规则切换到新的 SDK 版本系列。

具体版本号应在确认当前未提交版本的实际发布情况后决定。

同时更新官方插件、示例、插件模板、CLI、校验器、协议文档以及社区包验收。

这里尤其需要增加**行为验证**。插件能够安装，只能证明装载条件满足。还需要验证操作能否实际执行、结果是否正确、权限是否保持、失效请求是否被拒绝。

---

# 十七、哪些东西我现在明确不会做

虽然上面描述了比较完整的目标体系，但我不会建议一次实现全部设计。

| 暂不实施的内容 | 原因 |
|---|---|
| 通用跨插件 RPC 框架 | 公开业务契约已经可以覆盖当前需求 |
| 全局插件事件总线 | 容易产生无关唤醒和失控依赖 |
| 任意深度组件嵌套 | 增加输入、焦点、布局和回收复杂度 |
| 通用工作流编排引擎 | 暂时没有足够真实的产品需求 |
| 内置可视化工作台编辑器 | 偏离现有轻量播放器和作者声明式创作方向 |
| 插件自动安装依赖 | 用户需要掌握安装与授权决定 |
| 为每个业务增加宿主 API | 社区业务会受本体发版速度限制 |
| 将 Widget 和 Workbench 整体重写成同一套 UI | 两者当前承担的职责仍然有价值 |
| 新建独立的插件组合公共 crate | 现有模块已经具备合适的承载位置 |

我更倾向于让 Widget 保留业务表单和传统插件界面的优势，让 Workbench 负责自由布局与完整体验。

两者共享公开命令、业务状态和操作结果的语义。

这能避免为追求统一而重写整个插件 UI 系统。

---

# 十八、我的最终建议

如果从整个 Iris 的产品路线来看，我认为插件组合能力的发展可以划分为三个里程碑。

| 里程碑 | 实际用户能力 | 生态意义 |
|---|---|---|
| **第一里程碑：功能进入任意工作台** | 安装统计、弹幕、翻译插件后，自然出现在喜欢的播放器里 | 功能插件可以独立维护 |
| **第二里程碑：工作台重新设计功能** | 同一个弹幕或统计插件，可以拥有完全不同的操作界面 | 业务作者和界面作者能够分工 |
| **第三里程碑：插件共同创造新产品** | 媒体源、影片资料、字幕、词典和学习工具形成完整产品 | 社区可以在本体之外创新 |

其中，**现在真正应该启动的是第一里程碑，并用第二阶段的状态共享验证架构是否足够。**

我会把第一版的成功标准压缩成一个非常具体的目标。

> 深海影院作者无需修改现有工作台，也无需知道观影统计插件的 ID。观影统计作者只依据公开 SDK 增加一个组件。用户安装以后，可以在影院中查看实时观影时长、重置计时和控制 HUD。两个窗口互不干扰，插件可以独立安装、升级和卸载，影院退出后播放继续，相关组件资源完整回收。

如果这条路径能够可靠实现，那么 Iris 就已经获得了真正有价值的插件组合基础。

后续的弹幕、音效、影片资料、字幕学习和社区业务契约，都可以沿着这个基础逐步发展。

**我认为最值得投入工程精力的部分，是建立一套可信的业务归属、请求结果和对象生命周期。** 这些一旦设计正确，未来扩展新的界面和业务会容易很多。

---

本轮仅进行了源码静态审视与设计推演，引用了此前已有的复验记录。所有新增协议、数据结构和 JSON 均为建议方案，未进行实现或运行验证。没有修改代码、文档或现有 Issue。

</details>
