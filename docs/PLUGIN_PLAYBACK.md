# 用宿主播放器搭建工作台

[播放工作台示例](../examples/plugins/playback-desk/assets/desk.json)没有 Wasm 和后台权限。它使用同一个播放会话浏览目录、播放整组、插播、看同步文本和切换布局。搭配[离线来源](../examples/plugins/virtual-audio/src/lib.rs)可以试用专辑和课程两种场景。退出工作台后，原生播放列表、快捷键和进度继续使用原会话。

本页功能的最低清单接口为 `0.1.3`。当前宿主清单接口为 `0.1.4`，Rust 包 `iris-api` 和 `iris-plugin-sdk` 为 `0.4.0`。协议与 ABI 均为 2。发布前请核对[兼容矩阵](PLUGIN_API_0_0_1_MIGRATION.md)。普通显示、用户点击和 Wasm 主动控制有不同的授权范围。布局声明的文字、列表、封面、整轨文本和音频读数由宿主绘制，声明本身不赋予 Wasm 读取权限。程序主动控制播放仍须通过现有能力检查。

## 从目录选择目标

| 作者要表达的内容 | 约定 |
| --- | --- |
| 同一媒体出现两次 | 每行的 `SourceEntry.id` 在目录快照内唯一。第二行可设 `playback_id` 指向同一个稳定媒体，省略时使用行 ID。目录操作和焦点按行，解析、断点、收藏和临时队列按稳定媒体，来源播放列表保留每次出现的位置。 |
| 标注与可用性 | 在 `SourceEntry`、`PlaylistEntry` 或 `ResolvedMedia` 的可选 `details` 中提供 `creator`、`collection`、`cover`、`cover_revision`。目录行的 `unavailable_reason` 用于展示不可播放原因。缺少元数据仍可播放。 |
| 版本 | 用条目的 `variants` 描述选择，用户通过 `choose_variant` 调用宿主菜单。`playback.variant` 反映来源实际报告的版本。未报告时不根据请求选项猜测。 |
| 提供小型完整播放列表 | 在 `ResolvedMedia.playlist` 中直接给出摘要。用从零开始的 `playlist_index` 指定当前出现位置。该项必须匹配解析结果的稳定来源及条目标识。重复项不要依赖标题匹配。 |
| 提供跨页有限列表 | 使用 `PageBuilder::revision` 固定快照。用 `push_paged` 在 64 KiB 单次回复预算内分批，生成下一页游标时预留编码空间。内容、账号或顺序变化时废弃旧游标并更换修订。 |

`play_group` 收集同一目录的可播放项，保留来源顺序和重复项，从所选行开始播放。宿主逐页收集摘要，按需解析当前目标。跨页需要同一非空修订，不能混合不同账号或快照。每窗同一时间只收集一组，每次请求一页。上限为 256 页、10,000 个目录行和 16 MiB 摘要预算，单页等待 30 秒，整组 60 秒。游标循环、连续三页无进展且仍有后续页、末页失败、取消或超额时丢弃未完成的结果。用 `playback.group_progress` 显示已收集条数，`cancel_group` 取消收集。仅在播放器确认新目标加载后提交来源和位置。来源接受解析请求时还不能断言已经开始播放。

`queue_next` 插播所选条目。临时队列按 URI 去重。再次插播同一媒体会移动已有行，保留该行的标题、创作者、封面、版本和解析目录。按下和松开必须指向同一访问、同一页的同一行。`replace_queue` 需要目录已完整加载且有效，替换非空队列前用户须再次确认。队列修订、目录页或目标变化使旧操作失效。用 `playback_list` 操作原生列表，重排、移除、随机顺序和返回上一项与原生入口共用状态。不要根据目录的显示顺序自行维护下一项。

有 `control_playback` 权限的来源可用 `SourceEntry::as_playlist_entry` 生成稳定目标，再调用 `ui::playback::queue_add_batches`。每批不超过 200 项且满足回复字节上限，按返回顺序分次发送，插播批次的顺序已由 SDK 处理。宿主仅接受调用者拥有且可播放的条目，临时摘要按来源计费。多次追加没有整组原子替换语义。

