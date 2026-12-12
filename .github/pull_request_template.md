<!-- 标题用 Conventional Commits：`fix(player): …`、`feat(ui): …`。合并时会作为提交信息。 -->

关联：Fixes #

## 改了什么，为什么

<!-- 对应哪个用户问题或具体风险。纯结构调整请先过 AGENTS.md 第 1 节的“三问”。 -->

<!-- 按需说明入口、适用媒体、设置归属和其他窗口的行为。涉及异步或持久化时，说明切换后晚到的结果、保存失败或回退失败会怎样处理。 -->

## 验证

<!-- 写明能复现原问题的输入、预期与实测结果，附测试、实机步骤或 CI 链接。界面改动选最容易出错的字号、窗口宽度或键盘焦点组合。 -->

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
