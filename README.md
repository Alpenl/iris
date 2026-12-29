<div align="center">

<img src="Resources/AppIcon.svg" width="96" alt="Iris icon">

# Iris

**A fast, cross-platform photo, video and audio player built on mpv.**

[![Latest release](https://img.shields.io/github/v/release/Alpenl/iris?color=ff5b1f)](https://github.com/Alpenl/iris/releases/latest)
[![Checks](https://github.com/Alpenl/iris/actions/workflows/check.yml/badge.svg?branch=main)](https://github.com/Alpenl/iris/actions/workflows/check.yml)
![Platforms](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-lightgrey.svg)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

[Download](#download) · [User guide](https://iris-plugins.github.io/iris-website/en/guide/getting-started/) · [What's new](https://iris-plugins.github.io/iris-website/en/guide/whats-new/) · [Plugins](https://iris-plugins.github.io/iris-website/en/guide/featured-plugins/) · [Community](https://iris-plugins.github.io/iris-website/en/community/)

**English** · [简体中文](README.zh-CN.md)

</div>

> **Iris Next development branch.** This guide describes [Iris 0.0.67](https://github.com/Alpenl/iris/tree/a0453e7320117f7a67bff1612b89a83cf6a1cd97) for macOS and Windows. The download link opens the latest release, which may differ. For the planned Windows, macOS and Linux rewrite, see the [engineering guide](docs/README.md), [work plan](docs/TASKS.md) and [acceptance matrix](docs/ACCEPTANCE.md).

![Iris playing a video, with the playlist in the sidebar](docs/images/player-en.webp)

Iris plays video and audio and shows photos on macOS and Windows. [libmpv](https://mpv.io) handles video and audio playback (and fallback decoding for unsupported stills), the interface is written in Rust with [GPUI](https://www.gpui.rs), and the picture is drawn in a native layer of its own. Sandboxed WebAssembly plugins add remote sources, themes and overlays.

> [!NOTE]
> Iris is in early development, and things may still change between versions.

## Download

| Platform | Get this file from [the latest release](https://github.com/Alpenl/iris/releases/latest) |
|---|---|
| macOS, Apple Silicon | `Iris-<version>-macos-arm64.dmg` |
| macOS, Intel | `Iris-<version>-macos-x86_64.dmg` |
| Windows, x86_64 | `Iris-<version>-windows-x86_64-setup.exe`, or the `.zip` to run without installing |

Your system may warn you on first launch. See [Install Iris](https://iris-plugins.github.io/iris-website/en/guide/install/#first-launch) for help. Iris can then update itself. Linux isn't supported.

On macOS, check the release notes for the signing method. When you first switch to a build with a persistent self-signed certificate, Keychain may ask for access again. Choose **Always Allow** only if you trust the copy of Iris making the request. Updates signed with the same certificate can usually reuse that permission. Apple does not notarize these self-signed builds.

## What it looks like

<table>
<tr>
<td width="50%" valign="top"><img src="docs/images/floating-en.webp" alt="Frameless window with floating controls"><br><b>Frameless window, floating controls.</b> Use the button next to the workspace picker to toggle the frame. Move the pointer to the top edge during playback to reveal the same controls.</td>
<td width="50%" valign="top"><img src="docs/images/photos-en.webp" alt="Photo view with a filmstrip and photo details"><br><b>Photos.</b> Embedded color profiles, shooting details, a filmstrip and zoom around the pointer.</td>
</tr>
<tr>
<td valign="top"><img src="docs/images/light-en.webp" alt="Browsing a folder with the Daylight theme"><br><b>Browse with thumbnails.</b> Folders, bookmarks and WebDAV in one sidebar, here with a light theme.</td>
<td valign="top"><img src="docs/images/palette-en.webp" alt="Command palette"><br><b>Command palette.</b> Every action, recent file, preset and theme is one search away.</td>
</tr>
</table>

## Features

- **[Playback](https://iris-plugins.github.io/iris-website/en/guide/playback/)**: hardware decoding with a software fallback, chapters, A-B loop, frame stepping, 0.25×–4× speed, resume where you left off, picture equalizer, screenshots that also go to the clipboard, playing in several windows, fullscreen on a chosen display (Windows), and media keys on both systems.
- **[Subtitles and audio](https://iris-plugins.github.io/iris-website/en/guide/subtitles-audio/)**: two subtitles at once, custom subtitle styles, jumping line by line, delay adjustment, sound presets and output device switching.
- **[Photos](https://iris-plugins.github.io/iris-website/en/guide/photos/)**: browse a contact sheet, compare and mark shots, copy a selection to a folder, or loop an animation. Remote photos load only what they need.
- **[Library](https://iris-plugins.github.io/iris-website/en/guide/sidebar/)**: a queue across folders and remote sources, M3U import and export, favorites, bookmarks, and built-in WebDAV for a NAS.
- **System video thumbnails** are off by default. Enable them in Settings → General → Basic for Finder or Windows Explorer without changing your default player. Windows requires the Setup installer.
- **[Your own setup](https://iris-plugins.github.io/iris-website/en/guide/appearance/)**: six built-in themes, four interface sizes, workspace presets, and shortcut schemes for [Iris, mpv, PotPlayer and IINA](https://iris-plugins.github.io/iris-website/en/guide/shortcuts/).
- **[Plugins](https://iris-plugins.github.io/iris-website/en/guide/plugins/)**: For manual installs from the directory or a public GitHub repository, you review and confirm the requested permissions first. [Bundled plugins](#write-a-plugin-or-theme) have a different first-install policy.
- **[Privacy](https://iris-plugins.github.io/iris-website/en/guide/privacy/)**: Iris never modifies your media. Privacy mode stops recording history, passwords stay in the system keychain, and settings can be backed up to a file.

The interface is available in English and Simplified Chinese.

## Accounts and diagnostics

Playback and public plugins work without signing in. Under **Settings → General → Account & diagnostics**, sign in with Google or GitHub in your browser. You can link the other account and use either one next time. Install plugins from stable releases in private repositories you own or in organizations you belong to. Only repositories authorized for the GitHub App are included.

Builds configured with the online service enable telemetry by default. Turn it off on the same page or disable error reporting separately. Privacy mode and Safe Mode pause reporting.

- A random installation ID helps count active installations separately from accounts. Reports include app version, OS and CPU architecture. Iris waits at least 60 seconds before sending. Statistics are retained for 30 days.
- Automatic error summaries contain only known event types, codes and counts. To help diagnose a specific issue, you can send the last 32 sanitized errors from this session and share the report ID with a maintainer. Reports expire after seven days. Neither option uploads raw logs, media paths, URLs or credentials.

Without a configured endpoint, Iris keeps local features available and sends no sign-in or telemetry requests. The Go service is maintained in a separate private repository. [Desktop tests](docs/TESTING.md#账号私有插件与遥测) run locally without access to that repository.

## First steps

Drop a file or folder onto the window, or press `⌘O` / `Ctrl+O`. These keys cover most of it:

| Key | Action |
|---|---|
| `Space` | Play or pause video, audio or animation. Advance a still or stop an active slideshow. |
| `Alt+I` | Toggle actual photo size (`1` in the mpv scheme) |
| `Alt+Shift+1/2/3/4` | Size a windowed video to 0.5×, 1×, 1.5× or 2×. Use `Alt+Shift+0` to fit the screen. |
| `←` `→` | Seek in a video or browse photos only |
| `Page Up` `Page Down` | Previous or next item, including videos |
| `0` | Fit a photo to the window |
| `1`–`5` / `X` | Rate a photo / clear its rating. The filmstrip shows stars and color labels. |
| `G` / `P` / `I` | Toggle the filmstrip, slideshow or photo details |
| `Shift+G` | Open the gallery for the current local selection. Press Enter or double-click to view a photo. Esc returns to the same position. |
| `Shift+X` | Toggle the reject mark without deleting the photo |
| `Shift+P` | Toggle shuffle for the slideshow |
| `C` / `Esc` | Compare two local photos or return to a single photo |
| Hold `Z` / `K` | Hold Z for a temporary size change. Press K to keep zoom and pan across photos. |
| `⌘Z` / `Ctrl+Z` | Undo a rating, color or reject change. Add Shift to redo. |
| `Tab` | Sidebar |
| `F` | Fullscreen |
| `⌘P` / `Ctrl+P` | Command palette |
| `⌘,` / `Ctrl+,` | Settings |

Drop media on the Playlist tab or empty list space to append it. Drop on a queue row to insert before it. You can also drag a file from Browse to the Playlist tab. The playing item stays highlighted at its numbered position. Automatic source playback appears separately.

Video sizes use physical pixels within the available desktop and minimum window size. While Fit Window to Video is active, `-` and `=` resize the window along with the picture. Press `I` to copy the displayed media details or save them as a UTF-8 `.txt` file. Private mode hides both actions.

In the mpv Classic scheme, use `⌘1`–`⌘5` on Mac or `Ctrl+1`–`Ctrl+5` on Windows to rate photos. `1` keeps its actual-size shortcut. Iris keeps marks in your profile and leaves the originals untouched. Privacy mode hides marks and disables editing, photo copying and batch export.

Press `I` to filter by rating or color, hide rejected photos or enable **Advance after rating**. Choose **Date taken** in the sidebar to sort a local folder. Undated files stay at the end and the playback queue keeps its order.

Right-click a local photo to copy the image for pasting into an app or copy the file for pasting into a folder. **Copy Filtered Photos to Folder…** copies the original files from the current results. With no filter this includes all local photos in the list. Iris gives conflicting copies new names and leaves existing files intact.

Compare keeps the left photo fixed. Use the arrows to change the right photo. Zoom and pan affect both sides, and edits apply to the right photo. Comparison requires two supported photos from the same local folder with privacy mode off.

Click the zoom percentage and choose **Fit to Width** to read a long image with the wheel. In the More menu, set the transparency background to dark, light or checkerboard. Local GIF, APNG and animated WebP files loop automatically. If a photo fails to open, the arrows continue from the failed item, even when the previous picture stays visible.

Supported local photos use the native photo pipeline by default, showing a preview while decoding more detail; unsupported formats, sizes or color profiles fall back to mpv automatically. Exit comparison to save a supported native image. Local DNG, CR2, NEF, ARW and JPEG XL previews depend on available decoders, and an embedded preview may contain less detail than the original.

See [all shortcuts](https://iris-plugins.github.io/iris-website/en/guide/shortcuts/), or continue with [Getting started](https://iris-plugins.github.io/iris-website/en/guide/getting-started/). Iris also opens files from the command line: `iris [PATH]`, or `iris -- -clip.mp4` for a path that starts with `-`.

## Write a plugin or theme

A theme is a single JSON file. Rust plugins run in a [Wasmtime](https://wasmtime.dev) sandbox.

On first install, Iris automatically grants all declared permissions to the bundled composition guides (`iris.guides`) and WebDAV (`iris.webdav`) plugins. Updates that add permissions require your approval.

- [Make a theme](https://iris-plugins.github.io/iris-website/en/plugins/theme-quickstart/) · [theme template](https://github.com/iris-plugins/iris-theme-template)
- [Write a Rust plugin](https://iris-plugins.github.io/iris-website/en/plugins/rust-quickstart/) · [plugin template](https://github.com/iris-plugins/iris-plugin-template)
- [Add it to the community directory](https://iris-plugins.github.io/iris-website/en/plugins/publish/)

The [sample directory](examples/registry.json) lists repositories from [iris-plugins](https://github.com/iris-plugins) and independent authors, including [leesing/iris-theme-aurora-glass](https://github.com/leesing/iris-theme-aurora-glass). Check each entry’s `github_spec` for its source.

## Get help and take part

- Questions and ideas: [Discussions](https://github.com/Alpenl/iris/discussions)
- Something is broken: check [Troubleshooting](https://iris-plugins.github.io/iris-website/en/guide/troubleshooting/), then [open an issue](https://github.com/Alpenl/iris/issues/new/choose)
- Security problems: report them privately, see [SECURITY.md](SECURITY.md)
- Code, docs and testing: start with [CONTRIBUTING.md](CONTRIBUTING.md) and the [Code of Conduct](CODE_OF_CONDUCT.md)

## Build from source

You need Rust **1.100.0** (`rustup` installs the pinned version by itself) and libmpv:

- **macOS:** `brew install mpv`
- **Windows (x64 MSVC):** set `MPV_LIB_DIR`, or put a development `mpv.lib` in `target/deps/mpv/`. The directory with the mpv DLL must be on `PATH`.

```bash
cargo build --release
```

```bash
./target/release/iris path/to/media
```

> [!NOTE]
> Builds linked against Homebrew's libmpv are for local development only and must not be redistributed. Release builds link a source-built LGPL media SDK. See [`.github/workflows/release-build.yml`](.github/workflows/release-build.yml) and the [licensing decision](docs/DECISIONS.md).

<details>
<summary>Project layout</summary>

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
├── iris-api/              Shared protocol types (crate 0.0.9, protocol 2 / ABI 2, serde only)
├── iris-plugin-sdk/       Guest SDK for Wasm plugins (crate 0.0.9)
├── iris-plugin-webdav/    Official WebDAV source plugin (iris.webdav)
└── iris-plugin-guides/    Official composition guides plugin (iris.guides)
examples/
├── registry.json          Community directory sample (schema_version = 2, api_version = 0.0.3 / 0.0.9 by entry)
└── plugins/               Host regression fixtures (themes and SDK examples)
docs/                      Architecture, decisions and plugin specifications
scripts/                   Project checks and build tooling
```

Official plugins have their own versions. See the [bundled package index](Resources/Plugins/index.json) for versions and checksums.

Dependencies point one way: `iris` → `iris-app` → `iris-plugin-host` → `iris-core` → `iris-base`. `iris-app` also uses `iris-updater`, which depends only on `iris-base`. `iris-mpv` is used by `iris-core` and by the video layer in `iris`. Only `iris` uses GPUI, and no host crate depends on the guest SDK. `scripts/check-project.py` checks the dependency graph in CI. See [ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full rules.

</details>

Design documents, currently in Chinese: [Architecture](docs/ARCHITECTURE.md) · [Decisions and roadmap](docs/DECISIONS.md) · [Design discussions](docs/DISCUSSIONS.md) · [Plugin contract](docs/PLUGINS.md) · [Dockable panels and text areas](docs/PLUGIN_PANELS.md) · [Released plugin API compatibility matrix](docs/PLUGIN_API_0_0_1_MIGRATION.md) · [Plugin registry](docs/PLUGIN_REGISTRY.md) · [Plugin V2 architecture](docs/PLUGIN_V2_ARCHITECTURE.md) and [decisions](docs/PLUGIN_V2_DECISIONS.md) · [Testing](docs/TESTING.md) · [Changelog](CHANGELOG.md) (in English)

## License

The Iris application is dual-licensed under either of the following, at your option:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

Distributed builds dynamically link source-built LGPL media libraries. Third-party licenses, build configuration, and pinned upstream source revisions (`sources.lock.json`) are embedded inside each package's `compliance/` directory; the corresponding source archives are attached to each GitHub Release alongside the packages, and full reproducible build recipes are in this repository. See [Decisions § Licensing](docs/DECISIONS.md).

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in this project, as defined in the Apache-2.0 license, shall be dual-licensed as above, without any additional terms or conditions.
