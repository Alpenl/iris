# Magpie 的社区发行与自动维护

2026-12-29 核对 [Magpie 本体](https://github.com/yetone/magpie/tree/17bf8e5ada3f059c21c0cf090eff81261860bf4a)与[插件仓库](https://github.com/magpie-community/plugins/tree/9bcdbff56f6334c1b53bc1e1d0a14c25b0e968a1)。本文保留 Iris Next 的设计依据。执行时查[开源治理与自动维护](../COMMUNITY.md)和[工程索引](../README.md)。

## 插件发现和发行责任

- **发行归属。** 一次权利方下架请求促使团队在 [12 月 18 日移出 81 个外部条目](https://github.com/magpie-community/plugins/issues/2727)。团队目录只保留自己维护的包。第三方仍可在作者仓库添加 GitHub Topic `magpie-plugin` 进入发现列表，已安装的副本保留。[OpenViking 作者](https://github.com/magpie-community/plugins/issues/2727#issuecomment-7905961994)确认子目录支持恢复了展示。
- **漏收与恢复。** [定时任务](https://github.com/magpie-community/plugins/blob/9bcdbff56f6334c1b53bc1e1d0a14c25b0e968a1/.github/workflows/tagged.yml#L1-L17)计划每半小时生成一次静态索引。按星数排序遇到搜索上限后，尚无 Star 的新仓库曾被遗漏。[修复记录](https://github.com/magpie-community/plugins/issues/2737#issuecomment-7859839321)按星数和创建时间分片、去重，部分失败时保留旧记录。
- **Iris 取舍。** 用超过千个候选、无 Star 的新仓库和分片失败检验发现质量。按[插件规范](../PLUGINS.md#next-社区安装和兼容)分别核对来源、版本审核、精选与本机授权。索引异常不能触发卸载或恢复已撤销的信任。

## 哪些工作可以交给机器人

据 10 月的[作者分享](https://x.com/yetone/status/2109855710444237018)、[原帖存档](https://54321.versun.me/blog/tweet-2109862937808777252)和[截图解读](https://sona201.github.io/posts/magpie-ai-automation-workflow/)，当时三个 Claude Code 循环分别处理 GitHub 与 Discord、X 反馈和代码复盘。可直接核实的 [Actions 上游巡检](https://github.com/magpie-community/plugins/blob/9bcdbff56f6334c1b53bc1e1d0a14c25b0e968a1/.github/workflows/droid-models.yml#L1-L20)只负责报差异和自身故障，检查与写 Issue 分权。公开记录无法证明每次修复和合并都无人值守。

| 观察与证据 | Iris 取舍 |
| --- | --- |
| [主仓限制外部 PR 后](https://github.com/yetone/magpie/blob/17bf8e5ada3f059c21c0cf090eff81261860bf4a/LESSONS.md#L1877-L1891)，补丁转入 Issue。[一次 WebKit 修复](https://github.com/yetone/magpie/issues/11686#issuecomment-8119819056)说明缺少旧系统实测，[报告者随后确认](https://github.com/yetone/magpie/issues/11686#issuecomment-8173173475)。 | 保留开放 PR，优先审查已有补丁，保留署名。分列实测缺口和用户回访。 |
| [两个会话重复修复](https://github.com/yetone/magpie/blob/17bf8e5ada3f059c21c0cf090eff81261860bf4a/LESSONS.md#L1576-L1582)，[共享暂存区误带他人代码](https://github.com/yetone/magpie/blob/17bf8e5ada3f059c21c0cf090eff81261860bf4a/docs/code-standards.md#L301-L308)。 | 改动前认领，隔离工作树，接手前核实最新进度。 |
| [Ubuntu CI 暴露测试端口复用](https://github.com/yetone/magpie/commit/a2b26f5096300c6286b160928dc1dbac1cdcd5ba)，提交同步修正另外三个同类测试，说明分析依据及未重现的行为。 | 检查同类实现，分别记录从日志推断与实际重现的结论。 |
| [插件仓 PR #3038](https://github.com/magpie-community/plugins/pull/3038)合入，冲突的 [#3035](https://github.com/magpie-community/plugins/pull/3035#issuecomment-8126147699)保留作者后另行提交。 | 评估贡献要追踪实际提交。关闭 PR 也可能已采纳补丁，记录冲突处置和署名。 |
| [规范要求记录受审提交与试合并结果](https://github.com/yetone/magpie/blob/17bf8e5ada3f059c21c0cf090eff81261860bf4a/docs/code-standards.md#L170-L180)。[PR #1354](https://github.com/yetone/magpie/pull/1354#issuecomment-6165936194) 发布后仍因布局难读而回退。 | 独立复核候选、基准和实际合并结果。默认视觉与交互由人确认。 |
| [每夜复盘](https://github.com/yetone/magpie/blob/17bf8e5ada3f059c21c0cf090eff81261860bf4a/LESSONS.md#L4-L19)追踪返修和漏验，跨三个日期重现的教训升为规范。 | 保存触发条件和反例，能复现的缺陷优先补回归测试。严重问题首次出现即处理。 |
