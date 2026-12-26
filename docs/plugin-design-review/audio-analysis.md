# #353 音频参数与按需分析验证

## 读数含义与使用边界

Iris 从当前播放会话读取 `audio-params`、`audio-codec-name` 和动态 `audio-bitrate`。加载、音轨选择和音频重配置触发参数更新，播放详情面板可以一直关闭。声道、采样率、`format` 描述解码后的样本。源位深仅从明确编码宽度的 PCM 标识读取，例如 `pcm_s24le` 为 24 位。AAC 的 `floatp` 是解码格式，源位深留空。这里没有推断声卡实际输出位深。

电平和频谱按工作台实例、窗口、当前媒体及音轨授权。主视图和辅助视图共享当前窗口的一个分析结果，取仍可见且已授权视图的最高需求。工作台切换、关闭、撤权、隐私切换、换媒体和换音轨会清空旧值，暂停或最后一个视图不可见时停止分析。插件只能声明宿主绘制的视图。采样值、音频样本和滤镜参数均不发送到 Wasm。

[播放器实现](../../crates/iris-core/src/player/audio.rs)将固定分析图接到用户 EQ 之后，位于播放器音量、静音和设备输出之前。因此音量设为零时仍可能测到有效信号。每声道给出一个解码音频帧内的峰值和均方根电平，单位 dBFS。测试 AAC 每帧 1024 个样本，在 48 kHz 下约 21.3 ms。数字静音以显示下限 −120 dBFS 表达，没有读数时不产生帧。事件泵在常规会话事件队列之前合并，最多每 80 ms 更新一次，读取不等待后端。

- 电平支持可识别的整数和浮点 PCM 解码格式，最多 8 个声道。
- 频谱支持单声道、立体声和至少 12 kHz 的采样率。四阶分频器分界为 120、300、750、1800 和 4200 Hz，最高频带到奈奎斯特频率。立体声按两路功率平均，避免反相信号抵消。分频带有过渡区，邻带可能同时有能量。
- 原始声道随分析支路进入同一统计帧，输出时只选回原始声道，恢复其采样格式。多声道只提供可测的电平，不用总电平填充频谱。无音轨、透传格式或后端不可用时读数为空。

## macOS arm64 实测

使用仓库已生成的 `target/v2-contracts/adaptive/reference.mp4`，其中含 6 秒 440 Hz 单声道测试信号。整个测试使用空输出，无声卡回放，无外部音乐。Homebrew mpv 0.42.0 和 FFmpeg 9.1 的初步对照得到每 1.5 秒 25 至 27 个有效元数据通知。随后使用 [media-sdk-v5 的锁定归档](../../scripts/release/media-sdk-prebuilt.lock.json)，校验并重定位 macOS arm64 库，确认测试二进制链接该归档的 libmpv 0.42.0 和 FFmpeg 8.0.1。

实际 Iris 事件泵在未打开详情面板时显示 AAC、48000 Hz、mono、floatp、约 96 kbit/s，源位深为空。一次测量中，电平为 −21.08 dBFS RMS 和 −18.06 dBFS 峰值，六个频带从低到高分别为 −66.27、−36.13、−23.79、−42.37、−91.45 和 −102.00 dBFS。主频带为 300 至 750 Hz。切换到人声 EQ 后仍能读到频谱。暂停后保留 EQ 的高通滤镜，分析滤镜和读数均已移除，恢复播放后再次采样。取消选择音轨后参数与电平清空，再选回音轨需要新授权。

同一测试程序连续启动三次，预热 500 ms 后依次运行下表各阶段，每阶段 700 ms。消费端仅在阶段结束时读取一次。约每 25 ms 对测试进程执行 `ps -o time=,rss= -p <pid>`，用 CPU 时间差除以实际间隔，100% 表示一个逻辑核心。表内 CPU 和峰值 RSS 为三次中位数。短时间窗下 CPU 时间仅精确到 0.01 秒，数据只适合初步比较。

