# 插件工作台双平台验证

> [!NOTE]
> **历史验收归档**：本文 §1–§8 记录 2026-12-15/16 `gpui-0.3.0` 候选分支期间的双平台实测与 `GPUI 0.2.2` vs `0.3.0` 对照数据；该分支现已合入 `main` 并自 `v0.0.43`（API `0.0.3`）持续发版至 `v0.0.56`（API `0.1.0` → `0.1.1`，兼容 `0.0.3` / `0.1.0`；`iris-api` 与 `iris-plugin-sdk` 三版均已发布至 crates.io，`0.1.1` 见 [run 50814710353](https://github.com/Alpenl/iris/actions/runs/50814710353)）。2026-12-21 与 2026-12-22 复测及 Issue #269 关闭条件修订同步分别见第 9、10 节；现行架构与持续测试基线请见 [ARCHITECTURE.md](../ARCHITECTURE.md) 与 [TESTING.md](../TESTING.md)。

2026-12-15 · [#269](https://github.com/Alpenl/iris/issues/269) · [历次验收](12-acceptance.md) · [逐次样本](15-samples.json)

**结论**　继续使用候选分支 `gpui-0.3.0`。已修复视频遮挡、切页丢失焦点、进度调节、增强报错后布局消失，以及后续复测发现的多环拖动、旧媒体控件和退出时音频下溢问题。最后两节列出的证据仍有缺口，暂缓切换默认播放器、冻结公开契约和关闭 Issue。

## 1. 默认播放器基线

在同一台 Apple M4 和同一台 Windows x64 机器上分别对照 `34172aa1`（GPUI 0.2.2）与 `2daabe86`（GPUI 0.3.0）。计时用带 devtools 的 release 构建，早于本轮修复。每次使用隔离配置和同一段 1280×720、24 秒红色视频。交替执行五对，保留第 0 对预热样本但不计入中位数。不同系统间的数值不作横向比较。

| 观察量 | macOS 0.2.2 | macOS 0.3.0 | Windows 0.2.2 | Windows 0.3.0 |
|---|---:|---:|---:|---:|
| 启动到可查询 UI，ms | 270.22 | 281.18 | 625.36 | 486.94 |
| 打开到 mpv 视频参数可读，ms | 150.53 | 148.48 | 121.43 | 125.39 |
| 打开到首次截图中心出现红色，ms | 210.33 | 211.37 | 444.80 | 450.05 |
| 首次空格到暂停属性生效，ms | 0.237 | 0.269 | 0.373 | 0.559 |
| 再次空格，ms | 23.728 | 0.864 | 0.640 | 0.498 |
| 鼠标移动后空格，ms | 0.896 | 0.896 | 0.724 | 0.925 |
| 空闲三秒进程 CPU 时间，ms | 70 | 60 | 78.125 | 78.120 |
| 空闲常驻内存，字节 | 179339264 | 129785856 | 96937984 | 82112512 |
| 播放常驻内存，字节 | 200605696 | 160112640 | 189886464 | 174776320 |
| 带 devtools 的可执行文件，字节 | 60600888 | 65274824 | 58316800 | 64914944 |

候选版本两端 RSS 都下降，macOS 可查询 UI 约慢 11 ms，两端首次红色视频截图中位数分别晚约 1 和 5 ms。Windows 首次按键和鼠标后按键较慢。按轮次配对后，首次红色截图差值在 macOS 为 −14.8 至 +7.1 ms，Windows 为 −8.3 至 +27.3 ms。两端各有提前和延迟。Windows 四对均在第 4 次采样见到红色，采样间隔包含 40 ms 等待和截图耗时，无法据此区分 5 ms 的呈现差异。Windows 首次按键四对都较慢，差值 +0.047 至 +3.571 ms。macOS 启动到 UI 可查四对也都较慢，差值 +5.9 至 +58.9 ms。样本不足以排除回归，尤其不能用暂停属性推算物理按键到屏幕的响应。

- macOS 可见窗口空闲 5 秒，`proc_pid_rusage` 的 package idle 唤醒均为 0，interrupt 唤醒分别为 336、345 和 18、321、18。排除一次最小化样本。波动较大。Windows 只记录进程 CPU 时间。
- 计时组中 macOS 视频输出丢帧为 0，Windows 两版本启动时均有 2–4 帧。Windows 另测从 0.5 秒到 11 秒计数没有继续增加。两端均未观察到缓存暂停或解码丢帧。当前 mpv 的 `audio-underrun` 属性不可读，另查播放器告警。
- 在独立的连续播放测试中按基线、候选、候选、基线的顺序，各平台做四次 21 秒播放。第 1、10、21 秒均确认 AAC、48 kHz 输出和音频时间推进，未见缓存暂停或 mpv 下溢警告。macOS 上两次基线启动有 `RefCell already borrowed` 日志，候选未见。早期 macOS 影院交互日志中录到两条音频设备下溢警告。
- 用本地 AAC 视频独立复现了退出时下溢。在 1.25 秒后直接退出的 5 次均告警，先暂停再退出的 5 次无告警。窗口停止呈现后，插件和存储清理期间 mpv 仍在播放。现在在清理前对播放中的会话发出一次暂停，随后保存进度，保持先销毁视频表面再关闭会话的顺序。原两组各重跑 5 次，均无告警。样本中的 `exit_underrun` 记录每次是否告警。未屏蔽 mpv 日志。
- 两端均跑过 132 组插件界面组合，关闭面板后 2 秒内根视图绘制计数分别保持 310 和 372。macOS 跑过照片管线、详情、筛选、动画、图库、传输、预览、阅读和混合媒体。Windows 本机另测原生照片、菜单和筛选。托管桌面照片覆盖与本机记录分开计算。

### 实际分发体积

两版均使用对应平台的同一套媒体 SDK，分别通过各自的打包脚本执行 `--mode local --version 0.0.43`，不使用开发者证书，不上传产物。macOS 两个应用包均通过临时签名和严格校验。两端包体积对照都早于多环、旧媒体控件和退出暂停修正。Windows 候选包还早于装饰故障和切页焦点修正。最近的修正用两端开发构建实测。DMG 尺寸受文件系统压缩影响，保留 ZIP 对照。

| 产物，字节 | 0.2.2 | 0.3.0 |
|---|---:|---:|
| macOS ARM64 ZIP | 37695106 | 37746925 |
| macOS ARM64 DMG | 43894818 | 41683797 |
| Windows x64 ZIP | 43472245 | 44506906 |
| Windows x64 安装包 | 29180594 | 30223811 |

macOS ZIP 增加 51,819 字节（约 0.14%）。Windows ZIP 与安装包分别增加 1,034,661 和 1,043,217 字节，安装包增加约 3.58%。两版均只跑本地打包验证，未覆盖用户机器上的安装或升级。

## 2. 安全启动与恢复

两端均用临时配置启动普通进程与 `--safe-mode`。同一配置的第二个普通进程返回 1，第二个安全进程返回 0，已有窗口保持可用。损坏的启动记录原件保留。安全模式打开第二扇窗口，从清单禁用指定插件，退出并用同一配置正常启动，已禁用项无法再次获准唤醒，另一项仍可用。自动化只对临时配置打开测试授权与恢复命令。

Windows 另用合成的连续启动失败记录触发原生对话框。选择安全启动得到 `CrashLoopPrompt`，执行计数为零，选择普通重试恢复正常启动。用临时配置分别由普通和安全窗口持有配置锁。第二进程两种启动方式共四种组合都出现原生占用弹窗。逐个按进程定位并关闭后，第二进程分别返回 1 和 0，原窗口模式、计数和查询均正常。自定义配置不会经过默认用户的命名管道，转发隔离另由单实例测试覆盖。macOS 针对同样的启动记录，使用临时构建在进程内调度 AppKit 的 `performClick:`，由实际 `NSAlert.runModal` 返回选择。安全模式返回 `CrashLoopPrompt` 且各执行计数为零，普通重试发现两个内置包，退出返回 0 且清除进行中标记。四种实例冲突组合均通过。该探针只存在于临时源码副本，未改变系统权限。损坏目录、归因不足不误禁用、Hub 和执行会话隔离、一次性命令不重发另由[宿主测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/tests/lifecycle_and_safe_mode.rs)和[应用测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/tests/wave3.rs)覆盖。

## 3. 按需激活与多窗供流

两端通过安装审核加入 50 份有效的 watch-stats 测试包，再打开本地 PNG 和右键菜单。仅对指定会话授权照片唤醒。下表为每个场景读取的进程累计计数。

| 场景 | 发现 | 编译 | 实例化 | 来宾调用 |
|---|---:|---:|---:|---:|
| 仅两个内置包 | 2 | 0 | 0 | 0 |
| 加 50 个无关包 | 52 | 0 | 0 | 0 |
| 只命中一个 | 52 | 1 | 1 | 4 |
| 安全模式首窗及次窗 | 0 | 0 | 0 | 0 |
| 禁用目标并正常重开 | 52 | 0 | 0 | 0 |

[官方 WebDAV 用例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/tests/support/official_webdav.rs)用同一控制实例为两窗分别建立播放会话，核对两个中继 URL 不同。第二窗更新读取位置并取消浏览后，两窗均能读完。关掉第二窗仅取消其自身的流。重开后从其中一窗禁用插件，两个已接收的流都取消，宿主退出时资源账本归零。这组用例在两端各独立通过五次。另用本地只读服务在 122.71 秒内核对 121 次读取，每次 49,051 字节，末窗关闭后控制实例从 1 降至 0，资源账本归零。续签、令牌替换、撤权、更新、缓存和待机由独立宿主用例覆盖。

macOS 在隔离目录另跑了 WsgiDAV 换密和本地换包组合。使用两个合成密码，仅监听回环地址。两个已播放窗口在换密后浏览新目录，均得到 HTTP 401、`Auth` 和 `password` 字段提示。在一窗更新密码后，原两条中继仍用旧授权，重新请求时上游均返回 401，回环端均为 502，未交付媒体。两窗重新打开后各读到 49,051 字节。测试使用了原始 WebDAV 包，随后在独立的 `example.rotation` 测试包中复用同一 Wasm，通过本地审核流程从 1.0.0 升至 1.0.1，保留安装身份。两条换包前的流均取消，重开后仍能完整读取，禁用后停止供流并回收。正常释放已替换的句柄后，组合测试连续通过三次。若测试进程一直持有四份旧播放对象，再申请第五份会触发[单插件四会话配额](../../crates/iris-base/src/rt/mod.rs)。该限制按实际持有期计算。此处为显式安装本地包，GitHub 更新等所有窗口停止供流的策略由[更新测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/github.rs)另验。

十分钟受限流量测试两端均未错过读取期限。macOS 600.005 秒，平均 3,087,430 字节/秒。Windows 600.104 秒，平均 3,114,547 字节/秒。该测试测量传输期限，不能证明每帧均按时显示。

## 4. 琥珀唱盘

- 100 秒真实 mpv 媒体拖至 75%，macOS 到 74.999882 秒，Windows 到 74.907047 秒。拖动只更新预览，抬起提交一次。Tab 往返后两次方向键分别提交一次。Esc、调整尺寸和退出均取消拖动，迟到的抬起事件不会跳转。
- 圆弧与条形进度共用键盘和辅助功能动作处理。Windows UI Automation 在带标签的 Slider 上设置 12.5 秒，焦点和 mpv 同步更新，提交一次。拒绝失效工作台、旧媒体、非当前页面、模态遮挡和越界数值。
- 同一画布原先只为最后一个环注册拖动和抬起事件。内环按下后停在 20%，抬起未跳转。现在两个环都能独立从 20% 预览至 60%，内环抬起至 80%、外环至 40% 各提交一次。macOS 实际落点为 79.999932 和 40.000054 秒，Windows 为 79.744894 和 39.935948 秒。测试等窗口尺寸和实际绘制位置都更新后再按下。
- Windows 原生 UI Automation 持有旧进度控件时，切换视频后仍能让新视频跳到 15 秒。GPUI 根据元素路径生成 AccessKit 节点标识，现在进度控件包含媒体代次，页面内容按页面 ID 分开。复测原对象返回 `ElementNotAvailableException`，新视频维持在 0.041667 秒且提交为零。重新获取的控件可设置 12.5 秒。三种唱盘模式都覆盖了这个过程。
- macOS 在临时构建内查询当前窗口的原生辅助功能树。前台状态下连续三次读到带标题的 `AXSlider`，聚焦后方向键增加 5 秒，原生增量动作再加 5 秒，Tab 离开、Shift+Tab 返回，原生减量动作回到 5 秒。各动作只提交一次。未启动 VoiceOver。另一次未记录前台状态的运行中，增减有效，焦点标志始终为假，未计为焦点通过。
- 在独立的章节刻度示例副本中让 `WorkbenchRegionRequest` 返回 `ErrorCode::Internal`，此前基础进度环随工作台一起消失。现仅在原安装身份和包摘要仍有效时保留已确认的布局，清除装饰数据，按静态 fallback 绘制。失败的来宾不能接受新请求。两端实窗分别在纯声明式、正常增强和增强报错三种模式下完成上述拖动、按键与取消测试。禁用、卸载、身份失效、故障隔离和致命渲染错误仍退出工作台。工作区测试另用无效的区域回复复现故障，检查原工作台实例和退出尺寸。

## 5. 双窗、辅助窗和原生视口

两端实窗分别在 4 秒和 15 秒暂停，打开琥珀唱盘和深海影院。重复打开歌词窗只产生一扇。影院全屏再还原，唱盘及歌词窗口保持独立。退出唱盘关闭歌词窗，恢复 1000×672，另一窗播放位置不变。末窗关闭后进程返回 0。Windows 跨两台显示器移动主窗、歌词窗和视频底层，DPI 为 168 → 144 → 168，播放从 12.5 继续到 16.67 秒。共享设置、窗口覆盖和旧图标地址隔离另有自动测试。

macOS 在 AppKit 切换空间期间立即恢复置顶可能把窗口留在非活动空间。沿用启动时全屏恢复的等待时间，届时复核当前置顶偏好。五次置顶恢复的原生层级均为 3，等待中关闭置顶后为 0。最后交替启动 4 次普通窗口与 4 次置顶窗口。32 次采样中有 1 次 AppKit 报告被遮挡，当时应用已不在前台，CoreGraphics 仍报告窗口在屏。未强制抢回焦点。这组采样不能排除切换到非活动空间的情形。

## 6. 多插件影院

- 确定性数据对应 10,000 项、79 页。模型验证 1140 与 564 宽度下的 6 列与 3 列、焦点恢复、两页重查上限和来源隔离。另在 macOS 和 Windows 分别开两个合成 WebDAV 源，各自 10,000 个对象，均有 `00000.mp4` 和 `00000.en.srt`。实窗依次播放，A 显示红色视频与 Local A，B 显示蓝色视频与 Local B，服务端 GET 记录与各自来源一致。两端均在 B 播放时按空格确认暂停。
- 修复背景遮住原生视频及控制行占据过多高度。只绘制视口以外的背景。宽度按 1140 → 564 → 1140 切换，高度 700，macOS 最后一轮视口高 572.5 → 368 → 572.5，Windows 约 577 → 374 → 577。每个尺寸均检查真实截图中心的红色像素，退出后仍暂停。这组历史样本使用临时的直接播放按钮。第 8 节的回归改用原始示例包，覆盖从首页打开本地文件。
- 从详情进入播放页时原按钮被移走，空格键曾失去响应。导航、后退和前进现在都取消旧页指针状态并把键盘焦点交还给当前窗口。回归测试在实际切页后检查焦点与空格键的播放和暂停效果。
- 官方 Wasm 读取独立的 WsgiDAV 4.4.1 / Cheroot 11.1.2 只读回环服务。9,000 项 71 页，首页 1.174 秒，全部 2.113 秒，测试进程最大 RSS 79,691,776 字节。该服务 10,000 项响应约 140,020 个 XML 节点，先触发 131,072 节点限制，10,001 项也拒绝，随后普通请求可正常读取。保留节点、字节、条数三种限制。此结果不能外推到远程网络。
- [字幕授权端到端测试](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/tests/subtitle_transfer_e2e.rs)使用本地接收端。A 仅接收一次，B、失效轨道、失效会话、错误目的地和重复请求均为零。未发送用户字幕到外部服务。

## 7. 工具与发布

[插件 CI 脚本](../../scripts/run-plugin-v2-ci.py)在两端将同批包交给宿主、SDK 校验器和作者工具。SDK 验证安全解包后的目录，宿主及命令行工具还验证容器。11 个示例和两个内置包通过，悬空引用、300 个命令和权限不匹配的包均拒绝。另核对 v0.0.42 原始发布包摘要，两个旧包在三条路径上均因旧接口被拒绝。本轮未变更已发布 API、SDK 或官方包。

[分支原提交的 Checks](https://github.com/Alpenl/iris/actions/runs/49517110501)覆盖 macOS ARM64、Intel 及 Windows x64，仅代表 `2daabe86`。工作区修改在本机与 Windows 测试目录验证，22 个变更的非文档文件逐个比对 SHA-256 一致。并发构建期间出现过 HLS、更新器启动超时和 Windows 拖动失焦，独立复测通过。不能据此保证高负载下无偶发失败。

### 工作区结果

| 检查 | macOS ARM64 | Windows x64 |
|---|---:|---:|
| 工作区默认测试通过 / 失败 / 忽略 | 1359 / 0 / 21 | 1377 / 0 / 21 |
| 插件 V2 脚本内的 Rust 用例 | 17 通过 | 17 通过 |
| 同批归档判断一致 | 16 / 16 | 16 / 16 |
| 格式、项目检查、全目标严格 Clippy、官方包校验 | 通过 | 通过 |

默认忽略的 21 项都在本轮单独执行过。V2 脚本的 17 项中有 16 项默认忽略，另一项与默认套件重合。另跑了 2 项中继基准、1 项执行引擎对照、1 项真实 HLS 解码和 1 项十分钟传输。长时测试记录来自本轮分阶段验证，未对每次 UI 修订重复计时。各行不相加。两端最后一轮实窗各七组均通过，包括基础唱盘、章节刻度、增强故障、原生视频、插件生命周期、输入焦点、双窗与辅助窗。最后一轮 Windows 工作区与官方包复测经 SSH 在后台执行。

### 复测方法

先按[仓库验证清单](../../AGENTS.md)检查工作区，再运行插件套件。实窗测试会切换前台焦点和全屏，需要独立的测试桌面、FFmpeg、带 devtools 的 Iris 和打包好的示例。Windows 工作桌面只用于正常工作，后台 SSH 会话可执行无界面的测试。下面使用 macOS 路径，Windows 将可执行文件改为 `iris.exe`。官方 Wasm 校验和来宾测试按 CI 使用已验证的同版本产物。设置 `IRIS_VERIFIED_OFFICIAL_PLUGINS` 时仅在使用这些产物的命令中指定，避免影响模拟打包环境的 Python 单测。

```sh
python3 -B scripts/run-plugin-v2-ci.py
cargo build --locked -p iris --features devtools
BIN=target/debug/iris
EXAMPLES=target/plugin-v2/examples
python3 -B scripts/test-window-interactions.py --bin "$BIN" --plugin-lifecycle "$EXAMPLES/example.watch-stats.irisplugin"
python3 -B scripts/test-window-interactions.py --bin "$BIN" --workbench-dial "$EXAMPLES/example.amber-dial.irisplugin"
python3 -B scripts/test-window-interactions.py --bin "$BIN" --workbench-dial "$EXAMPLES/example.amber-dial-marks.irisplugin"
python3 -B scripts/test-window-interactions.py --bin "$BIN" --workbench-video "$EXAMPLES/example.deep-cinema.irisplugin"
```

故障装饰的自动回归在工作区内运行，可用 `cargo test --locked -p iris-app --lib failed_decoration` 单独复测。为隔离主题切换测试中的异步通知，测试现在逐次检查脏标记，等目标插件的主题槽实际更新。修正后该用例在两个平台各独立通过六次。

## 仍缺的自动化与环境证据

- 仍需解释 macOS 启动与 Windows 首次按键差异，补 Windows 系统唤醒和实际呈现时间。macOS 的 `block 0.1.6` 仍有上游 Rust 未来不兼容提示。
- macOS 非活动空间启动、外部 WebDAV 的网络延迟和服务商签发凭据的自然过期仍需相应环境复验。
- 上述工作区结果不覆盖修订后 Intel Mac 或已签名发布物。未发版、未切换默认分支、未关闭 Issue。

## 需要设备或人工配合的项目

1. 两端彻底退出后按住物理 Shift 启动，检查安全模式、禁用与正常重开。
2. 用 VoiceOver 和 Windows 讲述人分别听取进度环的名称、角色、当前值，实际调节并切换焦点后返回。
3. 播放中跨屏、进入全屏、物理拔除外接显示器并重新连接，核对主窗、歌词窗和视频底层位置、连续播放和退出回收。
4. 用实际输入设备与屏幕呈现计时校准软件观测结果。

## 8. 可重复的实窗验收

2026-12-16 合入 #268 后，双窗实测复现了唱盘恢复焦点后空格键无效。没有视频视口时，工作台的焦点节点缺少媒体快捷键上下文。现在它和普通视口共用按键规则，同时保留遮挡层、输入框和侧栏的优先级。

在独立桌面上运行以下命令。Windows 使用 `target/debug/iris.exe`。需要本机 ffmpeg 支持 libx264，或通过 `--movie` 指定和 CI 相同的 100 秒、4 fps 红色视频。Windows 会采样应用所在桌面区域，测试期间请勿遮挡窗口。

```sh
cargo build --locked -p iris --bin iris --features iris/devtools
python3 -B scripts/build-example-plugins.py
python3 -B scripts/test-window-interactions.py --bin target/debug/iris \
  --workbench-suite target/plugin-v2/examples --output-report target/workbench-desktop.json
```

[桌面脚本](../../scripts/test-window-interactions.py)用全新临时配置分别检查以下流程。Checks 的 `photo_desktop` 使用相同的调试程序和本轮已校验的示例包，成功后上传 JSON。缺少图形设备时保留原因。

- 普通和安全进程分别持有配置锁时，第二个普通和安全进程按预期退出。损坏的启动记录保留原件。合成连续两次启动失败，检查非交互环境选择安全模式、执行计数为零和本地照片可用。此项未点击原生对话框。
- 打开照片和菜单，比较仅内置、另装 50 个包、单项命中和安全模式，禁用后正常重启。
- 两种唱盘检查真实落点、单次提交、取消、键盘与双环。拖动后让进度环保持焦点，按两次空格核对播放和暂停，把指针移到窗口顶部检查标题栏。Windows 还通过 UI Automation 检查焦点和旧控件失效。
- 影院安装原始示例包。已有视频时进入工作台应留在首页。从首页打开另一个本地文件应进入唯一包含视口的页面，后退和前进应保留文件和暂停状态。验证空格及 1140×700 → 564×700 → 450×330 → 1140×700 的原生画面。打开操作从选定路径开始，不操作系统文件选取器。
- 手动复查小窗口时，滚动唱盘到歌词按钮并打开歌词窗。影院的控制区可以滚动到全屏按钮，视频应持续可见。空媒体源列表从宿主提供的入口添加 WebDAV，取消授权后核对字段、重新提交，模拟目录请求失败后重试，再从海报进入详情并播放同名字幕视频。
- 两个窗口分别使用唱盘和影院。打开第二个视频暂停前窗，重复打开歌词窗、全屏往返、聚焦和切换播放权，打开原生照片不暂停音视频，退出工作台后检查关联窗回收、兄弟窗口进度和末窗退出。

Windows 测试控制端把合成拖动的按下、移动和释放直接交给实窗的 GPUI 事件分发。单独投递 Win32 按下消息会使 GPUI 捕获真实指针，但系统按键状态仍是松开。重绘产生的无按键移动可能因此取消测试拖动。环外未命中和环内命中均按下、释放，并分别核对预览与提交。混用异步点击和直接派发时，前一次点击的无按键移动或松开可能晚于下一次按下。检查悬停标题栏时也等它收起后再拖动。其他点击、滚轮和 UI Automation 仍走系统路径。合成拖动覆盖命中、预览和提交，物理指针捕获仍需设备验证。

[官方 WebDAV 用例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/tests/support/official_webdav.rs)等待服务端收到请求才关闭目录，放行迟到的 503 后验证新目录与两路供流。另在 10,000 项分页后返回 401，核对认证错误、密码字段提示、单次请求和后续可用性。实测发现同一批次中新浏览请求可能先于旧目录的取消通知送达来宾，导致误报并发超限。现在宿主先取出本批命令，再交付已登记的取消通知，最后派发命令。回环服务可控地复现这些响应，外部服务商的实际网络和自然过期仍需另测。

### 默认播放器配对采样

准备相同媒体 SDK 下分别由 `34172aa1` 和候选代码构建的 `--release --features iris/devtools` 可执行文件。每次开新进程、配置目录和控制端点。下列命令另需 ffmpeg 和 AAC 编码器。Windows 需额外传入 `--allow-desktop-capture`。

```sh
ffmpeg -nostdin -f lavfi -i color=c=red:s=1280x720:r=24:d=24 \
  -f lavfi -i anullsrc=r=48000:cl=stereo -t 24 -c:v libx264 -pix_fmt yuv420p -c:a aac target/red.mp4
python3 -B scripts/bench_workbench.py --baseline "$BASELINE" --candidate "$CANDIDATE" \
  --movie target/red.mp4 --pairs 8 --output target/workbench-pairs.json
```

[配对脚本](../../scripts/bench_workbench.py)保留预热对和二进制、媒体摘要。比较时排除第 0 对。控制连接重试间隔为 2 ms，分别记录进程启动到连接、首次 UI 回复、打开到视频参数、首次观察到红色、按键处理及暂停属性可读的时间。macOS 取本窗截图，Windows 仅在中心命中该进程的可见窗口时取一个桌面像素。两者包含采样耗时，不代表面板扫描时刻。macOS 唤醒计数来自进程，Windows C1、C2、C3 转换计数来自整机，不能归因到单个进程。音频检查包含输出时钟和 mpv 下溢警告。

## 9. 2026-12-21 安全卸载与双窗供流复测

macOS 27.3 ARM64，以 `8792bb89` 加本轮工作区修订为基础。以下区分了正式包、开发构建和宿主测试的覆盖范围。

- **正式包 v0.0.52** 在临时目录使用外部进程持有的配置锁，普通启动返回 1，`--safe-mode` 返回 0。两次均未创建插件目录，已有配置和损坏的启动记录逐字节不变。该检查仅覆盖配置锁冲突。
- **第 8 节实窗脚本**使用带 devtools 的本地开发构建，六组均通过。普通和安全进程分别持有配置锁时，第二进程的普通和安全启动均分别返回 1 和 0。合成连续两次未完成启动的记录后，非交互选择进入 `CrashLoopPrompt`。安全模式首窗与次窗均零执行。打开本地照片与菜单，额外安装 50 份测试包时发现共 52 个插件，编译、实例化、来宾调用均为 0。仅命中一项自动化后，三个计数分别为 1、1、4。禁用目标再普通重启，原触发请求被拒，另一项仍可用。
- **播放和窗口**使用同一开发构建。两种唱盘拖至 75% 均一次提交，100 秒视频实际落点为 74.999882 秒。双环分别落在 79.999932 和 40 秒。影院四个尺寸的视口高分别为 573、370、130、573，四次都采到红色画面。双窗验证全屏往返、照片不抢占播放、歌词窗随工作台回收、末窗退出。
- **安全卸载**此前未写恢复身份，且安装记录解析失败后仍会删除原件。现在两种模式共用同一卸载过程。删除数据前先取得状态锁和来源锁，任一锁被占用时原数据不变，摘要清理失败后也可按原身份重试。
- **插件更新中断**的[宿主回归用例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/src/tests/lifecycle_and_safe_mode.rs)在临时目录和内存凭据库中模拟确认前后两种磁盘状态。第 2 版已确认但尚未提交暂存写入时，保留数据卸载后重装第 3 版，或直接升级第 3 版，均读回第 2 版的值及修订号。基线损坏时阻止归档，基线丢失时阻止纯声明包替换，两者均保留恢复材料。第 2 版未经确认时，重装同一候选或直接升级后回滚均读回第 1 版。新包写入失败保留原候选暂存，迟到的旧版本回滚不会删除新候选的写入。
- **官方 WebDAV** 使用仓库内的 `iris.webdav` 0.1.2 Wasm 和回环服务。双窗在 120.307 秒内各轮均观测到 1 个控制实例，每窗各成功读取 119 次，每次核对完整的 21 字节测试正文。关闭第二窗仅取消其自身的流，重开后禁用插件取消两路。退出时在同一锁下核对全部 21 类资源均为零，旧的空闲判定仅检查 7 类。另测 10,000 项共 79 页，10,001 项拒绝。

双窗长时测试沿用[官方包用例](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-plugin-host/tests/support/official_webdav.rs)。省略时长时核对一次两路读取，下面的命令会保持两路打开至少 120 秒。

```sh
IRIS_V2_GUIDES_PACKAGE="$PWD/Resources/Plugins/iris.guides.irisplugin" \
IRIS_V2_WEBDAV_PACKAGE="$PWD/Resources/Plugins/iris.webdav.irisplugin" \
IRIS_V2_WEBDAV_SOAK_SECONDS=120 \
cargo test --locked -p iris-plugin-host --test plugin_v2_official -- --ignored --test-threads=1 --nocapture
```

Windows 10 19045 另用 v0.0.52 正式安装版，在隔离配置写入损坏的 `startup-health.json`。用 `--safe-mode` 和启动时通过 Win32 合成按住左 Shift 两种方式打开本地 PNG，均见到安全模式标识、管理插件和正常重启按钮，均未创建安装记录。随后普通启动同一张图，安全模式标识消失，出现两个内置包的安装记录。三次启动的健康记录摘要保持不变。这个测试只验证启动界面与落盘结果，未读取正式包的内部执行计数。

同一 Windows 正式包的 `--check-plugin-archive` 接受 `example.amber-dial` 和 `example.deep-cinema`。通过应用授权页在隔离配置中安装琥珀唱盘，打开 360.8 秒的 4K 视频。从 00:12 暂停位置点选圆环 75% 处，显示 04:30，UI Automation 的 RangeValue 为 270.2115 秒。通过 UI Automation 将焦点移到滑块并设为 142，读回 142，界面显示 02:22。另开文件出现独立标准窗口，关闭后原唱盘仍在。歌词窗可关闭再打开，退出工作台后该子窗消失，主窗恢复原生视频层。

另在 macOS arm64 上用 `bea0b483` 运行 `scripts/run-plugin-v2-ci.py`。11 个示例和两个官方包在宿主、SDK、CLI 中均通过，悬空引用、权限、预算三个反例均被拒绝。运行时检查和忽略项清点通过。对线上目录的 5 个原始社区包分别核对摘要、身份、版本和宿主接受结果。HLS 真实解码与跳转通过。固定 `3b7bdb6d` 的调试版执行 4K 回环传输 600 秒，共读取 1,852,473,552 字节，读取超时 0 次。该用例只测传输时限，不测显示帧率。

Windows 10 19045 上手动运行与 CI 相同的 `scripts/test-window-interactions.py --workbench-suite`，使用隔离配置、同批示例包和临时编译的 Windows 主程序。恢复、生命周期、琥珀唱盘、标记、影院和多窗口六组均通过。此前 v0.0.52 打开照片后关闭最后一个窗口，普通模式和安全模式各一次均以 `0xC0000005` 退出。将虚拟桌面接口的所有权交给活跃视频窗口后，两种模式交替各 3 次，退出码全部为 0。此前[托管桌面作业](https://github.com/Alpenl/iris/actions/runs/50706692737/job/156468127848)在恢复测试失败，其结果保留。

保留数据卸载后，恢复同一身份的 Wasm 也要在首次运行时暂存写入。宿主测试先模拟安装失败，随后让初始化写入的回调崩溃，重启后手动重试再次失败。各阶段保留已确认数据、安装身份和重试入口，未遗留暂存。恢复修正版并成功启动后，修订号只增加一次。

本次未覆盖两平台正式包性能配对、物理 Shift、读屏软件、拔屏或外部服务商凭据自然过期。

## 10. 2026-12-22 Windows 复测、v0.0.56 发布包核验与工作台字幕 E2E

Windows x64（`3840×2160 @ 175% DPI / 168 DPI`，Python `3.12.10`，Rust `1.100.0`），全部测试使用隔离临时配置，未改动个人配置目录与系统剪贴板。本节严格区分**已发布 Windows `v0.0.56` 正式安装包**与**本地 `main`（`6c7aca21` / `0ccc7a5d`，待推送与 CI，尚未进入 `v0.0.56`）**的验证结果。

### 10.1 已安装 Windows 正式包 v0.0.56 核验

- 主程序：`iris.exe`（`65,385,984` 字节，SHA-256 `740b46c332a648c264053e41068b80559354ddbc59f180eabad8406e5468a62b`），`--version` 返回 `Iris 0.0.56`。
- `--check-plugin-runtime` 通过：`protocol=2`, `abi=2`, `api_version=0.1.1`, `engine=pulley64`, `os=windows`, `arch=x86_64`, `debug=false`；`iris.guides` 编译 `1599.5 ms` / 缓存命中 `0.35 ms`，`iris.webdav` 编译 `2720.8 ms` / 缓存命中 `0.77 ms`，内容摘要与 `Resources/Plugins/index.json` 一致。
- `--check-plugin-archive` 通过 2/2 官方包（`--allow-official`）与 11/11 新建示例包（API `0.1.1`，含 `amber-dial`/`amber-dial-marks`/`deep-cinema` 的 `derived_scope`）；重建前遗留的旧 `0.0.2` 归档均被正确拒绝（`incompatible_api_version`）。
- 线上社区目录门禁：`python -B scripts/release/community_plugins.py "<iris.exe>" 0.0.56` **5 / 5 全部通过**（`community.bilibili 0.2.4`、`hongguo.drama 0.3.2`、`community.youtube 0.0.8`、`community.baidupan 0.0.7`、`community.slate 0.1.4`，均 `API 0.0.3 → 0.1.1 OK`）。
- 隔离配置运行与冲突守卫：写入损坏的 13 字节 `startup-health.json`（`{"version":1,`）后以 `--safe-mode` 启动，窗口正常打开并持有 `.iris-instance.lock`，日志确认 Fail-Closed 保留原件并阻断写回，`plugins-v2` 目录保持为空，`WM_CLOSE` 退出码 `0` 且损坏原件逐字节未变；同配置并发启动普通实例返回 `1`、并发 `--safe-mode` 返回 `0`（`SafeModeConflict`，无重复窗口或写盘）。冷启动打开正常与损坏合成 PNG 均正常启停且未崩溃（退出码 `0`）；正式版不含 `IRIS_CONTROL`，未注入 `SendInput` 测交互式 `Shift+P`。

### 10.2 本地 `main` 基线与插件 V2 套件（`6c7aca21`）

- `python -B scripts/check-project.py` 通过（27 个 Python 单元测试套件：`440` 项运行 / `422` 执行 / `18` 跳过 / `0` 失败，全部静态门禁通过）；`cargo fmt --all -- --check` 通过；`cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings` 通过（0 警告）。
- `python -B scripts/build-official-plugins.py --check --output Resources/Plugins` 通过（`source_sha256=a9c5bee7abeb717e6e13c93b61ca8e4fd516b570bc93868eb73828b401fe5202`，`iris.guides 0.1.1`、`iris.webdav 0.1.2`）。
- `cargo test --locked --workspace`（前置 `MPV_LIB_DIR=target/deps/mpv` 至 `PATH`）通过：**1,775 通过 / 0 失败 / 21 忽略**（23 个非空测试目标）。
- `scripts/run-plugin-v2-ci.py`：默认入口自动选择 WSL2 后端执行 `--verify-embedded`，因 WSL2 环境访问 `crates.io` 超时（`transfer too slow: 0 bytes in 30s`）未在本地完成 Linux 容器逐字节重建（由 CI 与内嵌摘要校验守卫）。改在 Windows 原生离线环境（`CARGO_NET_OFFLINE=true`）依次运行 `scripts/build-official-plugins.py --native-host` 与 `IRIS_V2_REUSE_WORKSPACE_TESTS=1 IRIS_PHOTO_DESKTOP=1 IRIS_V2_SKIP_NATIVE_OFFICIAL_BUILD=1 IRIS_VERIFIED_OFFICIAL_PLUGINS=<Resources/Plugins 临时副本> python -B scripts/run-plugin-v2-ci.py` 全部通过：编译 Zig `0.14.1` C 契约包、Rust 契约包与 11 个 API `0.1.1` 示例包；5 组 `iris-plugin-host` Wasm 套件 **17 通过 / 0 失败**；`#[ignore]` 审计 16 项在插件套件执行通过、5 项登记为手动未跑；宿主/SDK/CLI 对 **16 / 16** 份归档（11 示例 + 2 官方 + 3 篡改反例 `dangling`/`permissions`/`budget`）判断一致。

### 10.3 工作台实窗套件、Win32 UIA 与契约三字幕/组件槽 E2E（本地 `main` `6c7aca21` → `0ccc7a5d`）

在 Windows `devtools` 调试构建上（子进程临时注入本机 `ffmpeg n8.1.3` 含 `libx264`）：

- **基线 6 项实窗套件与 Win32 UIA（`6c7aca21`，`target/debug/iris.exe` `107,186,688` 字节，SHA-256 `6e5f05d8d99bf2f6f54477a69eb0760fe65314b5000aafaba6e0825350344cf8`）**：`scripts/test-window-interactions.py --workbench-suite target/plugin-v2/examples` **6 / 6 通过**：
  - `recovery`：普通与 `--safe-mode` 锁冲突均返回 `[1, 0]`，合成崩溃循环进入 `Some(CrashLoopPrompt)` 且编译/实例化/调用均为 `0`，损坏 `startup-health.json` 保留原件。
  - `lifecycle`：安装 50 个测试 Wasm 包（共发现 `52` 个），打开无关照片编译 `0` 次，命中触发编译 `1` 次，安全模式双窗编译 `0` 次，禁用 `sample.auto02` 重启后保持不激活。
  - `amber-dial` 与 `amber-dial-marks`：拖动落点 `75.0s`、键盘步进 2 次、聚焦空格、悬停顶栏、双同心环（内环 `80.0s`、外环 `40.0s`）与 `escape`/`resize`/`exit` 取消均通过；原生 Win32 UI Automation（`UIAutomationClient`）确认 `ControlType=Slider`、非空 `Name`、`RangeValuePattern`（`!IsReadOnly`, `Minimum=0`, `Maximum>=12.5`）、切换媒体后旧控件返回 `ElementNotAvailableException` 拒绝提交，重取新控件执行 `SetFocus()` + `SetValue(12.5)` 后 `HasKeyboardFocus=true` 且 mpv 实际落点 `12.5s`（`dispatches=4`）。
  - `deep-cinema`：在播放页打开本地视频，历史后退/前进保持暂停状态，四个窗口尺寸均采到原生红色画面。
  - `windows`：双工作台（`amber-dial` + `deep-cinema`）独占活跃播放、歌词辅助窗、全屏往返、原生照片窗口不打断音视频播放及末窗退出均通过。
- **契约三字幕传输与组件槽实窗 E2E 及两处组件槽根因修复（`0ccc7a5d`，已合入本地 `main`，待推送与 CI，未进入 `v0.0.56`）**：
  - 修复两处 `workbench_view` 生产缺陷：① 以 `slot_scope: Option<String>` + `element_id()`/`scoped_node_id()` 取代 `in_slot: bool`，消除组件槽复用节点 ID（如 `controls`/`transport`）时的 GPUI 元素 ID 冲突与跨槽按钮按放极性错乱（扩展单测 `slot_render_context_is_non_reentrant`）；② 新增 `LayoutNodeCtx::slot`（`fill_parent: false`）使横向工具栏内的 `Flow` 组件槽按紧凑宽度排布（`flex_shrink_0`）而非撑满整行。
  - 新增纯 Python 确定性夹具（`scripts/tests/subtitle_fixtures.py` 与 `scripts/test_subtitle_fixtures.py` 3 项单测）与 `scripts/test-window-interactions.py --workbench-subtitle`（并接入 `--workbench-suite` 扩展为 **7 / 7**）：夹具包含零 Wasm 声明式 `media.tools` 组件槽 `test.media-tools-slot.irisplugin`（故意复用 `controls`/`transport` ID）与零网络权限 `LocalOnly` 译者 `test.local-translator.irisplugin`（手写 ABI v2 Wasm，经 `host_blob_len` 校验可读 `source_blob` 非空（长度 `> 0`）并提交实时 WebVTT）。`crates/iris-plugin-host/` 未作任何改动，生产 `HostMediated` HTTPS 固定端点校验零放松；新增探针与 `workbench-subtitle` 控制命令严格位于 `#[cfg(any(debug_assertions, feature = "devtools"))]` 且不输出外挂路径或字幕明文。
  - 实窗验证通过项：在 `"daylight"` 主窗主题下确认可信字幕弹窗固定渲染 `"graphite"` 主题；声明式组件槽紧凑排布且真实指针点击切换播放；未装译者时 `translate` 禁用；安装 `example.subtitle-translator` 后打开弹窗披露 `HostMediated` 端点（`https://translate-a.example.invalid/v1/translate`）且译者保持 Dormant（`instances: 0, calls: 0`）；未选语言回车、Esc 与点击 Cancel 均产生 `0` 次传输；切媒与退出工作台自动销毁失效弹窗；多路线默认不预选；确认提交 `LocalOnly` 路线仅唤醒 `test.local-translator`（`instances: 1, calls: 3`）并挂载独立字幕轨 `#2`（`lang: "ja"`, `title: "Local Translated"`, `total_sub_tracks: 2`，原轨完整保留，`plaintext_leaked: false`）。
  - `0ccc7a5d` 复测结果（Windows x64）：`cargo fmt --all -- --check` 通过；`python -B scripts/check-project.py` 通过（**28** 个 Python 套件，含 `test_subtitle_fixtures.py` 3/3）；`cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings` 通过（0 警告）；非 devtools `--release` 编译与 Clippy（`cargo check --locked --release -p iris` 与 `cargo clippy --locked --release -p iris -- -D warnings`）改动文件 0 报错/0 警告；`cargo test --locked --workspace` **1,776 通过 / 0 失败 / 21 忽略**（`iris` 454 项含 23/23 `workbench_view::` 与 `debug_cmd::`）；独立复测 `--workbench-subtitle` 与全量 **7 / 7** `--workbench-suite`（`recovery`、`lifecycle`、`amber-dial`、`amber-dial-marks`、`deep-cinema`、`subtitle`、`windows`）均在真实 `IrisWindow` 中通过。

### 10.4 Issue #269 范围收口与剩余未验证边界

- **关闭条件修订（依 `AGENTS.md` §1.6 同步）**：`gpui-0.3.0` 已合入 `main` 并自 `v0.0.43`（API `0.0.3`）稳定发版至 `v0.0.56`（API `0.1.0` → `0.1.1`，crates.io 均已发布，`0.1.1` 见 [run 50814710353](https://github.com/Alpenl/iris/actions/runs/50814710353)），首版工作台公开字段已在 `0.1.1` 定型。Issue #269 条件 1 收口为已发版双端软件基线（残留启动/首键微小软件差值明确接受为非阻断）；将插件自定义字体隔离、RTL 布局与 CLI watch/模拟面板拆入 [#315](https://github.com/Alpenl/iris/issues/315)，将硬件仪器级输入到屏幕延迟测量与 Intel Mac 实机桌面验收拆入 [#316](https://github.com/Alpenl/iris/issues/316)。
- **未验证边界（绝不宣称已通过）**：
  1. 全部 macOS 运行时、正式包完整恢复流程（崩溃循环弹窗 → 禁用 → 正常重启）、外接显示器、非活动空间与 Intel Mac 桌面验收（含 `0ccc7a5d` 字幕/组件槽实窗 E2E 未在 macOS 运行）；
  2. macOS 与 Windows 彻底退出后的**物理 Shift** 冷启动；
  3. macOS 真实 **VoiceOver** 与 Windows 人工 **讲述人（Narrator）** 交互听测（自动化 Win32 UIA 与进程内 `AXSlider` 不替代真实读屏）；
  4. 播放中**物理拔除外接显示器再重连**，以及实窗运行中图标包热更换 + 共享偏好/本窗覆盖组合；
  5. 真实外部远程只读 **WebDAV** 服务延迟/峰值内存/游标失效重查及外部服务商凭据自然过期；
  6. Windows 正式包手动粘贴剪贴板到第三方应用/资源管理器、正式包交互式 `Shift+P` 随机幻灯片，以及本地照片桌面套件中 `test-photo-detail.py`（175% DPI 奇数物理高度半像素偏移）与 `test-photo-mode.py`（Windows WIC 原生解码 `400×40000` 与脚本 mpv 预期不一致）的两项实窗失败详见 [TESTING.md](../TESTING.md#259-windows-v0056-与本地桌面复测2026-12-22)。

## 11. 2026-12-25 Windows 11（175% DPI）v0.0.61 发布包核验与 #350/#353/#259/#269 综合实窗验收

Windows 11 专业版 `10.0.26300` x64（主屏 `3840×2160 @ 175% DPI / 168 DPI`，副屏 `2987×1867`，Python `3.12.10`，Pillow `13.0.0`，Rust `1.100.0`，`libmpv v0.42.0-UNKNOWN` / `ffmpeg=8.0.1`，FFmpeg `n8.1.3` 含 `libx264`）。全部测试使用隔离临时目录与临时配置，未触碰个人 Iris 配置、个人运行实例与系统剪贴板。

### 11.1 已安装 Windows 正式包 v0.0.61 核验

- 主程序：`iris.exe`（`71,242,240` 字节，SHA-256 `9ed76bac0c35d5cbcdcff115c7eac560203dff88a6859ca9f3a6b29da3773b8a`），`--version` 返回 `Iris 0.0.61`。
- `--check-plugin-runtime` 通过：`protocol=2`, `abi=2`, `api_version=0.1.4`, `engine=pulley64`, `os=windows`, `arch=x86_64`, `debug=false`；`iris.guides` 编译 `1925.7 ms` / 缓存命中 `0.67 ms`，`iris.webdav` 编译 `5099.3 ms` / 缓存命中 `0.94 ms`，内容摘要与 `Resources/Plugins/index.json` 一致。
- 线上社区目录门禁：`python -B scripts/release/community_plugins.py "<installed iris.exe>" 0.0.61` **6 / 6 全部通过**（`community.bilibili 0.2.5`、`hongguo.drama 0.3.4`、`community.youtube 0.0.8`、`community.baidupan 0.0.7`、`community.slate 0.1.4`、`community.aurora-glass 0.1.0`，均 `API 0.0.3 → 0.1.4 OK`）。

### 11.2 候选基线（`aafeb4e3` + 4 项实机根因修复）与全量自动化结果

在 Windows 11 175% 分数 DPI 实窗执行期间共定位并根因修复 4 项真实缺陷（无历史兼容垫片，不涉及公开 SDK/API 版本变更，内置官方包 `iris.guides 0.1.3` 与 `iris.webdav 0.1.5` 源码及产物摘要不变）：

1. **#350 175% 分数 DPI 图片题注 `clamp` 崩溃与过期探针**（`crates/iris/src/ui/kit/text_field/document.rs`、`crates/iris/src/ui/plugin_ui/panels/documents/selection.rs`）：修复 `origin.x + full - span < origin.x` 浮点舍入引发的 Win32 `WndProc` panic（`0xc0000409`）及 `d.toolbar` 跨帧旧坐标暴露。
2. **#350/#351 独立面板回停靠/关闭后键盘焦点死锁**（`crates/iris/src/ui/{focus.rs, mod.rs, kit/text_field.rs, plugin_ui/panels.rs, plugin_ui/panels/documents.rs}`）：清理 `TextInputHub::form_window` 并在主窗检测到异窗表单焦点残留时归还焦点。
3. **#350 + #353 暂停定位后保存笔记时间戳过期**（`crates/iris-plugin-host/src/{ui.rs, hub/dispatch.rs}`、`crates/iris-app/src/{plugins/dispatch.rs, model/plugin_ops.rs}`、`examples/plugins/{shared/playback.rs, notebook/, video-discussion/}`）：关闭 [playback-integration.md](../plugin-design-review/playback-integration.md) 原待复核项，同步窗口快照并在示例包订阅 `"seeked"`。
4. **#259 Windows D3D11VA 零拷贝导致 AVIF/mpv 照片滤镜失效**（`crates/iris-core/src/player/{machine.rs, mod.rs}`）：在 `Hwdec::AutoSafe` 下对 mpv 呈现的 `Kind::Photo` 统一采用 `hwdec=auto-copy`（保留 `Hwdec::Off => "no"`），消除 `src: d3d11` 导致 `hflip`/`vflip`/`scale`/`sidedata` 被 mpv 静默禁用的根因。

验证覆盖最终源码树（最终调试构建 `iris.exe` `120,465,408` 字节，SHA-256 `08dd348bf962d6d3ccce2b26824b44b4d7c808dbb9fb3ddf75281a5a486f13de`；注：`run-plugin-v2-ci.py`、`community_plugins.py`、`--workbench-suite`、`test-study-window`、`test-panel-windows`、`test-controls`、`--inline-focus`、`test-photo-animation` 与 `#350+#353` 联合实窗运行于完成前 3 项修复的构建 `d5c2cc67...`，仅针对未受第 4 项 `Kind::Photo` 硬件解码修复影响的子系统保留结果，`bench_content`/`plugin-ui-harness`/`test-plugin-v2-playback`/`player::audio::` 与 `pipeline`/`culling`/`gallery`/`previews`/`reading` 运行于基线 `aafeb4e3` 构建 `2cb55ef8...`）：

- **离线门禁与工作区测试**：`cargo fmt --all -- --check`、`python -B scripts/check-project.py`（28 个 Python 套件 + 全部静态门禁）、`python -B scripts/build-official-plugins.py --check --output Resources/Plugins`（`source_sha256=2b37e228471aee60eb5811fbcd71c89d3c4d713ec5cb30b6bd8400e826449355`）、双模式严格 Clippy（`--features iris/devtools` 与默认特性均 0 警告）、`cargo test --locked --workspace`（**2,040 通过 / 0 失败 / 22 忽略**，28 个非空目标）、`dev.py test photo --workspace`（**177 通过 / 0 失败**）全部通过。
- **插件 V2 套件与社区目录**：Windows 原生离线运行 `IRIS_V2_REUSE_WORKSPACE_TESTS=1 IRIS_PHOTO_DESKTOP=1 IRIS_V2_SKIP_NATIVE_OFFICIAL_BUILD=1 IRIS_VERIFIED_OFFICIAL_PLUGINS=<Resources/Plugins 临时副本> python -B scripts/run-plugin-v2-ci.py` 通过（Zig `0.14.1` C/Rust 契约与 20 示例包构建、5 组 `iris-plugin-host` Wasm 套件、`#[ignore]` 审计 16 项通过 / 6 项手动、宿主/SDK/CLI 对 **41 / 41** 正反归档判断一致、JIT 冒烟通过）；候选构建执行 `community_plugins.py` **6 / 6 通过**。
- **工作台与内容实窗套件**：
  - `test-window-interactions.py --workbench-suite target/plugin-v2/examples`（启用 48 kHz `IRIS_AUDIO_PROBE_FIXTURE`）：**9 / 9 通过**（`recovery`、`lifecycle`、`components`、`amber-dial` + Win32 UIA、`amber-dial-marks` + Win32 UIA、`deep-cinema`、`subtitle` 契约三 E2E、`windows`、`playback-desk` 48 kHz 6 频带实窗对照）。
  - `test-study-window.py`（`10 keys 47.7 ms`, `wheel 26.1 ms`, `extra layouts 0`）、`test-panel-windows.py`（`native_panels` + `exercise`）、`test-controls.py`（32 组布局）、`--inline-focus`、`plugin-ui-harness.py`（132 组矩阵、`reset_appearance` MAD `16.236 → 0.051`、2 秒零重绘）、`bench_content.py`（5 阶段 0 掉帧，滚动 p50 `6.141 ms` / p95 `7.736 ms`）、`test-plugin-v2-playback.py`（原生 HLS `|avsync| p95=0.000013s`）、Windows 48 kHz `player::audio::`（4 / 4）以及 `#350 + #353` 联合暂停定位保存笔记实窗验证（`5.0s` / `12.0s` / 无权拒跳）全部通过。
- **#259 照片实窗套件（9 / 9 非剪贴板项全部通过）**：`test-photo-matrix.py`（portable 55/55 行、3/3 拒绝与恢复、135/135 帧、`max_error=2`）、`test-photo-detail.py`（175% DPI `290.06 ms`，修复 §10.4 原失败）、`test-photo-mode.py`（`400×40000` WIC 原生 `preview=82×8192`、`anchor_error_px=5.68e-14`，修复 §10.4 原失败）、`test-photo-animation.py`、`test-photo-pipeline.py`、`test-photo-culling.py`、`test-photo-gallery.py`（2048 卡 `65.4 ms` / `536.4 ms`）、`test-photo-previews.py`、`test-photo-reading.py` 均通过。

### 11.3 仍未验证边界（按跟踪单区分，不提前关闭）

| 跟踪单 | 本轮 Windows x64 已闭合证据 | 仍待其他平台 / 人工 / 物理设备验证 |
| --- | --- | --- |
| [#350](https://github.com/Alpenl/iris/issues/350) | 175% DPI 实窗学习笔记、拆窗/停靠多行面板、控件 32 组、132 组界面、`bench_content`、41 归档与 2,040 工作区测试 | macOS 复跑本轮修复与受信任 CI；双端真实读屏（VoiceOver / 讲述人）与 OS 输入法候选窗；系统文件选择/另存/退出交互；真实远程图片与平台账号联调 |
| [#353](https://github.com/Alpenl/iris/issues/353) | Windows 9/9 `--workbench-suite`、48 kHz 无头+实窗音频分析、原生 HLS 与 `#350+#353` 暂停定位保存笔记修复 | macOS 复跑本轮修复与受信任 CI；物理媒体键、实际声卡输出延迟、长时间可视化绘制与双端读屏；发版矩阵原地升级 |
| [#259](https://github.com/Alpenl/iris/issues/259) | Windows 175% DPI 全部 9 项非剪贴板实窗脚本（含 55 行 portable 图册与 AVIF `auto-copy` 修复，原 `detail`/`mode` 失败均已清零） | `test-photo-transfer.py` 托管桌面剪贴板回执；portable 省略的 `heic`/`icc`/`case_pair`；Windows 正式版手动粘贴剪贴板与交互式 `Shift+P`；macOS 端本轮修复复跑 |
| [#269](https://github.com/Alpenl/iris/issues/269) | 已安装 `v0.0.61` 正式版 + 候选构建运行时与社区目录 6/6、Win32 UIA、9/9 工作台实窗与 41/41 归档一致性 | macOS 正式包完整恢复/外接屏/空间/Intel Mac；双端物理 `Shift` 冷启动；人工 VoiceOver / 讲述人听测；物理拔插外接显示器重连；真实外部远程 WebDAV 与凭据自然过期 |
