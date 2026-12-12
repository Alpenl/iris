# 性能测量与版本对照

`scripts/performance.py` 在本机采集原始观测，再离线比较两个 JSON 文件。每次采集使用临时配置、插件目录、日志和测试凭据库。默认只执行指定 Iris 二进制的 `--version` 和 `--check-plugin-runtime`。只有显式传入 `--devtools-bin` 才会启动可见窗口。工具不下载软件、不编译应用，也不设硬件相关的 CI 阈值。

## 复现步骤

在同一台机器、同一电源状态和显示设置下，用同一份脚本采集。不要同时编译或运行另一组测量。以下示例假设两个版本的可执行文件分别位于 `$BIN/v0.0.34` 和 `$BIN/v0.0.35`。macOS 的发行程序可直接指向 `Iris.app/Contents/MacOS/iris`。

```bash
for tag in v0.0.34 v0.0.35
do
  python3 -B scripts/performance.py capture "$tag" \
    --bin "$BIN/$tag/iris" --runs 5 --results-dir target/performance
done
python3 -B scripts/performance.py compare v0.0.34 v0.0.35 --results-dir target/performance
```

`compare --json` 输出逐项新旧数据、差值或无法对照的原因。默认目录是 `target/performance`。已有同名文件时采集会退出，复测请换目录。非版本标签可用 `capture trial-1 --commit <Git修订> ...`，正式版本标签必须与本地 tag 指向相同的提交。

### 扩展采集

将以下可选参数追加到每次 `capture`。三个二进制都应来自同一产品提交，分别保留，避免相互覆盖。

- `--workload-bin "$BIN/$tag/performance"` 运行无界面目录、队列和插件发现基准。在每个对应的干净检出中放入本工具同一份 `crates/iris-app/examples/performance.rs`，使用 `IRIS_BENCH_COMMIT=$(git rev-parse HEAD) cargo build --locked --release -p iris-app --example performance`。保留 `target/release/examples/performance`。旧版本如无此文件，仅复制这个示例。构建按 [TESTING.md](TESTING.md) 准备 libmpv。
- `--devtools-bin "$BIN/$tag/iris-devtools" --devtools-commit "$tag"` 使用同版本 `cargo build --locked --release --features devtools` 的程序。需要图形会话、PATH 中的 ffmpeg 和 ffprobe，编码器需支持 libx264 和 AAC。保持测试窗口可见，避免遮挡、睡眠或用户输入。控制命令经 Iris 私有测试端点发送。
- 对照 v0.0.34 的实窗数据时，**两侧都加 `--no-key-events`**。该版调试通道在派发按键时可能重复借用 GPUI 窗口，导致进程退出（后续修复见 `c49d3ae`）。此模式保留首次界面、视频、首张照片和可选的颜色取样，跳过按键交互、翻图、窗口循环、连续渲染与缓存淘汰。键盘模式不同的两次采集不给出实窗差值。需要完整交互测试时，为支持的版本另选目录单独采集。
- `--cycles 5` 指定 macOS 新建窗口、打开视频和关闭窗口的次数，默认 5，0 关闭。`--sweep 2` 和 `--covers 2` 分别增加两轮时间轴、目录封面淘汰测试。两项默认关闭，旧版 devtools 缺少相应命令时标记缺测。
- `--visible-frames` 仅用于 macOS 实窗。脚本生成红蓝两段的 H.264 视频，对独立测试窗口反复取样，分别记录打开后首次观察到红色、定位到第 12 秒后首次观察到蓝色的用时。耗时包含取样等待和截图，表示出现时间的上界。屏幕实际扫描时间仍然缺测。临时截图不会写入报告。
- 三个程序默认使用 release。调试构建请分别指定 `--build debug`、`--workload-build debug`、`--devtools-build debug`。devtools 仅用于测量，不可作为发行包。

## 如何读结果

`runtime.cpu_sample_ms` 来自进程退出前最后一次成功的累计 CPU 读数，和进程墙钟分别列出。短进程可能在下一次取样前结束。取不到时保留缺测，窗口循环另存基线和每轮结束时的线程数、驻留内存与累计 CPU。

