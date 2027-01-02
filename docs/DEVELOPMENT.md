# Iris 桌面开发手册

先按[产品范围](PRODUCT.md)和[功能清单](FEATURES.md)定位用户能完成的操作，再按[架构](ARCHITECTURE.md)确认状态所有者、依赖和平台边界。本文先列出当前检出可执行的命令，再说明 M0 起要实现的目标流程。进度以[任务书](TASKS.md)和[验收要求](ACCEPTANCE.md)为准。

维护文档、任务表和工作流时先读[文档治理](GOVERNANCE.md)与[仓库自动化](AUTOMATION.md)。新文件加入 Git 索引后，可单独执行轻量校验。 任务查询、交接和证据核对见[本地 Harness 与 Skills](HARNESS.md)，工具选型及自动修复边界见[检查与格式化](ENGINEERING.md)。

```sh
python3 -B scripts/check-project.py --python-unit-suite scripts/test_docs.py
python3 -B scripts/check-project.py --python-unit-suite scripts/test_iris_tasks.py
python3 -B scripts/check-project.py --python-unit-suite scripts/test_iris_governance.py
python3 -B scripts/check-project.py --python-unit-suite scripts/test_iris_evidence.py
python3 -B scripts/check-project.py --python-unit-suite scripts/test_user_docs.py
python3 -B scripts/dev.py evidence audit
python3 -B scripts/dev.py task M3-2c
```

## 旧端封存

`python3 -B scripts/legacy_snapshot.py --artifacts out/legacy-0.0.67` 只读[冻结清单](../scripts/fixtures/iris-legacy-release.json)、本地 Git 对象与指定副本。先取得对应的公开更新清单和签名、发行原件与六个插件各自的原包和校验清单。应用安装、完整更新和增量归档均按原文件名置于 `player/` 子目录，按输出核对缺项。动作和设置归属见[旧端行为对照](FEATURES.md)。副本保存在忽略目录，另留授权的离线备份。命令不访问网络、不安装或执行包。缺少原件、标签与平台时按输出区分无法核对的项目。发行页的文件摘要不能替代已安装程序。两端实装和原件上的真实操作仍按 M0-1a/c 跟进。

