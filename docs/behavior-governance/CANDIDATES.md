# 从双窗反例生成隔离候选

[行为验收原则](OUTCOMES.md) · [双窗走查](../TESTING.md#双窗翻页与反向对照) · [候选工具](../../scripts/behavior_candidate.py)

只处理可丢弃的本地开发副本。先确认用户预期仍成立，再评审恢复旧行为是否合适。工具不构建、不启动程序、不修改工作树或索引、不提交。它只在临时目录试用自己生成的差异，绝不执行记录里的命令。

## 生成待评审的差异

1. 用同一平台、架构、构建模式和固定种子，在最后一次正确提交和当前失败提交各自的干净副本运行 `behavior_walk.py`。保留两份原始 JSON、同名 `.evidence.json` 和各自的程序。前者须通过正向操作和反向对照，后者须在独立进程重放从开场到首次偏差的全部操作，并在同一步复现相同画面偏差（`displayed-content`）。索引偏差与意外重载保留供定位。缺帧、超时、进程失败和空 `shortest` 都不能生成候选。
2. 以下为 Bash 示例。将 `$lab` 指向工作树外的实验目录，里面已有失败工作树 `bad`、两份走查和两个保留的程序。`proposal` 必须尚未创建。从可信工具所在仓库运行。

```bash
inputs=(--repo "$lab/bad" --out "$lab/proposal"
        --good "$lab/good.json" --good-binary "$lab/iris-good"
        --bad "$lab/bad.json" --bad-binary "$lab/iris-bad")
python3 -B scripts/behavior_candidate.py propose "${inputs[@]}"
```

工具重建四张合成图，核对程序和原始记录摘要，按种子重算动作、四角采样和反向对照。失败提交必须只有正确提交这一个父提交，检查脚本与当前工具一致。只允许 `apps/desktop/src/ui/` 下一个已有生产 Rust 文件的一处小差异，增删合计至多 16 行，补丁至多 4096 字节。遇到测试、调试属性或文件归属不明时保守停止。适用范围只覆盖工具能识别的简单源码变化，仍需人工检查行为和副作用。

## 独立验收

检查 `proposal/candidate.patch` 和 `proposal/proposal.json`。确认值得验证后，在从失败提交新开的另一份隔离工作树 `fix` 中仅应用该差异并提交一次。保留原失败工作树、原记录和程序。在干净候选上重新构建，使用同一个候选程序分别运行原种子和相邻种子。两份操作序列必须不同，例如原种子 18、相邻种子 17。两次都要完成反向对照。

```bash
python3 -B scripts/behavior_candidate.py verify "${inputs[@]}" \
  --candidate-repo "$lab/fix" --candidate-binary "$lab/iris-fix" \
  --candidate "$lab/fixed.json" --neighbor "$lab/neighbor.json"
```

复核会重读原始证据，逐字节比对重新生成的提案，检查候选提交只有失败提交这一个父提交且整棵源码树与已验证的还原结果相同。标准输出是 JSON。报告只投影固定字段，保留输入、环境、提交、二进制和记录摘要、反向对照及 `bad.failure`、`bad.shortest`。后者是有限重放中确认的最短序列。

| `status` | 退出码 | 可得结论 |
|---|---|---|
| `unconfirmed` | 2 | 未确认。归因不唯一时仍能从输出读取已核实的反例，不产生补丁。 |
| `review-required` | 0 | 差异可逆，待评审。尚未验证候选行为。 |
| `locally-verified` | 0 | 仅本机两个指定合成输入序列及其反向对照已通过。 |

本地回执能检查记录与保留文件的一致性，不能证明某个程序一定由指定源码构建。需在可信隔离环境构建和采集。局部验收不覆盖物理键鼠、其他平台、完整回归与发布条件。
