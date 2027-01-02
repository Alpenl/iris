# 参与贡献

欢迎用中文或英文参与。请遵守[行为准则](CODE_OF_CONDUCT.md)。除了提交代码，也可以在不同显卡和系统上复现问题、回答使用疑问、改进[文档网站](https://github.com/iris-plugins/iris-website)或制作[主题](https://iris-plugins.github.io/iris-website/plugins/theme-quickstart/)。

## 反馈问题

- [提交问题或建议](https://github.com/Alpenl/iris/issues/new/choose)时写清操作、预期和实际结果。使用疑问或早期想法可先到 [Discussions](https://github.com/Alpenl/iris/discussions) 讨论。
- 公开提交前检查文字、截图和录屏。只贴必要的脱敏片段，不要上传私人媒体、凭据、完整日志或个人资料。安全问题请按 [SECURITY.md](SECURITY.md) 私下报告。
- 已确定是插件自身的问题，请从插件详情或发行页找到作者仓库。现有插件可查 [iris-plugins](https://github.com/iris-plugins)。宿主或跨插件问题欢迎在主仓反馈。插件开发讨论见 [iris-plugins/.github](https://github.com/iris-plugins/.github/discussions)。

## 参与桌面重写

目标分支为 `codex/iris-next`。先看[工程文档](docs/README.md)、[开发约定](AGENTS.md)和[产品范围](docs/PRODUCT.md)。当前可运行的基线面向 Windows 和 macOS。Linux、插件 JS 运行时和本地 SQLite 媒体库属于已确认的重写范围。实际进度见[验收表](docs/ACCEPTANCE.md)。

1. 除错别字和小型文档修正外，先找已有 Issue 或开单说明场景。网站、网盘和专业工作区优先通过[插件](docs/PLUGINS.md)交付。跨模块改动先明确状态归属和必须保持的行为。
2. 在[功能表](docs/FEATURES.md)查对应的 F 编号，按[任务书](docs/TASKS.md)找到同号验收行。例如 [M0-3b](docs/TASKS.md#m0-3b) 对应[选测验收](docs/ACCEPTANCE.md#m0-3b)。工程任务没有 F 编号时直接关联任务。
3. 一个 PR 聚焦一个问题，按[模板](.github/pull_request_template.md)写清复现输入、原有失败和修改后结果。标题使用 Conventional Commits，例如 `fix(player): 恢复暂停位置`。仍在进行的工作用 `Refs #N`，满足全部关闭条件后才用 `Fixes #N`。
4. 逐项说明 Windows、macOS、Linux 的实机结果、仅 CI 覆盖和未验证的环境。Linux 区分 Wayland 与 X11。界面改动附脱敏的前后截图，交互改动可附短录屏。缺少硬件时保留缺口，CI 通过不能代替读屏、输入法和画面合成实测。

主仓欢迎外部 PR。开始前读完相关讨论，查找认领记录和已有补丁。也可以在 Issue 留下可复现样本、修复分支或补丁链接。转用他人补丁请保留署名和来源。并行任务使用独立工作树。可以使用 AI 协助撰写和实现。提交人须理解并自行检查改动，能解释取舍，只记录实际做过的验证。评审、权限与交接见[开源治理](docs/COMMUNITY.md)。

## 发布独立插件

Iris Next 计划通过 GitHub 仓库 Topic `iris-plugin` 自动发现开源插件。作者在自己的仓库维护、签名和发行，无须逐项提交收录 PR。团队只为自己维护的插件发包。准备材料见[发现规则](docs/PLUGINS.md#社区发现与静态索引)，实际可用性见[验收记录](docs/ACCEPTANCE.md#m3-3d)。添加 Topic 不代表当前客户端已经收录。

## 本地检查

在仓库根目录用 `python3 -B scripts/dev.py doctor` 检查工具。运行 `python3 -B scripts/dev.py check --dry-run` 查看本地选测范围，移除 `--dry-run` 后执行。比较整个分支时用 `--base` 指定本地已有的目标分支基准。构建与专项测试见[开发手册](docs/DEVELOPMENT.md)，证据要求见[测试规范](docs/TESTING.md)。

改文档、任务表或验收回执后，按 `.github/workflows/documentation.yml` 运行全部五组离线文档/治理/证据检查及完整历史审计（浅检出不可替代 `evidence audit`）：

```sh
python3 -B scripts/check-project.py --python-unit-suite scripts/test_docs.py
python3 -B scripts/check-project.py --python-unit-suite scripts/test_iris_tasks.py
python3 -B scripts/check-project.py --python-unit-suite scripts/test_iris_governance.py
python3 -B scripts/check-project.py --python-unit-suite scripts/test_iris_evidence.py
python3 -B scripts/check-project.py --python-unit-suite scripts/test_user_docs.py
python3 -B scripts/dev.py evidence audit
git diff --cached --check
```

新增离线 Python 单测放在 `scripts/test_*.py`。文档归属与更新规则见[文档治理](docs/GOVERNANCE.md)，选测与工作流见[仓库自动化](docs/AUTOMATION.md)。

除非你另有声明，提交给本项目的贡献都按 [MIT](LICENSE-MIT) 许可发布，不附加其他条款，也不需要签署 CLA。
