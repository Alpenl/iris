# Plugin v2 examples

> **Writing a plugin? Start in the [`iris-plugins`](https://github.com/iris-plugins) organization, not here.**
> Use [iris-plugin-template](https://github.com/iris-plugins/iris-plugin-template) (Rust → Wasm) or
> [iris-theme-template](https://github.com/iris-plugins/iris-theme-template) (declarative theme), and the
> [plugin docs](https://iris-plugins.github.io/iris-website/en/plugins/overview/) ([中文](https://iris-plugins.github.io/iris-website/plugins/overview/)).
> Real plugins such as Bilibili, YouTube and Slate live there too.
>
> The plugins below stay in this repository as host regression fixtures: CI builds them, `crates/iris-plugin-host/tests/plugin_v2_examples.rs`
> drives the two Wasm examples end to end, and the theme tests parse the five theme manifests. They are not listed in the community directory.
> `examples/registry.json` is the repository reference sample for the community directory (`schema_version: 1`); every entry must declare `"api_version": "0.0.2"` matching `PLUGIN_API_VERSION`.

All examples target Iris Plugin Protocol v2 / ABI v2 (`api_version: "0.0.2"`) and build into `.irisplugin` archives via `scripts/build-example-plugins.py`.

## Declarative Theme v2 + Shell Hints & Safe Static SVG Icon Packs (zero Wasm)

These plugins declare `entry: null` and execute zero guest code:

- `slate-minimal` (`example.slate-minimal`): Borderless dark slate Theme v2 showcase demonstrating `UiShellSpec` appearance hints (`hide_dividers: true`, `dock_margin: 0.0`), `corner_radius: 0.0`, `accent_text`, zero-divider transparent border tokens (`#00000000`), and an orthogonal declarative `PresetLayoutSpec` (`theme: "self"`, `window_frame: "frameless"`, `dock_style: "standard"`, `fit_window_to_video: true`, `directory_open: false`).
- `cinema-ui` (`example.cinema-ui`): Dark amber Theme v2 palette with translucent bottom dock color tokens.
- `daylight-studio` (`example.daylight-studio`): Light-mode Theme v2 studio palette and 14 thin-stroke `viewBox="0 0 24 24"` safe static SVG icon overrides.
- `nordic-glass` (`example.nordic-glass`): Dark Nordic ice-blue Theme v2 palette, frosted translucent dock tokens, and 14 rounded `viewBox="0 0 24 24"` safe static SVG icon overrides.
- `pot-studio` (`example.pot-studio`): High-density compact dark Theme v2 palette and 14 sharp geometric `viewBox="0 0 24 24"` safe static SVG icon overrides.

## Rust / `iris-plugin-sdk` Wasm Examples

- `watch-stats` (`example.watch-stats`, Cargo package `iris-example-watch-stats`): Per-window playback timer, telemetry sidebar, and optional vector HUD using `WindowMap`, `Init::has_capability` permission checks, opt-in `subscribe_events` (`workspace_changed`, `media_closed`, `media_ended`, `seeked`), `settings_command_id` (opening a sized `ModalBuilder`), `StatusBadgeBuilder` (`SetStatuses`), `SidebarBuilder`/`SectionBuilder` with `Widget::{Row, Badge}` and collapsible sections, `OverlayBuilder` with `OverlayNode::{Circle, Polyline}`, rich `PlaybackSnapshot` fields, `SidebarTab::Browse`, safe `HostCommand` actions (`SetPaused`, `ShowOsd`, user-initiated `CopyToClipboard`), and deterministic `MockHost` unit tests. No persistence or network access.
- `virtual-audio` (`example.virtual-audio`, Cargo package `iris-example-virtual-audio`): Supplies deterministic 3-second WAV PCM audio via an isolated `RandomAccess` `StreamStore` (`ScopedBlob` context transfer, `PageBuilder`, `SourceEntryBuilder`, `StreamBuilder`, structured `source_error`) paired with a declarative sidebar demonstrating continuous `Widget::Slider` controls, `Widget::ListItem` optional `RemoteResource` thumbnails (offline placeholder without requesting `net_http`), `SourceEntry.badge`/`actions` (`SourceEntryAction`), `OpenSourceEntry`, `QueueAdd`, inline UTF-8 `EnhancementResource::Blob` WebVTT subtitle attachment (`AttachSubtitle`), and deterministic `MockHost` unit tests.

## Build & Install

```text
rustup target add wasm32-unknown-unknown
python3 -B scripts/build-example-plugins.py
```

Install any generated `target/plugin-v2/examples/*.irisplugin` archive through
Settings → Plugins → Install. Installation reviews and displays the requested
capabilities before activation. Copying a source folder into the plugin
directory does not execute it. Protocol 1 Python/stdio plugins are not supported.

Bundled official reference plugins (`crates/iris-plugin-guides` and
`crates/iris-plugin-webdav`) use the exact same public `iris-plugin-sdk` ABI v2
surface.
