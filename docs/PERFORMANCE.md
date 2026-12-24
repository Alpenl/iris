# 性能测量与版本对照

`scripts/performance.py` 在本机采集原始观测，再离线比较两个 JSON 文件。每次采集使用临时配置、插件目录、日志和测试凭据库。默认只执行指定 Iris 二进制的 `--version` 和 `--check-plugin-runtime`。只有显式传入 `--devtools-bin` 才会启动可见窗口。工具不下载软件、不编译应用，也不设硬件相关的 CI 阈值。

## 复现步骤

在同一台机器、同一电源状态和显示设置下，用同一份脚本采集。不要同时编译或运行另一组测量。以下示例假设两个版本的可执行文件分别位于 `$BIN/v0.0.38` 和 `$BIN/v0.0.39`。macOS 的发行程序可直接指向 `Iris.app/Contents/MacOS/iris`。

```bash
for tag in v0.0.38 v0.0.39
do
  python3 -B scripts/performance.py capture "$tag" \
    --bin "$BIN/$tag/iris" --runs 5 --results-dir target/performance
done
python3 -B scripts/performance.py compare v0.0.38 v0.0.39 --results-dir target/performance
```

`compare --json` 输出逐项新旧数据、差值或无法对照的原因。默认目录是 `target/performance`。已有同名文件时采集会退出，复测请换目录。非版本标签可用 `capture trial-1 --commit <Git修订> ...`，正式版本标签必须与本地 tag 指向相同的提交。

### 扩展采集

将以下可选参数追加到每次 `capture`。每个版本的三个程序都应来自该版本同一产品提交，分别保留，避免相互覆盖。实窗扩展要求两个开发版均支持 `perf-start`，上例的 v0.0.38 和 v0.0.39 均有此命令。v0.0.34、v0.0.35 等尚无该命令的版本只运行基础采集，省略实窗参数。

- `--workload-bin "$BIN/$tag/performance"` 运行无界面目录、队列和插件发现基准。在每个对应的干净检出中放入本工具同一份 `crates/iris-app/examples/performance.rs`，使用 `IRIS_BENCH_COMMIT=$(git rev-parse HEAD) cargo build --locked --release -p iris-app --example performance`。保留 `target/release/examples/performance`。旧版本如无此文件，仅复制这个示例。构建按 [TESTING.md](TESTING.md) 准备 libmpv。
- `--devtools-bin "$BIN/$tag/iris-devtools" --devtools-commit "$tag"` 使用同版本 `cargo build --locked --release --features devtools` 的程序。需要图形会话、PATH 中的 ffmpeg 和 ffprobe，编码器需支持 libx264 和 AAC。保持测试窗口可见，避免遮挡、睡眠或用户输入。控制命令经 Iris 私有测试端点发送。
- 每对冷、热启动都从独立的临时配置开始，在首次渲染前请求 1200 × 660 的窗口。测量记录实际尺寸。若系统限制窗口大小，导致同组冷启动或同组热启动的尺寸不一致，采集会拒绝该组数据。保持屏幕可用区域稳定后，换空目录重新采集。
- `--cycles 5` 指定 macOS 新建窗口、打开视频和关闭窗口的次数，默认 5，0 关闭。`--sweep 2` 和 `--covers 2` 分别增加两轮时间轴、目录封面淘汰测试，默认关闭。
- `--visible-frames` 仅用于 macOS 实窗。脚本生成红蓝两段的 H.264 视频，对独立测试窗口反复取样，分别记录打开后首次观察到红色、定位到第 12 秒后首次观察到蓝色的用时。耗时包含取样等待和截图，表示出现时间的上界。屏幕实际扫描时间仍然缺测。临时截图不会写入报告。
- 三个程序默认使用 release。调试构建请分别指定 `--build debug`、`--workload-build debug`、`--devtools-build debug`。devtools 仅用于测量，不可作为发行包。

## 滚动弹幕与窗口焦点

