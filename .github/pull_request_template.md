<!-- 标题用 Conventional Commits：`fix(player): …`、`feat(ui): …`。合并时会作为提交信息。 -->

关联：Fixes #

## 改了什么，为什么

<!-- 对应哪个用户问题或具体风险。纯结构调整请先过 AGENTS.md 第 1 节的“三问”。 -->

<!-- 从用户操作写起。哪个入口改哪个对象，哪些媒体、窗口、偏好或草稿必须保持原样？异步操作说明谁还可以接收迟到结果。 -->

## 验证

<!-- 写明基线和候选版本、复现输入、原失败与修复结果，再核对下一次输入、取消、失败重试或重启。附测试名、实机记录或 CI 链接。 -->
<!-- 多个改动共用焦点、隐私、队列或同一偏好时，写出共享状态，在最终整合树验证一次组合操作。最短路径见 docs/TESTING.md 开头。 -->

| 平台 | 状态 |
|---|---|
| macOS Apple 芯片 | 实测 / 仅 CI / 未验证 |
| macOS Intel | 实测 / 仅 CI / 未验证 |
| Windows x64 | 实测 / 仅 CI / 未验证 |

## 检查清单

- [ ] `python3 -B scripts/check-project.py`、`cargo fmt --all -- --check`、`cargo test --locked --workspace`、clippy 已通过（见 AGENTS.md 第 3 节）
- [ ] 改了 `iris-api`、`iris-plugin-sdk` 或官方插件：已运行 `scripts/build-official-plugins.py` 并更新 `Resources/Plugins/`
- [ ] 改了会进入 `iris-api` / `iris-plugin-sdk` 发布包的内容：已升对应 crate 版本
- [ ] 改了用户可见行为：已更新 `CHANGELOG.md` 或相关文档
