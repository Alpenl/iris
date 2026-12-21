# 测试与实测记录

## 构建

```bash
brew install mpv                 # 开发用的 libmpv（GPL 构建，不能拿去分发）
cargo build --release --features devtools  # 性能/控制测试专用，不能作为发行包
cargo test --locked --workspace            # 单元、协议、默认启用纯 WAT ABI v2 契约与端到端回归
python3 scripts/check-project.py           # 仓库约束：Python 单测、clippy.toml libmpv/Session 边界与禁止越权 allow、UI 无 target_os、分层依赖与零传递 gpui/gpui-macros/gpui_*、模块零环棘轮、锁中毒与受管线程登记、devtools/test-support 门禁、SVG 图标、嵌入/示例插件与工具链同步校验
cargo deny --locked check         # RustSec、许可证、依赖选型和来源检查
```

libmpv 可通过 `MPV_LIB_DIR` 指定。Windows x64 MSVC 默认查找工作区 `target/deps/mpv/mpv.lib`。验证自建 SDK 时，把 `prefix/lib` 设为 `MPV_LIB_DIR`，并将 `prefix/bin` 加入 `PATH`。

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
python3 -B scripts/test-plugin-v2-transport.py --ffmpeg "$(command -v ffmpeg)" --ffprobe "$(command -v ffprobe)"
cargo test --locked -p iris-core --lib loopback_relay_synthetic_throughput_baseline -- --ignored --nocapture
cargo test --locked -p iris-plugin-host --lib loopback_relay_synthetic_throughput_baseline -- --ignored --nocapture
cargo test --locked -p iris-plugin-host --lib compare_pulley64_vs_cranelift_dispatch_and_plugins -- --ignored --nocapture
```

前两项需要含 libx264 的 FFmpeg，分别验证本机 HLS 解码与跳转、十分钟 4K 样本回环传输。传输测试不验证解码、显示或公网播放。结果写到 `target/v2-contracts/` 下的 `adaptive-receipt.json` 与 `transport-receipt.json`。只有本次命令成功且对应记录的 `exit_code` 为零，才计为通过。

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
- 选择 `mode=local`、`publish_release=false` 时，工作流回放最近两个签名发行版。候选包只执行本机打包检查，不签署新的更新清单。正式发布会把旧客户端校验放在签署候选清单之后、发布之前。旧版本或基础包不可用时停止。
- macOS 的 `local` 试跑不接收固定签名凭据。发布时若配置[钥匙串连续性签名](MACOS-SIGNING.md)，`verify_payload.py` 只接收公开的证书指纹，在只读 DMG 中复核应用签名、叶证书和指定要求。发布前还要核对两种架构的 DMG 和 ZIP 构建清单，签名方式或指纹不一致即停止。
- 重试发布时已存在的附件必须与本次暂存结果一致。草稿绑定整套附件摘要，公开版本必须已有可验证的清单和签名，才能补传有证据的缺项。内容冲突时保留原件，禁止以同一版本替换不同内容。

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

手动触发 GitHub Actions 的 `Checks` 时，勾选 `photo_desktop` 会在各宿主上先独立探测图形能力。已知缺少必要图形支持的机器在 `photo-desktop-environment.json` 中记为 `blocked`，不会获得实窗通过记录。具备条件时运行基础三组与 `--collection` 五组并严格复核。手动检查未启用 `--mixed-media`。Windows 还会用固定版本和 SHA-256 的 Pillow 生成下节的可移植图册，逐项检查实窗像素，要求 `photo-matrix` 通过。该图册不含 HEIC 和带 ICC 的色块。检查工作流摘要和各架构的 `iris-photo-*` 附件，区分硬件阻塞、测试失败和实际通过。CI 不上传截图或原始日志。大目录响应与持续翻页的测量方法见[性能基准](PERFORMANCE.md#目录规模与同尺寸翻页)。

### 复制图片、文件及筛选结果

离线执行 `python3 -B scripts/test_photo_transfer.py` 可检查透明度、元数据、像素格式和验收记录的负例。实窗版必须使用 `iris/devtools` 构建并显式允许打开桌面窗口。以下是 macOS 调试版的命令。

```bash
python3 -B scripts/test-photo-transfer.py --bin target/debug/iris --allow-desktop
```

macOS 仅使用本轮独享的 UUID 命名板，由系统 clang 编译的独立接收器分别以 `NSImage` 和文件 `NSURL` 接收，退出时释放命名板。Windows 会替换桌面剪贴板内容，所以只允许在专用的 GitHub 托管 Windows 运行器上启用。另一进程使用 Win32 API 核对剪贴板所有者、PNG、`CF_DIBV5` 和 `CF_HDROP`。运行 release 开发版时指定对应二进制并加 `--release`，脚本会核对应用报告的调试断言状态。

测试用合成素材检查方向、透明度、隐私标签、原生截图、Unicode 文件名、筛选、同名改名、源替换及部分失败。先导出两张未评分照片，再淘汰当前照片并隐藏，确认第二次只导出另一张。撤销淘汰后两张都应再次导出。每次均核对目标文件名和字节内容。命令由真实右键菜单触发。测试配置把文件夹选择结果固定到临时目录，仍需手动确认系统文件夹选择器及取消交互。测试只输出摘要，验收文件位于 `target/v2-contracts/photo-transfer.json`。本地调试加 `--standalone` 可仅执行验证，不发布验收记录。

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

- **主题对比度与示例主题无损回归**（`crates/iris/src/theme/{mod,contrast}.rs`）：直接解析 5 套示例主题（`examples/plugins/{cinema-ui,daylight-studio,nordic-glass,pot-studio,slate-minimal}/plugin.json`）喂入 `ThemeTokens::resolve_scaled()`，断言 `danger` 保持红相（`r > g && r > b`）、`accent` 保色相不被洗成灰白/纯黑、前景亮度单调保序、`cinema-ui` / `nordic-glass` / `slate-minimal` 保留半透明 `dock_bg`（`0.78..0.99`），以及 `slate-minimal` 的无边框透明线 `#00000000`、零圆角与 `UiShellSpec` 字段完整生效；并断言空 `UiThemeSpec::default()` 覆写默认 `"graphite"` 时 `accent` / `danger` / `text_dim` / `text_faint` 100% 无损。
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
```

- [控件脚本](../scripts/test-controls.py)驱动[四页样例](UI-CONTROLS.md#隔离预览)，按实际控件边界点击，用 GPUI 按下和松开事件检验 Enter 与空格。核对监听次数、焦点、禁用与忙碌、表单冒泡、菜单切换、复制反馈续期和重置。等待渲染就绪后再读取几何与状态。`--output-report` 可省略。
- 表单页组合深浅两种主题、四档尺寸、中英文和 960 × 660、480 × 660 两种窗口，共 32 组。检查长标签换行、两端点击和样例值保留。其余三页另查两个窗口下的英文 XL 布局。照片的真实缩放边界见[混合媒体与幻灯片](#混合媒体与幻灯片)。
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

1. **确定性语料回放**：`crates/iris-plugin-host/src/tests/fuzz.rs` 通过单一发现入口同时遍历 `crates/iris-plugin-host/tests/corpus/plugin-v2/` 与 `fuzz/corpus/{hls,range,http_head,chunked}/`（目录布局兼容 `cargo-fuzz`，两处种子不重复），并在测试外层设置单一总看门狗（回放前将当前用例标识写入原子变量，超时打印用例标识并调用 `std::process::abort()` 终止进程）。同时使用 `fuzz/corpus/hls/` 固化 `iris-core`（`playlist.rs`）与 `iris-plugin-host`（`hls_parse.rs`）在「接受/拒绝」与「提取 URI 列表」上的差分基线，供 `R-06` 合并语法时逐项对照。
2. **有界确定性 PRNG 变异**：在同一测试目标内按 `IRIS_FUZZ_SEED`（默认 `0x495249535632`）与 `IRIS_FUZZ_ITERATIONS`（默认 `2000`，上限 `20_000_000`）对全部种子做有界确定性字节变异回放。
3. **覆盖率引导的持续 fuzz**：需要独立插桩工具链与常驻战役，归入下方「遗留验收」表（`L-02`）在首发 `0.1.0` 前执行。

```bash
# 运行确定性语料回放、HLS 差分基线、看门狗死循环自检与默认 2000 轮有界变异
cargo test --locked -p iris-plugin-host --lib tests::fuzz:: -- --nocapture