从来源列表向前切项会先播放临时插播项，再返回来源。主动点播队列行则选择手动队列，保留整份列表。“播完暂停”对队列的每项生效。

用户选择具体行时，请使用宿主的 `playback_list`。声明式列表会校验行目标和修订。Wasm 的 `QueuePlayIndex`、`QueueRemove` 使用触发本次调用的窗口事件入队时的队列修订，异步任务沿用这份修订。执行前队列已变化，宿主会丢弃旧下标操作。同一批回复中，前面的命令改动队列也会使后续旧下标失效。

`QueueChanged` 仍只报告长度、当前下标和顺序模式。交换两条未播放项也可触发事件，即使这三个字段的值都没变。不要跨独立事件保存下标作为媒体标识，宿主无法从一次新调用推断旧下标所指的条目。

## 起播、重试与切换版本

| 用户意图 | 作者入口 | 效果 |
| --- | --- | --- |
| 从头开始 | `play_from_beginning` 或 `PlaybackStart::Beginning` | 忽略原有断点，从零开始 |
| 继续 | `resume_entry` 或 `PlaybackStart::Resume` | 允许恢复时取该媒体的有效断点，否则从零开始 |
| 指定位置 | `PlaybackStart::At { seconds }` | 接受有限、非负、在宿主定位范围内的秒数。直播不支持。该位置只用于这次打开 |
| 切换同一媒体的版本 | `choose_variant` | 来源解析期间原流可继续操作，宿主在交接时读取已确认位置和暂停状态，直播保持直播语义 |

Wasm 可通过 `ui::playback::open_with_start` 提交本次选择，来源用 `StreamBuilder::default_start` 提供默认意图。用户选择优先。两者都未声明时沿用原生断点策略，在允许恢复且没有有效断点时才使用来源时间提示 `start_position_secs`。无需在打开后补发定位。可重试的稳定目标使用 `retry_stream` 重新解析，过期的私有播放地址不能充当重试凭据。

同一目录行以相同起点连续提交，宿主在解析未完成时只发出一次请求。从“继续”改选“从头”可以替换在途请求。首次解析允许父条目指向实际子项。换版与重试须返回同一实际来源和条目，目标不符时保留原流。只有稳定的插件媒体可以换版。在原流定位会取消等待中的换版和对应的超时重试。原流已释放而新流解码失败时，重试仍使用交接位置。宿主在加载确认后显示来源实际报告的版本，允许同一媒体降档。

为自己解析的媒体提供同步文本时，用 `StreamStatus.request_id` 关联解析与接纳。换版的解析请求发自当前媒体，接纳回执会在新媒体代次到达。用当前窗口的 `MediaOpened` 提交轨道，避免把旧内容带到另一条媒体。可参考[离线来源](../examples/plugins/virtual-audio/src/lib.rs)。

## 布局参考

在 [flow](../examples/plugins/playback-desk/assets/desk.json) 的 children 中按需放置节点。可在独立页面容纳列表和同步文本，将播放条放在页面容器外或放进各页的常驻区域。

```json
[
  {"kind": "media_cover", "id": "cover", "size": 120},
  {"kind": "text", "bind": "media.creator", "value": "—"},
  {"kind": "text", "bind": "playback.variant", "value": "—"},
  {"kind": "button", "id": "versions", "action": "choose_variant", "label": {"value": "版本"}},
  {"kind": "button", "id": "modes", "action": "choose_playback_mode", "label": {"value": "顺序"}}
]
```

