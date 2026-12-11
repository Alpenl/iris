# iris-api

Wire protocol, manifest and capability types for [Iris](https://github.com/Alpenl/iris) Wasm plugins (protocol 2 / ABI 2). Only depends on `serde`: no GPUI, no libmpv.

Plugin authors normally use [`iris-plugin-sdk`](https://crates.io/crates/iris-plugin-sdk), which re-exports this crate as `iris_plugin_sdk::api`.

Licensed under MIT or Apache-2.0, at your option.
