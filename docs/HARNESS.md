# Iris 开发与 Agent Harness

本地 Harness 把任务、环境、复现、测试和证据连起来。开发者和 Agent 读取同一份[行为](FEATURES.md)、[依赖](TASKS.md#开工与签收)与[验收](ACCEPTANCE.md)记录。命令不改变签收状态，不授予远程权限。关闭机器人、移除 Skills 或在没有 AI 的机器上，仍应能运行同等检查。普通播放器不加载这套工具。

## 当前可运行的入口

在仓库根执行。示例的编号可替换，输出的 JSON 可作为新会话的任务上下文。查询不会认领任务、拉取远端或启动测试。

```sh
python3 -B scripts/dev.py task ready
python3 -B scripts/dev.py task F40
python3 -B scripts/dev.py task M3-2c
python3 -B scripts/dev.py doctor
python3 -B scripts/dev.py check --dry-run
```

1. `ready` 只列无未完成前置且尚未通过的任务，独立项单列标志，不代表已经授权。F 编号列出首次与复验任务。任务号返回同号的操作、预期、平台范围、关联功能与 V 场景、直接前置和其中的未完成项。引用来自[登记表解析器](../scripts/iris_tasks.py)。例如 [M3-2c](ACCEPTANCE.md#m3-2c) 同时关系到 F28 的文档和 F22 的混合投放。沿 `blocked_by` 可继续查上游，准备样本与签收条件分开。本次只签 `action` 和 `expected`，场景内的 `other_steps` 列出另需汇总的任务。
2. 按[工程索引](README.md)找到状态所有者，检查已有工作、工作树、工具链和授权。并行修改各用独立工作树。记录基准、固定输入和能在正确位置失败的反例。先复现，再改动，再用相同输入复测。保留第一次失败及同时通过的相邻正例。
3. 实际选测按[开发手册](DEVELOPMENT.md#选取检查)执行。`check --dry-run` 根据文件选择检查，首行显示 CI 分类，后续列出本机计划。空差异时保守选择完整 CI，选择重建官方包不表示本机已重建。单独列出本地已执行、CI 待跑、实机缺口、人工审查项和不能验证的原因。
4. 在最终整合树复核实际改动范围、反向依赖、证据和适用平台。已通过的单个补丁无法证明组合后通过。变更基准、候选、工具、契约、输入或环境后重验受影响项。自动化不得自批、自改金样或绕过审批。

已有 Git 检出却缺少 Git 命令时，按编号查询仍返回任务和影响范围，`history` 为 `unavailable`，`evidence` 为 `invalid`。此时就绪列表为空，摘要、回执与登记均不能通过。恢复工具后重新核实工作树。

## 证据摘要

`dev.py report --format json` 汇总旧版记录，返回成功时仍可能全部为 `not_run`。例如需要旧版双窗实测时加 `--require-behavior`。旧版记录只用于对照，不能作为 Next 验收结果。

当前可对**单个任务的摘要**作结构复核。使用独立确认的完整基准提交号。把候选代码提交到隔离工作树，证据放在仓库外或被忽略的临时产物目录。摘要使用 UTF-8 JSON，拒绝重复键和非标准数值。检查前后保留实际输入和输出。

```sh
python3 -B scripts/dev.py task M3-2c --base "$BASE_SHA" --verify "$SUMMARY_JSON"
```

| 字段 | 来源与判断 |
| --- | --- |
| `schema`、`task` | 整数 `1`、精确任务号。F 编号仅用于查询。 |
| `base`、`revision`、`dirty` | 分别为事先选定的完整基准提交号、实测候选提交号和布尔值 `false`。本机也须为该候选的干净检出。 |
| `checks` | 非空数组。每项有唯一的 `id`、`status`、实际命中的整数 `matched` 和脱敏证据文件的小写十六进制 `sha256`。仅接受 `passed` 且命中大于零的记录。 |

查询结果的 `required_checks` 由验收范围派生，不写入提交的摘要。最低包含 `local` 和 `ci`。旧端增加两端，桌面增加 Windows、macOS 和两种 Linux 会话，发行再加 `release`。包、联机各增加 `package`、`service`。M0-6d 还须命中 `required_any_platform` 中至少一个真实风险环境。M3-2d 增加 Windows，M3-2h 同时要求包与全部桌面环境，M4-1b 在联机之外增加全部桌面环境。M3-2m 的 `webview-resolution` 必须逐项对照早期限制，给出阻碍已解决或实测无阻碍的证据。分项详情按验收表的环境、版本和目标逐一展开。

以下为通用任务的最小结构示意。尖括号表示待替换的真实记录，示意值不能通过验证。

```json
{
  "schema": 1,
  "task": "M0-4e",
  "base": "<基准完整提交号>",
  "revision": "<候选完整提交号>",
  "dirty": false,
  "checks": [
    {"id": "local", "status": "passed", "matched": 2, "sha256": "<本地记录摘要>"},
    {"id": "ci", "status": "passed", "matched": 2, "sha256": "<CI 记录摘要>"}
  ]
}
```

结果 `summary_valid` 仅表示摘要结构及所列范围通过检查。工具不访问摘要中的外部材料，不能证明哈希所指文件、实际命令、运行身份、权限和结果为真。前置未完成时可复核单项实验，签收仍被依赖表阻断。复核人对照[单次验收记录](ACCEPTANCE.md#单次验收记录模板)重算摘要并核实来源、每个平台、测试命中和人工结果。缺少必需证据、检查失败和不适用须分别保留，不拼接多次运行。

正式回执另用下面两个入口。第一条在干净的候选 C 或其纯登记后继上预检未通过的任务。检查公开字段、日期、异人标识、实物摘要格式、前置与同一候选的一致性。基准 B 必须等于 C 或是其祖先。缺前置时不能得到 `receipt_valid`。第二条在干净的登记提交 D 上检查已归档回执、基准对象、C 的祖先关系及逐字差异。可连续登记同一 C 的多项结果。历史不完整时补齐后重试。两者仍需人工复核，不能代签。

```sh
python3 -B scripts/dev.py task M0-4a --base "$BASE_SHA" --verify-receipt "$PUBLIC_JSON"
python3 -B scripts/dev.py task M0-4a --registration
```

### 一次演练，逐项登记

在干净完整检出上使用[登记工具](../scripts/iris_evidence.py)。普通开发、单项实验和未产生结论的测试不生成回执。合并采集的前提是同一运行、实物清单、独立复核人与复核批次，每个任务仍须有自己的成功摘要。下面以已复核的两个结果演示批次结构。文件路径相对批次文件，示意值不能作为结果。

```json
{
  "artifact": "manifest.json",
  "run_id": "<运行编号>",
  "performed_by": "<执行人编号>",
  "review_id": "<复核编号>",
  "reviewed_by": "<独立复核人编号>",
  "reviewed_on": "<YYYY-MM-DD>",
  "results": [{"summary": "M0-4a.json"}, {"summary": "M0-4e.json"}]
}
```

```sh
python3 -B scripts/dev.py evidence prepare "$BATCH_JSON" --out "$NEW_DIR_OUTSIDE_REPO"
python3 -B scripts/dev.py evidence audit
```

M5-1e、M5-2a、M5-2b、M5-2c 在批次的 `results` 条目另带私有 `delivery` 对象。路径相对批次。填写 `support`、`next_keys`、`next_keys_sha256`、`build`，随附包变化时另填 `publishers` 与 `publishers_sha256`。版本取自 `Cargo.toml`。前三项另需 `files`（完整投递目录）、`runs` 和 `jobs`（快照）。私有 `artifact` 顶层保留 `redelivery` 及 `next_checks`，后者对应 `next-candidate.json` 的 `checks`，含完整 `job_ids`、`run_id`、`run_attempt`、`head_sha` 和 `snapshot_consistent`。M5-2b 另需 `qualification` 和 `publication`。两份独立记录中的 `candidate_sha256` 绑定完整原始 `artifact` 文件。M5-2c 改给 `captures`，从 M5-2b 读取首链。私有字段不进入公开回执。身份、平台签名和线上事实仍须外部复核。

`summary` 指向本节上方的单项摘要，按需包含 `inputs` 或 `packages`。在相应的 `results` 条目另填 `baseline_sha256`、`pptx` 或 `enabled` 与 `support_sha256`。工具从清单文件计算实物摘要，按表填范围，计算覆盖摘要，核对同批次及已生效前置。不会自动填成功状态、命中数或审批人。任一不满足都不生成可登记批次。

`prepare` 只向新建的仓外目录写入两份拟议表格及新增的 `docs/records` 文件。人工复核逐项差异和受控原件，确认基准未移动后，在单独的登记提交应用这些文件。M5 四个候选阶段依次单独登记。用 `--registration` 检查这次登记，`audit` 在干净完整历史上复核全部生效登记。两者均不提交、不发布。

摘要、回执预检、登记、历史审计和草稿写出均在结束前复核开始时的干净提交。工作树或提交变化时保留原记录，重新检查候选。拒绝的登记不会部分修改在内存中使用的任务状态。审计按各阶段首次登记的历史顺序核对 M5-1e、M5-2a、M5-2b 与 M5-2c，倒序或同次补入不能由最终清单掩盖。

## 签收与重开

**试验、复核、登记分开。** 执行人固定基准 B、干净候选 C、命令、工具、输入摘要、环境、运行 ID 与尝试次数。核对 C 的源码树和实际受测文件。复核者独立重算摘要、核对真实身份和原始结果，不能由提交者、执行者或同一助手自批。受控原件登记责任人、访问方式与保留期。证据失效且无法复核时重开。可由不同 Agent 分别执行和复查，未参与提交与执行的维护者独立终审，公开回执的复核人指终审人。正式发布另需[异人审批](AUTOMATION.md#发布资格与重跑)。

- 仅在实际通过后将脱敏摘要按 UTF-8 字节的 SHA-256 存为 `docs/records/<任务号>/<64位小写摘要>.json`。同号结果首链相对 `docs/`，文件必须入 Git，不经重定向。登记用 `通过 [回执](records/任务号/摘要.json)`，后面按原顺序保留全部历史链接。旧记录保留原字节。公开字段限定为上述摘要字段、验收表的 `scope`、受测实物清单的 `artifact_sha256`、`run_id`、`review_id`、`performed_by`、`reviewed_by` 和 `reviewed_on`。日期用 YYYY-MM-DD。公开 ID 用字母或数字开头，后续可加点、短横线和下划线，最多 96 位。不得附原始日志、个人账号、凭据或自由文本。
- `checks` 的基本 ID 为 `local`、`ci`，另外按查询的 `required_checks` 填齐。单目标确实不适用时在原始记录注明理由、审批人、失效条件和替代路径。仍须实测该目标的能力探测、降级与恢复，以实际命中的通过用例计数。缺设备、跳过、未运行、作者失联不能代替。
- `local` 与 `ci` 各记实际运行的检查。人工和实机项目可由 CI 核对清单、输入和反例，不能把清单检查算作实机操作。每份 `artifact_sha256` 指向受控实物清单原始字节的 SHA-256。清单逐项关联文件及摘要、系统和 CPU 架构、安装形式、会话、场景、执行环境与原始证据引用。macOS 两架构和 Linux 两会话分列。包按来源、版本与宿主展开。服务按实际收发、撤销与到期展开。
- M0-1a/b/d 另含同一 `baseline_sha256`，指向旧版源码、实物与重放环境清单。M0-6e 另含负责人确认的 `pptx`，只能为 `included` 或 `deferred`。纳入时 M3-2h 要求 M3-2f 通过。改变决定须保留依据、重开并重新核对交付。M3-2j 另含 `inputs`，键为 `host`、`sdk`、`webdav`、`author_tools`、`public_reference`，值均为 SHA-256。
- M5-1e 及 M5-2a/b/c 共用同一组候选字段。四份回执分别记录实测和复核，候选身份必须一致。M5-1e 可提前演练，正式回执必须覆盖所有 M0–M4 桌面结果和实际启用的独立项。M5-2a 汇合前 88 项桌面工作。每一步按所需前置单独计算覆盖摘要。未交付、未开放的独立项保留待验，检查关闭边界，不得据签收记录自动打开功能。

| 候选字段 | 核对方法 |
| --- | --- |
| `revision` 和 `artifact_sha256` | 实测修订和同一份候选实物清单。新字节、变更范围或无法判断影响时重验，不要求早期任务都来自这个修订。 |
| `packages` | 七个 SHA-256，键为 `windows-x64-installer`、`windows-x64-zip`、`macos-arm64-dmg`、`macos-arm64-zip`、`macos-x64-dmg`、`macos-x64-zip`、`linux-x64-appimage`。公开入口重取后比较。 |
| `support_sha256` | 支持清单快照原始字节摘要。包含真实官方包、社区包的版本、来源和文件摘要，另列发现快照及实际开放状态。 |
| `enabled` | 按编号字典序排列的独立任务数组，无重复，未启用时写 `[]`。须已通过并包含所需独立前置。M0-6d 是调查证据，不可列为开关，启用 M3-2m 时自动计入调查。对照真实交付和后端开关，核对 PPTX 决定与附件开关。 |
| `coverage_sha256` | M5-1e 取 M0–M4 桌面 77 项。M5-2a 另取此前 88 项桌面结果，含 M5-1 全部 11 项。M5-2b 在这 88 项上加入 2a，2c 再加入 2b。每阶段均加 `enabled` 与所需调查，排除自身。对「任务号 → 首链相对路径」对象按键排序、无空格或换行的 UTF-8 JSON 求 SHA-256。用 [coverage_digest](../scripts/iris_tasks.py) 复算。重开、换回执或改变启用项会使旧结果失效。 |


- 签收回填产生后继提交 D。核实 C 是 D 的祖先，逐行复核 `git diff C D`。只有同号勾选、结果和对应回执变化且构建、发布及验收输入均未改变时，才可沿用 C 的结论。D 不能冒充 C。提交号、版本或代码参与重建时，新文件按实际提交重新取证。登记与发行资格分开核对。
- 发生反证先运行 `python3 -B scripts/dev.py task M2-1f` 等同号查询。`requires` 表示签收前置，`recheck_targets` 列出额外的直接复验对象。`affected_tasks` 合并两者的传递影响和候选复核，`affected_scenarios` 给出后继涉及的场景，再合并本项 `scenarios` 与实际依赖者。重开前置时在同一提交撤掉已完成后继的勾选，保留失败或待验状态与旧链接，记录原因、复验责任和恢复条件。复核有效性后按依赖序重新签收。依赖图无法表达的共享数据、实际开放项和跨仓消费者由人补查。
- 已归档回执损坏、丢失或与候选不符时，普通查询继续返回任务关系，`evidence` 为 `invalid`，就绪列表为空。预检、登记核对、签收和交付停止。历史回执仍核对同号路径、Git 跟踪与字节。普通查询只核对当前引用、字节和跟踪状态，`history` 标记 `local`、`shallow` 或 `unavailable`，`history_audited` 为假。正式登记和交付须在完整历史上通过 `evidence audit`。按[事故恢复](RECOVERY.md)保留原始线索。任务图本身解析失败时先对照有效历史恢复结构。
- 历史专检沿可达历史按拓扑顺序核对通过行的首链，包括合入前的分支登记，按生效时的提交重放 C 到登记提交的差异。整合时保留候选和纯登记提交的祖先关系，压缩或改写历史导致不可验证时先重新取证。后续普通改动不要求重做旧登记。曾经通过后重开的链接仍须保留，不可再次用作首链。误加且从未签收的孤立文件应撤销。
- 原件丢失先从受控归档和 Git 按摘要恢复。确实无法恢复时先独立审批撤回，重开本项与受影响结论，在本项历史位置用 `[事故](records/任务号/摘要.json)` 链接按同一目录和字节规则保存的事故 JSON。只含 `schema`（整数 1）、`task`、旧摘要 `lost_sha256`、`incident_id`、`review_id`、`reported_by`、`reviewed_by` 和 `reviewed_on`。编号与日期规则同回执，报告与复核须异人。旧摘要必须曾生效且已缺失，事故记录不能代替通过回执，后续须保留并重新实测。
- [最低覆盖清单](../scripts/fixtures/iris-next-acceptance.json)独立约束范围、首次与复验、关键前置和场景。不能从当前表自动刷新。脚本只验证结构、回执字节、引用与必要关系。真实身份、授权、归档可取性、运行顺序、例外合理性、C 到 D 的语义影响及整合树仍由复核人检查。

## 仓库 Skills

| 当前入口 | 何时使用 | 可交付结果 |
| --- | --- | --- |
| [iris-task](../.agents/skills/iris-task/SKILL.md) | 新任务、影响分析 | 编号、规范、依赖、验证范围与缺口 |
| [iris-fix](../.agents/skills/iris-fix/SKILL.md) | 缺陷复现和修复 | 失败输入、原因、最小修改、回归结果 |
| [iris-review](../.agents/skills/iris-review/SKILL.md) | 独立审查候选 | 结果复核、风险与未验证项 |
| [iris-handoff](../.agents/skills/iris-handoff/SKILL.md) | 中断、并行任务、移交 | 可续接的状态与下一步 |

[AGENTS.md](../AGENTS.md) 维护全局约束。Skills 只说明如何定位与使用现有工具，禁止另存审批规则和验收状态。后续随独立作者、契约演进、界面联验和性能复测，分别引入 `iris-plugin`、`iris-contract`、`iris-ui`、`iris-performance`。先证明有重复操作和相应的可执行工具，再增加入口。

## 交接与续接

交接记录使用任务号、工作树与分支、基准及候选提交、未提交差异归属、授权范围、已跑命令、实际状态、运行 ID、脱敏证据引用、阻断原因和下一步。长任务同时记录启动时刻和输入标识。不得写入凭据、私人路径、原始用户数据或远端令牌。临时进展留在本地，正式结果只回到同号验收行。

新会话先对照实际工作树和运行回执。PID 复用、基准变化、未知写入结果或并行编辑冲突时，先查证，不能重复发起副作用、终止陌生进程、覆盖他人修改或沿用旧结论。模拟 Agent、测试驱动和真实用户分别记录。外部协作遵守[贡献规则](COMMUNITY.md)。

准备 Git 和 Python 3.11 或更新版本，在仓库根运行[只读交接检查](../scripts/iris_handoff.py)。先列受测或整合工作树的根目录 `$CANDIDATE`，再用 `--tree` 逐个列出协作树 `$PEER`。`$BASE_TREE` 填入事先核实的共享暂存基线的完整 Git 树 ID。没有共享基线时，两次都省略 `--base`，各树以自己的 `HEAD^{tree}` 为准。`$SNAPSHOT` 指向所有受查树之外的新文件，仅在本地保管。

```sh
python3 -B scripts/check-project.py --python-unit-suite scripts/test_iris_handoff.py
python3 -B scripts/iris_handoff.py --task M0-4g --base "$BASE_TREE" \
  --tree "$CANDIDATE" --tree "$PEER" > "$SNAPSHOT"
python3 -B scripts/iris_handoff.py --task M0-4g --base "$BASE_TREE" \
  --tree "$CANDIDATE" --tree "$PEER" --tested "$SNAPSHOT"
```

- 验证时保存清单，续接时按相同任务和顺序回读。`staged` 列出基线到索引的差异，`working` 列出索引到磁盘的差异，另列未忽略的新文件和正常检出的 CRLF。检查同路径修改、不同 HEAD 或基线，以及 `comparison` 中的换树、漏树和源码变化。清单不能冻结并行编辑或证明测试成功。
- 有未完成的长测时，两次检查都带上 `--pending "$RUN_ID" "$PID"`，首次放在重定向前。仅查询点名的进程，关联第一棵树的身份、提交和输入。`observed` 只表示观察到启动时间，`unknown` 表示无法确认，`identity-mismatch` 表示身份或输入不符。回读时省略该参数不会查询旧 PID，仍保留 `check-result` 或原有的身份冲突。核对原始回执后另取新清单。
- 退出 0 表示未发现交接冲突，1 表示有重叠、差异或待核项（包括仍在运行），2 表示参数或现场无法核实。单测模拟多树元数据和进程，实际并行工作树、活动进程及最终整合树仍须分别复核。

### 在同一台机器认领和移交

两位执行者用同一份仓外私有 SQLite 文件 `$LEDGER`，各用独立干净的工作树和分支。下面的编号和匿名身份仅用于演练。`$GEN` 每次从最新回执的 `current.generation` 读取，`$PROGRESS` 和 `$TRANSFER` 是本地进度及交接记录各自的 SHA-256。交接前在接手树准备同一份已提交补丁。

```sh
python3 -B scripts/dev.py maintain claim --ledger "$LEDGER" --repo Alpenl/iris --issue 7 --actor worker-a --area player --tree "$CANDIDATE"
python3 -B scripts/dev.py maintain checkpoint --ledger "$LEDGER" --repo Alpenl/iris --issue 7 --actor worker-a --generation "$GEN" --tree "$CANDIDATE" --receipt "$PROGRESS" --stage handoff --file crates/iris-core/src/lib.rs
python3 -B scripts/dev.py maintain status --ledger "$LEDGER" --repo Alpenl/iris --issue 7
python3 -B scripts/dev.py maintain transfer --ledger "$LEDGER" --repo Alpenl/iris --issue 7 --actor worker-a --generation "$GEN" --tree "$CANDIDATE" --receipt "$TRANSFER" --to worker-b --peer "$PEER"
```

按认领基准到当前提交的完整差异逐个填 `--file`，包括删除项。进展用 `active`，长测用 `waiting --pending RUN PID`，另次核对原始结果后填 `--resolved RUN SHA256`。有未完成运行或未提交编辑时不能移交或登记 `delivered`。到达 `--hours` 约定的检查时间只提示核对，禁止抢占。交付后重开要显式加 `claim --after 交付代次`。账本保留匿名身份、提交、文件清单摘要和回执引用。仅协调使用同一账本的参与者，不限制本地 Git 操作，不认证人或外部权限，也不关闭问题。

## M0 目标与演练

主仓保留 Python 标准库入口 `python3 -B scripts/dev.py`。现有 doctor、task、check、test 和 evidence 共用同一入口。[交接核对](#交接与续接)单独运行，沿用同一份任务和证据记录。外部作者使用独立 Rust CLI。四个 Skill 只路由到同一套工具，未形成重复流程前不增加入口。

可共用一次演练的夹具、受控记录与失败现场。[M0-4e](ACCEPTANCE.md#m0-4e) 验证缺工具、零命中、空报告、基准或候选变化和缺平台。[M0-4f](ACCEPTANCE.md#m0-4f) 比较新克隆中有无 Agent 的执行结果。[M0-4g](ACCEPTANCE.md#m0-4g) 让无先前对话的会话接管中断长测，复核已有补丁、集成冲突、自批与替换金样。远端认领和合并权限仍由 M0-5 独立验收。 [M0-4i](ACCEPTANCE.md#m0-4i) 用同一现场模拟回填、回执失效和重开。每项独立复核。
