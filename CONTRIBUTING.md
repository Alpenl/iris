# 参与贡献

谢谢你愿意帮 Iris 变得更好。这一页只说怎么参与；具体规则以下面链接的文档为准，这里不重复。

## 反馈问题

- 用 [新建 Issue](https://github.com/Alpenl/iris/issues/new/choose) 里的表单：问题反馈或功能建议。中文、英文都可以。
- 怎么用、还没想清楚的想法：到本仓库的 [Discussions](https://github.com/Alpenl/iris/discussions)（Q&A、Ideas）。
- 安全问题：不要公开提 issue，按 [SECURITY.md](SECURITY.md) 私下报告。
- 社区插件（哔哩哔哩、YouTube、主题等）的问题：到 [iris-plugins](https://github.com/iris-plugins) 下对应仓库；插件开发讨论到 [iris-plugins/.github 的 Discussions](https://github.com/iris-plugins/.github/discussions)。

## 提交代码

1. **先开 issue 再动手**，小的错别字和文档修正除外。先对齐方向，免得白写。
2. 想加新功能，先看能不能做成插件：见 [插件开发指南](docs/PLUGINS.md)。宿主只收插件做不了的能力。
3. 动手前读 [AGENTS.md](AGENTS.md)。它写给人也写给 AI：防过度抽象、分层红线、提交前验证清单都在里面。
4. PR 按模板填写，标题用 Conventional Commits（`fix(player): …`）。说明里写清楚哪些平台实测过、哪些没有验证。
5. 本机编译不了 GPUI 或链接不了 libmpv 没关系，以 GitHub Actions 的 macOS / Windows CI 为准。

第一次构建先用 `python3 -B scripts/dev.py doctor` 查看本机缺少的工具。用 `python3 -B scripts/dev.py check --base origin/main --dry-run` 预览当前分支和未提交改动的检查范围，移除 `--dry-run` 后执行。调试播放逻辑可先跑 `python3 -B scripts/dev.py test playback`。各命令的范围和验收报告见[本地开发与验收](docs/DEVELOPMENT.md)。

新增离线 Python 单测直接放在 `scripts/test_*.py`。单文件复跑、CI 选测和默认跳过的 Rust 用例如何验收，见[测试指南](docs/TESTING.md#提交前如何确认检查范围)。

## 深入了解

| 文档 | 内容 |
|---|---|
| [ARCHITECTURE.md](docs/ARCHITECTURE.md) | 分层与模块职责 |
| [DECISIONS.md](docs/DECISIONS.md) | 产品定位与历史否决项 |
| [PLUGINS.md](docs/PLUGINS.md) | 插件契约与沙箱 |
| [TESTING.md](docs/TESTING.md) | 测试策略与平台验证记录 |

除非你另有声明，按 Apache-2.0 定义有意提交给本项目的贡献，都按 `MIT OR Apache-2.0` 双许可发布，不附加其他条款。
