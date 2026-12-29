# Iris 仓库自动化与 GitHub Actions

本文区分检出的配置、已接受的工程要求和待验证的仓库设置。比较基线为 [5288654a](https://github.com/Alpenl/iris/tree/5288654a)。本次新增只读文档检查，保留原有构建、签名与发布流程。变更以 Git 为依据，工作流执行看具体运行，远端规则看仓库设置。任一项都不能替代另两项。

## 当前工作流清单

| 文件 | 触发与实际作用 | 限制和下一步 |
| --- | --- | --- |
| [documentation.yml](../.github/workflows/documentation.yml) | PR、合并队列、`codex/iris-next` 与 `main` 的分支推送。只读检出，在 Ubuntu 运行 `docs-contract`。 | 新增。仅做[文档离线检查](GOVERNANCE.md#本地检查)，不依赖媒体环境，不写回或发布。远端是否要求此检查另行核实。 |
| [check.yml](../.github/workflows/check.yml) | `main` 推送、PR、手动、每周一 03:41 UTC。分类、官方插件、Wasm 样例、双架构 macOS、Windows 媒体和桌面，计划运行另查依赖公告。 | 只有 PR 按文件减量。Intel 在 PR 上占位，Ubuntu 运行工具不能证明 Linux 桌面。重写分支普通推送不会触发这份 Checks。 |
| [release-policy.yml](../.github/workflows/release-policy.yml) | 匹配路径的 PR 与 push、手动。actionlint、打包测试、媒体锁、依赖来源与许可检查。 | 运行时检查所有工作流，但路径列表未覆盖所有工作流及本地复合动作。下一版让所有相关变更都选中这些检查。 |
| [official-plugins-build.yml](../.github/workflows/official-plugins-build.yml) | 手动构建固定容器内的官方 Wasm 产物，供维护者核对。 | 生成候选包与 Checks 对已提交文件逐字节比对是两个步骤。不得自动修改嵌入文件。 |
| [media-sdk.yml](../.github/workflows/media-sdk.yml) | 被 Checks、媒体发行、应用发行和预热调用。按目标取受锁约束的库、测试运行库或从源码构建。 | 区分跳过、缓存命中和实际构建。平台配方、源码、构建环境和输出摘要一起记录。 |
| [media-sdk-release.yml](../.github/workflows/media-sdk-release.yml) | `media-sdk-v*` 标签或手动。源码构建、生成预编译锁，可写入预发布。 | **手动默认发布**。标签引用强制发布，已有资源可被覆盖。仅验证时选分支并显式关闭 `publish_release`。 |
| [plugin-sdk-publish.yml](../.github/workflows/plugin-sdk-publish.yml) | `plugin-sdk-v*` 标签或手动。核对并发布 API 与 SDK，使用 `crates-io` 环境和短期身份。 | **手动入口有实际发布能力**。基线要求两包版本相同。发布前需独立核对包内容、候选依赖及真实消费者。 |
| [release-build.yml](../.github/workflows/release-build.yml) | `v0.0.*` 标签或手动。解析版本、复核提交、编排媒体、官方包、编译、打包、验证与公开发布。 | 标签路径在平台凭据不全时可选 local 且仍请求发布。进入正式渠道之前须落实[发行规范](RELEASE.md)的签名及原样交付要求。 |
| [release-compile.yml](../.github/workflows/release-compile.yml) | 被应用发行与预热调用，按目标和特性编译 Rust 产物。 | 编译主机架构和目标架构分别记录。缓存不证明签名、安装或运行结果。 |
| [release-package.yml](../.github/workflows/release-package.yml) | 被应用发行调用，负责各平台产物、社区包验证与交付材料。 | 编译后仍要在目标架构验包，例如 ARM 上交叉编译的 Intel 应用。 |
| [release-cache-warm.yml](../.github/workflows/release-cache-warm.yml) | `main` 推送或手动，仅在主线检查缺失的目标缓存并按需预热。 | 不签名、不发布。与正式构建共享分组输入，缓存失效不得影响正确性。 |
| [cleanup-pr-caches.yml](../.github/workflows/cleanup-pr-caches.yml) | PR 关闭后尝试清理该 PR 合并引用的缓存，需要 Actions 写权限。 | 不检出 PR 代码。只按经校验的 PR 号、引用与缓存 ID 操作。无权限或已删除可能跳过，不能把绿色当作已清空。 |

[桌面探针复合动作](../.github/actions/photo-desktop/action.yml)由工作流调用。手动开启 `photo_desktop` 才覆盖其指定实窗情形。可用的图形会话、读屏和真实外设仍需独立证明。新增、改名或删除工作流时，同步本表、调用方、触发条件、必需检查和验证脚本。

## 本地与 CI 怎样选测

现有[分类器](../scripts/ci-changes.py)在 PR 合并结果上与第一父提交比较，要求两个父提交可用。重命名同时考虑删除与新增。本地使用 [dev.py](../scripts/dev.py) 检查索引、未暂存和未跟踪改动。带 `--base` 时还比较已提交差异。本地始终运行项目检查。GitHub 上原 Checks 对纯文档可以跳过主要步骤，独立文档作业给出明确结果。

| 代表性变更 | 基线判定 | 重写版要求 |
| --- | --- | --- |
| 只改任务、验收表或普通 Markdown | `docs_only` | 文档检查常开。索引、翻译及证据按[文档治理](GOVERNANCE.md)复核。 |
| README、变更记录、DECISIONS、TESTING、旧插件架构、已登记脚本或单测 | `scripts_only` | 同时运行消费这些文件的校验器与反例，不能因扩展名跳过。 |
| 模板、未知路径、普通 Rust 源码 | 可能触发完整平台构建 | 能证明仅影响模板时验表单与链接。源码按目标、特性、直接及反向依赖选测，范围不明全测。 |
| 构建输入、官方源包、分类器、Checks 自身 | 完整检查与官方包重建 | 迁入 `apps/`、`sdk/`、`contracts/`、`plugins/bundled/` 时同步选测与缓存输入。不能沿用只认识旧目录的列表。 |
| 公共契约、宿主权限、更新器、媒体配方、发行配置 | 依现行路径规则，部分只有脚本检查 | 受影响契约、全平台、旧资料、签名与升级、原样真实包按影响补齐。公共契约、正式候选或无法判定时全量。 |
| 重命名、无变更、浅检出缺基准、读取失败 | 无法可靠列出时走完整路径 | 明示原因。不能默认为无需测试，缺少应有结果的检查不得通过。 |

用 `python3 -B scripts/dev.py check --dry-run` 解释本地选择，用 `python3 -B scripts/ci-changes.py --base HEAD^ --head HEAD` 复查一笔已提交差异。完整命令见[开发手册](DEVELOPMENT.md)。今后将选测、构建矩阵和报告逐步交由同一套维护工具生成，迁移某条规则时删去重复实现。工作流负责任务依赖、平台、审批和产物，不在 YAML 中再实现一套业务判断。

### 目标检查和证据

1. **开发与 PR。** 快检先给出影响范围。PR 只运行只读验证，记录基准、候选、选中和排除的目标。保持稳定的汇总作业名，读取各任务结论及选测计划。仅计划明确排除的任务可跳过。失败、取消、缺平台、零命中和报告缺失不得成为通过。
2. **整合。** 重写分支需要可重放的三端整合运行。稳定发行只认目标提交在受信主线产生的记录。若使用合并队列，先为所有必需流程验证 [merge_group 事件](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#merge_group)，重新核对队列提交。避免把会因路径过滤整份跳过的流程设为[必需检查](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#onpushpull_requestpull_request_targetpathspaths-ignore)。
3. **夜间与周期任务。** 目标覆盖随机交错、资源泄漏、持续播放、实窗、网络模拟、可复现构建、第三方依赖及目录版本差异。现行 Checks 只有周任务。GitHub 的[定时任务](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#schedule)运行默认分支。重写分支未切换前，单独记录实际检出的提交与信任范围。外部依赖异常标记为缺证据，生成可复核报告，禁止自动发版。
4. **候选。** 正式文件按平台和摘要单独归档。CI 记录运行 ID、尝试次数、事件、工作流版本、提交、工具链、运行环境、选择理由、输入摘要、命令、退出状态、执行数量、跳过原因、实际结果和脱敏证据。按[性能](PERFORMANCE.md)及[测试规范](TESTING.md)复核，按[验收表](ACCEPTANCE.md)签收。

## 发布资格与重跑

[现行脚本](../scripts/release/check-release-gate.py)按仓库、工作流路径、提交和允许的事件查找一次运行，在该次最新尝试中检查五个名字各出现一次且成功。它也接受手动和定时事件，未单独核对运行分支和整次运行结论。外层发行流程还验证标签目标和提交在主线历史中。两层合起来仍不能证明已满足 Next 的主线推送要求。

| 情况 | 处理 |
| --- | --- |
| PR、合并队列、手动、定时或重写分支结果 | 可诊断、测试或生成隔离候选，不取得稳定发布资格。 |
| 已授权的正式发行 | 绑定同仓 `main` 上的 `push`、目标 SHA、Checks 文件、运行 ID 和最新尝试。核对整次成功，目标清单中全部必需作业各一次成功。包括三桌面及相应材料，缺项禁止签收。 |
| 失败后重试 | 遵循 [AGENTS.md](../AGENTS.md) 在原运行重跑失败项。GitHub 可能只重跑失败项和依赖它的作业。按[指定尝试查询](https://docs.github.com/en/rest/actions/workflow-jobs#list-jobs-for-a-workflow-run-attempt)复核，不能拼接尝试或另开手动运行顶替。若最新尝试不完整，停止打标并报告缺项。下一个符合条件的主线提交可重新取证。 |
| 标签移动、目标摘要不符、少平台、缺少适用签名、许可或对应源码 | 阻止公开交付。更换文件须重新验收。相同版本和相同摘要可查证已完成，不同摘要不得覆盖。 |
| 媒体 SDK 变更 | PR 验证使用分支、关闭发布并产出候选锁。正式 SDK 资产另需授权与不可变标识。合入前验证锁对应的实物可取得，不能只验 JSON 格式。 |
| API 与插件 SDK | 分开记录版本、包内容、最低需求与发布资格。外部消费者测试要确认 Cargo 实际选用了待测版本和来源，另跑已发布原包、示例、授权和原地升级。 |

[重跑说明](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs)和[并发语义](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#concurrency)决定哪些结果仍有效。PR 可取消已过期运行。不能只靠 `cancel-in-progress: false` 推断每次主线提交都取得了完整结果。发版时暂停并行合并，核对选中的运行与文件。

## 权限、资源和失败恢复

- 默认只读，写权限限具体作业与受信目标。外部 PR 不得使用发行凭据、部署身份或受信缓存写入口。元数据任务不执行外部代码。真实签名、发布、站点部署、标签与目录写入分别授权。受保护环境和短期身份按目标配置并验证。遵循 [GitHub Actions 安全建议](https://docs.github.com/en/actions/reference/security/secure-use)，外部动作固定完整提交，下载工具检查摘要，复合动作与调用者一起审查。
- 复用实际[缓存摘要脚本](../scripts/ci-deps-hash.py)与锁。缓存区分信任来源、系统、运行架构、目标、特性、工具链、外部依赖、补丁、媒体和生成输入。命中也要验证。缓存损坏或缺失时重新构建，不用缓存补齐缺失证据。PR 清理只能影响对应引用。
- 每个任务声明超时与并发策略。按等待时间、构建时长、命中率、占用和失败重试决定是否拆分或预热。长任务保留可复现的最小输入，重复故障进入维护清单。测试不稳定时保留原失败、责任范围和恢复条件，禁止长期静默忽略。
- 临时产物、脱敏失败样本、发行证据分开保留。短期附件可过期，正式清单、许可、来源证明和回退文件随对应版本保留。清理先列范围，保护当前和回退所需资料。结果不明时先核实，不能自动重复公开操作。

## 仓库协作与维护

| 对象 | 自动化可以做 | 仍需人工确认 |
| --- | --- | --- |
| [反馈表单](../.github/ISSUE_TEMPLATE/bug.yml)、[建议](../.github/ISSUE_TEMPLATE/feature.yml)、[跟踪条目](../.github/ISSUE_TEMPLATE/plan.yml) | 校验字段、检查已登记标签、建议模块与关联任务、提示缺少复现材料 | 私密报告走[专用渠道](../SECURITY.md)。归属、优先级、转仓与关闭由维护者判断。禁止按长期无活动自动关闭。 |
| [PR](../.github/pull_request_template.md)与评审 | 提示标题、受影响的模块、文档、测试及实机缺口。对同一提交更新同一份报告，避免重复评论 | 按风险核对状态所有者、权限和数据，按 [贡献说明](../CONTRIBUTING.md) 区分关联与完成。自动任务不得伪造签收或代替作者说明。 |
| 依赖、工具链与许可证 | 定期检查 Rust、JS、Actions、原生库与模型的更新、来源和许可。按兼容范围分组提出差异及回退路径 | 引入新来源、升级 GPUI 或媒体库、改变锁或扩大授权需对应维护者评审。禁止未经授权自动合并。 |
| 插件生态与文档站 | 只读比较目录、签名、摘要、兼容信息和教程版本，报告失联、变更和过期项 | 公开收录、撤销、变更维护者、发布及通知各有独立授权。维护者不能把失联登记为通过。 |
| 远端治理设置 | 生成期望与实测差异、记录采集日期和验证者。缺权限时如实列为未知。 | 分支及标签规则、必需检查、审批、环境、安装的应用与写权限只在明确授权下变更。 |

### 远端核对清单

以下项目在本次文档固化时均未核实。工作流文件或模板存在，不代表远端强制执行。

- [ ] 对照默认分支、重写分支和发行标签，记录实际规则、允许的直接提交、合并方式、强推或删除限制、例外主体。核对版本提交与已批准的发布流程兼容。
- [ ] 核对必需检查准确名称、来源、PR 与队列事件、失效审批和合并后重新检查。用缺少必需项的样本确认不会被放行。
- [ ] 根据实际维护权限设置代码评审归属。关键目录覆盖契约、授权、资料、工作流与发行。未确认团队和候补维护者之前不写虚构的 CODEOWNERS。
- [ ] 核对 Actions 默认权限、外部贡献审批、受保护环境、发布身份、缓存及证据保留。使用模拟产物演练拒绝和回退，不能触发真实发布。
- [ ] 核对标签、表单、讨论区、私密安全报告、站点发布、独立插件仓库与主仓之间的跳转。记录不能访问的入口和替代联系路径。

实际执行与验收分别进入 [M0](TASKS.md#m0)、[M3](TASKS.md#m3) 和 [M5](TASKS.md#m5)。
