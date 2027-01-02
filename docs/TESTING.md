# 测试与实测记录

## 重写版自动检测与证据要求

### M0 本地复验

以下命令从仓库根目录运行。按[开工与签收](TASKS.md#开工与签收)同时核对组依赖和单项前置。前置未齐时可以独立试验，签收须另有全部前置实测和[同号验收](ACCEPTANCE.md)证据。M1-1 组依赖 M0-3a 至 M0-3e，缺旧发行物时仍可验证。双窗 M1-2b 依赖 M1-1a、M1-1b、M0-2a、M0-2b，缺旧端基准时仍待验。

1. 从干净检出按[快速开始](DEVELOPMENT.md#当前检出的快速开始)运行，保存提交、平台与依赖版本。`scripts/test_next_workspace.py` 以错误的目标依赖、过期锁、错误来源、遗失图标及发布控制开关做反例。`apps/desktop/tests/startup.rs` 检查文件路径、旧环境、锁与目录回收。`iris-app` 验证 A→B→A 及关闭后晚到的结果。缺少任一必需用例都不能作为成功记录。
2. [封存复核](DEVELOPMENT.md#旧端封存)只产出静态对照。归档校验通过与原安装可复现分列。
3. 在有 `sandbox-exec` 的 macOS、支持隔离的 Linux 或 Windows 桌面直接运行 `python3 -B scripts/test_component_probe.py -v`。M0-6e 先编译合成像素转换子进程，核实相邻读写和网络隔离后才交付载荷。Windows 使用独占临时 AppContainer 和单进程 Job，核对实际令牌、零能力和无回环豁免。用受限与普通进程分别连接同一组本机端点，分列连接结果、数据是否到达及对照可达性。单独一次超时不能证明隔离。握手后、发送分块前、等待中和接收结果前分别撤权，验证子进程和临时身份被回收，撤权后不再投递输入或显示返回内容。另查中断、超时和超限。直接运行缺环境时失败，普通单测只计实际运行项。这个试验不证明 Office 解析、正式组件宿主或 PPTX 首发资格。

[M3-2f](ACCEPTANCE.md#m3-2f) 的合成 PPTX 演练只接收无宏的固定文本和色块。下列步骤使用本次 Cargo 输出中锁定的库。核对页序、撤权、中断、超时回收、拒绝不支持的变换和保留上次 PDF。macOS 另经独立 PDFKit 进程核对页内文字与像素。普通程序没有通用 PPTX 入口。

```sh
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
cargo test --locked --offline -p iris-plugin-host --lib --message-format=json-render-diagnostics -- runner::tests::changing_the_bytes_after_review_does_not_execute_a_same_version_archive | python3 -B tests/probes/component/slides.py -v
```

4. 在有 libmpv 的机器运行 `python3 -B scripts/dev.py test playback --workspace`。下列 13 个目标共选 94 项，无需可见桌面。去掉 `--workspace` 可按目标调用 Cargo，仍逐项核对通过的测试名。
   - `iris-core --lib`（5 项）与 `iris-app --test playback_headless`（9 项）核对代次、重复打开、跨窗和关窗后的迟到结果、连续输入及静图切回视频。临时加速覆盖暂停、恢复请求被拒、主动改速和换片。
   - `iris-app --test chapters`（1 项）验证重开同一文件后，旧章节与区间循环命令失效。
   - `iris-app --test queue`（8 项）覆盖目录与显式输入隔离、乱序和重复项。 `iris-mpv --test software`（3 项）核对真实像素、隐藏取消与重建时的回调释放。
   - `iris-media --lib` 用[双音轨 MKV](../tests/probes/media/timeline.mkv)等样本验证非零起点、变帧率、跨断段逐帧、连续相对定位、切轨后立即定位、倍速、章节、原生 A-B 循环和片尾重播。核对静音、增益、同步偏移和切轨后的解码结果，另测轨道重排与切换失败。另测纯音频时钟、封面与视频帧的区分、超时回执和静图取消。检查播放诊断中的丢帧计数。音频设备收到有效样本且有视频时才能显示音画偏差。切轨、定位、结束或收到无效值时不得沿用上次偏差。用实际音频输出和拍摄材料另测物理音画差。
   - `iris-media --test playback`（4 项）用合成 Y4M 核对红蓝像素、时钟、暂停、定位、音量、显隐恢复和线程退出。损坏文件及引用其他文件的播放列表应被拒绝。`iris-media --test video_geometry`（1 项）在暂停时旋转、镜像和改变宽高比，核对像素更新而时钟不动。
   - `iris-media --test video_decoding`（2 项）在同一暂停会话中请求自动和软件解码、切换去隔行并用已知明暗帧复查定位。实际硬件解码和去隔行画质仍须分别核实。
   - `iris-media --test video_color`（1 项）核对解码流声明的颜色标签和未标记视频。媒体库测试另查相同大小的两条轨道切换、停止后旧颜色信息失效。
   - `iris-media --test animated_image`（8 项）核对 GIF、APNG 和动态 WebP 的计时、图层合成、暂停、换片、损坏与资源上限。
   - `iris-media --test still_images`（8 项）核对同路径 PNG 替换后的透明度、WebP 镜像、JPEG 旋转、损坏后重新打开和解码前的大小限制。
   - `iris --test startup`（12 项）核对旧环境和路径隔离、混投顺序与字幕归属、输出隐私及插件包不会被安装或当作媒体播放。
5. 可见桌面按下列路径复验。准备[平台开发库与 SDK](DEVELOPMENT.md#当前检出的快速开始)。`--probe-video` 只用于开发构建。不要在编译和执行之间用普通构建覆盖二进制。

**macOS 窗口与渲染**

macOS 14.4 及以上的可见桌面准备带 libx264 和 AAC 编码器的 FFmpeg。先验证解码器、渲染调用和有界回收，再确认合成后的窗口。

```sh
IRIS_TEST_REQUIRE_SURFACE=1 cargo test --locked -p iris-media -p iris-mpv -- --nocapture
cargo build --locked -p iris --features devtools
bin="${CARGO_TARGET_DIR:-target}/debug/iris"
python3 -B scripts/probe_video.py --bin "$bin" --require-surface
python3 -B scripts/probe_video.py --bin "$bin" --require-software
python3 -B scripts/probe_video.py --bin "$bin" --simulate-surface-loss
python3 -B scripts/probe_video.py --bin "$bin" --simulate-release-error
```

- 显式硬件测试需要 VideoToolbox 和原生表面。比较 720p30 软件与原生调用，再看 8 秒 4K30 的首个调用、后续峰值、分位数、实际解码器、表面复用和引擎掉帧计数。指标在媒体线程采集，显示刷新、端到端延迟、色彩和跨屏另验。常规测试允许硬件不可用时回退，不能拿来证明已使用硬解。
- [窗口驱动](../scripts/probe_video.py)只生成 10 秒 H.264 与双静音 AAC。ScreenCaptureKit 仅选本进程指定可见窗口，读取中心和上下各一块 8×8 的平均颜色，不保存图像。确认从红到蓝再到红，绿色在上、黄色在下，缩放后时间弹层能覆盖原生层。两次打开都核对后端。失效用例移除显示端等下一次交付失败，再手动重开验证软件输出。回收用例注入一次旧任务失败，验证后续可重试。关窗延迟 325 毫秒。回收用例延迟至少两秒，须在六秒内观察到视频已关闭、末帧已清空和原生等待提示，才允许探针报告回收成功。整个窗口被遮挡时也要按时报告超时并退出，不算通过。
- 两种故障注入都要检查旧画面已清空。播放列表中仍有该文件，此时焦点应回到标题栏“设置”，系统树中也应有对应按钮。
- 从系统树触发一次暂停。按原生控件的实际位置向本窗口派发 GPUI 鼠标事件，从音量条低位拖到约 75%，检查实际音量。重新在低位按下，移走焦点再返回后拖到高位，音量须保持在低位。用原生滑块设回 37%，定位到 3 秒，从时间轴拖到音量条再松开，应保持暂停、时间和音量不变。定位到 1.5 秒，回读绝对数值和上下限。合成事件不覆盖物理鼠标与触控板。
- 按两次 `]` 应为 1.20×，按 `Backspace` 恢复 1×。从系统树打开倍速设置，核对步长从 0.10× 经 0.25×、0.01×、0.05× 回到 0.10×。确认“长按 → 加速”默认开启且为 2×，关闭再开启，经 2.5× 调到 3×。关闭弹层后连续按 `A`、`]`、`]`、`↓`、`↑`、`→`，确认仍暂停、第二音轨、1.20×、音量 37% 和前进 5 秒。入队或后端拒绝均失败。
- 打开跳转弹层，确认系统树排除背景控件、具名输入框出现，GPUI 已查询布局后的光标位置。通过受测窗口 `NSTextInputClient` 标记「时间」，检查 UTF-16 选区和候选矩形，提交中文后替换为 `00:06`。每步从系统树回读文字，回车定位后检查输入框移除。
- 恢复 1×，用 `Tab`、空格继续一次并保持第二音轨。按住 `→`，确认至少 300 毫秒后进入 3×，松开恢复 1×，不额外前进 5 秒。重开跳转弹层，前次取消按钮的系统引用应被拒绝，本次 `Escape` 恢复焦点。核对片尾进度满值、单次重播和重新打开后的音量 37%、第一音轨与 1×。超时、错误诊断、事件缺失或重复、残留资料目录均失败。真实中文输入法选择、读屏操作、扬声器、跨屏及物理设备丢失仍需另测。

**Windows 和 Linux 实窗**

以 `cargo build --locked -p iris --features devtools` 构建。在 Windows 前台会话把受测 DLL 目录加入进程 `PATH`，运行 `python -B scripts/probe_native_window.py --bin target/debug/iris.exe --session windows`。另在 Linux 的 X11 和 Wayland 会话分别执行下列命令。更改过 `CARGO_TARGET_DIR` 时使用实际程序路径。

```sh
python3 -B scripts/probe_native_window.py --bin target/debug/iris --session linux-x11
python3 -B scripts/probe_native_window.py --bin target/debug/iris --session linux-wayland
```

[跨平台驱动](../scripts/probe_native_window.py)用本地 Y4M 和可见 GPUI 窗口核对实际图形后端、提交给窗口的红蓝帧、键盘、焦点与清理。CI 的 `--weston` 只用于独立的嵌套 Wayland 会话。Xvfb 日志随对应会话输出。Linux 自定义 `MPV_LIB_DIR` 时使用单一绝对目录，驱动仅给播放器及其 `ldd` 检查设置该库路径。核对实际解析的文件和该目录的 `libmpv.so` 是同一文件，拒绝缺库、误用系统库和拼接搜索路径。缓冲区、虚拟显示、系统合成结果、硬件和真实辅助设备分列。

驱动在跳转输入框聚焦后等待 GPUI 主动查询布局后的光标矩形。空选区返回的矩形须与绘制的光标原点一致，且高度为正。去掉坐标更新通知时，X11 和 Wayland 的无输入法会话须分别检出缺失查询。仅确认焦点、在探针中主动请求矩形、缺失或重复查询结果事件均不能放行。这个检查只能证明至少一次有效的位置请求到达输入框。

**M0-3d Windows 系统控件树**

在 Windows 前台桌面把受测 libmpv 的 DLL 目录加入当前进程的 `PATH`，在仓库根运行下列命令。第一条使用系统自带的 Windows PowerShell 和 UI Automation（UIA），按普通命令行打开视频，可测不带 `devtools` 的构建。第二条只在离线样本上检查结果判定和异常回收。

```powershell
python -B scripts/probe_windows_uia.py --bin target/debug/iris.exe
python -B scripts/check-project.py --python-unit-suite scripts/test_windows_uia.py
```

启动回归需要分别覆盖从前台打开和进程初始不在前台两种情况。窗口先显示，再在无障碍适配器安装后向系统请求一次前台。Windows 可以拒绝请求。核对首次 UIA 聚焦直接到达按钮，不借助最小化、重开、重发动作或全局按键。不能用主窗口获得焦点代替控件焦点。自动探针不代表 Narrator 或 NVDA 的实际朗读结果。

1. 驱动在临时目录生成十秒红蓝 Y4M，只查询自启子进程的主窗口及其后代。用 UIA 聚焦并触发「暂停」，核对按钮变为「播放」。把音量设为 37%、进度设为 1.5 秒，回读两条滑块的名称、角色、数值和上下限。
2. 触发「跳转到指定时间」，确认弹层排除了背景按钮和滑块，焦点自动进入「跳转时间」编辑框。用 `ValuePattern` 先写入「时间」再替换为 `00:08`。每次都要用 `ValuePattern` 和 `TextPattern` 分别读回相同文字，确认选区折叠在末尾。触发「跳转」后进度应为 8 秒，仍处于暂停状态，焦点归还时间按钮。
3. 重开弹层，用前一次保留的「取消」引用触发操作，必须收到节点失效错误。当前「取消」仍可用，关闭后焦点归还。触发「播放」后按钮应变为「暂停」，时钟应前进到 8.2 秒之后。关窗后确认按钮和窗口节点失效、临时资料回收。窗口或进程身份不符、观察记录缺失或重复、超时均失败。

探针不截屏。系统树的状态变化与内部动作计数、合成画面、真实键盘和输入法候选分开核对。Windows 还须分别用 Narrator 和 NVDA 实际操作并听辨。

**M0-3d 输入法与读屏**

M0-3d 另用普通版和系统输入法核对实际候选窗口。以 X11 与 Fcitx 5 为例，在暂停画面打开跳转框，输入 `zhongwen`，观察候选靠近光标并选出「中文」。在末尾、开头及改变窗口大小后分别输入 `ni`，核对候选跟随。最后一次让候选保持展开，再调整窗口，确认位置跟随且组合仍可取消。每次按 Escape 仅取消当前组合。确认已提交文字和编辑焦点仍在，切回直接输入，全选并输入 `8`，按一次回车只跳转一次。保存输入框相对窗口的位置、窗口原点和候选坐标，区分屏幕与窗口坐标。只有文本上屏却在播放器边缘弹出候选算失败。

分别用读屏的当前对象点击命令激活播放和暂停。核对命名按钮的单次动作、时钟、当前状态、弹层名称、输入框角色和关闭后节点消失。记录实际读屏版本、应用所在显示会话、读屏所在显示会话和按键路径。区分直接操作系统树、读屏命令、语音服务和真实听辨。嵌套合成器或内存音频输出只覆盖对应链路。

桌面 WebDAV 测试默认只给该次播放传入 mpv 的计时空输出，不依赖物理设备。系统输出复验在同一条用例设置 `IRIS_TEST_SYSTEM_AUDIO=1`，失败不自动切换。普通构建不读取这个测试变量，也没有音频失败时静默继续的逻辑。

Linux 桌面测试需要有时钟的音频输出。没有声卡的 CI 作业启动独立的 PulseAudio 进程，复核默认输出为 `iris_ci` 后再跑测试。WebDAV 合成的静音 WAV 必须真实解码、推进时钟并在撤权后停止交付。这项测试不证明扬声器出声或设备切换。

Linux 另测普通版。使用同一段十秒红蓝 Y4M，分开运行 X11 和 Wayland，在独立的辅助技术总线按进程确认窗口。通过 AT-SPI 点击暂停一次，按 Tab 聚焦播放按钮，按 Ctrl+G 输入 `8`。核对弹层中无背景播放按钮和滑块，确认 `Text` 接口、文字、光标与全选范围，用 `SetCaretOffset` 移动光标。回车后应显示蓝帧并归还焦点。向 `Value.CurrentValue` 写入音量 37 和进度 1.5，读回数值和上下限，确认显示红帧。通过辅助技术继续，关闭后核对节点和临时目录移除。仅返回调用成功、仍保留旧数值或找得到输入框却无法读取文字均失败。此项与 Orca 实际操作分列。

扩展回归运行 `python -B scripts/probe_windows_uia.py --bin target/debug/iris.exe --m2`。使用空闲桌面和可用音频输出，在同一窗口测试合成视频和静音 MKA。首次 UIA 操作只聚焦自启进程的播放按钮。此后键盘消息只发给该进程当前的前台主窗，焦点离开时立即失败。检查增益前后的音量上限与实际焦点、换片后失效的按钮与滑块、章节和区间起点。用 Tab 从命令面板依次到达图库侧栏和设置。章节切换从“更多”进入。另用双窗探针检查反向经过设置和图库侧栏。静音数据不证明物理声道或输出质量。

**静图窗口**

在有可见桌面的 macOS 14.4 及以上环境构建 `devtools` 后运行 `python3 -B scripts/probe_photo_window.py --bin target/debug/iris`。独立驱动生成两张同尺寸反色条纹图。多图打开时核对默认胶片条的系统列表和扣除其高度后的适窗比例，按 `F6`、`Escape` 后确认收起。核对 11 次状态的 33 个合成采样点，包括拖动、缩放、保持视图、换片、旧按钮失效和适窗。只读取本进程的窗口。离线反例见 `scripts/test_video_probe.py`，覆盖漏帧、重复、次序、越界像素和资料目录残留。

**双窗独立播放**

使用上文的 `devtools` 构建，在与宿主匹配的可见会话运行。Windows 和 Linux 在上面的 `probe_native_window.py` 命令末尾追加 `--two-windows`，X11 和 Wayland 分开执行。macOS 使用下列命令，单窗合成仍用 `probe_video.py`。双窗样本是驱动本地写入的 10 秒无声 Y4M，无需 FFmpeg。

```sh
python3 -B scripts/probe_native_window.py --bin "${CARGO_TARGET_DIR:-target}/debug/iris" --session macos --two-windows
```

1. 第一窗播放时先按 `Tab` 聚焦播放按钮，再用快捷键新建空窗。核对原窗保留按钮焦点，新窗有独立焦点。给第二窗加载同一文件，确认两条播放时钟均前进，有两个媒体事件线程。只暂停第二窗，第一窗仍前进。
2. 恢复第二窗后暂缓第一窗回收。关闭第一窗，确认第二窗在等待期间和回收后均继续播放。此时只余一个媒体事件线程。向旧窗发送空格须失败，第二窗切换次数不变。
3. 在第二窗用 `Shift+Tab` 到右栏开关，空格打开右栏并聚焦列表，按 `Escape` 收起并确认焦点回到开关。再用快捷键新建空窗，播放不受影响。从空窗退出应用，两窗均关闭并完成清理。后端或会话不符、事件乱序、缺失、重复、超时或临时资料残留均失败。

macOS 可用 `cargo build --locked --offline -p iris --features iris/leak-check` 构建排查版本，然后执行 `python3 -B scripts/probe_native_window.py --bin "$PWD/target/debug/iris" --session macos --two-windows --check-faults`。先核实两窗各自加载、单窗暂停、关窗后另一窗仍在播放、退出释放。再按种子 2530 复现保留引用、缺失控件名称和旧面板的迟到点击。单独另跑无故障注入的普通构建。

在 macOS 的可见桌面，先用 `cargo build --locked --offline -p iris --features iris/devtools` 构建，再执行 `python3 -B scripts/probe_settings.py --bin "$PWD/target/debug/iris"`。核对选择第二个字体结果、滚动与输入焦点、区域往返和空格切换一次。探针仅取自身窗口图像，导航不修改偏好修订。

`python3 -B scripts/check-project.py --python-unit-suite scripts/test_video_probe.py` 离线复验两个驱动的判定和失败样例，不开实窗。双窗检查不采样合成颜色，也不能证明硬解、第二进程转发、互斥播放、参考会话、系统媒体键归属或续播写入正确，双窗联验见 [M1-2b](ACCEPTANCE.md#m1-2b)。

**候选控件补测**

准备桌面开发依赖后，运行 `cargo test --locked -p iris --bin iris ui::` 复验键位、拖动状态和反馈文件写入，`cargo test --locked -p iris-app --lib` 核对应用状态与文字预览。另用普通构建按[当前键位](UI-CONTROLS.md#当前候选的桌面操作)操作并记录实际结果。

- [定位与时间轴](ACCEPTANCE.md#m1-1b)使用带已知帧时间的样本。暂停后悬停、反向拖动，核对画面和系统进度未变。命中区内松手只定位一次，移出后松手、按 `Escape`、失焦或换片后松手均不定位。用键盘和系统滑块抵达同一目标。窄窗、全屏和精细时间轴按 [M2-2a](ACCEPTANCE.md#m2-2a) 补验。
- [倍速与区间](ACCEPTANCE.md#m1-1c)先测 0.25×、4× 和越界输入。改为 1.5× 并开启两项临时加速，短按 `→` 只前进 5 秒，长按 `→` 或按住 `D` 后松手应恢复 1.5×。再分别失焦、打开弹层、换片和主动改速，核对临时加速未残留，松手不覆盖新速度。定位至不同章节后设 A、B，清除后回到原结束策略。用有声双轨样本实测保调、选轨、静音、增益上限和同步偏移。[输出切换与设备移除](ACCEPTANCE.md#m1-1d)需另用实机，不能用静音样本或空输出代替。
- [M2-2i](ACCEPTANCE.md#m2-2i) 除组前置外还需 M2-2a、M2-2h，核对键盘与读屏进入反馈、返回和焦点。[M4-2b](ACCEPTANCE.md#m4-2b) 另需 M2-2i。断网且无账号时，用合成草稿核对预览、取消、返回修改、超限与疑似敏感内容拒绝。导出至空目录，逐字节比对预览的 UTF-8 文本，再导出另一份至原目录须保留首份。附件和重启另按[导出复验](#windows-实窗与导出)检查，联网后不补送仍需独立取证。文字与附件服务分别按 M4-2e 和 M4-2f 独立启用。

**资料、宿主和作者工具**

在仓库根目录运行，输出须列出实际测试数量。未安装的生产组件、系统凭据和签名不能用替身签收。

```sh
cargo test --locked -p iris-script -p iris-data -p iris-plugin-host -p iris-cli
cargo test --locked -p iris-app --lib
cargo test --locked -p iris --bin iris
```

- 用独立的临时资料验证重复打开、配置修订、损坏只读保护、旧资料按需导入和无覆盖导出。读取权限、派发目标和返回时的会话身份各自验证，撤销后拒绝迟到操作。
- `iris-script`、`iris-plugin-host` 与 `iris-cli` 离线覆盖纯 Rust 沙箱脚本（燃料/堆/调用深度/超时/取消/禁用全局/`__proto__`）、`PackageEntry::Script` 与 Ed25519 `LocalTrust`、双窗 `MediaStateStore`、`check`/`lint`/`build`/`pack` 零执行（`runtime_executed=false`）及 `dev`/`test` 真实沙箱执行与热重载（`runtime_executed=true`）。用隔离样本核对目录、安装选择、静态预设、权限和任务退场。另验未授权的页面、缺失的受信组件和受限资料模式。只通过工具生成或检查模板，不能证明实际桌面已经运行插件。

**M0-6a 插件 UI**

可见 macOS 桌面、Deno（需有 `transpile`）和开发特性用于下列固定实验。普通二进制没有这个入口。

```sh
cargo build --locked -p iris --features devtools --example plugin_ui_probe
python3 -B scripts/probe_plugin_ui.py --bin "${CARGO_TARGET_DIR:-target}/debug/examples/plugin_ui_probe"
python3 -B scripts/check-project.py --python-unit-suite scripts/test_plugin_ui_probe.py
cargo test --locked -p iris-plugin-host --test session delayed_bookmark_never_uses_a_replacement_button_or_grant -- --exact
```

[固定配置](../tests/probes/plugin_ui/plugin.json)重排三个槽位，不启动脚本引擎。扫描[单文件头](../tests/probes/plugin_ui/command.js)和拒权不执行脚本。[轻量 JSX](../tests/probes/plugin_ui/panel.jsx)离线编译后必须与配置生成相同控件，去掉名称即失败。第二个窗口用 Tab 聚焦后按空格，再以系统辅助功能按下按钮。每次有效操作都须独立触发一次 JS，含重新挂载后的新按钮。原窗口收到命令后复核授权和视图身份。配置与脚本均调用应用的时间标记操作，核对内存中的标记名称、次数和合成时钟的 7.25 秒位置。前两窗各核对系统按钮、权限拒绝、恢复布局、焦点及关闭。保留第一次实际执行过的系统按钮引用，同号重挂后再用它触发一次。要求系统拒绝旧动作，重新查找的按钮仍能执行且只执行一次。

驱动另开四个独立窗口，每次在 JS 已执行后暂扣实际命令，等指定状态变化后再交付。

| 交付时的状态 | 预期结果 |
| --- | --- |
| 仅撤权 | 旧命令被拒绝（`reply denied`）。重新授权后可执行新动作。 |
| 同一视图撤权再授权 | 旧命令过期（`reply expired`）。保留焦点和原 AX 按钮引用，使用该引用发起的新动作仍可执行。 |
| 撤权、卸载视图并同号重挂授权 | 旧命令过期（`reply expired`）。新视图的按钮仍可执行。 |
| 仅卸载视图，保留原授权 | 焦点回到默认布局的关闭按钮。须在重新挂载前确认旧命令过期，随后验证新按钮。 |

四次都要求旧回复没有写入，新动作仅写入一次，随后窗口关闭。宿主会话另测关闭时取消未完成的调用，同一注册与视图重新打开也须拒绝旧回调。激活事件失败、重复、缺失或顺序错误均停止。只在试验进程执行固定样本。Deno、标准输入输出和样本布局均不定义产品运行时或插件协议。

**M0-6c WebDAV 来源与 PDF 查看器**

在仓库根运行 `python3 -B scripts/test_webdav_probe.py`。需有冻结提交 `a0453e73` 的 Git 对象、rustc 和本机 `pdftoppm`。直接运行缺环境即失败。常规测试发现模式下，浅检出缺少冻结对象或缺少渲染器时分项报告跳过。

- [协议夹具](../scripts/test_webdav_probe.py)通过一对本地套接字交换 HTTP 报文。对 `PROPFIND` 的 207 响应解析出六个目录项，原样编译旧版分类和过滤片段，复现 PDF 被滤掉的情况。测试来源则保留未知格式。按文件头登记查看器后，带后缀和无后缀的合成 PDF 均须打开。渲染器只从标准输入接收获准字节，核对两页相反的红绿像素顺序。移除查看器后仍可返回目录。
- 范围读取绑定来源、所选路径和强 ETag。用 `Range` 与 `If-Match` 请求，校验 206 响应的区间、总长、修订和实际字节数。相邻文件、越界路径、重定向、同长度替换、超限或截断响应都不得交付。读取中撤权或移除查看器时丢弃迟到结果，其他独立授权仍应可用。
- 这项对照覆盖离线协议和本机页面渲染。真实网盘、旧插件整包和重写宿主均未在此夹具中运行。

**M0-6h 轨道与时间轴**

在仓库根运行下列命令。重建样片需带 libx264 和 FLAC 编码器的 FFmpeg，解码检查需 `ffmpeg` 和 `ffprobe`。导出测试使用支持硬链接的临时目录。

```sh
python3 -B tests/probes/media/generate.py
python3 -B scripts/test_timeline_probe.py -v
```

- **输入与导出。** 在临时目录重建样片及交换轨序的副本，不覆盖[仓内样片](../tests/probes/media/timeline.mkv)。每份输入只读取一次，记录摘要，按相同字节检查变帧率画面、两条同名 FLAC 音轨和内嵌字幕。扣除 1.5 秒容器起点后，用每帧 50 毫秒的合成脉冲识别音轨和时间区间。交换轨序后仍按脉冲区分来源。导出的五段 SRT 应与内嵌字幕和独立时间表一致，保留 2 至 3 秒的空档。
- **失败对照。** 直接运行测试缺少解码工具即失败，常规发现模式下相应用例报告跳过。替换路径中的文件不能混入本次解码，重新打开时须检出已更改的字幕。重复音轨、错误时基、音频帧长不符、字幕偏移 50 毫秒均须检出。模拟每次只写少量字节时，最终文件必须完整。写入停滞不得留下半份结果，其他写入者抢先创建的同名文件不得被覆盖。
- **实播。** 上文第 4 步的 Rust 测试直接读取固定样片。定位到 2.35 秒应观测到 3 秒的画面。从 5.4 秒换轨后立即回到 1.4 秒，必须同时看见目标轨、实际位置和对应亮度。前八次不改倍速，后八次交替 1.5 倍和原速。再从片尾八处位置切轨，包含 5.95 秒的最后一帧。回到目标帧前也核对每条已交付的位置，不能前移、误报结束或跳到容器时长。只等命令回复会误落到 3 秒。即使容器报告 7.5 秒，收到结束事件后也应显示已结束并能重播。
- **播放中切轨。** 先前进到 4.3 秒，再切回并退到 1.4 秒。每步都要收到定位和随后重启的事件，清空旧脉冲后按时间区间比对真实采样值。自然播放经过目标时间不能算成功。另在 1.25 倍速暂停换轨，恢复并播过中间断段。缺少音频时钟的反例分两批投递，恢复后持续缺失应报告切轨失败，不能凭已有视频帧判定恢复成功。以 `null` 输出，不占用系统扬声器。通过 `lavfi astats` 异步读取完整滤镜元数据再提取峰值，防止初始化前查询子字段导致旧版 libmpv 崩溃。

**断点与字幕。** 脉冲识别只适用于合成样本。备齐桌面媒体库和离线依赖，用测试目标复验合成 WAV。首段确认后中断，重新打开同一隔离资料时须重新授权，从第二段的原时间戳继续。

```sh
cargo test --locked --offline -p iris-plugin-host --lib highlights::study::
cargo test --locked --offline -p iris --bin iris -- ui::study::transcription:: profile::journal::
```

逐字节核对 SRT 的两段区间为 250–300 和 1500–1550 毫秒，并核对普通构建中已转正的音轨绑定代次（`TrackGeneration`）、`Controller::confirm_progress` 对旧音轨/重排修订/过期代次/回退进度的 `ErrorCode::StaleHandle` 零修改拒收，以及 `study_tick` 中定位与倍速保活、切轨与重排即时取消。撤权、旧会话、队列已满和同名文件被抢占时不覆盖目标。测试只恢复已确认的进度，未发布的字幕须重新选择目标；默认未显式选定已核验本地模型时不启动转写且绝不自动切云。真实语音识别模型、在线云翻译授权及写入结果未知时的端到端处理按[验收行](ACCEPTANCE.md#m0-6h)另验。

分隔线前规定重写版的检查方法。分隔线后的[主线测试与历史记录](#主线测试与历史记录)保留 [a0453e73](https://github.com/Alpenl/iris/tree/a0453e73) 收录的实测、命令和限制。历史结果只对记录中的版本和环境有效。下列检查是工程目标，实际可运行的命令见[开发手册](DEVELOPMENT.md)。

从[产品功能组](FEATURES.md)定位受影响的用户操作，跨模块场景从[架构验收](ARCHITECTURE-ACCEPTANCE.md)进入。例如 `M0-1a` 的实施范围、依赖关系查任务书，独立预期、结果和复现证据查验收表。此处不复制签收状态。

变更治理使用[五组离线检查与证据历史审计](GOVERNANCE.md#本地检查)（含 `test_iris_evidence.py` 与 `python3 -B scripts/dev.py evidence audit`）。在内存或临时目录试验整行豁免、双表删复验、调小环境、冒用回执、自批、候选替换和公开文案漂移。后继提交的有效性、站点缓存和用户已写入时的恢复按[演练要求](RECOVERY.md#演练退出)另做。全跳过不得算成功，有跳过须逐项说明。

| 查阅入口 | 最关心的问题 |
| --- | --- |
| [M0 任务](TASKS.md#m0) · [验收](ACCEPTANCE.md#m0) | 旧版对照能否复跑，检查能否发现故意引入的错误？ |
| [M1 任务](TASKS.md#m1) · [验收](ACCEPTANCE.md#m1) | 断网且关闭全部插件时，原生画面、声音、图片与双窗是否独立工作？ |
| [M2 任务](TASKS.md#m2) · [验收](ACCEPTANCE.md#m2) | 资料与原件是否安全，交互和无障碍在实际桌面上是否可用？ |
| [M3 任务](TASKS.md#m3) · [验收](ACCEPTANCE.md#m3) | 外部作者能否独立交付，已发包能否原样运行，停用后资源能否回收？ |
| [M4 任务](TASKS.md#m4) · [验收](ACCEPTANCE.md#m4) | 账号、同步、诊断和反馈实际发送了什么，断网与撤销后还留下什么？ |
| [M5 任务](TASKS.md#m5) · [验收](ACCEPTANCE.md#m5) | 经验证的候选文件能否实装、升级和回退？ |

### 窗口与资料复验

保留同一源码的普通构建和启用 `devtools` 的开发构建。用不同输出目录或先复制普通程序。以下变量都是对应程序的绝对路径。Windows 保留运行库和 SDK 的路径设置。

```sh
python3 -B scripts/dev.py test playback --session macos --bin "$dev"
python3 -B scripts/dev.py test playback --session windows --bin "$dev"
python3 -B scripts/dev.py test playback --session linux-x11 --bin "$dev"
python3 -B scripts/dev.py test playback --session linux-wayland --weston --bin "$dev"
python3 -B scripts/probe_profile_restart.py --bin "$dev" --ordinary-bin "$ordinary" --portable-copy
python3 -B scripts/probe_profile_maintenance.py --ordinary-bin "$ordinary"
python3 -B scripts/probe_forward_uia.py --ordinary-bin "$ordinary"
python3 -B scripts/probe_workspace_uia.py --ordinary-bin "$ordinary"
python3 -B tests/probes/media_pressure/run.py --ordinary-bin "$ordinary"
python3 -B scripts/probe_photo_marks_uia.py --ordinary-bin "$ordinary"
python3 -B scripts/probe_photo_marks_uia.py --ordinary-bin "$ordinary" --defaults
python3 -B scripts/probe_photo_marks_uia.py --ordinary-bin "$ordinary" --defaults --legacy
python3 -B scripts/probe_windows_uia.py --bin "$dev" --local-accessibility
python3 -B scripts/probe_linux_atspi.py --bin "$ordinary" --session linux-x11
python3 -B scripts/probe_linux_atspi.py --bin "$ordinary" --session linux-wayland
python3 -B tests/probes/mpris/run.py --bin "$ordinary" --session linux-x11
python3 -B tests/probes/mpris/run.py --bin "$ordinary" --session linux-wayland
python3 -B tests/probes/capture/run.py --bin "$dev" --session macos --output iosurface
python3 -B tests/probes/capture/run.py --bin "$dev" --session macos --output software
python3 -B tests/probes/capture/run.py --bin "$dev" --session windows
cargo test --locked --offline -p iris-updater --lib recovery::
cargo test --locked --offline -p iris --bin iris startup::update::
cargo test --locked -p iris --features devtools --bin iris --example ui_gallery
```

- 每个宿主仅运行对应会话。macOS 核对硬件与软件路径、故障注入、照片及双窗。Windows 核对媒体键盘导航、命令与插件面板、隐私隔离、自动续播、图集失效控件和跨窗反馈。Linux 在两次独立的 Xvfb 与 D-Bus 会话中分别直连 X11 和启动 Weston。在真实 Wayland 会话中去掉 `--weston`。分别记录退出、后端、输入及焦点，自动化不能替代真人读屏。
- Windows 普通构建在可见交互桌面运行 `probe_forward_uia.py`。用临时资料与三段合成片检查第二进程转发一次、原窗与新窗的播放进度、隐私窗独立及退出后的资料锁释放。检查无文件和验证命令不能转发。仅核对界面与时钟，不证明实际合成输出、物理媒体键或系统文件关联。
- [视频与大图组合试跑](../tests/probes/media_pressure/run.py)只在空闲、无遮挡的 Windows 交互桌面运行。普通程序在独立临时资料中播放 90 秒红蓝交替无声片，三次转发打开 4096×3072 图片。每轮连续缩放 16 次，核对原窗时钟、比例读数和 100%、200% 时同一取样点的实际颜色。关闭图片窗后，系统仍可能短暂合成已关闭图片的红色或蓝色中心条带。先在原窗横向 35%、50%、65% 三点确认同为红色或同为蓝色，才开始连续复查颜色切换、进度和进程资源。其间出现混色立即失败。`sample_ms[17] - sample_ms[16]` 保留最后一次缩放读回至原窗三点确认及状态采样的完整耗时。最后验证资料锁释放。只读取已核实前台目标窗口内未被遮挡的合成色点，期间不要切换窗口。
- JSON 中 `zoom_ack_ms` 记录发出动作到 UIA 报告比例的时间。`observed_peak` 是各轮缩放采样最大值，`idle` 是至少 1.6 秒恢复观察后的线程、句柄、工作集和私有内存。`rising_after_idle` 指连续三轮递增的项目，需按[性能判定](PERFORMANCE.md)复测。此命令无法证明声音、丢帧、内部积压、任务取消、调度优先级和纹理释放。离线反例用 `python3 -B tests/probes/media_pressure/test_run.py`。
- Windows 普通构建在空闲可见桌面运行 `probe_workspace_uia.py`。用临时普通资料和两段合成片，从命令面板唤起浏览工作区，暂停后切换逐帧对照，恢复播放并编辑个人预设。用 Tab 聚焦主题，分别用回车和辅助功能从跟随本窗切到石墨、OLED。另开同资料窗口检查相互独立，最后恢复原窗默认控件。核对位置、焦点、名称、旧控件失效和播放进度。配色及恢复后的画面另做目视复核。来源和参考窗只检查入口，跳过系统文件选择器。
- Windows 普通构建在空闲可见桌面运行 `probe_photo_marks_uia.py`。分别用显式资料和隔离 APPDATA 下不带资料参数的默认首启，只用自启进程的目录选择器将两张合成静图加入测试资料库。核对评分、清分保留色标、撤销和重做淘汰、换图后旧控件失效、重启后两图标记独立且原件不变。另用 `--legacy` 在登记图片后执行旧标记和目录规则导入，核对重复导入无写入、原件不变，再在窗口回读两张图片。未覆盖笔记窗口、旧笔记导入、附件导出或写入时强制中断。
- Windows、macOS 和 Linux 的普通版在打包前运行 `python3 -B scripts/probe_update_preference.py --ordinary-bin "$ordinary"`（Windows 可用 `python`）。Linux 需指定 libmpv 时追加 `--mpv-lib-dir "$MPV_LIB_DIR"`。用两份临时资料核对更新偏好的预览、取消、并发占用和保存后重启读回。另用合成的配对切换记录，在提交前后分别运行 `--export-update-work`，检查撤销表损坏、目标不匹配、取消、重复导出、仅向空目录交付所选代次的作品和源目录不变。下载与安装另测。
- Windows 普通版在空闲可见桌面运行 `python -B scripts/probe_folder_skip_uia.py --ordinary-bin "$ordinary"`。用五段合成视频检查同目录下一集自动跳过片头 15 秒和片尾 12 秒、同名子目录不受影响，以及清除和撤销。以播放时钟为准，画面另验。
- **Windows 资料库重联。** 在空闲可见桌面使用默认中文界面和本地临时目录，运行 `python -B scripts/probe_library_uia.py --ordinary-bin "$ordinary"`。普通版三次打开同一份临时资料，核对收藏、列表重复项的顺序、目录失联和用系统选择器重新授权原目录后打开图片。异地重联另测。
- Windows 的 `--local-accessibility` 使用自建窗口核对隐私隔离、离线安装入口、本机诊断和反馈返回，并复用草稿重启演练。Linux 普通程序先跑两次 AT-SPI 和两次 MPRIS，再切换开发构建。每次创建单独的 D-Bus 和 Xvfb 会话，Wayland 还需要 Weston。验证系统树控件、焦点、滑块数值和旧控件失效。截图探针分别核对原生与软件输出，Windows 使用软件输出。
- 资料探针仅用隔离临时目录验证导入、竞争打开、重启和原件保留。`--portable-copy` 在临时目录中另复制普通程序，避免触碰原程序旁的资料。还要检查普通程序拒绝开发入口。维护探针在同一临时范围内复验旧偏好、附帧笔记、取消与过期确认、备份、补件、恢复和再次打开。检查数据库与原件，保留测试前身份和旧资料。未覆盖真实安装包切换及用户资料。
- [更新恢复](ACCEPTANCE.md#m5-1c)另查试启后旧资料损坏时停止提交、中断后首次编辑不丢失。真实安装、断电及签名资格另验。
- 用[作者工具](../tools/cli/README.md)重放 SDK 快照和模板。旧包对照见 [legacy_packages.py](../tools/cli/tests/legacy_packages.py)。另按[独立构建目录打包](../tools/cli/README.md#使用独立构建目录中的-wasm)复跑 `legacy_pack.py`，分列 Wasm 与新旧 ZIP 的摘要。分别记录 6 份归档、2 份随附包、10 份声明式样本和 11 份按冻结源码重建的 Wasm 样本。显式传入同版本 SDK 校验器、已核对的输入摘要与临时构建路径。缺项应保留，离线回放不签收运行、迁移或首次安装。

在 macOS 和 Linux 运行 `cargo test --locked -p iris-data --lib occupied_only_resolves_the_selected_locked_profile`。保留同一文件描述的副本模拟并行启动，确认占用期间第二位写者被拒绝，原会话结束后可立即重开，迟到的副本关闭不能释放新会话的锁。

### 合成信息流、账号与诊断

从仓库根运行。前三条只用 Python 3.11 及以上检查驱动的判定和反例，不启动播放器。其余命令需要已缓存的锁定依赖和桌面媒体库。逐组核对实际命中的测试，普通构建和 `devtools` 分开记录。

```sh
python3 -B tests/probes/feed/test_uia.py
python3 -B scripts/check-project.py --python-unit-suite scripts/test_account_uia.py
python3 -B scripts/check-project.py --python-unit-suite scripts/test_diagnostics_uia.py
cargo test --locked --offline -p iris-app --lib -- feed:: transport_target:: account::tests::recovery::
cargo test --locked --offline -p iris --bin iris -- ui::feed:: ui::media_keys:: ui::windows::reference::mode:: \
  native_note_fields_reject_overflow_without_losing_composition
cargo test --locked --offline -p iris --bin iris -- ui::account:: ui::feedback::privacy::
cargo test --locked --offline -p iris --features devtools --bin iris -- \
  ui::account:: ui::feedback::privacy:: account_exercise_rechecks_the_isolated_primary_window_on_every_action
```

Windows 实窗另用空闲、可见的前台桌面和系统 PowerShell。将 libmpv 的 DLL 目录加入当前进程的 `PATH`，沿用[两份程序](#窗口与资料复验)，逐条运行。驱动只操作自己启动的窗口，使用临时资料和合成视频。

```powershell
python -B tests/probes/feed/uia.py --bin "$ordinary"
python -B scripts/probe_account_uia.py --bin "$dev"
python -B scripts/probe_diagnostics_uia.py --bin "$dev"
```

- **[信息流](ACCEPTANCE.md#m0-6f)用普通构建。** 暂停后从命令面板打开“浏览合成信息流”。核对翻到第 64 条再返回，首帖、第 8 条转帖和另一分屏的草稿互不覆盖。波形到达后只撑高本行，邻行衔接和顶部插入后的定位误差不超过 2 像素。删掉转帖后选中第 9 条，旧定位须提示失效，退出后仍暂停。另按 [M3-2e](ACCEPTANCE.md#m3-2e) 在两窗依次播放 A、B，第三窗只读 PDF。从信息流试听后返回，待 B 恢复且时钟推进，系统媒体键仍应控制 B。若手动暂停附件或更换 B 的队列，不得自动恢复原会话。
- **[账号](ACCEPTANCE.md#m4-1a)用开发构建和隔离资料。** 在主窗口从“账号与同步”进入“离线账号演练”。访客模拟请求为零。让 A 新建模拟空间并加入四类记录，只选收藏预览并确认。回执到达前退出，取消一次 A 的登录，再切换到 B。送回两个旧回执，同邮箱绑定仍应被拒。分别撤销私库和来源授权。切回 A 后用模拟恢复码解锁，确认第一次收藏提交已经到达，再选择全部四类提交剩余三条。切换模拟设备，由已解锁设备批准，对比一小时和五分钟的重看进度，检查撤销、换钥和快照重放。退出时清空两台设备。运行 `cargo test --locked -p iris --features devtools --bin iris ui::account::`。密钥交接仅在内存模拟，四个真实客户端和服务之间的收发见 [M4-1b](ACCEPTANCE.md#m4-1b)。
- **[诊断](ACCEPTANCE.md#m4-2a)用开发构建和隔离资料。** 驱动仅为演练子进程设置 `IRIS_DEV_DIAGNOSTICS=memory`。从“本机诊断 → 自动上报与隐私”核对使用统计与自动错误摘要的四种组合。显式生成样本并交给本机模拟接收方，逐项比对预览与接收内容。关闭一项只清该项待发内容，再开不补报，离页即清空演练。撤去模拟接收方后，两项开关都应禁用。

普通构建不提供这两项开发演练，账号页显示访客，自动上报不可用。隐私窗口不开放演练。两项模拟均在内存中完成，不验证真实登录、系统凭据、在线同步或上报服务。UIA 观测与实际读屏、其他桌面平台的证据分列。

### 目录、照片与断点恢复

单独复验应用层与桌面路由时，在同一检出执行以下检查。桌面构建使用前文对应平台的媒体依赖。

```sh
python3 -B scripts/check-project.py --python-unit-suite scripts/test_profile_maintenance.py
python3 -B -m unittest discover -s tests/probes/legacy_profile -p 'test_*.py'
python3 -B tests/probes/legacy_profile/verify_import.py --ordinary-bin "$ordinary"
cargo test --locked --offline -p iris-data --lib import::media::
cargo test --locked --offline -p iris-data --test import_media
cargo test --locked --offline -p iris-media --test photo_profiles --test dng_preview
cargo test --locked --offline -p iris-app -p iris-base --lib -- download:: resume:: fs_util::new_file::checkpoint
cargo test --locked --offline -p iris --bin iris -- ui::gallery:: ui::skip:: ui::study:: ui::feedback:: \
  ui::sources::save:: ui::sources::media::tests::readers:: ui::palette:: progress:: startup::maintenance:: \
  registry_keys_follow_the_correct_authorized_rows_across_rescans
```

1. 同一资料两窗打开本地视频，分别试取消、确认、撤销、重启、切到同名子目录及手动回看。用续播点晚于片头的素材检查进度，再以循环播放、隐私窗口、静音预览和片头片尾相隔不足一秒的素材排查误跳。

在普通资料的设置中分项导出和还原。检查取消、恢复确认前替换源文件、改动目标、切换窗口和两窗先后保存。重开后核对快捷键的场景和冲突归属，鼠标手势与截图目录保持原值。重复还原不会重复添加收藏。另在远端插播准备完成后撤销来源，确认主队列行、当前播放和进度不变。
2. 混合静图与视频，标记选区并检查随机单轮不重复、失焦停止及停止后旧控件退役。另试切图时的延迟评分和笔记冲突，核对原图未改、另一窗口的修订仍在，冲突副本沿用原附件。JPEG 缺少已声明的 ICC 分片时不得按无配置图片继续。资料库扫描后替换同路径 DNG，重扫前不能把新版预览交给旧条目。

用 `cargo test --locked -p iris-media --test camera_preview --test dng_preview` 检查仓内 DNG 和合成 CR2、NEF、ARW。对换后缀、错偏移、目录循环、范围重叠或尺寸不符时须拒绝该预览。另用真实机型素材核对支持范围。
3. 隔离回环服务按区间返回数据，先暂停再复用相同授权。复核接管者读回的整包摘要。加入旧窗口丢弃、目标抢占、相同长度内容替换、过期、错误区间和拒绝重用等反例，逐一核对文件和断点归属。临时资料仅试会话内继续。双读者共享一次请求时，长授权已撤销则在短授权到期后停止，长授权仍有效则沿原连接继续。两窗换源另测同名、同长度和同 ETag 的两份音频不能串用。
4. 在“离线反馈”暂停和恢复本机诊断，用第二个窗口确认互不影响。检查清空后已附加的预览失效，两个外发开关仍不可用，隐私窗口不记本机诊断且不能附加会话记录。读屏、实窗和远端服务分别记录证据。

另从图库打开缺失文件，用 `Enter` 从失败提示进入空白离线反馈。检查没有预选截图和错误摘要，用 `Esc` 返回。重试后原入口失效。

用合成地址检查联系邮箱必须单独确认。附上版本与平台，逐项移除并核对实际导出。重启后文字草稿不带可选字段、附件或错误。

从设置的“关于”预览离线诊断包。切换窗口时，原窗口的清除和导出动作不得移至其他窗口。预览后新增错误、清空或关窗应阻止原操作。重新预览并导出，核对 UTF-8 文本一致且原有同名文件不被覆盖。

反馈接收演练仅限 `devtools` 和 `--dev-profile` 隔离资料。临时设置 `IRIS_DEV_FEEDBACK=memory` 核对仅文字模式，再用 `memory-png` 手选合成截图，确认模拟交付后中断回执。只能先查询回执。试读私密回复、删图、结案与删除，返回编辑或关闭应清空模拟收件箱。撤去变量与普通版均没有接收操作。运行 `cargo test --locked --offline -p iris --bin iris --features devtools ui::feedback::trial::` 核对到期清理和失效操作。

普通版的 `probe_profile_maintenance.py` 与 `tests/probes/legacy_profile/verify_import.py` 另查旧收藏、播放进度和已看区间、独立最近列表、队列、笔记时间链接的唯一与歧义匹配、帧图、标记（含同目录/异目录同名文件、同刻双标记、超长范围标记与评分/色标/淘汰）及目录规则的导入预览、重复幂等、目标冲突与原件 SHA-256 校验。手工复验时关闭使用该测试资料的窗口，指定已初始化的普通资料父目录 `$parent` 和合成旧资料目录 `$legacy`，两者都用绝对路径。

```sh
"$ordinary" --profile-dir "$parent" --import-favorites "$legacy" --explain
"$ordinary" --profile-dir "$parent" --import-queue "$legacy" --explain
"$ordinary" --profile-dir "$parent" --import-progress "$legacy" --explain
"$ordinary" --profile-dir "$parent" --import-recent "$legacy" --explain
"$ordinary" --profile-dir "$parent" --import-annotations "$legacy" --explain
"$ordinary" --profile-dir "$parent" --import-folder-skips "$legacy" --explain
```

`--explain` 只读检查，报告从 1 起算的 TSV 行号或队列次序，不输出路径或确认码。遇到 `not-indexed` 时，在同一资料的图库用“添加目录”选择已核实的测试目录，关闭窗口后重查。多版本冲突不自动选择，非本地地址不联网。报告显示 `status=ready` 后，去掉 `--explain` 再次预览和确认。

#### Windows 实窗与导出

在空闲前台桌面完成[普通版资料库与目录跳过检查](#窗口与资料复验)后，另测普通版续播与时间点跳转。第二条用开发构建检查反馈草稿、焦点和窗口归属，已随 `test playback --session windows` 执行时可按需单跑。

```powershell
python -B scripts/probe_resume_uia.py --ordinary-bin "$ordinary"
python -B scripts/probe_feedback_uia.py --bin "$dev"
```

以下操作另用普通构建、全新测试资料和独立导出目录手工复验，系统选择器、剪贴板及实际读屏分别留证。

- [时间标记](ACCEPTANCE.md#m2-1e)。在已入库、无章节的合成视频 8.500 秒连建两枚标记，24.500 秒再建一枚。暂停在 32.500 秒，从命令面板打开“时间标记与导出”。方向键应逐枚选择且不跳转，列表聚焦时按回车定位。仅选第二枚时，复制 Markdown 核对 `Marker 2` 与媒体摘要，另存 FFmetadata 仅有一个 `START=8500`。选全部后应有两个 8500 和一个 24500。取消时不创建文件，目标已存在时不得覆盖。另一窗已改标记时应拒绝旧操作。
- [笔记窗口](ACCEPTANCE.md#m2-1f)。用含正常、缺失和损坏帧图的笔记导出至资料目录外的新 ZIP。将“未能导出的附件”中每条完整引用与 `note.json` 核对，缺失和损坏须可区分。返回后原文仍在。
- [离线反馈](ACCEPTANCE.md#m4-2b)。确认文字和合成截图预览后，用同尺寸的另一张图替换原文件。取消导出，再次选择目录。`iris-feedback.zip` 应仅含 `iris-feedback.txt` 和 `screenshot.png`，文字与可见像素均应匹配先前预览。显式保存草稿，重启后只可恢复作者原文，不能恢复截图或附加诊断的授权。

### M2-2c 暂停时逐句定位

下列命令直接驱动播放线程，无需打开窗口。分别核对默认解码、单线程视频解码，以及在临时目录合成的较大交错视频。输出应列出三种实播用例和临时缓存的回收用例。

```sh
cargo test --locked --offline -p iris-media --lib -- worker::subtitles::playback_test:: worker::transport::line:: worker::transport::tests::
```

- 在 450 毫秒处选用内嵌主字幕，延迟 100 毫秒，副字幕使用另一份时间表。连续向前两句须越过空档到 3400 毫秒，后退两次分别落到 1400 和 400 毫秒。对照实际帧时间、两条字幕内容及有序回执。拒绝的操作不能再引起位置变化。
- 在首尾分别连续向外跳两次，随后反向。前两次均应拒绝，反向必须能定位且保持暂停。关闭并重选同一轨后，旧请求不得生效。关掉主轨后再用副轨逐句定位。跳到 2100 毫秒时，空档的下一帧在 3000 毫秒，后一次定位须跳过空档中的 2600 毫秒，落在 3600 毫秒。
- 用带内嵌文本字幕的 MP4 在暂停时连续定位。另模拟首次读取缓存为忙，此后没有状态通知。到达下个读取时刻才请求新值，同一时刻最多有一次读取在途。旧回执不能推进新请求，只有本次就绪回执能触发再次解码。持续未就绪须在原有期限内放弃并恢复设置。
- 用原始短片和交错存储大帧与稀疏字幕的样本分别复验。在 1400 毫秒暂停，关闭并重选同一字幕轨。首次内部定位前就要设置预滚，确认回到 1400 毫秒，等分离器刷新完成再为当前帧临时保留已读数据。空档后的 3000 毫秒帧不能代替原帧。拒绝旧请求后连续三次向前跳句，分别核对 3400、4400 和 5400 毫秒处的画面、字幕内容和回执，且应始终暂停。首跳直接到 4400 毫秒即为失败。
- 另在暂停时关闭字幕，回到 400 毫秒，再连续发送选轨与普通定位，核对 4400 毫秒的实际画面和对应的 TAG-4 字幕。用帧率 30000/1001、每 75 帧一个关键帧的合成片定位到 5650 毫秒，不能丢掉 5005 毫秒的关键帧而落到 7508 毫秒。不能只查命令成功或刚请求的时刻。本地播放只索引前向队列，平时回看额度为零，暂停逐句定位时才借用前向缓冲区的空闲空间，结束要恢复额度。直播保持原有预算。
- 命令返回时原生播放器可能还未执行排队中的跳转。用本次请求的独立观察排除旧值，确认跳转、重启和暂停画面的时钟。即使 A–B 自动回环也不能把反向移动算成下一句成功。模拟切轨和缓存未命中，确认原画面复位后才接受下一条输入。若内部定位超时且无法确认最终位置，须中止当前播放，避免后续输入误用迟到的帧。结束时要释放临时观察，恢复预读与缓存设置。直播和外挂字幕不应触发内嵌轨预读。

### 受控流媒体、音频路由、指针手势与远端图库

以下离线单测在仓库根运行，覆盖受控 HLS 直播与分轨、音频输出策略与具名设备恢复、默认及自定义鼠标手势、作用域导入导出、视频缩放及远端图库缩略图与撤权路径。桌面目标需要对应平台的媒体依赖。

```sh
cargo test --locked --offline -p iris-app --lib -- resources::hls:: shortcuts::gesture::
cargo test --locked --offline -p iris-media --lib -- geometry:: worker::audio_output::
cargo test --locked --offline -p iris-media --test device_restart --test video_adjustment --test video_geometry
cargo test --locked --offline -p iris-data --test config
cargo test --locked --offline -p iris --bin iris -- ui::devices:: ui::output:: ui::shortcuts:: ui::sources:: ui::gallery::
python3 -B scripts/check-project.py --python-unit-suite scripts/test_windows_uia.py
```

本地带 `libx264` 与 `aac` 编码器的 FFmpeg 及可用音频输出（`device_restart` 另需至少一个可选非默认输出设备）可运行以下专项集成测试，全程零音量静音样本且不改动系统设置：

```sh
base="$(mktemp -d "${TMPDIR:-/tmp}/iris-stream-samples.XXXXXXXX")"
python3 -B scripts/probe_source_samples.py "$base/media"
IRIS_MEDIA_TEST_SAMPLES="$base/media" cargo test --locked --offline -p iris-media --test controlled_stream -- --ignored --nocapture
cargo test --locked --offline -p iris-media --test device_restart -- --ignored --nocapture
```

- `controlled_stream` 实测两项：其一验证单视频 MP4 配对含空格、逗号与方括号路径的独立 M4A 音频共用时钟、音画偏差小于 100 毫秒且精确定位至 8 秒后仍同步；其二验证 `irislive://media` 只读管道跨过初始两段窗口继续推进至 4 段与 5.5 秒以上，关闭在 3 秒内中断等待读取并关闭写端。
- `device_restart` 非忽略用例核对自动输出在下次加载前清除直通偏好；忽略用例核对选定具名设备与直通（在 48 kHz 静音 WAV 上进入 `PcmFallback`）跨两次独立加载保持一致，以及记住的设备失联时以静音、关闭直通与可重选菜单启动。

Windows 空闲交互桌面用普通构建 `$ordinary` 运行以下六项 UIA 探针，使用临时资料和本机回环 WebDAV。后三个来源场景需持有来源包与有效签批，未获签批应明确拒绝。

```powershell
python -B scripts/probe_sources_uia.py --bin "$ordinary" pointer
python -B scripts/probe_sources_uia.py --bin "$ordinary" --webdav-package "$webdav_package" photos
python -B scripts/probe_sources_uia.py --bin "$ordinary" --webdav-package "$webdav_package" split
python -B scripts/probe_sources_uia.py --bin "$ordinary" --webdav-package "$webdav_package" live
python -B scripts/probe_windows_uia.py --bin "$ordinary" --shortcuts
python -B scripts/probe_windows_uia.py --bin "$ordinary" --shortcut-import
```

仅做开发联调时，在 `photos`、`split`、`live` 三条命令将 `--bin` 指向开发程序并加 `--dev-source`。`python3 -B scripts/probe_source_install.py --desktop-test "$dev_desktop_test" --webdav-package "$webdav_package"` 可独立实装临时第三方包，核对安装后未启用、另行审核、真实脚本和撤销。此类结果单独记录，不作为普通版正式审批。

- `pointer` 核对默认单击暂停、滚轮调音量、双击全屏且不额外触发单击暂停、退出全屏，以及通过命令面板执行视频 `zoom_in` / `zoom_out`（“更多”里的 `video-geometry` 呈现 `119%` 并在缩小后清除）；`--shortcuts` 与 `--shortcut-import` 另核对清除与重绑单击、保留双击并预览冲突及单类别键位/手势导入。
- `photos` 在 96 张合成 PNG 的回环 WebDAV 目录中授权按需图库，核对首项缩略图就绪、回车打开完整图片、跳至末项 `photo-95.png` 时未预取中段 `photo-48.png` 或全目录，随后在来源页执行“停止点播并断开”（验证完整图片清除、远端图库条目归零并拒绝后续请求），最后收起图库并清理会话目录。
- `split` 与 `live` 分别在回环 WebDAV 目录核对按 SHA-256 命名的双轨显式确认与定位、受控直播清单先读后确认与无进度条/跳转的连续推进，以及“停止点播并断开”后拒绝后续请求与临时目录清理。真实公网/NAS、物理扬声器与功放直通、非 Windows 实窗及真人读屏仍按各自平台单独留证。

### Linux 最小窗首样

在 Linux x86_64 开发环境使用上文的 `$dev`。每次采集独立启动 Xvfb 和 D-Bus，Wayland 另启动嵌套 Weston。对每个后端保留两份新文件，已有文件不会被替换。

```sh
samples="$(mktemp -d /tmp/iris-visual.XXXXXXXX)" || exit 2
status=0
for session in linux-x11 linux-wayland; do
    for take in first replay; do
        python3 -B tests/probes/linux_baseline/run.py capture --session "$session" \
            --bin "$dev" --output "$samples/$session-$take.json" || { status=2; continue 2; }
    done
    python3 -B tests/probes/linux_baseline/run.py compare \
        "$samples/$session-first.json" "$samples/$session-replay.json" || { code=$?; [ "$status" -ge "$code" ] || status=$code; }
done
exit "$status"
```

首窗记录 GPUI 视口、倍率、后端和解码色点。另开同一程序，用 AT-SPI 核对跳转焦点、窗内控件和图片范围，并用合成视频与两张反色图片验证实际大小、放大和反向切换。仅保留局部色点计数与色带宽度，Wayland 不填全局窗位。比较返回 0 表示记录项一致，1 表示有变化，2 表示采集失败、记录不全或不可比。两次一致仍须人工审定，不能补作旧版基准、整屏截图或真实读屏证据。范围见 [M0-2a](ACCEPTANCE.md#m0-2a) 与 [M1-2a](ACCEPTANCE.md#m1-2a)。

### 离线签名与撤销

在已有锁定依赖的机器上临时生成一份独立的签名输入，紧接着运行两项桌面演练。签名材料仅短期有效，复验时另建新目录。不要把开发公钥或授权带入普通资料。

```sh
IRIS_WASM_FIXTURE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/iris-wasm.XXXXXXXX")"
export IRIS_WASM_FIXTURE_DIR
cargo test --offline --locked -p iris-plugin-host --test wasm_fixture -- --ignored --exact install_wasm_fixture
cargo test --offline --locked -p iris --features devtools --bin iris -- ui::plugins::offline::installation::tests::offline_ --ignored
```

首条测试应执行一次，第二条应执行两次，零匹配视为未测。分别检查安装前替换输入、信任不能转移、显式预览和撤销后拒绝执行。这组演练不授予发布资格。

#### 签名 Wasm 播放订阅

[M3-1d](ACCEPTANCE.md#m3-1d) 的订阅样本 `sample.playback` 只供 `devtools` 测试目标使用，普通版和交互式开发版都不能安装它。备齐离线依赖与桌面媒体库，从仓库根用 POSIX shell 在系统临时目录下创建独立的 `0700` 空目录。审批有效期一小时。

```sh
(
  set -e
  cargo test --locked --offline -p iris-plugin-host --test wasm playback::
  cargo test --locked --offline -p iris --features devtools --bin iris ui::plugins::playback::
  IRIS_PLAYBACK_FIXTURE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/iris-playback.XXXXXXXX")"
  export IRIS_PLAYBACK_FIXTURE_DIR
  cargo test --locked --offline -p iris-plugin-host --test wasm_fixture -- --ignored --exact playback::install_playback_fixture
  cargo test --locked --offline -p iris --features devtools --bin iris -- --ignored --exact \
    ui::plugins::playback::tests::signed_playback_review_observe_stop_and_uninstall
)
```

前两条分别执行七项和六项，第二条另有一项显式演练未运行，最后两条各执行一项，先生成签名包，再验安装、订阅与卸载。安装后保持禁用，明确批准后只授予当前窗口和播放代次的 `read_state`。Wasm 实例依次核对 2 秒开始、2.5 秒暂停、3 秒继续、结束和关闭。故意从 8 秒开始应拒收，播放器仍可暂停。换片、撤权或卸载后旧订阅失效。结束后清理本次测试包和审批。播放观测由测试提供，真实解码和用户授权界面另验。

#### 离线查看器与逐页授权

在已经备好离线依赖及 Wasm 目标的完整检出中复核[示例](../crates/iris-plugin-sdk/examples/viewer/src/lib.rs)。以下命令的摘要只用于同次本地构建。跨机器使用时，另从构建端记录核对原件。每次使用独立的空目录，临时测试签名与实际发行无关。

```sh
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
viewer=crates/iris-plugin-sdk/examples/viewer
out="$(mktemp -d "${TMPDIR:-/tmp}/iris-viewer-pkg.XXXXXXXX")"
cargo build --locked --offline -p iris-plugin-sdk --example validate-manifest
cargo build --locked --offline --target wasm32-unknown-unknown --release --manifest-path "$viewer/Cargo.toml"
python3 -B scripts/iris-plugin.py pack "$viewer" --release --no-build --require-verified \
  --validator "$CARGO_TARGET_DIR/debug/examples/validate-manifest" --out "$out"
export IRIS_VIEWER_FIXTURE_PACKAGE="$out/example.viewer-v0.0.1.irisplugin"
export IRIS_VIEWER_SHA256="$(awk 'NR == 1 {print $1}' "$out/SHA256SUMS")"
export IRIS_WASM_FIXTURE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/iris-viewer.XXXXXXXX")"
cargo test --locked --offline -p iris-plugin-host --test wasm_fixture -- --ignored --exact install_viewer_fixture
cargo test --locked --offline -p iris --features devtools --bin iris -- --ignored --exact ui::plugins::offline::installation::tests::signed_viewer_fixture_reads_and_turns_one_page
```

两条测试各执行一次。核对当前页、前后页定位、单窗撤权不影响另一窗、整包撤权后拒绝晚到结果并释放所有相关会话。另测真实来源和桌面焦点。Linux 还应在独立 X11 与 Wayland 会话分别运行 `python3 -B tests/probes/linux_gallery/run.py --bin target/debug/iris --session linux-x11` 和相同命令的 `linux-wayland` 版本，核对缩放、胶片条、重排和失效节点。

#### 回放两份指定的查看器归档

[回放脚本](../tests/probes/webdav_viewer/replay.py)固定了 `example.viewer` 和 `studio.leaf` 两份仓外测试包的 SHA-256。将 `$sdk` 和 `$leaf` 分别设为这两份原始归档的路径。缺包时记录缺项，不能用上一步本地构建的同名文件替换。第一条仅核对输入，不签名、不执行，预期 `runtime_executed=false`、`tests_passed=0`。

```sh
python3 -B tests/probes/webdav_viewer/replay.py --inputs-only --sdk-package "$sdk" --leaf-package "$leaf"
cargo test --locked --offline -p iris-plugin-host --test wasm_fixture --no-run
cargo test --locked --offline -p iris --features devtools --bin iris --no-run
```

从本次 Cargo 输出取得两个**测试程序**的绝对路径，分别赋给 `$hostTest`（`wasm_fixture`）和 `$desktopTest`（`iris`）。保留运行库搜索路径，Windows 使用对应的 `.exe`。普通播放器、开发播放器和按修改时间挑选的旧程序都不能代用。

```sh
python3 -B tests/probes/webdav_viewer/replay.py --host-test "$hostTest" --desktop-test "$desktopTest" \
  --sdk-package "$sdk" --leaf-package "$leaf"
```

每包独立生成临时签名并运行对应桌面用例，完整回放须见 `runtime_executed=true` 和 `tests_passed=4`。核对无后缀本地文件和回环 WebDAV，Leaf 按 1→2→3→2→1 翻页，第二页为“晴天”。逐页释放授权，拒绝旧定位、越界读取及撤权后的迟到结果。两份受控样本不能替代 [M3-2j](ACCEPTANCE.md#m3-2j) 的独立作者挑战和真实 NAS 复验。

#### 离线挑片与撤权

[挑片示例](../examples/plugins/culling/plugin.json)使用普通 SDK。先核对本地示例代码和编译输入，在临时目录打包、校验并记录原始摘要。对已取得的归档，应另从受信记录核实摘要，不能使用待验包自报的值。

```sh
out="$(mktemp -d "${TMPDIR:-/tmp}/iris-example.XXXXXXXX")"
cargo build --locked --offline -p iris-plugin-sdk --example validate-manifest
cargo build --locked --offline --target wasm32-unknown-unknown --release -p iris-example-culling
python3 -B scripts/iris-plugin.py pack examples/plugins/culling --release --no-build --require-verified \
  --validator "${CARGO_TARGET_DIR:-target}/debug/examples/validate-manifest" --out "$out"
export IRIS_CULLING_PACKAGE="$out/example.culling-v0.0.1.irisplugin"
export IRIS_CULLING_SHA256="$(awk 'NR == 1 {print $1}' "$out/SHA256SUMS")"
export IRIS_CULLING_FIXTURE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/iris-compare.XXXXXXXX")"
cargo test --locked --offline -p iris-plugin-host --test wasm_fixture -- --ignored --exact install_culling_fixture
cargo test --locked --offline -p iris --features devtools --bin iris -- --ignored --exact ui::culling::work::tests::offline_signed_culling
```

最后两条各执行一次。第二条经过审批、安装、确认授权和真实 Wasm 命令，复核比较、标记、复制及撤销。开发构建针对 Wasmtime 及相关编译依赖单独优化，首次调用仍受同一 10 秒上限约束。记录完整用例耗时和失败位置，不把用例总时间换算为插件内部耗时。

#### 离线学习面板

仅用于 [M3-2a](ACCEPTANCE.md#m3-2a) 开发演练。准备 `studio.notebook` 和 `studio.highlights` 两份 `0.0.1` 候选原包。分别从独立复核记录取得归档和打包前 Wasm 的 SHA-256，不能从待验包临时计算预期值。用同一受测源码在断网环境生成两个测试程序，取本次 Cargo 输出的路径分别赋给 `host_test` 和 `desktop_test`。Windows 用 `python -B`，将受测 DLL 目录加入当前进程 `PATH`，PowerShell 可将回放命令写成一行。

开发资料按审批身份和两套完整学习声明核验。示例包名只用于独立回放输入比对，安装时仍须查验审批和包的声明。

```sh
cargo test --locked --offline -p iris-plugin-host --test wasm_fixture --no-run
cargo test --locked --offline -p iris --bin iris --features devtools --no-run
python3 -B tests/probes/learning/replay.py \
  --notebook-package "$notebook" --notebook-sha256 "$notebook_sha" --notebook-wasm-sha256 "$notebook_wasm_sha" \
  --highlights-package "$highlights" --highlights-sha256 "$highlights_sha" --highlights-wasm-sha256 "$highlights_wasm_sha" \
  --host-test "$host_test" --desktop-test "$desktop_test"
```

[回放驱动](../tests/probes/learning/replay.py)先核对两包身份和四个摘要，再逐包在独立临时目录运行 `install_learning_fixture` 和 `offline_signed_learning_panel`。每次必须恰好通过指定用例，合计四次。交接归档被替换、用例零匹配或重复都应失败。将最后一行的两个选项及其值换成 `--inputs-only` 仅核对输入，结果应为 `runtime_executed=false` 和 `tests_passed=0`。

在空闲且解锁的 Windows 测试桌面，使用同一源码构建带 `devtools` 的 Iris。先运行 `python -B tests/probes/learning/windows.py --bin "$player"`，确认缺包时拒绝调用。再加上上文的 `--host-test` 和三个 `--notebook-*` 参数，使用独立核验的开发样包检查选择本地 SRT、授权摘录和定位。笔记在重启后能否读回不在此探针内，需在笔记窗口另行验收。任一输入缺失都不能把拒绝路径记作成功摘录。测试只用临时资料，本地 SRT 由探针生成，不验证语音识别。

用 `cargo test --locked -p iris --bin iris -- ui::study:: ui::input::` 核对本地字幕的搜索、跳转、摘录和另存匹配句。用合成 SRT 另验重叠字幕和多行时间范围不变。

临时材料不进入普通版信任源。真实来源、普通版安装与授权、三端实窗操作、跨插件追加和卸载后作品恢复仍按验收表另测。

#### 两个签名测试包共用本地模型

[M3-2g](ACCEPTANCE.md#m3-2g) 使用 `devtools` 测试目标，普通界面没有模型入口。在已备齐离线依赖和桌面媒体库的机器上，从仓库根用 POSIX shell 执行。每次在进程临时目录下新建权限为 `0700` 的空子目录，两份独立审批生成后一小时内完成演练。

```sh
(
  set -e
  cargo test --locked --offline -p iris-plugin-host --test jobs
  cargo test --locked --offline -p iris --features devtools --bin iris ui::plugins::jobs::devtools_exercise::
  IRIS_JOBS_FIXTURE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/iris-jobs.XXXXXXXX")"
  export IRIS_JOBS_FIXTURE_DIR
  cargo test --locked --offline -p iris-plugin-host --test wasm_fixture -- --ignored --exact install_jobs_pair
  cargo test --locked --offline -p iris --features devtools --bin iris -- --ignored --test-threads=1 --exact \
    ui::plugins::jobs::devtools_exercise::signed_model_pair_yields_to_playback_and_reclaims_on_cancel
  cargo test --locked --offline -p iris --features devtools --bin iris -- --ignored --test-threads=1 --exact \
    ui::plugins::jobs::devtools_exercise::restart::signed_model_jobs_restart_with_fresh_grants_and_terminal_cancellation
)
```

第二次运行 Cargo 应执行三项（包括临时资料拒绝持久化）、忽略两项。生成签名包及随后两次桌面测试各执行一项。核对常规安装审核拒绝这两个包，未接受许可时不能使用模型。两项任务共用只读权重，各自隔离音频输入。打开媒体或播放时暂停计算，取消并卸载一方、更新模型后，另一方按原权重继续，三帧中命中两帧，全部卸载后任务队列占用归零。

最后一项在同一测试进程中三次打开同一资料。两个任务各完成一帧后保存暂停进度，撤销第二个包。重开资料后复核原审批，第一项须重新授权才能从第二帧继续，第二项仍被撤销，卸载后可取消。再次重开，已完成和已取消的任务都不能续跑。

测试包不执行 Wasm，播放状态由合成观测驱动。临时签名只覆盖测试包，不授予模型发行资格。结束后清理本次生成的测试包和审批。正式来源、许可界面、桌面进程重启和高码率实播另验。

[M3-2i 本地词向量演练](../tests/probes/model/README.md)在核验摘要、大小和许可输入后，使用隔离的 CPU 进程测量内存、磁盘和实际计算区间的重叠。合成小样本不能证明大型模型、GPU、切换设备、正式组件或 Iris 实窗表现。

#### 脚本插件与抽离 PDF 查看器实包复验

[Batch 3 实包探针](../scripts/probe_batch3_plugins.py)直接驱动**普通构建**的 `iris` 可执行文件（零 `devtools`）、普通 `iris` 测试可执行文件与独立 `iris-pdf-worker`，使用临时一次性 Ed25519 密钥对与隔离临时资料目录验证真实签名 `.irisplugin` 归档，不触碰用户资料或正式信任库。离线校验驱动自身逻辑可运行：

```sh
python3 -B scripts/check-project.py --python-unit-suite scripts/test_probe_batch3_plugins.py
```

探针包含三项检查（`all` 顺序执行全部三项，也可分别调用 `probe-v01`、`probe-scripts`、`probe-pdf`）：

1. **`probe-v01`（V01 零插件基线）**：核对普通 `iris` 启动检查通过并拒绝 `--dev-profile`，初始化并校验全新零插件资料；在 Windows 传入 `--windows-uia` 时，实窗确认本地 `.pdf` 与无后缀 `%PDF-` 均提示无已核验查看器且零 `iris-pdf-worker` 进程拉起，`.pptx` 保持 `PPTX_DISABLED` 拒绝且原始文件字节不变。
2. **`probe-scripts`（M0-6a / M3-1b 签名 JS 与转译 TSX 实包）**：以真实 Ed25519 签名包运行 `demo.counter`、Deno 转译后的 `demo.tsx-panel` 与恶意死循环 `hostile.loop`（执行 `ui::plugins::script_panel::tests::probe_batch3_external_signed_scripts`，`runtime_executed=true`），核对统一 `SemanticControlSet`、双窗状态隔离、关窗后迟到回调拒绝与燃料上限中断。
3. **`probe-pdf`（M3-2c 抽离离线 PDF 查看器全生命周期）**：以真实签名 `studio.document-viewer` `0.0.1` / `0.0.2`（`extensions: ["pdf"]`、`magic_hex: "255044462d"`）及真实 `iris-pdf-worker`（`IRIS_REQUIRE_PDF_WORKER=1`）运行 `ui::plugins::script_panel::tests::probe_batch3_external_signed_pdf_viewer`，核对本地/无后缀/WebDAV PDF 渲染、停用/卸载/权限撤销/版本信任撤销后的即时 `PluginLease` 回收与 `0.0.2` 恢复。

**macOS 端到端命令**（本机需具备已锁定 Deno 2.9.9 与 `wasm32-unknown-unknown` 目标）：

```sh
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
cargo build --offline --locked -p iris --bin iris -p iris-pdf-worker
DESKTOP_TEST="$(cargo test --offline --locked -p iris --bin iris --no-run --message-format=json | python3 -c "import sys,json; msgs=[json.loads(l) for l in sys.stdin if l.strip()]; print([m['executable'] for m in msgs if m.get('executable') and m.get('target',{}).get('name')=='iris'][-1])")"
python3 -B scripts/probe_batch3_plugins.py all \
  --iris-bin "$CARGO_TARGET_DIR/debug/iris" \
  --desktop-test "$DESKTOP_TEST" \
  --pdf-worker "$CARGO_TARGET_DIR/debug/iris-pdf-worker" \
  --deno "$(command -v deno)" \
  --cargo-target-dir "$CARGO_TARGET_DIR"
```

**Windows Vicon 复验**（无需在 Windows 安装 Deno 或 `wasm32-unknown-unknown`）：先在具备 Deno 2.9.9 与 Wasm 目标的构建端生成并签名归档目录：

```sh
python3 -B scripts/probe_batch3_plugins.py prepare-packages \
  --out "$packages_dir" \
  --deno "$(command -v deno)" \
  --cargo-target-dir "${CARGO_TARGET_DIR:-$PWD/target}"
```

将 `$packages_dir` 复制到 Windows 测试机，使用同一修订编译的普通版 `iris.exe`、桌面测试可执行文件与 `iris-pdf-worker.exe`（并将 `MPV_LIB_DIR` 加入进程 `PATH`），在空闲可见桌面运行：

```powershell
python -B scripts/probe_batch3_plugins.py all `
  --iris-bin <iris.exe> `
  --desktop-test <iris-test.exe> `
  --pdf-worker <iris-pdf-worker.exe> `
  --packages-dir <COPIED_DIR> `
  --windows-uia
```

- 临时探针密钥对与测试签名仅作隔离演练，不授予正式信任，也不能替代[验收表](ACCEPTANCE.md)的正式签收。
- **Linux 尚未在本地验证**（待在独立 Linux X11 / Wayland 会话与 Landlock / seccomp-bpf `iris-pdf-worker` 环境下补齐实测）。

#### 认证 WebDAV、V03 单控件变更与 V10 联合场景探针

Batch 4 新增三份纯 Python 标准库验证脚本（[认证 WebDAV 与冻结交接探针](../scripts/probe_batch4_webdav_v02.py)、[V03 与 V10 联合探针](../scripts/probe_batch4_v03_v10.py)及[离线单测套件](../scripts/test_probe_batch4.py)），均直接驱动**普通构建**的 `iris`、普通 `iris` 测试可执行文件、`iris-pdf-worker` 与 `iris-cli`（零 `devtools`、零修改实时工作树）。先运行离线单测校验探针逻辑与协议反例：

```sh
python3 -B -m unittest scripts.test_probe_batch4
python3 -B scripts/check-project.py --python-unit-suite scripts/test_probe_batch4.py
```

1. **V02 认证只读 WebDAV 与 M3-2j / V04 冻结交接（`scripts/probe_batch4_webdav_v02.py`）**：
   - 内置真实本机回环 WebDAV 服务（`LoopbackWebDavServer`，也可通过 `serve` 子命令独立启动），覆盖 RFC 7617 Basic 与 RFC 7616 Digest（`SHA-256`、`MD5`、`multi`、单调 `nc` 防重放与 `stale=true` nonce 轮换），匿名或错密一律返回 `401` + `WWW-Authenticate`；`PROPFIND Depth: 1` 零后缀预筛返回 80 页合成 PDF（`manual.pdf`）、无后缀 `%PDF-`（`opaque-pdf`）与未知格式（默认 `deck.cards` 或 `--extra-file`/`--external-file`）；`GET` 校验 `Range` + `If-Match` + 强 `ETag` + `Cache-Control: no-store`，并审计零密码泄露与断开/撤权后零后续请求。
   - `freeze-handoff`（拒绝仓库内 `--out`）在仓外准备 M3-2j / V04 规定的五项冻结输入（`host`、`sdk`、`webdav`、`author_tools`、`public_reference`），静态拦截一切宿主内部源码路径并写出 `FROZEN-INPUTS.json`。另存输出的 `manifest_sha256`，交给独立复核者。作者从 `public_reference/CLI-README.md` 开始。在空缓存、无法访问源码树的环境用 `viewer` 模板和锁定的离线依赖验证示例。`verify-frozen` 挑战前后重新计算全部五项输入摘要并校验逐字节一致。
   - `verify-webdav` 以真实 Basic + Digest 回环服务驱动普通 `iris`、`ui::plugins::viewers::execution::tests::probe_batch4_external_webdav_v02` 与真实 `iris-pdf-worker`（可选叠加 `--external-package`/`--external-file`/`--external-expect` 验证独立外部作者交付包，Windows 可加 `--windows-uia` 实窗核对 `source-auth-password` 的 UIA `IsPassword=true` 掩码与 `PROPFIND`/撤权审计）。宿主停用成功时写入本次临时标记。两台回环服务从这个时点统计请求，缺标记或新增请求都判失败。另查 URL、审计和子测试的标准输出与错误输出，失败时不转发可能包含口令的内容。
2. **V03 单控件变更与 V10 联合场景（`scripts/probe_batch4_v03_v10.py`）**：
   - `v03`（拒绝仓库内 `--work-dir`）在仓外一次性副本中对 `apps/desktop/src/ui/controls.rs` 做单行纯间距调整（底栏分组间距 12 → 14）并离线重编，核对全部公开契约、SDK 源码、参考文档与已签名包摘要 100% 逐字节不变、`api_version`/`min_iris_version`/权限未变（不重复索权）、变更前后行为与签名包执行一致，同时用 3 项破坏性语义反例确认被 `IRIS-PLUGIN-003` 拒收。
   - `v10` 核对普通构建启动与二进制零 WebView 动态库链接（`otool -L` / `ldd` / 二进制扫描），运行全部 13 项精确 V10 用例（覆盖 `ui::study::transcription::tests::*` 音轨代次与 `StaleHandle` 迟到回调拒收、`ui::feed::clip::tests::*` 离线信息流定位与附件交接、`ui::media_keys::route::tests::*` 后台音乐媒体键归属与自动暂停/恢复及手动暂停保留），并支持叠加 `--pdf-worker` + `--packages-dir` 联跑认证 WebDAV PDF 与 `--windows-uia` 实窗核对原生信息流。

**macOS 端到端命令**（先按上节编译普通 `iris`、`iris-pdf-worker`、`iris-cli`、`DESKTOP_TEST` 并准备 `$packages_dir`，从[官方候选构建](RELEASE.md)取得 `$candidate_dir` 的 WebDAV 包，`--out` 与 `--work-dir` 必须位于仓库外）：

```sh
cargo build --offline --locked -p iris --bin iris -p iris-pdf-worker -p iris-cli
python3 -B scripts/probe_batch4_webdav_v02.py freeze-handoff \
  --out "$handoff_dir" \
  --iris-bin "$CARGO_TARGET_DIR/debug/iris" \
  --iris-cli "$CARGO_TARGET_DIR/debug/iris-cli" \
  --pdf-worker "$CARGO_TARGET_DIR/debug/iris-pdf-worker" \
  --deno "$(command -v deno)" \
  --vendor-cargo "$(command -v cargo)" \
  --webdav-package "$candidate_dir/iris.webdav-v0.0.14.irisplugin" \
  --cargo-target-dir "$CARGO_TARGET_DIR"
python3 -B scripts/probe_batch4_webdav_v02.py verify-frozen --manifest "$handoff_dir/FROZEN-INPUTS.json" \
  --manifest-sha256 "$manifest_sha256"
python3 -B scripts/probe_batch4_webdav_v02.py verify-webdav \
  --iris-bin "$CARGO_TARGET_DIR/debug/iris" \
  --desktop-test "$DESKTOP_TEST" \
  --pdf-worker "$CARGO_TARGET_DIR/debug/iris-pdf-worker" \
  --packages-dir "$packages_dir" --webdav-package "$candidate_dir/iris.webdav-v0.0.14.irisplugin"
python3 -B scripts/probe_batch4_v03_v10.py v03 \
  --work-dir "$v03_work_dir" \
  --iris-bin "$CARGO_TARGET_DIR/debug/iris" \
  --desktop-test "$DESKTOP_TEST" \
  --pdf-worker "$CARGO_TARGET_DIR/debug/iris-pdf-worker" \
  --packages-dir "$packages_dir" \
  --cargo-target-dir "$CARGO_TARGET_DIR"
python3 -B scripts/probe_batch4_v03_v10.py v10 \
  --iris-bin "$CARGO_TARGET_DIR/debug/iris" \
  --desktop-test "$DESKTOP_TEST" \
  --pdf-worker "$CARGO_TARGET_DIR/debug/iris-pdf-worker" \
  --packages-dir "$packages_dir"
```

**Windows Vicon 复验**（使用同一修订编译的普通版 `iris.exe`、桌面测试程序、`iris-pdf-worker.exe` 与复制的 `$packages_dir`，按需传入 `--mpv-lib-dir` 与可选 `--external-package`）：

```powershell
python -B scripts/probe_batch4_webdav_v02.py verify-webdav `
  --iris-bin <iris.exe> `
  --desktop-test <iris-test.exe> `
  --pdf-worker <iris-pdf-worker.exe> `
  --packages-dir <COPIED_DIR> `
  --mpv-lib-dir <MPV_LIB_DIR> `
  --webdav-package <iris.webdav-v0.0.14.irisplugin> `
  --windows-uia
python -B scripts/probe_batch4_v03_v10.py v10 `
  --iris-bin <iris.exe> `
  --desktop-test <iris-test.exe> `
  --pdf-worker <iris-pdf-worker.exe> `
  --packages-dir <COPIED_DIR> `
  --mpv-lib-dir <MPV_LIB_DIR> `
  --windows-uia
```

Windows 的 `verify-webdav --windows-uia` 可另传 `--dev-source-bin <开发版路径>` 检查开发资料的第三方来源安装。`--iris-bin` 仍传普通版。无界面回环通过隔离的第三方测试命名空间安装、启用和授权脚本，原候选保持不变。人工 NAS、来源签批与 UIA 另测。

**验证边界与未覆盖项说明**：
- **独立 Agent 外部作者净室挑战 ≠ 真实第三方社区作者独立交付**：使用 `freeze-handoff` / `verify-frozen` 仅向隔离 Agent 提供五项冻结公开输入（零宿主内部源码），可尽早检验公开 SDK、CLI、参考文档与冻结宿主的自洽性，但不能替代由真实独立第三方社区作者在仓外独立完成的 [M3-2j](ACCEPTANCE.md#m3-2j) 正式签收。
- **本机回环认证 WebDAV 探针 ≠ 物理 NAS 实测**：`probe_batch4_webdav_v02.py` 证明真实 HTTP Basic / RFC 7616 Digest 报文与零泄漏/即时撤权路径在可控回环服务上通过；真实局域网/公网 HTTPS、物理 NAS（如 Synology / TrueNAS / Nextcloud / nginx / Apache WebDAV）互操作与系统证书链仍须单独实机复验。
- **Linux 尚未在本地验证**：Linux X11 / Wayland 会话下的认证 WebDAV、`iris-pdf-worker`（Landlock / seccomp-bpf）、V03/V10 探针与 AT-SPI / Orca 实窗仍待独立 Linux 环境补测。

#### 平台与动图复验

在已核实提交的干净工作树执行 `python3 -B tests/probes/platform/run.py --plan`，按实际平台用 `--target` 采集，报告放在仓库外。开发机配置不能证明最低支持版本和最老机型。

Windows 普通构建运行 `python -B scripts/probe_animation_uia.py --bin target/debug/iris.exe`。用合成动图同时核对可访问的控件和前台窗口内的实际颜色，覆盖暂停、继续、换片和旧节点退役。另用开发构建运行 `python -B scripts/probe_windows_uia.py --bin target/debug/iris.exe --local-accessibility`，核对游客诊断、离线审核与返回焦点。UIA 结果不替代实际读屏。

在空闲、可见的 Windows 桌面，从仓库根目录对普通构建运行 `python -B scripts/probe_slideshow_uia.py --bin target/debug/iris.exe`。使用同一桌面时不要切换窗口或遮挡画面。探针在临时资料中生成四张纯色图片和一段无声视频。标记第 1 至第 4 项，核对自动跳过视频、暂停后更改间隔、继续、手动回绕后重新计时和停止后的普通翻页。每次取色只读取自启前台窗口内已核验的一个点，画面被遮挡、焦点丢失或权限失效时中止。

### 选择检查范围

当前工作流、GitHub 事件、权限与重跑限制见[仓库自动化](AUTOMATION.md)。任务编号、链接及状态由[文档离线检查](GOVERNANCE.md#本地检查)核对。下列测试分层描述后续实现目标。

本地和 CI 共用范围判定、测试驱动和报告格式。记录判定依据、选中及排除的测试和原因，防止一个过滤条件误删所有用例。

- **开发时**先做最小复现，固定独立预期。修改后重放同一输入，再查直接受影响的模块和反向依赖。修复缺陷时保留旧失败与新通过的两份证据。
- **合并前**按目标平台和实际特性解析依赖图，覆盖直接依赖、传递依赖、生成物、测试与发行配置。公共契约变化、基准缺失或影响范围不明时全量检查。工具链或检查器本身改变时，先跑它们的正反样例。
- **夜间**增加随机交错、长时播放、资源回收、真实窗口和跨平台回放。保留失败种子与最小复现。重试成功不抹掉原失败，必须说明原因及仍缺的证据。
- **发行前**对同一候选提交的各目标最终文件按摘要逐个验证。覆盖三桌面、受支持社区真实包、旧资料只读导入、升级与断电恢复。缺少硬件和未跑的必需路径不能签收。交付步骤见[发行规范](RELEASE.md)。

### 检查器也要接受测试

沿用[主线双窗反向对照](https://github.com/Alpenl/iris/blob/a0453e73/docs/TESTING.md#L458-L474)的思路，在隔离夹具里只改变一个条件。正常输入应通过，反例必须在指定检查点失败并报告预期原因。编译器提前报错、测试零命中、缺少工具、超时或输出不完整都不能替代预期失败。反例不得进入正式构建。

| 检查对象 | 可复现的反例和独立观察 |
| --- | --- |
| [架构边界](ARCHITECTURE.md) | 构造禁止的传递依赖、模块环或未登记线程。要求报告目标、特性和实际依赖路径或调用位置。另查渲染中写状态、前台阻塞和越权写入。类型和可见性可以约束写入口，业务归属仍需人工审查。 |
| [公共契约](PLUGINS.md) | 重新生成 Rust、TS、清单约束与参考文档并检查差异。故意提高无关示例最低版本、移除可选能力或破坏旧包行为。分别验证最低宿主、原样已发包、源码构建、实际执行、更新与授权。不得靠删除失败包放行。 |
| 并发与生命周期 | 故意只按媒体 ID 接收结束事件，重放下节的回切场景。另故意保留一个实体，检查关闭后仍存活的对象与所属窗口。任务、订阅、外部进程、解码器、纹理和句柄各有单独观测。 |
| 视觉与辅助功能 | 移除按钮可访问名称、遮挡可点击区域或改变焦点归还位置。检查语义树、实际命中与键盘序列。截图相同不能覆盖这些失败。 |
| [资料与隐私](PRIVACY.md) | 用损坏的副本、被撤销的句柄、过期登录回调和迟到同步结果检查磁盘及接收端。分别断言授权决定、实际传输、写回和剩余资源。权限扩大、跨资料写入、撤销后新交付及发行包开放测试权限均阻止合并。 |
| 安装与恢复 | 在测试目录使用损坏的包、失配的差分基线和受控写入中断。检查最终产物摘要、实际启动版本、新旧资料和用户作品。签名不可信必须停止，用户取消后不能自动改为下载完整包。 |

### 扩展架构早期验证

M0-6a 至 M0-6h 按最小插件宿主、通用内容、隔离进程和可选网页视图共用环境。前五项覆盖以下七个样本，后三项复用它们验证组合行为。一次运行可供多项引用，逐项列出输入、版本、失败对照、真实与模拟边界、证据和结论。

M0-6a/b/c/f/g/h 在通用环境验证协议和状态，按风险增加真机、真实媒体或受控网络，另记目标选择依据。例如焦点用实窗，换轨用带标记的媒体。M0-6d 按[实际依赖](PRODUCT.md#桌面首发与独立启用)独立调查，在有代表性的高风险目标实测。M0-6e 保留三端真实子进程验证。正式功能仍按对应任务的全部适用环境复验。原型不得成为产品的并行协议或专用分支。

| 最小样本 | 成功与反例 |
| --- | --- |
| 纯配置工作区 | 组合已有命令和布局，不启动脚本引擎。移除来源后仍可退出并恢复默认布局。 |
| 单文件 JS | 扫描时无执行，触发一次才激活。撤权并关闭后，迟到回调不得修改新视图。 |
| 轻量 JSX | 与配置生成相同的语义控件。删掉按钮名称时检查应失败，单看截图无法发现。 |
| Wasm 计算 | 输入合成片段，核对输出。超限或取消时能停止计算，回收句柄并继续播放。 |
| WebDAV 打开 PDF | 受控测试源列出文件，宿主匹配查看器。增删查看器无需修改来源，拒绝目录权限后不能多读相邻文件。[协议对照](../scripts/test_webdav_probe.py)单独复现冻结版过滤。 |
| 自包含 GLB | 在目标环境试验隔离 WebView、模型旋转、外部纹理授权、撤权和缺环境。若不可行，须能复现原因、验证关闭路径与原生播放并记录风险，不能据此宣称能力通过。 |
| 原生转换组件 | 三端以真实子进程运行最小转换样本。只交付获准输入并限制输出，测试禁网、拒绝越界读取、超时、取消、异常退出和资源回收。 |

[M3-2c](ACCEPTANCE.md#m3-2c) 无转换器时实测离线 PDF、缺失提示、返回路径及原件完整。M0-6e 同时提交[是否纳入 PPTX 的依据](PRODUCT.md#桌面首发与独立启用)。纳入时依 [M3-2f](ACCEPTANCE.md#m3-2f) 使用真实转换组件，核对受信来源、版本、签名、离线依赖、隔离、实际出页、取消、升级和撤销，再用 [M3-2h](ACCEPTANCE.md#m3-2h) 核对离线交付。模拟服务不能代替三端实装。延期或移除组件后，PDF 仍可读，旧任务、进程和临时文件不能残留。

### 组合验证与独立作者挑战

以下三项先验证会影响公开契约的行为。模拟可控故障后，正式实现仍需在实际宿主复验。

| 对应任务 | 操作与故障 | 必须观察的结果 |
| --- | --- | --- |
| [M0-6f](ACCEPTANCE.md#m0-6f) 定位与列表 | 用合成信息流、图库或目录重放重复内容、顶部插入、分页重叠、旧页迟到和焦点行删除。让首行图片迟到并撑高，核对首行与下一行位置。令引文在换字号后恰好起于软换行，按首字坐标反查原文，再换查看器与内容修订。 | 只绘制可见和有限预取范围。原对象、滚动位置、选择和读屏焦点可解释。重复行可区分，恢复失配提示候选，不静默覆盖原书签。 |
| [M0-6g](ACCEPTANCE.md#m0-6g) 关联文件与续期 | 经 WebDAV 打开带配套文件的资源。拒绝相邻文件、模拟循环引用。在枚举途中和部分复核后分别替换等长纹理，另测缺少集合版本依据。两个读者共享读取时令地址失效，再关一窗、切账号或让来源等待同一操作。 | 只交付获准且可确认同版的子资源。关闭唯一获准读取某项的视图后，该项临时缓存和等待均释放，另一读者继续读取自己有权使用的项。换账号或修订不匹配时不混读。不传凭据、不递归调用、不无限等待。 |
| [M0-6h](ACCEPTANCE.md#m0-6h) 媒体时间与轨道 | 给带已知标记、非零起点、变帧率和断段的媒体做分析。换轨、定位、重开，重排轨道序号并投递旧结果。 | 以独立时间表核对显示、字幕、摘录和导出区间。序号变化不串轨，过期预览不生效，无法确认映射时明示缺口。 |

**[M3-2j 独立作者挑战](ACCEPTANCE.md#m3-2j)。** 按[旧包交接](PLUGINS.md#首次切换的旧包交接)分别保管旧原包、M0 受控来源和完成交接的 Next 来源。用后者先验证已授权的未知格式文件也可列举。封存宿主、公开 SDK、作者工具、公开参考和该 WebDAV 包的版本与摘要，再指定一个样板未覆盖的内容或操作。可让未参与宿主实现的作者在干净环境中，为网盘内一种新格式实现带定位的查看器。只提供公开资料、合成输入和已声明工具，不提供主仓、内部接口或专门绑定。

1. 作者自行创建、静态检查、测试、打包。记录用时、遇到的阻碍、需要的答疑及实际依赖。复核者在另一干净环境用同一发行包验证。
2. 在固定宿主中先确认来源能列出该资源，新增插件后实测打开、定位、撤权、关闭、重新启用与卸载。核对既有来源和宿主仍可用，用户作品仍可导出。
3. 对比前后摘要与调用记录。若必须改宿主、SDK 或来源，调用未公开接口、扩大无关权限或依赖私下补充的关键协议，保留失败。修正契约或文档后重新冻结，再用另一项未适配样本复试。
4. 交付与演练须严格区分三类证据边界：使用 [probe_batch4_webdav_v02.py](../scripts/probe_batch4_webdav_v02.py)（`freeze-handoff` / `verify-frozen` / `verify-webdav`）发起的**独立 Agent 净室挑战**仅检验冻结公开输入完备性，不能替代**真实第三方社区作者**独立构建交付；本机回环 Basic/Digest 服务不能替代**物理 NAS / 真实公网 HTTPS WebDAV** 实测；未在本机运行的平台（如当前本地尚未验证的 Linux X11/Wayland）一律标明待验。

[M3-2e](ACCEPTANCE.md#m3-2e) 使用原生合成信息流验证附件、媒体键和会话恢复。无网页环境时也要通过独立作者挑战。[M3-2m](ACCEPTANCE.md#m3-2m) 先复核 M0-6d 的证据，解决已知阻碍后再验正式网页能力。三端实测 GLB 旋转、键盘和读屏、外部纹理拒绝、导航回收、撤权与缺环境降级，Linux 两种会话分开取证。

**其他独立启用项。** [M3-2k](ACCEPTANCE.md#m3-2k) 用大图分块或大型模型验证受信组件、缓冲回收、低配回退、跨屏和设备丢失，对照 GPUI 及已启用的其他呈现路径。[M3-2l](ACCEPTANCE.md#m3-2l) 实测双路视频及带已知时间标记的 C3D 动作捕捉序列与 RGB 视频。注入偏移、漂移、暂停、跳转、跟随端断段与退出，检查主播放独立、对齐误差可测、失配明确。两项分别按[性能规范](PERFORMANCE.md#扩展场景的观测)取证，未启用时保持待验。

先执行 `cargo test --locked -p iris-media --test photo_tiles -- --nocapture --test-threads=1`，再运行 `python3 -B scripts/probe_photo_tiles.py -v`。用同一 16384×256 BMP 比较普通预览与受限进程的原尺寸分块。核对每行交付、换件、撤权、回收和模拟的跨屏与设备丢失。实屏与 GPU 性能另测。

[双路同步](../tests/probes/sync_group/README.md)用 `python3 -B tests/probes/sync_group/generate.py` 复核两路视频和骨架采样，再用 `cargo test --locked --offline -p iris-media --test sync_group -- --nocapture` 读取实际画面时间，检验起始偏移、独立倍速、重对齐、缺口和提前结束。独立测试进程隔开其他解码用例的并发负载，不接管普通桌面的媒体键和历史。

在 macOS 上排查调度抖动时，可先用 `cargo test --locked --offline -p iris-media --test sync_group --no-run` 定位本次测试程序，在同一台设备上分别运行 `"$TEST_BIN" --nocapture` 与 `taskpolicy -c utility "$TEST_BIN" --nocapture`。只限制这次测试的子进程。对照单路画面标记、视频输出和解码丢帧数，再看双路每次实际输出与偏差。800 至 1200 毫秒稳定段的每个新主画面都须满足 ±50 毫秒，逐行核对 `frames`、`timing` 和 `back_stamps_ms`。再检查 `presentation_drift_ms`，要求两项均可呈现，骨架相对主画面不超过 ±5 毫秒且关节一致。独立会话时钟的原始读数另存。运行 `cargo test --locked -p iris-media --lib follower::tests` 可单独复核主钟仍在 960 毫秒而实际画面已到 1040 毫秒、跟随端两张画面共用一次位置通知等情形。整进程暂停会同时停住两路时钟，不能代表两路各自调度。暂停逐帧、正常实时、受限调度三组结果分列，保留失败样本。

### 从用户操作到确定性回放

使用临时资料、合成或获准的输入、隔离测试身份、可控时钟和模拟媒体、网络与存储。测试端单独保存期望值，不能调用被测逻辑重新算出预期。模拟用例记录随机种子、时钟推进、操作与回调次序、窗口、会话、任务及请求代次。只记录种子可能遗漏实际投递顺序。

1. 同一窗口打开 A、切到 B、再打开 A。另一窗口修改偏好后，投递第一次 A 的结束事件。核对新 A 的播放位置、队列及另一窗口保存的偏好。旧回调不能使队列多前进一步或回退新设置。
2. 播放音乐，打开 PDF 并撤销查看器权限。若启用 GLB，再用旋转模型复验。核对主会话继续播放且队列未改，焦点正确返回，未获准的外部资源没有被读取，相关进程与句柄已释放。
3. 关闭全部插件，断网重启并依次打开本地视频、音频和图片。检查 JS、Wasm、WebView 和文档服务均未启动。仅凭屏幕上没有插件界面无法判断是否加载。
4. A 播音乐，B 随后播视频，C 只阅读文档。系统暂停键应只作用于 B。恢复 B 后关闭它，下一次媒体键回到仍在播放的 A。另测互斥与静音预览。两窗同片时，在 B 从一小时处主动回看第五分钟，再让 A 迟到保存并关窗，核对[续播位置](ARCHITECTURE.md#系统媒体键与续播位置)。
5. 导入带图片、字幕摘录、转写引用和时间链接的旧笔记，停用插件后查历史、编辑、导出、重启，再从新位置读取作品。故意移走一张图片，检查缺失提示和原始引用，确认不会以同名附件误配。

复用原生绑定、图片处理、媒体配方和平台合成前，先验证各自输入限制、资源生命周期、版本及许可。迁移状态机、账号和诊断时保留原有错误保护与脱敏反例，在新的会话和资料边界重跑。可从[行为回放](https://github.com/Alpenl/iris/blob/a0453e73/scripts/behavior_walk.py)、[显示器走查](https://github.com/Alpenl/iris/blob/a0453e73/scripts/display_walk.py)、[真实插件校验](https://github.com/Alpenl/iris/blob/a0453e73/scripts/release/community_plugins.py)和[上一版更新器测试](https://github.com/Alpenl/iris/blob/a0453e73/scripts/release/verify_upgrade.py)提取输入与观察点。协议验证之后仍须实装和启动。

### 实窗、读屏和性能

M0 用隔离的主线与重写工作树分别取证。Windows 和 macOS 固定主线程序、素材、字体、窗口、缩放与输入次序。Linux 按[界面验证顺序](UI-CONTROLS.md#ui-gallery-与分阶段验证)分别为 Wayland 和 X11 建立最小窗口首样，在 M1、M2 随功能补齐人工审定样本。[既有中英文截图](https://github.com/Alpenl/iris/tree/a0453e73/docs/images)只作风格参考。更新基准需保留前后差异、说明原因并经审查，禁止自动覆盖。

- 比较空窗、视频、全屏、侧栏、命令面板、照片、音频、设置、窄窗和浮动窗口。关注橙色时间轴、紧凑排布、逻辑尺寸与原生画面遮挡。补查 824 逻辑像素宽窗口、398 集目录、中文输入、跨屏和大字体。
- 分别记录截图、控件几何、焦点路径、语义树和实际呈现。Windows 验证 UIA，分别用 Narrator 和 NVDA 复验。macOS 验证 AX 与 VoiceOver，Linux 验证 AT-SPI 与 Orca。键盘、输入法、原生合成和实际朗读须在相应桌面环境复验。
- 按[性能测量与判定](PERFORMANCE.md)固定机器及构建条件、负载、样本量、噪声与复测规则。单列后端就绪、帧回调和屏幕可见首帧。关闭全部插件、安装百个未激活插件、反复启停及重负载分别测量。崩溃、丢数据、越权、持续泄漏或无法恢复直接阻止签收。

#### 同机重拍旧端十个场景

Windows 和 macOS 各自在隔离的桌面上重拍。每次只截目标应用窗口，保留原件，另存同样范围、无阴影、不缩放的 sRGB 8 位 RGB PNG 供[离线回放](../tests/probes/visual_replay/run.py)。可在采集机用 [capture_srgb](../scripts/photo_frames.py) 转换颜色，再用 [encode_rgb_png](../scripts/plugin_ui_codecs.py) 无损编码，不带透明通道或额外元数据。单张上限 16,777,216 像素和 64 MiB。使用合成素材，截图和清单留在仓外。

每次使用单独的目录，放置 `shots.json` 与十个按场景名命名的 `.png` 文件。清单为 JSON 对象，按实际采集记录填写。摘要均为小写十六进制 SHA-256。

- `schema` 为 `iris.visual-replay/1`，`run_id` 为每次拍摄独立的 32 位十六进制标识。`platform` 为 `windows` 或 `macos`，`capture` 为 `own-window`。
- `source_commit`、`version`、`binary_sha256` 记录完整提交、版本及实际程序摘要。首组对应[冻结源码](DEVELOPMENT.md#旧端封存)。`host_sha256`、`fonts_sha256`、`media_sha256`、`steps_sha256` 分别对应同机环境、字体、测试素材和有序操作记录。环境需区分机器、系统、屏幕、语言、主题和截图方式，保留脱敏原始记录供复核。
- `scenes` 的十个键依次对应上文场景，使用 `empty video fullscreen sidebar palette photo audio settings narrow floating`。每项含 `window`（主窗用 `main`，独立窗口用场景名）、`logical_size`（逻辑宽高整数数组，窄窗宽 824）、`scale_percent`（整数百分比）和 `png_sha256`。图片宽高按逻辑尺寸乘倍率后逐轴四舍五入。

```sh
python3 -B tests/probes/visual_replay/run.py "$reference" "$replay"
python3 -B tests/probes/visual_replay/run.py "$reference" "$candidate" --candidate "$commit" "$version" "$binary_sha256"
```

首条要求两次使用同一旧端程序。第二条对照另行核实的候选提交、版本和程序，允许两端版本号相同。退出码 0 表示逐像素相同，1 表示有差异，2 表示缺项或不可比。报告给出两份清单摘要、各场景变化像素数、最大通道差和外接矩形。`hotspots_px` 按变化数列出最多五块 64×64 区域，每项为左、上、右、下及变化数。坐标以窗口左上角为原点，单位为物理像素，不含右边和下边。工具不证明清单来源，不改写截图。差异、截图真实性、焦点、读屏和新基准仍需人工复核。离线反例用 `python3 -B tests/probes/visual_replay/test_run.py` 复跑。

### Zed 源码对照与适用范围

以下是选取测试方法时参考的固定版本。上游通过不代表 Iris 已覆盖同一行为。

- [依赖约束](https://github.com/zed-industries/zed/blob/a83ce671/tooling/xtask/src/tasks/package_conformity.rs#L14-L68)与[项目专用 lint](https://github.com/zed-industries/zed/blob/a83ce671/tooling/lints/README.md#L24-L31)用于识别可明确判断的错误。先评估误报和工具链成本，不把文件长度或主观风格设为发布条件。
- [按影响选测](https://github.com/zed-industries/zed/blob/a83ce671/.github/workflows/run_tests.yml#L75-L112)与[生成文件检查](https://github.com/zed-industries/zed/blob/a83ce671/.github/workflows/run_tests.yml#L820-L832)提供 CI 范围参考。[Wasm 接口范围](https://github.com/zed-industries/zed/blob/a83ce671/crates/extension_host/src/wasm_host/wit.rs#L52-L104)提示需分别验证稳定和开发能力。
- [取消上一次请求](https://github.com/zed-industries/zed/blob/a83ce671/crates/client/src/client.rs#L2261-L2303)、[随机场景](https://github.com/zed-industries/zed/blob/a83ce671/crates/collab/tests/integration/random_project_collaboration_tests.rs#L36-L43)及[操作序列回放](https://github.com/zed-industries/zed/blob/a83ce671/crates/collab/tests/integration/randomized_test_helpers.rs#L256-L334)用于设计异步回归。除结果外，还要验证旧任务确实结束。
- [Zed 锁定的 GPUI](https://github.com/zed-industries/zed/blob/a83ce671/Cargo.toml#L508)有[实体检查](https://github.com/zed-industries/gpui/blob/ae352876787d0f3ec39592b7ba8fc6186eb4700e/crates/gpui/src/app.rs#L1351-L1386)和[构建开关](https://github.com/zed-industries/gpui/blob/ae352876787d0f3ec39592b7ba8fc6186eb4700e/crates/gpui/build.rs#L16-L26)。[Iris 基准的 GPUI 0.3.0](https://github.com/Alpenl/iris/blob/a0453e73/Cargo.toml#L18)作为依赖只开 `test-support` 时泄漏断言为空操作。专项构建须开启 `GPUI_LEAK_DETECTION=1` 或 `leak-detection`，使用 `leak_detector_snapshot` 和 `assert_no_new_leaks`，以故意泄漏的反例确认检测生效。更换版本后重新核对。
- [UI 审查清单](https://github.com/zed-industries/zed/blob/a83ce671/docs/src/development/ui-checklist.md)和[渲染基准](https://github.com/zed-industries/zed/blob/a83ce671/crates/benchmarks/benches/editor_render.rs#L69-L99)分别对应人工体验审查和局部性能测量。系统读屏、原生视频合成与窗口交互另取证。

### 记录结果

每份证据注明任务编号、适用的功能组号、测试名、输入与摘要、实际命令、期望、实测、平台、提交、产物摘要、结论和复现路径。并发失败附操作序列与差异。标明无头模拟、实窗合成输入、真实设备或发行文件验证的边界。只共享经审查的合成样本和脱敏报告，禁止提交个人媒体、凭据和真实资料。

单项测试结论区分通过、失败、缺少环境和经审查的不适用。缺少环境说明具体阻碍和待补项目。不适用需写明适用范围及审查依据。汇总各平台与场景证据后的验收状态只在[验收表](ACCEPTANCE.md)维护。

---

### 控件故障和输入延迟

使用普通桌面的独立测试会话和开发版程序。对每个可用平台替换下例会话名，Windows 可执行文件带 `.exe`。控件检查支持 `windows`、`macos`、`linux-x11` 与 `linux-wayland`。测量命令仅用于 Windows 和 Linux 的单窗原生探针。保持样本和输出目录相互隔离。

Windows 开发版的控件和延迟测试都选 `--session windows`。在 PowerShell 中先将 `$fresh` 设为新建的空目录。Linux 控件测试自建会话，延迟采集需在对应的 X11 或 Wayland 会话中运行，不能追加 `--weston`。`capture` 和 `verify` 仅在检出注入的延迟时返回 0。

```sh
cargo build --locked -p iris --features devtools --bin iris --example ui_gallery
python3 -B tests/probes/gallery_faults/run.py --session linux-x11 --bin target/debug/examples/ui_gallery
fresh="$(mktemp -d)" || exit 2
python3 -B scripts/bench_video_interaction.py capture --session linux-x11 --bin target/debug/iris --pairs 2 --delay-ms 250 --output "$fresh/seek.json"
python3 -B scripts/bench_video_interaction.py verify "$fresh/seek.json"
```

Windows 的 GPUI 示例和播放器均需内嵌第六版系统控件清单。云端先运行 `cargo run --locked -p iris --features devtools --example ui_gallery -- --help` 检查可执行文件能加载并进入命令行。随后在可见会话运行完整六窗检查。

逐对检查实体未释放、名称缺失和过期回调各自被检出，正常对照通过，六窗全部回收。对暂停视频记录方向键输入、命令回执和变色帧。两组仅供检查工具链，少于 30 组不作性能判断。保留同次程序、环境和原始样本，不能代替物理输入、平台读屏或正式基线。

### 资料占用、恢复与重联

用隔离资料测试普通版和开发版。运行 `cargo test --locked -p iris --bin iris startup::forward:: -- --nocapture` 和 `cargo test --locked -p iris --bin iris startup::safe::`。Windows 交互桌面需看到双进程通信完成的记录，非交互环境单独记录覆盖范围。对照两个真实进程投递、无文件启动、另一资料与失效锁。打开文件后继续核对窗口内容和播放。不要将通信确认计作解码通过。

在 Windows 可见桌面上运行 `python -B scripts/probe_recovery_uia.py --bin <普通版可执行文件>`。脚本用新建的测试资料触发两次首窗前配置解析失败。分别检查退出、安全模式、普通重试和重开。在安全窗口暂停并定位，通过命令面板停用缺失包的测试选择，再隔离损坏偏好与截断的布局，核对原件、作品、身份和失败计数。另观察写回失败提示。资料库在断开前后分别核对收藏、失联筛选、焦点、旧按钮失效、目录授权与重联后播放。使用仅由测试创建的文件，保留独立副本比对。

## 主线测试与历史记录

下文按原日期、提交和平台保留既有记录。历史命令需要对应的代码及依赖，当前运行入口以[开发手册](DEVELOPMENT.md)为准。

## 2026-12-27 键位、确认和窗口归属（#473 第三、四阶段）

[动作目录](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/catalog.rs) 有 100 项。[逐项预期](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions/catalog_tests.rs) 覆盖原评审的 97 项及后来加入的 `next_highlight`、`play_highlights`、`note_highlight`。按动作 ID 对照，不依赖目录行号。四套方案分别检查空闲、视频、音频、图片和文档下的有效绑定、提示与触发方式。仅限媒体的按键另查弹层与输入焦点。动图、无效媒体、插件状态与连续按键还有单独的操作检查。

### #476 跨动作场景 01–19

| 编号 | 操作 | 结论与证据 |
|---|---|---|
| 01 | 视频下一帧改为空格 | `frame_forward_space` 覆盖重置和重新读取。实窗视频前进 0.25 秒，音频仍可播放和暂停，图片翻到第二张。 |
| 02 | 打开设置追加空格 | 实窗显示暂停和图片主操作两项影响，取消保持原文件，确认后只新增目标键。兄弟窗改变影响清单时，`shortcut_confirmation_rechecks_all_space_owners` 要求再确认。插件命令和预设走相同计算。 |
| 03 | 录制、导入、重置 | 同一局部占用得到一致结果，重置恢复默认，主动解绑不复活。显式键无法局部转移时先列出整键损失。手写配置中无法裁决的交集暂停，原记录可重新编辑。解析失败保护原件。 |
| 04 | 平台保留键 | 录制不得覆盖系统入口，导入后受同一平台限制。平台参数用例与实际操作系统验收分开记录。 |
| 05 | Z 临时查看 | 实窗放大后按住、松开，原视图恢复。命令面板不提供需要松手的临时操作。 |
| 06 | 播放时置顶 | 右键菜单按置顶模式说明下一次操作。仅“始终置顶”显示取消。播放时临时置顶不会被误标成永久置顶。 |
| 07 | 投屏控制窗 | `presenter_nav` 核对完整修饰键、四套方案、自定义键与附加键。控制窗仅执行支持的绑定，双屏硬件另验。 |
| 08 | 动图轮播时按空格 | 实窗第一次停止轮播，按住不再暂停动图，松开再按才暂停动图。动画按钮仅在按键执行相同操作时显示该提示。 |
| 09 | 底栏、更多菜单、预设选择 | 逐处检查入口。仅打开选择列表时不把轮换、加减或恢复操作标作同一快捷键。 |
| 10 | 改键后短按和长按 | 实窗短按 D 快进一次，长按临时加速至 3 倍，失焦恢复 1 倍。Shift+D 单独加速，先松修饰键仍能结束。 |
| 11 | 截图、视频调窗和指定屏幕 | `palette_rechecks_hold_only_commands_media_targets_and_displays` 检查平台、显示数量、媒体和窗口能力。执行时再次核对。插件重装、媒体替换或列表重排后，菜单按原选择定位，找不到原目标则放弃执行。见 `palette_cursor_tracks_the_command` 和 `plugin_rows_follow_the_live_binding`。 |
| 12 | 上一项和下一项 | 根据当前播放队列、照片筛选和来源选择目标。不把所有不可前进情况写成“只有一项”。实窗另查评分筛选、坏图后翻页。 |
| 13 | 解绑普通键 | 固定入口单独列出。`fixed_shortcuts_survive_unbinding` 核对详情、命令面板和 macOS 退出等固定入口，避免重复注册。 |
| 14 | 评分后自动前进 | 基线实窗给 A 评四星后，按住会继续标记 B。回归检查在 B 收到重复按下和松手后，只改 A。清分、淘汰和删除按单次触发验证。 |
| 15 | A 正常、B 损坏、C 正常 | 实窗在 B 依次尝试评分、淘汰、收藏、旋转和删除，原文件和标记不变，继续翻到 C。截图检查失败选择的能力限制。 |
| 16 | 编辑器、表单、录制和弹层 | 实窗检查菜单返回、录制不触发暂停、编辑器保存、分离窗空格和退格。控件和模态层的按键优先级另由焦点契约验证。 |
| 17 | 连续调速与临时倍速 | 只在匹配的松键或失焦等取消条件下结束。实窗加速时松开 K 仍为 3 倍。手动设置接管和切换媒体另查播放控制用例。 |
| 18 | 音频字幕 | 保持现有能力。切轨、偏移增减与归零、加载字幕五项快捷动作和逐句定位仅视频可用。音频保留已有控件，隐藏不可用快捷键。 |
| 19 | 打开图库 | 保留分层返回。实窗 Shift+G 打开，重复按仍在网格，方向键选中第二项，Enter 打开，第一次 Esc 返回原项，第二次退出。 |

### #477–#479 交叉流程

- **预设 S09**。用同一个本地虚拟音频示例的两个安装生成暂停中的 PCM 播放。A 按 F8 后取消，预设和磁盘不变。再次触发，B 新开第二路。旧确认在基线上直接提交。修复后显示两路，按住回车不能越过新提示，B 保持暂停。仅调整 B 的窗口大小后再次确认，两窗的活动来源均归零，磁盘保存新预设。四窗模型另查中途替换条目、重开同一地址和无关本地队列，插件主动请求不能授权中断。
- **面板尺寸**。宽 900，左中右 258、300、342，向左拖 1 变为 257、301、342。切窗、Esc、回到起点或缩放窗口都会撤销预览。放宽至 1200 后为 342、516、342。有效松手后则为 257、601、342，右侧镜像相同。左右两次均检查了外窗原点 (95, 58)、高度 640 和播放器焦点。全屏时画面铺满 1470×923，退出后 1200×640 和两侧宽度恢复。另查四边停靠、浮动、480×320 窄窗切换标签及两个独立窗重新停靠。布局测试还检查双向拖动、临时合并、扩展列、损坏文件和预检后替换原件。
- **输入 S11、S12**。在分离的 WebDAV 表单输入两个字符，主窗 Tab 隐藏侧栏，基线丢失子窗草稿。修复后激活子窗无需再点输入框，空格、退格后依次为 3、2 个字符。主窗未执行暂停，关闭子窗后视口恢复输入。
- **文档 S18**。`document_save_receipt` 和 `document_queued_save` 按指定顺序投递回执，旧成功只确认已发送的修订。实窗中先写入 a，外部改文件后再输入 b，保存失败保留外部内容和新草稿。恢复原文件后重试，得到 ab。
- **插件导航 S13、S17**。`model::tests::workbench_navigation` 截留已抵达宿主的 Wasm 回执，再退出、切换、重装或重试，旧结果不接管新页，新请求能完成。实窗用 780×400 窗口滚动到第二个系列，基线返回时丢失滚动位置，回车进了全屏。修复后焦点回到第二项，返回前后的滚动偏移都是 214，前进历史仍持有详情访问。第一次回车重新打开 1000 条的系列，另一窗口仍为 397 条。新分支不保留已丢弃的旧详情访问。

### #473 合并后复验

修复基于 `25f56e70`。最初复现用 `20211982`，两者之间只有说明文档和官方插件恢复索引的差异。以下两条复用下方实窗脚本，在 macOS 27.3.1 Apple 芯片上使用临时配置、Iris 0.0.64 开发程序与 GPUI 合成输入。

- **#476 冷启动**。`--shortcut-scope` 让影院预设和未安装的插件命令在配置中同时绑定空格。原先启动后空格无人响应。修复后首次按键切到影院，关窗后 `active_preset` 为 `cinema`，键位文件逐字节不变。另用 `overlapping_dynamic_shortcuts` 核对主键与附加键在两项都可用、只有一项可用及都不可用时的派发。
- **#479 嵌套目录**。`--catalog-navigation` 用原虚拟音频示例和在首页外增加一层 `Pages` 的副本分别检查两窗。原先嵌套页返回后第一下回车会进入全屏。修复后按原始 840×700 尺寸复测，回车重新打开系列。两种布局在 780×400 窗口都回到第二项，分别保持 214 和 248 的滚动偏移。回车重新打开 1,000 项的系列，另一窗仍为 397 项。`nested_catalog_back_restores_only_the_visible_originating_row` 另查前进、放弃旧分支和子页已切走时的焦点。最后移除子页和父层详情的历史引用，原访问随即释放。

### 本轮实测范围

- 基线 `abc6cda4`，整合代码 `b66c9350`，外窗位置断言 `c8c4bfbc`。Iris 0.0.63 源码，macOS 27.3.1 Apple 芯片，Rust 1.100.0，Python 3.12。整合后复核了两种关窗顺序、跨窗偏好、备份重启、表单焦点、改键、播放中切换预设、图片操作、插件目录和文档关闭。各自使用临时配置和本地素材。
- Rust 工作区合计 2,617 项通过，24 项按现有配置忽略。磁盘空间不足中断了更新器和文档测试。腾出空间后，原工作区测试程序中的 4 个失败用例、更新器 54 项及文档测试都通过，统计不重复计数。项目检查通过，含官方插件校验和 28 组 Python 测试（468 项通过，1 项仅 Windows 运行）。格式与严格 Clippy 通过。
- 同步主线 `e013f555`（v0.0.64）后，在 `20211982` 复核了同一批工作台文件涉及的音频分析、播放来源和导航逻辑。14 项针对性测试、格式和严格 Clippy 通过。用新编译的程序重测双窗预设确认与目录返回，确认范围从一路变为两路，目录滚动偏移从 214 恢复到 214。上述工作区总数取自同步前，复验单独记录。
- 实窗使用 GPUI 合成按键、按住、鼠标及焦点事件。组合输入与缩放变化另有状态测试。未在 Windows x64、macOS Intel、实体双屏或跨屏 DPI 环境验收，也未操作物理键鼠或系统中文输入法。

### 复验入口

在可显示窗口的桌面用 Python 3.11 或更新版本依次运行。示例使用本地合成音频，脚本在临时配置中操作，通过实际绘制的控件和 GPUI 事件检查结果。测试不需要真实账号。Windows 将可执行文件路径改为 `target/debug/iris.exe`，按下文设置 mpv 环境。

```sh
cargo build --locked -p iris --features devtools
python3 -B scripts/build-example-plugins.py --output target/473-examples
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --shared-preferences
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --shortcut-scope
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --shortcut-actions
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --shortcut-photos
python3 -B scripts/test-photo-culling.py --bin target/debug/iris
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --preset-guard target/473-examples/example.virtual-audio.irisplugin
python3 -B scripts/test-panel-windows.py --bin target/debug/iris --examples target/473-examples
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --inline-focus
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --catalog-navigation target/473-examples/example.virtual-audio.irisplugin
```

## 2026-12-27 从用户操作定位跨模块回归（#473 第一、二阶段）

先找要改变的对象，再检查必须保持的状态和下一次操作。以「视频下一帧改为空格」为例，搜 `frame_forward` 找到[动作定义](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/catalog.rs)，沿[录制和重置](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/workbench/shortcuts.rs)、[生效范围](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/keymap/mod.rs)、[GPUI 绑定](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/actions.rs)检查输入。下面第一条命令会执行同名开头的三项测试。其他主题可按第二列选择过滤词，确认执行数大于零。

| 操作和入口 | Rust 测试过滤词 | 观察值与对照 |
|---|---|---|
| 视频改键，切音频、图片，再重置 | `frame_forward_space` | 录制确认和导入后，视频逐帧，音频仍暂停，图片仍翻页。重置后重读磁盘，视频空格恢复暂停。另验文本输入焦点。 |
| 主窗口与[投屏控制台](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/presenter_control.rs)的导航 | `nav_respects_media_claims` | 图片下一张改绑 PageUp 后，图片前进、视频后退。附加的 Alt+P 仍可后退，重置后图片 PageUp 也恢复后退。 |
| [受限面板](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/plugin_ui/panels.rs)拖小、取消、放大 | `constrained_panel_shrink`、`panel_resize_`、`floating_resize_` | 两种分配顺序都检查单侧宽度、画面宽度、落盘和目标丢失。有效拖动松手时保存可见尺寸，取消保留原偏好，见第三、四阶段复验。 |
| 同名[插件表单](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/plugins/tests/modal.rs)重开并再次提交 | `late_submission_cannot`、`dependency_modal_` | Wasm 返回的独立状态标记证明旧结果已送达。新表单仍等自己的响应，有效响应可完成。接收文本的插件独立维护自己的表单。 |
| [同值倍速接管](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/tests/wave3.rs)和[照片评分](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/model/tests/photo_edits.rs) | `ownership_manual_same_value`、`failed_manual_takeover`、`on_media_changed_resets`、`rating_receipt_after_opening` | 1.5 倍手动接管后拒绝自动改为 1.75 倍，另验失败和换媒体。A 评分，切到 C 后收到成功，只保存 A，撤销仍停在 C。留在 A 则只前进到 B。 |
| [偏好写入](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-core/src/preset/runtime.rs)与[跨窗接收](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/window_manager/sync.rs) | `secondary_edits_`、`global_memory_multi_window_a3`、`serial_locale_`、`importing_privacy_settings`、`sibling_reverting_compact` | 核对本窗值、个人基线、备份、重试、重启和两种关窗顺序。已准备好的旧图片在切换隐私及往返后送达均无效，之后新的打开可完成。 |
| 另一窗口切换预设或修改快进步长 | `peer_preset_switch_cannot`、`peer_edit_keeps_local` | A 开小窗置顶，B 直接或经默认切到精听学习。未手调的 640×360 不落盘，手调的 960×540 能保留。B 只改步长时，A 手动取消置顶的修改标记仍在。 |
| [更新线程](../crates/iris-updater/src/tests.rs)取消后立即手动检查 | `cancelled_worker_accepts_one_successor` | 用通道暂缓旧任务返回，确认取消和下一次请求已经返回。重复点击只接收一次，撤销排队的检查后只发出最后一次请求的事件。 |
| [更新策略](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris-app/src/updater.rs)与[原生窗口](https://github.com/Alpenl/iris/blob/a0453e7320117f7a67bff1612b89a83cf6a1cd97/crates/iris/src/ui/settings/updates.rs) | `updater_policy_from_settings_backup`、`updater_uses_current_policy`、`switching_off_revokes`、`manual_updater_results` | 仅一次启动和取消，迟到进度及结束事件均不能恢复任务。保留显式检查、下载与策略任务的区别，手动提示只给发起窗。 |

```sh
cargo test --locked -p iris-core -p iris-app -p iris -- frame_forward_space
cargo test --locked -p iris-app --lib -- --nocapture updater_policy_from_settings_backup
cargo build --locked -p iris --features devtools
python3 -B scripts/test-panel-windows.py --bin target/debug/iris --constrained
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --shortcut-scope --output-report target/shortcut-scope.json
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --inline-focus --output-report target/inline-focus.json
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --shared-preferences --output-report target/shared-preferences.json
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --update-policy --output-report target/update-policy.json
```

使用 Python 3.11+、FFmpeg、已配置 mpv 的本机桌面。Windows 使用对应的 `iris.exe` 和 DLL。实窗脚本按顺序运行，使用独立临时配置和生成的媒体。面板结果输出到终端，窗口脚本保存 JSON 和同名日志。各窗口使用合成指针、GPUI 按键和实际绘制位置。只有同轮交错由控制通道直接安排两笔模型编辑。更新检查仅连接 127.0.0.1 的临时服务，不提供可安装包。

### 本次验收

- 基线 `c4b2c2e1`，整合版本 `76988926`，macOS 27.3.1 Apple 芯片。全工作区 2,552 项通过，24 项按现有配置跳过。项目检查、格式和严格 Clippy 通过。macOS Intel 与 Windows x64 未在本轮验证。模型中的播放器替身、真实 Wasm 回执与原生窗口分开验收，未覆盖物理键鼠或真实安装升级。
- 历史反向对照在隔离副本中只撤去 `1799e426` 对保存前后目标一致性的检查，队列选中项变化后，`photo_auto_advance_cannot_retarget_a_slow_save_to_a_new_selection` 因错误前进失败。恢复检查后通过。基线的旧表单回执能错误完成重开后的提交，修复后该测试和间接投递测试均通过。
- 基线实窗中，视频逐帧改为空格后音频没有收到暂停。键位与受限面板实窗在 `38d957bb` 验证。实窗读入保存的改键配置，4 fps 视频暂停前进 0.25 秒，音频两次按键分别播放和暂停，图片切到第 2 张。录制、导入、重置和重读由工作台测试覆盖。整合后在侧栏内 WebDAV 第二字段输入，移至视口右击打开菜单，Esc 关闭再按空格，原字段草稿增加一个字符，暂停指令数不变。
- 窗宽 900 时左、中、右原为 258、300、342。基线向左拖 1 后变成 341、300、259。修复后为 257、301、342。另一窗口获得焦点取消手势后恢复原布局。放宽到 1200 后为 342、516、342，布局文件不变。左右镜像也通过。
- A 按 T 置顶，B 只点选 English，基线磁盘从 `always` 变为 `never`。在 `ec559e34` 加实窗探针后，B 保持不置顶，备份和重启均为 `always`。交换语言与快捷键方案的点击顺序、交换 A/B 关窗顺序后，新窗仍继承两项选择。整合后串行按键切入、退出隐私，两窗各处理两次，写入失败后可重试，音量和暂停状态保持各自的值。
- **受控交错**在 `1b81fafd` 的传播逻辑上用同轮输入复现。A 打开隐私，B 换键位，两个窗口都变回关闭，文件仍为开启。交换语言和键位的先后顺序也会丢第一项。修复后三种组合与隐私切回均保持一致。普通串行输入未复现隐私回滚，不推断系统会把两次自然输入合为一轮。
- 手动设置、备份恢复和便携导入三条路径分别从同一状态开始。正在检查时切换自动下载、仅提醒、重选和导入损坏备份，原连接都保持。真正关闭后连接断开，两窗空闲。随后主动检查旧版本清单可完成，重选关闭不中断，重启仍关闭。检查与下载的任务编号及迟到进度由 Rust 用例覆盖。

## 2026-12-26 真实目录、连续筛选和系统辅助功能复查

- #355。macOS 隔离配置安装线上 hongguo.drama 0.3.4。推荐页直接打开《高冷初雪的贴身高手第3季》（标注全 312 集），首次显示 51 条，连续滚动看到 102、306 条和第 250–256 集。未登录。这是已发布接口 0.0.3 的侧栏分页抽查，不覆盖最后一页、账号同步或新接口换季。工作台换季另用虚拟音频示例验证。
- Windows 10 和 macOS 在 824 px 中文窗口搜索 1，连续点短篇、全部、长篇。Windows 曾停在短篇。同一帧的下一次点击带着已经关闭的访问编号。现在依据当前目录和有效选项处理每次点击，拒绝不同安装、来源、查询和已撤销选项。两端复测只剩第 1 季，详情后退仍保留搜索词和长篇。再从首页依次打开两部，实得 397 行（缺 57）和 1000 行。
- Windows UI Automation 从测试窗口读取到搜索和跳集编辑框、收起的换季按钮、选中的长篇和 101–200。跳到 398 后选中段为 301–398，且第 398 集为选中。AccessKit 在 Windows 上通过 TogglePattern 暴露按钮状态。ListItem、Tab 仍使用 SelectionItem。此项为系统辅助功能树检查，未听测读屏软件。
- 连续筛选回归见 three_filter_clicks_from_one_frame_use_the_latest_visit_and_live_options。两端另按下方命令验证六种语言及宽度组合、十组季数与集数和两种连播。Windows 默认音频输出曾使静音测试的播放时间停在 0.08 秒附近。播放台和长剧脚本在各自临时配置里用 mpv null 输出，保留解码、采样和时钟，不验证物理声卡。表盘脚本在隐藏标题栏后等待实际命中区域退出绘制再拖动。

## 2026-12-26 目录刷新、长剧选集和独立插件交付复验

### #355

在 Apple 芯片 Mac 的隔离配置中复现了两个问题。播放后首次回首页，「继续看」压住了第一排卡片。长剧的侧栏能显示 398，但分段栏只露出开头的几个范围。现在限行网格由内容撑开，页面负责滚动。窄侧栏显示当前范围以及可用的相邻段按钮。实测从 391–398 的菜单切到 91–120，正在播放的媒体未切换。

重新构建虚拟音频示例与 devtools 宿主。使用下方第一组记录中的常规命令在 Mac 上跑中英文各三种宽度，6 组均通过。脚本现在等待实际目录加载完成，检查空历史、两块卡片的边界、跳集目标和返回首页后的重新播放。另用下列命令核对不同长度的侧栏分段数和实际播放集号。第一季只有 397 行，缺少 57，末集仍须是 398。侧栏对不超过 30 集的连续标题使用普通列表。

```sh
python3 -B scripts/test-workbench-catalog.py --bin target/debug/iris --package target/plugin-v2/examples/example.virtual-audio.irisplugin --output target/catalog-lengths --screenshots --locale zh-hans --width 824 --season 1 --season 2 --season 3 --season 4 --season 5 --season 6 --season 7 --season 17 --season 18 --season 20
```

第 17 组为单季，第 18–19 组为两季，第 20–22 组为三季，其余为 16 季。第 20 组先返回集号，跳至 101 后点收藏模拟补回同系列信息，再按回车播放。这里由操作控制返回顺序，避免依赖网络延迟。搜索不存在的标题可检查空目录，搜索 `error` 可检查失败。进度和收藏只保留在示例的当前窗口。示例未连接真实视频服务。

### #395

在 macOS Apple 芯片和 Windows 10 19045 x64 上，用同一份[影音纪要候选包](https://github.com/iris-plugins/iris-plugin-minutes/pull/2) `community.minutes 0.1.1`（SHA-256 前缀 `a88c70d04b77`）、独立配置、静音合成视频和本地预置纪要验证。没有调用转写或总结服务。Windows 11 编译的 devtools 构建在 Windows 10 桌面运行。Mac 测试应用另链接了仅用于点击本应用确认框按钮的 AppKit 测试代码。

1. 只安装影音纪要，在通用笔记预置「原文」。点击「记到笔记」，拒绝后文件逐字节不变。
2. 再点一次，允许后核对 `notes/notes.md` 及重新打开的通用笔记。两端均保留「原文」，仅追加一份含「概览」和「Iris offline native fixture」的正文。Mac 两次确认均显示发送方、本体通用笔记、`notes.append` v1、UTF-8 和 35 B。
3. Windows 10 保持通用笔记打开，切回纪要并再次允许，收到未追加提示。文件仍只有一份正文。两平台的存储测试另覆盖过期保存、容量上限、无效 UTF-8 和含回车的 Markdown 输入。
4. SDK 示例 `example.minutes` 与 `example.study` 继续覆盖插件间交付，实测见下文。本地模拟 GitHub 下载的测试 `dependency_chain_survives_bad_download_cancel_and_window_close` 增加了配套包依赖主包和另一个未安装插件的场景。审核不能默认选中两者，批准后不产生新下载。

此次未发布插件、未更换线上目录。真实下载、正式包验收和旧客户端的线上行为仍须按发布顺序核对。

## 2026-12-26 工作台选集和可选依赖候选验收

在 `d05b35af` 上加入本次焦点修复。macOS 27.3 Apple 芯片和 Windows 10 19045 x64 使用 devtools 构建、独立配置和静音测试媒体，没有替换已安装客户端。Windows 可执行文件在 Windows 11 26300 x64 编译。

```sh
python3 -B scripts/build-example-plugins.py
python3 -B scripts/test-workbench-catalog.py --bin target/debug/iris --package target/plugin-v2/examples/example.virtual-audio.irisplugin --output target/catalog-acceptance --screenshots
python3 -B scripts/test-workbench-catalog.py --bin target/debug/iris --package target/plugin-v2/examples/example.virtual-audio.irisplugin --output target/catalog-advance --screenshots --advance workbench --locale zh-hans --width 824
python3 -B scripts/test-workbench-catalog.py --bin target/debug/iris --package target/plugin-v2/examples/example.virtual-audio.irisplugin --output target/sidebar-advance --screenshots --advance sidebar --locale zh-hans --width 824
```

Windows 将二进制路径改为对应的 iris.exe，并让配套的 mpv DLL 可用。每组独立启动。通过真实输入打开工作台，搜索 1，点海报进入详情，尝试缺失的 57，输入 398，首次回车仍在选集页，第二次回车播放。暂停后返回，选择第二季，检查媒体仍处于已加载状态，再跳到 1000 播放，后退两次回到搜索结果。结果保存在 results.json，截图供核对文字和选中状态。

| 系统 | 中文 1280 / 824 / 560 px | 英文 1280 / 824 / 560 px | 工作台原有 9 个场景 |
|---|---|---|---|
| macOS Apple 芯片 | 3 / 3 | 3 / 3 | 9 / 9 通过（首次表盘悬停超时，单独及整套复测均通过） |
| Windows 10 x64 | 3 / 3 | 3 / 3 | 9 / 9 通过（一次表盘方向键计数不符，单项三次及整套复测通过） |

用同一段 100 秒纯红视频复核 `--workbench-suite` 时，macOS 曾在表盘、组件和字幕等场景间歇失败。实窗脚本现在检查暂停后的计时器修订、曲目切换后的宿主时间线与绘制、字幕槽的可用状态，并在副窗关闭后激活主窗。测试不重发点击、按键或拖动。macOS 本地应用包与 Windows 10 实窗均重新通过 9 个场景。模拟 IPC 的安装和主题故障每次只注入一个主题，另行断言其他主题完成矩阵检查。可用以下命令复验，省略 `--movie` 时脚本自行生成红色视频。

```sh
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --workbench-suite target/plugin-v2/examples --output-report target/workbench.json
python3 -B scripts/check-project.py --python-unit-suite scripts/test_plugin_ui_harness.py
```

另测了第 3–7 季的 1、30、31、100 和 101 集目录，均可选集播放。0 和 399 提示缺集，空输入和字母不触发播放。开启播完下一集时，两端原先均在第 100 集结束后暂停。为不可变的示例目录声明修订，并让号码格在有修订时使用已有的整组播放。两端用 --advance workbench 在第 7 季从 100 自动切换至 101，脚本核对已提交的媒体代次增加，截图核对分段与当前集同时切换。

使用 --advance sidebar 播放第 30 集后退出工作台，展开播放列表。两端初次测试均出现标题为第 31 集而号码格仍停在 1–30 段的问题。用播放位置计算默认焦点后，两端均自动切换至 31–60 段并高亮 31。另测在连播前手动切到 61–90 段，播放第 31 集时浏览位置仍保留在 61–90 段。

两端另测了 812 px 中文窗口，海报实测宽 180 px，完成同一流程。分别从 cc8e6432、d9277421、d43b38eb 和 3162f91f 取出当时的 example.slate-minimal 清单打包，在全新配置中安装和切换主题。接口 0.0.3、0.1.0、0.1.1、0.1.2 均返回对应主题 ID 和 active_plugin_theme_loaded 为真。这项检查不覆盖历史 Wasm 的全部调用。

另用仅供压力测试的虚拟音频变体把目录扩大到 500 项，每页 100 项。两端均滚至第 500 项，各取 150 组可见卡片矩形，裁剪后未见重叠。它不证明每一帧都无跳动。

两端还使用本地 example.minutes 和 example.study 分包实测。取消勾选学习笔记后批准纪要，打开合成视频并记录一个时间点。点击记到笔记，取消宿主给出的补装提示，再从本地安装学习笔记。再次点击，核对首次确认的双方、notes.append v1 和 19 字节大小，允许后两端均显示「已追加到学习笔记」。Windows 11 运行本地模拟发布源测试，覆盖首包校验失败后继续、单独批准、取消及关窗重开。

两端均核对了深海影院的观影统计依赖审核。

Windows 10 实测卸载前列表和详情页已有影响说明，但原确认框遮住了说明。本次把同一提示放进确认框，复测显示影音纪要的「记到学习笔记」将不可用。确认删除示例学习笔记后，影音纪要仍启用。

两端候选宿主分别校验线上六个包。macOS 使用按 GitHub 发布摘要校验过的 v0.0.60 宿主检查 community.bilibili 0.4.1，明确以 incompatible_api_version 拒绝 API 0.1.3。

未覆盖物理中文输入法选字、读屏软件、红果真实账号与长剧、逐帧滚动稳定性、全部自动连播边界、正式社区包从公开仓库补装到卸载的全流程。以上记录不能代替正式发版或目录切换。

## 2026-12-26 工作台和 WebDAV 候选构建

- macOS Apple 芯片与 Windows x64 在独立配置中运行 `scripts/test-window-interactions.py --workbench-suite`。macOS 初测发现字幕授权弹窗没有可点击区域，修正受信任弹窗的根节点后复跑 `--workbench-subtitle`，取消、切换媒体、退出工作台与本地字幕提交均通过。Windows 在修正后运行整套 9 项通过。
- macOS 实窗运行 `scripts/test-study-window.py` 与 `scripts/bench_content.py`，覆盖笔记编辑与重开、字幕回跳和滚动。另运行插件 CLI 35 项测试。实窗脚本没有覆盖物理拔屏、读屏听测或操作系统输入法候选窗。
- 使用内嵌官方 WebDAV 包复现 512 字节以上的目录标题在准备媒体时被拒绝，加入名为 `official_webdav_browsable_utf8_names_survive_stream_preparation` 的回归测试。对照测试用 180 个汉字的合成标题，不要求本地文件系统能够创建该长度的文件名。
- 在 NAS 临时目录中放置含中文、空格和井号的测试文件，经只读 rclone WebDAV、Basic 认证与 SSH 隧道访问。两端在宿主中通过来源确认、目录浏览、解析和播放代理读取 MP4、MKV 和 JPEG，逐字节比对通过。macOS 还使用 FFmpeg 从代理地址解码首帧。未连接反馈者的手机，未验证 NAS 自带的 WebDAV 服务及凭据自然过期。
- BiliSail v0.4.0 对应 API 0.1.3，最低 Iris v0.0.61。[公开目录修正](https://github.com/iris-plugins/.github/pull/7) 合入后，通过 GitHub Contents API 获取线上目录，使用 `scripts/release/community_plugins.py` 的 `check_entry` 校验 6 个正式包的摘要、宿主加载结果与接口声明，全部通过。

### 2026-12-26 播放列表、面板与工作台复测

使用 macOS Apple 芯片和 Windows 10 x64 的 devtools 构建、临时配置和合成媒体。Windows 11 x64 另跑了多选与批量移除单测。

- #453 的 `--playlist-drop` 在五项手动队列中单击第三项、Shift 单击第五项，再用 Ctrl（Mac 用 ⌘）取消第三项。Delete 后磁盘队列按原顺序保留前三项，两个被移除文件仍存在，暂停状态不变。继续验证单击预览、双击播放和删除当前项。单测另查乱序的可见顺序、缩小选区和过期行失效。
- #350 与 #353 的 `test-panel-windows.py` 先展开本地自动续播来源，再用独立窗的 End 和 Enter 切片。命令面板搜索 `example notes` 打开 SDK 示例，验证插入分隔线、独立窗输入、回停靠、重开和未保存保护。本体笔记单独用 `test-study-window.py` 在 Mac 验证媒体隔离与字幕定位。两端 `--workbench-suite` 的九组场景均通过，包括字幕授权、双窗、队列和音频分析。
- `bench_content.py` 播放 H.264 时滚动内容列表，每端采集 180 个绘制间隔。Mac 的 P95 为 22.214 ms，进程 RSS 采样峰值 214,073,344 字节。Windows 的 P95 为 16.865 ms，峰值 201,777,152 字节。滚动期间两端播放器丢帧计数增量均为零。短时采样不覆盖持续弱网或长时间绘制。
- #350 的 `example.content-reader` 在 1180×720 窗口播放合成片，选择 1,000 条样例，连续滚至第 1,000 条，反向回填至第 1 条，再切换排序滚至末尾的第 1 条。两端按实际画面核对边界，列表驻留最多 256 行。三段滚动期间 Mac 播放推进 45.76 秒，Windows 推进 36.00 秒，两端播放器及解码器丢帧增量均为零。
- #353 补测了 [Mac 暂停定位与笔记时间戳](plugin-design-review/playback-integration.md)及[双端五分钟频谱采样](plugin-design-review/audio-analysis.md)。
- #269 在两端运行时切换图标。A 窗保留琥珀唱盘，B 窗使用默认工作台，依次选择 `example.nordic-glass`、`example.pot-studio`、前一个主题和 `graphite`。每步切回 A 检查共享主题 ID 和本窗工作台，B 的控制栏截图按 1000×672 逻辑尺寸对照。左下 250×88 区域中播放和上下项图标随主题改变，两次北欧主题的区域像素相同。过期图标路径由 `old_theme_icon_version_returns_none_after_theme_change` 单测覆盖。
- #372 的 `official_webdav_anonymous_http_streams_each_browsed_media_type` 使用内嵌 Wasm 包和匿名 HTTP 回环服务，模拟 HEAD 返回 405、GET 返回重复的同值长度与类型头。目录中的 MP4、MKV 和 JPEG 经实际播放代理逐项比对样本字节，另断言匿名请求未带认证头。本测试只检查传输，仍需原设备复测。
- #259 在 Mac 通过动图、图库、详情、照片模式、预览、挑片、阅读和渲染管线脚本。动图首次运行错过截图时机，单独重跑通过。便携照片矩阵另通过 55 项、135 帧，原生显示 53 项，mpv 回退 2 项。正式包的系统剪贴板、第三方应用和系统文件夹选择器仍需人工验证。

## 账号、私有插件与遥测

桌面端的 `devtools` 测试使用 [Python 标准库夹具](../scripts/tests/account_fixture.py)，每个用例独占临时回环端口、内存会话和测试凭据库。固定测试身份用于验证浏览器回调、登录、绑定和会话恢复。遥测用例检查请求字段和匿名上报。运行测试无需线上 OAuth 密钥或私有仓库权限。Go 服务端的开发、数据库测试、统计与报告查询验证及部署说明均在独立私有仓库维护。

```sh
cargo test --locked -p iris-app --lib --features devtools -- account:: telemetry service::tests
cargo test --locked -p iris-app -p iris-core --lib telemetry
cargo test --locked -p iris-plugin-host --lib github::
cargo build --locked -p iris --features iris/devtools
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --account-settings
```

实窗 HTTPS 联调另需 OpenSSL 和可用的本机 38745 端口。下列命令的第一个构建仅用于本机测试，最后一个命令恢复普通开发构建。脚本在临时目录中创建证书、开发凭据和配置，测试 CA 仅用于测试进程及其子进程，不导入系统信任库。夹具在内存中记录请求，核对退出、手动报告脱敏、首次心跳与错误摘要。关闭遥测后重启，等待 65 秒检查无新增上报。

```sh
IRIS_SERVICE_ORIGIN=https://127.0.0.1:38745 cargo build --locked -p iris --features iris/devtools
python3 -B scripts/test-account-service.py --bin target/debug/iris
cargo build --locked -p iris --features iris/devtools
```

以下为 2026-12-26 服务端拆分前在 macOS Apple 芯片上的验证记录。

- 模拟 Google 和 GitHub 完成浏览器回环、拒绝与取消、两个独立账号的双向绑定、旧会话撤销、恢复和退出。验证 GitHub 仓库授权过期后仍能保留 Iris 登录。服务端用文件数据库验证重启后的账号、统计和报告查询。
- 通过本地模拟 GitHub 下载真实 Wasm 插件包，确认用户审批前未安装，审批后可读取安装的插件，安装记录不含令牌和私有更新来源。
- 普通开发版实窗从第二个窗口关闭错误摘要，从第一个窗口关闭总开关，再回到第二个窗口检查禁用状态和退出后的磁盘记录。
- 本地 HTTPS 实窗恢复测试会话并退出，确认服务端已撤销会话。以访客身份打开损坏的视频，按报告编号查到播放错误，报告中没有测试文件名或安装标识。核对自动上报的日、周、月活跃安装数均为 1 和错误摘要。关闭遥测后清除临时安装标识并重启，等候 65 秒，验证没有生成标识或新增上报。

上述自动化测试使用模拟提供商和隔离凭据。另于 2026-12-26 在 macOS Apple 芯片上使用独立客户端和配置目录，通过 `https://127.0.0.1:38746` 完成真实联调，未修改系统证书信任。

- Google 浏览器登录后在账号页绑定 GitHub。退出后服务端有效会话从 1 变为 0，绑定保留。再用 GitHub 登录，数据库中仍只有一个关联两个身份的账号。彻底退出客户端再启动，使用系统钥匙串恢复会话，并重新发现私有插件。
- GitHub App 仅读取一个授权的组织私有测试仓库。将最新正式版中的 618 字节纯声明式主题下载至审核页，核对内容摘要与唯一的 `ui_theme` 权限。批准后已安装列表显示主题已应用，磁盘归档与发布包逐字节相同，安装记录未保存仓库地址或凭据。复测同版本安装时，前台设置窗口自动让出播放器审核页，取消后首次安装的文件仍保留。
- 以访客身份打开损坏的测试视频，服务端统计日、周、月活跃安装数均为 1。用手动报告编号查询到与自动摘要一致的 `media_error` 和错误码 `-17`，报告中无路径、账号或安装标识。切换登录方式并重启后未重复计数。

同日在 macOS Apple 芯片上用独立配置连接生产环境 `https://iris.alpenl.com`，使用公网证书、独立 OAuth 客户端和全新 SQLite 数据库。

- 从客户端和服务器分别检查公网 HTTPS 端点。初次检查发现反向代理重复添加了 `Referrer-Policy`，改为仅给静态页面添加该响应头，由账号服务负责 API 响应头。复测两端均通过。
- 先用 GitHub 登录并绑定 Google，在组织授权的一个私有测试仓库中发现并安装相同的主题，落盘归档与原件逐字节相同。重启后恢复会话，重新发现该仓库。退出后生产库有效会话为 0，绑定仍保留。服务重启后改用 Google 单独登录，重新授权 GitHub 后再次看到私有插件。最终只有一个双身份账号和一个有效会话。
- 游客模式打开 44 字节的合成故障样本，自动摘要和按编号查询的手动报告均包含一次 `media_error -17`。关闭遥测、重启并打开同一文件，超过首个上报周期后错误计数仍为 1。恢复默认开关后活跃安装数未重复累计。生产库在线备份在本机以只读方式通过完整性和外键检查。

### 2026-12-26 生产服务迁至 Go 后的客户端复验

在 Apple 芯片 Mac 上使用独立配置和系统钥匙串，将客户端编译时的 `IRIS_SERVICE_ORIGIN` 固定为 `https://iris.alpenl.com`。没有改写生产账号或清空统计。

- 先用 Google 登录已绑定账号，验证 GitHub 仓库访问仍需单独授权。完成 GitHub 授权并退出后，用 GitHub 独立登录。重启后恢复会话和私有列表。再切换到 Google，仍显示同一对身份，未沿用上一会话的下载权限。最终退出后只保留原有双身份账号，验收会话已撤销。首次双向绑定、拒绝、取消及合并后旧会话失效由隔离测试覆盖。
- 组织测试仓库未授权时列表为空。临时授予该仓库只读访问后，刷新可见正式发行包。在设置窗口处于前台时点击安装，保持设置打开，确认播放器的权限审核自动置前。若下载期间切换到其他应用，回到播放器查看审核。取消不会写入插件。批准仅含主题权限的包后，核对 618 字节归档的 SHA-256 与 GitHub 资产摘要一致，包内文件的规范化摘要与审批显示一致。撤回临时授权后刷新不再列出该仓库，退出账号并重启后，已安装列表仍显示主题已应用。
- 访客打开合成故障视频，服务端新增一个活跃安装和一次 `media_error -17`。按回执查询的手动报告只含版本、平台、架构及错误条目，没有安装标识、路径或账号。关闭遥测、重启并打开同一样本，经过首个发送周期后未新增上报。另在第二个窗口单独关闭错误摘要，关闭该窗口并在原窗口重复故障，服务端错误计数保持不变。恢复默认开关后没有重复计入当日活跃安装。

本轮真实联调未覆盖 Windows、个人私有仓库及真实提供商的账号冲突与自然过期。本次使用直接指定服务来源的本机验收构建，未执行正式安装包发布流程。

发布前在两端用真实测试账号核对浏览器拒绝、取消、登录、绑定与冲突、恢复会话、令牌失效、离线退出。在授权的个人和组织私有仓库分别发布一个测试包，核对发现、权限审核、安装和退出时取消。再用独立配置对照服务端统计，分别验证未登录、跨窗口关闭遥测、只关闭错误、隐私模式、手动报告编号及备份导入。

## 学习笔记与语音端点

在有可见桌面的 macOS 上构建 `devtools`，运行 `python3 -B scripts/probe_profile_restart.py --bin target/debug/iris --notes-window`。脚本另建隔离资料和十秒合成视频，打开右栏笔记，按 `⌥T` 插入时间，通过面板命令弹出并贴回，检查焦点和唯一时间标记。第二个进程打开同一资料和视频，不再插入，要求草稿中的毫秒位置与第一次相同。截图只留在临时目录。此项不代替真实输入法、鼠标命中、显式保存、冲突恢复或读屏验收。

旧脚本 `test-study-window.py` 只适用于旧界面，已随之删除，可在[主线基准](https://github.com/Alpenl/iris/tree/a0453e73/scripts)查看。

2026-12-31 至 2027-01-01 在 macOS（Apple 芯片）用隔离资料和合成素材手动检查了新的笔记窗口。已确认独立窗口与贴回右侧、多标签、分屏预览、新建、保存、重启后草稿仍在、插入时间与画面、标记图片位置、点击时间回到视频和音频、跨文件跳转、时间轴刻度、反查笔记，以及整段删除链接后撤销。时间小标签、“更多”菜单的位置和同名笔记的正文开头也已确认。

2027-01-01 又在 macOS 上确认了以下几项：`⌥T`、`⌥F`、`⌥C` 在 ABC 和拼音输入法下都能插入；内嵌字幕插入；点击图片位置后画面移到标记处；视频和图片右键菜单里的“笔记”；贴边面板和独立窗口里拖动标签换序；深色与浅色主题；打开已有笔记时光标在末尾；贴边笔记有焦点时 `⌘,` 和 `⌘P` 照常生效；设置窗口用 `⌘W` 关闭。

尚未在实窗确认：设置窗口的 `⌘Q`、双窗冲突和找回原文。Windows 和 Linux 未验证。

macOS 实窗覆盖前后逐帧、JPEG 附件、SRT 摘录、Markdown 预览与时间回跳、拒绝授权零请求、确认发送、手动插入、提交与重开、跟播及跳转取消。本地 PocketSphinx 模式用英语语音验证识别链路，固定响应模式另测摘要展示和插入。2026-12-25 已在 Windows 11 Build 26300（`3840×2160 @ 175% DPI`）补跑固定响应模式并修复 175% 分数 DPI 图像题注 `clamp` 崩溃与 devtools 选区工具栏探针过期坐标（`test-study-window.py` 全量通过：`10 keys 47.7 ms`、`wheel 26.1 ms`、`extra layouts 0`），详见下文 [2026-12-25 Windows 11 综合验收](#2026-12-25-windows-11-175-dpi-综合验收与缺陷收口350--353--259--269)。未验证线上模型、中文识别准确率与 Windows 本地 PocketSphinx `--recognize`。

大界面部分检查无媒体打开、画面收进左栏、字幕只画一处、收起左栏和画面后的快捷键、详情卡位置、全屏往返、640 宽窄窗、音频，以及打开播放列表后回到侧边。

两侧面板与笔记窗口的联动在 macOS 27 的 1470 点宽屏幕上用本机构建的试用包看过：两侧图标开关，窗口变宽与恢复原宽，三样放不下时画面变窄、收起一侧后恢复，窄窗浮出与点画面收起，无边框卡片，单独成窗、贴回、随播放窗口最小化和恢复，以及按保存的位置打开。操作和截图都在后台进行，只看了切换前后的画面，没有逐帧检查变宽的瞬间。全屏、把播放窗口切到前面时的层次、固定跟随，以及拖动笔记窗口后的位置保存没有在实窗试过。Windows 和 Linux 未验证。

## 可组合面板与多行文本

按[开发指南](PLUGIN_PANELS.md)构建示例和 devtools 宿主后，运行 `python3 -B scripts/test-panel-windows.py`。脚本用临时配置、真实 GPUI 窗口、libmpv 和两个 Wasm 包，向开发控制通道发送按键、点击和拖动。`panel-state` 提供布局、修订、字节数和焦点等断言所需信息，不输出正文。

脚本先在 macOS 实窗打开本地合成视频，分别拖动文件目录和播放列表到四边，检查浮动和停靠的面板在 480 × 320 的窗口内合并成底部标签，来回切换后拉宽窗口，确认浮动状态恢复。两个面板能分别拆出，隐藏主窗内的面板时保留独立窗口。测试从播放列表子窗打开第二段视频，再用文件目录子窗切回第一段。每次都检查原播放器实际载入的文件，最后将两个面板停靠到左右两侧并检查单独关闭和重开。另用 `scripts/test-window-interactions.py` 覆盖无边框加载时收放面板与画面比例，用 `--inline-focus` 检查内嵌表单焦点。

本次 macOS 实窗回归覆盖播放中打开便笺、空格与换行、撤销重做、提交、插入、独立窗编辑和回停靠、四边吸附、分隔线、浮动与窄窗、双插件显示、追加和修订、侧栏会话、折叠、同边切换、关闭重开及未提交提示。重开时检查新会话、正文长度和面板宽度。中文输入法组合、回执乱序和字素边界另有单元测试。2026-12-25 已在 Windows 11 Build 26300（`3840×2160 @ 175% DPI`）补跑 `test-panel-windows.py`（`native_panels` 与 `exercise` 全通）、`test-controls.py` 与 `--inline-focus`，并修复独立面板回停靠/关闭后 `TextInputHub::form_window` 残留导致主窗快捷键死锁的根因。实窗脚本没有操作系统输入法候选窗，也未覆盖全部换包与异常退出路径。

## 插件内容面板

[插件内容面板验收记录](plugin-design-review/content-development-plan.md#10-本地验收记录)涵盖图文、分页、编辑、回执、附件、工作台和播放表现。

## 构建

```bash
brew install mpv                 # 开发用的 libmpv（GPL 构建，不能拿去分发）
cargo build --release --features devtools  # 性能/控制测试专用，不能作为发行包
cargo test --locked --workspace            # 单元、协议、默认启用纯 WAT ABI v2 契约与端到端回归
python3 scripts/check-project.py           # 仓库约束：Python 单测、clippy.toml libmpv/Session 边界与禁止越权 allow、UI 无 target_os、分层依赖与零传递 gpui/gpui-macros/gpui_*、模块零环棘轮、锁中毒与受管线程登记、devtools/test-support 门禁、SVG 图标、嵌入/示例插件与工具链同步校验
cargo deny --locked check         # RustSec、许可证、依赖选型和来源检查
```

交叉检查 Windows 代码时，先核对目标为 `x86_64-pc-windows-msvc`，使用锁定的 Windows 媒体 SDK 中的 `mpv.lib`。区分 Rust 目标、原生依赖的 C 工具链与资源编译器。检查时保留应用资源和原生依赖构建。交叉 Clippy 不能证明 Windows 可执行文件能链接和启动，仍须核对原生 MSVC 链接器及相应工作流的退出状态。

libmpv 可通过 `MPV_LIB_DIR` 指定。Windows x64 MSVC 默认查找工作区 `target/deps/mpv/mpv.lib`；直接运行 `cargo test --locked --workspace` 时还须将 `target/deps/mpv`（或 `MPV_LIB_DIR`）前置加入 `PATH` 以加载 `libmpv-2.dll` / `mpv-2.dll`（否则会报 `0xc0000135` / `STATUS_DLL_NOT_FOUND`），或使用 `python -B scripts/dev.py check` / `python -B scripts/dev.py test ...` 自动注入 `PATH`。验证自建 SDK 时，把 `prefix/lib` 设为 `MPV_LIB_DIR`，并将 `prefix/bin` 加入 `PATH`。

发行工作流在编译作业运行 `package.py --prepare-only`。独立打包 runner 先运行 `--resume --finalize-unsigned`，完成校验后才向 `--resume --package-only` 提供适用的签名凭据。用同一输出目录和参数可继续已完成准备的打包任务。默认将许可和对应源码作为发行附件。本地流程可通过 `--mode local` 运行。

更新 Rust 依赖时，`Release recipe policy` 在 `cargo deny` 之后调用打包流程的 `rust_notices`，逐个核对锁定依赖的许可文件（仅在 `Cargo.toml` 声明 SPDX 而无独立许可文件的上游 crate 须核验后登记于 `scripts/release/package.py` 的 `METADATA_LICENSE_CRATES`，如 GPUI 0.3.0 树中的 `accesskit*`/`objc2*`/`block2`/`dispatch2`）。打标签前确认该检查通过。`alloc-stdlib 0.2.4` 的发布包缺少仓库根目录的许可证，打包时从同仓库的 `alloc-no-stdlib 2.0.4` 读取原文并核对固定摘要。缺失、内容变化或未经核对的新版本都不能沿用这份补充文件。

播放列表探测耗时可用 `RUST_LOG=iris_core::player::relay=debug` 查看；仅在探测完成（成功或失败）后输出，跳过探测时不输出。

## 提交前如何确认检查范围

日常入口见[本地开发与验收](DEVELOPMENT.md)。`scripts/dev.py check --dry-run` 列出将执行的命令，`scripts/dev.py report` 将本次测试证据与历史记录分开列出。性能采样和版本比较见[性能测量](PERFORMANCE.md)。

在仓库根目录使用 Python 3.12，与 Checks 一致。前两条命令只预览选测，第三条执行仓库检查。

```bash
python3 -B scripts/ci-changes.py --local
python3 -B scripts/ci-changes.py --base origin/main --head HEAD
python3 -B scripts/check-project.py
```

`--local` 合并已暂存、未暂存和未被 Git 忽略的新文件。即使工作区撤回了某项暂存改动，预览仍会包含它。`--base` 直接比较两棵已提交的树，省略 `--head` 时使用 HEAD。PR 运行同一个脚本，比较合并结果与第一父提交。基线不同可能导致本地与 PR 范围不同。重命名同时考虑旧路径和新路径。

| 选测结果 | Checks 在 PR 上执行的工作 |
|---|---|
| `docs_only=true` | 普通根目录或 `docs/` Markdown，跳过平台构建与测试 |
| `scripts_only=true` | 核对内嵌插件，在 macOS ARM 和 Windows 跑仓库检查与 Python 测试。两份 README、`docs/DECISIONS.md`、`CHANGELOG.md` 和验收表所在的 `docs/TESTING.md`、`docs/PLUGIN_V2_ARCHITECTURE.md` 也走这条路径 |
| 两项均为 `false` | macOS ARM 和 Windows 跑工作区测试、插件专项及构建检查。Intel Mac 的原生运行时验证在主线和其他非 PR 运行中执行 |

`official_plugins_changed=true` 表示需要重建官方包。非 PR 事件、空差异、缺少父提交或无法解析构建输入时，默认执行全量检查和官方重建。改选测规则时，在 [test_ci_changes.py](../scripts/test_ci_changes.py) 补上应触发和应跳过的场景。PR 预览不能替代发版所需的主线 Checks。

### 新增或复跑 Python 测试

将离线 `unittest` 文件直接放在 `scripts/test_*.py`。仓库检查逐文件启动独立进程，汇总失败，并为每个文件打印单独复跑命令。空模块、导入失败和导入时提前退出都会导致失败。平台条件跳过的测试单独计数。需要窗口、设备、媒体工具或编译夹具的 `test-*.py` 由专项入口运行。

```bash
python3 -B scripts/check-project.py --python-unit-suite scripts/test_ci_changes.py
```

### 核对默认跳过的 Rust 用例

```bash
python3 -B scripts/run-plugin-v2-ci.py --list-ignored
IRIS_V2_REUSE_WORKSPACE_TESTS=1 python3 -B scripts/run-plugin-v2-ci.py
```

第一条用 Cargo 编译当前平台的测试目标并读取清单，不执行测试。第二条是完整专项检查，需要 Rust 的 `wasm32-unknown-unknown` 目标、固定版本 Zig 和[官方包构建环境](../scripts/build-official-plugins.py)。CI 可以传入已验证的官方包和预编译 Wasm 夹具。直接运行脚本的默认模式仅跑独立专项和宿主自检，不核对整个工作区。

完整模式按 Cargo 包名、测试目标、用例名，把 `#[ignore]` 清单与实际通过的用例核对。新增忽略用例时，优先让相应专项真正执行它。只有确实依赖额外环境或耗时较长的检查，才在 [MANUAL_TESTS](../scripts/run-plugin-v2-ci.py) 逐项登记并说明运行方法。筛选结果为空、只跑了部分忽略用例且没有对应说明，都会失败。宿主自检和打包检查还会逐一核对实际加载插件的内容摘要。

成功后查看 `target/v2-ci/ignored-tests.json` 和 `target/v2-ci/jit-smoke.json`。前者的 `suite` 表示已执行通过，`manual` 表示这次专项未执行。Actions 摘要也列出手动项。当前的额外验证可按需运行。

```bash
python3 -B scripts/test-plugin-v2-playback.py --ffmpeg "$(command -v ffmpeg)"
IRIS_AUDIO_PROBE_FIXTURE="$PWD/target/v2-contracts/adaptive/reference.mp4" cargo test --locked -p iris-core --lib headless_audio_analysis_probe -- --ignored --nocapture
python3 -B scripts/test-plugin-v2-transport.py --ffmpeg "$(command -v ffmpeg)" --ffprobe "$(command -v ffprobe)"
cargo test --locked -p iris-core --lib loopback_relay_synthetic_throughput_baseline -- --ignored --nocapture
cargo test --locked -p iris-plugin-host --lib loopback_relay_synthetic_throughput_baseline -- --ignored --nocapture
cargo test --locked -p iris-plugin-host --lib compare_pulley64_vs_cranelift_dispatch_and_plugins -- --ignored --nocapture
```

前两项需要含 libx264 的 FFmpeg，分别验证本机 HLS 解码与跳转、十分钟 4K 样本回环传输。传输测试不验证解码、显示或公网播放。结果写到 `target/v2-contracts/` 下的 `adaptive-receipt.json` 与 `transport-receipt.json`。只有本次命令成功且对应记录的 `exit_code` 为零，才计为通过。

## #353 工作台播放回归

[功能与授权约定](PLUGIN_PLAYBACK.md) · [来源和封面](plugin-design-review/playback-source-tests.md) · [分析测量](plugin-design-review/audio-analysis.md) · [与 #350 的隔离集成](plugin-design-review/playback-integration.md) · [验收记录](plugin-design-review/playback-verification.md)

在开发环境中构建 devtools 宿主与示例包后，运行工作台实窗套件。以下为 macOS 命令。Windows 使用对应的 Python 和 `iris.exe`，将运行时媒体库加入 PATH。保持系统音量不变，播放示例在临时配置中检查播放器静音和零音量。

```sh
cargo build --locked -p iris --features devtools
python3 -B scripts/build-example-plugins.py --output target/fixture-final
IRIS_V2_EXAMPLES="$PWD/target/fixture-final" cargo test --locked -p iris-plugin-host --test plugin_v2_examples -- --include-ignored
python3 -B scripts/test-window-interactions.py --bin "$PWD/target/debug/iris" --workbench-suite "$PWD/target/fixture-final" --output-report "$PWD/target/desktop-final.json"
```

`playback-desk` 使用受控的四行、两页离线来源。检查用户授权前无采样、暂停停采、播放后有电平、换媒体撤权、切换译文、点第二段仅定位一次、通过原生菜单切换版本后仍暂停在同一位置、插播后用 PageDown 返回来源、辅助窗打开及退出布局时保持播放进度。调试探针只返回数值、状态和枚举。硬件媒体键、物理音频设备和读屏需要另行实测。

## 备份中断与目录跳过

```bash
cargo test --locked -p iris-app --lib workbench::backup::
python3 -B scripts/dev.py test playback
cargo build --locked -p iris --features iris/devtools
python3 -B scripts/test-folder-skips.py --bin target/debug/iris
```

预设回归覆盖标准、悬浮、播放列表、未保存布局和含无效条目的混合文件。核对完整恢复后重新打开的预设数量。对混合文件，检查可读条目仍在、原件字节不变、带预设的导出失败，取消选择预设后仍能单独恢复设置。还要把整包粘贴到快捷键导入页，确认导入被拒且原绑定不变。

备份测试在临时配置目录中启动独立子进程，分别在替换各个文件之后直接退出，再用新进程启动。检查原文件字节、原先不存在的文件、隐私设置、未完成恢复的写保护和外部编辑。磁盘满和权限故障通过注入模拟。锁竞争使用实际文件锁，Windows 另测禁止共享删除的占用句柄。不要在个人配置目录里制造故障。

实窗脚本需要可见桌面及带 libx264 的 FFmpeg，Windows 路径为 `target/debug/iris.exe`。脚本在独立配置里生成本地视频并检查实际播放时间、后端 EOF 和暂停状态。核对用户回拉、手动跳进片尾、子目录和隐私模式，并对照媒体文件清单和哈希。结果与运行信息分别写入 `target/v2-contracts/folder-skips.json` 和同名 `.evidence.json`。手动补测时，在设置 → 播放 → 视频修改秒数，确认其他窗口同步、重启保留、清除后不再跳过。

## 发行包与旧客户端

以下命令只读访问已有发行版。使用含发布标签和完整历史的签出、Python 3.12、Cargo、GitHub CLI 和支持 Ed25519 的 OpenSSL。macOS 可用 `--openssl "$(brew --prefix openssl@3)/bin/openssl"` 指定程序。公开附件审计会逐个下载整个发行版，注意流量。

```bash
python3 -B scripts/release/publish_release.py audit --repo Alpenl/iris \
  --version 0.0.35 --sha "$(git rev-parse 'v0.0.35^{commit}')"
python3 -B scripts/release/verify_upgrade.py replay --repo Alpenl/iris \
  --from-version 0.0.34 --version 0.0.35
```

- `audit` 对照标签、发布说明、签名清单和 GitHub 附件清单，匿名下载核对长度和 SHA-256。三个完整 ZIP 内的源码摘要也必须对应同版本附件。
- 已启用来源证明的发行版可用 `gh attestation verify "$ASSET" --repo Alpenl/iris --signer-workflow Alpenl/iris/.github/workflows/release-build.yml --source-digest "$(git rev-parse "$TAG^{commit}")"` 验证。先把 `ASSET` 设为下载的附件路径，`TAG` 设为对应的版本标签。发布任务会验证本次生成的证明，并在上传前逐一比对所有附件的文件名和 SHA-256。
- `replay` 在临时目录里编译前一标签中的更新器，验证两个签名清单、四种安装类型的选包和所有已声明的增量。对照完整包核对重建后的路径、内容、删除清单和 Mac 可执行位。Windows 安装版另测安装目录不可用时选择完整安装程序。此项不替换本机应用。
- Windows Checks 复用插件测试生成的 `target/debug/iris.exe`，用打包脚本递归检查普通和延迟加载的 DLL。仅调试主程序允许动态导入 `VCRUNTIME140.dll`，此例外不适用于媒体 DLL 和静态链接 CRT 的发行包。新增系统库时对照实际导入的 Windows API 核实来源，媒体 DLL 必须匹配锁定的 SDK 摘要。正式打包会对 release 可执行文件再检查一次。
- 打包作业分别挂载只读 DMG、在干净的 Windows runner 静默安装并卸载。要求实际安装目录与对应 ZIP 相符，Windows 只排除安装器生成的 `unins000.exe` 和 `unins000.dat`。核对源码附件摘要、媒体锁及 Iris 源码内容。
- macOS DMG 的拖拽安装窗口固化在已提交的 `Resources/dmg/template.dmg`，打包时只向其中放入 `Iris.app`，不依赖 Finder 自动化。修改 `background.svg`、应用图标或布局后，在 macOS 运行 `scripts/release/dmg_layout.py` 重新生成，再打包并在 Finder 中打开核对。
- 选择 `mode=local`、`publish_release=false` 时，工作流回放最近两个签名发行版。候选包只执行本机打包检查，不签署新的更新清单。正式发布会把旧客户端校验放在签署候选清单之后、发布之前。旧版本或基础包不可用时停止。
- macOS 的 `local` 试跑不接收固定签名凭据。发布时若配置[钥匙串连续性签名](MACOS-SIGNING.md)，`verify_payload.py` 只接收公开的证书指纹，在只读 DMG 中复核应用签名、叶证书和指定要求。发布前还要核对两种架构的 DMG 和 ZIP 构建清单，签名方式或指纹不一致即停止。
- 重试发布时已存在的附件必须与本次暂存结果一致。草稿绑定整套附件摘要，公开版本必须已有可验证的清单和签名，才能补传有证据的缺项。内容冲突时保留原件，禁止以同一版本替换不同内容。

## 系统视频缩略图

[系统视频缩略图验收](SYSTEM-THUMBNAILS.md#复测)包括隔离的 Explorer 和 Quick Look 调用、处理器共存、默认关闭、覆盖升级和卸载恢复。只在干净的 Windows 发行验证机上运行安装包检查。

## 测试素材

脚本都把素材写到 `test-media/`（已忽略，不进仓库）。

| 脚本 | 内容 | 依赖 |
|---|---|---|
| `scripts/make-photo-test-media.sh` | `test-media/photo/` 下的照片边界素材：EXIF 方向 1/3/6/8 的 JPEG 和方向 6 的 HEIC；48 MP 分块 HEIC；无标签 / sRGB / P3 / Adobe RGB 的纯色块；20000×3000、4000×40000、12000×12000 的巨图；JPEG 和 HEIC 各 20 张约 48 MP 的翻页图（每张宽度不同，用来识别是哪一张）| ffmpeg、exiftool、sips、swift（Command Line Tools）|
| `scripts/make-webp-test-media.py` | `test-media/photo/icc/` 下 sRGB / P3 / Adobe RGB 的无损 WebP 色块（加 `--all-formats` 同时生成 PNG/JPEG 对照色块；自动查找同目录 `p3.icc`/`adobergb.icc` 或 macOS ColorSync 配置文件）| Pillow（带 WebP）|

## 照片实测脚本

### 分开验证状态与画面

`python3 -B scripts/dev.py test photo` 测试无桌面的核心与应用逻辑。能编译 GPUI 时加 `--workspace`，一并运行窗口和平台模块的单元测试。PR 的照片专项在这一层运行。通过这些检查仍需实窗验证，特别是同尺寸翻图、色彩和缩放。

实窗测试使用同一干净提交构建的开发版和独立配置。请在有 Pillow 的 Python 环境、可见且不受打扰的图形桌面运行。Windows 的截图会采集屏幕矩形，请仅在隔离桌面给 `test photo --desktop` 加 `--allow-desktop-capture`。不要在屏幕上放私人信息。要测 release 优化的开发版，构建和实窗命令都加 `--release`，保留 `iris/devtools`。

```bash
cargo build --locked -p iris --features iris/devtools
python3 -B scripts/dev.py test photo --desktop --collection --mixed-media
python3 -B scripts/dev.py report --require-pipeline --require-detail --require-culling --require-collection --require-photo
```

以上命令适用于 macOS 和安装了 FFmpeg 的 GitHub 托管 Windows 隔离桌面，后者还需加 `--allow-desktop-capture`。普通 Windows 桌面不运行会改剪贴板的 `--collection` 组。只跑前三组时移除 `--collection --mixed-media` 和对应的 `--require-collection --require-photo`。`--mixed-media` 单独启用 `mode`，依赖 FFmpeg。

即使某一组失败，命令也会继续运行后面的组，最后汇总失败项并返回非零。每组在 `target/v2-contracts/` 写入独立记录。`report` 会复核提交、二进制、素材摘要和观测值。

| 组 | 实际检查 |
|---|---|
| `pipeline` | 只在原生照片路径核对目标像素、快速反向翻页、同名替换、访问中断、隐私与多窗口行为。macOS 还检查隐藏期间换图和重新显示。要验证 mpv 回退，请另跑 `--mixed-media` 启用的 `mode` 长图场景。 |
| `detail` | 将 4096 × 3072 测试图从适应窗口切到 1:1。核对中心单像素交替条纹和四处定位色块，避免把预览放大当成原图。 |
| `culling` | 核对筛选、评分后自动前进、淘汰、撤销与重做。另一窗口取消淘汰后，原窗口不能撤销旧值。重启后再隐藏已淘汰并双向翻页，核对原图、评分、色标和时间标记，最后检查隐私模式。 |
| `animation` | 用 GIF、APNG 和动态 WebP 确认实际帧、循环、暂停与恢复。切换到原生静态 PNG、不透明 WebP、24 位 BMP，再切到带 V4 颜色头的 17408 × 272 BMP，要求 mpv 实际输出为 8192 × 128。首次播放和随后两轮都记录实际显示路径及过渡像素。每次截图同时记录从发送打开命令起的全程耗时 `open_ms` 和加载就绪后的耗时 `ms`，两者均计至截图完成。每张静态图要求加载后 1 秒内采到正确像素，保持一整段停留时间后再次核对。只允许原画面或已知加载遮罩出现在目标之前。 |
| `gallery` | 用 2048 张测试卡核对解码任务数、重排、筛选和返回位置。首屏、滚轮移动、从大图返回、末页、翻页后返回、窗口变窄及回到开头时，逐张检查所有完整可见卡片的四个色块，连续两次正确才通过。`first_ms` 记录首屏缓存就绪时间，`first_pixels_ms` 包含两次窗口取样的开销。 |
| `transfer` | 用独立原生接收进程核对复制的图片、文件和元数据。对筛选结果检查同名保护、撤销淘汰、部分失败和原件不变。详见下一节。 |
| `previews` | 核对带方向和不同存储布局的 DNG、普通和透明 JPEG XL 的图像与尺寸，检查文件截断后能跳到下一张。 |
| `reading` | 核对长图适应宽度、默认原生照片路径的透明度与背景、拍摄时间排序、随机幻灯片和坏图位置。 |
| `mode` | 验证照片模式、幻灯片以及图片与视频混合的工作流。 |

手动触发 GitHub Actions 的 `Checks` 时，勾选 `photo_desktop` 会在各宿主上先独立探测图形能力。已知缺少必要图形支持的机器在 `photo-desktop-environment.json` 中记为 `blocked`，不会获得实窗通过记录。具备条件时运行基础三组、`--collection` 五组和下方双窗行为检查并严格复核。手动检查未启用 `--mixed-media`。Windows 还会用固定版本和 SHA-256 的 Pillow 生成可移植图册，逐项检查实窗像素，要求 `photo-matrix` 通过。该图册不含 HEIC 和带 ICC 的色块。检查工作流摘要和各架构的 `iris-photo-*` 附件，区分硬件阻塞、测试失败和实际通过。CI 不上传截图或原始日志。大目录响应与持续翻页的测量方法见[性能基准](PERFORMANCE.md#目录规模与同尺寸翻页)。

### 设置组合与重启

`--workbench-suite` 中的 `preference-outcomes` 在临时配置下交叉验证三个选择。分别选择整条进度条始终显示或隐藏、开启或关闭续播、开启或关闭隐私模式。单独验证可运行以下命令。可用 `--movie` 指向与工作台相同的 100 秒测试片，省略时用 FFmpeg 生成。

```bash
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --preference-outcomes --output-report target/preference-outcomes.json
```

由播放器先生成一份 24 秒位置的记录。8 组各从这份原件启动，读取窗口、媒体代次、控制栏和进度条实际布局及起播位置，定位到 64 秒后退出。比较记录原件，再用相反的显示设置、开启续播的普通会话重启，确认真正能读回的位置。隐私模式下不查询文件路径。读到旧进度不能证明新进度已保存。布局观测只验证控件范围，细节颜色和实体屏幕仍需另验。

整条进度条显隐和写回进度应能独立选择，四种结果必须都出现。任一设置错配、重复配置或缺证都会使本组失败。`unobserved_read_write` 依次记录本次没有观察到的「读取旧进度、保存新进度」组合。是否要求这些组合由产品约定决定，不能据此自动改变默认值或放开写入。

### 双窗翻页与反向对照

在干净提交和可见的隔离桌面上运行。以下命令适用于 macOS。Windows 请将 `--binary` 改为 `target/debug/iris.exe`，并仅在允许采集桌面矩形时给第二条命令加 `--allow-desktop-capture`。使用 release 开发版时，构建和走查命令都加 `--release` 并改用对应程序路径。

```bash
cargo build --locked -p iris --features iris/devtools
python3 -B scripts/behavior_walk.py --binary target/debug/iris --seed 17 --output target/v2-contracts/behavior-walk.json
python3 -B scripts/dev.py report --require-behavior
```

脚本以临时配置打开两扇窗口，用合成按键、胶片栏点击和窗口切换访问四张合成图。主序列共 18 步，每步检查活动窗口、焦点、画面代次、已提交索引和四角采样。跨入口往返后最后再切到另一窗口并切回，核对两窗内容保持不变。第二个独立进程重做开场并反向翻页。必须看到反向目标，且同一画面按原方向判定时必须因 `displayed-content` 失败。超时、缺帧、过期观测、未正常退出或缺少对照都不能通过。自动走查未验证物理键鼠、系统输入法或实体多屏布局。

走查退出码 `0` 表示两轮均符合预期，`1` 表示主序列已观察到偏差，`2` 表示缺证。失败时先保留 `behavior-walk.json` 和 `behavior-walk.evidence.json`，再按结果里的 `seed` 重跑。根据 `failure.check` 核对预期和实际图号（`displayed-content`）、索引（`committed-index`）或代次（`media-reloaded`）。跳过时查看 `reason` 和中断阶段。

`trials` 记录操作与采样。独立进程先重放从开场到首次偏差的全部操作。若这次重放通过、中断，或偏差的步骤或结果不同，报告会说明情况，保留原失败并将 `shortest` 留空。只有在同一步复现相同偏差才尝试缩短序列。`shortest` 记录有限次重放中末步复现该偏差的最短序列。

`report --require-behavior` 离线复核这对记录、当前构建的程序摘要和重新生成的四张图，再按种子重算两轮结果。缺证、跳过、历史提交或校验失败均返回非零。只在同一干净提交、平台和架构上复用。手动 CI 用 `GITHUB_RUN_ID` 作种子，重试沿用同一操作顺序，但证据必须属于本次运行和本次尝试。本地与 CI 不能互借记录。常规 PR 通过 `check-project.py` 自动运行离线正反例，无需桌面。

### 复制图片、文件及筛选结果

离线执行 `python3 -B scripts/test_photo_transfer.py` 可检查透明度、元数据、像素格式和验收记录的负例。实窗版必须使用 `iris/devtools` 构建并显式允许打开桌面窗口。以下是 macOS 调试版的命令。

```bash
python3 -B scripts/test-photo-transfer.py --bin target/debug/iris --allow-desktop
```

macOS 仅使用本轮独享的 UUID 命名板，由系统 clang 编译的独立接收器分别以 `NSImage` 和文件 `NSURL` 接收，退出时释放命名板。Windows 会替换桌面剪贴板内容，所以只允许在专用的 GitHub 托管 Windows 运行器上启用。另一进程使用 Win32 API 核对剪贴板所有者、PNG、`CF_DIBV5` 和 `CF_HDROP`。运行 release 开发版时指定对应二进制并加 `--release`，脚本会核对应用报告的调试断言状态。

测试用合成素材检查方向、透明度、隐私标签、原生截图、Unicode 文件名、筛选、同名改名、源替换及部分失败。先导出两张未评分照片，再淘汰当前照片并隐藏，确认第二次只导出另一张。撤销淘汰后两张都应再次导出。每次均核对目标文件名和字节内容。命令由真实右键菜单触发。测试配置把文件夹选择结果固定到临时目录，仍需手动确认系统文件夹选择器及取消交互。测试只输出摘要，验收文件位于 `target/v2-contracts/photo-transfer.json`。本地调试加 `--standalone` 可仅执行验证，不发布验收记录。

### libmpv 切换音轨

在目标平台运行 `python3 -B scripts/release/verify-media.py --sdk media-sdk`。同一个无头播放器先解码 AVS3，再分别加载[双轨 M4A](../scripts/release/fixtures/audio-switch.m4a) 和[无损改封装的 MKA](../scripts/release/fixtures/audio-switch.mka)。两条音轨都是 48 kHz 单声道 AAC 静音。样本可按以下命令生成。

```bash
ffmpeg -f lavfi -i 'anullsrc=r=48000:cl=mono:d=8' -map 0:a -map 0:a -c:a aac -fflags +bitexact -flags:a +bitexact audio-switch.m4a
ffmpeg -i audio-switch.m4a -map 0:a -c copy -fflags +bitexact audio-switch.mka
```

从 3.3 秒开始，等播放超过 3.4 秒、解复用器已预读到末尾时暂停。M4A 在当前位置交替切换四次。MKA 的时间基是 1 毫秒，精确定位到 5.88 秒后交替切换 100 次。每次异步选轨都要求命令回复后收到 `MPV_EVENT_AUDIO_RECONFIG`，且读取到目标音轨和采样率。确认仍在暂停，等播放位置与音频时钟对齐，每次相对于初始暂停点的偏差均不得超过一个采样周期（约 20.8 微秒）。两个样本在同一暂停点分别改至 1.5 和 0.85 倍速，各往返一次。再关闭音调校正，以 0.5 和 0.25 倍速各切换 24 次。每次改速后及每次切轨后都核对原暂停点。从 0.25 改到 4 倍速并直接恢复，再改回原速，边播边交替切换四次，每次须推进至少 100 ms。

MKA 另在 3.404 和 3.465 秒以 0.25 倍速暂停加载，关闭音调校正，各切换 24 次再改到 4 倍速恢复。合计 M4A 56 次、MKA 200 次暂停切轨。空输出还会以 44.1 kHz 开启音调校正，验证 48 kHz 输入经过变速滤镜和重采样器时的恢复点。

每次改到 4 倍速恢复时，首毫秒连续读取 `audio-pts` 和 `time-pos`，之后在音频推进 1 ms 前每轮等待 0.1 ms，再每轮等待 5 ms，直至两个时钟均推进至少 100 ms。每个时钟分别与暂停点和自己的上一次读数比较，回退不得超过一个采样周期。报告的 `resume_clocks` 记录每个切点及恢复后各时钟的最低读数。

CI 默认使用空输出。实机可在同一条命令后加 `--ao coreaudio` 或 `--ao wasapi`，探针核对实际设备类型，仍使用上述静音样本。

在 mpv `d11ffba` 上复现了以下切轨问题，修改位于[媒体配方](../scripts/release/build-media.py)的 `prepare_mpv_track_switch`，两端使用相同源码。更换上游版本时应逐项核对，已在上游解决的改动直接删除。

- 刷新定位已入队时，旧预读的 EOF 会挡住新读者发出的首次读包请求。受控复现可在 `execute_trackswitch` 释放锁后、重新加锁前延时 30 ms，使 `dequeue_packet` 先于 `execute_seek` 运行。旧逻辑定位完成后仍为 `reading=false`，选中音轨却没有解码数据。修复在入队锁内清除旧 EOF，保持按需读取。延时只用于本地诊断。另在无插桩的 macOS arm64 预编译包上，用 20 秒双轨静音样本、12 个独立句柄、每个至多 50 次、间隔至少 80 ms 复测，v5 有两个句柄停住，v6 的 600 次切换均选中目标、读到参数并推进超过 45 ms。
- 对 `ao=null` 等推送式输出，暂停后重置音频缓冲区还会留下重置前的设备延迟，导致新时钟重复扣减。macOS arm64 无头对照中，空输出缓冲设为 50、200 和 400 ms，连续四次切换分别回退约 137、738 和 1,571 ms。清除失效快照后，SDK v6 的 macOS arm64 包同组累计偏差分别为 +4、−1 和 +6 微秒。CoreAudio 与 WASAPI 使用拉取式输出，不经过这条延迟读取路径。
- PCM 裁剪会把浮点数算出的采样点下标直接截断。macOS arm64 选择 CoreAudio，用上述双轨样本在 3.4 秒附近暂停，连续切换 120 次，三组均累计回退约 2.5 ms，接近每次一个采样点。按最近采样点同时取整首尾边界，保持相邻片段的切点一致。只改起点的本地对照三组累计偏差为 +6、+1、0 微秒。SDK v6 的 macOS arm64 包同时取整起止点，三组累计偏差为 −8、+6、+5 微秒。Windows 的 WASAPI 设备回调及外接设备切换仍需另验。
- 复用原有音频输出时，mpv 在绑定新输入后提前返回。此时旧链释放、滤镜重置的通知都已经发出，客户端可能始终读不到新参数。复用分支现在与新设备路径一样在绑定完成后通知。macOS arm64 上用回环 HTTP 将切轨后的范围请求延迟 1.25 秒，双轨 AAC 和 PCM 各切两个方向，不带定时补读的宿主在暂停中均收到参数。单独关轨、重开和连续切换后重新加载文件也已验证。
- 暂停预填时，队尾时间戳含解码器对容器舍入误差的渐进校正，输出延迟按样本数扣除。两者的差值会进入下次切轨的起点。连续 PCM 在暂停同步阶段改用与输出延迟一致的样本时长，首帧只在半个采样周期内对齐切点，后续帧保留 mpv 的时间戳跳变判定。正常播放、非 PCM 与超出容差的间断沿用原帧时间戳。macOS arm64 的 20 秒双轨 MKA 在 5.87、5.88、5.89 秒各暂停切换 100 次，SDK v6 分别回退 1,048、1,054、1,038 微秒。本地重编后，空输出与 CoreAudio 的各组偏差均为 0 微秒，恢复后均能继续推进。空输出另验 0.75、1、1.5、2.5 倍速及 50、200、400 ms 缓冲。
- 暂停改速时，设备里还留有按原速度生成的样本。以新速度扣除整段输出延迟会提前或推迟恢复点。只记最后一帧的倍速，在新旧样本同时排队时仍会回退。现在以帧本身的速度和采样率计算时长，媒体时间与输出时长的比率相同才合并计时，在暂停和新增计时区段时按剩余延迟裁掉已播样本，重置输出链时清空。设备启动至首个样本输出前的延迟仍用于音画同步，只有实际送入的样本参与播放位置换算。macOS arm64 在 5.88 秒从 1 改至 1.5 倍速，旧包的 M4A 和 MKA 分别提前了 100,000 和 110,344 微秒。仅修正输出计时后，两组均保持在 5.88 秒。另用相同暂停点及两条相同 PCM 轨，分别直接恢复、切一次、切回后恢复。1.15 倍速不再重播先前的 610 Hz 标记，0.85 倍速不再跳过 1,250 Hz 标记。验证使用文件输出，未采集物理声卡。
- 关闭音调校正后，重采样器原先先计算时间戳才标记输出倍速，延迟和输出帧时长因而使用了错误的时间单位。将倍速标在输出帧上再换算，未改输入时长和连续性容差。对相同的 M4A 和 MKA，暂停在 5.88 秒以 0.5 倍速切 24 次。仅修输出缓冲时仍有 13,333 和 13,445 微秒偏移。仅修重采样时两组偏差均为零，但从 1 改至 1.5 倍速仍分别回退 100,000 和 110,344 微秒。两处一起修复后，两类回归均通过。
- 直接从播放状态暂停时，拉取式输出仍按经过的时间扣减设备延迟。CoreAudio 重置会丢弃未输出的设备样本，旧截止时间却继续影响暂停点。v8 在未定位时暂停改速可前跳 34 ms。现在重置就清除截止时间，WASAPI 等硬件暂停保留样本，在锁内将截止时间转成剩余时长，恢复时再转回。未在 Windows 声卡上实测。
- 重采样器排空旧样本时，下一帧及其倍速可能已经到达。现在用已消费输入的结束时间，输出格式保存对应倍速。上游变速滤镜改变输入倍速且仍有缓冲时，复用已有格式切换流程排空。macOS arm64 对照中，v8 在 0.25 改至 4 倍速后，M4A 的首批读数从 3.415016 秒退至 3.412675 秒。每 10 ms 读一次可能漏检。
- MKA 的时间戳按毫秒取整，解码器会在后续帧逐渐校正。若队尾已计入校正，扣除输出延迟时却只用标称倍速，后续帧的校正就会提前影响仍在播放的旧样本。现在对播放中时间戳连续且向前推进的 PCM 帧，按相邻队尾时间戳之差与实际输出时长的比率计时。保留解码器校正、暂停预填和原有间断判定。

[v10 的 macOS arm64 构建](https://github.com/Alpenl/iris/actions/runs/51791036720/job/160112312926)与[发布包](https://github.com/Alpenl/iris/releases/tag/media-sdk-v10)摘要一致。用空输出和 CoreAudio 分别实测 M4A 56 次、MKA 200 次暂停切轨，最大偏差均为 0 微秒。MKA 在 3.404 秒和 3.465 秒各切换 24 次再从 0.25 倍恢复到 4 倍。两种输出下，音频时钟和播放位置的最低读数均未早于暂停点，原有的一个采样周期门限保持不变。

[v9 的 macOS arm64 构建](https://github.com/Alpenl/iris/actions/runs/51776508475/job/160065886917)在空输出与 CoreAudio 分别通过 M4A 56 次、MKA 152 次暂停切轨。另在空输出测 168 组，每组切换 24 次。切点为 5.8731 和 5.88 秒，倍速为 0.25、0.5、0.85、1、1.5、2、4，输出为 44.1、48、96 kHz，分别开关音调校正，最大偏移 0 微秒。另测 792 组改速恢复，覆盖暂停加载、换轨后暂停、播放中暂停及非整数倍速，未观察到恢复初期回退。用 CoreAudio 从 5.88 秒开始，分别直接播放后暂停和暂停切轨四次，再以原速或 4 倍速恢复。修正设备启动计时前，原速可退约 24 ms，0.25 倍速可退约 6 ms。修正后 16 组的 `time-pos` 和 `audio-pts` 均未退到暂停点之前。

补测 3.400 至 3.500 秒之间每隔 1 ms 的切点，每处用 0.25 倍速暂停切换两次，再改至 4 倍速恢复，关闭音调校正。macOS arm64 空输出下，v9 在 MKA 的 101 处中有 29 处回退超过一个采样，最大 121 微秒。M4A 对照组未见回退。本地重编和 v10 arm64 发布包分别复测 202 处，均未见回退。另在 3.404、3.465 和 5.88 秒各切换 24 次再改速恢复，两种封装分别重复三轮，空输出和 CoreAudio 各 18 组通过。用 300 秒静音 MKA 以 4 倍速连续播放，空输出缓冲为 50、200、400 ms 时，五个一分钟区间内计时区段数峰值分别保持在 75、76、113。

### #325 AVS3 软件解码

在与 SDK 架构一致的 Mac 或 Windows 主机解压对应的媒体包，执行 `python3 -B scripts/release/verify-media.py --sdk media-sdk`。验证程序直接加载包内 libmpv，关闭硬解和用户配置，通过空视频输出解码 [8K 彩条](../scripts/release/fixtures/avs3-8k.ts)。测试片由 uavs3e 单线程编码一帧 7680×4320、10 位 SMPTE 彩条，再用 FFmpeg 无损重封装为 MPEG-TS。预期像素格式为 `yuv420p10`，`signalstats` 的亮度最小值和最大值分别为 19 和 964。

去除行填充的 YUV420P10LE 重建帧 SHA-256 为 `6343ab270d7245630e5f590919ac38e12ac5a0fcc7f4af570eed73702a6eecd7`。可用它独立复核像素。单帧测试不覆盖长视频实时性能、音画同步或 AVS2。

### #291 嵌入式 libmpv 启动检查（2026-12-21）

对 [v0.0.52](https://github.com/Alpenl/iris/releases/tag/v0.0.52) 的两份 Mac 发布包执行 `nm -u Iris.app/Contents/Frameworks/libmpv.2.dylib`，均有 `_$ss20__StaticArrayStorageCN`。缺少该符号的系统在进入应用代码前就会失败。新配方关闭独立播放器的 Cocoa、Swift 和窗口创建路径，保留 Iris 自建的 CGL 上下文。打包时检查动态依赖，拒绝重新引入 Swift 运行库。

对[本轮 SDK 构建](https://github.com/Alpenl/iris/actions/runs/50703381792)的 arm64 产物运行 `scripts/release/verify-media.py` 和迁移到临时目录后的加载检查。使用 1280×720 H.264 和 AAC 测试，四次都报告 VideoToolbox 硬解、CoreAudio 48 kHz 双声道和 libmpv 视频输出。冷启动有一次音频下溢告警，后续三次每次 36 帧 CGL 回读均符合红色样本，未再出现该告警。保持 `LANG=C`、`LC_ALL=C`，仅改变测试进程的 AppleLanguages，英西双字幕样本分别自动选中 eng 和 spa。

在两份 SDK 中各校验 432 个文件的摘要，并逐个检查 16 个动态库。两种架构的最低系统版本均为 macOS 11.0，无 Swift 库依赖或未定义的 Swift 符号。`libmpv` 的原生语言列表查询保留，测试进程在 `LANG=C` 环境下也能跟随系统语言切换字幕。Intel 输出没有引发崩溃的旧符号，仍需在报告问题的 Intel macOS 14.8 上冷启动应用验证。

在[未发布的完整候选包](https://github.com/Alpenl/iris/actions/runs/50706696927)的两份 Mac ZIP 中，`codesign --verify --deep --strict` 均通过。各自的主程序和 15 个实际打包的动态库均未引用上述崩溃符号。arm64 在 macOS 27.3 上直接运行解包后的 Iris，打开先红后蓝的 720p H.264，窗口中央分别读到 RGB (255, 11, 1) 和 (0, 3, 255)，正常退出。Intel 的运行环境为 macOS 15。上述本地签名完整性检查不涉及 Developer ID 或公证。

### Windows 播放中调整窗口（2026-12-21）

固定 Windows 10 19045、GeForce RTX 3060 Ti、1920×1080，使用无边框、置顶、关闭持续贴合。播放 3840×2160、24 fps 的六色测试视频。先慢速和快速拖动各 2.65 秒，再最大化、还原、最小化、恢复各 3 次。记录客户区和视频窗口矩形，并从屏幕 y=400 每隔 3 像素检查两侧红、青色条。采样和读取矩形有先后，未覆盖每个显示帧。最小化期间预期没有视频，单独记录。

- **正式版 v0.0.52** 播放 30 秒后，慢拖 116 个采样、快拖 117 个采样均能看到色条。三次最大化各有 5、7、4 个采样两色全无，三次还原分别为 4、3、3 个。最大化时主客户区为 `(0, 0, 1920, 1040)`，预估的视频窗口一度为 `(0, -8, 1920, 1048)`。两个窗口直接禁用过渡的对照组仍会丢失色条。另测虚拟桌面往返 10 轮，离开时主窗遮蔽、视频窗口隐藏，回来时均恢复。
- **[首轮候选](https://github.com/Alpenl/iris/actions/runs/50703046711)** 冷启动 4 次，实际位置稳定，退出后三次均保存 `(533, 98, 1280, 800)`。改用实际客户区后，播放中另测 8 组最大化与还原，其中 15 次出现全黑采样，暂停后仍有 13 次。只改变视频窗口的大小不触发全黑，固定主窗开关停靠侧栏也能看到全黑，说明仅同步两个窗口的位置仍不够。
- **独立合成对照** 使用同一台机器、同一个 libmpv 和暂停的 4K 视频，以绿色作为 DirectComposition 底色。交替呈现 1280×800 和 1920×1040 的 FLIP_SEQUENTIAL 交换链，连续切换 104 次。直接提交时 389 个采样中有 67 个露出绿色。只等待本设备完成首帧绘制后再提交，486 个采样中没有露底。另加合成提交等待时 520 个采样中也没有露底。常规播放无需每帧等待。
- **中间构建** 只等首帧就绪可以消除黑底，但仍能看到旧画面在新位置被裁切，或缩小时内容先于窗口缩小。修正顺序后，未优化构建在暂停时的 568 个最大化与还原采样中仍有 2 个不在前后画面位置。此后将裁切尺寸与视口一起采集，统一使用主窗客户区。废弃过期交换链时保留屏幕上已绑定的源尺寸，下一步仍可直接缩放。
- **#293 拖边与拖角** 用 Win32 命中测试确认右边缘和右下角，按住鼠标连续缩放，每次 2.65 秒。慢速和快速往返各一次。宽度从 1280 缩至约 870 后恢复，拖角时高度从 800 缩至约 578。正式版 v0.0.52 的 528 个拖动采样中，349 个同时缺少两侧色条，其中 345 次在屏幕 x=590 至 1790 之间的 21 个固定采样点均为黑色。临时构建在相同轨迹下运行两组，510 和 504 个采样均有两侧色条。未覆盖报告者的 Windows 11 和 RX 5700 XT。
- **整合构建** Windows 原生离线编译，主程序使用 `devtools` 与 `-C opt-level=2`，依赖使用开发配置。通过系统 API 最大化、还原、最小化、恢复共两组各 3 轮。412 个最大化与还原采样均保留色条。最小化后视频窗口隐藏，6 次恢复均在 36 毫秒内首次采到完整色条。平移的 473 个采样均保留两侧色条。顺序读取两个窗口矩形时有一次相差 5 像素，下一采样对齐，第二组 237 个采样中未再出现。虚拟桌面往返 10 轮，离开时主窗被系统遮蔽、视频层不可见，返回时均恢复。
- **#287 播放和暂停时的切换** 使用与 `0c84e595` 相同的主程序 Rust 源码。在启动后 30 秒和 206 秒（中间有暂停）分别实际点击标题栏最大化和还原各 6 轮，采样 323 和 313 次。另在暂停状态下用 `ShowWindowAsync` 各切换 8 轮，采样 564 和 570 次。逐次核对左右两侧色条边界，均符合切换前或切换后的 16∶9 居中位置，容差 12 像素。此方法会接受尚未开始移动的上一帧，不衡量输入延迟。侧栏展开与收起 5 轮共 290 个采样均有色条，首次收起时读到一次不同的窗口矩形，下一采样恢复。上述结果无法排除采样间隙中存在单帧异常。

### Windows 同窗合成与长时间播放（2026-12-21，#287、#293）

在上述 Windows 10 实机上保留系统动画。候选构建使用同一个 HWND 的两个 DirectComposition 目标。使用 3840×2160、24 fps 的 H.264 六色条，活动标记位于中间，避开左右边界。每次切换播放和暂停前后，在尺寸稳定时连续读取八次画面指纹，核对是否仍在运动。普通窗口客户区为 1280×800，最大化为 1920×1040。

- 用 DXGI Desktop Duplication 读取显卡输出。背景使用灰色，逐帧测量客户区外沿、三行六色条顺序和上下画面边缘。按当前可见窗框计算 16∶9 居中画面的预期边界，误差达到 12 个物理像素判为异常。鼠标位于标题栏时，另测透过半透明控件仍可辨认的颜色边界。系统返回的目标窗口坐标只用于确认操作，不作为过渡帧的可见边界。
- 播放和暂停分别执行 8 轮系统命令、8 轮标题栏点击、24 轮快速往返和两批 10 轮、8 轮的标题栏复测。最后一批在同一进程连续播放超过 180 秒后进行。每轮包含一次最大化和一次还原。共 116 轮，3986 个动作期间的采样未发现边缘分离、缺色或黑屏。128 次单向切换没有漏采，其他切换累计有 222 次桌面更新未独立捕获。统计排除采集启动和鼠标移到按钮上的准备阶段，无法判断漏采帧，也未用高速摄影测面板输出。
- 播放和暂停分别做 8 轮最小化与恢复。400 毫秒后检查隐藏和恢复状态，共 198 个有效样本。左右边、左上角和右下角各慢拖、快拖 2.65 秒。一次暂停快拖未改变宽度，整组重测。有效拖动期间播放 1309 个样本、暂停 1271 个样本，均未漏采，实际画面和窗框的边缘误差均小于 6 个物理像素。虚拟桌面往返 10 次，637 个样本中未发现独立视频窗口，离开后主窗被系统遮蔽，返回后视频和输入焦点恢复。
- 以上是 Windows 10 19045、RTX 3060 Ti、1920×1080 上的原生优化开发构建。未覆盖 Windows 11、RX 5700 XT、多屏混合 DPI 和所有自定义工作台。

### #292 Windows 全屏顶栏（2026-12-21）

同一台 Windows 10 实机用 v0.0.52 播放上述视频时，移到顶部只显示文件名与解码信息。改后实测鼠标到 y=0 或 8 均显示顶栏，移至画面中部后隐藏，悬浮时未出现重复信息条。实际点击退出全屏，客户区恢复到 1280×800。再次进入全屏点击最小化，`IsIconic` 为真，视频窗口不可见。恢复后客户区 1920×1080，视频窗口重新可见。全屏直接点关闭，进程退出码 0。

另在临时构建中连续三次执行 `check_frameless`，覆盖标准与无边框切换、全屏悬停、视频矩形不变、退出后顶栏重新停靠。自动化须等待视口绘制完成，避免在全屏标志改变时读到旧窗口的按钮坐标。报告中的 Windows 11 Build 26300 未在本机实测。

### #259 macOS 图片实测（2026-12-21）

图片功能已在 [v0.0.38](https://github.com/Alpenl/iris/releases/tag/v0.0.38) 首次发布，见[变更记录](../CHANGELOG.md)。本轮在 macOS 27.3 arm64 上使用独立配置和合成素材，仅抓取测试进程自己的窗口。以下两种构建的覆盖范围分开记录。

- **[v0.0.52 正式包](https://github.com/Alpenl/iris/releases/tag/v0.0.52)**。核对 `Iris-0.0.52-macos-arm64.zip` 的 SHA-256 后逐一冷启动打开 17 个样本。GIF、APNG、带独立封面的 APNG、动态 WebP 各采样 10 次，均观察到三帧变化和回到第一帧，WebP 左右半幅按预期合成。静态 PNG、WebP、BMP、17408 × 272 BMP、400 × 40000 长图、透明 PNG、普通及透明 JXL、单条带及双条带 DNG 均出图，双条带 DNG 标明内嵌预览。损坏 PNG 显示第 2/3 张，截断的 DNG 和 JXL 分别显示第 5/6 和 6/6 张，三者都提供重试和下一张。
- **本地 `iris/devtools` 调试版**。运行 `animation`、`gallery`、`reading`、`previews` 的实窗交互与像素校验，确认暂停和恢复、2048 张图库滚动与筛选、返回定位、适应宽度、透明背景切换、坏图跳过、拍摄日期排序及随机播放。另用 `test-photo-transfer.py --allow-desktop --standalone` 通过独立命名板验证 `NSImage` 和文件 `NSURL`，批量导出后原件和目标同名文件的摘要保持不变。
- **随机换轮修复后的调试版**。在同一目录放入一张正常 PNG 和两张坏图，打开正常图后按 `Shift+P`、`P`。连续两轮均经过两张不同的坏图，分别在 15.9 秒和 31.7 秒重新显示正常图的四个色块，随机播放持续开启。另以单元测试覆盖所有文件均损坏时停止播放。

正式包尚未验证暂停、图库交互、系统剪贴板粘贴及文件夹选择器、幻灯片和背景切换。本次记录只覆盖 macOS。

### #259 Windows 图片实测（2026-12-21）

Windows 10 19045、1920×1080，使用 [v0.0.52](https://github.com/Alpenl/iris/releases/tag/v0.0.52) 正式安装版、隔离配置和合成图册。

- 冷启动逐一打开 GIF、APNG 和动态 WebP。每 200 毫秒采样左右两侧，16 次播放采样中看到循环，空格暂停后的 9 次采样保持不变，再次空格后恢复变化。动态 WebP 的左右半帧合成符合样本。
- 用 256 个 PNG 打开图库，按 End、Enter、Esc 回到第 256 张。通过系统文件夹选择器导出，事先写入的同名 `1.png` 保持原值，导出文件为 `1 (2).png`。目标目录共 257 个文件，256 个源文件和 256 份副本逐一核对摘要。
- 400×40000 长图初始完整显示，选择适应宽度后从红绿顶部开始，真实滚轮事件滚至蓝黄底部。透明 PNG 在照片工具菜单切换深色、浅色和棋盘格时，透明区和半透明区随之变化，实色区保持不变。
- 普通和透明 JXL 均显示四个测试色块，两个 DNG 均按方向显示并标注内嵌预览。截断的 DNG 和 JXL 分别显示第 5/6 和 6/6 张，以及重试和下一张操作。
- 另取两张正常 PNG，中间放一张损坏 PNG。按右键保留上一张并明确提示第 2/3 张读取失败，再按右键显示第三张。重新从首张按 P 播放幻灯片，坏图出现时保留首张，约 10 秒后显示第三张，约 15 秒后返回首张。

在 [Windows 托管桌面](https://github.com/Alpenl/iris/actions/runs/50706692737/job/156468127848)的调试版上，9 份照片回执通过，覆盖 2048 张图库及独立接收器读取 CF_DIBV5、CF_HDROP。图像与截图像素摘要一致，文件引用数为 1。后续工作台恢复测试关窗时进程异常退出，该次工作流整体失败。两台 Mac 托管机均缺少加速 OpenGL 3.2，未运行桌面测试。

另在 Windows 10 临时构建中以两张不同的四色 PNG 开启对比模式。窗口在 1800×880 和 720×460 之间往返四轮，八次布局稳定后均保留原生照片模式，左右两张图的四角色块分别匹配各自原图。Esc 正常回到单图。

尚未从 Windows 正式版将图片和文件手动粘贴到第三方应用和资源管理器。vicon 的个人剪贴板未改动。

### #259 Windows v0.0.56 与本地桌面复测（2026-12-22）

Windows x64（`3840×2160 @ 175% DPI / 168 DPI`，`HEAD 6c7aca21`，Python `3.12.10`，Rust `1.100.0`），隔离临时配置，未触碰个人配置目录与系统剪贴板。

- **无头照片测试**：`python -B scripts/dev.py test photo --workspace` 通过 **174 项 / 0 失败**（`iris-core` 68、`iris-app` 53、`iris` 53）。
- **已安装正式版 v0.0.56**（`iris.exe` `65,385,984` 字节，SHA-256 `740b46c332a648c264053e41068b80559354ddbc59f180eabad8406e5468a62b`）：隔离配置下冷启动打开正常合成 PNG（`01-valid.png`）与损坏合成 PNG（`02-damaged.png`）均正常启停且未崩溃（退出码 0）。正式版不含 `IRIS_CONTROL`，本轮未向桌面注入 `SendInput` 测正式版 `Shift+P` 随机幻灯片。
- **本地 `iris/devtools` 调试版实窗照片套件**（`target/debug/iris.exe` `107,186,688` 字节，SHA-256 `6e5f05d8d99bf2f6f54477a69eb0760fe65314b5000aafaba6e0825350344cf8`，不改写剪贴板）：**6 / 8 通过，2 / 8 失败（已定位原因），1 项按设计跳过**：
  - **通过（6 项）**：`test-photo-culling.py`、`test-photo-reading.py`（`Shift+P` 随机幻灯片、坏图恢复与全坏图停止、EXIF 拍摄时间排序、`400×40000` 适应宽度、透明 PNG 深色/浅色/棋盘格）、`test-photo-previews.py`（DNG 内嵌预览、普通/透明 JXL、方向与截断恢复）、`test-photo-pipeline.py`（100 连按、对比模式、1:1 放大、隐私与同名替换）、`test-photo-animation.py`（GIF/APNG/动态 WebP/静态图与 mpv 切换）、`test-photo-gallery.py`（2048 张图库，首屏网格 `75.8 ms`，两次像素确认 `840.3 ms`）。
  - **失败（2 项，如实记录）**：① `test-photo-detail.py`（`exit=1`）——175% 分数 DPI 实机发现（`surface=[2100.0, 1099.0]`）：奇数物理高度 `1099` 使居中的 `4096×3072` 产生半像素纵向偏移 `(1099 - 3072) / 2 = -986.5`，1 像素水平光栅清晰（`0/255`）而 1 像素垂直光栅被双线性模糊为 `127`（其余 `colors=YBGR`、`native=True`、`stage=full`、`4096×3072`、`100%` 均一致）；② `test-photo-mode.py`（`exit=1`，停在全景图 `L384`）——全景图之前步骤全部通过，`Solo/long.png`（`400×40000`）现由 Windows WIC 原生解码（`crates/iris/src/platform/windows/photo.rs` 满足 `40000 <= 65535` 与 `64 MiB <= 200 MiB`，缩放至 `max_edge=8192`）而不再回退 mpv，脚本仍等待 mpv 的 `video-params/h` 导致超时。
  - **按设计跳过（1 项）**：`test-photo-transfer.py` 在 Windows 上会改写系统剪贴板且 `scripts/photo_transfer_receivers.py` 仅允许 GitHub 托管 Windows 运行器执行；`CF_DIBV5` / `CF_HDROP` 编码与逻辑已随 `cargo test --locked --workspace` 通过。
- **未覆盖边界**：本轮未覆盖任何 macOS 正式包/实窗检查，也未从 Windows 正式版手动将图片和文件粘贴到真实第三方应用或资源管理器，且未测正式版交互式 `Shift+P` 随机幻灯片。

### #259 Windows 11 175% DPI 实窗复测与 AVIF 硬件解码修复（2026-12-25）

Windows 11 专业版 `10.0.26300` x64（`3840×2160 @ 175% DPI / 168 DPI`，基线 `aafeb4e3` 加本轮修复，Python `3.12.10`，Pillow `13.0.0`，Rust `1.100.0`，隔离临时配置，未触碰个人配置目录与系统剪贴板）：

- **无头照片回归**：`python -B scripts/dev.py test photo --workspace` 通过 **177 项 / 0 失败**（含本轮新增 2 项 mpv 照片 `auto-copy` 硬件解码单测）。
- **定位并修复 Windows D3D11VA 零拷贝导致 AVIF/mpv 照片滤镜失效**：在具备 AV1 硬解的 Windows 11 实机上运行 `test-photo-matrix.py` 时，第 33 张 `valid/exif/o1.avif` 经 mpv 回退以 `hwdec=auto-safe` 解出零拷贝 `d3d11` 表面，随后 `vf=hflip` / `vflip` / `lavfi=[sidedata=...]` 在 FFmpeg 滤镜图报错（`src: d3d11`，`Disabling filter hflip.00 because it has failed.`），导致 `o2/o4/o5/o7.avif` 初始方向与交互翻转静默失效（且单帧静图已缓存，事后切 `hwdec` 不会重解）。在 `crates/iris-core/src/player/machine.rs`（`effective_hwdec_str`）与 `crates/iris-core/src/player/mod.rs`（`photo_load_options`）统一将 `Hwdec::AutoSafe` 下经 mpv 呈现的 `Kind::Photo` 保持为 `hwdec=auto-copy`（同时保留 `Hwdec::Off => "no"`）。
- **全套非剪贴板实窗照片回归（9 / 9 全部通过；其中 `matrix`/`detail`/`mode` 运行于最终构建 `iris.exe` `120,465,408` 字节 SHA-256 `08dd348bf962d6d3ccce2b26824b44b4d7c808dbb9fb3ddf75281a5a486f13de`，`animation` 运行于修复前三项后的构建 `d5c2cc67...`，其余 5 项未受改动的照片路径运行于 `aafeb4e3` 调试构建 `2cb55ef8...`）**：
  - `test-photo-matrix.py --matrix <portable> --allow-desktop-capture`（`photo_matrix.py generate --portable` 生成并 `verify` 校验 `53` 正例 + `5` 反例）：**55 / 55 渲染行、3 / 3 拒绝与恢复、135 / 135 帧全部通过**（`native=44`, `fallback=11`, `max_error=2`，完整覆盖 8 向 JPG/PNG/WebP/TIFF/AVIF 旋转与镜像、48 MP、`40000×400`/`400×40000` WIC 原生长图、透明通道、灰度/CMYK、中文/Emoji/超长路径与元数据损坏恢复）。
  - 2026-12-22 失败的两项在 175% 分数 DPI 全部复测通过：`test-photo-detail.py` **通过**（`290.06 ms` 命中 1:1 单像素条纹，确认整数像素对齐修复生效）；`test-photo-mode.py` **通过**（`400×40000` WIC 原生解码 `preview=82×8192`，双击锚点误差 `5.68e-14 source_px`，`manual_to_next_ms=5031`，`ready_to_next_ms=5000`）。
  - 其余 6 项实窗脚本全部通过：`test-photo-animation.py`（GIF/APNG/动态 WebP 循环暂停与 3 轮静态/mpv 全景 `panorama.bmp` 切换）、`test-photo-pipeline.py`、`test-photo-culling.py`、`test-photo-gallery.py`（2048 张卡片，首屏网格 `65.4 ms`，两次像素确认 `536.4 ms`）、`test-photo-previews.py`（DNG/JXL 方向、内嵌预览与截断恢复）、`test-photo-reading.py`（适应宽度、深/浅/棋盘格 50% 透明、拍摄时间排序、`Shift+P` 随机幻灯片与坏图恢复）。
- **按设计跳过与未验证边界**：`test-photo-transfer.py` 会覆写 Windows 系统剪贴板，在个人机器上按策略跳过（`CF_DIBV5`/`CF_HDROP` 编码与离线逻辑已随 `cargo test` 及 `test_photo_transfer.py` 通过）；portable 图册不含 `heic`、`icc`、`case_pair`；本轮未运行 macOS，也未验证 Windows 正式版手动剪贴板粘贴至第三方应用/资源管理器及正式版交互式 `Shift+P`。

### Windows 增量升级实测（2026-12-21）

在 Windows 10 19045 上用正式安装版从 v0.0.51 升级至 v0.0.52。应用内先出现差分包的 `.part`，再得到 2,425,518 字节的差分 ZIP。关于页显示校验完成后点击立即重启，`swap.log` 记录 `mode=dir_delta`。旧进程退出，新进程启动，安装目录的 `iris.exe --version` 为 0.0.52，文件 SHA-256 为 `a9c09cadeb88e57319f29e5af5b9e559830770b30aa8aeebdda6f644a5a5c36e`。更新目录仅剩 `swap.log`，旧测试缓存、差分包和暂存目录均已清理。最近播放记录摘要未变，配置中的保存位置上移了 4 像素。

这次下载由 v0.0.51 执行，无法据此推断早先网络报错的原因。HTTP 回归另用回环连接验证完整的定长响应无需等待关闭、截断必须失败、握手中断与正文超限分别报告。另在回环代理测试中让签名请求先遇到 CONNECT 503，再返回 200。更新器在原超时预算内重试，取得签名并完成验证。代理要求认证（407）时只请求一次。

### 可复现的照片图册

完整图册需 macOS 的 Swift、ImageIO、Display P3 和 Adobe RGB 系统描述文件。Pillow 需支持 JPEG、TIFF、WebP、AVIF 和 LittleCMS。选择新的输出目录，生成器拒绝覆盖已有证据。

```bash
python3 -B scripts/photo_matrix.py generate target/photo-cases
python3 -B scripts/photo_matrix.py verify target/photo-cases
python3 -B scripts/dev.py test photo --desktop --matrix target/photo-cases
python3 -B scripts/dev.py report --require-matrix
```

生成与复核会检查素材和清单的一致性。实窗再核对 EXIF 八种方向、旋转与镜像、ICC、透明和半透明合成、灰度与 CMYK、巨幅长图、48 MP、特殊文件名，以及打开损坏或不存在的文件之后的画面和恢复。报告分别计数原生展示和 mpv 回退。单页 TIFF 的八个方向均要求原生展示，并核对旋转和镜像后的实际像素。Windows 还要求 40000 × 400 和 400 × 40000 的 PNG 均由原生路径展示。元数据损坏样本与无法解码的文件分开验证。若需要保留抽样截图，可直接运行 `scripts/test-photo-matrix.py --bin target/debug/iris --matrix target/photo-cases --screenshots target/photo-shots`。仅当截图无色彩标签且已确定显示器配置时，才为该脚本指定 `--display-profile`。

在其他系统用 `generate --portable` 省略 HEIC 和带 ICC 的色块。区分大小写的卷会多测仅大小写不同的同名文件。报告标出实际图册范围，缺少的样本不算通过。翻页时间和细节时间见[测量方法](PERFORMANCE.md#照片翻页与原图细节)。

### 混合媒体与幻灯片

安装 FFmpeg 后给 `test photo --desktop` 加 `--mixed-media`，也可以与 `--matrix` 合用。用 `report --require-photo` 要求 `mode` 这组通过。

[`test-photo-mode.py`](../scripts/test-photo-mode.py) 在原图适应窗口时用 `=` 和 `-` 逐步缩放。普通 PNG 走原生照片管线。脚本从 `interaction.photo_view` 读取缩放和平移量，缩放上限为 6，下限为 −4，单位为以 2 为底的对数。到界后再点同向按钮或按键应保持原值。反向点击一步应回退 0.25，等控件重绘后再点回边界，最后恢复居中适应窗口。

脚本使用独立配置和临时图册。普通窗口要等原生照片加载完成并核对当前路径。隐私窗口从空白状态开始，以加载代次变化和照片就绪为准，另查路径比对请求确实被拒绝。脚本连续发出 `4` 和 `→`，等下一张打开后再查原图的评分。回到原图清除评分，原有色标和时间标记都要保留，`rejected` 必须显式保存为 `false`。用另一个隐私配置重新打开同一张照片，对照详情面板高度，确认评分被拒绝且标记文件逐字节不变。另测缩略图条、菜单、窗口大小、混合媒体翻页和幻灯片。

图册里有三张尺寸相同、四角色块排列不同的 3600 × 2400 图片。脚本核对首次显示、评分翻页、返回原图、幻灯片停止后连按 `→ → ←` 的实际窗口截图。报告保留每帧左上、右上、左下、右下的 RGB 读数，复核时会拒绝黑屏、错位和上一帧残影。截图只在临时配置目录中使用。

幻灯片开始 1 秒后手动回到上一张，核对自动翻页仍跳过视频。`manual_to_next_ms` 从手动按键计到观测到下一条路径，短于默认 5 秒即可判定过早翻页。`ready_to_next_ms` 从观测到就绪开始计时，受轮询和解码影响。精确的剩余时间和旧计时器失效由 `SlideshowState` 单测用固定时间点验证。

报告根据窗口截图宽度与逻辑宽度算出显示缩放比例，再用实际视口、原图尺寸和照片缩放值复算像素比例。双击点偏离两个中心轴，记录视口、点击坐标及平移量，逐轴复算双击前后指针下的源像素，误差不得超过 1 个源像素。32 × 32 图标和 400 × 40000 长图都要达到 1:1。长图走 mpv 回退，脚本确认回退状态后读取 mpv 的输出表面和 `video-zoom`，并核对降采样后的输出宽高，避免误读上一张图的尺寸。

`target/v2-contracts/photo-mode.json` 记录观测值。同名 `.evidence.json` 记录提交、宿主与素材摘要。用 `report` 查看该项是否有效。需要验证 EXIF 方向、HEIC、色彩和翻页延迟时再运行下面的专项脚本。

`scripts/photo-harness.py` 启动独立的 Iris 测试实例，使用私有 Unix socket 或 Windows 命名管道，并通过 `IRIS_SETTINGS`、`IRIS_LOG_DIR` 隔离设置和日志。它把窗口调成 1440×900，通过 `open`、`interaction`、`photo-path-matches`、`get`、`state`、`snap`、`key` 驱动测试。运行中不要操作测试窗口。

```bash
cargo build --release --features devtools
scripts/make-photo-test-media.sh
python3 scripts/photo-harness.py out/ exif heic icc huge flip ui-flip
python3 scripts/icc-report.py out/
```

- 测试项可以单独运行。使用 `probe` 核对首张照片的尺寸、方向和画面色块，保存截图与媒体属性。`renderer` 记录当前后端，原生图记录源尺寸与实际解码尺寸，只有 mpv 后端读取 mpv 属性。
- `python3 -B scripts/photo-harness.py --bin target/debug/iris out/ transforms` 只需启用 WebP 的 Pillow 和可截图的桌面，跳过上面的素材生成步骤。它为 JPEG、PNG、WebP、TIFF 各生成 8 种 EXIF 方向，逐次核对开图、翻转、旋转后的四个角。原生解码还核对应用 EXIF 后的源尺寸，mpv 解码另核对输出角度。只看一个角无法区分部分旋转和镜像。
- `exif` 校验 JPEG 方向 1、3、6、8 和 HEIC 方向 6。原生解码按应用 EXIF 后的源尺寸校验，mpv 解码按滤镜输出角度校验。两者都要求截图的四个象限符合图案，黑屏、上一张残影或错误方向会使检查失败。安装 Pillow 可加快截图解码。
- `heic` 用小图和 48 MP 分块图核对窗口尺寸与画面色块。切换到大图时，上一张残留的色块读数不能作为成功证据。
- 输出：`out/results.json`（每次运行追加一行 JSON）、`out/<测试>-<文件>.png` 截图、`out/iris-stderr.log`。
- `--bin PATH` 可以换一个二进制，用来对比改动前后（例如先把旧版复制出来）。
- `huge` 按图像在留黑边视口内的位置采样，核对灰底、网格及右下角红块。`icc` 在同色样本间插入不同色块，避免把旧画面当作新结果。精确对色前还会核对源图及截图的 SHA-256。
- `flip` 要求每种格式的 20 个文件齐全。首帧、19 次单步、回退和连按 10 次后的路径及尺寸都要匹配。翻页计时截止到当前渲染后端确认目标身份、尺寸和就绪状态。原生路径等待图片升级结束后检查 `photo_source_size` 和 `photo-path-matches`。回退路径读取 mpv 的 `path` 和 `video-params/w`。
- `ui-flip` 使用同一批图片，记录 19 次单步和一次间隔 50 毫秒的 10 次连按。`ack_ms` 是按键发出到确认的最长时间，连按时先全部发送，再逐条核对并保存 `key_replies_ms`。`ready_ms` 从最后一次按键算到目标就绪。`worst_reply_ms` 是按键确认后最慢一次界面查询的往返时间，`probes` 是查询次数。
  - 每轮查询后间隔 10 毫秒，只读 `state` 和 `interaction` 缓存，直到宽度匹配且 `media_ready` 为真。原生图片同时等待 `photo_upgrading` 结束。计时结束后按当前渲染后端核对路径和源宽，避免同步读属性本身阻塞界面。
  - 指标包含进程间通信和调度，不能推断像素上屏时间。比较时请使用相同机器、媒体、窗口和构建配置，分别查看两种格式的分布，保留 `results.json` 原始行。
- `scripts/icc-report.py out/` 使用 Pillow / LittleCMS（`python3 -m pip install Pillow`）将源配置文件转换到显示器色域，与截图内视频区中心最多 100×100 像素的平均值比较。默认允许 3 个色阶误差。脚本优先使用截图内嵌的 ICC，未标记截图需传 `--display-profile 路径`，确认显示器以 sRGB 输出时可传 `--assume-srgb`。
- Windows 的 `snap` 截取可见桌面矩形。确保窗口置顶且无遮挡，并在校验未标记截图时指定采集所用的显示器配置文件。

## 调试控制管道

用法见 `scripts/control-client.py --help`。宿主入口在 `crates/iris/src/debug.rs`，窗口命令处理在 `crates/iris/src/ui/debug_cmd.rs`（除 `state` / `snap` / `key` / `resize` / `open` 外，还支持面向 UI 回归的 `ui_json`、`set_theme <id>`、`set_window_frame <standard|frameless>` 与 `set_dock_style <standard|floating>`，以及切换侧栏页的 `sidebar <playlist|browse|home>`）。

**驱动别人正在用的窗口之前，先发 `state` 看当前状态**：用户可能正在用那个测试窗口，合成的点击和按键会打断他。能用独立实例（如 `photo-harness.py`、`plugin-ui-harness.py`）就不要驱动用户的窗口。

## UI 与插件外观三层验证策略（A1 + B2）

按窗口与控制栏独立切换、空态、顶栏锚点和窄窗溢出等用户操作分层验证。

### Layer 1 · 无头对比度与契约单测（`cargo test --locked --workspace`）

- **主题对比度与示例主题无损回归**（`crates/iris/src/theme/{mod,contrast}.rs`）：六套内置主题的 `text` / `text_muted` / `text_dim` / `text_faint` 在 `window_bg`、`panel`、`hover`、`selected` 与 `overlay` 合成背景上全部 ≥ 4.5:1，且四档亮度严格保序；直接解析 5 套示例主题（`examples/plugins/{cinema-ui,daylight-studio,nordic-glass,pot-studio,slate-minimal}/plugin.json`）喂入 `ThemeTokens::resolve_scaled()`，断言 `danger` 保持红相（`r > g && r > b`）、`accent` 保色相不被洗成灰白/纯黑、前景亮度单调保序、`cinema-ui` / `nordic-glass` / `slate-minimal` 保留半透明 `dock_bg`（`0.78..0.99`），以及 `slate-minimal` 的无边框透明线 `#00000000`、零圆角与 `UiShellSpec` 字段完整生效；并断言空 `UiThemeSpec::default()` 覆写默认 `"graphite"` 时 `accent` / `danger` / `text_dim` / `text_faint` 100% 无损。
- **插件宿主主题与槽位契约**（`crates/iris-plugin-host/src/ui/tests.rs`、`tests/plugin_v2_examples.rs`）：断言非选中插件 `SetTheme` 产生 `dirty.theme == false`；选中插件 `SetTheme { theme: None }` 进入 `Cleared` 返回 `None`（不回滚至 `manifest.theme`）；未授 `Capability::UiTheme` 调用 `select_theme` 返回 `Err(ErrorCode::Denied)`；多插件并发（2 主题 + 3 工具栏共 6 钮 + 2 状态 + 2 叠层）槽位与含 `plugin_id` 稳定元素 ID 一致。
- **壳层布局、叠层与配置 Fail-Closed 契约**（`crates/iris/src/ui/contract_tests.rs`、`controls/fields/tests.rs`、`plugin_ui/mod.rs`、`assets.rs`、`crates/iris-app/src/plugins/tests/`、`crates/iris-core/src/settings/{mod,parse}.rs`）：覆盖分隔线首尾/连续自动折叠、`DockVisibility::for_width` + `MoreMenu` 窄窗溢出完备性（`480/600/960/1440` × `Video/Audio/Photo` × 2 种控制栏 `Standard`/`Floating`）、宽度响应式插件槽位上限（`UiStatus` `2..=6`、`UiToolbar` `2/4/8/12`）、`ResetAppearance` 清空全部静/动态叠层并自动禁用大面积不透明视口遮罩（`w * h > 0.65 && fill && opacity > 0.75`）的非主题插件、大小写不敏感 `<SVG>...</SVG>` 图标解析，以及 `settings.conf` 单一现行 schema 严格校验与损坏/非法文件 Fail-Closed 写回保护（保留磁盘原件不覆盖）。

### Layer 2 · 实窗几何与视觉回归（`debug_cmd.rs` + `scripts/plugin-ui-harness.py`）

`scripts/plugin-ui-harness.py` 复刻 `photo-harness.py` 的独立隔离模式（私有 Unix socket / Windows 命名管道，隔离 `IRIS_SETTINGS` 与 `IRIS_LOG_DIR`，零污染用户配置），借助 `debug_cmd.rs`（严格留在 `debug_assertions || devtools` 门禁内）的 `ui_json`、`set_theme`、`set_window_frame`、`set_dock_style` 与 `snap` 指令执行自动化几何与视觉断言：

```bash
# 1. 无头校验脚本自身的断言与解析辅助函数
python3 -B -m unittest -v scripts/test_plugin_ui_harness.py

# 2. 针对带 devtools 特性的实机构建运行实窗几何与主题视觉回归
cargo build --release --features devtools
python3 -B scripts/plugin-ui-harness.py --bin target/release/iris
```

- `ui_json` 顶层输出 `window_frame`、`dock_style`（不再输出已移除的 `sidebar_tabs`），`shell` 严格仅含 9 个字段：`frameless`、`titlebar_mode`（`docked` \| `overlay_hover` \| `hidden`）、`titlebar_visible`、`hide_dividers`、`viewport_drag_window`、`fit_window_to_video`、`effective_sidebar_width`、`floating_dock_max_width`、`dock_margin`（不再输出 `titlebar_hidden` 与 `dock_mode`）。`bounds` 提供 `presets`、`frame_toggle`、`settings`、`sidebar_toggle` 等实际绘制坐标。检查可见时四个按钮都在窗口内且互不重叠，隐藏时锚点全部清空。`dock_visible` 与 `bounds.dock` 应一致。
- 在 `1440×900`、`960×640`、`560×320` 下遍历 6 套内置主题和 5 套示例主题，每套覆盖两种窗口外框（`standard` / `frameless`）和两种控制栏（`standard` / `floating`）。另查空态、`slate-minimal` 的透明线与无边框悬浮顶栏、插件工具栏、危险色、`ResetAppearance` 前后的截图与叠层，以及隐藏插件侧栏后 2 秒内的重绘增量。

### 控件交互回归

按[打开控件预览](DEVELOPMENT.md#打开控件预览)构建同一版本，在可见桌面依次运行。每条命令自行启动隔离实例，无需预先打开预览。Windows 使用 `target/debug/iris.exe`。

```bash
python3 -B scripts/test-controls.py --bin target/debug/iris --output-report target/controls.json
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --inline-focus
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --playlist-drop
```

- [控件脚本](../scripts/test-controls.py)驱动[四页样例](UI-CONTROLS.md#隔离预览)，按实际控件边界点击，用 GPUI 按下和松开事件检验 Enter 与空格。核对监听次数、焦点、禁用与忙碌、表单冒泡、菜单切换、复制反馈续期和重置。等待渲染就绪后再读取几何与状态。`--output-report` 可省略。
- 表单页组合深浅两种主题、四档尺寸、中英文和 960 × 660、480 × 660 两种窗口，共 32 组。检查长标签换行、两端点击和样例值保留。其余三页另查两个窗口下的英文 XL 布局。照片的真实缩放边界见[混合媒体与幻灯片](#混合媒体与幻灯片)。
- 播放列表拖放专项 `--playlist-drop` 使用隔离配置，在键盘操作后向 GPUI 发送外部文件拖放事件。检查空白处追加、指定行上半区前插、末行下半区追加、首尾双向拖动排序、队列落盘顺序、暂停状态和窗口数。双击手动队列末项后，暂停定位到第 97 秒，恢复播放，核对同一窗口、加载代次和文件的时钟连续前进，直至自然结束并暂停，队列保持不变。`manual_eof` 记录定位、播放采样和结束位置。
- 仍需分别用 Finder 与资源管理器复核系统拖入。双屏投屏时，在控制台「播放列表」核对手动队列顺序和当前项，清空队列后核对来源列表，点播末行后确认主窗同步且列表保留。切换到「当前目录」应仍可浏览文件。
- [输入焦点专项](../scripts/test-window-interactions.py)的 `--inline-focus` 需要附带官方 WebDAV 插件。用临时配置打开添加来源表单，在右键菜单打开时单击另一个可见字段。刷新和继续输入后，按控件几何验证焦点仍在新字段。另查 Esc、菜单外点击和下层按钮隔离。该项不读取字段正文，不提交表单，也不连接远端服务。macOS 上先连续发送 ⌘N、⌘W，不等待新窗口创建完成。在唯一剩余的窗口中执行上述检查，再用 ⌘W 关闭末窗，要求进程在 8 秒内正常退出。报告记录剩余窗口 ID 和退出结果。

这两项是按需运行的实窗回归，不依赖桌面截图。预览中的复制只模拟结果。记录各平台的实际运行情况，编译或无头单测不能证明窗口命中、焦点和输入法行为。

### 无边框窗口、键盘、工具栏和跨窗口预览

使用可显示窗口的桌面会话、`ffmpeg`（含 `libx264`）和 Rust 的 `wasm32-unknown-unknown` 目标。实窗测试创建临时配置、独立控制端点、本地测试插件和无声视频。把窗口留在屏幕上，依次运行，避免其他窗口遮挡或抢焦点。无头 CI 可以测试快照和规则，实际点击、切换窗口及截图仍需要桌面。

```bash
cargo build --locked -p iris --features devtools
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --output-report target/windows.json
# macOS 上交换关闭顺序，确认剩下的窗口仍能使用原图并生成新预览
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --close-first --output-report target/windows-first.json
```

- 先让本机 HTTP 服务暂缓发送视频首字节，关闭持续贴合，进入无边框并收起停靠侧栏。确认视频还没就绪，再放行字节。视频应填满窗口，画面比例为 16∶9，持续贴合仍保持关闭。
- 以 `1080×480` 窗口播放 16∶9 测试视频，打开停靠侧栏，点击顶栏边框按钮。分别核对停靠与收起后的 `video_rect`。在上沿唤出顶栏，依次实点工作区、设置、侧栏，检查画面没有移动，收起两次的尺寸相同。手动改为 `480×320` 后，开关底部抽屉应保持窗口大小，点击边框按钮应恢复标准模式。
- 在命令面板键入 `p`，执行 `refresh-plugin-modal` 模拟发现插件时刷新空弹窗，再输入空格和 `a`。核对焦点、缓冲区和暂停命令计数。退出面板后按两次空格，播放器应各收到一次切换，实际暂停状态先关再开。
- `scripts/tests/toolbar_fixture.py` 编译只有工具栏和状态权限的测试插件。底栏实宽 1440 时，四档字号应分别容纳 8、4、4、2 个按钮。宽 960、标准字号时应为 2 个。逐组点击最后一个内联按钮和第一个溢出项，核对插件回传的动作编号。再把窗口从 960 缩到 700，检查独立状态按钮移到「更多」、不在工具栏的 +N 菜单中重复显示，并点击核对插件回执。独立的快照反例见 `scripts/test_plugin_ui_harness.py`。`TOOLBAR_BASELINE_BUTTONS` 只用于估算可收回的宽度。
- 两个窗口各自保留音量、暂停状态和预览。把临时保存目标改成目录，开启隐私模式，确认两窗运行时生效且显示待保存。打开设置，点击「重试保存」，验证写入仍失败时保留提示。恢复原路径后再次点击，核对文件已保存隐私选择，两窗都解除待保存状态。关掉隐私模式再读一次文件。每次切换都应使各窗的旧预览失效一次，当前视频仍可生成新帧。另用 `iris-app` 的双窗测试导入两份隐私选项相反的备份，重复投递同一快照，核对旧任务不会回填或改写公共队列。
- `interaction` 仅在调试或 `devtools` 构建可用。观察实际绘制的悬停图像 ID 和时间桶、滚动区域内已绘制的目录封面以及缓存项数。只有命中目标桶的画面才算通过。相邻桶占位、请求已发出、仅仅进入缓存都不够。

### 视频播放、连续点击和拖动定位

在空闲图形桌面上使用带开发控制通道的 Iris。需要 Python 3.12、带 libx264 的 FFmpeg 和 ffprobe。默认二进制为 `target/debug/iris`，可通过 `--bin` 和 `--build release` 指定带 devtools 的优化版。`--commit` 声明二进制的实际来源，脚本会核对版本与构建类型。Windows 需要显式传 `--allow-desktop-capture`，它会读取测试窗口对应的桌面区域。请关闭通知，让窗口保持可见且无遮挡。

```bash
python3 -B scripts/dev.py bench video capture baseline --commit HEAD --runs 2
python3 -B scripts/dev.py bench video verify baseline
python3 -B scripts/dev.py bench video capture software --commit HEAD --hwdec no --cases 2160p60
```

首次运行在 `target/performance/video/fixtures` 生成约 40 MB 的两段 16 秒 H.264/AAC 测片，逐帧核验色标编码的帧号。每个标签只写一次 JSON 原始记录和 Markdown 摘要。可用 `--results-dir` 指定另一目录，用 `--fixtures-dir` 跨版本复用同一套测片。只读复核需要保留 JSON 和对应的测片目录，复核不启动应用或编码器。缺少测片、文件变动、失败或不完整的交互都会返回非零。

- 每种分辨率用两个新进程和临时设置，系统文件缓存保留。无截图进程先连续播放 5 秒，从开始和结束时的 mpv 计数算出丢帧增量，区分输出丢帧和解码丢帧。用 hwdec-current 确认实际解码器。CPU 100% 对应一个逻辑核心，RSS 为离散采样。
- 单次定位后连续点击八处，再按住时间轴往返拖动到 6.7 秒。输入按计划发送，不逐条等待回执。分别记录控制通道回执、应用缓存到目标、两次 seeking=no 之间确认 mpv 位置和暂停状态的时间。跳转中即使 time-pos 已命中也要继续观测，12 秒上限从最后一次指针输入算起。连续点击可合并，拖动必须观察到真实移动、快速跳转和松手后的精确跳转。
- 截图进程先取得符合目标的窗口帧，再同步读取 mpv。首次正确截图给出窗口出现该帧的时间上界。最终帧与暂停位置最多相差 2 帧，目标允许 5 帧误差。两个进程的读数不能相减推算解码到屏幕刷新的延迟。
- 拖动后再连续点击两处，立即按 Shift+左。校验两次精确定位的计数、回到开头的暂停位置和实际画面。最后停在第 15 秒检验实际绘制的预览。比较性能时应保持素材哈希、显示环境、构建模式和输入序列一致，交替测量多轮。后台构建、截图耗时和系统负载均会影响结果。

### 对比预览资源

```bash
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --sweep 5 --output-report target/timeline.json
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --covers 4 --output-report target/covers.json
```

时间轴先反复访问 8 个桶，再逐轮访问 72 个桶，超过 64 张的上限。目录测试创建 112 个本地硬链接，使用键盘逐行滚动，超过 96 张的上限。每轮核对实际绘制的 ID 和缓存容量。macOS 上可用 `vmmap` 时还采集进程物理占用和 `IOAccelerator (graphics)` 的驻留量。比较同一台机器、相同构建模式、相同工作集的多轮趋势。它们无法直接给出图集键数、显存总量或像素擦除保证。报告旁的 `.log` 包含调试命令和临时路径，分享前应检查内容。

### 确定性故障回归

```bash
cargo test --locked -p iris-core --lib -- player::machine::tests::coalescing player::preview:: settings:: logging:: store::tests::
cargo test --locked -p iris-app --lib -- workbench:: model::tests::
cargo test --locked -p iris --bin iris -- ui::state:: ui::plugin_ui::
```

事件合并测试用正向参考模型对照生产实现。短序列穷举并检查幂等性，长批次固定种子覆盖位图边界及堆分配。重现时保留批次和种子。三个独立用例分别阻止将 `Paused` 当作可合并属性、忽略条目 ID 和复用第一个位图字。真实会话、队列溢出和过期回调另有测试。图片测试按“取出任务、切换、交付旧结果、完成新请求”的顺序驱动队列，无需用延时猜测线程进度。

### Layer 3 · 提交前全量门禁与 macOS / Windows 实机点验清单

```bash
python3 -B scripts/check-project.py
cargo fmt --all -- --check
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings
python3 -B scripts/build-official-plugins.py --check --output Resources/Plugins
```

以下验收要点已对齐现行正交壳层与 Fail-Closed 架构（Windows 列标注的 v0.0.29 记录仅作历史基线参考，新版本须按现行矩阵在 macOS 与 Windows 分别复测）：

| 检查项 | 验收要点 | macOS | Windows |
|---|---|---|---|
| 空态与首次启动 | 首次冷启动默认收起侧栏（`directory_open = false`）、纯媒体底栏隐藏、左上 `SidebarToggle` 与右上 `Settings` 清晰可见 | 未执行（以 CI 为准） | 通过（v0.0.29 历史实窗基线） |
| `Theme × WindowFrame × DockStyle` 矩阵 | 切换内置与 5 套示例主题（含 `slate-minimal`），验证正交外框（`standard` / `frameless`）与控制栏（`standard` / `floating`）及 `theme.shell` 生效 | 未执行（以 CI 为准） | 待按现行正交矩阵复测（v0.0.29 曾过旧矩阵） |
| `Floating` 避让侧栏与自动隐藏 | `Floating` 下收起侧栏支持顶缘悬浮唤醒与底栏静置自动隐藏（字幕安全区同步）；展开侧栏自动切换顶部常规停靠，窗控与侧栏无遮挡 | 未执行（以 CI 为准） | 通过（v0.0.29 历史实窗基线） |
| 窄窗溢出与分隔线折叠 | 缩窄窗口至 `560×320` / `480px`，验证底栏无 `\| \|` 冗余分隔线、隐藏控件完整收纳进 `MoreMenu` 顶部且弹窗坐标不偏移 | 未执行（以 CI 为准） | 通过（v0.0.29 历史实窗基线） |
| 主题对比度、字体与叠层护栏 | 5 套示例主题下 `danger` 保持红相、`cinema-ui`/`nordic-glass`/`slate-minimal` 保留半透明底栏、全局字体受 `ThemeFonts` 控制、`iris.guides` 斜线参考线正常，且 `ResetAppearance` 清空全部静/动态叠层并自动禁用大面积不透明遮罩循环插件 | 未执行（以 CI 为准） | 部分通过（v0.0.29 色彩/对比度/无边框壳层通过；本机桌面会话 `snap` 返回 `0x80070005`，未执行像素差对拍） |
| 多插件槽位封顶与零空转 | 并发挂载多插件时 `UiStatus` 宽度响应式 `2..=6`、`UiToolbar` 宽度响应式 `2/4/8/12` + `+N` 溢出浮层正常；隐藏插件侧栏静置 2s `renders` 增量为 `0` | 未执行（以 CI 为准） | 部分通过（v0.0.29 隐藏侧栏静置 2.0s `renders` 增量为 `0`；未构建 `watch-stats` Wasm 槽位压测） |
| Fail-Closed 保护、`ResetAppearance` 与便携备份 | 损坏或含非法键的 `settings.conf` 触发 Fail-Closed 且零覆盖写回；`⌘⌥⇧R` / `Ctrl+Alt+Shift+R` 一键恢复默认外观；便携备份只打包选中的设置、快捷键、预设和书签，排除凭据与记录 | 未执行（以 CI 为准） | 通过（v0.0.29 `Ctrl+Alt+Shift+R` 恢复 + 损坏 `settings.conf` Fail-Closed 字节零改写） |

## 解析器语料回放与回环 Relay 合成吞吐基线（R-01）

### 三类解析器测试边界

仓库严格区分以下三类测试，不互相替代：

1. **确定性语料回放**：`crates/iris-base/src/net/fuzz_net.rs` 的单元测试在每次 `iris-base` 测试运行时遍历 `fuzz/corpus/{chunked,hls,http_head,range}/` 全部 30 份语料（目录布局兼容 `cargo-fuzz`），逐项喂入 `fuzz_net::exercise`（按 `parse_lines` 抽取 HLS 标签值与段 URI 驱动内层属性/标量/URL 解析器）并核对关键接受/拒绝分支。
2. **有界确定性 PRNG 变异**：在同一测试模块内按 `IRIS_FUZZ_SEED`（默认 `0x495249535632`）与 `IRIS_FUZZ_ITERATIONS`（默认 `2000`，上限 `20_000_000`）对全部语料种子做有界确定性字节变异回放。
3. **覆盖率引导的持续 fuzz**：需要独立插桩工具链与常驻战役，归入下方「遗留验收」表（`L-02`）在首发 `0.1.0` 前执行。

```bash
# 运行确定性语料回放、解析分支校验与默认 2000 轮有界变异
cargo test --locked -p iris-base --lib net::fuzz_net::tests:: -- --nocapture

# 加大有界变异轮数（例如 100,000 轮）
IRIS_FUZZ_ITERATIONS=100000 cargo test --release --locked -p iris-base --lib net::fuzz_net::tests:: -- --nocapture
```

### 回环 Relay 合成吞吐基线

为聚焦受本轮重构影响的本地回环传输层（避免把 `iris-mpv` 硬解器、GPU 驱动与桌面合成器的温控噪声混入传输门禁；UI 过度重绘风险由 `ui/contract_tests.rs` 与隐藏态 0 Hz 渲染门控断言覆盖），`iris-core` 与 `iris-plugin-host` 各提供一个 `#[ignore]` 纯内存合成回环吞吐基准测试（固定 `64 MiB` 载荷，连续运行 `5` 轮，输出耗时/吞吐中位数及四分位距 `IQR`、极差占比等离散度指标）：

```bash
# 1. iris-core 直连 HTTP 回环代理中继（PlaybackRelay，5 轮 × 64 MiB）
cargo test --release --locked -p iris-core --lib player::relay::tests::bench::loopback_relay_synthetic_throughput_baseline -- --ignored --exact --nocapture

# 2. iris-plugin-host 插件流能力回环中继（stream::relay::Relay，5 轮 × 64 MiB）
cargo test --release --locked -p iris-plugin-host --lib stream::tests::bench::loopback_relay_synthetic_throughput_baseline -- --ignored --exact --nocapture
```

- **回归判定规则（10% 二次独立复测噪声规则）**：在同机、同构建配置（`--release`）与空载环境下对比改动前后，仅当吞吐中位数退化超过 **10%**（或单轮耗时中位数增加超过 **10%**）且在**第二次独立复测**中仍然复现时，才判定为性能退化；单次偏差不超过 10% 或复测未复现视为操作系统调度抖动。

## 重构回归清单（#26 / R-01 ～ R-14）

汇总历史已关闭 Issue（#1、#15、#2/#9）待重构后复验的实机 GUI / 双屏 / 设备重置 / 旧资料迁移点验项，以及本轮子任务（`R-05`、`R-07`、`R-08`、`R-10`、`R-11`、`R-12`）关联的平台回归项。

- **状态取值**：`未执行` / `通过` / `阻塞`（仅限 Windows 原生图形/解码管线的专属项在 `macOS` 列标为 `—（Windows 专属）`）。
- **收口门禁**：子 Issue 在代码合入且自动化 CI 通过后即可关闭。`#26`、`#66` 关闭时本表尚未走查，剩余走查由 `#114` 跟踪：下表所有适用项须在 **macOS** 与 **Windows** 实机走查为 `通过`，或标为 `阻塞`、写明原因并移入下方遗留验收表，`#114` 方可关闭。

| 功能域 | 回归检查项 | 来源 | 触及重构项 | macOS | Windows |
|---|---|---|---|---|---|
| 停靠侧栏与布局 | 设置弹窗切换「显示停靠目录」，主窗口立即展开/收起并滚至当前项 | #1 | `R-11`、`R-12` | 未执行 | 未执行 |
| 停靠侧栏与布局 | 切换停靠目录开关后退出重开，状态与 `settings.conf` 的 `directory_open` 一致 | #1 | `R-12` | 未执行 | 未执行 |
| 停靠侧栏与布局 | 混用 `Tab`、`⌘F`/`Ctrl+F`、命令面板切换目录/插件侧栏与设置开关保持同步 | #1 | `R-09`、`R-11`、`R-12` | 未执行 | 未执行 |
| 时间/快捷键与播放控制 | 底栏时间、悬停气泡、章节菜单、OSD 及原生 A-B 循环（含 `>1h` `H:MM:SS`）格式一致 | #1 | `R-10` | 未执行 | 未执行 |
| 时间/快捷键与播放控制 | 设置 → 快捷键中 `R / Shift+R / H / Shift+H` 展示与实际视频/看图旋转、水平/垂直翻转行为一致 | #1 | `R-10`、`R-12` | 未执行 | 未执行 |
| 外观风格与恢复默认 | 内置与示例插件主题（含 `theme.shell`）配合正交外框（`standard` / `frameless`）与控制栏（`standard` / `floating`）切换正常，`Floating` 展开侧栏自动停靠，`⌘⌥⇧R` / `Ctrl+Alt+Shift+R` 恢复默认外观正常 | #38 | `R-12` | 未执行（以 CI 为准） | 待按现行正交壳层复测（v0.0.29 历史实窗验证） |
| Windows D3D11 视频层 / ICC / 设备重置 | Windows `d3d11va` 硬解、`FLIP_SEQUENTIAL`、窗口/最大化/全屏切换与实时拖拽缩放正常 | #1 | `R-10`、`R-12` | —（Windows 专属） | 未执行 |
| Windows D3D11 视频层 / ICC / 设备重置 | Windows 跨显示器移动窗口时后台 ICC 配置文件自动更新且播放不中断 | #1 | `R-10` | —（Windows 专属） | 未执行 |
| Windows D3D11 视频层 / ICC / 设备重置 | Windows D3D11 设备重置（`DXGI_ERROR_DEVICE_REMOVED`）/ 锁屏唤醒后视频与照片画面正常恢复，DirectComposition 叠层正常 | #1、#15 | `R-10`、`R-12` | —（Windows 专属） | 未执行 |
| 原生视频层与停机契约 | 正常关窗、`⌘Q` / `Alt+F4` 与退出路径严格先销毁 `VideoSurface` 再执行 `Session::shutdown()`，退出码 `0` 且不卡死 | #36、#38 | `R-10`、`R-12` | 未执行（以 CI 为准） | 通过（v0.0.29 多轮实窗退出码 `0`、0 残留） |
| WIC 缩略图与 EXIF | 照片缩略图条（`G`）解码（Windows 走原生 WIC，macOS 走平台图像管线），JPEG/HEIC/PNG 含 EXIF 方向（1/3/6/8）方向与色彩正常 | #1 | `R-11` | 未执行 | 未执行 |
| 中文 IME / 浮层 / 置顶 / 防休眠 | 目录虚拟滚动、拖拽调宽、搜索栏与命令面板中文 IME 组合输入、两段式 `Esc`、剪贴板粘贴及文本框按键隔离（`!TextInput`）正常 | #1 | `R-11`、`R-12` | 未执行 | 未执行 |
| 中文 IME / 浮层 / 置顶 / 防休眠 | 右键上下文菜单、锚定浮层互斥、窗口置顶（`T`）与活跃视频播放期间防休眠（暂停/停止释放）正常 | #1 | `R-10`、`R-12` | 未执行 | 未执行 |
| Wasm 插件启停与增强/网络流 | Wasm 插件（`pulley64` 沙箱，含官方 `iris.guides` / `iris.webdav` 与示例插件）加载、启停与退出正常（Windows 无控制台弹窗，退出后零残留线程/私有临时目录） | #1（替代表征）、#13 | `R-08`、`R-09`、`R-12`、`R-13` | 未执行（以 CI 为准） | 通过（v0.0.29 内置 `iris.guides`/`iris.webdav` + 5 示例主题加载、退出 0 残留） |
| Wasm 插件启停与增强/网络流 | 媒体增强（外挂字幕/音轨、LUT、时间轴章节/热力）、插件远程缩略图与视口时间窗口叠层（时钟同步与暂停停刷）正常 | #34 | `R-08`、`R-09`、`R-10` | 未执行 | 未执行 |
| Wasm 插件启停与增强/网络流 | 直连网络流、受控 HLS 重写播放、插件三模流（`DirectHttp` / `RandomAccess` / `VirtualHls`） | #32、#33 | `R-03`、`R-06`、`R-07`、`R-08` | 未执行 | 未执行 |
| 单实例转发 | 单实例 IPC 转发（`crates/iris/src/instance.rs`）：二次打开含空格/中文路径的本地媒体与字幕正确转发至主实例（macOS 同步核验外部打开入口） | #1 | `R-11`、`R-12` | 未执行 | 未执行 |

## 遗留验收与历史核销追踪（#1–#19）

### 遗留验收表

以下收录与本轮模块结构重构解耦的发版前验收项及架构重评触发项（源自 `#26` 核销表中的 `#2`、`#5`、`#6`、`#7`、`#8`、`#9`、`#18`）：

| 编号 | 验收项目 | 来源 Issue | 当前状态与已落地基础 | 触发条件 | 负责角色 | 完成证据要求 |
|---|---|---|---|---|---|---|
| `L-01` | 架构文档 `A01`–`A15` 逐项版本、夹具与实测证据汇总归档 | #2、#9 | `A01`–`A14` 单测与契约测试已随 `#3`–`#9` 合入 `main`（`A09` 长直播滚动在 `R-07` 补齐）；尚缺统一发版归档矩阵 | 首发 `0.1.0` 正式发版前 | 发布负责人 / 插件运行时维护者 | 在文档或发行验收报告中为 `A01`–`A15` 逐项填写锁定提交 SHA、复现命令/夹具、测试平台与真实输出摘要 |
| `L-02` | 覆盖率引导的持续 fuzz 战役（ABI、包解码、URL/HTTP 头、HLS 清单、`Range`） | #2、#9 | 确定性语料目录 `fuzz/corpus/` 与有界变异回放已由 `crates/iris-base/src/net/fuzz_net.rs` 挂载并在每次 `iris-base` CI 测试运行；未启常驻覆盖率引导战役 | 首发 `0.1.0` 正式发版前，或修改零信任解析器边界时 | 安全与网络/宿主维护者 | 使用 `cargo-fuzz` / LibFuzzer 对各解析目标执行持续语料战役，零崩溃/零内存越界/零超时，并将最小化新边界语料沉淀回 `fuzz/corpus/` |
| `L-03` | 跨平台构建、包发现、`pulley64` 编译/实例化与整机性能基线报告（`A15`） | #2、#9 | Windows x64 下 `pulley64` 编译/实例化/峰值工作集 p50/p95 已记录于 `PLUGIN_V2_DECISIONS.md` §3.1.1；缺 macOS Intel/ARM64 与多平台完整发版性能矩阵 | 首发 `0.1.0` 正式发版前 | 发布负责人 / 平台维护者 | 在 macOS ARM64、macOS Intel、Windows x64 固定设备与固定素材上记录包发现、签名/安装、冷/热启动、编译/实例化、CPU、峰值 RSS、帧时间与回收时间的 p50/p95 实测表（未测平台保留待验，不得标为通过） |
| `L-04` | 受控网络 10 分钟持续供给吞吐（≥ 1.25× 峰值码率）、内存与下溢实测（`A15` 传输项） | #6 | 本地回环 `64 MiB × 5` 合成吞吐基线已由 `R-01` 建立并在 `R-07` 复核；缺 10 分钟长时高码率整机供给记录 | 首发 `0.1.0` 正式发版前 | 传输与播放核心维护者 | 固定 4K 素材哈希与可控延迟回放夹具连续运行 10 分钟，记录供给速率与素材峰值码率比值、内存曲线及零管道下溢日志（严格区分目标阈值与实测值） |
| `L-05` | 视口时间窗口叠层高刷帧时间与 CPU 开销实测（`A15` 叠层项） | #8 | 10,000 cue / `4 MiB` 窗口分页与暂停停刷逻辑已合入；缺固定设备 60/120Hz 帧时间分离实测 | 首发 `0.1.0` 正式发版前 | UI 与图形渲染维护者 | 在固定 macOS / Windows 设备上测量满载叠层播放与暂停态帧时间 p50/p95 及 CPU 占用，独立区分叠层动画重绘与其他 UI 唤醒 |
| `L-06` | 原生 A-B 循环高精度边界真实媒体夹具与标注持久化终验（`A13`） | #8 | `Store` 标记持久化（不改原文件）与 3 次循环基础回归已在 `player_scoped_plugin` 覆盖；缺稀疏关键帧/边界真实媒体精度夹具 | 首发 `0.1.0` 正式发版前 | 播放核心维护者 | 使用固定 GOP/音频采样率真实媒体夹具记录原生 A-B 循环起止点误差边界、重启持久化一致性与源文件哈希不变证明 |
| `L-07` | 真实自建公网/NAS 与动态公网 CDN 联调及未知 Origin 拦截实测 | #5 | 本地回路契约、SSRF/IPv4-mapped IPv6/DNS 钉扎与跨源凭据剥离单测已全覆盖；缺真实公网/NAS/CDN 联调归档 | 首发 `0.1.0` 正式发版前 | 网络与连接器维护者 | 真实公网/自建 NAS（含 HTTPS 与私有 Origin 授权）及多跳动态 CDN 实测通过，捕获未知 Origin 触发宿主确认弹窗且零静默增权证据 |
| `L-08` | 全平台干净新装与存储损坏 Fail-Closed 保护演练（`A14`） | #2、#9 | 协议 2 切换已在 `43eee92` 完成，早期 `v1` 资料迁移已按零历史兼容准则退役；缺双平台干净新装与故障注入 Fail-Closed 演练归档 | 首发 `0.1.0` 正式发版前 | 发布负责人 / 存储维护者 | 在 macOS 与 Windows 上分别验证干净新装（含随包官方插件自举）及模拟配置/存储损坏或锁冲突时保留原文件与系统凭据不覆写 |
| `L-09` | 正式版本号（`0.1.0`）发布授权与版本门禁切换 | #2 | `scripts/release/package.py` 与 `.github/workflows/release-build.yml` 当前强锁 `0.0.x` 版本门禁，防止设计决议被误当发布授权 | 准备切出首个正式发行版 `0.1.0` 时 | 项目维护者（Owner） | 全部 `L-01`–`L-08` 与双平台重构回归清单核销完成后，获得显式发布授权并在独立发布 PR 中同步调整版本门禁与签名公证流水线 |
| `L-10` | `external_tool`（公网 `yt-dlp` 任务专属代理与 BYOB 外部工具适配器）退役与未来重评 | #7 | **已于 `0.0.2` 退役**（见 `docs/PLUGIN_V2_DECISIONS.md` §4.1：因零调用方与高隔离维护成本，已移除 `external_tool`、`export_files`、`tools/` 与 `process_tree/`，仅保留 `FileExecutor` 私有临时产物与 `HashCurrentMedia`；特殊地址 DNS 出口拒绝测试已在 `iris-base` 保留） | **未来重新立项引入外部原生工具/子进程能力时触发**（不阻塞 `0.1.0`） | 安全与插件运行时维护者 | 独立架构与安全立项评审；恢复并扩展任务专属代理正向解析与特殊地址 DNS 出口拒绝实测、Windows Job / Unix 进程组回收与零宿主凭据泄露完整证据 |
| `L-11` | WIT / WebAssembly Component Model 协议层迁移重评 | #18 | 当前保持严格有界 JSON + `Id`/`WireU64` + 裸字节 `Blob` 句柄表（`iris-api` 仅依赖 `serde`） | 满足 `docs/PLUGIN_V2_DECISIONS.md` §4.5 任一重评条件时（官方维护 ≥2 套非 Rust SDK 出现同步偏差、控制面 JSON CPU >5% 或胶水变体 >30 个，且 `pulley64` 无可执行页开销达标） | 插件协议与运行时维护者 | 同机基准对比报告（体积、冷编译耗时、无 `tokio` 同步宿主调用延迟）与跨语言 Guest 兼容迁移方案 |

### 历史已关闭 Issue（#1–#19）核销索引

确保 `#1`–`#19` 的全部未勾项与已完成项均可在此单点追溯（完整评审记录见总跟踪 `#26`）：

| 原 Issue | 核销状态 | 承接位置或完成代码证据 |
|---|---|---|
| #1 | 12 项待实机复验 + 1 项替代表征 | 全部 13 项（停靠目录、时间/快捷键、Windows D3D11/跨屏 ICC/设备重置、WIC 缩略图、中文 IME/浮层/置顶/防休眠、子进程插件退役后替换为 Wasm 启停无残留、单实例转发）均已收入上方**重构回归清单** |
| #2 | 6 项已完成 + 5 项分流追踪 | `#3`–`#9` 工作包实现均已合入 `main`（协议 2 原子切换提交 `43eee92`）；旧资料迁移入**重构回归清单**与 `R-05`（#31），确定性语料与传输基线由 `R-01`（#27）落地，发版前归档/持续 fuzz/全平台性能/回退演练/发布授权分别对应 `L-01`、`L-02`、`L-03`、`L-08`、`L-09` |
| #3、#4 | 已完成 | 关闭时复选框已全部勾选完毕（包格式、`pulley64` 编译、ABI v2、双实例异步调度与 `Ledger` 资源账本） |
| #5 | 单测已完成 + 实网联调待发版前执行 | 本地回路与网络策略单测已合入（PR #22、#23）；真实公网/NAS/CDN 联调对应 `L-07` |
| #6 | 部分由 `R-01`/`R-07` 承接 + 整机项入遗留表 | `A09`（长直播窗口滚动、上下文刷新与旧能力撤销无越权）由本轮 `R-07`（#33）自动化契约测试完成；`A15` 回环传输子集由 `R-01`/`R-07` 覆盖，10 分钟整机供给指标对应 `L-04` |
| #7 | 已退役（`0.0.2` 范围收敛） | `external_tool` 已按 `PLUGIN_V2_DECISIONS.md` §4.1 退役，`iris-base` 保留特殊地址 DNS 出口拒绝单测；未来重评触发条件见 `L-10` |
| #8 | 基础单测已完成 + 精度/高刷实测入遗留表 | 标注持久化与 A-B 循环基础单测已覆盖；高精度真实媒体夹具与叠层帧时间/CPU 实测分别对应 `L-06`、`L-05` |
| #9 | 实现已合入 + 发版归档入遗留表 | 官方插件自举与切换已合入（PR #21 等）；旧资料迁移走查入**重构回归清单**，`A01`–`A14` 汇总归档、`A15` 多平台报告与持续 fuzz 分别对应 `L-01`、`L-03`、`L-02` |
| #10 | 已完成 | 历史 PR #23（`ae05c25`）拆出 `iris-net`（`R-03` 更名为 `iris-base`）与 `iris-plugin-host`；`clippy.toml` `disallowed_*` 与 `RenderHandle::new` 隔离门禁已在 `scripts/check-project.py` 生效 |
| #11 | 已完成 | PR #24（`ce88233`）收敛至 `PlayerMachine` 枚举；无 `libmpv` 状态转移单测位于 `player/machine/tests.rs`，HLS 钩子 mpv 版本契约位于 `player/relay/tests.rs`，状态流转已载入 `docs/ARCHITECTURE.md` |
| #12 | 已完成 | PR #25（`1d5a869`）解除 `ui/kit` 对 `IrisWindow`/`AppModel` 依赖，拆出区域实体与 `DirtyRegions`，消除 `render()` 副作用，并保留 `ui/contract_tests.rs` |
| #13 | 2 项已完成 + 1 项尾项由 `R-13` 收口 | 单窗口会话决议已载入 `PLUGIN_V2_DECISIONS.md` §3.4，`Inbox` 已合并为单 `Mutex<InboxState>`；残留的 `files/artifact.rs` 进程级 `QUEUE` 收归 `PluginHost` 生命周期及 `instance.rs` `NEXT_HANDLE` 文档化由本轮 `R-13`（#39）完成 |
| #14 | 已完成 | `pulley64` 与 JIT / Helper 进程对比数据已载入 `PLUGIN_V2_DECISIONS.md` §3.1.1；PR #21（`ee6d4c1`）已移除 `allow-unsigned-executable-memory` 并由 `scripts/test_package.py` 强校验 |
| #15 | 3 项已完成 + 1 项实机复验 | PR #24 已迁出 Windows 设备恢复逻辑，`VideoSurfaceBackend` 统一双端接口，`windows`/`windows-sys` 已统一为 `0.61`；Windows D3D11 设备丢失恢复与 DirectComposition 叠层实机复验已收入**重构回归清单** |
| #16 | 已完成 | 18 类 `ThreadRole` 预算已载入 `docs/ARCHITECTURE.md` 并由 `check-project.py` 强制门禁；PR #22（`970766b`）已统一 `CancelToken` 与 `Deadline` |
| #17 | 已完成 | `DECISIONS.md` §2.13 已升级为零配置跟随系统网络架构（移除内置 DoH，原生支持系统代理与 TUN Fake-IP 域名解析），`validate_header_pairs` 单一实现与 `fuzz_net` 解析回归均已合入 |
| #18 | 已完成 | PR #21（`ee6d4c1`）拆分 `Id` 与 `WireU64`；`sensitive_keys` 与 `CredentialVault` 自动脱敏已落地；WIT 重评条件见 `PLUGIN_V2_DECISIONS.md` §4.5 与上方 `L-11` |
| #19 | 已完成 | `scripts/build-official-plugins.py` 锁定 `linux/amd64` 容器跨主机逐字节复现，CI 全平台执行逐字节归档比对与无宿主路径泄漏检查（见 `PLUGIN_V2_DECISIONS.md` §4.6） |

## 实测结果

### GPUI 0.3.0 迁移回归（2026-12-14）

在 `origin/gpui-0.3.0` 的 `6552d856` 上修订窗口管理、视频底层窗口和输入处理。以下结果对应本轮改动。

- macOS arm64 的 `cargo test --locked -p iris --bin iris --features iris/devtools` 通过 277 项，含触摸缩放序列、无效距离和队列满时的增量处理。工作区全目标严格 Clippy、格式及仓库门禁通过。`block 0.1.6` 仍有上游未来不兼容警告。
- macOS 实窗使用隔离配置与 devtools 调试构建。`--inline-focus` 连续 6 次均留下第 2 窗，官方 WebDAV 表单可继续交互，关闭末窗后正常退出。窗口交互脚本的两种关窗顺序和控件脚本的 32 组布局均通过。
- 插件界面首轮在 960×640 等待控制栏几何超时，状态为可见但没有测量值。开启日志与截图记录后连续重跑两次，每轮 132 组主题、窗口外框和控制栏组合及恢复外观均通过，隐藏插件侧栏后 2 秒内重绘增量均为 0。首次超时原因未定位。官方插件包与源码摘要校验通过。
- Windows x64 仅做 Rust 交叉检查。在临时副本中使用 MSVC 目标标准库，跳过应用资源及 mpv、ring 原生构建，BLAKE3 使用纯 Rust，运行 `cargo clippy --locked --target x86_64-pc-windows-msvc -p iris --all-targets --features iris/devtools --no-deps -- -D warnings` 通过。无效 HWND 测试仅编译检查。原生资源、着色器、链接和运行仍需 Windows CI 与实机验证。

合入前按设备复核以下行为。

1. Windows 播放中切换置顶、最小化、虚拟桌面及不同 DPI 的显示器。视频应始终紧贴主窗，主窗隐藏或销毁后桌面无残帧。挂接失败时只关闭失败的窗口，其他窗口仍可播放和使用插件。
2. macOS 与 Windows 全屏静置后，确认 1 逻辑像素抖动不唤醒光标。达到唤醒阈值、跨屏离窗、打开模态界面或仅用键盘退出全屏时应恢复光标。重复切换后检查显隐正常。
3. Windows 分别用触摸屏与精确式触控板在不同 DPI 下捏合照片。确认以手势中心缩放，单次手势不重复缩放，控件和弹层遮挡区域不会穿透。

以上调试构建的结果不用于评估性能。该阶段之后的发布构建对照测量已记录在 [13-gpui-performance.md](plugin-workbench/13-gpui-performance.md)、[14-performance-followup.md](plugin-workbench/14-performance-followup.md) 与 [15-platform-verification.md](plugin-workbench/15-platform-verification.md)。

### 社区插件升级与接口冻结（2026-12-17）

- 发布前用 `python3 -B scripts/release/community_plugins.py /path/to/iris APP_VERSION` 核对[线上目录](https://github.com/iris-plugins/.github/blob/main/registry.json)与真实 GitHub 最新发布包。正式发版在签名材料清理后、产物上传前，用每个平台打包的 Iris 检查。网络异常、目录缺项、最低宿主不满足、摘要不符、身份或版本不符、宿主拒绝均会中断。签名作业不执行社区 Wasm。
- 已验收哔哩哔哩 0.2.4、红果短剧 0.3.2、YouTube 0.0.8、百度网盘 0.0.7、Slate 0.1.4。五包均声明 API 0.0.3。在 macOS Apple 芯片的 API 0.0.3 与 0.1.0 宿主、Windows x64 已安装 v0.0.43 上通过归档检查。另在 macOS 候选宿主的临时 AppRig 中逐个审核、安装、激活五包，隔离目录及内存凭据库，均进入 Ready。
- Windows x64 v0.0.43 启动自动更新哔哩哔哩 0.2.3 和红果 0.3.1，两者安装身份和凭据索引摘要均保持不变。在独立测试桌面和隔离配置中使用更新后的安装记录、插件状态和同一 Windows 用户的系统凭据库。哔哩哔哩关注页和红果收藏页可用，红果账号显示同步完成。从列表点播后均显示 D3D11 硬解，暂停退出时分别记录 15.867 秒和 27.267 秒。音量为零，未核验声音；窗口捕获不含硬件视频层，未核验画面质量。YouTube、百度网盘未进行在线登录和播放验收。

### 工作台播放控制验收（#353）

[Amber Dial](../examples/plugins/amber-dial/assets/player.json) 是零权限、零 Wasm 的验收样例。用可交互桌面和独立测试配置运行以下命令。

```bash
cargo build --locked -p iris --features devtools
python3 -B scripts/build-example-plugins.py --output target/fixture-all
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --workbench-suite target/fixture-all --output-report target/suite-report.json
```

在 macOS 上用三份无音轨短片验证了按钮切项、五种播放模式、拖动音量预览与提交、方向键步进、静音和退出。一次实测中，将音量从 50% 降一档后，PageDown 从 B 到 C，PageUp 回 B，退出工作台后仍为 45%。控制音量和切项没有额外派发定位。报告的 `amber-dial.shortcut_navigation` 与 `volume_after_exit` 记录实际读数。音量断言读取 Iris 用户音量，mpv 原始属性经过非线性换算。

真实 `virtual-audio` 包的随机访问读取由宿主集成测试单独覆盖。来源与工作台连用、直播、系统媒体键、读屏和 Windows 实窗仍需单独验收。

### 工作台工具组件验收（#338）

使用[作者指南](PLUGIN_COMPONENTS.md)中的构建和实窗命令。`--workbench-components` 单独运行两种布局和容量测试，`--workbench-suite` 包含同一用例和其余工作台场景。两种模式均使用独立测试配置，实窗记录通过 `--output-report` 指定路径。运行前保持测试桌面可交互。实窗、受控故障注入、升级路径与未验收项分列在[实施记录](plugin-design-review/composition-acceptance.md)。自动检查不能代替人工读屏与真机触控。

### 插件生态与工作台契约验证（Issue #269 / API 0.0.3 → 0.1.1）

`gpui-0.3.0` 分支已合入 `main` 并自 `v0.0.43`（API `0.0.3`）起持续发版至 `v0.0.56`（API `0.1.0` → `0.1.1`，兼容冻结的 `0.0.3` 与 `0.1.0`；`iris-api` 与 `iris-plugin-sdk` 三版均已发布至 crates.io，`0.1.1` 发布见 [run 50814710353](https://github.com/Alpenl/iris/actions/runs/50814710353)）。Issue #269 已于 2026-12-22 依 `AGENTS.md` §1.6 修订关闭条件并将 5 项非首版项拆出至 [#315](https://github.com/Alpenl/iris/issues/315) 与 [#316](https://github.com/Alpenl/iris/issues/316)，剩余物理设备/人工读屏/外部 WebDAV 验收项仍保持开放。下方先保留 `gpui-0.3.0` 候选阶段的 Linux 无头验证与 macOS 原生复审历史记录，后续双平台复测与 2026-12-22 补充见本节末尾及 [15-platform-verification.md](plugin-workbench/15-platform-verification.md)（§9–§10）。

当前按 Issue 原文顺序维护[七项验收清单](plugin-workbench/12-acceptance.md)，时延、内存、唤醒和体积的测量方法与样本见 [GPUI 发布构建对照](plugin-workbench/13-gpui-performance.md)及[启动、输入与体积复测](plugin-workbench/14-performance-followup.md)。下面的模块表保留首次移植时各套件的覆盖情况，表内待跑项以清单中的后续记录为准。

#### 按模块整理的历史测试

| 测试主题 | 核心契约与验证套件 | Linux 无头自动化状态 | 原生平台 / 实机状态 |
|---|---|---|---|
| 1. API `0.0.3` 声明式工作台、本地化与规范校验一致 | `iris-api`（`workbench_view`、`i18n`、`svg`、`v2/{manifest,wire,source,enhance}`）、`iris-plugin-sdk`（`workbench_view` 构建器与 `crates/iris-plugin-sdk/examples/validate-manifest.rs`）、`iris-plugin-host`（单一复用 `iris-api` 校验器与 `check_archive_bytes_with_options`）、`iris --check-plugin-archive [--allow-official]`、`scripts/test_iris_plugin_cli.py`（`check`/`pack`/`preview`/`--template workbench` 与 `UNVERIFIED` 语义）、`scripts/build-official-plugins.py --check --output Resources/Plugins`、4 个新示例包（`example.amber-dial`、`example.amber-dial-marks`、`example.deep-cinema`、`example.subtitle-translator`） | 已实测通过（`iris-api` 38、`iris-plugin-sdk` 18、官方与示例包 13/13 归档校验通过、`test_iris_plugin_cli.py` 26/26） | 需 macOS / Windows CI 全量重跑 |
| 2. 安全模式零插件运行与单实例 / Fail-Closed 保护 | `iris-core::safe_mode`（`StartupHealthStore` 2 次崩溃循环、零 PII、Fail-Closed 损坏保护）、`iris-plugin-host::tests::lifecycle_and_safe_mode`（零 `Hub`/`RuntimeEngine`/`IoPool`/`PluginCoordinator`/Wasm 断言、只读 `SafeModeInventory`、安全卸载与 `begin_host_annotation` 可用性）、`iris-app` 安全模式编排、`crates/iris/src/{main,instance,platform,ui/settings/plugins,ui/window_manager}.rs`（`--safe-mode`、Shift/弹窗/单实例冲突守卫、安全退出刷盘后重启与跨窗禁用同步） | 已合入并通过严格 Clippy / `check-project`；`iris-core`/`iris-plugin-host`/`iris-app`/`iris` 含 `libmpv`/GUI 的测试二进制待双平台 CI 链接执行 | 需 macOS (`NSAlert`/`CGEventSourceFlagsState`) 与 Windows (`MessageBoxW`/`GetAsyncKeyState`/命名管道互斥) 实机点验 |
| 3. 按需懒激活、多插件零编译启动与 30s 待机安全回收 | `iris-plugin-host::tests::lifecycle_and_safe_mode`（50 个启用 Wasm 插件静态发现零编译/实例化、多窗并发激活合并、依赖归零后 `STANDBY_TTL` 回收且保留 `Module` 缓存、活跃流与增强附件存在时绝不回收）、`iris-plugin-webdav`（20/20 单测含 `PublishSourceSummaries`） | 已合入并通过严格 Clippy；`iris-plugin-webdav` 20/20 实测通过，`iris-plugin-host` 单测待双平台 CI 链接执行 | 需 macOS / Windows CI 全量重跑 |
| 4. 可归因故障隔离与 `PendingFirstUse` 更新提交边界 | `iris-plugin-host::tests::lifecycle_and_safe_mode`（版本+摘要 2 次可归因初始化失败持久化挂起、非可归因失败不计次、多窗共享失败计 1 次、更新候选 `PendingFirstUse` 1 次失败丢弃暂存数据并仅合规回滚、不覆写新确认数据、不复活已撤销权限）、`crates/iris/src/ui/settings/{plugins,plugin_diagnostics}.rs`（`RuntimeState` 透明展示、`FaultSuspended` 重试与生命周期遥测抽屉） | 已合入并通过严格 Clippy；`iris-plugin-host` 单测待双平台 CI 链接执行 | 需 macOS / Windows CI 全量重跑 |
| 5. 宿主中介受限字幕翻译防火墙 | `iris-core`（`Track::is_readable_text_subtitle()` 排除位图字幕与有界 `sub-text` 观测）、`iris-plugin-host::tests::subtitle_transfer_e2e`（`SubtitleTranslate` 与原始网络能力互斥、`LocalOnly`/`HostMediated` 回环验证、固定公网 IP Server A 单次投递且 Server B 接收 0 字节、普通 seek 容忍、轨道修订变更/切集/撤销/重放/摘要变更均 0 交付、日志与诊断零明文）、`example.subtitle-translator`（5/5 单测）与 `crates/iris/src/ui/workbench_view/`（固定 `"graphite"` 授权弹窗与代次绑定） | 已合入并通过严格 Clippy；`iris-example-subtitle-translator` 5/5 实测通过，宿主端到端单测待双平台 CI 链接执行 | 需 macOS / Windows CI 与真实媒体字幕轨联调 |
| 6. 每窗工作台隔离、多页虚拟化目录与播放状态所有权仲裁 | `iris-core::ownership`（`SessionOwnership` 同值手动接管与冲突仲裁）、`iris-app`（`plugins/{custom_workbench,catalog_visits}.rs`、`model/tests/wave3.rs`：窗口本地自定义工作台与基线隔离、`CatalogVisitManager` 10,000 项虚拟化/列重排焦点恢复/跨源 3 段键隔离/2 页失效游标重查/单飞 `play_entry` 与历史防重放、`ScopedPendingIntent` 与 `try_switch_preset_guarded`）、`crates/iris/src/assets.rs`（`ScopedAssetLease` 内容寻址 `plugin-assets/` 与严格 `theme-icons/{ver}` 防串读） | 已合入并通过严格 Clippy；无 `libmpv` 的 `iris-core`/`iris-app`/`iris` 单元与集成用例待双平台 CI 链接执行 | 需真实网络 WebDAV 大目录分页基准与实窗交互复验 |
| 7. 工作台实窗渲染、AccessKit 无障碍接入与双平台闭环 | `crates/iris/src/ui/workbench_view/{mod,canvas,layout,auxiliary}.rs`（13 类 `ViewNode`、`ArcSpec`/`Bar` 0-seek 拖动预览与单次提交、`DecorClock` SVG 旋转、`Viewport` 隐藏不卸载、`AuxiliaryWorkbenchWindow` 焦点与 `Esc` 关闭、组件槽独立摘要资产、固定 `"graphite"` 可信模态框含自动化冲突仲裁及 GPUI 0.3.0 AccessKit `Role`/`on_a11y_action`） | `cargo check -p iris --features devtools --tests` 零新增错误/零新增警告（仅余 Linux 既有的 59 条 macOS/Windows 平台接口 `cfg` 缺失与 2 条既有警告） | 待 macOS / Windows CI 与实体机验收 |

#### Linux 无头自动化最终验证汇总（整合与审计加固后）

- **10 个 Linux 可链接工作区 crate 单元测试（`cargo test --locked --offline --workspace --exclude iris --exclude iris-mpv --exclude iris-core --exclude iris-plugin-host --exclude iris-app`）**：**170 通过 / 0 失败 / 0 忽略**——`iris-api` (38)、`iris-base` (50)、`iris-updater` (23)、`iris-plugin-webdav` (20)、`iris-plugin-sdk` (18)、`iris-example-amber-dial-marks` (5)、`iris-example-subtitle-translator` (5)、`iris-example-watch-stats` (5)、`iris-plugin-guides` (3)、`iris-example-virtual-audio` (3)。
- **13 个非 GUI 工作区 crate 全目标严格 Clippy（`cargo clippy --locked --offline --workspace --exclude iris --exclude iris-mpv --all-targets --features iris-plugin-host/test-support,iris-app/devtools -- -D warnings`）**：**通过（0 警告）**（含 `iris-core`、`iris-plugin-host` 与 `iris-app` 的全部测试目标）。
- **代码格式（`cargo fmt --all -- --check`）**：**通过**。
- **官方与示例插件包确定性构建与规范校验**：`scripts/build-official-plugins.py --check --output Resources/Plugins` **通过**（`source_sha256: 6b10dcddc6563fafdc93b951850d733dbdbd3bcfb3d671077926a8d397e62415`）；`scripts/build-example-plugins.py` 构建全部 11 个示例包，全部 **13 个 `.irisplugin` 归档**（11 示例 + 2 官方）经 `scripts/iris-plugin.py check` 统一 Rust 校验器 **100% VERIFIED**。
- **仓库静态门禁与 Python 离线单测（Python 3.12 运行 `scripts/check-project.py`）**：全部静态架构/安全门禁（分层 DAG、模块零环、`iris-app` 零传递 `gpui*`、`iris-api` 仅 `serde`、UI 无 `target_os`、锁中毒与 22 类 `ThreadRole` 登记、`bounded_json` 一致性、图标双向校验、官方包确定性与工具链同步）**100% 通过**；**26 / 27 个 Python 套件（399 项测试，1 跳过）通过**（含 `test_package.py` 108、`test_plugin_ui_harness.py` 39、`test_dev.py` 32、`test_iris_plugin_cli.py` 26、`test_macos_workflow.py` 5 等）；仅 `scripts/test_dev_disk.py` 因本机 Ubuntu 22.04 预装 `git 2.34` 不支持 `git worktree list --porcelain -z`（需 git ≥ 2.36）而报错，非代码回归。

#### macOS 复审与原生验证（2026-12-15）

基于 `d19a4b68` 和本轮修正，在 macOS 上使用独立临时配置与开发构建复测。

`cargo test --locked --workspace --no-fail-fast` 通过 1,349 项，失败 0 项，默认跳过 20 项。含 `iris/devtools` 的全工作区全目标严格 Clippy、`cargo fmt --all -- --check` 和 `python3 -B scripts/check-project.py` 均通过。下列官方和示例插件集成测试单独运行。

- **进程与配置保护**。分别让普通模式和安全模式先占用配置目录，再以两种模式启动第二个进程。第二个普通进程返回失败并提示占用，安全模式进程退出且不转发请求。首个窗口保持可用，退出后同一配置可重新打开。
- **真实插件**。`scripts/test-plugin-v2-official.py` 通过 4 项，`scripts/test-plugin-v2-examples.py --debug` 通过 1 项。官方 Wasm 产物一致性检查通过。
- **原生交互**。`scripts/test-window-interactions.py` 默认套件和 `--inline-focus` 通过，覆盖 WebDAV 表单焦点、工具栏显式启动、五组尺寸与按钮点击、窗口切换和关闭。
- **工作台与外观**。`scripts/plugin-ui-harness.py` 通过 132 组界面组合，隐藏面板后 2 秒内新增绘制为 0。另用真实 GPUI 窗口验证首次进入琥珀唱盘需要确认，两次请求歌词辅助窗仅打开一扇，切换深海影院后该窗关闭，重返唱盘后再次打开并退出恢复单窗。
- **自动化回归**。新增或修正了损坏包阻断与审核修复、多窗按需激活、工作台确认失效、整轨字幕读取边界、旧会话与旧轨道拒绝、回环目标限制及单次授权重放测试。回环测试使用合成字幕和测试服，未访问外部翻译服务。

#### 复测范围与待验收项

- 在 Checks 手动启用 `photo_desktop` 后，具备图形设备的两端还会跑 [工作台实窗验收](plugin-workbench/15-platform-verification.md#8-可重复的实窗验收)。`--workbench-suite` 包含独立配置的 `playlist-drop`，复用 100 秒视频。结果在 `iris-photo-*` 工件的 `workbench-desktop.json`，图形设备缺失时只记录环境。不能把无头测试计作实窗通过。
- 照片实窗测试对动画记录首次观测到目标帧的 `frame_ms`，用末帧到下一轮首帧的观测间隔校验停留时长，避免两次截图耗时不同造成误差。截图前后须为同一帧，像素、暂停和静态图首显继续用截图完成时的 `ms` 和 `open_ms` 验证。
- 真实播放进度环可用 `python3 -B scripts/test-window-interactions.py --bin target/debug/iris --workbench-dial <example.amber-dial.irisplugin>` 单独复测。使用带 devtools 的构建和打包后的示例。脚本检查命中、预览、提交、键盘与取消后的延迟松手。
- 官方 WebDAV 的回环测试同时覆盖一万条目录和超限拒绝。使用内嵌官方包，显式运行默认忽略的集成测试，命令见[七项验收清单](plugin-workbench/12-acceptance.md)。
- 在带 devtools 的构建上用同一脚本的 `--plugin-lifecycle <example.watch-stats.irisplugin>` 测照片、菜单、50 个无关插件和安全模式重启。用 `--workbench-video <example.deep-cinema.irisplugin>` 在无遮挡的测试桌面检查宽窄窗口中的视频像素。`--workbench-dial` 也可传入 `example.amber-dial-marks.irisplugin` 验证章节刻度增强。基础版还会检查同一画布的两个进度环。Windows 通过 UI Automation 验证切换媒体后旧控件失效、新控件能设置绝对进度。实窗回归会切换焦点和全屏，应在独立测试桌面执行。
- [双平台实测与剩余项目](plugin-workbench/15-platform-verification.md)区分 Windows 桌面、原生恢复、双屏移动、回环 WebDAV 和仍需设备配合的验收。

#### 2026-12-22 Windows 基线、v0.0.56 发布包核验与工作台字幕 E2E 复测

Windows x64（`3840×2160 @ 175% DPI / 168 DPI`，Python `3.12.10`，Rust `1.100.0`），全部实窗测试使用隔离临时配置，未改动个人目录与系统剪贴板。下方严格区分**已发布 `v0.0.56` 正式安装包**与**本地 `main`（`6c7aca21` / `0ccc7a5d`，待推送与 CI，尚未进入 `v0.0.56`）**的验证结果（完整细节见 [15-platform-verification.md §10](plugin-workbench/15-platform-verification.md#10-2026-12-22-windows-复测v0056-发布包核验与工作台字幕-e2e)）：

- **已安装正式版 v0.0.56 核验**（`iris.exe` `65,385,984` 字节，SHA-256 `740b46c332a648c264053e41068b80559354ddbc59f180eabad8406e5468a62b`）：`--version` 输出 `Iris 0.0.56`；`--check-plugin-runtime` 通过（`protocol=2`, `abi=2`, `api_version=0.1.1`, `engine=pulley64`, `debug=false`，官方包摘要匹配 `Resources/Plugins/index.json`）；`--check-plugin-archive` 通过 2/2 官方包与 11/11 示例包（旧 `0.0.2` 归档按预期以 `incompatible_api_version` 拒绝）；`scripts/release/community_plugins.py "<iris.exe>" 0.0.56` 通过线上目录全部 **5 / 5** 社区包（`community.bilibili 0.2.4`、`hongguo.drama 0.3.2`、`community.youtube 0.0.8`、`community.baidupan 0.0.7`、`community.slate 0.1.4`，均 `API 0.0.3 → 0.1.1 OK`）。隔离配置下 `--safe-mode` 保留损坏的 13 字节 `startup-health.json` 逐字节不变、插件目录为空且 `WM_CLOSE` 正常退出（0），同配置并发普通启动返回 `1`、并发 `--safe-mode` 返回 `0`（无重复窗口或状态改写）。
- **本地 `main` 基线、插件 V2 CI 与工作台实窗（`6c7aca21`）**：`scripts/check-project.py`（27 个 Python 套件：`440` 项运行 / `422` 执行 / `18` 跳过 / `0` 失败，全部静态门禁通过）、`cargo fmt --all -- --check`、`cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings`（0 警告）、`scripts/build-official-plugins.py --check --output Resources/Plugins`（`source_sha256=a9c5bee7abeb717e6e13c93b61ca8e4fd516b570bc93868eb73828b401fe5202`，`iris.guides 0.1.1`、`iris.webdav 0.1.2`）与 `cargo test --locked --workspace`（**1,775 通过 / 0 失败 / 21 忽略**，23 个非空测试目标）全部通过。`scripts/run-plugin-v2-ci.py` 默认自动选择的 WSL2 后端因 WSL2 内访问 `crates.io` 超时未在本地完成 Linux 容器逐字节重建（由 CI 与内嵌摘要校验守卫）；在 Windows 原生离线环境下，`build-official-plugins.py --native-host` 与 `run-plugin-v2-ci.py`（复用本地工作区测试与内嵌官方包）全部通过：编译 C/Rust 契约夹具与 11 个 API `0.1.1` 示例包，5 组 `iris-plugin-host` Wasm 套件 **17 通过 / 0 失败**，`#[ignore]` 审计 16 项在插件套件执行通过、5 项登记为手动未跑，宿主/SDK/CLI 对 **16 / 16** 份正反归档判断一致。同提交的 Windows `devtools` 实窗 `--workbench-suite` **6 / 6 全部通过**（`recovery`、`lifecycle` [50 无关包 0 编译 / 命中项 1 编译 / 安全模式双窗 0 编译 / 禁用重启生效]、`amber-dial` & `amber-dial-marks` [拖动 75.0s、双环 80.0s/40.0s、原生 Win32 UIA `ControlType=Slider` / `RangeValuePattern` / 切媒后 `ElementNotAvailableException` / 新控件 `SetFocus`+`SetValue(12.5)` `dispatches=4`]、`deep-cinema`、`windows` 双工作台与歌词辅助窗）。
- **本地 `main` 契约三实窗字幕传输与组件槽 E2E（`0ccc7a5d`，待推送与 CI，未进入 `v0.0.56`）**：修复两处 `workbench_view` 组件槽真实缺陷（以 `slot_scope` + `element_id`/`scoped_node_id` 消除组件槽复用节点 ID 时的 GPUI ID 与按钮按放极性冲突；以 `LayoutNodeCtx::slot` 修复横向工具栏内 `Flow` 组件槽异常撑满宽度），新增纯 Python 确定性夹具（`scripts/tests/subtitle_fixtures.py` 与 `scripts/test_subtitle_fixtures.py` 3 项单测）并将 `--workbench-subtitle` 集成进 `--workbench-suite`（扩展为 **7 / 7** 契约；`crates/iris-plugin-host/` 未改，生产 `HostMediated` HTTPS 校验零放松，新增探针严格限定在 `debug_assertions || devtools` 且不输出外挂路径与字幕明文）。在 Windows x64 验证通过：`check-project.py`（**28** 个 Python 套件，含 `test_subtitle_fixtures.py` 3/3）、`cargo fmt`、`cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings`（0 警告）、非 devtools `--release` 编译与 Clippy 检查（改动文件 0 报错/0 警告）、`cargo test --locked --workspace`（**1,776 通过 / 0 失败 / 21 忽略**，`iris` 454 项含 23/23 `workbench_view::`/`debug_cmd::`）、独立复测 `--workbench-subtitle`（固定 `"graphite"` 弹窗与 `"daylight"` 主窗隔离、组件槽紧凑布局与点击切播放、未装译者时禁用、`HostMediated` 端点披露且译者保持 Dormant `instances=0/calls=0`、未选语言回车/Esc/取消 0 传输、切媒与退出工作台旧弹窗自动失效、多路线默认不预选、真实 `LocalOnly` 提交仅唤醒 `test.local-translator` `instances=1/calls=3` 并挂载独立轨 `#2` `lang=ja` `total_sub_tracks=2` 且 `plaintext_leaked=false`）及全量 **7 / 7** `--workbench-suite`（`recovery`、`lifecycle`、`amber-dial`、`amber-dial-marks`、`deep-cinema`、`subtitle`、`windows`）。
- **未覆盖边界**：本轮不涵盖 macOS 任何运行/发布包/完整恢复流程/VoiceOver/外接屏/空间/Intel Mac 桌面检查、双端物理 `Shift` 冷启动、人工 Windows 讲述人听测、物理外接屏热拔插重连、实窗运行中图标包热换/共享偏好与本窗覆盖组合、真实外部远程 WebDAV 服务与凭据自然过期，以及 Windows 正式版手动粘贴剪贴板与交互式 `Shift+P` 随机幻灯片。

#### 2026-12-25 Windows 11 175% DPI 综合验收与缺陷收口（#350 / #353 / #259 / #269）

Windows 11 专业版 `10.0.26300` x64（`3840×2160 @ 175% DPI / 168 DPI`，基线 `aafeb4e3` 加本轮 4 项实机根因修复，Python `3.12.10`，Rust `1.100.0`，`libmpv v0.42.0-UNKNOWN` / `ffmpeg=8.0.1`，全部使用隔离临时配置且未改动个人配置与系统剪贴板；完整记录见 [15-platform-verification.md §11](plugin-workbench/15-platform-verification.md#11-2026-12-25-windows-11175-dpiv0061-发布包核验与-350353259269-综合实窗验收) 与 [playback-verification.md](plugin-design-review/playback-verification.md#2026-12-25-windows-11-x64175-dpi实窗复测与-350353-联调修复)）：

- **已安装 Windows 正式包 v0.0.61 核验**（`iris.exe` `71,242,240` 字节，SHA-256 `9ed76bac0c35d5cbcdcff115c7eac560203dff88a6859ca9f3a6b29da3773b8a`）：`--version` 输出 `Iris 0.0.61`；`--check-plugin-runtime` 通过（`protocol=2`, `abi=2`, `api_version=0.1.4`, `engine=pulley64`, `debug=false`；`iris.guides` `1925.7 ms` / 缓存 `0.67 ms`，`iris.webdav` `5099.3 ms` / 缓存 `0.94 ms`）；`scripts/release/community_plugins.py "<installed>" 0.0.61` **6 / 6 全部通过**（`community.bilibili 0.2.5`、`hongguo.drama 0.3.4`、`community.youtube 0.0.8`、`community.baidupan 0.0.7`、`community.slate 0.1.4`、`community.aurora-glass 0.1.0`，均 `API 0.0.3 → 0.1.4 OK`）。
- **本轮实机暴露并根因修复的 4 项 Windows / 集成缺陷**：
  1. **#350 分数 DPI 题注 `clamp` 崩溃与过期探针**（`document.rs` / `selection.rs`）：175% DPI 下浮点舍入导致 100% 宽带题注图片触发 `Ord::clamp` panic 跨 Win32 `WndProc` 崩溃（`0xc0000409`），改用 `caption_left()` 安全上界并补单测；同时门控 devtools `d.toolbar` 探针仅在匹配当前锚点时发布。
  2. **#350/#351 独立面板回停靠/关闭后键盘焦点死锁**（`focus.rs` / `mod.rs` / `text_field.rs` / `panels.rs` / `documents.rs`）：独立面板窗口聚焦后未在回停靠或关闭时清除 `TextInputHub::form_window`，导致主窗陷入 `form_focus=true` 且快捷键（如 `ctrl-p`）永久失效；现清理 `form_window` 并在检测到异窗焦点残留时归还主窗焦点。
  3. **#350 + #353 暂停定位后保存笔记时间戳过期**（`iris-plugin-host` / `iris-app` / `examples/plugins/{shared,notebook,video-discussion}`）：修复 [playback-integration.md](plugin-design-review/playback-integration.md) 原记录的待复核项——Hub 窗口快照现于 `Seeked`/`Tick`/`broadcast_seeked`/`activate_plugin` 同步刷新，`shared/playback.rs` 处理 `HostEvent::Seeked` 且两示例包订阅 `"seeked"`，新增 2 项回归单测。
  4. **#259 Windows D3D11VA 零拷贝导致 AVIF/mpv 照片滤镜失效**（`iris-core/src/player/{machine.rs, mod.rs}`）：详见上方 `#259` 2026-12-25 节。
- **全量离线门禁与工作区回归**：`cargo fmt --all -- --check`、`python -B scripts/check-project.py`（28 个 Python 套件 + 全部静态门禁）、`python -B scripts/build-official-plugins.py --check --output Resources/Plugins`（`source_sha256=2b37e228471aee60eb5811fbcd71c89d3c4d713ec5cb30b6bd8400e826449355`，`iris.guides 0.1.3` / `iris.webdav 0.1.5`）、双模式严格 Clippy（`--features iris/devtools` 与默认特性均 **0 警告**）、`cargo test --locked --workspace`（**2,040 通过 / 0 失败 / 22 忽略**，28 个非空目标）、`dev.py test photo --workspace`（**177 通过 / 0 失败**）及 `scripts/run-plugin-v2-ci.py`（Windows 原生离线复用工作区与内嵌官方包：Zig `0.14.1` C/Rust 契约与 20 示例包构建、5 组宿主 Wasm 套件、`#[ignore]` 审计 16 项通过 / 6 项手动、宿主/SDK/CLI **41 / 41** 归档判断一致、JIT 冒烟）全部通过；候选调试构建执行 `community_plugins.py` **6 / 6 通过**。
- **Windows 11（175% DPI）实窗套件结果**：
  - **#350**：`test-study-window.py`（`10 keys 47.7 ms`、`wheel 26.1 ms`、`extra layouts 0`）、`test-panel-windows.py`（`native_panels` + `exercise`）、`test-controls.py`（32 组布局）、`--inline-focus`、`plugin-ui-harness.py`（132 组矩阵、`slate-minimal`、`reset_appearance` MAD `16.236 → 0.051`、2 秒零重绘）与 `bench_content.py`（5 阶段 0 掉帧，滚动 p50 `6.141 ms` / p95 `7.736 ms` / 168 峰值行）全部通过。
  - **#353 & #269**：`--workbench-suite` **9 / 9 全部通过**（`recovery`、`lifecycle`、`components`、`amber-dial` + Win32 UIA、`amber-dial-marks` + Win32 UIA、`deep-cinema`、`subtitle` 契约三 E2E、`windows`、`playback-desk` 含 48 kHz 6 频带实窗对照）；`test-plugin-v2-playback.py`（原生 HLS 解码/跳转 `|avsync| p95=0.000013s`）与 Windows 48 kHz `player::audio::`（4/4 通过）全部通过；`#350 + #353` 联合实窗验证确认暂停定位 5s 后首次激活 `example.notebook` 保存笔记记录 `5.0s`、已打开时暂停定位 12s 保存记录 `12.0s`、无 `control_playback` 权限的 `example.video-discussion` 拒绝跳转。
  - **#259**：9 / 9 非剪贴板实窗照片脚本（含 55 行 portable `test-photo-matrix.py`）全部通过。
- **明确未验证边界（本轮仅代表 Windows 11 x64，不替代其余关闭条件）**：macOS 实机复跑上述 4 项修复与完整 CI；双端真实读屏（VoiceOver / Windows 讲述人）与 OS 输入法候选窗；物理 `Shift` 冷启动、硬件媒体键与实际声卡输出延迟；物理外接屏热拔插重连；真实远程 WebDAV/平台账号服务联调；Windows 个人剪贴板传输（`test-photo-transfer.py`）与正式版手动粘贴/交互式 `Shift+P`；portable 照片图册省略的 `heic`/`icc`/`case_pair`。

### 历史实测归档（v0.0.1 – v0.0.29）

`v0.0.39` 之前的历史回归日志（含早期 `GPUI 0.2.2`、前 Wasm 时代插件运行时、首版自建 LGPL SDK 及 `v0.0.29` 实窗验证记录）已归档至 [docs/archive/TESTING-HISTORY.md](archive/TESTING-HISTORY.md)，保留完整证据供审计追溯。

## 目录与可选依赖的本地验收

运行工作区测试，并用 scripts/build-example-plugins.py 生成示例。运行 scripts/test-plugin-v2-examples.py --no-build --debug 检查真实 Wasm 包，运行 scripts/test-window-interactions.py --bin target/debug/iris --workbench-suite target/plugin-v2/examples 回归桌面工作台。调试版宿主需启用 iris/devtools。

虚拟音频第一季缺第 57 集，第 142 集有观看进度，第二季有 1000 集。检查缺集提示、跨段跳转、搜索和返回。用影音纪要检查拒绝、确认和通用笔记追加，再用 SDK 示例检查配套包补装、跨插件交付和卸载提示。桌面自动化通过不代表这组人工检查或 Windows 实机已完成。

## 内置 PDF / PPTX 查看器回归场景

Windows 与 macOS 上检查打开多页 PDF、上一页/下一页、首页/末页、页码跳转、滚轮翻页、点击翻页、空格播放/暂停、播放间隔循环（3/5/10/15/30 秒）、末页停止、全屏、隐藏/显示控制栏、Esc 退出全屏/关闭查看器，以及关闭查看器后继续播放普通媒体。

PPTX 需在安装 LibreOffice 的环境中测试，确认中文字体、图片、宽高比与多页输出；无 LibreOffice 时必须给出清晰提示，且 PDF 功能保持可用。另测损坏文件、密码保护 PDF、中文/空格路径、512 MiB 输入限制、异常大的 PPTX 包、超时和临时目录清理。

2026-12-26 在 Apple 芯片 Mac 上用独立程序调用本次的转换和 PDFKit 渲染代码。LibreOfficeDev 26.8 把中文及空格路径的双页 PPTX 转成 PDF，两页像素不同，首页 2047×1152，越界请求被拒绝，释放后临时 PDF 已清理。这项检查未覆盖窗口交互和 Windows 运行时。

工作区测试 `native_renderer_selects_the_requested_page_and_returns_bgra` 在临时目录生成红、蓝两页 PDF，调用本机渲染器并核对页数、中心像素、尺寸和越界行为。另有混合打开、页码上下界、控件避让和快捷键焦点测试。

2026-12-27 在 Apple 芯片 Mac 上通过隔离配置的 Iris 窗口检查三色 PDF 与 PPTX。直接打开和拖入均可显示。输入 3 回车显示第三页，越界输入保留原页。侧栏获得焦点后 Home、End 和左右键不翻页。开启含秒的全屏时钟后可隐藏和重新显示控制栏。默认空格和改绑后的播放键均可控制自动翻页。移走源 PDF 后翻页保留旧图，恢复文件后可以重试。切到缺失图片或损坏视频时旧文档退出。真实 LibreOffice 转换及中途替换后均检查了临时目录，另用阻塞的替身验证取消、90 秒超时和转换中退出应用。检查退出时该子进程已结束，测试目录中没有遗留的转换文件。未在 Windows 桌面手动操作。

## 2026-12-26 跟踪单收尾

维护者免除 #259、#269、#350、#353、#372、#395 剩余的人工验收。各节已记录的自动化与实机结果保持原范围。免验项目包括真实剪贴板与文件选择器操作、物理按键及热插拔、辅助技术实际播报、物理音频回环、原手机 WebDAV 和正式来源的配套包补装。遇到实际问题再按复现条件处理。

#355 的清单 API 0.1.8 已随 v0.0.62 发布，两个 Rust 包 0.8.0 均已发布并通过[独立消费者编译](https://github.com/Alpenl/iris/actions/runs/51966945935)。#395 的[社区目录格式 2](https://github.com/iris-plugins/.github/pull/8) 已上线。
