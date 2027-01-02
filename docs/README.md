# Iris Next 工程文档

**桌面播放、资料管理和插件宿主正分批联测。** [本地视频与无头复验](TESTING.md#m0-本地复验)、[构建和隔离运行](DEVELOPMENT.md#当前检出的快速开始)与[验收状态](ACCEPTANCE.md)分开查阅。本目录是 `codex/iris-next` 分支的工程依据。对照提交为 [a0453e73](https://github.com/Alpenl/iris/tree/a0453e73)。此处规定 Windows、macOS 和 Linux 桌面重写版的目标。已发布版本的下载与用法见[中文说明](../README.zh-CN.md)或 [English README](../README.md)。

## 从一个用户动作开始

从仓库根运行 `python3 -B scripts/dev.py task F40` 或 `python3 -B scripts/dev.py task M3-2c`，可读取任务、复验、前置和场景。新会话从[本地 Harness 与 Skills](HARNESS.md)进入。

1. 在[产品范围](PRODUCT.md)了解关闭插件后仍应可用的功能、免费范围、首发包与非目标。在[功能表](FEATURES.md)按旧动作名、设置字段或用户任务检索。
2. 按 F 编号进入[任务清单](TASKS.md)，确认依赖、状态所有者和最先要通过的用例。每项的“验收”链接直达[验收表](ACCEPTANCE.md)同号记录。
3. 改动前读[开发入口](../AGENTS.md)和涉及的规范。先做可失败的测试，再实现。交付时记录实际证据和缺口。
4. 例如旧快捷键 `photo_compare` 属于 [F21](FEATURES.md#f21)，迁往挑片插件。核对 [M3-2b](ACCEPTANCE.md#m3-2b) 的迁移、冲突、拒装与停用情形，另验 [F19](FEATURES.md#f19) 的基础标记仍由本体提供。

| 主题 | 权威文件 | 维护边界 |
| --- | --- | --- |
| 文档与仓库维护 | [文档治理](GOVERNANCE.md) · [GitHub Actions 与仓库自动化](AUTOMATION.md) | 权威来源、历史资料、站点、触发条件、权限、远端设置及发布资格 |
| 开源治理与自动维护 | [协作规范](COMMUNITY.md) · [维护任务](AUTOMATION.md#自动维护任务) · [社区索引](PLUGINS.md#社区发现与静态索引) | 认领与交接、贡献者权限、机器人、代码审查、目录和复盘 |
| 设计依据 | [架构决定 0001](decisions/0001-iris-next.md) · [维护决定 0002](decisions/0002-open-source-maintenance.md) · [交付决定 0003](decisions/0003-delivery-boundaries.md) · [扩展与工程工具 0004](decisions/0004-extensibility-and-harness.md) · [变更与恢复 0005](decisions/0005-change-and-recovery.md) · [首发与减负 0006](decisions/0006-scope-and-verification.md) · [工程减负与执行顺序 0007](decisions/0007-execution-and-evidence.md) · [旧决策](DECISIONS.md) | 记录理由、被替代的历史限制和后续变更方式 |
| 外部经验 | [Magpie 的社区发行与自动维护](references/MAGPIE.md) | 保存来源、案例、适用边界与 Iris 取舍，不作为本仓运行证据 |
| 用户可见范围 | [产品](PRODUCT.md) · [功能与旧入口](FEATURES.md) | 按行为确定归属、首批名单和交付底线 |
| 工程结构 | [架构](ARCHITECTURE.md) | 包依赖、进程、窗口、状态、内容、存储、资源、任务和传输 |
| 桌面体验 | [界面与控件](UI-CONTROLS.md) | 主线视觉、键盘、输入法、原生合成、网页焦点与无障碍 |
| 扩展生态 | [插件与 SDK](PLUGINS.md) | 贡献、运行时、开发、服务、契约、目录、审核与安装 |
| 数据与安全 | [隐私](PRIVACY.md) | 权限、账号、同步、恢复、反馈、配额和留存 |
| 开发和自动检测 | [开发](DEVELOPMENT.md) · [测试](TESTING.md) · [性能](PERFORMANCE.md) | 可执行工具、目标流程、反例、证据与性能判定 |
| 本地协作与质量 | [Harness 与 Skills](HARNESS.md) · [检查与格式化](ENGINEERING.md) | 人和 Agent 共用的任务入口、交接、证据边界、工具分工与专用规则 |
| 交付 | [发行](RELEASE.md) · [macOS 签名](MACOS-SIGNING.md) · [暂停与恢复](RECOVERY.md) | 安装形式、锁定构建、签名、旧端交接与回退 |
| 实施与验证 | [任务](TASKS.md) · [验收](ACCEPTANCE.md) · [十个架构场景](ARCHITECTURE-ACCEPTANCE.md) | 谁先做什么、如何证明、哪些环境未验 |

## 使用基线和更新文档

变更后按[治理清单](GOVERNANCE.md#哪些改动需要同步)核对读者、版本和关联文档。新增 Markdown 先加入索引，用 [文档检查](GOVERNANCE.md#本地检查)验证本地引用、任务与证据。工作流调整同步[自动化清单](AUTOMATION.md#当前工作流清单)。

专题开头的 Next 规范指导重写。文中标明的基线章节、[历史讨论](DISCUSSIONS.md)、旧协议专题和历次实测用于定位已发布行为。遇到分歧先确认适用版本。目标命令与接口示意必须标明可用状态。历史证据不能转成新版签收。

范围改变时先更新决定和对应的 F 行，保留编号，增加可失败的验收场景。契约落地后由 `contracts/` 生成语言绑定、校验器和参考文档，教程使用能运行的源码。站点与生成文件引用同一份规范。对外说明按实际交付更新。服务内部代码、运维信息与凭据留在各自的受控环境。
