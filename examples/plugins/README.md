# Plugin v2 examples

> **Writing a plugin? Start in the [`iris-plugins`](https://github.com/iris-plugins) organization, not here.**
> Use [iris-plugin-template](https://github.com/iris-plugins/iris-plugin-template) (Rust → Wasm) or
> [iris-theme-template](https://github.com/iris-plugins/iris-theme-template) (declarative theme), and the
> [plugin docs](https://iris-plugins.github.io/iris-website/en/plugins/overview/) ([中文](https://iris-plugins.github.io/iris-website/plugins/overview/)).
> Real plugins such as Bilibili, YouTube and Slate live there too.
>
> The plugins below stay in this repository as host regression fixtures: CI builds them, `crates/iris-plugin-host/tests/plugin_v2_examples.rs`
> drives the two Wasm examples end to end, and the theme tests parse the five theme manifests. They are not listed in the community directory.
> `examples/registry.json` is the community directory that Iris `<= v0.0.26` still fetches from this path; keep it at `schema_version: 1`.

All examples target Iris Plugin Protocol v2 / ABI v2 and build into `.irisplugin` archives via `scripts/build-example-plugins.py`.

## Declarative Theme v2 + Shell & Safe Static SVG Icon Packs (zero Wasm)

These plugins declare `entry: null` and execute zero guest code:

- `slate-minimal` (`example.slate-minimal`): Borderless dark slate Theme v2 showcase demonstrating `ChromeStyle::Minimal` (`preferred_chrome_style: "minimal"`) and declarative `UiShellSpec` (`titlebar: "hidden"`, `dock: "bottom_hover"`, `hide_dividers: true`, `sidebar_entries: "bottom"`, `viewport_drag_window: true`, `dock_margin: 0.0`), `corner_radius: 0.0`, `accent_text`, and zero-divider transparent border tokens (`#00000000`).
- `cinema-ui` (`example.cinema-ui`): Dark amber Theme v2 palette with a translucent bottom floating capsule dock (`preferred_chrome_style: "floating"`).
- `daylight-studio` (`example.daylight-studio`): Light-mode Theme v2 studio palette (`preferred_chrome_style: "standard"`) and 14 thin-stroke `viewBox="0 0 24 24"` safe static SVG icon overrides.
- `nordic-glass` (`example.nordic-glass`): Dark Nordic ice-blue Theme v2 palette, frosted floating capsule (`preferred_chrome_style: "floating"`), and 14 rounded `viewBox="0 0 24 24"` safe static SVG icon overrides.
- `pot-studio` (`example.pot-studio`): High-density dual-row desktop dock (`preferred_chrome_style: "dual_row"`) and 14 sharp geometric `viewBox="0 0 24 24"` safe static SVG icon overrides.

## Rust / `iris-plugin-sdk` Wasm Examples

- `watch-stats` (`example.watch-stats`, Cargo package `iris-example-watch-stats`): Per-window playback timer, telemetry sidebar, and optional vector HUD using `WindowMap`, `Init::has_feature` feature-flag probing & safe degradation, opt-in `subscribe_events` (`workspace_changed`, `media_closed`, `media_ended`, `seeked`), `settings_command_id` (opening a sized `ModalBuilder`), `StatusBadgeBuilder`, `SidebarBuilder`/`SectionBuilder` with additive `Widget::{Row, Badge}` and collapsible sections, `OverlayBuilder` with `OverlayNode::{Circle, Polyline}`, rich `PlaybackSnapshot` fields, safe `HostCommand` actions (`SetPaused`, `ShowOsd`, user-initiated `CopyToClipboard`), and deterministic `MockHost` unit tests. No persistence or network access.
- `virtual-audio` (`example.virtual-audio`, Cargo package `iris-example-virtual-audio`): Supplies deterministic 3-second WAV PCM audio via an isolated `RandomAccess` `StreamStore` (`ScopedBlob` context transfer, `PageBuilder`, `SourceEntryBuilder`, `StreamBuilder`) paired with a declarative sidebar demonstrating continuous `Widget::Slider` controls, `Widget::ListItem` optional `RemoteResource` thumbnails (offline placeholder without requesting `net_http`), `SourceEntry.badge`/`actions` (`SourceEntryAction`), `OpenSourceEntry`, `QueueAdd`, inline UTF-8 `EnhancementResource::Blob` WebVTT subtitle attachment (`AttachSubtitle`), and deterministic `MockHost` unit tests.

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
