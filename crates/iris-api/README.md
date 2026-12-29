# iris-api

Wire protocol, manifest and capability types for [Iris](https://github.com/Alpenl/iris) Wasm plugins (protocol 2 / ABI 2). Only depends on `serde`: no GPUI, no libmpv.

Rust crate 0.0.10 exposes wire API 0.0.10. See the [panel and text area guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_PANELS.md) and the [Markdown notebook example](https://github.com/Alpenl/iris/tree/main/examples/plugins/study) alongside `examples/plugins/notes` and `examples/plugins/text-preview` in the same checkout. Use the minimum wire API required by your plugin in its manifest.

See the [content panel guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_CONTENT.md) for rich text, collection reads, scoped editor submissions and optional file uploads.

Plugin authors normally use [`iris-plugin-sdk`](https://crates.io/crates/iris-plugin-sdk), which re-exports this crate as `iris_plugin_sdk::api`.

The playback contract separates source row identity, playable media identity and playlist position. API 0.1.3 also adds optional media details, explicit start intent, timed text and host-rendered audio views. See the [playback guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_PLAYBACK.md).

## Experimental read-only viewer

API 0.0.10 adds one optional viewer contribution for a user-selected resource. Protocol and ABI remain 2. Hosts must support the experiment and obtain a separate grant for each opening. A content subscription or a panel grant gives no access to file bytes. Existing plugins can omit both the declaration and its new permission. Use `check_api_compatibility` to test API support across the historical 0.1 series.

To opt in, declare `api_version` 0.0.10, `entry` as `plugin.wasm`, the `read_selected_resource` permission and a `viewer` object with integer `experiment` set to 1. Supply at least one selector.

- `extensions` accepts up to 16 distinct suffixes. Write each as 1–16 lowercase ASCII letters or digits without the dot. Matching ignores ASCII case.
- `magic_hex` accepts an exact 1–32 byte prefix in lowercase hexadecimal. When present it must match, even if the extension matches. A file without an extension can match by prefix.

The host checks declarations without running guest code. On an approved opening or navigation it sends `HostEvent::ViewerInput` inside `HostEvent::Window`. The first block starts at zero and contains up to 1 MiB. Read the single-use `input.blob` through the SDK's `Host::take_blob` and check its length against `input.len`. The host owns the resource, revision and window lifetime. The input contains no path, URL, account or credentials. IDs, sizes and offsets use canonical decimal strings. Block length is a JSON integer.

Return exactly one `HostCommand::ViewerResult` in `Reply::Ok` with the current `request_id`. Use `ViewerResult::validate_for` to check the result against the input.

- `Read { offset, len }` requests a nonempty range of at most 1 MiB within the same resource. A continuation receives fresh request and Blob IDs. Across the entire action, including the first block, the limits are 8 reads and 4 MiB in total. Repeated bytes count again.
- `Display { title, text, locator, previous, next }` completes the action. Send a nonblank single-line title up to 128 UTF-8 bytes and nonblank literal text up to 32 KiB. Text may contain tabs and line feeds. Control and bidi formatting characters are otherwise rejected. The complete encoded message must fit 64 KiB.

Use distinct stable item keys for the current locator and any previous or next targets. Each key contains 1–128 ASCII letters, digits, dots, hyphens or underscores. A requested locator must match the displayed item exactly. If the input or requested item is unsupported, return `ErrorCode::Unsupported`. The host can reject a range, deny access, cancel work or discard stale results. Reopening requires a fresh selection and authorization. Never use a locator as an access token.

Licensed under MIT or Apache-2.0, at your option.
