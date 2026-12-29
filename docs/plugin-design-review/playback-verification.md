# #353 开发与验收记录

[#359](https://github.com/Alpenl/iris/pull/359) 已合入主线。当前宿主清单接口为 `0.1.4`，Rust API 与 SDK 为 `0.4.0`。工作台播放与内容面板最低清单接口仍为 `0.1.3`。下表保留 2026-12-24 的 macOS arm64 开发验证记录，主线回归另列。

[作者指南](../PLUGIN_PLAYBACK.md) · [开发约束与复跑](../TESTING.md#353-工作台播放回归) · [规划单](https://github.com/Alpenl/iris/issues/353)

## 复用范围

- `iris-api` 和 SDK 描述可选的媒体摘要、起播意图、同步文本和宿主绘制节点。宿主、SDK 和 CLI 共享清单和作用域校验。
- `iris-app` 使用已有目录访问、播放器会话和播放列表。目录行、稳定媒体和当前来源中的出现位置分别校验。加载确认后再提交来源归属。手动队列保留既有 URI 去重和持久化语义。
- `iris-plugin-host` 沿用来源请求、授权、资源账本、媒体代次、增强任务和播放时钟。`iris-core` 复用现有事件泵、单次加载选项和 EQ 链。`iris` 复用原生列表、版本菜单、播放模式和工作台布局。
- [#350](https://github.com/Alpenl/iris/issues/350) 继续负责内容面板、搜索结果、编辑与附件。主线复用内容面板的富文本阅读器、窗口快照和统一定位入口。[#351](https://github.com/Alpenl/iris/issues/351) 的停靠、拆窗和转写没有移入 #353。

## 合入后的回归

基于 `aafeb4e3` 复核 #359，在 macOS arm64 使用独立配置和开发宿主。未改动发布接口、社区包或官方插件。常规工作区测试、手动实窗检查和设备验收分别记录。

| 操作 | 预期与观察 | 覆盖 |
| --- | --- | --- |
| 暂停在 80 秒，换版返回另一集 | 拒绝响应，原流、代次和列表位置不变。正常父项解析、同项降档、失败重试、准备中定位和私有地址各有测试。版本提示等实际加载确认。 | [模拟播放器与来源](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/mod.rs)、[请求取消](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/runtime/tests.rs) |
| 目录按下 A，在 B 松开，依次点 B、A | 实窗队列长度依次为 0、1、2。相同媒体的不同目录行仍分别识别，重复 URI 插播只移动队列原行及其摘要。 | [实窗操作](../../scripts/test-window-interactions.py)、[按钮状态](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/custom_workbench.rs)、[队列与封面](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/playback_group.rs) |
| 暂停后按右方向键，再激活并挂载时间笔记 | 1180 × 720 实窗，30 秒无声视频。保存于 5.333333 秒，从 15 秒回跳到 5.333333 秒。先激活后定位为 5.291667 秒。另一次保存后切换至视频讨论再返回，回跳 5.291667 秒。每次仅派发一次定位，离开列表卸下，返回仍有一行。 | [窗口激活测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/concurrency.rs)与临时单面板布局 |
| 不打开侧栏浏览目录，变更同名行和修订 | 仅向可见行请求缩略图或封面。换页、关闭访问或撤权后拒绝旧结果。按既有缓存上限保留 96 个不同资源，播放封面优先。 | 授权 Wasm、回环服务与测试解码器，未做多窗封面目视比对 |
| 随机顺序和慢解析 | 同一排列下按钮与实际候选一致，查询不改变轮次。连点继续只提交一次，改为从头会替换原请求，取消后可重试。 | [播放组](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/playback_group.rs)、[应用层](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/tests.rs) |
| 同批音轨 1 → 2 → 1、事件溢出、不支持的频谱 | 切轨和丢失音轨事件时撤销旧授权。仅频谱且为 8 kHz 或 5.1 时不采样，仅其他可见且已授权的电平表可以保留电平需求。 | [播放器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/player/audio.rs)、[主窗和关联窗](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/media.rs) |
| 暂停定位与完整段落 | 分批发送定位和位置确认，同一秒内从 1.20 到 1.50 也触发高亮更新。620 × 590 实窗用临时静音样本将原文与译文各扩为 4096 字节，打开全文、隐藏与恢复译文、返回均无定位。点段落后仅一次定位到 1.5 秒。 | 主窗、仅关联窗的同秒更新为单元测试，全文操作使用 [实窗脚本](../../scripts/test-window-interactions.py) |

实窗复跑时发现并修复了两处集成问题。独立流的上下文版本可与窗口不同，换版回执也可跨媒体代次。播放器替换加载前另发异步停止还会偶发空播。改为直接替换后，连续 8 轮通过上述窄窗阅读、暂停换版、插播返回、打开关联窗及退出恢复检查。每轮顺序均为来源第 1 项、临时队列、来源第 2 项。主动点播队列和每项暂停沿用 #362 的独立测试。

## #377 第二轮复审回归

在 `f74836e6` 的复现基础上，使用独立配置、macOS arm64、libmpv 和本地示例。长课程把测试来源临时设为 120 秒静音 WAV，用同一工作台实际打开和切换。额外的延迟来自来源等待播放位置或暂停状态后再回复。没有改动随仓库发布的校准样本。

| 复现路径 | 修复与验证 |
| --- | --- |
| 换版时继续播放、暂停、恢复 | 核对实际子项后再从旧流取值。实窗中继续播放换版后从 4.00 前进到 5.32 秒，暂停保持在 2.424 秒，恢复后从 3.16 前进到 4.44 秒。[超时后定位与交接后解码失败](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/mod.rs)分别验证取消和保留重试。 |
| 大偏移起播后立即结束 | 解复用器放弃旧范围时，只忽略该次已失效读取的取消或失效回执，保留[替代范围](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/actor/tests/reads.rs)。直接从 80 秒启动观察到 80.48 → 81.70 秒。离开 A，进入 B，再回 A 点继续为 81.12 → 82.33 秒，从头为 0.80 → 1.99 秒，均未报 EOF。 |
| 已挂载笔记连续两次快进 | 等待[最后一次定位确认](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/playback/tests.rs)，通过原有 `Seeked` 交给笔记和视频讨论。实窗连续四轮保存再回跳，误差均为零，每次一次定位。另测[真实 Wasm](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/tests/plugin_v2_examples.rs)无中间 Tick 的两个落点及重新挂载。 |
| 快速切回原音轨 | 宿主下发不同音轨选择或循环切换时撤销旧授权，保留后端变轨处理。双轨静音 AAC 的 1 → 2 → 1 和参考片的 1 → 关闭 → 1 各 8 轮，即使没有中间属性回报，也无旧分析帧和滤镜。 |
| 重试首页重用旧行键 | 替换非空首页时推进页面代次，正常追加分页保留目标。[真实目录回包测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/playback_group.rs)验证旧目标失效，按下和激活共用绘制时的目标。未模拟恰好跨回包的实窗鼠标操作。 |
| 单曲插播后下一项不可用 | 预判与执行使用同一来源候选，验证单曲来源能返回原项，含[本地来源](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/catalog/tests/fencing_queue.rs)和插件列表。 |
| 同格式切轨后参数丢失 | [事件泵](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/player/backend/pump.rs)在选择音轨和收到音频重配通知时刷新。真实双音轨正常切换四轮，宿主均与 mpv 的 AAC、48 kHz、单声道、floatp 一致。 |
| 仅音轨变化使文本复位 | [主窗与关联窗测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/media.rs)保留独立的手动浏览、译文选择和全文状态。媒体或文本归属变更仍清理。 |
| 目录与队列重复取图 | 缺省封面修订时，摘要携带目录快照修订。授权目录和队列共用在途请求，更换同 URI 的快照后丢弃旧回包。显式封面修订优先。 |

实窗回归还发现，若把播放开关状态绑定到绘制帧，下一帧前的第二次点击可能失效。现在只把目标固定在绘制帧，按下与松开时分别读取开关状态。重新运行 `--workbench-suite` 九组全部通过，覆盖连续切换播放模式、组件与字幕槽的播放按钮、工作台音频分析和跨行松开。

### 三项风险复核

- 播放中同秒定位与笔记共用确认点。分批送入 Seek 和 Position，验证旧位置不触发确认，最终位置只通知一次。[重绘条件](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/views.rs)覆盖视频底栏隐藏、仅关联窗需要刷新的路径。未逐帧录制关联窗。
- [无头播放器测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/player/backend.rs)注入缓冲开始，在界面更新前立即检查帧和滤镜已清除。缓冲结束且需求仍在时可恢复。另用回环 HTTP 服务暂停传输 48 kHz 双声道静音 WAV，让真实 libmpv 在 3.925 秒进入缓冲。3.53 秒缓冲内 360 次检查均无帧，恢复传输后重新读到电平帧，位置推进至 4.09 秒。
- [获准 Wasm 命令](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/mod.rs)发出播放和删除下标 1，回包前将 A、B、C 改成 A、C、B。即使当前仍为 A、队列摘要字段相同，旧命令也不能命中 C，重新调用才可操作。异步任务继承原窗口事件的修订。只在宿主内部传递修订，插件未获得行名或标识。跨独立事件自行缓存下标的限制见[作者指南](../PLUGIN_PLAYBACK.md)。

## #377 第三轮复审回归

以 `e8b43797` 为对照，按用户操作区分实窗、无头播放器和模型测试。未修改插件协议或 #350 的面板与文本交付机制。

| 操作 | 观测及证据 |
| --- | --- |
| 等待换版时自然播完或控制原流 | macOS arm64 实窗，独立配置，120 秒双条目静音来源延迟到暂停时才回复。同一工作台点击暂停成功，译文和段落保留，原生空格恢复。116 秒附近开始换版和从零起播加速到约 92 秒请求换版，两组都自动转入 B。另测右键定位后旧回包不生效。[结束事件回归](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/mod.rs)包含播完暂停、拖动到末尾、重复 EOF 和真正替换媒体 |
| 首播解析后解码失败再重试 | 真实 WAT 来源与模拟播放器。父项首次返回 ep1，重试 ep2 时不再打开，仍返回 ep1 时以指定的 80 秒重试。同一媒体允许不同版本，不能切换实际条目 |
| 静音和暂停切轨 | [事件泵](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/player/backend/pump.rs)的最新就绪通知验证见下节。1.27 秒信号后接持续静音，常规及慢读共 9 次最终电平都降至 −120 dB。[分析槽测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/player/audio.rs)覆盖限流内最后一帧和撤销清理 |
| 播放封面和已播摘要 | [播放组回归](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/playback_group.rs)用两份快照及相同资源验证播放栏拒绝旧图。A2 离队后插入同 URI 的 A1，分别验证点击历史和返回上一项时的实际行、标题和摘要。队列自然耗尽并返回来源后，点历史 A2 仍有原摘要。撤权或开启隐私后旧目标和授权数据失效 |
| 菜单确认和插播删除 | [按钮与菜单](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/mod.rs)核对同一页代次。首页重试即使复用行键、标题和动作也不能沿用旧确认。插播 S → A → B 后删除当前 B，上一项回到 A；[目录回归](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/catalog/tests/fencing_queue.rs)同时覆盖顺序、循环、随机及无已播项情况 |

实窗工作台套件九组通过。媒体包的预读 EOF 和暂停输出延迟由独立分支验证。以上记录不覆盖 Windows 桌面、物理设备或安装升级。

## #377 第四轮复审回归

macOS arm64 的真实播放器使用 [#381](https://github.com/Alpenl/iris/pull/381) 的 v7 配方和无头会话。Wasm 测试使用本机回环服务。控制命令与事件的交付顺序用于复现竞态，不代表其发生频率。系统媒体键通过模型入口调用，未连接硬件按键。

| 场景 | 结果 |
| --- | --- |
| H1 换版交接 | [交接测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/variant_handoff.rs)分别先交付回包、先交付回执。旧回执延迟时，手动暂停和兄弟窗让播都在约 0.1 秒处保持暂停且不持有播放权，手动恢复后进至 1.18 秒。三种 EOF 交付顺序各步进一次。 |
| H2 历史点播 | [队列回归](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/playback_group.rs)以临时磁盘队列验证同 URI 不同摘要。打开失败、撤销、过期请求保留原队列和历史。加载成功再提交。 |
| H3 原生定位 | 目标 2.1 秒，进度条、跳转窗口、系统控制和模型直调均在提交时撤销候选。延迟定位回执和先交付回执两组，约 0.29 秒后均在 2.34 至 2.37 秒之间。拒绝和空操作保留候选。 |
| H4 跨集断点 | [同一父项的两集](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/mod.rs)分别保存进度。真实播放器重开第一集到 8.102 秒，第二集在继续、默认和从头开始三种入口均从头播放，首次采样约 0.1 秒。直链交接先保存断点。来源撤销覆盖正在打开、已播放、等待重试和正在重试。收藏和队列仍指向父项。 |
| H5 暂停后同格式切轨 | 复用音频输出的就绪通知由 #381 提供，需先集成该媒体包。AAC 与 PCM 各用 0.8 和 1.25 秒的范围请求延迟，4 次都在暂停中恢复对应的 floatp 或 s16。[事件泵](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/player/backend/pump.rs)不再定时轮询，按有效媒体及音轨接纳快照。 |
| H6 部分元数据 | 当前行只给出作者或给出不同封面，解析结果重复目录原图时，切换目录修订后均拒绝旧回包。 |
| H7–H9 插播导航 | 删除播放行、同 URI 重插、解析或解码中移除、删除后切到随机顺序分别核对高亮、已播行和前驱。未播放的别名不进入历史。连续点下一项或解码失败时保留未确认行。删除当前行后只剩同 URI 别名时仍能播放它。 |

沿用 #350 的内容面板和时间点操作。插件定位广播等待位置确认。同秒落点重绘已纳入字幕可见性参数的测试。

## #377 第五轮复审回归

本轮沿用 #350 的目录访问、定位和内容面板。只改宿主的回执处理、加载确认与来源归属判断。以下实播使用 macOS arm64、回环服务、真实 Wasm 和无头 libmpv。队列与来源测试使用可控制确认顺序的会话替身。

| 场景 | 验证结果 |
| --- | --- |
| R1 连续暂停、恢复、暂停 | [换版测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/variant_handoff.rs)区分重复值与最新命令回执。实播每隔 45 ms 操作一次，只交付前两个暂停属性再交接。720p 确认后仍暂停，未重新取得播放权。先交付第三次回执和兄弟窗让播的对照也保持暂停。 |
| R4 先定位后换版 | 从约 0.1 秒跳到 2.1 秒。在收到 Seek 前和收到 Seek 但未确认新位置时都不能换版。确认后再切，暂停组停在 2.1 秒，播放组继续到约 2.35 秒。重复定位到原位置、明确不可定位的流和不产生定位的字幕步进见[播放器回归](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/player/backend.rs)。 |
| R5 末章再点下一章 | 实播双章样本在最后一章未产生定位，候选仍在，最终确认 720p。 |
| R2、R6 原生等待和历史回放 | [本地与 HTTP 插播](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/playback_group.rs)分别验证类型探测未决、解码失败、取消、队列修订改变和加载成功。用临时目录核对历史和 `queue.json`，未确认的 HTTP 行不会因再次按下一项被消费。 |
| R7、R8 同 URI 的不同出现位置 | 手动点播期间移除、插播耗尽后从已播区重开，原生和插件媒体均须等加载确认，不把同 URI 的另一行当成当前行。播放来源、B、A2 后删 A2 再加 A1，连续后退依次回 B 和来源。显式选择“下一项播放”另测，核对预览、实际步进和随机顺序下的缺口。 |
| R3 父项解析到已移除的子来源 | [真实来源更新](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/mod.rs)覆盖先移除再解析和先解析再移除。旧子项不能接管播放，已打开、等待重试和正在重试的请求一并核对。 |
| R9、R10 播放栏详情 | 回环取图验证 A → B → 已播 A 的两次目录修订。旧封面回包不能被新修订接纳。小列表中匹配实际子项的当前行可补作者，父项和其他出现位置的摘要不会混入。 |

## #377 第六轮复审回归

| 场景 | 核对内容 |
| --- | --- |
| F1、F3 打开与确认 | [真实播放器和临时 Store](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/tests/player_scoped_plugin/queue.rs)及[插件与 HTTP 用例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/playback_group.rs)核对隐私开关、最近记录、断点及后续请求失败或取消。未成功打开的请求不能让前一项失去加载确认。 |
| F6、F7 相同 URI 的两次点播 | 准备期间删后重加、已播回放确认后重加，检查原生和插件的当前行、广播、下一项和队列落盘。另用[顺序与随机队列](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/catalog.rs)检查连续删除后保留的缺口。若两次打开相同 URI 时各自的行先后被删除，取消保留播放行原位置，接纳改用第二次点播的位置。 |
| F2、F4、F5 逐帧、连按章节和字幕边界 | [播放器](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/player/backend.rs)与[换版用例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/variant_handoff.rs)分别检查命令回执、实际落点、暂停与候选有效性。24 至 90 fps 的无声视频逐帧后交接 132 次，延迟交接 23 次，均保持暂停并向前落帧。末句之后无跳转时保留候选，有跳转时撤销旧候选和过期读取。 |
| F8 播放栏资料 | 同一个解析结果分别直接播放和从队列播放，均取实际子项指定的第 2 行。检查封面修订和作者，以及缺下标、来源单独覆盖、同名歧义等情况。 |
| T1 跨批次暂停通知 | 使用真实 libmpv 和 64 条事件批次，在两批之间明确发送暂停、播放或兄弟窗让播，每组 8 次均达到目标。验证旧条目与空闲通知不影响新媒体，空闲期仍接收暂停状态。另用 GPUI 前台执行器、可控 FIFO 调度器与无头 mpv 运行两个接收任务。未截留或重排播放器事件。暂停后立即交接时，旧版 160 次键处理均读到与后端相反的状态，本轮 160 次均一致。延迟 3 ms 再交接的对照两版各 160 次均一致。使用模拟按键和受控交接，未测实体按键的自然触发概率。 |

## 最初开发验证

| 计划 | 已执行的检查 | 证据或边界 |
| --- | --- | --- |
| T01 控制栏 | Amber Dial 实窗用原生媒体前进、后退、五种顺序、音量拖放与键盘、静音、进度弧、焦点和退出。一次指针提交、两次键盘定位，取消路径无额外派发。 | 一次并发构建期间方向键计数断言失败，保留严格断言并增加实际计数诊断。独立三轮和随后整套复跑通过。没有证明失败由构建负载引起。 |
| T02 专辑 | 实窗安装两个独立示例包，从来源进入两页共四行的目录。选 A 播放整组，离开原页插播第三行 X，通过原生 PageDown 回到 B。打开辅助窗，缩窄主窗，退出后保持原播放位置与暂停。 | 顺序记录为 `[0, "queue", 1]`。测试来源是三秒校准材料，不接入音乐服务。快捷键走原生步进逻辑，未实测硬件按键。 |
| T03 起点 | [起点决策](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/dispatch.rs)和[播放器选项](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/player/scoped/tests/lifecycle.rs)覆盖显式零秒、指定位点、恢复开关、历史与来源提示、直播和暂停切换。 | 固定输入和播放器测试，未在物理设备上进行完整的 80 秒课程离开与重开。 |
| T04 版本 | 选不同版本时，宿主等待实际加载。已验证提供者报告与请求不符、未报告版本、失败回滚及重试。实窗在暂停的 1.5 秒处通过原生菜单从第一版切换到第二版，保留位置与暂停，清除旧分析授权。 | [来源测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/mod.rs)和[实窗脚本](../../scripts/test-window-interactions.py)。没有版本报告时保留选择入口，不勾选首项。 |
| T05–T06 队列 | 来源重复项、插播上一步与返回、随机轮次、拖放去重、同 URI 删除重插、仅重排未播项、候选组被取消、来源撤权及写入失败。 | [播放组](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/playback_group.rs)、[原生列表](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/sidebar/playlist.rs)、[存储](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/store/queue.rs)。 |
| T07–T08 分页和封面 | 测试超过单次回复预算的来源、末页失败、混合修订、延迟返回、换窗口、撤权、授权变化、图片解码与像素预算。 | [详细记录](playback-source-tests.md)。封面使用受控响应，离线示例没有外部封面。 |
| T09 同步文本 | 真实 Wasm 经 Blob 提交双语轨，宿主测试正负延迟、倍速、缓冲、暂停、定位和换媒体。索引测试同时间、重叠、空档、旧修订、轨数限制及资源释放。实窗切换译文后点击第二段，定位一次，原生位置 1.5 秒。 | [索引](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/ui/timed_text.rs)、[窗口阅读状态](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/workbench_view/media.rs)、[真实包](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/tests/plugin_v2_examples.rs)。手动浏览和恢复跟随按两份阅读状态测试，未实测双窗长文本触控滚动。 |
| T10 内容协作 | 临时接入 #350 的单面板，切页、搜索、复制预览、草稿保留、时间点跳转和拒绝授权通过。 | [合并时的两处接入修改和复跑步骤](playback-integration.md)。实际合并后需再验收，尤需复查暂停后立即保存笔记的位置快照。 |
| T11 音频 | 8 kHz 实窗验证授权与停采，锁定版 libmpv 用 48 kHz AAC 验证电平、六频带、静音、EQ 和清理。两轮无头测试在关闭、电平、频谱、再关闭阶段分别发布 0、5、5、0 帧和 0、7、5、0 帧。实窗另用 48 kHz 文件验证六频带、隐藏停采、返回恢复和撤权。 | [音频结果](audio-analysis.md)。初始空统计不占用限流窗口，定位按事件泵顺序清空旧值。未测双端 GPUI 帧耗时和物理输出延迟。 |
| T12 交付 | 仓库检查、格式、工作区、严格 Clippy、内置包重建与独立容器对比。32 个有效和无效包在三处判断一致。 | [升级说明](../PLUGIN_API_0_0_1_MIGRATION.md)。Windows MSVC 目标交叉检查只覆盖接口、SDK 与离线来源。 |

### 本地回归记录

- `cargo test --locked --offline --workspace` 通过 1,851 项，默认忽略 22 项。插件专项实际补跑其中 16 项，其余六项已在脚本中逐项标注。另行运行其中的音频探针和真实 HLS 解码定位，两项均通过。其余四项是 4K 长测、两项中继吞吐基准及引擎对比。
- `scripts/check-project.py`、格式、全工作区严格 Clippy 和 `git diff --check` 通过。清单和 SDK 使用同一份可发布源码。通过容器重新生成两份内置插件，在另一输出目录重建并与内嵌结果比对，`--check` 通过。
- `scripts/run-plugin-v2-ci.py` 使用工作区测试清单和独立重建的内置包，C 与 Rust 客户端契约、真实示例与官方包、归档正反例和 JIT 冒烟通过。工作台实窗套件共九个场景，含已有字幕、组件、窗口、生命周期、恢复和新增的播放页。
- `cargo check --target x86_64-pc-windows-msvc -p iris-api -p iris-plugin-sdk -p iris-example-virtual-audio --all-targets` 通过。没有用此结果代替 Windows 的完整运行。

通过 `scripts/release/community_plugins.py` 使用候选宿主检查线上目录的 Bilibili、红果短剧、YouTube、百度网盘、Slate、Aurora Glass 六个包，全部接受。它们声明的接口均为 `0.0.3`。这项检查覆盖目录包接纳，不代表在最低宿主实际运行或原地升级。

## 2026-12-25 Windows 11 x64（175% DPI）实窗复测与 #350+#353 联调修复

在 Windows 11 专业版 `10.0.26300` x64（`3840×2160 @ 175% DPI / 168 DPI`，Python `3.12.10`，Rust `1.100.0`，`libmpv v0.42.0-UNKNOWN` / `ffmpeg=8.0.1`）以 `aafeb4e3`（`Iris 0.0.61`，接口 `0.1.4`）加本轮修复、隔离临时配置补全 Windows 端验证：

- **#350 + #353 暂停定位保存笔记修复（关闭 T10 原留待复核项）**：复现 [playback-integration.md](playback-integration.md) 所记暂停状态下定位后保存笔记仍落旧时间戳的问题。根因为 Hub `WindowState::snapshot` 仅在 `MediaOpened`/`StateChanged` 更新而未随 `Seeked`/`Tick`/`broadcast_seeked` 与 `activate_plugin` 刷新，且 `examples/plugins/shared/playback.rs` 未处理 `HostEvent::Seeked`、`notebook`/`video-discussion` 未订阅 `"seeked"`。修复后新增两项 Rust 回归单测（`paused_seek_updates_window_snapshot_for_newly_activated_plugin` 与 `seeked_event_updates_saved_note_timestamp_while_paused`），并在 Windows 实窗确认：① 暂停下定位 `5.0s` 再激活 `example.notebook`，首次保存笔记时间点为 `5.000000s`；② 面板已打开时暂停下定位 `12.0s`，保存笔记时间点为 `12.000000s`；③ 移除 `control_playback` 权限的 `example.video-discussion` 点击时间点被拒且播放位置不变。
- **工作台实窗 9 / 9 全通与 Windows 48 kHz 音频分析**：以 `IRIS_AUDIO_PROBE_FIXTURE=target/v2-contracts/adaptive/reference.mp4` 运行 `scripts/test-window-interactions.py --workbench-suite target/plugin-v2/examples`，九项场景（`recovery`、`lifecycle`、`components`、`amber-dial`、`amber-dial-marks`、`deep-cinema`、`subtitle`、`windows`、`playback-desk`）全部通过。`amber-dial` / `amber-dial-marks` 实测拖动落点 `74.999882s`、双同心环 `79.999932s` / `40.000055s`、`PageDown`/`PageUp` 退出后保留音量 `45.0` 及 Win32 UI Automation `SetValue(12.5)`；`playback-desk` 确认顺序 `[0, "queue", 1]`、版本切换保持暂停、辅助窗与退出保留状态，48 kHz 实窗分析四阶段重绘计数为 `unapproved=1 (Off)`、`levels=9 (Levels)`、`spectrum=10 (Spectrum, 6 bands)`、`hidden=1 (Off)`，播放前进 `0.56–0.64s`。
- **Windows 无头音频探针与真实 HLS 解码**：`player::audio:: --include-ignored` 4 / 4 通过（AAC 48 kHz mono `floatp` ~96 kbit/s `bit_depth=None`；`Off=0`、`Levels=6` 帧 RMS `-21.07` / 峰值 `-17.92 dBFS`、`Spectrum=7` 帧 6 频带 `[-66.36, -36.22, -23.88, -42.46, -91.53, -102.04] dBFS` 主带 300–750 Hz、`Off=0`）；`scripts/test-plugin-v2-playback.py` 通过（原生 HLS 解码与跳转 `|avsync| p95=0.000013s`, `n=97`）。
- **工作区、插件 V2 套件与社区目录门禁**：`cargo fmt`、`scripts/check-project.py`、`build-official-plugins.py --check`、双模式严格 Clippy（含 `iris/devtools` 与默认特性均 0 警告）、`cargo test --locked --workspace`（**2,040 通过 / 0 失败 / 22 忽略**）及 Windows 原生离线 `scripts/run-plugin-v2-ci.py`（Zig `0.14.1` 构建 C/Rust 契约与 20 示例包、5 组宿主 Wasm 套件、`#[ignore]` 审计 16 项通过 / 6 项手动、宿主/SDK/CLI **41 / 41** 归档判断一致、JIT 冒烟）全部通过；`scripts/release/community_plugins.py` 驱动本机已安装 `v0.0.61` 正式版与候选调试构建校验线上全部 **6 / 6** 社区包（均 `API 0.0.3 → 0.1.4 OK`）。

## 2026-12-26 暂停变速与同步文本分段边界

在 macOS arm64 和 Windows 10 x64 上，用声页打开虚拟音频的 8 kHz PCM，静音并将音量设为 0。暂停后点击从 1.500 秒开始的第二段，调到 1.01 倍。旧版 `0343cc01` 两端都退回第一段。修复版观察如下。

| 输出 | 1.01 倍时 mpv 原始位置 | 2 倍时 mpv 原始位置 | Iris 高亮和定位次数 |
| --- | --- | --- | --- |
| CoreAudio | 1.497960 秒 | 1.296000 秒 | 第二段，1 次 |
| WASAPI | 1.497951 秒 | 1.296943 秒 | 第二段，1 次 |

音频输出延迟参与 mpv 的位置估算。暂停时收到最新定位的成功回执、Seek 和位置事件后，首次落点在一个默认音频缓冲范围内才保持精确目标。变速不会再次定位。恢复播放、切换音轨、媒体或发起新定位会释放目标。视频继续按解码帧的位置显示。

[工作台实窗回归](../../scripts/test-window-interactions.py)使用空输出，依次调到 1.25、1.5 和 1 倍，每次持续检查 0.6 秒。两端都通过。另在真实设备和空输出下补测 0.5 至 2 倍往返切换，复核恢复播放、双窗不同段落和关联窗隔离。此项验证播放位置及文字高亮，未测量声音从扬声器输出的延迟。

## 交付前仍需验证

- 内容面板已随 #356 合入。停靠、拆窗和转写按 #351 的记录单独验收。
- 2026-12-26 已在 macOS 和 Windows 10 补跑工作台九组场景、独立面板与内容基准，见[复测记录](../TESTING.md#2026-12-26-播放列表面板与工作台复测)。分数 DPI、D3D11VA 等 Windows 特有路径见上方 Windows 11 实测。
- 双端仍需人工核对读屏（VoiceOver / Windows 讲述人）、物理媒体键、实际声卡输出延迟与长时间可视化绘制内存/帧时曲线。
- 正式发版时按仓库矩阵执行最低宿主、候选宿主及已安装包原地升级校验；保留 [#353](https://github.com/Alpenl/iris/issues/353) 的原关闭条件至剩余未验项关闭。

## 后续取舍

| 方向 | 下一步及启动条件 |
| --- | --- |
| 连续播放 | 保留按需解析和显式重试。短效凭据和加载失败使提前打开下一条有权限及过期风险。先用断网、短效地址及不可用项测量切换间隙，再决定预加载、无缝或淡化。 |
| 音效和视觉 | 保留已有 EQ、声道与可测的电平、频带。待实际声卡与长时间绘制数据就绪，再评估响度、参数化 EQ、设备选择、波形、节拍、逐词动画及封面特效。 |
| 系统集成 | 沿用现有媒体控制入口。系统封面和创作者需要单独验证锁屏披露、撤销与缓存释放。迷你窗、启动工作台偏好及关窗续播等待退出行为和资源回收验收。 |
| 媒体库与离线 | 离线来源验证了受限随机读取。目录扫描、索引、提取标签、持久缓存仍需目录授权、配额与撤权清理设计。单次附件选择不扩大授权。 |