| 阶段 | 已发布样本数 | 普通会话事件数 | CPU | 峰值 RSS |
| --- | ---: | ---: | ---: | ---: |
| 关闭 | 0 | 21 | 1.50% | 38.12 MiB |
| 电平 | 4–5 | 21 | 1.51% | 38.97 MiB |
| 频谱 | 4–5 | 19–20 | 2.90% | 41.09 MiB |
| 隐藏 | 0 | 22–23 | 1.46% | 40.94 MiB |

隐藏后样本数立即归零。RSS 略有回落，在该窗口内仍比初始值高约 2.8 MiB。播放位置单调前进，每阶段前进约 0.68 至 0.72 秒。此处没有测量物理声卡的音频中断和输出延迟，也没有测量 GPUI 的帧耗时。尚需 Windows 锁定媒体包、实际输出设备切换、长时间运行内存回落及双端可见窗口的复验。

## 同一尺寸下的实窗对照

macOS arm64 的 devtools 宿主加载同一份 48 kHz 参考文件，窗口 920 × 660，播放器静音、音量零。先等实际回报达到预期状态，每阶段等待约 0.6 秒。以下按四次独立进程的中位数记录。CPU 为进程累计 CPU 时间的差值，RSS 为阶段结束时的驻留内存。重绘次数取自窗口计数器，与 GPU 呈现耗时不同。

| 页面与需求 | 后端状态 | 窗口重绘次数范围 | CPU 秒 | RSS MiB | 播放前进秒数 |
| --- | --- | --- | --- | --- | --- |
| 专辑页，尚未授权 | 关闭，无读数 | 1–2 | 0.02 | 203.01 | 0.60 |
| 授权电平 | 有电平，无频带 | 7–8 | 0.04 | 204.52 | 0.60 |
| 授权频谱 | 有六频带 | 7–9 | 0.05 | 205.17 | 0.60 |
| 切到课程页 | 关闭，无读数 | 1–3 | 0.04 | 205.60 | 0.62 |

返回专辑页后无需重新批准同一音轨，实测再次显示频谱。点击停止后授权与读数一起清空。隐藏阶段会显示课程视频视口，布局工作量有变化。这些短时间读数只验证可见需求、采样停止和播放仍在前进，不能据此推算单帧耗时、长期内存或真实输出延迟。

短轨附加回归覆盖了 libmpv 的两个时序问题。初次观察 `af-metadata` 可能先给空对象，只有有效测量才占用限流窗口。定位后第一份新测量可能在 UI 处理定位回执前到达，过期旧帧在原事件泵内按顺序清空。

## 2026-12-26 双端五分钟频谱观测

使用 `check_playback_desk` 的独立配置与空音频输出，播放 400 秒 H.264 和 48 kHz、880 Hz 单声道 AAC 合成样本。工作台为 920×660。未授权、电平、频谱、隐藏四个阶段依次核对采样模式。频谱阶段每轮记录 180 个 GPUI 绘制间隔、进程内存与累计 CPU 时间，随后等待 27 秒再核对采样状态，共十轮。表中 P95 取这 1,800 个间隔，内存取十次采样的最大值。

| 平台 | 经过时间 | 播放推进 | 进程 CPU 时间增量 | 绘制间隔 P95 | 采样峰值 |
| --- | ---: | ---: | ---: | ---: | ---: |
| macOS Apple 芯片 | 307.15 s | 307.13 s | 27.43 s | 16.706 ms | 252,018,688 B |
| Windows 10 x64 | 300.42 s | 300.38 s | 46.16 s | 16.861 ms | 205,094,912 B |

两端隐藏后停止采样，返回时恢复频谱，撤销后授权与样本一起清空。绘制间隔包含调度时间，不能据此推断单帧渲染成本。未测真实声卡输出延迟或音频中断。

## 复跑

