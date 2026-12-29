# Iris 播放定位参考 · 0.0.9

[English](en.md) · [简体中文](zh-Hans.md) · [0.0.3](../0.0.3/zh-Hans.md) · [plugin.json](plugin.json)

example.notebook · 0.0.1 · API 0.0.9 · ABI 2

使用锁定的 iris-plugin-sdk 0.0.9。本页只覆盖下列公开方法。

[Rust](bindings.rs) · [TypeScript](bindings.d.ts) · [JSON](commands.json) · [Replay](../replay.rs)

- iris_plugin_sdk::ui::playback::seek_absolute(seconds: f64)
- iris_plugin_sdk::ui::playback::seek_relative(seconds: f64)
- iris_plugin_sdk::ui::playback::seek_percent(percent: f64)

绝对定位和相对定位以秒计，百分比定位使用百分数。三者都需要 control_playback。

请求定位到 120 秒后，订阅 seeked 并等待确认。[落点事件](settled.json)给出窗口 2 的实际位置 119.75 秒。保留事件代次，不改变窗口 1。

先用 Init::supports 探测可选操作。遇到[未知事件](optional.json)可以忽略。声明未知必需权限时拒绝加载。

对于 SDK 异步任务，PendingOps::cancel 关闭活跃句柄一次。已撤销的句柄使用 clear_revoked 清理，不再关闭。
