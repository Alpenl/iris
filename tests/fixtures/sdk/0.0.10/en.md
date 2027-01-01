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

## Run the JavaScript viewer

Use a new folder and synthetic UTF-8 text. Successful previews and tests print the page.

```sh
iris-cli create --template viewer pages.js
printf '1\nFirst line\n\n2\nSecond line\n' > sample.srt
iris-cli check pages.js
iris-cli dev --sample-file sample.srt pages.js
iris-cli test --sample-file sample.srt pages.js
iris-cli pack --out candidate pages.js
```

The generated `pages.js` contains this complete example.

```js
// @iris {"id":"demo.viewer","name":"Text viewer","permissions":["read_selected_resource"],"contributes":{"viewers":[{"id":"blocks","extensions":["srt"],"intents":["view"]}]}}
export function open(view) {
  const text = view.resource.readText({ maxBytes: 16384 });
  const blocks = text.trim().replace(/\r\n?/g, "\n").split(/\n[ \t]*\n+/)
    .filter(Boolean);
  return view.ui.list(blocks, (block) => view.ui.text(block));
}
```

Keep exactly one viewer. To match `BOOK#` without a suffix, replace `"extensions":["srt"]` with `"magic_hex":"424f4f4b23"`. Run `printf "BOOK#First" > sample` and `iris-cli preview --sample-file sample pages.js`. The prefix takes precedence over the suffix. Without `--sample-file` the CLI offers a two-block SRT sample. A watch session keeps its initial bytes.

Each `open(view)` gets a new read-only cursor. `view.resource.readText({maxBytes: 16384})` reads the next UTF-8 segment within a positive byte limit. Include the entire prefix on the first read. Read at least once and return plain text, `{title, body}` or a list of text elements. The host inserts a blank line between blocks. Keep the page within 32 KiB and the encoded reply within 64 KiB. The guest receives no path, network or account access.

The CLI emits `entry: "plugin.js"`, `viewer.experiment = 1` and the required `read_selected_resource` declaration. Use `iris-cli check` for that package. The Rust SDK manifest example expects `plugin.wasm` for viewers. To test a Wasm viewer use `cargo test --offline --locked --lib --tests` with `MockHost` in the Rust starter. CLI preview and test execute only script entries.
