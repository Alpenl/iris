# #353 开发与验收记录

本轮从 `34c3cd58` 的宿主和接口 `0.1.2` 开始，包含 `212ea425` 的声明式播放控制。使用独立的 `codex/353-playback` 工作树。候选清单接口为 `0.1.3`，Rust 包为 `0.3.0`。测试环境为 2026-12-24 的 macOS arm64，Rust 1.100.0。

[作者指南](../PLUGIN_PLAYBACK.md) · [开发约束与复跑](../TESTING.md#353-工作台播放回归) · [规划单](https://github.com/Alpenl/iris/issues/353)

## 复用范围

- `iris-api` 和 SDK 描述可选的媒体摘要、起播意图、同步文本和宿主绘制节点。宿主、SDK 和 CLI 共享清单和作用域校验。
- `iris-app` 使用已有目录访问、播放器会话和播放列表。目录行、稳定媒体和当前来源中的出现位置分别校验。加载确认后再提交来源归属。手动队列保留既有 URI 去重和持久化语义。
- `iris-plugin-host` 沿用来源请求、授权、资源账本、媒体代次、增强任务和播放时钟。`iris-core` 复用现有事件泵、单次加载选项和 EQ 链。`iris` 复用原生列表、版本菜单、播放模式和工作台布局。
- [#350](https://github.com/Alpenl/iris/issues/350) 继续负责内容面板、搜索结果、编辑与附件。两个开发树分别交付，交叉验证在临时合并树完成。[#351](https://github.com/Alpenl/iris/issues/351) 的停靠、拆窗和转写没有移入 #353。

## 本轮证据

| 计划 | 已执行的检查 | 证据或边界 |
| --- | --- | --- |
| T01 控制栏 | Amber Dial 实窗用原生媒体前进、后退、五种顺序、音量拖放与键盘、静音、进度弧、焦点和退出。一次指针提交、两次键盘定位，取消路径无额外派发。 | 一次并发构建期间方向键计数断言失败，保留严格断言并增加实际计数诊断。独立三轮和随后整套复跑通过。没有证明失败由构建负载引起。 |
| T02 专辑 | 实窗安装两个独立示例包，从来源进入两页共四行的目录。选 A 播放整组，离开原页插播第三行 X，通过原生 PageDown 回到 B。打开辅助窗，缩窄主窗，退出后保持原播放位置与暂停。 | 顺序记录为 `[0, "queue", 1]`。测试来源是三秒校准材料，不接入音乐服务。快捷键走原生步进逻辑，未实测硬件按键。 |
| T03 起点 | [起点决策](../../crates/iris-app/src/plugins/dispatch.rs)和[播放器选项](../../crates/iris-core/src/player/scoped/tests/lifecycle.rs)覆盖显式零秒、指定位点、恢复开关、历史与来源提示、直播和暂停切换。 | 固定输入和播放器测试，未在物理设备上进行完整的 80 秒课程离开与重开。 |
| T04 版本 | 选不同版本时，宿主等待实际加载。已验证提供者报告与请求不符、未报告版本、失败回滚及重试。实窗在暂停的 1.5 秒处通过原生菜单从第一版切换到第二版，保留位置与暂停，清除旧分析授权。 | [来源测试](../../crates/iris-app/src/plugins/tests/mod.rs)和[实窗脚本](../../scripts/test-window-interactions.py)。没有版本报告时保留选择入口，不勾选首项。 |
| T05–T06 队列 | 来源重复项、插播上一步与返回、随机轮次、拖放去重、同 URI 删除重插、仅重排未播项、候选组被取消、来源撤权及写入失败。 | [播放组](../../crates/iris-app/src/plugins/tests/playback_group.rs)、[原生列表](../../crates/iris/src/ui/sidebar/playlist.rs)、[存储](../../crates/iris-core/src/store/queue.rs)。 |
| T07–T08 分页和封面 | 测试超过单次回复预算的来源、末页失败、混合修订、延迟返回、换窗口、撤权、授权变化、图片解码与像素预算。 | [详细记录](playback-source-tests.md)。封面使用受控响应，离线示例没有外部封面。 |
| T09 同步文本 | 真实 Wasm 经 Blob 提交双语轨，宿主测试正负延迟、倍速、缓冲、暂停、定位和换媒体。索引测试同时间、重叠、空档、旧修订、轨数限制及资源释放。实窗切换译文后点击第二段，定位一次，原生位置 1.5 秒。 | [索引](../../crates/iris-plugin-host/src/ui/timed_text.rs)、[窗口阅读状态](../../crates/iris/src/ui/workbench_view/media.rs)、[真实包](../../crates/iris-plugin-host/tests/plugin_v2_examples.rs)。手动浏览和恢复跟随按两份阅读状态测试，未实测双窗长文本触控滚动。 |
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

## 交付前仍需验证

- 本轮 Windows 11 实窗与 4 项修复尚需在 macOS 复跑并通过远端受信任双平台 GitHub Actions CI。
- 双端仍需人工核对读屏（VoiceOver / Windows 讲述人）、物理媒体键、实际声卡输出延迟与长时间可视化绘制内存/帧时曲线。
- 正式发版时按仓库矩阵执行最低宿主、候选宿主及已安装包原地升级校验；保留 [#353](https://github.com/Alpenl/iris/issues/353) 的原关闭条件至剩余未验项关闭。

## 后续取舍

| 方向 | 下一步及启动条件 |
| --- | --- |
| 连续播放 | 保留按需解析和显式重试。短效凭据和加载失败使提前打开下一条有权限及过期风险。先用断网、短效地址及不可用项测量切换间隙，再决定预加载、无缝或淡化。 |
| 音效和视觉 | 保留已有 EQ、声道与可测的电平、频带。待实际声卡与长时间绘制数据就绪，再评估响度、参数化 EQ、设备选择、波形、节拍、逐词动画及封面特效。 |
| 系统集成 | 沿用现有媒体控制入口。系统封面和创作者需要单独验证锁屏披露、撤销与缓存释放。迷你窗、启动工作台偏好及关窗续播等待退出行为和资源回收验收。 |
| 媒体库与离线 | 离线来源验证了受限随机读取。目录扫描、索引、提取标签、持久缓存仍需目录授权、配额与撤权清理设计。单次附件选择不扩大授权。 |