播放器主窗口使用 GPUI 的原生刷新回调，关闭失焦与低电量模式下默认的 30 Hz 限制。该选项作用于整个播放窗口，可能增加后台动画的耗电。保留系统热保护、窗口遮挡策略和辅助窗口的默认设置。

1. 在固定刷新率的屏幕上播放带连续滚动弹幕的视频。记录刷新率、电源状态、构建模式与弹幕密度。前台播放后把焦点切到另一窗口，保持视频可见，停止移动鼠标，再切回播放器。
2. 在 `render_timed_overlay` 的文字绘制闭包中临时采集单调时间、`window.is_window_active()` 和同一条弹幕的 `progress`，每次重绘采一个样本。同步记录窗口可见性。分段统计前台和可见后台的间隔中位数、P95 与平均绘制频率，单独标注遮挡、暂停和焦点切换。避免使用会主动请求动画帧的 `perf-start` 驱动本次采样。
3. 两段间隔应接近显示周期（60 Hz 约 16.7 ms），滚动位置应连续前进。暂停后滚动停止，恢复后继续。绘制回调只能衡量应用侧节奏，不能证明每帧都已呈现到屏幕。

## 照片翻页与原图细节

`bench photo` 用两批独立进程分别测响应和可见画面（默认走原生照片管线，并记录不支持格式时的 mpv 回退）。准备 FFmpeg 和可见的空闲桌面。Windows 上请仅在隔离桌面为每次采集加 `--allow-desktop-capture`。下面的 HEIC 生成需要 macOS 的 `sips`。其他平台可先测 `--formats jpg`，也可通过 `--fixtures-dir` 复用同一份已生成的素材目录。

在仓库根目录用 Bash 执行下列命令。示例比较 v0.0.39 与当前已提交的 HEAD。若两者没有产品代码差异，请选择有差异的基线。先从两个确定的提交分别构建，再用当前脚本和同一批素材测量。工具会拒绝用相同二进制摘要代表不同提交。

```bash
set -eu
base=$(git rev-parse 'v0.0.39^{commit}')
head=$(git rev-parse HEAD)
test "$base" != "$head"
work=$(mktemp -d)
for label in base head
do
  revision=$base
  if [ "$label" = head ]; then revision=$head; fi
  git worktree add --detach "$work/$label" "$revision"
  (cd "$work/$label" && cargo build --locked --target-dir "$work/$label/target" -p iris --features iris/devtools)
  cp "$work/$label/target/debug/iris" "$work/iris-$label"
  git worktree remove "$work/$label"
done
python3 -B scripts/dev.py bench photo base --commit "$base" --bin "$work/iris-base" --runs 3 --formats jpg,heic
python3 -B scripts/dev.py bench photo head --commit "$head" --bin "$work/iris-head" --runs 3 --formats jpg,heic
python3 -B scripts/dev.py compare base head --photo
```

保留 `$work/iris-base` 和 `$work/iris-head` 以供复查。测量脚本只读这两个文件，构建目录之间不会覆盖产物。

默认写入 `target/performance/photo/`。每次使用新标签，保留 JSON 原始观测和 Markdown 汇总。`--smoke` 每种格式仅用四张小图打通流程。完整组有 20 张带纹理和四角色块的约 48 MP 图片，前两张同尺寸但排列不同。每轮含首次打开、单步往返和连续换向，按键间隔 50、80 或 120 毫秒。每组独立启动应用，系统文件缓存和解码器可能已预热。要比较发布优化级别，用 `--release` 构建同样带开发工具的程序，采集时改用 `--build release`。

### 截图方式

照片和视频的实窗记录保留 `capture`。macOS 的 `own-window-sck` 使用 ScreenCaptureKit，只读当前测试进程的目标窗口。旧版 `own-window` 通过 Core Graphics 读取自己的窗口。Windows 的 `desktop-rectangle` 读取可见桌面矩形。前两种方式取样时对合成器的影响不同，跨方式的照片比较不计算差值。视频报告也要核对这一项。截图回执记录的是观察到正确像素的时间上界。

