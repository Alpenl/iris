# Iris Playback reference · 0.0.9

[English](en.md) · [简体中文](zh-Hans.md) · [0.0.3](../0.0.3/en.md) · [plugin.json](plugin.json)

example.notebook · 0.0.1 · API 0.0.9 · ABI 2

Use the locked iris-plugin-sdk 0.0.9. The examples cover the following public methods only.

[Rust](bindings.rs) · [TypeScript](bindings.d.ts) · [JSON](commands.json) · [Replay](../replay.rs)

- iris_plugin_sdk::ui::playback::seek_absolute(seconds: f64)
- iris_plugin_sdk::ui::playback::seek_relative(seconds: f64)
- iris_plugin_sdk::ui::playback::seek_percent(percent: f64)

Absolute and relative positions use seconds. The percentage command uses percent. All three require control_playback.

A request for 120 seconds does not confirm arrival. Subscribe to seeked. The [settled event](settled.json) reports 119.75 seconds for window 2. Preserve its generation and leave window 1 unchanged.

Probe optional operations with Init::supports. Ignore an [unknown event](optional.json). An unknown required permission prevents loading.

For SDK tasks, PendingOps::cancel closes a live handle once. After revocation use clear_revoked without another close.