- [原生控制栏](PLUGINS.md#工作台播放控制)提供音量、静音、定位、上一项、下一项、暂停、缓冲和实际播放模式。条目模板在 `source.entries` 下可绑定 `item.creator`、`item.collection`、`item.unavailable_reason`。来源选择器 `media.sources` 还没有条目目标。
- 当前媒体可使用 `media.title`、`media.creator`、`media.collection` 和 `media_cover`。封面大小为 16 至 160 逻辑像素。使用已有 `RemoteResource` 授权，内容变化时更新 `cover_revision`。省略时，目录、由目录选中的媒体和入队摘要共用目录快照修订。按窗口、提供者安装、稳定媒体、修订、请求资源、上下文及隐私状态隔离。缺图或加载失败使用占位，队列持久化不保存封面请求凭据。[封面预算和回归用例](plugin-design-review/playback-source-tests.md)
- `playback_list` 仅用于主布局。每份主布局或辅助布局可各声明一次 `timed_text`、`audio_levels` 和 `audio_spectrum`。这些宿主视图直接放进流式布局，不能放入条目模板、画布、组件或区域回退。不要用同名保留绑定从通用文字或图片节点读取内容。

## 同步文本

使用当前流所属的已授权 `media_source` 或具有 `media_enhance` 的提供者，按当前媒体及代次调用 `ui::playback::set_timed_text`。每次提交一条完整轨道。轨道由提供者和轨道名区分，修订为递增的正整数。正文通过受限 Blob 传递。下面是 Blob 内的 JSON 数组，毫秒值使用十进制字符串。

```json
[
  {"segment_id":"first","start_ms":"0","end_ms":"1500","text":"第一段","translation":"Part one"},
  {"segment_id":"second","start_ms":"1500","end_ms":"3000","text":"第二段"}
]
```

支持每窗最多四轨，每轨不超过 512 KiB、4,096 段。每段 ID 唯一，正文非空，按开始时间非递减排序，结束时间须晚于开始且不超过七天。最多八段同时高亮。使用左闭右开区间，空档不高亮。同一时刻按提交顺序显示，最后开始的活动段作为滚动锚点。整轨通过验证后才替换，旧修订或失败的提交不能破坏原轨。

`{"kind":"timed_text","id":"transcript"}` 使用宿主播放时钟。主窗可切轨、以 100 ms 为步长在 ±60 秒内调整显示延迟，并在可定位时点段落跳转。显示时从播放位置扣除延迟，定位时将它加回段首。暂停或缓冲时停止计时。定位保留索引，改用原生回报的位置高亮。滚动后暂停跟随，用“回到当前段”恢复。选择段落旁的“全文”可滚动阅读、选取和复制原文与显示中的译文，返回列表不会触发定位。辅助窗共享时间，保留独立的滚动和译文显示选择，不能通过段落定位。换媒体或提供者失效时清除旧轨道。

## 音轨读数与分析授权

`audio.codec`、`audio.sample_rate`、`audio.channels`、`audio.bit_depth`、`audio.bitrate` 和 `audio.format` 取自播放器当前音轨。解码格式和源位深分别显示，源位深无法确定时留空。

`{"kind":"audio_levels","id":"levels"}` 显示每声道 RMS 和峰值。`{"kind":"audio_spectrum","id":"spectrum"}` 显示六个频带，仅支持采样率至少 12 kHz 的单声道或立体声。示例的 8 kHz 测试音轨可验证电平和频谱不可用的情形。

仅显示频谱且音轨不支持时，宿主停止采样和定时刷新。若另有可见且已授权的电平表，仍可分析电平。切换音轨会撤销授权，即使紧接着切回原轨也需重新授权。音轨变化时，仍属于同一媒体与文本轨的阅读位置、全文和译文选择继续保留。

分析需要用户单独授权。授权限定在工作台实例、播放窗口、媒体和音轨内，多个可见视图共用一份最新结果。停止授权、进入隐私模式、暂停、缓冲或所有需求视图不可见时停止分析。宿主在 EQ 后、音量和静音前取样，每 80 ms 至多更新一次，因此静音也能测得电平。插件不能指定滤镜、接收 PCM 或读取分析样本。[支持范围与测量记录](plugin-design-review/audio-analysis.md)

## 与内容插件协作

搜索、编辑、复制、附件和动态内容由 [#350](https://github.com/Alpenl/iris/issues/350) 的内容面板负责。工作台切页不改变当前媒体。时间点点击复用播放定位确认入口，普通时间文本不需要语音转写。

保存笔记或讨论的时间点时，在清单中订阅 `seeked` 并使用 `HostEvent::Seeked.position` 更新当前时间。宿主等播放器确认落点后再发送该事件。暂停时的连续定位可能都在常规 `Tick` 的 200 ms 限流窗口内。参见[示例共用的播放状态](../examples/plugins/shared/playback.rs)。

[独立合并验证](plugin-design-review/playback-integration.md)记录了这两个开发分支的接入点、冲突和实窗结果。
