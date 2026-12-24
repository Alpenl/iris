# 本地开发与验收

在仓库根目录用 Python 3.11 及以上版本运行。Windows 可用 `python` 替换 `python3`。构建依赖与各平台安装方法见[测试说明](TESTING.md)。

## 选取检查

```sh
python3 -B scripts/dev.py doctor
python3 -B scripts/dev.py check --dry-run
python3 -B scripts/dev.py check --base origin/main --dry-run
python3 -B scripts/dev.py check
python3 -B scripts/dev.py test playback
python3 -B scripts/dev.py test photo
```

- `doctor` 显示平台、架构、提交、Rust 版本和工具状态。环境变量只显示是否设置。可选的 FFmpeg、ffprobe、libx264 和 cargo-deny 缺失会单列。libmpv 只检查开发库和 Windows 运行库文件，实际链接和加载还需编译测试。构建插件另需 `wasm32-unknown-unknown` 目标。
- `check` 复用 `ci-changes.py --local`，检查暂存区、未暂存改动和未被忽略的未跟踪文件。`--base` 同时考虑本地已有基准与 HEAD 的差异，不执行 fetch。无变更或无法判定范围时选择完整检查。`--dry-run` 只打印分类与命令。
- **Windows 运行 `cargo test` 的 `PATH` 说明**：在 Windows 上，链接 `libmpv` 的测试可执行文件（如 `iris-core`、`iris-plugin-host`、`iris-app`、`iris`）需要运行期 `mpv-2.dll` / `libmpv-2.dll` 位于 `PATH` 中；未配置时裸跑 `cargo test --locked --workspace` 会立即以 `0xc0000135` (`STATUS_DLL_NOT_FOUND`) 失败。通过 `python -B scripts/dev.py check` 或 `python -B scripts/dev.py test playback|photo` 运行会自动把 `MPV_LIB_DIR`（默认 `target/deps/mpv`）前置加入 `PATH`；若需手动直接执行 `cargo test`，先在当前 PowerShell 会话执行 `$env:PATH = "$PWD\target\deps\mpv;$env:PATH"`。
- 所有范围都执行 `check-project.py`，包含 Python 单测、分层约束和已提交官方包校验。需要平台构建时加跑格式、锁定依赖的工作区测试和严格 Clippy。官方包重新构建和双平台专项仍由各自流程验证。
- `test playback` 串行运行核心状态机、目录跳过设置、应用播放编排、窗口隔离和无头会话测试。任一组零命中、进程失败或测试输出不完整时返回非零。可加 `--dry-run` 看过滤条件。
- `test photo` 检查照片头、方向与缩放、快捷键、翻页、幻灯片、缩略图和评分事务。每个过滤条件都要有通过的测试。这个命令无需桌面，也不会生成[实窗验收记录](TESTING.md#照片实测脚本)。

CI 在工作区构建后运行 `test photo --workspace`，直接使用同一组 Rust 测试程序。`test photo --desktop` 单独运行实窗测试，要求已经构建同一提交的 devtools 程序。可加 `--dry-run` 查看命令。各项彼此独立，失败后继续跑其余项，最后统一返回非零。见[实窗验收及图册生成](TESTING.md#照片实测脚本)。

## 打开控件预览

在可见桌面上使用调试版或启用 `devtools` 的开发构建。Windows 将程序路径换成 `target/debug/iris.exe`。

```sh
cargo build --locked -p iris --features devtools
python3 -B scripts/preview-controls.py --bin target/debug/iris
```

[预览脚本](../scripts/preview-controls.py)启动临时实例并等待退出。用 Esc 逐层退出或在终端按 Ctrl-C。四页操作见[控件开发规范](UI-CONTROLS.md#隔离预览)，自动检查见[控件交互回归](TESTING.md#控件交互回归)。

## 构建空间与增量缓存

```sh
python3 -B scripts/dev.py disk
python3 -B scripts/dev.py clean --dry-run
```

`disk` 只读汇总关联工作树的构建目录，列出空间占用、在用文件和内容相同的二进制。硬链接和 APFS 共享数据块会影响实际可回收量。`check` 和无头 `test` 在启动编译前检查目标卷，默认要求至少 2 GiB 空闲。可用 `IRIS_MIN_FREE_GIB` 设置整数阈值。预检无法预测构建峰值，也不自动删文件。

`clean` 默认只预览。需要释放空间时，先停下该工作树的构建，再在支持文件描述符相对操作的 POSIX 系统运行 `python3 -B scripts/dev.py clean --apply`。它检查 Git 忽略规则、文件来源、占用及锁，只处理本工作树 `target/debug/incremental` 下可核实的完整 rustc 会话。共享或自定义目录、预建夹具、路径链接、文件正在使用以及无法确认占用时都会停止。程序、依赖、测试记录和其他项目不属于清理范围。Windows 可先运行 `disk` 查看占用。

## 复核当前版本的证据

```sh
python3 -B scripts/dev.py report
python3 -B scripts/dev.py report --format json --output target/acceptance.json
```

`report` 只读取已有记录。首次运行没有记录时，矩阵各项为 `not_run`。要产生证据，在干净的同一提交上按需执行以下命令，再运行 `report`。插件专项使用[官方包构建环境](../scripts/build-official-plugins.py)与固定版本 Zig。媒体专项生成合成素材，最后一项至少需十分钟。

```sh
IRIS_V2_REUSE_WORKSPACE_TESTS=1 python3 -B scripts/run-plugin-v2-ci.py
# 有可见桌面时，复用上一条命令生成的调试版。Windows 使用 target/debug/iris.exe。
python3 -B scripts/test-folder-skips.py --bin target/debug/iris
# Windows 在专用桌面显式追加 --allow-desktop-capture
python3 -B scripts/dev.py test photo --desktop --mixed-media
python3 -B scripts/test-plugin-v2-playback.py --ffmpeg "$(command -v ffmpeg)"
python3 -B scripts/test-ab-playback.py --ffmpeg "$(command -v ffmpeg)" --ffprobe "$(command -v ffprobe)"
python3 -B scripts/test-plugin-v2-transport.py --ffmpeg "$(command -v ffmpeg)" --ffprobe "$(command -v ffprobe)"
```

A-B 专项以 25 fps、4 秒 GOP 和 48 kHz 静音音轨生成 6 秒本地视频。分别记录三次回跳后首个位置事件相对 A（1375 ms）、回跳前末个位置事件相对 B（3125 ms）的有符号偏差。单帧 40 ms，轮询间隔 5 ms，报告另列实测事件间隔。四帧窗口只用于剔除无关跳转。该测量不提供音频采样点精度。第二个进程从同一临时 Store 读回标记，前后核对源文件哈希，运行后清理临时 Store。

保留 `target/v2-ci`、`target/v2-contracts` 中的原始 JSON、同名 `.evidence.json`、夹具和构建产物。使用预编译夹具或自定义构建目录时，复核也需相同的 `IRIS_V2_PREBUILT_FIXTURES` 或 `CARGO_TARGET_DIR`。脚本核对提交、工作树、平台、架构、运行标识、文件 SHA-256 与测试输出。CI 还核对 GitHub 本次 SHA、run ID 和 attempt。校验能识别记录不匹配，不能认证任意重写的本地文件。

矩阵逐项引用[协议验收要求 A01–A15](PLUGIN_V2_ARCHITECTURE.md#12-验收矩阵与证据)和[遗留验收表 L-01–L-09](TESTING.md#遗留验收表)。`passed` 只表示一项具体测试记录有效。`partial` 表示已覆盖部分条件。回环传输的零超时不能证明播放器零下溢，空输出解码不能证明显示帧时间。文件夹跳过片头片尾和[照片交互](TESTING.md#照片实测脚本)的实窗结果单列，复核播放器摘要及实际时间点或像素比例，不计入插件矩阵。旧提交与历史基准单列，未测项仍待验收。

CI 可在插件专项后生成 JSON 并向作业摘要追加 Markdown。

```sh
python3 -B scripts/dev.py report --require-plugins --github-summary --output target/v2-ci/acceptance.json
```

`failed` 或 `invalid` 返回非零。`--require-plugins` 还要求同一次运行的宿主自检和工作区忽略用例清单均有效。`--require-photo` 要求当前提交、平台及二进制对应的 `photo-mode` 实窗记录有效。照片项目可组合要求。`--require-culling` 检查选片和多窗口标记，`--require-pipeline` 检查原生切图与隐私，`--require-detail` 核对 1:1 单像素细节，`--require-matrix` 复核所选图册。便携图册和区分大小写的文件对会分开标明覆盖范围。

### 导出离线验收包

```sh
python3 -B scripts/dev.py report --require-pipeline --require-culling --require-detail \
  --format json --output target/verified-photo.json --bundle target/photo-check.zip
python3 -B scripts/dev.py verify-bundle target/photo-check.zip
```

解压后用浏览器打开 `index.html`。`report.json` 提供工具可读的摘要，`SHA256SUMS` 记录包内文件摘要。使用新的 ZIP 文件名，避免覆盖先前证据。`verify-bundle` 复核结构、摘要和页面与数据的一致性，失败记录也可以完整保存。请另看各项状态。校验和无法认证作者。

可在导出命令最后追加 `--attach 基线.json 候选.json 合成截图.png`。同类性能记录最多两份，先基线再候选。附件合计不超过 32 MiB，最多 16 件，单张截图及每个导出文件上限 8 MiB。工具会复算指标并只投影允许的字段，失败或不可比时保留原因。原始性能记录另存本地。截图会去掉文件元数据，**像素内容仍可见**，仅附加检查过的合成测试画面。

## 比较实测结果

```sh
python3 -B scripts/dev.py compare v0.0.34 v0.0.35 --results-dir target/performance
```

命令把两个版本和额外参数交给 `scripts/performance.py compare`，沿用其可比性检查和退出状态。照片专项使用 [`bench photo` 和 `compare --photo`](PERFORMANCE.md#照片翻页与原图细节)。
