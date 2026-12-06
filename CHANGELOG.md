# Changelog

All notable changes to Iris are documented in this file.

> **Release note:** Version **v0.0.11** consolidates the continuous `v0.0.8`–`v0.0.11` development milestones (skipping intermediate `v0.0.8`–`v0.0.10` release tags).

---

## [v0.0.14] — 2026-12-06

### Changed
- **Settings → Plugins Redesign (#128)**:
  - Split the single long plugins page into Installed / Discover / Permissions sub-pages; each installed plugin is a compact row that opens a detail page (contributions, GitHub source & updates, granted permissions, diagnostics, removal).
- **Grouped Sources Sidebar & Playback/Tracks Sub-Tabs**:
  - Compacted the Sources sidebar into grouped sections (`Quick Open → Connected Sources → Bookmarks → collapsed Recent (N)`) with hover-only row actions, and split the Playback and Tracks settings pages into sub-tabs.
  - Merged the Queue header into a single action bar with hover-only row actions; Files filter tabs gained tooltips, hide `0` counts, and show distinct empty states (no folder / loading / error + Retry / no matches + Reset Filter).

### Fixed
- **Community Directory Installs**:
  - Fixed installing plugins from the community directory and expanded `examples/registry.json` to 9 entries.
- **Play Queue Auto-Advance on EOF (#131)**:
  - Items inside a non-empty play queue now advance on end-of-file according to the queue order (`Sequential` / `RepeatAll` / `Shuffle`) even when the global end-of-file action is `Pause`; single-file loop and non-queue files keep their existing behavior.
- **Remote Search & Pagination (#131)**:
  - Server-side plugin search results are no longer re-filtered locally (multi-word queries kept their hits), clearing search re-browses the normal feed, and automatic load-more no longer loops while a filter or search is active; scroll position resets on folder, filter and search changes.
- **Sidebar Scrollbar & Plugin Controls (#131)**:
  - The left-docked sidebar's resize handle no longer overlaps and hijacks the list scrollbar; plugin sliders keep dragging after the pointer leaves the track; long plugin list items, link URLs and pill buttons now ellipsize instead of overflowing.

---

## [v0.0.13] — 2026-12-04

### Added
- **Startup Window State Option & Full Window Geometry Persistence**:
  - Added startup window mode setting (`记住上次窗口大小与状态` / `居中默认尺寸`) persisting position, size, maximized, and fullscreen state across restarts with multi-monitor clamping and disconnected-display fallback.
- **Platform-Native Titlebar Layouts & Version Badge**:
  - Added `v{version}` badge beside the top-left `IRIS` title and split macOS (top-left traffic lights + circular always-on-top pin) vs Windows 11 (top-right flush 4-button cluster: Pin, Minimize, Maximize/Restore, Close) titlebar controls with dedicated `restore.svg` icon.
- **Automatic Scroll Pagination & Native Feed Order for Plugin Sources**:
  - Remote plugin sources in the Files sidebar now preserve their native server/feed order by default (preventing paginated items from jumping above high-codepoint titles, while keeping optional per-view sort cycling `默认顺序 → 6 modes → 默认顺序` without mutating local folder sort preferences), and automatically fetch the next page when scrolling near the bottom with anti-loop guards, loading/error states, and manual click-to-retry fallback.

### Fixed
- **Windows Fullscreen, Maximize & Taskbar Overlap**:
  - Handled `WM_GETMINMAXINFO` and initial maximized work-area fitting so maximized windows strictly respect the Windows taskbar, and wired `ITaskbarList2::MarkFullscreenWindow` with clean Maximized↔Fullscreen state restoration.
  - Temporarily clears `always_on_top` on macOS fullscreen transitions and restores it on exit; routed double-click viewport fullscreen through the unified `"toggle_fullscreen"` path.
- **Global UI Layout, Clipping & Volume Readout Polish**:
  - Fixed `100` volume percentage wrapping onto two lines, widened the empty-state "最近打开" (`560px`) and audio cards (`400px`), fixed collapsed 20px modal/settings text fields, aligned clipped buttons/segmented controls/steppers across Settings, and replaced all `.truncate()` labels across the UI with `.min_w(px(0.)).line_clamp(1).text_ellipsis()` so buttons and text never overlap.
- **Wasmtime Security Patch (`51.0.1`)**:
  - Upgraded `wasmtime` from `51.0.0` to `51.0.1` addressing the 2026-12-04 Wasmtime RustSec security advisories.

---

## [v0.0.12] — 2026-12-04

### Changed
- **Calm Chrome, `Theme × ChromeStyle` Overhaul & Plugin UI Hardening (#127)**:
  - Replaced the bespoke presets and declarative shell slot layout engine with the orthogonal `Theme × ChromeStyle` (`Standard` / `Floating` / `DualRow` / `Minimal`) architecture and rebuilt calm host chrome.
  - Simplified theme/chrome plugin schema, hardened plugin UI runtime boundaries, fixed theme/overlay bugs, and added `devtools` `ui_json` inspection plus real-window `scripts/plugin-ui-harness.py` verification.
- **Decoupled Prebuilt LGPL `media-sdk` & Faster CI (#123, #125)**:
  - Decoupled LGPL FFmpeg + libmpv `media-sdk` builds into reusable versioned prebuilt GitHub Pre-releases (`media-sdk-v1`) verified by SHA-256 and recipe hash.
  - Accelerated GitHub Actions `Checks` and `Release policy` workflows via `[profile.dev]` Wasmtime JIT optimization, shared `wasm-fixtures` artifact builds, and workspace test binary reuse.

### Fixed
- **Windows In-App Updater Swap Helper (#126)**:
  - Dropped conflicting `DETACHED_PROCESS` flag when spawning the Windows swap helper and cached the installer handle cleanly during updates.

---

## [v0.0.11] — 2026-12-04

### Added
- **Photo Viewport Geometry & 3-Slot Prefetch Planner (Track 2A Safe Pre-Work)**:
  - Pure `OrientationTransform` (canonical EXIF 1–8 dihedral group × user rotation/flips, forward/inverse normalized coordinate bijection), `RectF64`, and `PhotoViewportTransform` (`fit_scale_oriented`, `source_to_viewport_rect`, `viewport_to_source_point`, `visible_source_crop`) in `crates/iris-core/src/geometry.rs`.
  - `Photo::normalized_orientation()` and `Photo::display_dimensions(extra_rotate_cw)` in `crates/iris-core/src/photo/mod.rs`.
  - Allocation-bounded 3-slot `[Current, Next, Prev]` `PhotoPrefetchPlan` with generation fencing and 150 MiB LRU eviction (`CatalogController::photo_prefetch_plan`) in `crates/iris-app/src/catalog/photo_prefetch.rs`.
- **Portable Configuration Backup & Restore (`ProfileBundle`, `schema_version = 1`)**:
  - Export and restore `settings.conf`, custom `presets.json`, `layout.json`, `keymap.json`, and optional `locations.json` bookmarks via JSON file dialogs or clipboard in **Settings → Appearance & General**.
  - Strict privacy exclusion: never exports `CredentialVault`, plugin secrets/cookies, `records.tsv`, `recent.tsv`, `annotations.json`, or `queue.json`; scrubs machine-local `screenshot_dir` on export.
  - Bounded JSON decoding (`<= 2 MiB`, duplicate-key/unknown-field/bidi rejection) and Fail-Closed refusal across all targeted stores if any store is `write_blocked`.
- **Watch History Hygiene**:
  - Single-item removal (`Store::remove_recent`) and single-item progress reset buttons on each row in **Sidebar → Sources → Recent**.
  - Safe missing local file pruning (`Store::prune_missing_local_records`) with 2-click confirmation, explicitly skipping `library::is_slow_network_path` shares so offline SMB/UNC/NFS paths are never stat-blocked or pruned.
- **Command Palette Chapter & TimeMarker Quick-Jump**:
  - Live chapters and current-media `TimeMarker` entries appear directly in Command Palette (`⌘P` / `Ctrl+P`) with timestamps for instant search and jump.
- **Read-Only Community Plugin & Theme Directory (`registry.json`) + Capability Audit Summary**:
  - Bounded HTTPS CDN fetcher (`<= 512 KiB`, `<= 256` entries, `deny_unknown_fields`, bidi/control rejection, `iris.*` prohibition, `min_iris_version` semver gate) reusing `ThreadRole::PluginUpdater` (zero new OS threads).
  - Canonical seed directory [`examples/registry.json`](examples/registry.json) listing all 4 declarative themes and 2 Wasm SDK reference examples; installing any entry routes 100% through `install_plugin_from_github` (full SHA-256 verification + native Host Permission Review modal).
  - Grouped **Capability Audit Summary** card in **Settings → Plugins** showing installed plugins holding Network, Playback Control, Annotations, Theme & Layout, or Media Source grants.
- **Release Readiness Documentation**:
  - Added [`CHANGELOG.md`](CHANGELOG.md) and [`docs/PLUGIN_REGISTRY.md`](docs/PLUGIN_REGISTRY.md); synchronized bilingual `README.md` / `README.zh-CN.md` and `docs/{ARCHITECTURE,PLUGINS,TESTING}.md` with a macOS/Windows CI and hardware verification playbook.

---

## [v0.0.10] — Unreleased (Continuous Dev Wave)

### Added
- **Pro Subtitle Styling, Safe Audio Processing, Video EQ Presets & HDR Metadata Inspector**:
  - Added `sub_font` (control/bidi sanitized, 128B bounded), `sub_border_size`, `sub_shadow_offset`, `sub_back_opacity`, `AssOverride`, `DeinterlaceMode`, `AudioChannelsMode`, static `&'static str` `lavfi` `AudioEqPreset` profiles (zero command injection), and 5 one-click `VideoEqProfile` presets — all integrated with `PlaybackPatch` / `PresetRuntime`.
  - Extended `MediaStats` with read-only HDR/color-space inspection (`primaries`, `gamma`, `sig-peak`, `colormatrix`, `VideoColorSummary`) surfaced in the Media Info panel.
- **Local `.m3u/.m3u8` Playlists, Fail-Closed Persistent Queue & TimeMarker Editing/Export**:
  - Safe local `.m3u/.m3u8` import/export (`<= 2 MiB`, `<= 2,000` entries, rejects HLS manifests and control/bidi characters).
  - Fail-Closed persistent play queue (`queue.json`, `QueueStore`) preserving queue state across restarts without overwriting corrupt files.
  - Personal `TimeMarker` editing, Markdown export, and FFmpeg FFmetadata export commands.
- **Full Bilingual UI & Native Menu Localization (`zh-Hans` / `en`)**:
  - Added `AppLocale` (`System` / `ZhHans` / `En`) and `UiLocale` with OS locale detection (`NSLocale` on macOS, `GetUserDefaultLocaleName` on Windows), live switching across UI chrome, settings, native menus, and `iris-app` messages, enforced by static bilingual parity tests in `crates/iris-app/src/i18n.rs`.
- **Slideshow Mode, Jump-to-Time & Keyboard Navigation**:
  - Configurable photo slideshow timer (`SlideshowState`), `MM:SS` / `HH:MM:SS` jump-to-time dialog, and consistent keyboard cursor navigation across settings tabs, search results, and lists.
- **Plugin Developer Experience (DX)**:
  - Zero-dependency `scripts/iris-plugin.py` CLI (`init`, `pack`, `open`, `reload`) with unit tests (`scripts/test_iris_plugin_cli.py`).
  - Guest SDK builders (`window::WindowMap`, `ops::PendingOps`, `ui::*`, `source::*`, `testing::MockHost`) and debug/`devtools`-only local directory sideloading + hot-reload.
  - Per-plugin bounded diagnostics drawer (64-entry redacted ring buffer + live `Ledger` quota telemetry + copyable sanitized report).

---

## [v0.0.9] — Unreleased (Continuous Dev Wave)

### Added
- **Declarative Shell Slot Layout Engine (`ShellLayoutSpec` / `layout.json`)**:
  - Replaced hardcoded titlebar and dock layouts with declarative slot lists (`HostControlId`, `ActionButton` with left/right `alt_action`, `Spacer`, `Separator`, `Group`, `PluginStatusSlot`, `PluginToolbarSlot`) supporting single/dual-row docks, bottom/top docked & floating pill placements, independent fullscreen HUD, responsive overflow priority, and adaptive Popover direction.
  - Added visual **Settings → Toolbar & Layout** editor, built-in layout templates (`Iris`, `IINA Floating`, `PotPlayer Dual-Row`, `Minimal`), Fail-Closed `layout.json` store, and one-click zero-code theme pack `plugin.json` export.
- **Theme v2 & Safe Static SVG Icon Packs**:
  - Added light & dark polarity support, component-level tokens, custom UI/mono font preferences, density/corner-radius tokens, and validated static SVG icon overrides (`<= 16 KiB/icon`, `<= 64` icons, strict element/attribute allowlist rejecting scripts, external refs, and full-viewBox fills).
  - Added 4 declarative zero-Wasm reference theme examples (`daylight-studio`, `nordic-glass`, `pot-studio`, `cinema-ui`) and modernized Wasm examples (`watch-stats`, `virtual-audio`).
- **Expanded Controlled Plugin Protocol v2 (Backward-Compatible)**:
  - Enriched read-only `PlaybackSnapshot` (`tracks`, video dimensions, `hwdec`, subtitle visibility/delay, `fullscreen`, A-B markers).
  - Added high-level `ControlPlayback` commands (`SelectSubtitleTrack`, `SelectAudioTrack`, `ToggleSubtitles`, `SetSubtitleDelay`, `CycleAspect`, `TakeScreenshot`, `ToggleFullscreen`, `ActivatePreset`), continuous draggable `Widget::Slider`, optional thumbnail support on `Widget::ListItem`, and domain-confirmed `Widget::Link`.
- **Unified Mouse & Gesture Mapping**:
  - Configurable left click/double-click, middle click, side buttons, scroll wheel (+ modifier wheel actions), and Windows `WM_GESTURE` pinch support.

---

## [v0.0.8] — Unreleased (Continuous Dev Wave)

### Added & Fixed
- **Fail-Closed `settings.conf` Protection**: Added `Settings::load_checked()` and `write_blocked` tracking so unreadable or corrupt `settings.conf` is never silently overwritten with defaults; surfaced unified protection banner in Settings.
- **Shortcuts & Command Palette Overhaul**:
  - Added global Settings search, live Shortcut tab filtering, per-row unbind button, conflict override & locate actions, 2-click confirm on "Reset All", built-in `IINA` keymap scheme, and Keymap JSON import/export.
  - Command Palette automatically exposes all core actions from `keymap::actions()` with English, action ID, and pinyin-initial fuzzy search.
- **Plugin UI & Preset Fixes**:
  - Fixed dynamic `SetTheme` activation entry and appearance tab highlighting; raised `PixelGrid` limit to 177×177 with adaptive scaling; fixed Settings tab placement and `review` preset copy/commands.

---

## [v0.0.7] — 2026-12-03

- Simplified GitHub Release assets and published corresponding LGPL source archives with each release (#113, #117).
- Added file associations and Windows default-player settings (#65, #112).
- Hardened persistence, player state machine, logging redaction, proxy/HTTP/TLS transport, HLS parsing, updater lifecycle, and plugin host/SDK (#109, #110).
- Added `AGENTS.md` architectural guardrails and simplified crate boundaries (`iris-updater` decoupled from `iris-core`, unified `SessionPort`, dismantled `DirtyRegions`) (#104–#108, #111).