# 加大有界变异轮数（例如 100,000 轮）
IRIS_FUZZ_ITERATIONS=100000 cargo test --release --locked -p iris-plugin-host --lib tests::fuzz:: -- --nocapture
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
| 时间/快捷键与播放控制 | 底栏时间、悬停气泡、章节菜单、OSD、音频卡片及原生 A-B 循环（含 `>1h` `H:MM:SS`）格式一致 | #1 | `R-10` | 未执行 | 未执行 |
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
| `L-02` | 覆盖率引导的持续 fuzz 战役（ABI、包解码、URL/HTTP 头、HLS 清单、`Range`） | #2、#9 | 确定性语料目录 `fuzz/corpus/` 与有界变异回放已由 `R-01` 落地并每次 CI 运行；未启常驻覆盖率引导战役 | 首发 `0.1.0` 正式发版前，或修改零信任解析器边界时 | 安全与网络/宿主维护者 | 使用 `cargo-fuzz` / LibFuzzer 对各解析目标执行持续语料战役，零崩溃/零内存越界/零超时，并将最小化新边界语料沉淀回 `fuzz/corpus/` |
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

以上调试构建的结果不用于评估性能。GPUI 0.3.0 和 0.2.2 的发布构建仍待同机对照测量。

### 社区插件升级与接口冻结（2026-12-17）

