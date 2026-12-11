# iris-plugin-sdk

Guest SDK for writing plugins for [Iris](https://github.com/Alpenl/iris), an mpv-based photo, video and audio player. Plugins are compiled to `wasm32-unknown-unknown` and run sandboxed inside Iris; they get only the capabilities the user approves.

The SDK gives you typed host events and commands, UI builders (status badges, sidebars, overlays, modals), per-window state, media source helpers, and a `MockHost` so unit tests run natively without Iris.

## Start

The quickest start is the template repository: open [iris-plugin-template](https://github.com/iris-plugins/iris-plugin-template) and click **Use this template**. Or add the dependency yourself:

```toml
[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
iris-plugin-sdk = "0.0.1"
```

Build with `cargo build --release --target wasm32-unknown-unknown`, then package `plugin.json` plus the module into an `.irisplugin` (the template ships `pack.py` for this).

## Versions

This crate tracks the Iris plugin interface version (`PLUGIN_API_VERSION`), not the Iris app version. Iris refuses plugins whose `api_version` it does not support, and says which side needs updating. See the [compatibility table](https://iris-plugins.github.io/iris-website/plugins/overview/).

Docs: [plugin guide](https://iris-plugins.github.io/iris-website/en/plugins/overview/) · [manifest reference](https://iris-plugins.github.io/iris-website/en/reference/manifest/) · [examples](https://github.com/Alpenl/iris/tree/main/examples/plugins)

Licensed under MIT or Apache-2.0, at your option.
