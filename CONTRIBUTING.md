# 参与贡献

在 `codex/iris-next` 分支参与桌面重写时，先看[工程文档](docs/README.md)与[开发约定](AGENTS.md)。提交时关联[任务编号](docs/TASKS.md)和[验收证据](docs/ACCEPTANCE.md)。下方旧版工具和发布行为只适用于对应基线。

谢谢你愿意帮 Iris 变得更好。这一页只说怎么参与；具体规则以下面链接的文档为准，这里不重复。参与讨论请遵守[行为准则](CODE_OF_CONDUCT.md)。

不写代码也能帮忙：在不同的显卡和系统上测试、回答 Discussions 里的问题、改进[文档网站](https://github.com/iris-plugins/iris-website)、做一个[主题](https://iris-plugins.github.io/iris-website/plugins/theme-quickstart/)。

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

### 容易合并的 PR

- 修复能稳定复现的问题，附上复现步骤和回归测试。
- 改进已有功能的细节：键盘操作、窄窗口、中英文案。
- 补上没测过的平台的实测结果。
- 一个 PR 只做一件事。顺手发现的其他问题另开 issue 或 PR。

界面改动请附改动前后的截图，动效或拖动类的改动附一小段录屏。

### 通常不会合并的 PR

| 内容 | 原因和替代做法 |
|---|---|
| 某个网站、网盘或协议的支持 | 放在插件里，见 [DECISIONS 1.1](docs/DECISIONS.md) |
| 只为整洁的大范围重构、为以后预留的抽象 | 没有对应的用户问题，见 [AGENTS.md 第 1 节](AGENTS.md) |
| 多轨剪辑、内嵌 Lua/JS 脚本、媒体库数据库、Linux 移植 | 目前不在产品范围内，见 [DECISIONS 1.5、1.7](docs/DECISIONS.md) |
| 引入第三方 GPUI 组件库，或单独升级 GPUI | 见 [DECISIONS 2.1、2.2](docs/DECISIONS.md) |
| 会修改用户媒体文件的功能 | Iris 对媒体只读，见 [DECISIONS 3.4](docs/DECISIONS.md) |

不确定属于哪一类，先开 issue 问一句。

### 使用 AI 工具

可以用 AI 写代码和文档，本项目自己也在用。提交的人要看懂并自己测试过改动，能回答评审里的问题，描述里只写实际做过的验证。没有人看过的批量生成 PR 会直接关闭。

### 检查

第一次构建先用 `python3 -B scripts/dev.py doctor` 查看本机缺少的工具。用 `python3 -B scripts/dev.py check --base origin/main --dry-run` 预览当前分支和未提交改动的检查范围，移除 `--dry-run` 后执行。调试播放逻辑可先跑 `python3 -B scripts/dev.py test playback`，调试看图和选片用 `python3 -B scripts/dev.py test photo`。各命令的范围和验收报告见[本地开发与验收](docs/DEVELOPMENT.md)。

新增离线 Python 单测直接放在 `scripts/test_*.py`。单文件复跑、CI 选测和默认跳过的 Rust 用例如何验收，见[测试指南](docs/TESTING.md#提交前如何确认检查范围)。

## 深入了解

| 文档 | 内容 |
|---|---|
| [ARCHITECTURE.md](docs/ARCHITECTURE.md) | 分层与模块职责 |
| [DECISIONS.md](docs/DECISIONS.md) | 产品定位与历史否决项 |
| [PLUGINS.md](docs/PLUGINS.md) | 插件契约与沙箱 |
| [TESTING.md](docs/TESTING.md) | 测试策略与平台验证记录 |

除非你另有声明，按 Apache-2.0 定义有意提交给本项目的贡献，都按 `MIT OR Apache-2.0` 双许可发布，不附加其他条款。