### 目录规模与同尺寸翻页

用两档目录分别测试同一个版本。两组都只编码 20 张小图，前两张都是 640 × 480，色块排列不同。大目录用硬链接补足文件名，需在支持硬链接的本地文件系统上生成。这样不必为 8192 个不同名字解码 8192 张大图，能单独观察按键时的目录工作量。首次打开后确认侧栏包含全部条目和返回上级目录的一行。随后以 45 毫秒间隔连续往返 100 次，再单步交替查看同尺寸的两张图 40 次。每段结束都要核对路径和实际像素。

```bash
python3 -B scripts/dev.py bench photo folder-20 --commit HEAD --directory-size 20
python3 -B scripts/dev.py bench photo folder-8192 --commit HEAD --directory-size 8192
```

关注连续操作的 `worst_ui_reply_ms` 和同尺寸往返的 `visible_upper_ms`，并查看没有目标像素的失败记录。两档目录的绝对值分别看。跨版本用相同的目录档位、工具和素材运行，再用 `compare --photo` 计算差值。不同档位不会给出差值。

### 指标

| 观测量 | 如何解释 |
|---|---|
| `ack_ms`、`target_ms` | 从发送单个按键计时，分别到收到处理回执、观测到对应导航目标。连续输入不会等前一个回执。 |
| `ready_ms`、`source_geometry_ms`、`settled_ms` | 从打开命令或该段最后一个按键计时，分别到就绪、源尺寸匹配、目标就绪且尺寸匹配并结束升级。维度和路径仍须与测试卡一致。 |
| `visible_upper_ms`、`settled_visible_upper_ms` | 独立进程持续截图，分别计到首次匹配四角色块、稳定后匹配的截图完成。时间包含截图开销，无法测量显示器实际出光时刻。 |
| `full_geometry_ms`、`outputs` | 只有解码输出尺寸完整时才报告前者。后者列出源尺寸、实际输出尺寸和回退情况。适应窗口的缩略图先到，不能证明原始细节已呈现。 |
| `worst_ui_reply_ms`、`post_rss_bytes` | 每步最慢的状态查询回复和完成后的进程常驻内存。后者不代表峰值或 GPU 占用。 |

`compare --photo --json` 复算统计。跨机器、截屏方式、窗口置顶策略、架构、构建模式、测量工具、图册、轮数或画面尺寸不一致时保留原因。存在失败样本时，整组对照不给差值，命令返回非零。单个指标任一侧少于两个观测或缺少原图尺寸等条件时，该指标单独保留缺失原因。采集前先等窗口可见。采样时发现窗口被遮挡、隐藏或最小化会保留失败记录。Windows 的 `shown` 只能证明窗口处于显示状态，仍需无人遮挡的隔离桌面。等待画面失败后会单独查询窗口可见性和已就绪的媒体路径；失败后的查询不参与计时，无法反推整个过程的可见性。区分单步与连续操作，读 p95 和最大值时同时看样本数。只有同等输出细节的数据才适合比较解码速度。

