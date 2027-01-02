# Iris 仓库自动化与 GitHub Actions

本文区分当前分支工作流、已接受的工程要求和待验证的仓库设置。旧标签使用当时的配置，主线行为以目标提交为准。工作流执行看具体运行，远端规则看仓库设置。

## 当前工作流清单

| 文件 | 触发与实际作用 | 限制和下一步 |
| --- | --- | --- |
| [documentation.yml](../.github/workflows/documentation.yml) | PR、合并队列、`codex/iris-next` 与 `main` 的分支推送。只读检出，在 Ubuntu 运行 `docs-contract`。 | 做[文档及任务离线检查](GOVERNANCE.md#本地检查)。仅此作业为[新增登记复核](HARNESS.md#签收与重开)取完整历史，不依赖媒体环境，不写回或发布。远端是否要求此检查另行核实。 |
| [next-preview.yml](../.github/workflows/next-preview.yml) | 仅本仓推送到 `codex/iris-next` 且最末提交消息含 `[next-preview]` 时构建。按安装清单分派四个原生目标，检查解包启动、实物集合和摘要。四个目标另用合成输入验证原生进程隔离、图片分块和固定演示文稿转换，并用同一组原件做[六个离线插件的开发联调](RELEASE.md#六个离线插件的开发联调)。 | 只读检出。保留开发包、插件候选和构建记录 14 天，无发行签名、公证、公开分发或分支写入权限。 |
| [check.yml](../.github/workflows/check.yml) | `main` 和 `codex/iris-next` 推送、PR、合并队列、手动、每周一 03:41 UTC。分类、官方插件、Wasm 样例、Linux 无头与两种虚拟图形会话、双架构 macOS、Windows 媒体和桌面，计划运行另查依赖公告。 | macOS 和 Windows 的常规工程检查前显式执行 `scripts/check-project.py --prepare`，文档单测不需要 Cargo 下载。只有 PR 按文件减量。Intel 在 PR 上占位，Ubuntu 运行工具不能证明 Linux 桌面。重写推送与合并队列跑完整路径，不能用于正式发布。 |
| [release-policy.yml](../.github/workflows/release-policy.yml) | 匹配路径的 PR 与推送、合并队列、手动。actionlint、打包与独立验包测试、媒体锁、依赖来源与许可检查。覆盖桌面清单和构建脚本、工具、契约、SDK、随附包、构建配方及资源目录。 | 所有工作流路径均触发。actionlint 扫描两个 YAML 扩展名。独立 ShellCheck、复合动作和远端规则仍须分别验证。 |
| [official-plugins-build.yml](../.github/workflows/official-plugins-build.yml) | 手动构建固定容器内的官方 Wasm 产物，供维护者核对。 | 生成候选包与 Checks 对已提交文件逐字节比对是两个步骤。不得自动修改嵌入文件。 |
| [media-sdk.yml](../.github/workflows/media-sdk.yml) | 被 Checks、媒体发行、应用发行和预热调用。按目标取受锁约束的库、测试运行库或从源码构建。 | 区分跳过、缓存命中和实际构建。平台配方、源码、构建环境和输出摘要一起记录。 |
| [media-sdk-release.yml](../.github/workflows/media-sdk-release.yml) | `media-sdk-v*` 标签或手动。构建归档与锁，按同次尝试的独立摘要离线取用并原生静音验证。默认仅留候选。 | 独立审批环境 `media-sdk-release`。禁止覆盖现有草稿和同名资产。发布为非 latest 的预发布并回读。 |
| [plugin-sdk-publish.yml](../.github/workflows/plugin-sdk-publish.yml) | `plugin-sdk-v*` 标签或手动。测试实际候选归档和消费端，默认不上传。 | `crates-io` 环境审批后核对不可变版本。仅缺包时申请短期身份。末尾验证公开包及独立消费者。现有双包同号限制在 M3 验证真实消费者时解除。 |
| [release-build.yml](../.github/workflows/release-build.yml) | `v0.0.*` 标签只构建 local。手动可申请匹配标签的 release 签名候选。 | 仅手动显式请求且通过 `iris-release` 审批可公开交付。缺签名材料阻断正式路径。Linux 桌面待补。 |
| [release-compile.yml](../.github/workflows/release-compile.yml) | 被应用发行与预热调用，按目标和特性编译 Rust 产物。 | 编译主机架构和目标架构分别记录。缓存不证明签名、安装或运行结果。 |
| [release-package.yml](../.github/workflows/release-package.yml) | 被应用发行调用，负责各平台产物、社区包验证与交付材料。 | 编译后仍要在目标架构验包，例如 ARM 上交叉编译的 Intel 应用。 |
| [release-cache-warm.yml](../.github/workflows/release-cache-warm.yml) | `main` 推送或手动，仅在主线检查缺失的目标缓存并按需预热。 | 不签名、不发布。与正式构建共享分组输入，缓存失效不得影响正确性。 |
| [cleanup-pr-caches.yml](../.github/workflows/cleanup-pr-caches.yml) | PR 关闭后尝试清理该 PR 合并引用的缓存，需要 Actions 写权限。 | 不检出 PR 代码。只按经校验的 PR 号、引用与缓存 ID 操作。无权限或已删除可能跳过，不能把绿色当作已清空。 |

三个桌面平台在启动检查中使用同一个普通程序，依次在临时资料上验证备份修复、旧版导入和离线更新偏好。Windows 这一步用 PowerShell 保留 MSVC 的工具顺序，避免 Git Bash 先找到同名的文件链接命令 `link.exe`。每条命令失败立即退出。完成普通构建检查后，再启用 `devtools` 运行主程序和控件预览的单元测试，覆盖设备回执和隔离资料入口。Next 的 macOS 和 Windows 作业用 `test playback --workspace` 核对实际 libmpv 解码与控制。`linux-headless` 保留纯领域与应用测试。`linux-native` 在 Ubuntu 记录系统 libmpv 包版本和开发接口版本，使用系统开发库同时构建 Wayland 和 X11 后端，检查动态链接、启动隔离、真实解码和播放控制。构建开发版程序前，用[系统无障碍探针](../scripts/probe_linux_atspi.py)在两个独立 D-Bus 会话核对普通程序的 X11 与 Wayland 行为。每次限时 200 秒，超时后最多留 10 秒终止进程。再用同一普通构建分别运行[媒体键探针](../tests/probes/mpris/run.py)，独立核对总线归属、进度、切焦点和关闭后的撤销。每个后端沿用相同时限。两端均须通过，Orca、物理按键和真实输入法另验。随后在两个独立 Xvfb 中用 `dev.py test playback --session` 调度[单窗和双窗探针](../scripts/playback_probes.py)，分别核对进程退出和当前会话的结果标记。一个直接连接 X11，另一个在 Xvfb 中启动 [Weston](https://manpages.ubuntu.com/manpages/noble/man1/weston.1.html)，播放器只连接其 Wayland 套接字。探针核对 GPUI 实际报告的后端、窗口可见状态、交给窗口的红蓝视频帧、键盘焦点和退出清理。后端不符、缺帧或超时均失败。

Windows 作业先查普通程序的 DLL 导入，再链接开发版探针。[macOS 实窗脚本](../scripts/probe_video.py)和 Windows 探针要求前台会话，常规 CI 不计这两项实窗证据。视频和插件 UI 驱动及已登记样本的变更选中平台构建。脚本单测只核对输入、检查器及具备工具时的离线脚本，实际窗口、硬件和 Deno 版本须留单独记录。虚拟图形会话及帧缓冲区检查不覆盖屏幕合成结果、真实设备、输入法候选或读屏操作，也不能代签桌面与发行 SDK。复验边界见[本地测试](TESTING.md#m0-本地复验)。

[原桌面探针](../.github/actions/photo-desktop/action.yml)只供冻结版回放。Next Checks 未提供 `photo_desktop` 输入。可用的图形会话、读屏和真实外设仍需独立证明。新增、改名或删除工作流时，同步本表、调用方、触发条件、必需检查和验证脚本。

## 本地与 CI 怎样选测

M0-3a 的 `linux-headless` 检查 `iris-core` 与 `iris-app` 的真实测试输出。`Next macOS (macos-15)`、`Next macOS (macos-15-intel)` 和 `Next Windows` 检查桌面启动及会话。官方包仍按固定环境复建或比对，示例与契约夹具检查非空。旧版宿主忽略用例、照片实窗与账号流程只在冻结检出回放。未覆盖的能力依验收表保留待验。

Intel macOS 运行器上，即使只并行运行两个 Rust 用例，随附插件的 Wasm 冷启动仍出现过超时（[运行记录](https://github.com/Alpenl/iris/actions/runs/53285346827/job/165022919327)）。该作业用 `RUST_TEST_THREADS=1` 串行执行 Rust 用例，避免它们同时编译 Wasm 并争用 CPU。它不改变 Cargo 编译并行度、插件时限或测试范围。更换运行器后，先以默认并发复测冷启动和工作区，再评估移除此设置。

现有[分类器](../scripts/ci-changes.py)在 PR 合并结果上与第一父提交比较，要求两个父提交可用。重命名同时考虑删除与新增。本地使用 [dev.py](../scripts/dev.py) 检查索引、未暂存和未跟踪改动。带 `--base` 时还比较已提交差异。本地始终运行项目检查。GitHub 上原 Checks 对纯文档可以跳过主要步骤，独立文档作业给出明确结果。

现有[文档工作流](../.github/workflows/documentation.yml)调用与[本地相同的测试](GOVERNANCE.md#本地检查)，覆盖任务依赖、冻结的动作和字段、复验节点及状态反例。运行通过只证明结构一致。按[交付决定](decisions/0003-delivery-boundaries.md)区分必需的贡献验证、受信发行检查与可单独启用的协作自动化。

[独立插件生成器](../scripts/iris-plugin.py)生成的作者仓库工作流与主仓分开管理。PR 与标签推送只构建候选。用锁定的工具链和依赖构建匹配 SDK 的校验器，强制验包后复验归档与摘要。只有手动指定 `v0.0.x` 标签并明确开启 `publish_release` 才允许独立交付作业取得写权限，核对标签、归档和本次已验摘要，不再构建。已有作者仓库须自行审阅更新模板，新规则不会回写外部仓库。

| 代表性变更 | 基线判定 | 重写版要求 |
| --- | --- | --- |
| 只改任务、验收表或普通 Markdown | `docs_only` | 文档检查常开。索引、翻译及证据按[文档治理](GOVERNANCE.md)复核。 |
| 仅新增一批合规回执并逐项回填 | 可信的 PR 或提交比较可选 `scripts_only` | 在干净 HEAD 对整批核对基准、同号勾选、证据、文件模式和登记表。任一项异常、混入其他改动、无法验证或本地未提交均不减测。主线推送与合并队列照常全测。 |
| README、变更记录、GOVERNANCE、DECISIONS、TESTING、旧插件架构、已登记脚本、文档基准[校验器](../scripts/docs_baseline.py)和[清单](../scripts/fixtures/iris-next-baseline.json)或单测 | `scripts_only` | 同时运行消费这些文件的校验器与反例，不能因扩展名跳过。 |
| 模板、未知路径、普通 Rust 源码 | 可能触发完整平台构建 | 能证明仅影响模板时验表单与链接。源码按目标、特性、直接及反向依赖选测，范围不明全测。 |
| 构建输入、官方源包、分类器、Checks 自身 | 完整检查与官方包重建 | 已覆盖 `apps/`、`tools/`、`sdk/`、`contracts/`、`plugins/bundled/`。已知纯桌面控件仍走平台检查，未知生产输入保守重建。新增目录同改缓存、包登记和反例。 |
| 公共契约、宿主权限、更新器、媒体配方、发行配置 | 依现行路径规则，部分只有脚本检查 | 受影响契约、全平台、旧资料、签名与升级、原样真实包按影响补齐。公共契约、正式候选或无法判定时全量。 |
| 重命名、无变更、浅检出缺基准、读取失败 | 无法可靠列出时走完整路径 | 明示原因。不能默认为无需测试，缺少应有结果的检查不得通过。 |

用 `python3 -B scripts/dev.py check --dry-run` 解释本地选择，用 `python3 -B scripts/ci-changes.py --base HEAD^ --head HEAD` 复查一笔已提交差异。完整命令见[开发手册](DEVELOPMENT.md)。空工作树且未指定基准时，输出表示保守选择全量检查，不代表工具已经执行重建。主仓保留 Python 维护工具，准备锁定依赖与离线检查分开，见[开发手册](DEVELOPMENT.md)。工作流负责任务依赖、平台、审批和产物，不在 YAML 中再实现一套业务判断。

### Next 的检查汇总

[Next checks summary](../.github/workflows/check.yml) 按固定提交检出，以 [ci-summary.py](../scripts/ci-summary.py) 复核九个直接依赖及选测理由。检查实际事件与计划，拒绝缺项、异常跳过、取消和错误的矩阵输出。仅 PR 可按变更缩小范围。合并队列、分支推送、手动与周期运行要求全量和官方包重建。非定时运行仍排除周检查。稳定汇总作业提供分支保护候选，启用规则和队列前须另查远端设置。它不授予发版权限。

### 目标检查和证据

1. **开发与 PR。** 快检先给出影响范围。PR 只运行只读验证，记录基准、候选、选中和排除的目标。保持稳定的汇总作业名，读取各任务结论及选测计划。仅计划明确排除的任务可跳过。失败、取消、缺平台、零命中和报告缺失不得成为通过。
2. **整合。** 重写分支需要可重放的三端整合运行。稳定发行只认目标提交在受信主线产生的记录。若使用合并队列，先为所有必需流程验证 [merge_group 事件](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#merge_group)，重新核对队列提交。避免把会因路径过滤整份跳过的流程设为[必需检查](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#onpushpull_requestpull_request_targetpathspaths-ignore)。
3. **夜间与周期任务。** 目标覆盖随机交错、资源泄漏、持续播放、实窗、网络模拟、可复现构建、第三方依赖及目录版本差异。现行 Checks 只有周任务。GitHub 的[定时任务](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#schedule)运行默认分支。重写分支未切换前，单独记录实际检出的提交与信任范围。外部依赖异常标记为缺证据，生成可复核报告，禁止自动发版。
4. **候选。** 正式文件按平台和摘要单独归档。CI 记录运行 ID、尝试次数、事件、工作流版本、提交、工具链、运行环境、选择理由、输入摘要、命令、退出状态、执行数量、跳过原因、实际结果和脱敏证据。按[性能](PERFORMANCE.md)及[测试规范](TESTING.md)复核，按[验收表](ACCEPTANCE.md)签收。

### 取回分支测试包

经授权后在整合提交的正文写入 `[next-preview]`。先在本地核对 `python3 -B scripts/release/next_preview.py matrix` 和工程检查。推送后分别检查 Checks 和 Next unsigned preview。开发包使用普通桌面功能、独立的 Dev 身份，关闭发行构建的跨单元优化与调试行号。Windows 取安装器和 ZIP，macOS 每个架构取 DMG 和 ZIP，Linux 取 AppImage 和供解包检查的 AppDir 归档。后者不计入七份发行材料。

从受信运行的对应作业摘要中单独保存 `Dev receipt` 后的目标和 SHA-256。下载该次产物，保留 `dev-build.json` 和 `artifacts/` 的相对位置。检出对应提交，使用作业摘要里的值、完整提交和运行编号核对。核对会重算 ZIP 或 AppDir 中的安装身份、原始装配清单和程序树，检查另一个原生容器的结构。摘要、工具链、目标、版本、构建号、启动记录或包集合不符就停止使用。

```sh
python3 -B scripts/release/next_preview.py verify --target "$TARGET" \
  --commit "$COMMIT" --build "$RUN_NUMBER" --output "$DOWNLOAD" --dev-build-sha256 "$RECEIPT"
```

插件另取 `Rebuild offline plugins` 作业上传的一份归档，独立保存该作业摘要中 `Plugin receipt` 后的 SHA-256。按[离线联调步骤](RELEASE.md#六个离线插件的开发联调)核验原件，并对照四个目标回报的索引摘要与安装、重开、撤销、移除计数。插件组装失败时仍保留原生程序的检查结果，整次联调保持失败。

Windows、macOS 的打包输入由 `fetch-media-sdk.py consume-pinned` 对已下载文件离线核对，保留许可证和对应源码。Linux 依赖系统媒体库，按指定版本和摘要取 AppImage 运行时。启动探针只证明已检查的程序目录能启动、回收和读取更新状态。安装器执行、DMG 挂载、FUSE、用户原有资料保护及真实桌面仍需另验。

## 发布资格与重跑

**当前禁止发行。** M0 的 Next 检查名称和覆盖范围已经改变。旧发行脚本要求的原桌面作业不能由这些结果代替，独立反例验证了全绿的 Next 作业也会被拒绝。M5 补齐桌面环境和所有必需证据后再同步更改门禁和远端必需检查。

[本分支资格脚本](../scripts/release/check-release-gate.py)只采信同仓 `main` 推送的指定 Checks 工作流与提交。整次运行须成功，在对应最新尝试中核对五个现有必需作业各一次且均成功。重写分支、合并队列、PR、手动与定时结果均不能替代。外层另验标签与主线历史。现有名单仍缺 Linux 桌面与完整发行材料，远端策略和三端正式资格保持待验。按[决定 0006](decisions/0006-scope-and-verification.md)，Next 从同一目标清单生成构建、SDK、验包和必需作业矩阵。保留独立最低预期，删除 Linux x86_64、任一 macOS 架构或 Windows x64 必须报错。Linux 原生实窗、输入法、读屏、GPU 回退及 AppImage 另验 Wayland 与 X11，不能用 Ubuntu 工具任务代签。

用 `python3 -B scripts/preview-next-checks.py --sha "$COMMIT" --run-id "$RUN" --run-attempt "$ATTEMPT" --runs "$RUNS" --jobs "$JOBS"` 离线核对 Next 目标。两份文件分别包含同仓运行记录和最新尝试的完整作业。仅接受目标提交在 `main` 的可信推送，全项成功且身份和尝试一致。该命令不发布，也不替换现有发行门禁。

本分支的应用、媒体 SDK、插件 SDK 只在 `workflow_dispatch`、准确的发行标签和 `publish_release=true` 同时成立时请求交付。默认关闭。应用还需 `mode=release`、签名与公证材料齐全、受信主线检查成功。审批前核对本次生成的实际文件清单与摘要。另一次手动运行会重新构建，不能沿用之前的批准。

发布作业从本次候选下载原件并重算摘要，重查标签和[环境审批历史](https://docs.github.com/en/rest/actions/workflow-runs#get-the-review-history-for-a-workflow-run)。目前要求首次尝试、对应环境、唯一明确通过记录，审批人为不同于发起人的用户。缺记录、身份不符、重新运行或文件变化均阻断。审批人另查产品授权、实际作者与操作人分离、实装、撤销和退回路径。脚本不能证明上述业务事实。远端环境限制、审批人配置、令牌权限和真实写入效果仍待核实。按 [M5-1g](ACCEPTANCE.md#m5-1g) 在隔离环境演练。

| 情况 | 处理 |
| --- | --- |
| PR、合并队列、手动、定时或重写分支结果 | 可诊断、测试或生成隔离候选，不取得稳定发布资格。 |
| 已授权的正式发行 | 绑定同仓 `main` 上的 `push`、目标 SHA、Checks 文件、运行 ID 和最新尝试。核对整次成功，目标清单中全部必需作业各一次成功。包括三桌面及相应材料，缺项禁止签收。 |
| 失败后重试 | 遵循 [AGENTS.md](../AGENTS.md) 在原运行重跑失败项。GitHub 可能只重跑失败项和依赖它的作业。按[指定尝试查询](https://docs.github.com/en/rest/actions/workflow-jobs#list-jobs-for-a-workflow-run-attempt)复核，不能拼接尝试或另开手动运行顶替。若最新尝试不完整，停止打标并报告缺项。下一个符合条件的主线提交可重新取证。 |
| 标签移动、目标摘要不符、少平台、缺少适用签名、许可或对应源码 | 阻止公开交付。更换文件须重新验收。相同版本和相同摘要可查证已完成，不同摘要不得覆盖。 |
| 媒体 SDK 变更 | PR 验证使用分支、关闭发布并产出候选锁。用 `python3 -B scripts/release/fetch-media-sdk.py validate --lock "$LOCK" --assets-dir "$ASSETS"` 离线复验配方与每个归档的字节。正式 SDK 资产另需授权与不可变标识。合入前验证锁对应的实物可取得，不能只验 JSON 格式。 |
| API 与插件 SDK | 分开记录版本、包内容、最低需求与发布资格。外部消费者测试要确认 Cargo 实际选用了待测版本和来源，另跑已发布原包、示例、授权和原地升级。 |

**媒体 SDK 取用规则。** 正常构建使用已批准的锁与校验过的实物。[取包脚本](../scripts/release/fetch-media-sdk.py)的普通下载只用已发布文件。`validate --assets-dir` 核对配方与字节。未发布候选走独立的离线入口。

```sh
python3 -B scripts/release/fetch-media-sdk.py consume-candidate \
  --candidate-dir "$RUNNER_TEMP/candidate" --digest "$DIGEST" \
  --target "$TARGET" --output "$RUNNER_TEMP/local-sdk"
```

强制源码作业上传的原件和汇总候选按 `github.run_attempt` 区分，缺少本次任一归档即停止。`DIGEST` 由 `needs.candidate.outputs.digest` 单独传入。核对归档、目标、内部清单、原生库架构与来源后才写入新目录。只取运行测试需要的文件，完整原件保留，禁止回源或填充正式缓存。`consume` 在 macOS 双架构和 Windows x64 上使用 `verify-media.py --ao null`。即使不发布也需验证，任一失败阻断发布。实际远端执行、Linux 和 Next 完整候选矩阵仍待验。

[M0-3c](ACCEPTANCE.md#m0-3c) 和 [M0-4d](ACCEPTANCE.md#m0-4d) 按实际运行结果验收候选路径。改配方时显式选择从源码构建，在同次无发布权限的运行内，按目标生成候选归档与候选锁。清空缓存后，先离线核对配方、目标、摘要及运行来源，再直接消费该归档进行原生构建和实播。错锁、错目标、混入其他运行、归档缺失或普通下载失败均须报告具体原因，不能静默换源。另行授权正式 SDK 交付后，合入前从正式入口重新下载，按候选锁逐份核对文件。

插件 SDK 使用[消费者和索引检查](../scripts/release/plugin_sdk.py)确认锁定依赖来源与归档摘要。M3-1b、M3-1c 和 M3-1g 用主仓外的独立工具、模板与校验器消费 API 和 SDK 不同版本的真实候选包，核对解析结果和来源，另跑旧版消费者。误用工作树、缓存旧包或版本错配必须检出。Cargo 从源码上传，申请身份前重新打包逐字节比较，发布后再核公开索引。API 已发、SDK 未发按[部分交付](RECOVERY.md#sdk插件与对应源码)处置。候选应用验包从 [Git 清单](../scripts/release/verify_payload.py)读取独立预期，干净环境复建另验。

[重跑说明](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs)和[并发语义](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#concurrency)决定哪些结果仍有效。PR 可取消已过期运行。不能只靠 `cancel-in-progress: false` 推断每次主线提交都取得了完整结果。发版时暂停并行合并，核对选中的运行与文件。

## 权限、资源和失败恢复

- 默认只读，写权限限具体作业与受信目标。外部 PR 不得使用发行凭据、部署身份或受信缓存写入口。元数据任务不执行外部代码。真实签名、发布、站点部署、标签与目录写入分别授权。受保护环境和短期身份按目标配置并验证。遵循 [GitHub Actions 安全建议](https://docs.github.com/en/actions/reference/security/secure-use)，外部动作固定完整提交，下载工具检查摘要，复合动作与调用者一起审查。
- 复用实际[缓存摘要脚本](../scripts/ci-deps-hash.py)与锁。缓存区分信任来源、系统、运行架构、目标、特性、工具链、外部依赖、补丁、媒体和生成输入。命中也要验证。缓存损坏或缺失时重新构建，不用缓存补齐缺失证据。PR 清理只能影响对应引用。
- 每个任务声明超时与并发策略。按等待时间、构建时长、命中率、占用和失败重试决定是否拆分或预热。长任务保留可复现的最小输入，重复故障进入维护清单。测试不稳定时保留原失败、责任范围和恢复条件，禁止长期静默忽略。
- 临时产物、脱敏失败样本、发行证据分开保留。短期附件可过期，正式清单、许可、来源证明和回退文件随对应版本保留。清理先列范围，保护当前和回退所需资料。结果不明时先核实，不能自动重复公开操作。

复核周检查时，为上文 `preview-next-checks.py` 的运行和作业参数加上 `--run-attempt N --schedule-review weekly.json --review-sha256 PIN`，尝试号只传一次。私有审查文件给出 `runs_sha256`、`jobs_sha256`、含 `default_branch` 的 `repository`、按尝试顺序记录 1 至 N−1 次 `{run, jobs}` 原响应的 `previous`、本次附件响应 `artifacts` 及缓存观察 `cache`。按“作业 ID.步骤号”为成功的缓存恢复步骤记录 `hit` 或 `miss`。`retained` 的每项给出 `role`（`evidence` 或 `rollback`）、`size`、`sha256`，从附件复制时加 `artifact_id`。副本置于同级 `retained/<sha256>`。离线诊断保留此前失败、耗时、排队和过期附件信息。来源和实物另行核实，定时运行不能用作发布资格。

## 仓库协作与维护

职责、认领与审批遵循[开源治理](COMMUNITY.md)。下表为目标边界，不代表远端已有对应账号或定时任务。

| 对象 | 自动化可以做 | 仍需人工确认 |
| --- | --- | --- |
| [反馈表单](../.github/ISSUE_TEMPLATE/bug.yml)、[建议](../.github/ISSUE_TEMPLATE/feature.yml)、[跟踪条目](../.github/ISSUE_TEMPLATE/plan.yml) | 校验字段、检查已登记标签、建议模块与关联任务、提示缺少复现材料 | 私密报告走[专用渠道](../SECURITY.md)。归属、优先级、转仓与关闭由维护者判断。禁止按长期无活动自动关闭。 |
| [PR](../.github/pull_request_template.md)与评审 | 提示标题、受影响的模块、文档、测试及实机缺口。对同一提交更新同一份报告，避免重复评论 | 按风险核对状态所有者、权限和数据，按 [贡献说明](../CONTRIBUTING.md) 区分关联与完成。自动任务不得伪造签收或代替作者说明。 |
| 依赖、工具链与许可证 | 定期检查 Rust、JS、Actions、原生库与模型的更新、来源和许可。按兼容范围分组提出差异及回退路径 | 引入新来源、升级 GPUI 或媒体库、改变锁或扩大授权需对应维护者评审。禁止未经授权自动合并。 |
| 插件生态与文档站 | 只读巡检报告失联、变更和过期项。另由受信作业按[发现规则](PLUGINS.md#社区发现与静态索引)自动展示合格条目 | 首次启用与变更收录策略须审批。审核、精选、撤销、变更维护者、部署及通知分别授权。缺原包或需要迁移却无法交接时继续阻断。可核实的原包已原样通过时，不因作者未回复而自动判失败。 |
| 远端治理设置 | 生成期望与实测差异、记录采集日期和验证者。缺权限时如实列为未知。 | 分支及标签规则、必需检查、审批、环境、安装的应用与写权限只在明确授权下变更。 |

### 远端核对清单

2026-12-29 只读核对时，`main` 的五项必需检查仍使用旧名称（`official-plugins`、`macos (macos-15)`、`macos (macos-15-intel)`、`windows-media / build`、`windows`）。`codex/iris-next` 上的 `Next` 作业通过后，仍须逐项核对合入条件。切换前由维护者在同一候选上对照新旧检查的来源、触发事件和职责，先验证替代检查实际执行并能阻止缺项合入，再切换规则并保留恢复清单。详细远端回执按[治理规范](GOVERNANCE.md)保留，检查名或分支变化后重新核实。下列事项仍待逐项验收。

- [ ] 对照默认分支、重写分支和发行标签，记录实际规则、允许的直接提交、合并方式、强推或删除限制、例外主体。核对版本提交与已批准的发布流程兼容。
- [ ] 核对必需检查准确名称、来源、PR 与队列事件、失效审批和合并后重新检查。用缺少必需项的样本确认不会被放行。
- [ ] 根据实际维护权限设置代码评审归属。关键目录覆盖契约、授权、资料、工作流与发行。未确认团队和候补维护者之前不写虚构的 CODEOWNERS。
- [ ] 核对 Actions 默认权限、外部贡献审批、受保护环境、发布身份、缓存及证据保留。使用模拟产物演练拒绝和回退，不能触发真实发布。
- [ ] 核对标签、表单、讨论区、私密安全报告、站点发布、独立插件仓库与主仓之间的跳转。记录不能访问的入口和替代联系路径。
- [ ] 对照机器人实际身份与授权，逐项验证允许的仓库、分支、操作、到期时间、审计回执和紧急停用。未授权时只生成本地草稿。

实际执行与验收分别进入 [M0](TASKS.md#m0)、[M3](TASKS.md#m3) 和 [M5](TASKS.md#m5)。

## 自动维护任务

首发先运行基础 CI、人工目录审核和真实支持包复验。M0-5、M3-3b/d/e 按需独立启用，关闭时没有自动认领、回复、合并或对外收录，保留人工接手。以下是目标分工，可共用调度工具，按职责隔离工作区和身份。无需六个常驻服务或指定模型。Agent 处理需理解上下文的判断，脚本和 GitHub Actions 负责可重放的校验与构建。最终资格由受信规则计算，不能由模型输出一段“同意”放行。

| 任务 | 首要触发和补查 | 输出与停止点 |
| --- | --- | --- |
| 反馈分类 | 公开 Issue 创建、评论、重开，定期补查未处理条目 | 建议标签、关联重复项、识别已有补丁。按[机器人授权](COMMUNITY.md#贡献与授权)另行回复，其余只留草稿 |
| 缺陷修复 | 已认领且范围明确的缺陷或 CI 失败 | 保存旧版失败、新版通过、同类检查和修复分支。提交远端候选 PR 要有单独权限，不能自审 |
| 独立审查 | PR 创建、更新、重新就绪和基准变化 | 静态预审、试合并、按实际影响选择 CI，记录三份提交标识。按[风险分级](COMMUNITY.md#pr-审查和合并)决定等待人工或进入受控队列 |
| 生态维护 | 计划每 30 分钟发现仓库，每日核对上游变化和完整性 | 收集端只读，目录发布端只接收已校验索引。检查自身失灵也报告，重复故障合并记录 |
| 质量复盘 | 每晚补查上次成功位置之后的提交和运行 | 输出可复现问题与规范修改建议，按[复盘规则](COMMUNITY.md#复盘和改进)审查，禁止自行改门禁或验收状态 |
| 发行检查 | 候选产生、文件摘要或必需证据变化 | 汇总范围、版本、平台、兼容结果、变更说明与恢复材料。候选作业无打标、正式签名或公开发布权限 |

### 限额、去重与恢复

- 入队前按仓库、事件对象、动作和修订去重。先用确定性规则筛掉无变化、重复和机器人自身回声。定时补查和事件处理复用相同记录。执行前核对当前认领和最新提交，取消过时候选。网络中断后先查写入回执，不重复评论、开单或发布。
- 启用前为每类任务配置并发上限、单次超时、重试次数、模型用量和周期费用上限，记录实际耗时与用量。预算缺失或耗尽时停止自动消耗，保留待处理项。可选分析可以延后，必需检查缺失仍阻止合入。
- 按任务记录最近成功时间、处理位置和连续失败次数。达到设定阈值、身份异常或撤权时暂停受影响的写入。由独立检查发现漏跑、运行超时和巡检故障，合并告警。保留脱敏输入摘要、失败原因、未完成项与责任人。
- 维护者可随时暂停队列和撤销授权。定位问题后在无写权限环境重放，验证旧任务不会再次生效，核对已完成动作与剩余预算，再按批准范围恢复。未恢复的任务仍可人工接手。
