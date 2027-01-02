# Plugin v2 examples

> **Writing a plugin? Start in the [`iris-plugins`](https://github.com/iris-plugins) organization, not here.**
> Use [iris-plugin-template](https://github.com/iris-plugins/iris-plugin-template) (Rust → Wasm) or
> [iris-theme-template](https://github.com/iris-plugins/iris-theme-template) (declarative theme), and the
> [plugin docs](https://iris-plugins.github.io/iris-website/en/plugins/overview/) ([中文](https://iris-plugins.github.io/iris-website/plugins/overview/)).
> Real plugins such as Bilibili, YouTube and Slate live there too.
>
> The plugins below stay in this repository as host regression fixtures: `crates/iris-plugin-host/tests/bundled_runtime.rs`
> validates all 21+ example manifests and the four documented combinations with zero pre-authorization, each Wasm example crate
> runs deterministic `MockHost` unit tests via `cargo test --locked -p iris-example-*`, and `scripts/build-example-plugins.py`
> compiles and packs the `.irisplugin` archives for installation tests. They are not listed in the community directory.
> `examples/registry.json` is the repository reference sample for the community directory (`schema_version: 2`); every entry must declare an `api_version` compatible with `PLUGIN_API_VERSION` (`0.0.10`, e.g. `0.0.3` or `0.0.9`).

The local `minutes` example records playback timestamps. Install `study` separately to append those timestamps after host approval. The companion repository names used by the examples are illustrative. For offline checks, deselect downloads and install the local archives. The `virtual-audio` workbench includes 16 seasons, a 1,000-episode season and a deliberately missing episode 57 in season 1.

[Study notebook](../../docs/PLUGIN_STUDY.md) combines Markdown, linked frames, subtitle excerpts and opt-in audio transcription. The optional local English service runs separately from the Wasm archive.

All examples target Iris Plugin Protocol v2 / ABI v2 (`api_version: "0.0.9"`, compatible with host `PLUGIN_API_VERSION = "0.0.10"`) and build into `.irisplugin` archives (including every `assets/**` file) via `scripts/build-example-plugins.py`.

## Dockable panels and multiline text

Build the examples, install [Notes](notes/src/lib.rs) and [Text preview](text-preview/src/lib.rs), then search the command palette for `notes` or `text-preview`. Notes saves a local document on submission and shows a separate multiline form. Text preview demonstrates a read-only sidebar, appending text to a panel, and revising the last paragraph. The [author guide](../../docs/PLUGIN_PANELS.md) covers permissions, revisions, and layout. Run `python3 -B scripts/test-panel-windows.py` with a devtools build for the native window regression.

## Reading and editing alongside playback

Start [content-reader](content-reader/src/lib.rs), [video-discussion](video-discussion/src/lib.rs) or [notebook](notebook/src/lib.rs). Open [reading-layout](reading-layout/assets/main.json) and choose the provider in the right pane. The discussion examples use an offline [mock service](shared/mock.rs). The notebook uses private plugin storage when a media identity is available. See the [author guide](../../docs/PLUGIN_CONTENT.md) for permissions, failure cases and the test matrix.

## Composing workbench tools

Build the examples once, then install `example.deep-cinema.irisplugin` or `example.skyline.irisplugin` on its own. Both render a `media.tools` slot with no guest code. Deep Cinema places it in the bottom bar and Skyline places it above the video. Install `example.watch-stats.irisplugin` separately and start the tool in the current window. Reset, then turn the HUD on and off before leaving the workbench. Inspect the [component view](watch-stats/assets/watch-tools.json), [guest](watch-stats/src/lib.rs) and [author guide](../../docs/PLUGIN_COMPONENTS.md).

## Declarative Workbenches

- `amber-dial` (`example.amber-dial`, zero Wasm, zero permissions): circular turntable workbench. A responsive `flow` (`compact_below: 560`) holds a 240×240 `canvas` with a host-clocked `svg_decor` groove ring (`effective_playback_time`, 4 s period), a `region` named `marks` with static fallback ticks, a 270° `range` arc bound to `playback.position` (`seek_absolute`, `step: 5`, `hit_width: 28`), and a circular `toggle_playback` button with a packaged `assets/play.svg` icon. The [side column](amber-dial/assets/player.json) shows the title, position, duration and playback state. Previous, Next, mode and mute buttons use host actions. Its `playback.volume` bar uses `set_volume` with a step of five percentage points. The lyrics button opens the `lyrics` auxiliary window (`assets/lyrics.json`, `lyrics.current_line`). Strings come from `zh-Hans` / `en` / `ja` locale catalogs.
- `amber-dial-marks` (`example.amber-dial-marks`, Cargo package `iris-example-amber-dial-marks`, permission `read_chapters`): a simpler version of the dial with an optional Wasm enhancement that answers only `WorkbenchRegionRequest` for `marks` with sorted, non-interactive `DecorNode::Line` chapter ticks (`SetWorkbenchRegion`). It never reacts to `Tick`; chapters come from `PlaybackSnapshot.chapters`.
- `playback-desk` (`example.playback-desk`, `api_version: "0.0.9"`, zero Wasm and zero permissions) uses the native queue, version and mode menus, bilingual timed text, an auxiliary reader and optional audio analysis. Install `example.virtual-audio` as its offline source. Select the first entry, play the whole group, then queue the third entry to interrupt the group once. The 8 kHz fixture supports channel levels. Use a supported track at 12 kHz or higher for the six-band display. See the [playback contract](../../docs/PLUGIN_PLAYBACK.md).

- `deep-cinema` (`example.deep-cinema`, zero Wasm, zero permissions): multi-page cinema. `pages` (`start: home`) with a `media.sources` list → `browse_source`, a virtualized `source.entries` poster `grid` (`min_column_width: 180`, `gap: 12`, `prefetch_rows: 1`) → `open_entry`, a detail page (`selection.name`, `play_entry`, `entry_actions`) and a player page with one `viewport`, responsive controls (transport / subtitle / translate / fullscreen) and a `media.tools` `slot`. Its `assets/play.svg` has the same relative path as amber-dial's but different bytes: package assets are never shared by name. The translate button stays valid without any translation provider installed.
- `subtitle-translator` (`example.subtitle-translator`, Cargo package `iris-example-subtitle-translator`, permission `subtitle_translate` only): host-mediated translation contract. `SubtitleTranslateRequest` → one `ExecuteScopedSubtitleTransfer` to the single declared HTTPS endpoint; `SubtitleTransferCompleted` → validated WebVTT → one `SubmitTranslatedSubtitle`. No raw network capability, no subtitle text in logs.

Validate manifests and run the current regression tests:

```text
python3 -B scripts/iris-plugin.py check examples/plugins/amber-dial
cargo run --locked --offline -p iris-plugin-sdk --example validate-manifest -- --dir examples/plugins/deep-cinema
cargo test --locked -p iris-plugin-host --test bundled_runtime all_21_examples
cargo test --locked -p iris-example-minutes -p iris-example-notes -p iris-example-study -p iris-example-text-preview -p iris-example-subtitle-translator
```

> Note: `bundled_runtime` validates manifests, `validate_extended()`, and host registration invariants without executing the 12 Wasm example binaries; per-crate `MockHost` unit tests cover guest state machines, and `scripts/build-example-plugins.py` builds the `.irisplugin` Wasm archives for end-to-end host checks.

After building Iris with devtools and packaging the examples, run the dial on an interactive desktop with FFmpeg available. The test switches between local clips, cycles all five playback modes, checks that volume and seek work independently and verifies the volume after leaving the workbench.

```text
python3 -B scripts/test-window-interactions.py --bin target/debug/iris --workbench-dial target/plugin-v2/examples/example.amber-dial.irisplugin
```

## Declarative Theme v2 + Shell Hints & Safe Static SVG Icon Packs (zero Wasm)

These plugins declare `entry: null` and execute zero guest code:

- `slate-minimal` (`example.slate-minimal`): Borderless dark slate Theme v2 showcase demonstrating `UiShellSpec` appearance hints (`hide_dividers: true`, `dock_margin: 0.0`), `corner_radius: 0.0`, `accent_text`, zero-divider transparent border tokens (`#00000000`), and an orthogonal declarative `PresetLayoutSpec` (`theme: "self"`, `window_frame: "frameless"`, `dock_style: "standard"`, `fit_window_to_video: true`, `directory_open: false`).
- `cinema-ui` (`example.cinema-ui`): Dark amber Theme v2 palette with translucent bottom dock color tokens.
- `daylight-studio` (`example.daylight-studio`): Light-mode Theme v2 studio palette and 14 thin-stroke `viewBox="0 0 24 24"` safe static SVG icon overrides.
- `nordic-glass` (`example.nordic-glass`): Dark Nordic ice-blue Theme v2 palette, frosted translucent dock tokens, and 14 rounded `viewBox="0 0 24 24"` safe static SVG icon overrides.
- `pot-studio` (`example.pot-studio`): High-density compact dark Theme v2 palette and 14 sharp geometric `viewBox="0 0 24 24"` safe static SVG icon overrides.

## Rust / `iris-plugin-sdk` Wasm Examples

- `watch-stats` (`example.watch-stats`, Cargo package `iris-example-watch-stats`): Per-window playback timer, telemetry sidebar, and optional vector HUD using `WindowMap`, `Init::has_capability` permission checks, opt-in `subscribe_events` (`workspace_changed`, `media_closed`, `media_ended`, `seeked`, `component_use`), `settings_command_id` (opening a sized `ModalBuilder`), `StatusBadgeBuilder` (`SetStatuses`), `SidebarBuilder`/`SectionBuilder` with `Widget::{Row, Badge}` and collapsible sections, `OverlayBuilder` with `OverlayNode::{Circle, Polyline}`, rich `PlaybackSnapshot` fields, `SidebarTab::Browse`, safe `HostCommand` actions (`SetPaused`, `ShowOsd`, user-initiated `CopyToClipboard`), and deterministic `MockHost` unit tests. No persistence or network access.
- `virtual-audio` (`example.virtual-audio`, Cargo package `iris-example-virtual-audio`): Supplies deterministic 3-second WAV PCM audio via an isolated `RandomAccess` `StreamStore` (`ScopedBlob` context transfer, `PageBuilder`, `SourceEntryBuilder`, `StreamBuilder`, structured `source_error`) paired with a declarative sidebar demonstrating continuous `Widget::Slider` controls, `Widget::ListItem` optional `RemoteResource` thumbnails (offline placeholder without requesting `net_http`), `SourceEntry.badge`/`actions` (`SourceEntryAction`), `OpenSourceEntry`, `QueueAdd`, inline UTF-8 `EnhancementResource::Blob` WebVTT subtitle attachment (`AttachSubtitle`), and deterministic `MockHost` unit tests.

## Build & Install

```text
rustup target add wasm32-unknown-unknown
python3 -B scripts/build-example-plugins.py
```

Install any generated `target/plugin-v2/examples/*.irisplugin` archive through
Settings → Plugins → Discover → Manual Install → Local Package…. Installation reviews and displays the requested
capabilities before activation. Copying a source folder into the plugin
directory does not execute it. Protocol 1 Python/stdio plugins are not supported.

Bundled official reference plugins (`crates/iris-plugin-guides` and
`crates/iris-plugin-webdav`) use the exact same public `iris-plugin-sdk` ABI v2
surface.
