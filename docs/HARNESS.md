# Iris 开发与 Agent Harness

本地 Harness 把任务、环境、复现、测试和证据连起来。开发者和 Agent 读取同一份[行为](FEATURES.md)、[依赖](TASKS.md#开工与签收)与[验收](ACCEPTANCE.md)记录。命令不改变签收状态，不授予远程权限。关闭机器人、移除 Skills 或在没有 AI 的机器上，仍应能运行同等检查。普通播放器不加载这套工具。

## 当前可运行的入口

在仓库根执行。示例的编号可替换，输出的 JSON 可作为新会话的任务上下文。查询不会认领任务、拉取远端或启动测试。

```sh
python3 -B scripts/dev.py task F40
python3 -B scripts/dev.py task M3-2c
python3 -B scripts/dev.py doctor
python3 -B scripts/dev.py check --dry-run
```

1. F 编号列出首次与复验任务。任务号返回同号的操作、预期、平台范围、关联功能与 V 场景、直接前置和其中的未完成项。引用来自[登记表解析器](../scripts/iris_tasks.py)。例如 [M3-2c](ACCEPTANCE.md#m3-2c) 同时关系到 F28 的文档和 F22 的混合投放。沿 `blocked_by` 可继续查上游，准备样本与签收条件分开。
2. 按[工程索引](README.md)找到状态所有者，检查已有工作、工作树、工具链和授权。并行修改各用独立工作树。记录基准、固定输入和能在正确位置失败的反例。先复现，再改动，再用相同输入复测。保留第一次失败及同时通过的相邻正例。
3. 实际选测按[开发手册](DEVELOPMENT.md#选取检查)执行。`check --dry-run` 根据文件选择检查，首行显示 CI 分类，后续列出本机计划。选择重建官方包不表示本机已重建。单独列出本地已执行、CI 待跑、实机缺口、人工审查项和不能验证的原因。
4. 在最终整合树复核实际改动范围、反向依赖、证据和适用平台。已通过的单个补丁无法证明组合后通过。变更基准、候选、工具、契约、输入或环境后重验受影响项。自动化不得自批、自改金样或绕过审批。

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

查询结果的 `required_checks` 由验收范围派生，不写入提交的摘要。最低包含 `local` 和 `ci`。旧端增加两端，桌面增加 Windows、macOS 和两种 Linux 会话，发行再加 `release`。包、联机各增加 `package`、`service`。分项详情按验收表的环境、版本和目标逐一展开。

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

## M0 目标与演练

目标入口为 `cargo xtask task <ID>`、`check --task <ID>`、`test --task <ID>`、`evidence <ID>` 和 `handoff <ID>`。由同一实现生成选测理由、未运行项和可移交记录，绑定工具版本、产物、样本与基准。核实确实执行过的测试和原始证据，再由独立人员判断签收。实现后取代上述对应的 Python 入口，避免两份规则长期并存。

[M0-4e](ACCEPTANCE.md#m0-4e) 验证缺工具、零命中、空报告、基准或候选变化和缺平台。[M0-4f](ACCEPTANCE.md#m0-4f) 比较新克隆中有无 Agent 的执行结果。[M0-4g](ACCEPTANCE.md#m0-4g) 让无先前对话的会话接管中断长测，复核已有补丁、集成冲突、自批与替换金样。远端认领和合并权限仍由 M0-5 独立验收。
