# iris-api

Wire protocol, manifest and capability types for [Iris](https://github.com/Alpenl/iris) Wasm plugins (protocol 2 / ABI 2). Only depends on `serde`: no GPUI, no libmpv.

Rust crate 0.3.0 exposes wire API 0.1.3. Use the minimum wire API required by your plugin in its manifest.

Plugin authors normally use [`iris-plugin-sdk`](https://crates.io/crates/iris-plugin-sdk), which re-exports this crate as `iris_plugin_sdk::api`.

The playback contract separates source row identity, playable media identity and playlist position. API 0.1.3 also adds optional media details, explicit start intent, timed text and host-rendered audio views. See the [playback guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_PLAYBACK.md).

Licensed under MIT or Apache-2.0, at your option.