各样本记录相对单调时钟起点的纳秒偏移。Python 使用单调时钟，Rust 使用 `Instant`。后缀 `_ms` 表示毫秒，`_bytes` 表示字节。p50 是中位数，p95 取升序第 `ceil(0.95 × n)` 项。n 是实际观测数，帧间隔、翻图和 A/V 采样可在同一进程内重复。小样本 p95 常等于最大值，不能外推成总体尾延迟。对照表差值等于后者减前者。

| 范围 | 实际测量边界 |
| --- | --- |
| 启动 | 每对使用新临时配置，关闭自动更新，结束冷启动后在同一配置重启。系统文件缓存不清空。`first_ui_ms` 从创建进程前到首次观测 `ui_json.renders > 0`。用 Tab 切换侧栏，确认状态改变且渲染计数增加。`first_interaction_ms` 从创建进程前起算，`tab_ms` 从发键起算。含 IPC 和观察开销。 |
| 视频和 A/V | ffprobe 校验 12 秒 640×360、30 fps H.264 与 48 kHz 双声道静音 AAC。打开及精确跳到第 6 秒后检查路径、VO 已配置、输出宽度、seeking 结束和目标时间段。两项均为输出就绪的观测上界。记录播放进度推进时的有符号 avsync，汇总绝对毫秒值。frame-drop-count 是跳转前读取的 mpv 计数。 |
| 相片 | 八张交替宽度 1920、2048 的合成 PNG。记录首张打开及每次右键切换，到目标路径和新解码宽度都符合预期。 |
| GPUI | 支持 `perf-start` 与 `perf-json` 时，在视频和相片交互中连续采集 180 个窗口 render 间隔，分别计数严格超过 1000/60 和 1000/120 毫秒的间隔。每个长间隔只计一次。无屏幕呈现时间戳，无法由此推算显示器丢帧、播放 FPS、实际首帧或跳转后首次呈现时刻。 |
| 窗口与图像 | macOS 记录基线和每次关闭子窗口后进程 RSS、线程数及整个开关窗口耗时，确认原窗口仍在。时间轴用 8 个桶作对照、72 个桶冲击 64 项缓存。目录用 8 行作对照、112 行冲击 96 项缓存。记录淘汰轮耗时、已绘制 ID、缓存数、可用的 vmmap 观测和图像存活、峰值、退休、释放、错误计数。图像数和进程图形驻留量都无法直接给出 GPU 纹理字节数。 |
| 目录和队列 | 在临时目录创建 7500 个 mp4 和 2500 个 png 空占位文件，计时不含创建。测真实扫描、构建目录、大小写搜索、自然序倒排，再整批加入播放队列，逐项按 URI 查位置，移动队首至队尾。文本搜索和排序属于目录操作。测首次保存、重读、重排后覆盖保存，并核对磁盘内容及顺序。v0.0.34 只保留 2000 项，缺测完整 1 万项持久化，另有双方完整的 2000 项保存。 |
| 插件 | 示例在新目录中禁用两个官方插件，记录从打开宿主到观察到两项已安装的时间，含解包、校验和轮询。发行程序使用真实嵌入 Wasm，每轮新进程分别计时编译、进程内命中、实例化和 shutdown 回调。运行时墙钟含进程与轮询开销，RSS 每约 20 毫秒采样，Windows 读取峰值工作集。 |

## 证据边界

JSON 保存机器、系统、脚本摘要、构建类型、各程序 SHA-256、素材和原始样本。运行时和 devtools 的版本由 `--version` 核对，调试标志由运行时回执核对。两者的源码提交由操作者声明。示例另核对编译时嵌入的 `IRIS_BENCH_COMMIT` 和示例源码摘要。标签、版本号和自报提交不能单独证明二进制的构建来源，正式报告应保留独立的构建或发行证据。

比较会验证记录校验和、样本来源和内容，重新计算统计量，拒绝不一致的摘要。校验和仅用于发现意外修改。机器、构建类型、工具或相应素材不兼容时不给差值。缺失、单次观测和不完整项目保留说明。选中的探针失败时保留部分数据并返回非零，身份冲突直接终止。离线单测可运行 `python3 -B -m unittest scripts/test_performance.py`。
