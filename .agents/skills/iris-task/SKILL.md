---
name: iris-task
description: 按 Iris Next 任务号或 F 编号定位规范、依赖、验收与选测范围。适合新接任务、查询缺口或判断开工条件。
---

# 定位 Iris Next 任务

从仓库根执行 `python3 -B scripts/dev.py task M3-2c`，把示例替换为实际编号。只有用户动作时，先在[功能表](../../../docs/FEATURES.md)按动作找 F 编号，再查首次和复验项。查询不触发认领或实施。

按返回的 `references`、`scenarios` 与[文档索引](../../../docs/README.md)定位状态所有者和约束。说明哪些前置未完成、哪些样本可先做。独立启用项不代表已交付。

涉及 M0 时按[旧端封存](../../../docs/DEVELOPMENT.md#旧端封存)核对四种身份。缺安装实物时只阻断真实消费它的验收。隔离验证先核对源码、应用身份、目录、凭据和锁。用 `task ready` 查就绪列表，独立调查与正式启用分开。按 `requires` 查签收前置，并沿 `recheck_targets` 与 `affected_tasks` 查询后继与场景，区分本项实测和复验需要的输入。

实施前明确可观察结果和失败样本。用 `python3 -B scripts/dev.py check --dry-run` 核对实际改动范围，明确哪些检查需要 CI、实机或人工复核。未知编号、旧资料缺失或证据不一致时按[本地流程](../../../docs/HARNESS.md)报告具体缺口。
