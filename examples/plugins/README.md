# Plugin v2 examples

All examples target Iris Plugin Protocol v2 / ABI v2 and build into `.irisplugin` archives via `scripts/build-example-plugins.py`.

## Declarative Theme v2 + Safe Static SVG Icon Packs (zero Wasm)

These plugins declare `entry: null` and execute zero guest code:

- `cinema-ui` (`example.cinema-ui`): Dark amber Theme v2 palette with a bottom floating capsule dock (`dock_video`).
- `daylight-studio` (`example.daylight-studio`): Light-mode Theme v2 studio palette, minimal chrome (`titlebar`, `dock_video`, `dock_photo`), and 14 thin-stroke `viewBox="0 0 24 24"` safe static SVG icon overrides.
- `nordic-glass` (`example.nordic-glass`): Dark Nordic ice-blue Theme v2 palette, hidden-titlebar IINA-style frosted floating capsule (`dock_video`, `dock_audio`, `dock_fullscreen`), and 14 rounded `viewBox="0 0 24 24"` safe static SVG icon overrides.
- `pot-studio` (`example.pot-studio`): High-density dual-row desktop dock (`dock_video`, `dock_audio`) with embedded timeline row, core `action_button` (`jump_to_time` / `add_time_marker`), and 14 sharp geometric `viewBox="0 0 24 24"` safe static SVG icon overrides.

## Rust / `iris-plugin-sdk` Wasm Examples

- `watch-stats` (`example.watch-stats`, Cargo package `iris-example-watch-stats`): Per-window playback timer and telemetry sidebar using `WindowMap`, `StatusBadgeBuilder`, `SidebarBuilder`/`SectionBuilder`, v0.0.9 rich `PlaybackSnapshot` fields (`video_width`/`video_height`, `hwdec`, `tracks`, `ab_start`/`ab_end`, `subs_visible`, `sub_delay`, `fullscreen`), safe `HostCommand` actions, and deterministic `MockHost` unit tests. No persistence or network access.
- `virtual-audio` (`example.virtual-audio`, Cargo package `iris-example-virtual-audio`): Supplies deterministic 3-second WAV PCM audio via an isolated `RandomAccess` `StreamStore` (`ScopedBlob` context transfer, `PageBuilder`, `SourceEntryBuilder`, `StreamBuilder`) paired with a v0.0.9 sidebar demonstrating continuous `Widget::Slider` controls, `Widget::ListItem` optional `RemoteResource` thumbnails (offline placeholder without requesting `net_http`), and `MockHost` unit tests.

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