[M0-1a](ACCEPTANCE.md#m0-1a) 从固定源码开始。在仓库根只读核对，缺少引用时如实登记，不用相近版本替代。

```sh
git rev-parse --verify 'a0453e7320117f7a67bff1612b89a83cf6a1cd97^{commit}'
git show a0453e7320117f7a67bff1612b89a83cf6a1cd97:rust-toolchain.toml
git rev-parse HEAD
git worktree list
git status --short --branch
git rev-parse --verify 'refs/tags/v0.0.67^{commit}'
```

| 身份 | 分别存什么 |
| --- | --- |
| 旧端源码 | [冻结提交](https://github.com/Alpenl/iris/tree/a0453e7320117f7a67bff1612b89a83cf6a1cd97)的 0.0.67、锁、工具链、媒体配方、官方包和补丁摘要。独立检出，保留复建方法 |
| 实际发行 | 标签解析到的提交、正式下载来源、归档、安装形式、版本、签名核验与文件摘要。缺实物先备样，保留待验 |
| 主线增量 | 本地与远端跟踪引用只说明本机状态。另记实际核实时间、来源、热修复差异和每个新增发行的补验项 |
| 重写交付 | 基准、候选、整合、登记修订以及每次受测文件和环境。参见[签收与重开](HARNESS.md#签收与重开) |

M0-1b 的操作清单与 M0-1d 的资料样本可并行准备，正式签收时须与 M0-1a 的源码、发行实物和测试环境记录逐项对应。旧版维护者在独立的 Windows、macOS 系统用户或干净虚拟机保管可离线重放的授权样本。固定合成素材、摘要、脚本、预期和环境。离线启动两次并验证第二实例、普通及便携安装、日志、凭据域、进程锁、系统注册与卸载。记录真实落点并脱敏，保留恢复方法，不能只记临时目录名。

基线中 `IRIS_SETTINGS` 优先于 `IRIS_DATA_DIR`，覆盖会改变便携路径。Windows 设置覆盖变量还会改变单实例路径。`IRIS_TEST_VAULT` 仅适用于开发工具构建。正式安装用隔离系统和默认环境，测试替身另记。不同 Git 工作树不会自动隔离系统账号、资料和凭据。

[M0-1d](ACCEPTANCE.md#m0-1d) 可先用[合成样本](../tests/probes/legacy_profile/run.py)离线准备。仓库根运行，使用 Python 3.11 以上版本、已有的私有短路径 `out/` 和两个尚不存在的子目录，路径中不要使用链接。脚本不启动播放器。

```sh
python3 -B tests/probes/legacy_profile/run.py create out/l
python3 -B tests/probes/legacy_profile/run.py verify out/l
python3 -B tests/probes/legacy_profile/run.py restore out/l out/r
```

`inventory.json` 列出数量、关系、逐文件摘要和预期。`base/p` 为模拟资料，`backup.json` 仅含键位，`portable_data` 是独立便携样本，`works` 存放外部播放列表和图片。`cases` 每份只有一处差异。可改动其中一份复查 `verify` 拒绝。`restore` 仅从核对过的 `base` 恢复到新目录，保留受损副本。中断后另选新目标。此演练只验证夹具，真实导入与恢复另用[资料维护探针](../scripts/probe_profile_maintenance.py)。

旧端实测时按 M0-1a 分别在两端正常与便携模式用固定本地素材写入收藏、队列、进度、笔记、标记、目录规则与多键绑定，另存配置备份和外部作品。退出并确认锁已释放后，脱敏保管各类原件、内容摘要与关联关系。在独立副本重做每个异常，逐项核对预期和还原结果。合成样本无法证明正式旧版的写出、便携继承或恢复行为。

[副本核验](../tests/probes/legacy_profile/inspect_copy.py)只读维护者已准备好的独立副本。冻结版没有资料导出命令。先按 M0-1a 核对发行原件和实际安装，在隔离系统内通过旧版界面完成下面这组本地视频操作。

1. 普通与便携各用同一批本地视频。保留同一条视频的收藏、最近打开、未播完的进度和队列项。标题用不超过 256 字节的单行文字。两边都写一篇通用笔记，为内置操作设置主键和附加键，分别把快进步长设成两个不同的值。选择两个不同目录下的同名视频入队。给两者设置不同的非零评分和色标，淘汰其中一个。在同一视频同一时刻添加两个不同标记。分别设置两组不同且非零的片头和片尾秒数。
2. 普通模式仅勾选键位导出配置备份，在与素材分开的目录导出播放列表，使列表使用绝对路径。退出后确认锁已释放，保留完整原件。另取两份资料副本，分别放到私有短路径下的 `normal/` 和 `portable_data/`，把两个导出副本放在同级，命名为 `backup.json` 和 `list.m3u8`。不要混入合成样本或指向用户目录。每个平台单独准备一组。
3. 在仓库根运行以下命令，平台名按素材来源选 `windows` 或 `macos`。还原到另一目录后，加 `--against` 逐字节对比原先留存的副本。

```sh
python3 -B tests/probes/legacy_profile/inspect_copy.py windows out/saved
python3 -B tests/probes/legacy_profile/inspect_copy.py windows out/restored --against out/saved
```

每个资料目录只核对 `settings.conf`、`keymap.json`、`records.tsv`、`recent.tsv`、`queue.json`、`annotations.json`、`folder-skips.json`、`notes/notes.md` 及未完成事务标记。另核对两个导出文件与普通资料的内容关系。只输出固定标签、数量、关联结果和所选文件摘要，不打开媒体，不遍历其他文件。报告保留 `reference_capture=unverified`。来源、发行签名、便携继承、笔记附件和其余原件的完整还原仍需单独核实。

## 当前检出的快速开始

在仓库根目录运行。基线 [a0453e73](https://github.com/Alpenl/iris/tree/a0453e73) 需要 Python 3.11 及以上版本和 [Rust 固定工具链](../rust-toolchain.toml)。Windows 可把 `python3` 换为 `python`。先确认环境和本次变更影响的范围，这组命令不编译播放器。

```sh
python3 -B scripts/dev.py doctor
python3 -B scripts/dev.py check --dry-run
python3 -B scripts/iris-plugin.py --help
```

首次联网准备时，可用 `python3 -B scripts/check-project.py --prepare` 准备锁定的依赖检查与 SDK 校验器所需 Cargo 缓存。普通检查缺缓存应报告缺项，不隐式重试联网。此步骤只准备检查本身的依赖。首次离线全仓构建前，另在联网准备时运行 `cargo fetch --locked --target <本机目标三元组>`，备齐工具链、媒体 SDK 和平台开发库。

M0-3a 起使用开发身份 `iris-next-dev`。每个进程单独持有临时会话目录和锁，结束释放。普通资料保存在会话目录外。遇到旧版 `IRIS_SETTINGS` 或 `IRIS_DATA_DIR` 会在创建目录前拒绝启动。它不接入旧通信、凭据、日志、安装注册或更新渠道。用专用测试会话清除这些覆盖后运行。

桌面程序需要平台图形开发库与 libmpv。macOS arm64 示例使用全新目录核对仓库锁定的 SDK，Intel 对应 `macos-x86_64`。首次获取需要联网。锁不再匹配配方时停止，不要复用其他批次的旧文件。测试库会记录绝对加载路径，使用期间保留该目录。

```sh
mkdir -p out
sdk_dir="$(mktemp -d "$PWD/out/next-sdk.XXXXXXXX")"
python3 -B scripts/release/fetch-media-sdk.py fetch --target macos-arm64 --output "$sdk_dir/sdk.tar.gz" &&
  tar -C "$sdk_dir" -xzf "$sdk_dir/sdk.tar.gz" media-sdk/prefix/lib media-sdk/compliance/build-manifest.json &&
  python3 -B scripts/release/verify-media.py --sdk "$sdk_dir/media-sdk" --ao null --stage-test-dir "$sdk_dir/lib" &&
  export MPV_LIB_DIR="$sdk_dir/lib"
```

Linux 开发环境按 [Checks](../.github/workflows/check.yml) 的 `linux-native` 步骤准备 libmpv 开发包、字体、Wayland 与 X11 依赖。`doctor` 检查 `pkg-config` 的 mpv 库目录，设置 `MPV_LIB_DIR` 后改查指定位置的 `libmpv.so`。维护命令会把自备库目录加入本次进程的 `LD_LIBRARY_PATH`。直接启动时也需设置运行库搜索路径。用 `ldd` 核对实际加载位置及未解析的库。系统开发库只供验证，Linux 发行配方和支持下限均待验。

环境就绪后构建和验证。实播命令最后一项替换为测试视频的本地文件路径。

```sh
cargo build --locked -p iris
cargo run --locked -p iris -- --check-startup
cargo test --locked -p iris-core -p iris-app
python3 -B scripts/dev.py test playback --workspace
cargo run --locked -p iris -- /path/to/clip.mp4
```

无参数打开空窗。侧栏“更多”里的“打开文件”和 ⌘/Ctrl+O 可以多选本地文件，⌘/Ctrl+Shift+O 选择目录。命令行、拖放与系统打开事件共用本地分派规则。命令行可以混合传入路径和本机 `file://` 地址，`--` 后按字面路径处理。目录只列出直接子项，一批最多检查 256 个目录项，部分结果有提示。目录内文件等选中后再读取。首个显式可播放项开始播放，其他条目保留。同批输入中若有唯一匹配的同目录同名字幕，可为当前媒体加载旁挂文本。目录列举不完整时跳过自动配对，不额外扫描父目录。文档和插件包保留在列表中，不自动执行或安装。

用 PageUp 和 PageDown 在队列中切换。音视频按 L 切换单项循环，Shift+L 切换播完暂停、顺序、列表循环、单项循环和随机播放。图片可用左右键切换，画面聚焦时空格前进，滚轮缩放、拖动平移，0 适窗，Alt+I 切换实际大小。静图的色彩转换和 相机 RAW 预览限制见[媒体与列表](#媒体与列表)。

音视频用空格播放或暂停，左右键跳转 5 秒，按住 Shift 改为 30 秒。视频用逗号和句号逐帧后退和前进。上下键调节音量，Tab 切换焦点。可点击进度条和音量条，聚焦音量条后左右键改音量。有多条音轨时按 `A` 循环选择，底栏显示当前序号和总数。`[`、`]` 默认每次调整 0.10 倍，可在倍速菜单更改步长，退格恢复原速。点击已播放时间或按 ⌘/Ctrl+G 打开跳转框，输入 `01:30`、`90`、`45%` 或 `-15` 等时间。Enter 提交，Esc 取消，焦点返回原控件。用 ⌘/Ctrl+N 新建独立窗口，⌘/Ctrl+W 关闭当前窗口，⌘/Ctrl+Q 退出应用。章节、A-B 循环、音轨与音频输出、静音、画面缩放与旋转、鼠标手势与本地文字反馈见[桌面操作](UI-CONTROLS.md#当前候选的桌面操作)。当前命令面板可以进入设置、快捷键方案、帮助和插件中心。普通开发包默认不安装或执行外部插件，不自动连接旧资料、网络来源或更新渠道。实窗自动复验见[测试方法](TESTING.md#m0-本地复验)。

macOS 优先使用原生画面层。初始化不成功会使用软件输出。播放中断开画面层时会提示手动重开，软件重开保留窗口音量。Windows 和 Linux 目前使用软件输出。文件时长与末帧位置不同的素材结束时，进度条走满，保留实际末帧时间。

`--check-startup` 可带多个本地输入，验证分派、会话建立和退出，不计首帧。`--safe-mode` 仅接收本次显式输入，不接管系统打开事件。普通程序可用 `--private-window` 新开实验性隐私窗口，不能同时指定用户资料、便携模式或安全模式。未选资料时，普通窗口共享 Next 的持久资料，退出保留笔记、标记、目录规则和媒体库。只有新建根目录才初始化，现有资料不完整时停止，不回落到临时库。安全模式、隐私窗口和启动检查不接管普通写入队列。跨进程恢复、存量资料迁移与系统隐私实测仍需单独验收。单独的领域与应用测试无需图形和媒体库。全工作区需要本机 libmpv，Windows MSVC 还需导入库与 DLL。用 `MPV_LIB_DIR` 指向验证过的运行库。开发库只用于开发验证，正式分发见[受信构建](RELEASE.md)。提交前运行 `python3 -B scripts/dev.py check`。

### 默认资料、显式资料与便携模式

普通版的默认父目录在 macOS 为 `~/Library/Application Support/Iris Next Dev`，Windows 为 `%APPDATA%\Iris Next Dev`，Linux 为 `$XDG_CONFIG_HOME/io.github.alpenl.iris-next.dev`，未设置时使用 `~/.config/io.github.alpenl.iris-next.dev`。开发工具构建另用父目录下的 `devtools`。各自将资料存在 `iris-next` 子目录。可从资料维护页复制父目录，用于下面的维护命令。

首次试用请创建隔离的父目录，用已有的绝对路径，避开符号链接、重解析点和开发探针目录。以下命令依次初始化、检查并用同一份资料打开媒体。

```sh
parent="$(mktemp -d)"
parent="$(cd "$parent" && pwd -P)"
iris --profile-dir "$parent" --init-profile
iris --profile-dir "$parent" --verify-profile
iris --profile-dir "$parent" -- "$movie"
```

普通资料保存在父目录的 `iris-next` 下。便携模式将整组 `--profile-dir "$parent"` 换为 `--portable`，未装配时资料在可执行文件旁的 `iris-next-portable`。绑定身份的 Dev 包用程序目录外同级的 `iris-next-dev-data/iris-next-portable`。用 `--portable --init-profile` 初始化。Windows 安装演练使用隔离的 `LOCALAPPDATA/Programs`。Linux 先解包成 AppDir，挂载的 AppImage 无法核实外部程序路径时拒绝便携写入。详见[离线复建](../scripts/release/REBUILD.md)。两种选择互斥。初始化不接管已有资料。打不开或格式错误时保留原件并报告失败。退出仅清理本次临时目录，保留选定资料。开发探针的 `--dev-profile` 和 `--probe-profile` 由 `devtools` 单独提供。

普通版指定同一份已打开的资料后，可用 `iris --profile-dir "$parent" -- "$movie"` 或 `iris --portable -- "$movie"` 再开本地媒体。第二个进程确认持锁实例与自己属于同一用户、同一应用和同一资料，才尝试交付至多 32 个本地文件。收到确认表示原进程的新窗已接收请求，首帧仍须另查。没有收到确认时先检查已有窗口，避免重复打开。不能核实身份、没有文件或在维护资料时仍报告占用。默认资料也按相同条件转发。隐私窗口、安全模式和开发版不参与转发。

普通资料连续两次未能完成首窗启动时，下次启动提供安全模式、普通重试和退出。无效恢复记录只提供安全模式和退出。安全模式与退出保留失败记录。正常首窗绘制后由原资料写线程清除计数，保存失败会提示再次检查。Windows 和 macOS 在启动时读取 Shift，Linux 可显式使用 `--safe-mode`。

安全窗口可以原生播放。打开命令面板，选择“检查并修复启动问题”，仅此时会尝试独占原有资料。恢复提示和 Shift 保留原先选择，单独使用 `--safe-mode` 时检查默认资料。核对每项后选择“确认修复”。损坏的偏好、播放设备与手势记录、窗口布局或启动记录会原样移入资料内新建的 `recovery-` 目录。可以停用已核对的插件版本、解除停用或保留数据卸载。修复期间不开启插件，不写入作品或数据库。解除停用不恢复授权，撤销记录继续生效。退出后正常启动，连续失败时选择普通重试。

### 维护已选资料

在设置的“帮助与入门 → 资料导入与恢复”中可查看和复制操作说明。也可在命令面板搜索“备份偏好”或“资料位置”。普通资料的主窗口能查看当前目录，按需复制传给 `--profile-dir` 的父目录。其他应用可能读取剪贴板。选择“备份已保存的偏好”后先核对范围和大小，再选独立的本地空目录。在系统选择器中确认即创建偏好副本，可在确认前取消。副本不含资料库、作品和未保存的更改。

普通资料的主窗口还可从命令面板打开“如何导入旧资料”，分项选择偏好、收藏、进度、最近打开、队列、笔记和引用帧、标记或目录规则。先退出旧版。选择旧资料目录，笔记则直接选择其中的原名 Markdown 文件。核对预览再确认，按 `Esc` 取消。导入的队列和最近打开可在图库的“保存的列表”查看。已改动的列表或笔记可在窗口核对差异和写入范围后另存副本。账号、凭据和授权不迁入。

在命令面板选择“备份资料库和作品”可向独立空目录备份已保存的数据库和原件。核对来源、目标和内容后才能确认。也可从同一资料的备份补回当前记录仍匹配的缺失原件。恢复数据库或设置须先退出，再用下列命令。已有文件不会被替换。

需要分别保存设置、快捷键、个人工作区预设或书签时，在普通窗口打开“设置 → 常规 → 备份与还原”。勾选项目后点“导出备份”，选择新文件名。还原时勾选需要的项目，点“从文件还原”，选择导出的 JSON 文件。核对将替换的内容和新增收藏数，可取消。个人预设只保存到当前窗口，需另行应用。截图目录保留本机设置，凭据和插件密钥不在备份中。文件、资料或选中项改变时须重新预览。各项分开写入，中断后请重新核对并重试，已经完成的项目不会自动撤回。

若从终端操作，只在普通程序使用 `iris --profile-dir "$parent"`，再追加下表中的一条操作。传入已经存在且独立的本地绝对目录。关闭使用该资料的窗口后操作。目标须为已初始化的普通资料，不适用于便携资料、临时资料、隐私窗口或开发夹具。旧版来源 `$legacy` 可指向普通或便携资料的根目录。先退出旧版，保留原有的 `.iris-instance.lock` 和 `.iris-profile-restore.lock`。

| 操作 | 写入范围 |
| --- | --- |
| `--backup-profile "$backup"` | 向空目录备份数据库和原生作品，匹配的中断副本可以续备。备份不含设置、资料身份、凭据或无关散件。 |
| `--restore-profile "$backup"` | 仅向原身份补回已缺失的数据库，已有数据库不覆盖。保留原资料身份和锁文件。 |
| `--repair-profile "$backup"` | 修补仍与现有记录匹配的缺失原件，不回退数据库。 |
| `--backup-preferences "$prefs"` | 另选独立目录，按现有格式新建 `preferences.backup.json`。只备份已保存配置中的受支持偏好和资料标识。未知顶层项计入 `omitted`，原件保持不变。账号、授权、更新策略和设备状态不随副本转移。 |
| `--restore-preferences "$prefs"` | 仅在原资料缺少设置时补回偏好，不处理资料库和作品。已有相同内容时不重写，遇到差异、损坏或其他资料的副本时停止。切勿为恢复而删除现有设置。 |
| `--import-preferences "$legacy"` | 只读旧目录，按白名单导入偏好。现有内容冲突时拒绝。 |
| `--import-note "$legacy" notes` | 只读指定旧笔记和引用帧。可将 `notes` 换成媒体笔记的 64 位小写十六进制名称，只有在资料库中可唯一核实对应版本时才重联原媒体。无法核实时保留原文和未关联状态。预览分别统计缺失帧和损坏帧的数量。 |
| `--import-favorites "$legacy"` | 从 `records.tsv` 读取收藏，保留已有收藏。需有 `records.lock`。不迁入播放进度或已看区间。 |
| `--import-progress "$legacy"` | 从 `records.tsv` 迁入播放进度和已看区间。需有 `records.lock`。不同的已有进度会阻止写入。 |
| `--import-recent "$legacy"` | 从 `recent.tsv` 新建独立列表 `Iris 0.0.67 · 最近打开`，保持新到旧的顺序和原有效标题。需有 `records.lock`。当前历史不变。 |
| `--import-annotations "$legacy"` | 从 `annotations.json` 读取评分、色标、淘汰和时间标记。同一时刻可有多个标记。超出本次播放时长的标记保留并可导出，不能跳转。需有 `annotations.lock`。 |
| `--import-folder-skips "$legacy"` | 从 `folder-skips.json` 版本 1 导入已登记媒体的直接父目录规则。需有 `folder-skips.lock`。 |
| `--import-queue "$legacy"` | 从 `queue.json` 版本 1 新建独立列表 `Iris 0.0.67`，保留顺序、重复项和有效标题。需有 `queue.lock`。播放模式保持不变。 |

导入收藏、进度、最近打开、队列、标记或目录规则前，先用同一份 Next 资料从侧栏“更多”选“添加目录到资料库”，等媒体登记完成。改用命令行时先关闭窗口。[导入器](../crates/iris-data/src/import/media.rs)用已登记的本地路径生成旧版 URI，逐项精确匹配。它不打开旧记录里的路径或网址，也不授予访问权限。已登记但失联的条目只要能唯一匹配，就保留原媒体键。未登记、非本地或同一路径对应多个版本时，整批停止，不进入确认。

以上六类媒体记录分别确认。终端可在对应导入命令末尾加 `--explain` 只看核对结果。无法无损保留的扩展列会阻止整组导入，旧文件不变。一个目录中已登记的媒体全部失联时，预览将该目录计为失联一项。标记或规则遇到已有不同内容时整份停止，相同内容不重复写入。预览中的 `items`、`offline` 和 `duplicates` 分别表示总条数、失联条数和同一媒体首次出现之后的重复条数。`already-matches` 表示无需写入。首次导入队列遇到同名列表会停止。终端遇到冲突不写入，结果未变时重试不会重复写入。若取消了迁入的收藏，改动了迁入列表的名称或条目，或删除了该列表，重试会报告冲突，保留本地修改。

先核对程序输出的预览。要应用本次变更，在同一进程输入 `confirm`、一个空格和预览末尾的完整确认码，再回车。`cancel`、空行或结束输入均取消。Windows 发行构建是窗口程序，终端不会等它结束，会与它争抢输入。需要确认的命令（含下文的 `--update-policy`）请把开头的 `iris` 换成 `cmd /c start /wait iris`，命令提示符和 PowerShell 均适用。调试构建和重定向输入输出的脚本不受影响。换码、重放、来源或目标被替换都应拒绝。恢复演练仅使用[隔离探针](../scripts/probe_profile_maintenance.py)自动构造的临时资料，不要为试验移走真实资料文件。

### 媒体与列表

- 原生静图直接解码 JPEG、PNG 和 WebP，文件上限 64 MiB，单边最多 8192 像素，像素总数最多 16 × 1024²。原图、对照图和缩略图共用[内嵌 ICC 转换](../crates/iris-media/src/worker/still/icc.rs)。在应用 EXIF 方向和缩放前，按支持的 RGB 矩阵或灰阶曲线转到 sRGB，保留透明度。ICC 上限 1 MiB、128 个标签。没有 ICC 时跳过转换。此处不涵盖动图、超大图细节预览或显示器校准。

图库和胶片条从 BMP 按行取样，缩略图最长边 160。接收前将输入和临时缓冲计入同一内存预算。JPEG XL 仅支持有界的完整单幅图像，具体上限见[静图规范](UI-CONTROLS.md)。
- [相机 RAW 预览](../crates/iris-media/src/worker/still/raw.rs)只接收带有效方向和格式标识的部分经典 TIFF 布局，限 DNG 1.x、CR2、NEF 和 ARW。需独立的单条带、未压缩 16 位 2×2 Bayer 数据和唯一 JPEG 预览。传感器每边最多 16,384 像素，合计最多 1 亿像素。JPEG 最多 16 MiB 和 12,582,912 像素。主画面与缩略图只解码预览，不能用于原图对照或原件操作。未验证实际相机型号、MakerNote 和压缩 RAW，不提供显影。
- 在普通窗口的图库添加本地目录后，可导入同目录的 UTF-8 M3U 或 M3U8 相对列表。导出时另选同目录新文件并确认，禁止覆盖。断开目录后重新核对读取权限。
- 在普通窗口的“浏览来源”中选择已核验、已启用的来源插件，再确认要浏览的目录和授权。WebDAV 支持只读匿名或认证浏览。认证层由 [`iris_base::net::http_auth`](../crates/iris-base/src/net/http_auth.rs) 实现 `HttpAuth::{Anonymous, Basic, Digest, Auto}`（RFC 7617 Basic 与 RFC 7616 Digest，优先 `SHA-256`/`SHA-256-sess` 并兼容 `MD5`/`MD5-sess` 回退，拒绝 `qop=auth-int` 与注入头）。公网地址强制 `https://`，仅显式确认的本地直连地址（`ConfirmedLocal`）允许明文 `http://` 认证；目录 `PROPFIND` 与分段 `GET` 在同一 `NetworkScope` 上最多执行一次 `401` 质询重试（自动刷新 `stale=true` nonce、不重发已被拒的 Basic），禁止任何 `3xx` 重定向，且不按扩展名预筛（`.pdf`、无后缀文件及 `.cards` 等未知格式均送入宿主查看器核对）。凭据仅通过 `CredentialVault`/`SystemVault` 保存（系统凭据库不可用时仅存本会话内存，损坏或被篡改时 fail-closed），绝不写入明文磁盘、URL、日志、ARIA 节点、书签或 M3U8 导出；断开、切换账号、关闭浏览或 30 分钟会话到期立即撤销句柄、清零内存凭据并按槽位比对删除凭据库条目。查看器读取已授权 WebDAV 条目时经 `RenewingReader` 在总有效期内有界续租，插件拿不到网址或凭据；支持通过 `Session::open_related`（“选择关联依赖…”）按单个 SHA-256 命名同级文件显式授权依赖。认证来源对本地直连 HLS/分轨点播与跨重启下载断点保持 fail-closed 拒绝。
- 在 WebDAV 来源中，受控的 HLS 先读取清单，再由用户确认分片列表。当前限已同意的匿名局域网直连来源，清单最多 64 KiB，同一目录仅接受按 SHA-256 命名的 TS 分片，单段最多 8 MiB，每批或每窗总计最多 16 MiB。点播（含 `#EXT-X-ENDLIST`）最多 32 段、30 分钟，全部通过版本、摘要与结构复核后写入会话私有临时目录播放。直播（无 `#EXT-X-ENDLIST`，需含 `#EXT-X-MEDIA-SEQUENCE` 且目标分片时长不超过 30 秒）每窗最多 6 段、120 秒；确认后仅将首窗写入临时目录，后续按周期重读同一目录与清单并仅校验连续的新分片，通过只读管道送入解码器且不录制，会话上限 30 分钟、512 个对象，序列断档、连续三次空刷新、到期、撤权或断开即停止并清理。仍拒绝公网流、加密清单、变体主清单、范围分片与外部地址。
- 在已同意的匿名局域网直连 WebDAV 目录中，选中按 SHA-256 命名的单视频 MP4 后，可选择同目录按 SHA-256 命名的单音轨 M4A 或 16 位 PCM WAV 进行分轨播放（均需强 ETag，两轨合计最多 16 MiB）。两轨经显式确认后校验摘要并写入会话私有临时目录，通过结构化 `audio-files` 节点数组附加音轨；任一轨撤权或到期即一起停止并清理临时文件。
- 在普通窗口的 WebDAV 目录中，若包含带强 ETag 且单张不超过 4 MiB 的 JPEG、PNG 或 WebP 图片，可显式授权“允许图库按需读取本目录图片”。图库仅按当前可见视口在内存中拉取并解码缩略图（跨窗最多 3 个并发缓冲，不预取屏外行，不写盘），滚动离开即取消在途读取；按回车读取完整图片至会话临时目录显示；关闭图库、断开来源、切换目录或 30 分钟会话到期后立即撤权并清理。
- macOS 原生视频表面支持亮度、对比度、饱和度和伽马。打开命令面板搜「视频色彩」。左右键调整一步，Shift 加方向键调整十步。读回确认后才可撤销或重做。软件输出及没有确认值的轨道不提供调节。

### 窗口操作与资料恢复

- 本地视频在普通窗口暂停后，从命令面板搜索“片头”或“片尾”，用当前位置确定片头终点或从片尾倒数的时长。复核目录名与调整前后的整秒数。规则只覆盖当前目录，不含子目录。片头从下次打开起生效。保留一次撤销，最后一个相关窗口关闭后结束。普通资料退出后保留规则。
- 图库中选择同组的两张照片标记起点和终点，选择“放映”或“随机”。未指定范围时，图库从选中项开始，内容区按 `P` 从当前项开始。默认每张 5 秒，间隔可换为 10、30、3 或 5 秒。轮播范围只在本窗口有效。
- 普通窗口载入已核实的本地资料库静态照片后，即使没有安装插件也可评分、淘汰、选色标，或撤销本次载入中的标记。笔记在别处已有新修订时，本次编辑另存为单独的副本，原笔记不变。
- 另存有稳定版本的 WebDAV 单文件时可按段暂停。希望重启后续传，需使用可写的持久资料并明确保留断点。重新授权同一来源、文件版本和目标位置后再继续。丢弃断点会单独显示位置和字节数。若目标已存在或内容变动，先核对文件，勿覆盖。
- 普通资料退出时将已确认的音频输出路由（非默认设备的 SHA-256 指纹与声道、直通、下混策略）和自定义鼠标手势保存至设备本地的 `playback-controls.json`；使用系统自动输出时，直通仅对当前播放生效，下次加载自动关闭；已记住的具名设备失联时，下次以静音且关闭直通的状态启动并提示重选设备。文件损坏时保留原件且不覆盖写回，可在安全模式中隔离恢复。
- 普通构建的学习面板本地转写控制器已接入音轨绑定代次（`TrackGeneration`）与实时播放回执（`study_tick`）：快进、定位与倍速调整保留同一音轨上按媒体 PTS 锚定的转写进度；切轨或音轨列表重排（`AudioTrack::revision` 变更）立即取消在途任务并递增代次，`Controller::confirm_progress` 对过期音轨、重排修订、旧代次或回退进度以 `ErrorCode::StaleHandle` 零修改拒收。默认未选择本地识别模型时不自动运行，且绝不自动切云翻译。原生合成信息流与音频附件交接完全离线且零 WebView 依赖：播放附件时自动暂停后台音乐并在返回后恢复，同时保留附件前后的用户手动暂停意图。

### 本地更新偏好

关闭占用资料的实例后，`iris --profile-dir "$parent" --update-status` 查看标准资料的设备偏好。使用 `--update-policy disabled`、`--update-policy notify` 或 `--update-policy pre-download` 代替 `--update-status` 可预览修改。按提示输入 `confirm`、空格和本次确认码，或输入 `cancel` 或空行放弃。无记录时默认通知。当前没有启用线上检查、下载或安装。单独运行 `iris --update-status` 只读随包状态。

已经建立 Next 配对切换记录时，关闭占用实例，按核验过的安装身份运行 `iris --export-update-work "$empty" --control "$control" --channel "$channel" --install-type "$kind" --repository "$repository"`。目标须为独立本地空目录。核对程序序号、资料格式、阶段、撤销状态和文件数，再按提示确认。导出只复制当前选中代次的 `work` 到新建的 `Iris-recovered-work`。未提交的试用取原代次，提交后取包含新编辑的代次。程序撤销或丢失后仍可取回作品，不启动程序、不恢复授权。普通资料库备份另用 `--backup-profile`。

### 离线插件与作者工具

独立工具通过 `cargo build --locked -p iris-cli` 构建。按[作者工具示例](../tools/cli/README.md)可在空目录使用 `create` 生成 `config`、单文件 `js` 或 `counter`（零外部工具；`counter` 传目录时生成 `plugin.json` + `plugin.js`，传 `.js` 时生成单文件），以及借助锁定版本 Deno 2.9.9（TypeScript 6.0.3）仅在构建/转译期使用的 `ts`、`jsx`、`tsx` 模板。`lint` 与 `check` 严格保持只读（`runtime_executed=false`），`fmt` 默认只查不写；`build` 与 `pack` 为 `config`、`plugin.wasm`、`js`、`counter` 及离线转译后的 `ts`/`jsx`/`tsx` 产出可复现的 `.irisplugin` 与 `SHA256SUMS`（脚本包使用 `"entry": "plugin.js"`，成品归档及宿主运行期均零 Deno 依赖）。`dev` 在真实 [`iris-script`](../crates/iris-script/src/lib.rs) 沙箱中执行脚本（`runtime_executed=true`），支持 `--invoke` 交互触发与 `--watch` 热重载（编译错误或权限扩张均拒绝重载并保留上一版合法实例）；`test` 运行双窗隔离、关窗迟到回调拒绝与燃料/堆/禁用全局沙箱陷阱测试。CLI 不依赖桌面、播放器、`wasmtime` 或资料服务。

[插件宿主](../crates/iris-plugin-host/src/lib.rs)覆盖静态登记、授权、会话、离线安装、目录、Wasmtime 51 Pulley 以及基于纯 Rust 虚拟机 `crates/iris-script` 的 `PackageEntry::Script` 沙箱执行（与 Wasm 包共用 Ed25519 `SHA256SUMS` 与 `LocalTrust` 核验，纯 JS 包运行在既有 `Lane` 上且不初始化 Wasmtime、不新增 OS 线程）。权限提示不能代替授权。普通窗口可以选择离线包，混合打开时从文件栏选择“核验插件包”。随附包先整组核验，逐件核对独立签批，再由用户复核来源、版本、声明和摘要。未内置可信审批时显示拒绝原因。安装不启用或授权。固定版本、解除固定、卸载与永久撤销本版本各自确认。卸载保留归档与用户作品。桌面没有默认信任来源。应用启动默认仅初始化空的 `PdfEngine::default()`（零启动期 `iris-pdf-worker` 探测或拉起）；本地与 WebDAV 的 `.pdf` 及无后缀 `%PDF-` 文件均经统一查看器核对流程匹配（无宿主硬编码 PDF 旁路），仅在经核验、已启用且获用户授权的查看器通过能力匹配（`ViewerSpec::matches(None, b"%PDF-")`）交接后才按需探测 `iris-pdf-worker` 并以 `PluginLease` 绑定生命周期，停用、卸载或撤权立即中止在途渲染并关闭视图；`.pptx` 保持 `PPTX_DISABLED` 拒绝且不触碰 `PdfEngine` 或插件。

在隔离环境验证[原生挑片示例](TESTING.md#离线挑片与撤权)、[普通构建实包探针](TESTING.md#脚本插件与抽离-pdf-查看器实包复验)与[认证 WebDAV / V03 / V10 探针](TESTING.md#认证-webdavv03-单控件变更与-v10-联合场景探针)时，需要真实产物、独立临时签名和显式授权。样本批准仅适用于本次离线演练，不能自动提升为随附包或社区可信发行。对已安装、经过核验且显式声明[只读查看器](PLUGINS.md#单份资源的实验查看器)的包，选择本地文件或已授权的 WebDAV 条目（匿名或认证会话，零后缀预筛并经 `RenewingReader` 有界续租）后仍需单独确认。

## M0 起的目标开发流程

按[决定 0006](decisions/0006-scope-and-verification.md)，主仓长期使用 Python 3.11+ 标准库维护编排，开发者、CI 和 Agent 共用 `python3 -B scripts/dev.py`。按需调用 Rust 语义检查或契约生成器，保留单一规则实现。下表分别标明当前入口和拟议命令，实际可用项看 `--help`。

| 使用者 | 入口 | 要完成的工作 |
| --- | --- | --- |
| 本体维护者与 CI | 现有 `doctor`、`check`、`test` | 检查环境、选择适用检查、复现问题。CI 负责原生环境、编排、凭据隔离和审批。 |
| 任务开发与独立复核 | `task ready`、`task <ID>` 和 `evidence` 子命令 | 查询任务与反例，准备登记草稿并复核新增登记。完整用法与中断接手见[本地 Harness](HARNESS.md)。 |
| 打包与发行维护者 | 现有 `scripts/release/` 脚本 | 复用媒体配方、打包、验包和候选证据。按[发行规则](RELEASE.md)单独授权发布。 |
| 插件作者 | 现有 `iris-cli create`、`dev`、`fmt`、`lint`、`check`、`build`、`test`、`pack`；拟议 `publish` 及 `iris` 入口转发 | 安装独立开发工具后在作者自己的工程中创建、沙箱运行与热重载、静态检查、测试、构建和打包，无须检出播放器仓库。发布先预览，确认后交付已验证的同一份包。详见[作者工具示例](../tools/cli/README.md)与[插件指南](PLUGINS.md)。 |

### 播放器与开发工具同机安装

保留[播放器文件入口](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris/src/main.rs#L33-L48)的 `iris` 文件名。独立作者工具使用 Rust 交付，无需主仓的 Python 维护环境。实体文件名为 `iris-cli`，Windows 对应 `iris.exe` 与 `iris-cli.exe`。安装工具不得覆盖播放器。桌面启动器仅将上表明确列出的作者子命令分派给已安装的受信工具，找不到工具时提供安装说明。禁止把任意输入当作可执行命令。

| 输入 | 分派结果 |
| --- | --- |
| `iris dev`，当前目录存在名为 `dev` 的文件或目录 | 打开该路径。文件路径优先。 |
| `iris dev`，没有同名路径 | 转交作者工具。要消除歧义可直接使用 `iris-cli dev`。 |
| `iris -- dev` 或 `iris -- -clip.mp4` | 双横线后的参数始终按路径处理。路径缺失时报告打开失败，不进入工具。 |
| `iris --safe-mode` | 仍由播放器处理，安全模式不启动插件运行时。 |

## 工程检查与复用

M0-3 和 [M0-6](TESTING.md#扩展架构早期验证) 开工前核对冻结源码，隔离应用身份、安装路径、资料目录、凭据、日志与进程通信，验证不接管旧实例。两组可与旧实物封存并行，实际消费旧版程序或发行包的验收仍须先通过 M0-1a。缺包保留阻断记录，按[旧包交接](PLUGINS.md#首次切换的旧包交接)逐包解决。

默认先用 M0-3a 验证最小装配和无头调用，再用 M0-3c 从本地视频取得原生首帧。已有隔离环境可以并行验证实窗、输入与读屏，M1-1 汇齐这些证据。Linux 从第一次实窗就分测 Wayland 和 X11。沿这条路径补齐播放、暂停、定位、音量与关闭释放，再扩展到其他媒体。支持下限见[实测矩阵](ARCHITECTURE.md#平台边界)，跨阶段检查见[架构验收](ARCHITECTURE-ACCEPTANCE.md)。

- M0 在干净基线和重写工作树分开取证。切换包图时同批更新构建、选测、磁盘清理和官方包工具中的旧包名、目标及缓存规则。替换平台范围、存储和运行时约束时，保留线程登记、隐私、工具链、最低契约、确定性打包和旧端升级检查。禁止用放宽规则或增加过渡层掩盖依赖冲突。
- 按目标和特性检查直接、传递依赖及循环。核心不得引入 GPUI、SQLite、mpv、插件引擎或账号网络客户端。应用层、插件宿主和导入器分别在没有 mpv 的环境验证。SDK 只依赖公开契约。改动公共契约时重新生成绑定、文档和夹具，检查生成差异、示例最低要求和已发布包行为。
- 日常先运行受影响模块和反向依赖测试。公共契约、发行或范围不明时运行完整矩阵。夜间补充随机回放、资源回收和实窗测试。每条关键规则保留会失败的反例，例如非法依赖、迟到回调、已撤销句柄、无可访问名称的按钮和损坏的扩展包。失败输出须保留最小输入、种子、事件次序与复现命令。
- UI 只读快照并提交意图，渲染中不改业务状态或同步访问磁盘与网络。生产任务登记执行角色、取消和回收路径。新增抽象须说明当前问题、可删除的重复机制及复用方。包数量和文件行数不作为拆分要求。用单控件改动复查依赖选择，记录实际重建目标，确认没有无关媒体 SDK 或全套插件重建。

### 主线资产的迁入条件

| 主线来源 | 重写时如何使用 |
| --- | --- |
| [mpv 绑定](https://github.com/Alpenl/iris/tree/a0453e73/crates/iris-mpv)、[图片管线](https://github.com/Alpenl/iris/tree/a0453e73/crates/iris-core/src/photo)、[原生画面](https://github.com/Alpenl/iris/tree/a0453e73/crates/iris/src/video)、[受管线程](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-base/src/rt/mod.rs) | 核对底层库、输入约束及平台差异。按平台复验色彩、设备重建、切换时序、资源预算和退出释放。 |
| [字体、图标与资源](https://github.com/Alpenl/iris/tree/a0453e73/Resources)、[媒体和发行配方](https://github.com/Alpenl/iris/tree/a0453e73/scripts/release)、[差分重建](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-updater/src/delta.rs) | 保留来源、许可、补丁和摘要。实测完整包和差分。旧版与 Next 分开核对更新入口及安装身份，迁入仅按用户选择并排安装。禁止复制真实用户资料或凭据。 |
| [播放状态机](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-core/src/player/machine.rs)、[播放快照](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-app/src/playback/view.rs)、[账号](https://github.com/Alpenl/iris/tree/a0453e73/crates/iris-app/src/account)、[诊断白名单](https://github.com/Alpenl/iris/blob/a0453e73/crates/iris-app/src/telemetry.rs#L345-L375) | 保留业务规则和失败用例，按新会话和资料边界重接。验证换片、跨窗口、换账号时旧结果失效和诊断脱敏。 |

窗口组织、持久化、工作台与运行时耦合、插件业务特判、恢复索引和内部旧协议适配由新架构替换。旧资料仅由独立导入器只读处理。已发布包与旧更新通道仍须通过[发行验收](RELEASE.md)。

## 自检与排障

| 现象 | 优先检查 |
| --- | --- |
| `doctor` 成功，编译或启动仍找不到 mpv | 核对目标架构、开发库和运行库。Windows 在同一终端设置 DLL 搜索路径。环境检查不能证明动态加载成功。 |
| `check --dry-run` 只列出文档检查或范围异常 | 确认工作树、暂存区和本地基准引用。需要分支对照时显式指定已有的 `--base`。正式验证去掉 `--dry-run`。 |
| 插件校验给出 `UNVERIFIED` | 检查 Rust 校验器、Wasm 目标和构建环境，重新执行校验。未验证不能算通过。 |
| 无头测试通过但窗口、读屏或像素数据缺失 | 按[测试说明](TESTING.md)确认图形会话、显示器、所测程序及权限。分别留存真实读屏、实窗与[性能](PERFORMANCE.md)证据。 |
| 验收报告显示缺测或记录无效 | 对照提交、平台、构建参数、二进制摘要和运行标识，复查[证据生成过程](#复核当前版本的证据)。不要复用其他提交的成功记录。 |

## 本地开发与验收

在仓库根目录用 Python 3.11 及以上版本运行。Windows 可用 `python` 替换 `python3`。构建依赖与各平台安装方法见[测试说明](TESTING.md)。

## 选取检查

```sh
python3 -B scripts/dev.py doctor
python3 -B scripts/dev.py check --dry-run
python3 -B scripts/dev.py check --base origin/main --dry-run
python3 -B scripts/dev.py check
python3 -B scripts/dev.py test playback
```

- `doctor` 显示平台、架构、提交、Rust 版本和工具状态。环境变量只显示是否设置。可选的 FFmpeg、ffprobe、libx264 和 cargo-deny 缺失会单列。libmpv 只检查开发库和 Windows 运行库文件，实际链接和加载还需编译测试。构建插件另需 `wasm32-unknown-unknown` 目标。
- `check` 复用 `ci-changes.py --local`，检查暂存区、未暂存改动和未被忽略的未跟踪文件。`--base` 同时考虑本地已有基准与 HEAD 的差异，不执行 fetch。无变更或无法判定范围时选择完整检查。`--dry-run` 只打印分类与命令。
- **Windows 运行 `cargo test` 的 `PATH` 说明**：在 Windows 上，链接 `libmpv` 的测试可执行文件（如 `iris-mpv` 及实际使用媒体后端的目标）需要运行期 `mpv-2.dll` / `libmpv-2.dll` 位于 `PATH` 中；未配置时裸跑 `cargo test --locked --workspace` 会立即以 `0xc0000135` (`STATUS_DLL_NOT_FOUND`) 失败。通过 `python -B scripts/dev.py check` 或 `python -B scripts/dev.py test playback|photo` 运行会自动把 `MPV_LIB_DIR`（默认 `target/deps/mpv`）前置加入 `PATH`；手动执行 `cargo test` 或 `cargo run` 时，先把 DLL 目录加入当前 PowerShell 的 `PATH`。SDK 分设 `lib` 和 `bin` 时须包含同级 `bin`。默认单目录可执行 `$env:PATH = "$PWD\target\deps\mpv;$env:PATH"`。
- 所有范围都执行 `check-project.py`，包含 Python 单测、分层约束和已提交官方包校验。需要平台构建时加跑格式、锁定依赖的工作区测试和严格 Clippy。官方包重新构建和双平台专项仍由各自流程验证。
- `test playback` 从 13 个目标精确选取 [94 项无头测试](TESTING.md#m0-本地复验)，覆盖会话隔离、连续定位与逐帧、音视频解码、静图像素和混投分派。加 `--dry-run` 查看各目标和完整用例名。加 `--workspace` 从本次 Cargo 构建取得对应测试程序，选测范围相同。零命中、漏项、多出用例、程序不匹配或执行失败均返回非零。
- 旧版 `test photo`、照片实窗、旧控件预览、账号、V2 宿主和旧性能采集需要[冻结源码](https://github.com/Alpenl/iris/tree/a0453e7320117f7a67bff1612b89a83cf6a1cd97)与对应构建。不要把旧端记录作为本分支验收。

Checks 在 macOS 和 Windows 运行 `test playback --workspace` 与启动检查。Linux 的 `linux-native` 检查桌面链接、动态库和启动，并运行 `test playback`。`linux-headless` 无需桌面 SDK，分别运行 `iris-core` 和 `iris-app` 的库单测，以及 `iris-app` 的 `playback_headless`、`queue` 和 `chapters` 集成测试。照片实测的原有命令参阅[冻结版记录](TESTING.md#照片实测脚本)。

## 打开控件预览

当前分支把控件预览编译为独立开发样例。用有可见桌面的会话复验，Windows 路径加 `.exe`。先核对键盘与布局，再核对语义节点和关闭。打开后未能自行退出或缺少结果标记均需调查。

```sh
cargo build --locked -p iris --features devtools --example ui_gallery
gallery="${CARGO_TARGET_DIR:-target}/debug/examples/ui_gallery"
python3 -B scripts/probe_ui_gallery.py --bin "$gallery" --check
python3 -B scripts/probe_ui_gallery.py --bin "$gallery" --check-a11y
```

以下原播放器的预览、实测、图册及性能比较步骤仅供冻结检出使用。构建空间管理适用于当前分支。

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