要验证 1:1 时的真实细节，另跑[照片实窗测试](TESTING.md#照片实测脚本)中的 `detail`。它以模式切换后的实际单像素图案为准，耗时也包含观测开销。该记录来自独立测试图和缩放动作，不能与适应窗口的翻页样本合并。

## 如何读结果

`runtime.cpu_sample_ms` 来自进程退出前最后一次成功的累计 CPU 读数，和进程墙钟分别列出。短进程可能在下一次取样前结束。取不到时保留缺测，窗口循环另存基线和每轮结束时的线程数、驻留内存与累计 CPU。

各样本记录相对单调时钟起点的纳秒偏移。Python 使用单调时钟，Rust 使用 `Instant`。后缀 `_ms` 表示毫秒，`_bytes` 表示字节。p50 是中位数，p95 取升序第 `ceil(0.95 × n)` 项。n 是实际观测数，帧间隔、翻图和 A/V 采样可在同一进程内重复。小样本 p95 常等于最大值，不能外推成总体尾延迟。对照表差值等于后者减前者。

| 范围 | 实际测量边界 |
| --- | --- |
| 启动 | 每对使用新临时配置，关闭自动更新，结束冷启动后在同一配置重启。系统文件缓存不清空。`first_ui_ms` 从创建进程前到首次观测 `ui_json.renders > 0`。用 Tab 切换侧栏，确认状态改变且渲染计数增加。`first_interaction_ms` 从创建进程前起算，`tab_ms` 从发键起算。含 IPC 和观察开销。 |
| 视频和 A/V | ffprobe 校验 12 秒 640×360、30 fps H.264 与 48 kHz 双声道静音 AAC。打开及精确跳到第 6 秒后检查路径、VO 已配置、输出宽度、seeking 结束和目标时间段。两项均为输出就绪的观测上界。记录播放进度推进时的有符号 avsync，汇总绝对毫秒值。frame-drop-count 是跳转前读取的 mpv 计数。 |
| 相片 | 八张交替宽度 1920、2048 的合成 PNG。记录首张打开及每次右键切换，到目标路径和新解码宽度都符合预期。 |
| GPUI | 通过 `perf-start` 与 `perf-json` 在视频和相片交互中连续采集 180 个窗口 render 间隔，分别计数严格超过 1000/60 和 1000/120 毫秒的间隔。每个长间隔只计一次。无屏幕呈现时间戳，无法由此推算显示器丢帧、播放 FPS、实际首帧或跳转后首次呈现时刻。 |
| 窗口与图像 | macOS 记录基线和每次关闭子窗口后进程 RSS、线程数及整个开关窗口耗时，确认原窗口仍在。时间轴用 8 个桶作对照、72 个桶冲击 64 项缓存。目录用 8 行作对照、112 行冲击 96 项缓存。记录淘汰轮耗时、已绘制 ID、缓存数、可用的 vmmap 观测和图像存活、峰值、退休、释放、错误计数。图像数和进程图形驻留量都无法直接给出 GPU 纹理字节数。 |
| 目录和队列 | 在临时目录创建 7500 个 mp4 和 2500 个 png 空占位文件，计时不含创建。测真实扫描、构建目录、大小写搜索、自然序倒排，再整批加入播放队列，逐项按 URI 查位置，移动队首至队尾。文本搜索和排序属于目录操作。测首次保存、重读、重排后覆盖保存，并核对磁盘内容及顺序。v0.0.34 只保留 2000 项，缺测完整 1 万项持久化，另有双方完整的 2000 项保存。 |
| 插件 | 示例在新目录中禁用两个官方插件，记录从打开宿主到观察到两项已安装的时间，含解包、校验和轮询。发行程序使用真实嵌入 Wasm，每轮新进程分别计时编译、进程内命中、实例化和 shutdown 回调。运行时墙钟含进程与轮询开销，RSS 每约 20 毫秒采样，Windows 读取峰值工作集。 |

## 证据边界

JSON 保存机器、系统、脚本摘要、构建类型、各程序 SHA-256、素材和原始样本。运行时和 devtools 的版本由 `--version` 核对，调试标志由运行时回执核对。两者的源码提交由操作者声明。示例另核对编译时嵌入的 `IRIS_BENCH_COMMIT` 和示例源码摘要。标签、版本号和自报提交不能单独证明二进制的构建来源，正式报告应保留独立的构建或发行证据。

比较会验证记录校验和、样本来源和内容，重新计算统计量，拒绝不一致的摘要。校验和仅用于发现意外修改。机器、构建类型、工具或相应素材不兼容时不给差值。缺失、单次观测和不完整项目保留说明。选中的探针失败时保留部分数据并返回非零，身份冲突直接终止。离线单测可运行 `python3 -B -m unittest scripts/test_performance.py`。
