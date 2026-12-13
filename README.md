<div align="center">

# Iris

**A fast, cross-platform photo, video and audio player built on mpv.**

[![Checks](https://github.com/Alpenl/iris/actions/workflows/check.yml/badge.svg?branch=main)](https://github.com/Alpenl/iris/actions/workflows/check.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Rust 1.100](https://img.shields.io/badge/rust-1.100-orange.svg)](rust-toolchain.toml)
![Platforms](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-lightgrey.svg)

**English** · [简体中文](README.zh-CN.md)

</div>

Iris is a desktop media player for macOS and Windows. Playback is handled by [libmpv](https://mpv.io), the UI is written in Rust with [GPUI](https://www.gpui.rs), and decoding and color management stay in a native video layer. A sandboxed WebAssembly plugin system adds remote storage, UI customization and viewport overlays without touching the core.

> [!WARNING]
> Iris is in early development. Check the [changelog](CHANGELOG.md) for release history and unreleased changes. Expect breaking changes.

## Table of contents

- [Features](#features)
- [Platform support](#platform-support)
- [Building from source](#building-from-source)
- [Usage](#usage)
- [Plugins](#plugins)
- [Data and privacy](#data-and-privacy)
- [Project layout](#project-layout)
- [Documentation](#documentation)
- [Contributing](#contributing)
- [License](#license)

## Features

### Playback

- Hardware decoding through libmpv (VideoToolbox on macOS, D3D11VA on Windows), with a software fallback and configurable deinterlacing (`Auto / On / Off`).
- Precise and coarse seeking, jump-to-time (`MM:SS` / `HH:MM:SS`), frame stepping, chapters (MKV/MP4), A-B loop, 0.25×–4.00× speed and end-of-file policies.
- Pro subtitle styling (custom font, outline, shadow, background opacity, ASS override mode), audio channel downmix (`Auto / Stereo / Mono`), static `lavfi` audio EQ presets, 5 one-click video EQ profiles, and read-only HDR/color-space inspection in Media Info.
- Resume position for local and remote media alike, keyed by a single `MediaUri`, with per-item progress reset/removal and safe missing-local-file pruning (never touching slow SMB/UNC shares).
- Network streams with buffered-range display, live mode, and quality and mirror switching.
- Aspect ratio and crop-to-fill, temporary rotation and mirroring, and a picture equalizer (brightness, contrast, saturation, gamma).
- Live audio output device switching, frame screenshots and sleep prevention during playback.
- Integration with macOS Now Playing and Windows System Media Transport Controls.

### Photos

- Wide-gamut photo viewing with embedded ICC profiles, EXIF metadata and HEIC orientation.
- Cursor-anchored zoom (scroll wheel or trackpad/Windows `WM_GESTURE` pinch), panning, fit-to-window, 1:1, configurable slideshow mode and a thumbnail strip.
- Remote photos load lazily: Iris reads the first 256 KiB, then uses HTTP Range requests for trailing metadata. Each photo is capped at 16 requests and 5 MiB in total.

### Library and remote sources

- Press `Tab` to open the sidebar. **Playlist** shows what’s playing and the queue. **Browse** shows recent items and locations, including plugin sources. Drag the edge to resize the sidebar or change its side in Settings.
- Queue items across folders and remote sources, or import and export local `.m3u` and `.m3u8` playlists. Each window has its own live queue. Iris saves changes to a shared `queue.json` for the next launch.
  - The saved queue and local playlists each support up to 10,000 items and 8 MiB. Encoded paths count toward this limit. If saving fails, edits remain in the window and the previous file stays intact. Reduce the queue or resolve the write error and click Retry at the bottom of the playlist. Check that the warning clears before quitting.
- Edit personal time markers, export them as Markdown or FFmetadata, and jump to them from the Command Palette.
- Location bookmarks, plus a fast scanner for slow SMB/UNC shares that avoids `stat` storms.
- Built-in WebDAV source (`iris.webdav`): multiple servers, no OS mount needed, external subtitles, and credentials kept in the system keychain.
- HTTP(S) streams go through a host-side session forwarder that sends credentials only to the source they belong to.

### Customization

- In **Settings → Appearance → Theme & Fonts**, pair a **Standard** or **Frameless** window with **Bottom Bar**, **Floating**, or **Dual Row** controls. Use the button next to the workspace picker to toggle **Frameless**. The full top bar stays visible on the home screen and when the sidebar is docked. During playback, move the pointer to the top edge to reveal it or drag the picture to move the window. Closing the docked sidebar fits the window to the video once.
- On macOS the blue button beside the three native window controls toggles always on top in both modes. Hover over the group to reveal the symbols. A dark inner ring marks a pinned window.
- Choose a light or dark palette, custom fonts, and a UI size (**Small**, **Standard**, **Large**, or **Extra large**). Theme packages can also supply validated SVG icons.
- **Bilingual UI (`简体中文` / `English`).** Follow OS locale or live-switch in Settings across UI chrome, settings, and native menus.
- **Settings → Appearance → Presets** includes **Default**, **Cinema**, **Study**, and **Compact**. Save your own presets and switch between them with `Alt+W`. Choose **Default** to return to your personal settings.
- **Keymaps & Mouse Mapping.** Four built-in schemes (Iris, mpv, PotPlayer, IINA), live search, per-action recording/unbinding, conflict override/locate, JSON import/export, and configurable mouse button / modifier-wheel gestures. Single-key shortcuts are suppressed while you type in text fields.
- **Settings → General → Data & Backup** exports or restores settings, keyboard shortcuts, custom presets, and optional bookmarks via a file or the clipboard (up to 2 MiB). Backups exclude credentials, plugin secrets, history, annotations, and the queue. Iris stops the restore if any target is write-protected.
  - For v0.0.11 backups, Iris asks for confirmation before restoring compatible settings, shortcuts and selected bookmarks. It skips retired presets and layouts, preserves current custom presets and leaves the original backup untouched. Cancelling writes nothing.

## Platform support

| Platform | Architecture | Video output | CI |
|---|---|---|---|
| macOS | Apple Silicon, Intel | `CAOpenGLLayer` | `macos-15`, `macos-15-intel` |
| Windows | x86_64 (MSVC) | D3D11 + DirectComposition | `windows-2025` |

Linux is not supported at this time.

## Building from source

### Prerequisites

- Rust **1.100.0**, pinned in [`rust-toolchain.toml`](rust-toolchain.toml). `rustup` installs it automatically.
- libmpv:
  - **macOS:** `brew install mpv` (for development only, see the note below).
  - **Windows (x64 MSVC):** set `MPV_LIB_DIR`, or place a development `mpv.lib` in `target/deps/mpv/`. The directory that holds the mpv DLL must be on `PATH`.

### Build and run

```bash
cargo build --release
```

```bash
./target/release/iris path/to/media
```

> [!NOTE]
> Builds linked against Homebrew's libmpv are for local development only and must not be redistributed. Release builds link a source-built LGPL media SDK. See [`.github/workflows/release-build.yml`](.github/workflows/release-build.yml) and the [licensing decision](docs/DECISIONS.md).

## Usage

```text
iris [PATH]          Open a file or folder
iris -- -clip.mp4    Open a path that starts with "-"
iris --help          Show usage
iris --version       Show version
```

### Default keyboard shortcuts

The list below is the default Iris scheme. You can switch to the mpv or PotPlayer scheme, or rebind any action, under **Settings → Shortcuts**.

<details>
<summary>Show all shortcuts</summary>

| Key | Action |
|---|---|
| `⌘P` / `Ctrl+P` | Command palette (actions, presets, themes, sources, plugin commands) |
| `⌘O` / `Ctrl+O` | Open local file or folder |
| `⌘U` / `Ctrl+U` | Open network stream |
| `⌘F` / `Ctrl+F` | Search the current catalog |
| `⌘R` / `Ctrl+R` | Refresh the current catalog or remote source |
| `⌘,` / `Ctrl+,` | Settings (General, Appearance, Playback, Subtitles & Audio, Shortcuts, Plugins, About) |
| `⌘⇧B` / `Ctrl+Shift+B` | Switch between Standard and Frameless |
| `⌘` or `Ctrl` with `=`, `-`, or `0` | Increase, decrease, or reset UI size |
| `⌘⇧N` / `Ctrl+Shift+N` | Toggle privacy mode |
| `Alt+W` | Cycle workspace presets |
| `Tab` | Toggle sidebar |
| `F` / double-click | Toggle fullscreen |
| `T` | Toggle always on top |
| `I` / `⌘I` | Media info, decoder stats and EXIF |
| `S` | Favorite / unfavorite |
| `Space` | Play / pause (video and audio); toggle 1:1 (photos) |
| `←` / `→` | Seek, or `Shift` for 6× larger steps (video); previous / next (photos) |
| `,` / `.` | Step one frame back / forward |
| `↑` / `↓` / `M` | Volume up / down / mute |
| `[` / `]` / `Backspace` | Speed down / up / reset to 1.00× |
| `V` / `J` / `Z` / `X` | Subtitle visibility / track / delay adjustment |
| `Shift+,` / `Shift+.` | Previous / next subtitle line (keeps the paused state) |
| `A` / `C` / `R` / `H` | Audio track / aspect ratio / rotate 90° / mirror |
| `G` | Photo thumbnail strip |
| `0` | Fit photo to window |
| `⌘S` / `Ctrl+S` | Save screenshot of the current frame |
| `⌘⌥⇧R` / `Ctrl+Alt+Shift+R` | Restore default appearance (cannot be rebound) |
| `Esc` | Close the topmost layer (recorder, dialog, menu, palette, settings, overlay, search), then exit fullscreen |

</details>

## Plugins

Plugins are WebAssembly modules that run in a [Wasmtime](https://wasmtime.dev) sandbox against the headless `iris-api` protocol (`protocol: 2`, `ABI: 2`, `PLUGIN_API_VERSION = "0.0.1"`). Within the permissions a user grants, a plugin can:

- Add multi-instance data sources and remote search.
- Restyle the UI with themes or offer a workspace preset that changes the window frame and controls.
- Mount declarative widgets in the sidebar or in dialogs.
- Draw interactive vector HUDs over the viewport. There are 7 overlay node types.
- Write structured logs, which the host rate-limits and redacts.

Official plugins: `iris.webdav` (WebDAV source) and `iris.guides` (composition guides), versioned independently (`0.1.0`, targeting `api_version: "0.0.1"`). Community themes and plugins hosted under the [`iris-plugins`](https://github.com/iris-plugins) organization can be discovered via the built-in read-only **Community Plugin & Theme Directory** (`iris-plugins/.github/main/registry.json`, [Registry Spec](docs/PLUGIN_REGISTRY.md)) or installed directly from GitHub Releases using any `owner/repo` (`github:owner/repo`, `owner/repo#v0.0.2` to pin a tag) or local `.irisplugin` package with streaming `SHA-256` verification, API version compatibility checks (`0.0.1`), native permission review, a grouped **Capability Audit Summary**, per-plugin diagnostics/quota drawers, and automatic background updates that preserve credentials and defer hot-reload while media is playing. The [`examples/plugins/`](examples/plugins) directory holds host regression fixtures (five declarative themes plus the `watch-stats` and `virtual-audio` Wasm examples), alongside the zero-dependency `scripts/iris-plugin.py` scaffolding and packaging CLI.

To write a plugin, start from the [plugin docs](https://iris-plugins.github.io/iris-website/en/plugins/overview/) and the [iris-plugin-template](https://github.com/iris-plugins/iris-plugin-template) or [iris-theme-template](https://github.com/iris-plugins/iris-theme-template) repositories in the [`iris-plugins`](https://github.com/iris-plugins) organization. [docs/PLUGINS.md](docs/PLUGINS.md) describes the host-side contract.

## Data and privacy

Privacy mode (`⌘⇧N` / `Ctrl+Shift+N`) hides recent items and pauses history and progress recording. Leaving privacy mode restores the previous queue and discards temporary edits. Iris resumes recording progress when you open media again outside privacy mode.

Iris reads your media without modifying it. It stores preferences, playback data, and logs in the following locations.

| | Data | Credentials | Log |
|---|---|---|---|
| macOS | `~/Library/Application Support/Iris/` | Keychain | `~/Library/Logs/Iris/iris.log` |
| Windows | `%APPDATA%\Iris\` | Credential Manager | `%LOCALAPPDATA%\Iris\iris.log` |

<details>
<summary>Files in the data directory</summary>

| Path | Contents |
|---|---|
| `settings.conf` | Personal baseline preferences and the active preset ID (fail-closed) |
| `presets.json` | User-defined workspace presets (fail-closed) |
| `keymap.json` | Keymap scheme and custom bindings (fail-closed) |
| `locations.json` | Location bookmarks (fail-closed) |
| `queue.json` | Persistent play queue (fail-closed) |
| `annotations.json` | Personal time markers, ratings and color labels |
| `records.tsv`, `recent.tsv` | Favorites, resume positions and recent items. HTTP(S) URLs that carry user info, a query or a fragment are kept for the current session only. |
| `credential_index.json` | Scopes and key names of stored credentials. Secrets themselves stay in the system credential store. |
| `plugins-v2/` | Approved Wasm packages and install grants (override with `IRIS_PLUGINS_V2` during development) |
| `plugin-v2-state/` | Non-sensitive plugin configuration, per install identity |
| `plugin-v2-temp/` | Quota-limited temporary plugin artifacts |

</details>

## Project layout

```text
crates/
│  # Host
├── iris/                  GPUI desktop application: UI, native video compositing, platform integration
├── iris-app/              Headless orchestration (no GPUI, no direct iris-mpv): playback, catalog,
│                          plugin and workbench controllers, update checks, window routing
├── iris-plugin-host/      Wasm plugin host (Wasmtime): plugin lifecycle, capability grants,
│                          bounded network and file access, stream relay, media enhancements
├── iris-core/             Headless core (no GPUI): player state machine, catalog and play queue,
│                          presets, keymap, photo parsing and color matching, credential vault, logging
├── iris-base/             Runtime and network base (rt / net): managed threads, cancellation and
│                          deadlines, HTTP(S) client, system DNS, loopback HTTP server, WebSocket/TCP
├── iris-mpv/              Hand-written libmpv FFI (client API, mpv_node, render handle)
├── iris-updater/          Client self-updater (depends only on iris-base): Ed25519-signed
│                          manifest verification, SHA-256 staging, and in-place replacement
│  # Plugin API and official plugins
├── iris-api/              Plugin protocol shared by host and plugins (serde only, on crates.io)
├── iris-plugin-sdk/       Guest-side SDK for writing Wasm plugins (on crates.io)
├── iris-plugin-webdav/    Official WebDAV source plugin (iris.webdav)
└── iris-plugin-guides/    Official composition guides plugin (iris.guides)
examples/plugins/          Host regression fixtures (themes and SDK examples)
docs/                      Architecture, decisions and plugin specifications
scripts/                   Project checks and build tooling
```

Dependencies point one way: `iris` → `iris-app` → `iris-plugin-host` → `iris-core` → `iris-base`. `iris-app` also uses `iris-updater`, which depends only on `iris-base`. `iris-mpv` is used by `iris-core` and by the video layer in `iris`. Only `iris` uses GPUI, and no host crate depends on the guest SDK. `scripts/check-project.py` checks the dependency graph in CI. See [ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full rules.

## Documentation

> [!NOTE]
> The design documents are currently written in Chinese.

| Document | Description |
|---|---|
| [Changelog](CHANGELOG.md) | Release history and unreleased changes |
| [Architecture](docs/ARCHITECTURE.md) | Crate boundaries, rendering stack, data flow |
| [Plugin Development Guide](docs/PLUGINS.md) | Writing and packaging plugins |
| [Plugin API 0.0.1 Migration](docs/PLUGIN_API_0_0_1_MIGRATION.md) | `api_version: "0.0.1"`, single-preset schema, version decoupling & `iris-plugins` org migration |
| [Community Plugin Registry](docs/PLUGIN_REGISTRY.md) | Read-only `registry.json` schema, security model, capability audit & CI/hardware playbook |
| [Plugin V2 Architecture](docs/PLUGIN_V2_ARCHITECTURE.md) | Full plugin contract, quotas and acceptance criteria |
| [Plugin V2 Decisions](docs/PLUGIN_V2_DECISIONS.md) | Design decisions behind the plugin system |
| [Decisions & Roadmap](docs/DECISIONS.md) | Technical direction, licensing and open questions |
| [Discussions](docs/DISCUSSIONS.md) | Record of design discussions |
| [Testing](docs/TESTING.md) | Test strategy and manual verification records |

## Contributing

Issues and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first: open an issue before larger changes, and fill in the issue and pull request templates. Before you submit a change, run the same checks as CI (the project scripts need Python 3.11 or later):

```bash
python3 scripts/check-project.py
```

```bash
cargo fmt --all -- --check
```

```bash
cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings
```

```bash
cargo test --locked --workspace
```

```bash
python3 scripts/run-plugin-v2-ci.py
```

`check-project.py` enforces architecture boundaries, module size limits, the dependency allowlist and icon and plugin manifest integrity.

## License

The Iris application is dual-licensed under either of the following, at your option:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

Distributed builds dynamically link source-built LGPL media libraries. Third-party licenses, build configuration, and pinned upstream source revisions (`sources.lock.json`) are embedded inside each package's `compliance/` directory; the corresponding source archives are attached to each GitHub Release alongside the packages, and full reproducible build recipes are in this repository. See [Decisions § Licensing](docs/DECISIONS.md).

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in this project, as defined in the Apache-2.0 license, shall be dual-licensed as above, without any additional terms or conditions.