使用 [仓库插件播放测试](../../scripts/test-plugin-v2-playback.py)的已有参考文件，按仓库 CI 的方式准备受校验的媒体库。在 macOS arm64 的仓库根目录执行以下命令。Windows 需在对应平台使用锁定包，并将其 DLL 所在目录加入测试进程的 PATH。

```sh
export IRIS_AUDIO_PROBE_FIXTURE="$PWD/target/v2-contracts/adaptive/reference.mp4"
test -f "$IRIS_AUDIO_PROBE_FIXTURE"
d="$PWD/target/iris353-audio"
mkdir -p "$d"
python3 -B scripts/release/fetch-media-sdk.py fetch --target macos-arm64 --output "$d/locked"
tar -C "$d" -xzf "$d/locked" media-sdk/prefix/lib media-sdk/compliance/build-manifest.json
python3 -B scripts/release/verify-media.py --sdk "$d/media-sdk" --stage-test-dir "$d/mac-test-mpv"
export MPV_LIB_DIR="$d/mac-test-mpv"
cargo test --locked -p iris-core --lib player::audio:: -- --include-ignored --nocapture
cargo test --locked -p iris-app --lib custom_workbench_is_window_local
# 按 TESTING.md 构建 devtools 宿主与示例后，同一环境变量也会开启 48 kHz 实窗对照。
python3 -B scripts/test-window-interactions.py --bin "$PWD/target/debug/iris" --workbench-suite "$PWD/target/fixture-final" --output-report "$PWD/target/desktop-final.json"
```

## 独立信号对照

在 FFmpeg 9.1 中对同一 440 Hz 参考信号变速并重采样到 48 kHz，对比各音频帧分频电平的中位数。55、220、440、880、2640、5280 Hz 的最强频带依次为第 1 至 6 带，各带最强电平约为 −21.4、−24.0、−23.8、−25.3、−24.0、−24.0 dBFS。将右声道缩放到左声道的四分之一，测到相差 12.04 dB。数字静音的原始读数为 `-inf`。

单声道、数字静音、左右不对称、反相立体声、80 Hz 低频增益五组对照均得到完全相同的分析前后浮点 PCM 摘要。以下命令只输出元数据和摘要，不写出音频文件。比较的是滤镜稳定运行时的样本一致性。它不能证明实际设备在动态启停时没有瞬态中断。

```sh
stats='astats=metadata=1:reset=1:measure_overall=none:measure_perchannel=Peak_level+RMS_level'
bands='asplit=2[orig][analysis];[analysis]acrossover=split=120 300 750 1800 4200:order=4th[a][b][c][d][e][f];[orig][a][b][c][d][e][f]amerge=inputs=7'
mono="aformat=sample_fmts=fltp:channel_layouts=mono,$bands,$stats,pan=mono|c0=c0,aformat=sample_fmts=fltp"
stereo="aformat=sample_fmts=fltp:channel_layouts=stereo,$bands,$stats,pan=stereo|c0=c0|c1=c1,aformat=sample_fmts=fltp"
for rate in 6000 24000 48000 96000 288000 576000; do
    ffmpeg -v error -nostdin -i "$IRIS_AUDIO_PROBE_FIXTURE" -vn \
      -af "asetrate=$rate,aresample=48000,$mono,ametadata=print:file=-" -f null -
done
for pre in anull volume=0 'equalizer=f=80:t=q:w=1.0:g=5' 'pan=stereo|c0=c0|c1=0.25*c0' 'pan=stereo|c0=c0|c1=-1*c0'; do
    case "$pre" in pan=*) graph="$stereo" ;; *) graph="$mono" ;; esac
    for chain in "$pre" "$pre,$graph"; do
        ffmpeg -v error -nostdin -i "$IRIS_AUDIO_PROBE_FIXTURE" -vn -af "$chain" \
          -c:a pcm_f32le -f hash -hash sha256 -
    done
done
```
