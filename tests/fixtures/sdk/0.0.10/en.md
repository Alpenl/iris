# Iris Selected resource viewer · 0.0.10

[English](en.md) · [简体中文](zh-Hans.md) · [0.0.9](../0.0.9/en.md) · [0.0.3](../0.0.3/en.md)

[plugin.json](plugin.json) · [Rust](bindings.rs) · [TypeScript](bindings.d.ts) · [Replay](../replay.rs)

## Experiment 1 · SDK 0.0.10

This candidate uses protocol 2 and ABI 2. A Wasm viewer needs API 0.0.10. Existing plugins can keep their original minimum without republishing. The 0.0.10 host accepts 0.0.3, 0.1.0 through 0.1.8, 0.0.9 and 0.0.10.

Declare viewer.experiment = 1 and read_selected_resource together. The host matches magic_hex before any suffix. Opening requires a fresh user grant. A match alone gives no access.

## Replay two lines

The SDK example displays both lines from one block, one line at a time. This replay requests a second block to exercise the read command.

1. Pass the [window event](viewer_input.json) to iris_plugin_sdk::viewer::dispatch. The host supplies the 12 bytes of `first\nsecond` in Blob 21. IDs, sizes and offsets use unsigned decimal strings. No path or credentials cross the boundary.
2. The [read result](viewer_read.json) asks for six bytes at offset 6. Reply once to request 11. For this exercise the host sends a second input with request 12, Blob 22, offset 6 and length 6. Keep the same window, generation and line-2 locator.
3. Return the [display result](viewer_display.json) for request 12. Only this reply commits plain text. Discard stale requests and partial output on cancellation or loss of permission.

One opening allows eight blocks and 4 MiB total, including the first block. Each block is at most 1 MiB and each control message at most 64 KiB. These offline samples cannot confirm a live grant.