- 发布前用 `python3 -B scripts/release/community_plugins.py /path/to/iris APP_VERSION` 核对[线上目录](https://github.com/iris-plugins/.github/blob/main/registry.json)与真实 GitHub 最新发布包。正式发版在签名材料清理后、产物上传前，用每个平台打包的 Iris 检查。网络异常、目录缺项、最低宿主不满足、摘要不符、身份或版本不符、宿主拒绝均会中断。签名作业不执行社区 Wasm。
- 已验收哔哩哔哩 0.2.4、红果短剧 0.3.2、YouTube 0.0.8、百度网盘 0.0.7、Slate 0.1.4。五包均声明 API 0.0.3。在 macOS Apple 芯片的 API 0.0.3 与 0.1.0 宿主、Windows x64 已安装 v0.0.43 上通过归档检查。另在 macOS 候选宿主的临时 AppRig 中逐个审核、安装、激活五包，隔离目录及内存凭据库，均进入 Ready。
- Windows x64 v0.0.43 启动自动更新哔哩哔哩 0.2.3 和红果 0.3.1，两者安装身份和凭据索引摘要均保持不变。在独立测试桌面和隔离配置中使用更新后的安装记录、插件状态和同一 Windows 用户的系统凭据库。哔哩哔哩关注页和红果收藏页可用，红果账号显示同步完成。从列表点播后均显示 D3D11 硬解，暂停退出时分别记录 15.867 秒和 27.267 秒。音量为零，未核验声音；窗口捕获不含硬件视频层，未核验画面质量。YouTube、百度网盘未进行在线登录和播放验收。

### 插件生态与工作台契约验证（Issue #269 / API 0.0.3）

本节记录 `gpui-0.3.0` 分支上 Issue #269 的实现、Linux 无头验证和 macOS 原生复审。关闭条件需要结合各平台实际验收结果判断。

当前按 Issue 原文顺序维护[七项验收清单](plugin-workbench/12-acceptance.md)，时延、内存、唤醒和体积的测量方法与样本见 [GPUI 发布构建对照](plugin-workbench/13-gpui-performance.md)及[启动、输入与体积复测](plugin-workbench/14-performance-followup.md)。下面的模块表保留首次移植时各套件的覆盖情况，表内待跑项以清单中的后续记录为准。

#### 按模块整理的历史测试

| 测试主题 | 核心契约与验证套件 | Linux 无头自动化状态 | 原生平台 / 实机状态 |
|---|---|---|---|
| 1. API `0.0.3` 声明式工作台、本地化与规范校验一致 | `iris-api`（`workbench_view`、`i18n`、`svg`、`v2/{manifest,wire,source,enhance}`）、`iris-plugin-sdk`（`workbench_view` 构建器与 `examples/validate-manifest.rs`）、`iris-plugin-host`（单一复用 `iris-api` 校验器与 `check_archive_bytes_with_options`）、`iris --check-plugin-archive [--allow-official]`、`scripts/test_iris_plugin_cli.py`（`check`/`pack`/`preview`/`--template workbench` 与 `UNVERIFIED` 语义）、`scripts/build-official-plugins.py --check --output Resources/Plugins`、4 个新示例包（`example.amber-dial`、`example.amber-dial-marks`、`example.deep-cinema`、`example.subtitle-translator`） | 已实测通过（`iris-api` 38、`iris-plugin-sdk` 18、官方与示例包 13/13 归档校验通过、`test_iris_plugin_cli.py` 26/26） | 需 macOS / Windows CI 全量重跑 |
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

- 在 Checks 手动启用 `photo_desktop` 后，具备图形设备的两端还会跑 [工作台实窗验收](plugin-workbench/15-platform-verification.md#8-可重复的实窗验收)。结果在 `iris-photo-*` 工件的 `workbench-desktop.json`，图形设备缺失时只记录环境。不能把无头测试计作实窗通过。
- 照片实窗测试对动画记录首次观测到目标帧的 `frame_ms`，用末帧到下一轮首帧的观测间隔校验停留时长，避免两次截图耗时不同造成误差。截图前后须为同一帧，像素、暂停和静态图首显继续用截图完成时的 `ms` 和 `open_ms` 验证。
- 真实播放进度环可用 `python3 -B scripts/test-window-interactions.py --bin target/debug/iris --workbench-dial <example.amber-dial.irisplugin>` 单独复测。使用带 devtools 的构建和打包后的示例。脚本检查命中、预览、提交、键盘与取消后的延迟松手。
- 官方 WebDAV 的回环测试同时覆盖一万条目录和超限拒绝。使用内嵌官方包，显式运行默认忽略的集成测试，命令见[七项验收清单](plugin-workbench/12-acceptance.md)。
- 在带 devtools 的构建上用同一脚本的 `--plugin-lifecycle <example.watch-stats.irisplugin>` 测照片、菜单、50 个无关插件和安全模式重启。用 `--workbench-video <example.deep-cinema.irisplugin>` 在无遮挡的测试桌面检查宽窄窗口中的视频像素。`--workbench-dial` 也可传入 `example.amber-dial-marks.irisplugin` 验证章节刻度增强。基础版还会检查同一画布的两个进度环。Windows 通过 UI Automation 验证切换媒体后旧控件失效、新控件能设置绝对进度。实窗回归会切换焦点和全屏，应在独立测试桌面执行。
- [双平台实测与剩余项目](plugin-workbench/15-platform-verification.md)区分 Windows 桌面、原生恢复、双屏移动、回环 WebDAV 和仍需设备配合的验收。

### 对抗式代码审查回归（Windows x64）

- 使用自建 LGPL libmpv 运行 `cargo test --locked --workspace --future-incompat-report`，157 项通过，包括认证 HLS 原生播放、HTTP 截断处理、插件进程与 IPC 背压、凭据和历史记录迁移、预设回退及单实例确认。
- `cargo clippy --locked --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check`、`python scripts/check-project.py` 和 cargo-deny 0.22.0 的四项检查通过。GPUI 0.2.2 的传递依赖 `proc-macro-error2 2.0.1` 仍有上游未来不兼容警告。
- Windows 实窗验证了 D3D11VA 播放和暂停、置顶、恢复外观快捷键、通过第二实例打开 EXIF 方向 6 照片，以及转发时主实例日志保留。视频和照片截图位于 `target/audit-evidence/`。发行构建的 `--help`、`--version` 和非法选项退出码也通过实测。
- 模拟 `DXGI_ERROR_DEVICE_REMOVED` 后，实窗的 D3D11VA 播放从 `0.60 s` 继续推进到 `1.63 s`，并抓取了恢复后的可见画面。
- Windows 无签名安装包和 ZIP 已生成，两次打包续跑的 `SHA256SUMS` 一致，清单中的 SHA-256 逐件校验通过。许可包和对应源码分别归档。产物在 `target/audit-final-release/`。安装测试检测到本机已有 Iris 注册信息后退出。
- Windows CI 原先已运行工作区和 UI 契约测试，插件指南原先已列出 `OverlayNode` 配额。仓库中的 shell 脚本已有 LF，现用 `.gitattributes` 让签出时也保留 LF。
- TCP 建连支持取消。系统 DNS 调用在后台完成，同一主机合并请求，最多同时保留 8 项。Unix 插件负责自行脱离进程组的辅助进程，Windows 使用 Job 回收。macOS 原生窗口、媒体键和 Keychain 变更需要 macOS 实机验证。

### 审计复审回归（Windows x64）

- 专项用例覆盖 HLS 属性语法、HTTP 中继在限流后恢复接收 Range 请求、历史文件锁竞争、插件停机落盘、预设捕获插件差量与文本输入时的快捷键。
- 独立 Windows 实窗验证了 480 px 窄窗和 560×320 小窗中的命令面板、遮罩右键隔离、最小化时切换视频并继续播放、D3D11 设备重建后恢复可见硬解画面，以及 90° HEIF 的 `2000×3000` 显示尺寸。复审截图位于 `target/audit-fix-smoke/`。
- macOS SDK 迁移使用打包回归测试验证路径解析。OpenGL 图层与真正的 macOS 打包仍需在 macOS 上运行验证。

### 0.0.1 审计修复回归（Windows x64，2026-11-23）

- `cargo test --locked --workspace` 通过 115 项，覆盖旧历史迁移、并发写入、权限与日志、请求乱序和超时、远程照片稀疏读取、万项队列及子进程清理。使用真实 libmpv 的两源 HLS 用例检查跨源分片接收的请求头。
- 实际打开两个视频与一份字幕，首个视频播放并挂上该字幕，队列保留两项。Windows 系统媒体会话显示正确标题，系统暂停命令使 Iris 进入暂停状态。另用第二个 Iris 进程投递含空格和中文的媒体与两份字幕，第二进程以 `0` 退出，主实例打开所选媒体并挂上两份字幕。
- 通过临时插件实际播放受请求头保护的 HLS 视频，服务端收到了播放列表及三个分片。关闭窗口后，隔离数据目录的日志与可逆编码记录均未检出该次凭据。
- 在创建输出目录前，打包脚本拒绝与当前 `0.0.x` 工作区不符的版本，含签名发行模式。Windows PR 工作流使用锁定源码生成的媒体运行库执行全工作区测试。
- 本地未签名的 Windows x64 安装包和 ZIP 的 SHA-256 与构建清单一致。安装后读取到 33 种扩展名的 `OpenWithProgids` 值与正确的带引号启动命令。安装版 `--version` 返回 `Iris 0.0.1`，在仅含系统目录的 `PATH` 下实际显示 MP4 和 JPEG，两个窗口均以退出码 `0` 关闭。卸载后程序及 Iris 的关联值清除。验收结果保存在 `target/qa-0.0.1/result.json`。
- 本轮 macOS 跨全屏空间置顶与 Keychain 升级体验仍需 Mac 实机验证。Windows Authenticode、macOS Developer ID 签名与公证仍需发行凭据。

#### Windows 插件启动与全屏目录

- 在真实 Iris 启动 Python 插件时捕获 Windows 的进程创建事件，在插件入口执行前强制结束 Iris。观察到宿主与插件均退出，插件入口的标记文件未创建。另一个回归用例在子进程执行前检查它已经属于指定的 Job。
- 在 3840×2160（175% 缩放）与 2560×1600（150% 缩放）的屏幕上分别验证右、左停靠。检查截图最外侧的像素，确认进度条横跨整个视口，目录紧贴停靠边缘。鼠标进入目录后停留，目录保持展开。移回画面或直接跨到旁边的显示器后收起。退出全屏时恢复原先的窗口目录设置。
- 工作区 121 项测试通过，Clippy 与架构门禁通过。截图、布局测量与进程退出记录位于 `target/qa-edge-0.0.1/`。

### 照片边界（2026-11-20）
环境：Apple Silicon，P3 屏，release 构建，窗口 1440×900，Homebrew mpv 0.42。


| 项目 | 结果 | 说明 |
|---|---|---|
| JPEG 的 EXIF 方向（1/3/6/8） | 通过 | 四种方向都正确 |
| HEIC 分块（48 MP） | 通过 | 完整拼出 8064×6048 |
| HEIC 方向 | 修复后通过 | 修复前：文件带 90° 旋转标记，mpv 报告 rotate 0，竖拍照片横着显示。`video-rotate=90` 对分块 HEIC 也无效（JPEG 有效）。修复后用 `vf=format=rotate=90`，`video-out-params/rotate` = 90，截图与 EXIF 方向 6 的 JPEG 一致 |
| 超过 16384 像素 | 修复后通过 | 修复前：20000×3000 和 4000×40000 只显示蓝屏，mpv 报着色器错误；12000×12000 能显示，但有创建纹理 / 帧缓冲失败的报错，内存约 760 MB。修复后长边超过 8192 的图先缩小：三张都正常显示，mpv 无报错；加载 20000×3000 约 1.1 s、4000×40000 约 2.9 s，进程内存最高约 1.07 GB（解码整图时） |
| 翻页延迟（48 MP，19 次） | 偏慢 | JPEG 中位数 88 ms，偶尔 300~440 ms；HEIC 稳定在约 300 ms。对照：系统 ImageIO 把同样的 HEIC 解码并缩到屏幕尺寸约 100 ms |
| 连按 10 次翻页 | 通过 | mpv 丢掉中途没解完的图，不会越积越多 |
| 内嵌 ICC | 通过（修复后） | 见下 |

### 色彩（2026-11-21）

- **修复前**：视频层没有标注色彩空间，系统把 mpv 的输出当成屏幕原始值。不管图片带什么配置文件，像素值都一样；sRGB 纯红显示为 (252,0,0)，应为 (234,51,35)。所有 BT.709 视频在 P3 屏上都偏艳。同一窗口里 GPUI 界面的颜色是对的。
- **修复后**（视频层标 Display P3，mpv 输出 `target-prim=display-p3`、`target-trc=srgb`）：sRGB 和无标签内容与预期值相差不超过 3 个色阶，例如红色测得 (231,50,35)，预期 (234,51,35)。1080p 测试画面改动前后并排比较，色条不再过饱和。
- **视频层修复后的遗留**：带 P3 / Adobe RGB 配置文件的照片被当成 sRGB，显示偏淡（P3 红测得 (231,50,35)，应为 (255,0,0)）。修复前这类照片在 P3 屏上碰巧是对的，因为两个错误互相抵消。
- **逐张覆盖原色后**（`crates/iris-core/src/photo/`）：21 个色块（PNG / JPEG 测试素材，另加 sips 生成的 P3 / Adobe RGB HEIC、P3 TIFF 和带 nclx 的 HEIC）与 ColorSync 预期值相差都不超过 3 个色阶，例如 P3 红 (252,0,0) 对 (255,0,0)。Adobe RGB 纯绿超出 P3：mpv 默认映射测得 (0,241,105)，改为 `gamut-mapping-mode=clip` 后 (0,249,45)，预期 (0,250,45)。EXIF 方向和翻页延迟（JPEG 中位数 89 ms、HEIC 296 ms）不变；照片之后打开视频，`vf` 已清空。
- WebP：`make-webp-test-media.py` 生成的色块已进单元测试（`photo::tests::reads_colour_from_test_media`，sRGB / P3 / Adobe RGB 都识别正确）。
- **未实测**：放在网络盘上的照片。文件头读取已移到后台线程（`player::prepare`），不再卡界面，但慢盘上的打开延迟没有测过。

### 视频 CPU（色彩修复前后，同一脚本、同一窗口尺寸）

| 片源 | 修复前 | 修复后 | 掉帧 |
|---|---|---|---|
| 1080p60 H.264 | 30.7% | 31.6% | 0 |
| 4K HEVC 10bit | 22.3% | 22.3% | 0 |

两边都是 videotoolbox 硬解，差别在噪声范围内（早期 2026-11-20 不同采样口径下的历史数字不再直接与该表横向比较）。

### 未验证 / 未复现

- macOS 本轮修改后缺少实机环境；既有历史记录保留，但不能当成本轮新代码的复验。
- 一次全新启动后先开图片黑屏的历史记录：Windows 本轮有独立新进程首图验证；不等于 macOS 已复现／解决。
- HDR、Windows ACM 与任意显示器 ICC 组合未做完整验证；不宣称 HDR 正确。

### Windows 基本操作与合成（2026-11-21）

环境：Windows 11 x64，Rust 1.100.0，MSVC Build Tools；独立测试进程，私有控制端点和设置文件。

| 场景 | 当前证据 |
|---|---|
| 原生视频层 | 实际 `current-vo=libmpv`，`hwdec-current=d3d11va`，1280×720 H.264 时间前进；D3D11 层在 GPUI 下方可见 |
| 启动 | 首轮发现缺少 Common Controls v6 导致 `TaskDialogIndirect` 在 main 前加载失败；嵌入应用 manifest 后正常 |
| 窗口 | resize、最大化、全屏／Esc、边框实际鼠标拖拽逐帧截图；未见明显错位和异常强调色底色，退出码 0。不保证所有硬件或每一帧严格同步 |
| 精确跳转 | 暂停在 2.000000，右键到 7.000000，左键回 2.000000；素材关键帧间隔 6 秒 |
| EOF 重播 | `eof-reached=yes` 后空格，位置 0.200000，`pause=no` |
| 音轨／字幕 | A 从音轨 1 切至 2；J/V 正常处理 |
| 字幕安全区 | 全屏工具栏显示时 `sub-margin-y-offset=77`，截图字幕位于工具栏上方；退出全屏恢复 0 |
| 照片交互 | 键盘／滚轮缩放、实际鼠标拖拽（pan-x=0.04、pan-y=0.025）、0 归零、空格切换 1:1；目录滚轮前后 zoom 均 0.915936 |
| 切回视频 | 照片左键翻到上一视频，`vf` 空、`video-zoom=0`，D3D11VA 恢复 |
| 控制流 | Windows 命名管道同用户连接与重连已实际使用；普通 release 的关闭验证另见分发验证记录 |

补充精确焦点验证：实际点击音量第 3 格后 `volume=30`，空格令 `pause=yes`，音量仍为 30；未重复触发音量点击。实际拖动自绘标题栏，窗口左上角从 (120,100) 移到 (180,130)，正常退出。原始日志在 `target/focus-proof/`。

当时截图与原始日志位于忽略目录 `target/interaction/`、`target/features/`、`target/composition/`。它们是本机证据，不随源码提交。早期 GPL 第三方开发 DLL 只用于首轮开发；发行包必须切换到自建 LGPL SDK。

### 自建 LGPL SDK 与照片回归（2026-11-21）

Windows 媒体库已在 WSL 中从固定源码实际编译：mpv `d11ffba253def00b5172c4b8b47e6b2eb765cae1`、FFmpeg 8.0.1、dav1d、zlib、libass、libplacebo、Little CMS 等。六个 FFmpeg DLL 的运行时许可 API 均返回 `LGPL version 2.1 or later`；配置关闭 GPL、version3、nonfree、Chromaprint，mpv 关闭 GPL/Lua，只动态链接媒体库。PE 依赖图没有 FFTW、libgcc 或 libstdc++ 动态依赖。

- 完整 SDK：`target/lgpl-media-sdk/`；对应源码 `compliance/corresponding-source.tar.gz` 为 335204190 字节，SHA-256 `61eaaa981810857cd0a71e8868c6214565e8ec9147b265ae3618f91c9aa39753`。
- **13 个单元／回归测试通过**，使用最终自建媒体库。新增几何测试覆盖光标锚点、平移边界、复位；字幕安全区测试等待实际观察属性变化，验证 106 → 0，避免把异步排队当成功。
- 实际启动自建库时发现无 Lua 构建不包含 `osc` 等选项；现在仅允许这组脚本选项返回“编译时不存在”，其他初始化错误仍失败。
- 最终自建库独立窗口照片回归通过：JPEG EXIF 方向 6、带 `irot` 的 HEIC 方向 6（输出 rotate=90）、1000×750 HEIC、8064×6048 HEIC、20000×3000 PNG、4000×40000 PNG、12000² JPEG、sRGB PNG／WebP。都有真实截图；巨图经过 `scale`，无蓝屏，进程正常退出。
- Windows 实际读取系统显示器 ICC：`sRGB Color Space Profile.icm`。目前该显示器为 sRGB 配置；不能由此宣称所有广色域／ACM 组合均已校准。
- HEIC 硬解在本机不支持对应 still-picture 形态，mpv 尝试后使用真实软件 HEVC 解码（`hwdec=no`），并非伪造画面；日志保留硬解拒绝信息。
- 输出位于 `target/final-photos/`。记录中的 elapsed 包含等待与截图，不用作翻页性能数字。早期长时间 harness 被外部窗口操作干扰的结果不计入通过证据。
- 补充 Windows 真实色彩表面验证：固定源码 Little CMS 生成 P3／Adobe RGB 配置文件，PNG／WebP／TIFF 各一张；窗口像素与 Pillow/Little CMS 转到本机 sRGB 的预期值最大误差为 0／1／0、1／2／1 色阶。使用最终自建 DLL，截图和结果在 `target/icc-proof/`；不是 ColorSync，也不推广为任意 ICC 全覆盖。
- AVIF 单独首图启动验证：800×600，`video-codec=Alliance for Open Media AV1`、本机 `hwdec=d3d11va`，正常退出。SDK 的 dav1d 软件解码能力另由配置门禁要求，不把硬解结果当成软件性能数据。
- macOS arm64 / Intel 的构建配方和工作流已实现，但本轮没有 Mac，未执行；Developer ID、公证和 Authenticode 实签均未执行。用户确认当前只产未签名本地包。

### 未签名发行版验证（2026-11-21）

已用 `package.py --mode local` 的普通 release 可执行文件启动真实窗口：将 PATH 缩减为 Windows 系统目录，仍能加载 exe 同目录的自建媒体 DLL，显示视频，接收原生空格／F／Esc，关闭退出码 0。设置 `IRIS_CONTROL` 后命名管道仍不存在（Win32 error 2），运行日志没有监听记录；GUI 版通过 `IRIS_LOG` 写出 D3D11 和显示器 ICC 诊断。证据在 `target/package-smoke/`。

签名门禁实际执行：`--mode release` 在没有证书时以 `Signed release requires IRIS_WINDOWS_PFX` 失败，未伪装为已签名。当前 `.exe` 为 GUI subsystem，不依赖用户的 VCRUNTIME DLL（应用侧静态 CRT，媒体库仍为可替换 DLL）。

发行版截图另外暴露首次暂停全屏使用旧 canvas 高度、字幕上移过多；改用当前 `Window::viewport_size()` 计算全屏安全区。修复后首个暂停全屏立即为 77、退出为 0，精确跳转／重播／照片变换整条实测仍通过，不再依赖下一次 UI 重绘。

最终本地安装包 `target/dist-final/Iris-0.1.0-windows-x86_64-local-setup.exe` 已实际安装至独立测试目录，检查媒体／Rust／Iris 对应源码及双许可证存在；启动安装后的 `iris.exe`，仅系统 PATH 下视频与全屏正常、调试端点不存在、退出码 0；随后实际卸载成功。日志与结果在 `target/installer-evidence/`，测试安装已移除，未覆盖用户已有程序。

最终发行目录为 `target/dist-final/`，早期 `target/dist-local/` 只作增量编译与合规缓存，不作为最终交付。macOS 和正式签名不因本地安装成功而视为通过。

安装程序为 459494264 字节，SHA-256 `e8cd34e2373a83c621edc621ac70ebde3f111b77b3676a2ae79183c7fd7c389b`。`Get-AuthenticodeSignature` 实际结果 `NotSigned`，与 `unsigned-local` 清单一致，不使用自签冒充发行签名。

### 合并 Windows 验证分支后（2026-11-21，macOS）

远端 4176e96（Windows 实机验证版）为底，移入本地的收藏、续播、目录过滤、后台打开准备、单实例和 `iris-core` 拆分。

- `cargo test --workspace` 17 项通过；`cargo clippy --workspace --all-targets -D warnings` 在 macOS（默认、`devtools`、release）和 Windows 目标上都无警告；`scripts/check-project.py` 通过。
- Windows 目标在 Mac 上交叉检查：`x86_64-pc-windows-msvc` 的 debug `cargo clippy` 通过（`ring` 的 C 构建脚本用占位编译器跳过，不链接）。release 检查要编译 GPUI 的 HLSL 着色器，只能在 Windows 上跑，由 `.github/workflows/check.yml` 承担。
- 独立实例端到端（debug 构建，私有 socket 和 `IRIS_SETTINGS`）：视频跳到 8 秒按 S 收藏、`filter favorites`、`filter photo` 下按 → 只翻到照片；退出时在 12 秒，重启后同一视频从 12.0 秒继续，收藏仍在，音量 94 恢复。顺带发现并修复：音量经 ↑ 超过 100 时，保存的值会被下次读取整个丢弃，现在保存时限制在 0–100。
- **未验证**：Windows 单实例转发（只过了类型检查）；macOS 从 Finder 打开文件（`on_open_urls`）；这一轮界面在 Windows 上的实机表现。

### 界面重做（2026-11-22，macOS）

工具栏压成一行、时间轴并进工具栏上沿、SVG 图标、悬停提示、目录重排，见 README“界面”一节和 DECISIONS 1.8。

- `cargo test --workspace` 18 项通过（新增 `pixel_scale_reads_one_at_actual_size`）；`scripts/check-project.py` 通过；`cargo clippy --workspace --all-targets -- -D warnings` 在 macOS（默认、`--features devtools`、`--release`）和 Windows 目标（debug）上都无警告。
- Windows 目标的交叉检查这次把 `CC` / `AR` 换成一个只按 `-o`、`-Fo`、`-out:` 和 `ar` 参数创建空输出文件的占位脚本：`ring`、`psm`、`stacker` 的构建脚本要求输出文件存在，单用 `/usr/bin/true` 会失败。产物不链接，只用于 clippy。
- 独立实例实测（release + `devtools`，私有 socket 和 `IRIS_SETTINGS`，窗口 1280×800，截图用 `snap`）：空状态；视频工具栏；Tab 收起目录及提示文字；指针移到时间轴上变粗并显示该处时间；工具栏上的悬停提示不压住工具栏和时间轴（窗口左右边缘都试过）；音量格为灰色；收藏后 `filter favorites` 只列收藏，工具栏星标为橙色；目录放右侧时的视频和照片；照片适应窗口显示 48%，按空格到 1:1 显示 100%。
- 点击行为：点时间轴从 1.67 秒跳到 8.33 秒；点第 3 格音量把音量设为 30；点完按钮再按空格只切换暂停，不会再触发刚点过的按钮。
- 全屏实测（同一套独立实例，MacBook 内建屏；全屏窗口 1470×923 逻辑像素，不含刘海区）：
  - 工具栏悬浮在画面下方，离屏幕左、右、下边缘各 16px；文件名和媒体信息浮在顶部、目录的另一侧。
  - 工具栏显示时 `sub-margin-y-offset=53`，字幕落在工具栏上方；工具栏隐藏后和退出全屏后为 0。
  - 指针停在画面上 2 秒后工具栏和文件名一起隐藏，移动指针即恢复；指针停在工具栏上、目录弹窗打开时都不隐藏。
  - Tab 在左侧弹出目录；弹窗右上角的按钮把它换到右侧；点画面关闭弹窗。
  - 工具栏右端“退出全屏 Esc”的提示显示在工具栏上方，不压住工具栏；时间轴悬停变粗并显示该处时间。
  - 照片全屏适应屏幕显示 61%，悬浮工具栏补上边线；Esc 回到窗口，目录停在右侧，照片 48%。
- 全屏实测时发现并修复了过期的悬停提示：在提示出现之前点按钮，GPUI 过一会儿仍按点击前的文字和位置弹出提示。点“播放”后，暂停图标上方冒出“播放 Space”；在目录里换边后，按钮原来的位置上冒出“目录移到右侧”。原因是 GPUI 0.2.2 在指针移动时就按当时的文字排好提示，按下鼠标只清掉已经显示的提示。现在会变的按钮和工具栏那一行的元素 id 带上状态或布局，变化后旧提示随旧元素丢弃。复测（窗口和全屏各一遍）：点播放后不再出现旧提示，移动指针后显示“暂停 Space”；换边、点目录按钮、Tab 收起目录后都没有残留提示。修复后重跑 `cargo test`、上面四种 clippy 和 `check-project.py`，都通过。
- **未验证**：按住时间轴拖动（只测了点击）；全屏只在内建屏上测过，没测外接屏和多屏；Windows 实机上的新界面。

### 成熟播放器体验完善（2026-11-22，GitHub Actions）

范围：可调宽虚拟化目录（`uniform_list`）、搜索与多维排序、子目录导航、设置面板、60fps 跟手进度条与章节刻度、连续音量条、音频播放卡片、字幕模糊自动加载与偏移、画面比例/旋转/翻转/截图、防休眠、窗口置顶、独立轻量 OSD、右键上下文菜单、媒体详情与 EXIF、照片内存缩略图底条、macOS 原生捏合手势与媒体键。

- 提交：`8c15a5c`（基础体验与设置面板，CI `Checks` run `44930580831` 双端通过）、`bce0319` + Clippy 告警修复 `871385b`。
- GitHub Actions `Checks` run `44952797730`（Rust `1.100.0`）：
  - `macos`（`macos-15`）：`scripts/check-project.py`、`cargo test --locked --workspace`（23 项通过，新增音频/字幕分类、多维排序、倍速档位、设置校验与记录测试）、`cargo clippy --locked --workspace --all-targets -- -D warnings`（默认与 `--features iris/devtools`）全部通过。
  - `windows`（`windows-2025`）：`scripts/check-project.py` 与 debug / `--release` 两轮 `cargo clippy -- -D warnings` 全部通过。

### 控制面与矢量叠加面插件系统（2026-11-22，GitHub Actions）

范围：新增无头协议 crate `crates/iris-api`、`crates/iris-core/src/plugin.rs`（`PluginManager`、外部 JSON-lines stdio v1 运行时、权限门控、内置 `iris.guides` 与 `iris.ab-loop`）、命令面板（`⌘P` / `Ctrl+P`）、4 类宿主槽位渲染、设置内插件管理与示例插件 `examples/plugins/watch-stats`。

- 提交：`f732354` + 告警修复 `9037a2c`（移除多余 `mut` 并将 `iris-api` 的 `serde_json` 移至 `[dev-dependencies]`）。
- GitHub Actions `Checks` run `44971302313`（`9037a2c`）：
  - `macos`（`macos-15`，4m14s）：`scripts/check-project.py`（含 `iris-api` 无 GPUI / 无 `iris-mpv` 依赖约束）通过；`cargo test --locked --workspace` **29 项全部通过**（`iris-api` 2 项协议往返与路径穿越/协议版本校验 + `iris-core` 27 项，包含权限拦截、内置构图线/A-B 循环测试，以及拉起真实 Python 3 进程 `examples/plugins/watch-stats/main.py` 的外部 stdio 握手与命令集成测试）；默认与 `devtools` 两轮 `cargo clippy -- -D warnings` 零告警通过。
  - `windows`（`windows-2025`，4m22s）：`scripts/check-project.py` 与 debug / `--release` 两轮 `cargo clippy -- -D warnings` 零告警通过。
- GitHub Actions `Release recipe policy` run `44953868554`（`f732354`）：`cargo deny check licenses` 与发行策略检查通过。
- **未实机人工验证**：上述 2026-11-22 两轮新增交互（触控板双指捏合、macOS 媒体键与 Now Playing、底部缩略图条、右键菜单、命令面板、外部插件 GUI 交互、窗口置顶以及 Windows 实机界面与单实例转发）仅完成 CI 编译、Clippy、权限与 stdio 单元测试，尚未在实体 macOS / Windows 机器上逐项人工点验。

### 工程化、稳定性与性能优化打磨（2026-11-22，macOS 本机实测 + Windows 交叉检查）

范围：不增新功能，全面修复底层 FFI / 原生视频层 / 插件隔离隐患，优化热路径与重绘频率，补齐中文 IME / 剪贴板 / 键盘滚动等 UX 细节，拆分超大文件并收敛工具链/CI/打包脚本。

- **静态检查与格式**：
  - `python3 scripts/check-project.py`（扩展校验 `examples/**/*.py` 语法）通过；`scripts/release/*.py` 策略校验通过。
  - `cargo fmt --all -- --check` 通过（已在 `.github/workflows/check.yml` 与 `rust-toolchain.toml` 纳入校验）。
  - `cargo clippy --locked --workspace --all-targets -- -D warnings` 四套目标全部零告警通过：macOS debug 默认、macOS debug `--features iris/devtools`、macOS `--release`（Thin LTO）、Windows `x86_64-pc-windows-msvc` debug（验证 `platform/windows.rs` 原生 WIC 缩略图解码与 `video/windows.rs` 后台 ICC / `FLIP_DISCARD` / D3D11 设备重置恢复）。
- **单元与集成测试**：`cargo test --locked --workspace` **44 项全部通过**（`iris` 2 项 IME UTF-16 与缩略图 LRU 并发测试 + `iris-api` 2 项 + `iris-core` 40 项，新增 `input.rs` 策略全覆盖、畸形 PNG/JPEG/HEIF/ICC 防护、5000 项自然排序基准、脏标记与完成条目清理、真实 libmpv `track-list` JSON 解析、A-B 循环小时格式与防抖、有界读行器与外部插件崩溃/满载写队列非阻塞集成测试）。
- **macOS 独立隔离实例实测**（`target/release/iris`，带 `devtools` 与 Thin LTO，私有 Unix socket、`IRIS_SETTINGS` 与 `IRIS_PLUGINS`，挂载 `examples/plugins/watch-stats`）：
  - 空状态空闲 2.0s：`renders=3 -> 3`（**0.00 Hz**，彻底消除空转重绘）。
  - 30 秒 1080p60 视频播放（`videotoolbox` 硬解 + `watch-stats` 外部插件每秒更新状态）：3.01s 内 `delta=15`（**4.99 Hz**，含 4 Hz 短视频时间轴上限 + 1 Hz 外部插件状态刷新）。
  - 打开多轨字幕 MKV 并切换 `I` 详情面板、打开照片切换底部缩略图条 `G` / 1:1 `Space` / 适应 `0` / 翻页 `→` 均正常。
  - 搜索栏（`⌘F`）与命令面板（`⌘P`）中输入 `f` / `t` 保持 `fullscreen=false`（`Workspace && !TextInput` 作用域与 `EntityInputHandler` 生效），方向键滚动正常。
  - `quit` 退出码 0，外部 `watch-stats` Python 子进程零残留，`stderr` 无 panic、无 ERROR、无 mpv 废弃选项告警（已将 `video-aspect-override=-1` 修正为 `no`）。
- **照片边界与 ColorSync ICC 回归**（`scripts/photo-harness.py --bin target/release/iris ... probe exif heic icc` + `scripts/icc-report.py`）：
  - EXIF 1/3/6/8、HEIC 方向 6 与 48 MP 分块 HEIC 全部通过。
  - 17 个 PNG/JPEG 色块与 macOS ColorSync 预期值最大误差均在 **1–3 个色阶**内（`green-adobergb.png` 误差 1、`red-p3-jpeg.jpg` 误差 1、`red-srgb.png` 误差 3），色彩管线零回归。
- **未在 Windows 实体机复验**：Windows WIC 缩略图、D3D11 设备重置恢复与后台显示器 ICC 切换已通过 `x86_64-pc-windows-msvc` 交叉 Clippy 零告警验证，尚未在实体 Windows 机器上实测（后续已于 2026-11-23 完成实体机双屏核销，见下节）。

### 中期架构收敛后的 Windows 实体机回归与 Issue #1 核销（2026-11-23，Windows 11 双屏实测）

环境：Windows 11 x64，双显示器（主屏 `\\.\DISPLAY2` 2194×1234 @ 175% 缩放 + 副屏 `\\.\DISPLAY1` 1707×1067），Rust `1.100.0`，MSVC Build Tools 2022，自建 LGPL `libmpv` SDK（`target/lgpl-media-sdk`）。

- **实测与深度走查捕获并修复的 11 项问题**：
  1. **普通 `--release` 构建条件导入（`crates/iris/src/platform/windows.rs`）**：无 `devtools` 特性的 `--release` 构建下，顶层 `Gdi::*` 未随 `snapshot_window` 条件门控触发 `-D unused-imports` 报错，现已收拢至 `snapshot_window` 内部。
  2. **硬解视频水平/垂直镜像滤镜失效（`crates/iris-core/src/player/{mod,backend}.rs`）**：`hwdec=auto-safe`（零拷贝 `d3d11va` 硬件帧）下直接挂载 FFmpeg `hflip` / `vflip` 会报像素格式无法转换并自动禁用滤镜；现改为视频开启镜像期间自动切换至 `auto-copy`（`d3d11va-copy` 硬解回拷），关闭镜像或切集时立即恢复零拷贝 `auto-safe`（含回归单测）。
  3. **看图广色域/竖拍 HEIF 镜像滤镜顺序与色域保护（`crates/iris-core/src/photo/mod.rs`、`player/backend.rs`）**：`Photo::vf_chain_with_transforms` 将用户水平/垂直镜像按正立图像坐标换算并置于 `format=primaries=…:gamma=…[:rotate=…]` 之前，确保 Display P3 / Adobe RGB 色彩元数据与 HEIF 旋转标记不被 `lavfi` 镜像滤镜冲掉（含单测与实机验证）。
  4. **D3D11 设备丢失（TDR / 驱动更新）完整自愈闭环（`crates/iris/src/video/windows.rs`、`crates/iris-mpv/src/render.rs`、`player/backend.rs`、`ui/mod.rs`）**：除检测 DXGI 返回码（含 `REMOVED / RESET / HUNG / DRIVER_INTERNAL_ERROR`）外，新增 `ID3D11Device::GetDeviceRemovedReason()` 检查以捕获 `mpv_render_context_render` 侧先行触发的设备丢失；每次绘制成功后清零连续重试计数；修复表面重建期间 `mpv_render_context_free` 导致视频 `vid` 置 `no`（黑屏仅剩声音）及静帧图片自动卸载的问题——现重建后立即恢复显示器 ICC、重绑视频 `vid` 与 `d3d11va` 硬解，并对静帧照片/无音轨流自动原子重载且保留镜像、旋转与缩放平移状态。
  5. **点击窗口 `X` 按钮或 `Alt+F4`（`WM_CLOSE`）退出漏落盘（`crates/iris/src/ui/mod.rs`）**：GPUI 在窗口销毁时先释放 `IrisWindow` 实体再触发 `on_app_quit`，导致 `WeakEntity` 回调拿不到实体；现补充 `impl Drop for IrisWindow` 幂等调用 `shutdown()`，保证点击 `win-close` 与 `WM_CLOSE` 均完整保存续播进度、音量、倍速与窗口尺寸。
  6. **Windows 自绘标题栏最大化无法还原、双击空实现与单击模态卡死（`crates/iris/src/platform/windows.rs`、`ui/titlebar.rs`）**：绕开 GPUI 0.2.2 Windows 后端 `zoom_window()` 写死 `SW_MAXIMIZE` 及 `titlebar_double_click()` 空实现，基于 `IsZoomed(hwnd)` 原生切换 `SW_MAXIMIZE` / `SW_RESTORE`；标题栏拖拽接入 5px 位移阈值与 `GetAsyncKeyState(VK_LBUTTON)` 按下校验后调用 `WM_SYSCOMMAND(SC_DRAGMOVE)`，既支持最大化窗口拖出还原，又杜绝单击/双击误入 Win32 键盘移动模态循环。
  7. **Winsock 小请求体分包触发 TCP `RST`（`crates/iris-core/src/vfs/http_client.rs`）**：`TCP_NODELAY` 下请求头与小请求体分两次 `write_all` 发送，服务端提早关闭连接时易触发 `WSAECONNRESET`；现对 `<= 16 KiB` 请求体（如 WebDAV `PROPFIND` XML）与请求头合并单次发送。
  8. **Windows 本地路径冗余 `\\?\` 前缀统一（`crates/iris-core/src/{library,media_uri}.rs`）**：对常规长度本地磁盘路径自动剥离 `canonicalize()` 产生的 `\\?\` 逐字前缀，确保 `MediaUri::Local` 与 `file://` URI 往返判等、侧栏高亮、收藏续播及资源管理器定位一致。
  9. **快捷键作用域徽标同步（`crates/iris/src/ui/settings/shortcuts.rs`）**：设置 → 快捷键中的作用域标签改为由 `gpui_contexts` 推导（`R / Shift+R / H / Shift+H` 准确显示「视频/看图」）。
  10. **外部 Python 插件 Windows UTF-8 管道编码兜底（`crates/iris-core/src/plugin/process.rs`）**：外部 `.py` 插件子进程注入 `PYTHONUTF8=1` 与 `PYTHONIOENCODING=utf-8`，防止默认 GBK 代码页损坏非 ASCII JSON。
  11. **无 Lua 构建单测与照片脚本兼容（`crates/iris-mpv/src/lib.rs`、`scripts/photo-harness.py`）**：自建无 Lua `libmpv` 下兼容 `osc` 编译期不存在（错误码 `-5`）；`photo-harness.py` 跳过原始 `.icc` 配置文件。
- **静态门禁与全量测试**：
  - `python scripts/check-project.py`、`cargo fmt --all -- --check`、`cargo deny --locked check licenses` 全部通过。
  - Windows 原生三套 `cargo clippy --locked --workspace --all-targets -- -D warnings`（默认、`--features iris/devtools`、`--release` 含 HLSL 着色器编译）全部零告警通过。
  - `cargo test --locked --workspace` **72 项全部通过**（新增 Windows 原生 WIC 缩略图 EXIF 1/3/6/8 旋转宽高与直通 BGRA 像素通道单测、硬解镜像 `auto-copy` 切换回归单测及广色域/竖拍 HEIF 镜像滤镜单测）。
- **Issue #1、窗口控制、D3D11 重置自愈与新架构 Windows 实体机逐项点验（独立隔离实例，零污染用户 `%APPDATA%\Iris`）**：
  - **空转与播放渲染门控**：空窗口静置 2.0s `renders=2 -> 2`（**0.00 Hz**）；`01-smoke.mp4` 启用 `current-vo=libmpv`、`hwdec-current=d3d11va` 正常推进播放并可由 `mpv` 导出精确解码帧。
  - **D3D11 设备丢失连续三次故障注入自愈（视频 + 广色域照片）**：在 `01-smoke.mp4` 硬解播放中连续 3 次注入 `DXGI_ERROR_DEVICE_REMOVED`（`sim_device_reset`），渲染工作线程每次均以 `attempt 1` 完成旧表面销毁、新 `ID3D11Device` / DXGI 交换链 / DirectComposition 视觉树重建、显示器 ICC 重绑及 `vid=1` / `hwdec=d3d11va` 恢复，时间轴持续前进并成功导出 198 KB 真实解码帧；在水平镜像后的 Display P3 PNG 上注入设备重置，同样自动重载并恢复 `current-vo=libmpv` 与 `vf=hflip,format=primaries=display-p3:gamma=srgb`。
  - **Windows 窗口按钮、标题栏双击与退出落盘**：点击右上角 `win-max` 按钮在正常窗口与最大化（`IsZoomed == true`）间双向切换，双击 `#drag` 标题栏同样双向切换最大化/还原且不卡焦点；分别通过点击右上角 `win-close`（`remove_window`）与投递原生 `WM_CLOSE`（`Alt+F4`）关闭窗口，进程均以退出码 `0` 结束，准确落盘 `volume = 42`、`speed = 1.5`、`window_width = 1080`、`window_height = 680` 与 `records.tsv` 续播进度（`7.5s`）。
  - **设置「显示停靠侧栏」单真源与混合同步**：在 **设置 → 外观与常规** 点击切换开关，主窗口侧栏立即收起；退出后 `settings.conf` 写入 `directory_open = false`，冷启动重开保持 `dir=false`；混合 `Tab`、侧栏宽度调节、`Ctrl+F` 搜索、命令面板（`Ctrl+P` 切换至「数据源」视图）状态始终一致。
  - **变换、时间格式、全屏与双屏 ICC**：`R / Shift+R`（`video-rotate` `0° <-> 90°`）、视频 `H / Shift+H`（`d3d11va <-> d3d11va-copy` 无滤镜报错）、广色域 P3 PNG 与 `heic-o6.heic` 镜像滤镜（保留尾部 `format=primaries=display-p3:gamma=srgb` 与 `rotate=90`）、跳转 OSD（`+5s · 00:06`）与超过 1 分钟 WAV 纯音频卡片正常；全屏工具栏显示时 `sub-margin-y-offset > 0`，静置 2.3s 自动隐藏顶底栏且字幕边距归零，`Esc` 退出正常；将主窗口在 `\\.\DISPLAY2` 与 `\\.\DISPLAY1` 之间跨屏移动，后台线程均按 500ms 轮询触发 `display ICC` 更新且播放无中断。
  - **WIC 缩略图、中文/Emoji 直输与防火墙、右键菜单、置顶与单实例转发**：`photo-harness.py`（`probe / exif / heic / icc / huge`）全量通过，按 `G` 开启照片缩略图底条经 WIC 成功解码缓存；`Ctrl+F` 搜索框直接接收原生 `WM_CHAR` UTF-16 中文与代理对 Emoji（`测试🎬`）、两段式 `Escape`（先清空文本再关搜索框）、剪贴板中文+Emoji 粘贴及 `!TextInput` 快捷键防火墙均正常；右键弹出上下文菜单、`T` 置顶（Win32 `WS_EX_TOPMOST` 实测生效）正常；Windows 单实例转发含空格与中文路径（`中文目录 单实例测试\测试照片 10.jpg`）在 `0.098s` 内以退出码 `0` 准确投递至主实例打开。
  - **`1B+` 稀疏预设、`iris.webdav` + Windows 凭据管理器与外部插件**：`seek_step = 12` 个人基线下切换 `精听与学习 (3.0) -> 小窗置顶 (自动回退 12.0 + 置顶) -> 默认工作区`，磁盘基线零污染；`iris.webdav` 实连 Windows Credential Manager（`CredWriteW` / `CredReadW` / 测试后 `CredDeleteW` 清理）完成本地 WebDAV `PROPFIND`、带认证视频流与同名 `.srt` 字幕自动挂载、远程 Display P3 PNG `bytes=0-262143` 头探测与色彩滤镜注入；同时挂载 `watch-stats`、`cloud-media-demo`、`cinema-ui` 三个外部 Python 插件，`EnumWindows` 实测 **0 个控制台弹窗**（`CREATE_NO_WINDOW`），`cinema-ui` 无标题栏 `hide_titlebar` 顶缘悬浮唤醒零画面抖动、「恢复默认外观」一键逃生生效，退出后子进程 **0 残留**。
- **仍待后续环境验证的边界**：本轮中期重构后的 macOS 实体机人工点验（含触控板双指捏合与 macOS 媒体键）待在 Mac 设备上补齐。

### v0.0.8–v0.0.11 Linux 持续开发波次与待验收边界（2026-12-04）

范围：无头核心、插件宿主、应用编排与 UI 代码已完成 `v0.0.8`（Fail-Closed 设置保护、快捷键与命令面板大升级）、`v0.0.9`（声明式槽位布局、Theme v2 + 安全 SVG 图标包、受控插件协议增量、鼠标/手势映射）、`v0.0.10`（专业字幕/音频/视频 EQ 与 HDR 信息、`.m3u/.m3u8` + `queue.json` + `TimeMarker`、全量中英双语、幻灯片/时间快跳/键盘导航、`iris-plugin.py` CLI + SDK 构建器 + 诊断抽屉）与 `v0.0.11`（`PhotoViewportTransform` + 150 MiB 三槽 `PhotoPrefetchPlan`、便携配置备份与还原 `ProfileBundle`、历史逐条清理与安全清理失效本地记录、命令面板章节/标记快跳、只读社区插件目录 `registry.json` + 权限审计总览、发布文档整合）。

- **已在 Linux 开发环境实测通过**：
  - `python3 -B scripts/check-project.py`：依赖分层、模块零环、线程清单登记、SVG 图标、插件清单与工具链同步全绿；
  - `cargo fmt --all -- --check`：全仓格式一致；
  - `cargo clippy --locked -p iris-base -p iris-api -p iris-plugin-sdk -p iris-updater -p iris-core -p iris-plugin-host -p iris-app --all-targets -- -D warnings`：零告警通过；
  - 可在本机无 `libmpv` 链接运行的纯 Rust 单元测试（`iris-base`、`iris-api`、`iris-plugin-sdk`、`iris-updater` 及 `geometry.rs` 等独立测试）、`scripts/test_iris_plugin_cli.py`、`scripts/build-example-plugins.py`、`examples/registry.json` Schema 校验与 `crates/iris/src/ui/settings/` 零残留 CJK / 双语 `.pick()` 对齐审计全部通过。
- **未在本机验证（待 GitHub Actions macOS / Windows CI 实测）**：
  - `crates/iris` GPUI 0.2.2 编译与 `cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings`；
  - 链接 `libmpv` 后的完整 `cargo test --locked --workspace`（含 `iris-core::backup`、`iris-core::store`、`iris-plugin-host::github::registry`、`iris-app::workbench::backup`、`iris-app::plugins::directory`、`iris-app::i18n` 与 `tests/presets.rs`）；
  - `python3 -B scripts/test-plugin-v2-examples.py --release` 与 `python3 -B scripts/build-official-plugins.py --check --output Resources/Plugins`。
- **未实机验证（待 macOS Apple Silicon/Intel 与 Windows 11 实体机验收）**：
  - 完整逐项点验清单及 Track 2A（原生色彩管理照片管线）/ Track 2B（HDR / EDR）硬件门控说明见 [docs/PLUGIN_REGISTRY.md §4](PLUGIN_REGISTRY.md#4-v008v0011-双平台-ci-与实机验收操作手册)。

### v0.0.29 Windows x64 实窗验证记录（2026-12-11，main 5a7951d）

环境：Windows 11 x64（主屏 175% DPI 缩放，逻辑工作区 `2194.3×1234.3`），`cargo build --locked -p iris --features devtools`（`iris.exe --version` 输出 `Iris 0.0.29`），独立隔离 `IRIS_SETTINGS` / `IRIS_LOG_DIR` / `IRIS_PLUGINS_V2` 与 Windows 命名管道 `IRIS_CONTROL`。**本轮未在本地执行 macOS 实体机验证，macOS 构建与无头测试验收均以 GitHub Actions `macos-15` CI 为准。**

- **#141 · Layer 2 UI 与插件外观回归**：
  - 无头脚本单测 `python -B -m unittest -v scripts/test_plugin_ui_harness.py`：**29 项运行（27 通过，2 跳过 Unix domain socket mock IPC）**。
  - 实窗 `scripts/plugin-ui-harness.py --bin iris.exe`：
    - `empty_state` 通过（`directory_open=false`、`dock_visible=false`、`bounds.dock=null`、`sidebar_tabs=["playlist","browse"]`、`installed_plugins=["iris.guides","iris.webdav"]`）；
    - `plugin_loading` 5 套示例主题（`cinema-ui`、`daylight-studio`、`nordic-glass`、`pot-studio`、`slate-minimal`）全部加载通过（`watch-stats` 未预构建 `.irisplugin`，按预期跳过）；
    - `minimal_shell`（`example.slate-minimal`）全项通过；
    - `matrix_sweep` 全部 **165 组**（3 窗口尺寸 × 11 主题 × 5 风格）色彩、对比度、红相、亮度单调性、控件防重叠与壳层契约 **0 错误**（81 组直接通过；其余 84 组及 `playback_activation` / `reset_appearance` / `plugins_and_idle` 唯一告警均为 175% DPI 下 `bounds.dock` 底缘 `y=865.71 + h=34.86 = 900.57` 超出 `900.0` 共 `0.57pt`，恰为 1 物理像素 `1/1.75pt` 舍入超过脚本 `0.5pt` 容差）；
    - `reset_appearance` 确认 `Ctrl+Alt+Shift+R` 触发（`handled_shortcut=true`），因当前桌面会话 GDI `snap` 返回 Win32 `0x80070005`（拒绝访问），未执行像素差对比；
    - `plugins_and_idle` 隐藏侧栏静置 `2.0s` 实测 `renders: 506 -> 506`（**增量 `0`**，零空转）。
- **#173 · 打包与应用图标验证**：
  - `python -B scripts/test_package.py`：**93 项运行（91 通过，2 跳过）**，覆盖 `Resources/AppIcon.icns`、`crates/iris/app.ico`、macOS `CFBundleIconFile`、增量升级与 Windows 安装器图标刷新。
  - Win32 资源探测（`LoadLibraryExW` + `FindResourceW(h, 1, RT_GROUP_ICON=14)`）：确认 `iris.exe` 已嵌入资源 ID `1`（`RT_GROUP_ICON` `104` 字节）。
- **#155 · Windows Fit-to-Video 实窗验证**（`fit_window_to_video = on` + `Minimal`）：
  - `16:9`（`1280×720`）：窗口与 `video_rect` 稳定于 `1349.1×758.9`（纵横比误差 **`0.064pt <= 1pt`**）；
  - `4:3`（`960×720`）：稳定于 `1168.0×876.0`（纵横比误差 **`0.000pt`**）；
  - `9:16`（`720×1280`）：稳定于 `500.0×889.1`（纵横比误差 **`0.143pt`**）；超竖屏 `1:3`（`400×1200`）干净钳制在最小宽度 **`480.0×1186.3`**；
  - `f` 全屏往返：`1349.1×758.9 -> 2194.3×1234.3 (fullscreen=true) -> 1349.1×758.9 (fullscreen=false)`，还原误差 **`[0.0, 0.0]`**；
  - `Enter` 窗口尺寸循环：`1349.1×758.9 -> 2194.3×1234.3 (fullscreen=true) -> 1280.0×720.0 (fullscreen=false)` 正常切换。
- **#176 · Windows 侧栏切换视频表面同步**（`fit_window_to_video = on`，`16:9` 视频）：
  - 左/右侧栏（`Side::Left` / `Side::Right`）分别验证：`Tab` 展开后 `effective_sidebar_width=384.0`，`video_rect` 准确对齐 `[384.0, 0.0, 965.14, 758.86]`（左）与 `[0.0, 0.0, 965.14, 758.86]`（右）；收起及 **30ms 快速双按 `Tab`**、连续 3 轮反复切换后 `video_rect` 均严格恢复 `[0.0, 0.0, 1349.14, 758.86]`，无错位漂移。
- **#177 · Windows Minimal 无标题栏与侧栏控制**：
  - `set_chrome_style minimal` 实测 `shell.minimal=true`、`shell.titlebar_hidden=true`、`shell.titlebar_mode="hidden"`；
  - 验证右侧自适应（`272.0px`，`video_rect=[0.0, 0.0, 828.0, 700.0]`）、右侧窄宽（配置 `200px` 钳制至 `MIN_DIRECTORY_WIDTH=216.0px`，`video_rect=[0.0, 0.0, 884.0, 700.0]`）及左侧窄宽（`216.0px`，`video_rect=[216.0, 0.0, 884.0, 700.0]`）展开/收起均对齐且退出码 `0`。
- **#206 · Windows 824px 响应式侧栏阈值**：
  - 自动宽度：`1000×700`（`>= 824`）停靠展开 `effective_sidebar_width=272.0`、`popup=false`、`video_rect=[272.0, 30.29, 728.0, 669.71]`；缩至 `760×600`（`< 824`）切换为浮层抽屉，`Tab` 打开抽屉（`popup=true`）时视口保持全宽 `video_rect=[0.0, 30.29, 760.0, 569.71]` 不受挤压；拉回 `1000×700` 自动恢复停靠且收起浮层（`dir=true`、`popup=false`、`video_rect.w=728.0`）。
  - 手动宽度 `300px`：`1000×700` 停靠 `video_rect.w=700.0`，`760×600` 浮层抽屉 `dir_w=300.0`（`min(300, 760-64)=300`）且视口维持 `760.0`，拉回 `1000×700` 恢复停靠 `700.0`。
- **#207 · 双页侧栏（播放列表 / 浏览 / 首页）**：
  - 打开含 3 个合成视频的目录，`ui_json.sidebar_tabs` 为 `["playlist", "browse"]`；依次执行 `sidebar playlist`（`sb_mode=Playlist`）、`sidebar browse`（`sb_mode=Browse`、`rows=4`）与 `sidebar home`（`sb_mode=Browse`）切换正常，退出码 `0`。
- **#114 · Windows 核心回归与退出清理**：
  - 本地 `1280×720` 视频与同名外挂 `.srt` 字幕自动加载通过（`track-list` 检出外挂字幕轨）；暂停后 `Right` / `Left` 跳转 `1.0s -> 6.0s -> 1.0s` 精确；合成 `1200×800` PNG 照片打开后 `=` 放大至 `video-zoom=0.25`、`0` 复位 `0.0`；
  - 损坏 `settings.conf`（103 字节，缺 `=` 分隔符）Fail-Closed 测试：启动后切换样式、侧栏与窗口尺寸并退出（退出码 `0`），磁盘文件保持 **103 字节逐字节完全一致**；
  - 全部实窗会话退出码均为 `0`，结束后 `Win32_Process` 检查 `iris.exe` 残留进程数为 **`0`**。





