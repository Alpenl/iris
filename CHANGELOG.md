# Changelog

All notable changes to Iris are documented in this file.

## [Unreleased]

- Keep the selected transcript line highlighted when changing playback speed after a paused audio seek (#353).
- Select multiple manual playlist entries with Ctrl-click (⌘-click on Mac) or Shift-click. Delete removes the selection from the queue and leaves the files on disk (#453).
- Fix intermittent failures when scanning loudness or extracting study audio from short clips.
- Raise the contrast of secondary and faint text in all six built-in themes, including theme-card descriptions, settings hints and metadata, so every text tier stays readable on dark and light surfaces (#444).
- Keep the episode list when playing from a versioned season so automatic playback can continue across episode ranges. The playlist follows the playing episode until you select a different range.
- Fix keyboard focus for workbench search and episode jumps in the workbench and playlist. Enter now stays in the active field.
- Show which features will stop working in the final confirmation before removing a companion plugin.
- Add catalog search, filters, poster metadata, season selection and episode jumps to workbenches. The sidebar groups episodes by their actual numbers.
- Let users select optional companion plugins during installation and approve text sharing between two plugins. Add local Minutes and Study examples.

- Keep the sidebar scroll position when a plugin refreshes its open directory after a row action. Explicit refresh still starts at the top.
- Show the cover, title, artist and album of audio beside its lyrics. The current line stays centered; click a line to jump to it, or scroll away and return with Back to Current Line. Lyrics come from the selected subtitle track, including an LRC file with the same name, or from the file itself. A secondary subtitle track appears below each line as a translation. Formats that cannot be read in full, such as ASS, show it below the current line only. `V` hides the lyrics. Shaping the window like the cover is now off by default.
- Show embedded covers for audio again after opening a file.
- Keep permission and subtitle transfer dialogs visible and clickable when a workbench uses a custom font. Trusted dialogs continue to use the built-in font.
- Preserve independent list and grid scroll positions in workbenches. Use the displayed poster and caption sizes when scrolling through virtualized poster grids.
- Open WebDAV photos and videos with single-line UTF-8 titles up to 1,024 bytes, matching the catalog and playlist limit.
- Show a smooth curve above the timeline for audio and video. Local files show the loudness of the selected audio track, and online media shows the heat supplied by its plugin. Turn it off with Timeline Curve in the appearance settings. Files over 4 GiB or 4 hours, external audio tracks and network volumes keep the plain timeline.
- Wait for the current photo's first frame after a playback event overflow and publish video width and height together (#402, #403).
- Preserve filenames when exporting M3U8 playlists and leave existing files untouched if the playlist exceeds import limits (#404, #405). Keep playback in order when moving the successor of a removed queue entry.
- Preserve other windows' bookmark edits, refuse to overwrite invalid bookmarks, and recover interrupted portable imports before startup (#406, #407, #409).
- Match ZIP subtitles consistently across Unicode letter case, discard invalid WebDAV modification dates, and reject screenshot paths that cannot be saved exactly (#408, #410, #411). Keep additional keyboard shortcuts when switching schemes and reloading.
- Recover playback after dropped events without adding subtitles twice. Separate interleaved MOV audio tracks in loudness scans and allow failed scans to retry when reselecting a track.
- Recheck the original bookmark before deletion and keep reclaimed keyboard shortcuts after a restart. Bound queue titles and encoded links when combining changes from multiple windows.
- Omit session-only links from M3U8 exports, cancel pending exports when privacy mode changes, and avoid replacing an unconfirmed file when adding the extension.
- Finish outstanding requests in all windows when a plugin is uninstalled. Display fractional EXIF exposure times more accurately and respect the test screenshot directory for video as well as photos.
- Advance once when playback recovers at the end of a file. Keep incomplete loudness scans retriable after a seek or decode error.
- Keep repaired settings safe after a failed portable import. Avoid overwriting a backup when adding the JSON extension, and check mixed path separators in M3U8 playlists.
- Preserve queue title and media type changes across windows. Cancel stale shortcut confirmations after resets or edits in another window.
- Match ZIP subtitles to the longest media name in their folder. Omit session-only stream titles from screenshot names and release failed plugin requests promptly.
- Preserve manual seeks to the end across video reconfigurations. Refresh the loudness curve when a track list update recovers a missed audio selection.
- Retire pending progress writes when importing playback records, and preserve them when importing only recent items or annotations.
- Replace confirmed backups and playlists with full-length filenames, keeping owner-only file permissions on Unix.
- Cancel shortcut edits when their preset or command disappears. Report rejected plugin pages promptly and avoid duplicate errors after disabling a plugin.
- Assign WebDAV subtitles to the longest matching video name in the folder, even across pages (WebDAV 0.1.8).
- Allow another queue title change after synchronizing two windows. Cancel pending screenshot copies when a plugin stops or switches media.
- Hold the loudness decoder at each probe between scan batches. Base automatic outro skips on the current seek, ignoring progress from before a seek or event overflow.
- Prevent other windows from writing old playback records back after a portable import. Keep progress saving responsive after lock contention.
- Preserve the exact filename confirmed in the macOS save panel, including repeated extensions. Restore the owning player’s appearance from the Settings window with the button or shortcut.
- Report rejected playlist selections without repeating cancellations. On WebDAV, keep the current episode and nearby entries in deep folders when the reply reaches its size limit (WebDAV 0.1.9).
- Use the current seekability for folder skips after an event overflow. Sample the full timeline for MKV files with very large cue indexes.
- Keep new windows on the profile chosen at startup. Ask again if the portable import file list changes or a previously empty target would now be overwritten.
- Keep Settings shortcuts working after an appearance reset in the player. Report a failed plugin playback request once, including when the normal message queue is full.
- Restore the native chapter position together with the chapter list when a plugin releases the timeline or player events overflow.
- Prevent background plugin screenshots from replacing the clipboard while keeping file saves available.
- Resume automatic outro skips and continuous playback when a player event overflow follows frame stepping.
- Return a cancellation when a window reads a pending reply just after a plugin has been disabled.
- Ignore an empty IRIS_SETTINGS value consistently at startup and keep disposable test commands disabled for incomplete test profiles.
- Scan the whole timeline in fragmented MOV files and use the track’s PCM byte order when calculating loudness.
- Keep Tab in Settings from taking focus away from a form in the player.
- Respect progress clears from another window even while a save receipt is pending. Keep first-play progress when another window removes a favorite.
- Skip unplayable symlink targets when exporting M3U8 playlists. Match WebDAV subtitle names correctly when a language suffix affects Unicode casing (WebDAV 0.1.10).
- Release the annotation lock explicitly so launching another process on macOS cannot hide a newly saved rating from the next refresh.
- Keep progress cleared across window changes and shutdown until playback resumes or moves. Prune missing items against current records, and report incomplete cleanup in Settings and the sidebar.
- Preserve input focus across Settings clicks and plugin form refreshes. Keep cancellation notices distinct when two plugins use the same request number.
- Exclude audio cut from the MOV playback timeline when calculating loudness.
- Restore automatic outro skipping and continuous playback after an explicit Play command interrupts frame stepping, even if player events overflow.
- Report an unreadable history file when pruning missing items. Keep cleared progress from reappearing if another window has to retry reading the change.
- Avoid pausing a second window when an event overflow occurs during frame stepping. Keep explicit Play and manual seeking available.
- Keep the initial error visible when a plugin replies after an origin approval has failed.
- Use the playback timeline for loudness when a MOV audio track ends before the video.
- Refresh imported ratings even when another process starts during the import. Keep the active field in the right window when submitting sidebar forms or dismissing menus.
- Keep a paused position cleared across queue replay, profile imports and late background writes. Preserve readable history when the profile directory does not allow rewriting the file.
- Include plugin source root bookmarks in settings backups and show imported ratings before releasing the import lock.
- Stop the loudness curve at the end of a shorter audio track during linear decoding.
- Keep keyboard navigation in the active panel window. Prevent plugin request failures from dismissing unrelated installation reviews.
- Keep the cut-in queue position while a plugin resolves the next item. Save a fresh playback position when resume and pause arrive together after a reset.
- Show saved favorites and recent titles even if the history lock cannot be opened. Block changes until a locked read succeeds.
- Preserve bookmarks with an explicit empty folder ID and refuse to overwrite invalid plugin locations.
- Share imported annotation revisions across windows even when a background read prevents an immediate refresh.
- Keep keyboard focus on visible fields in narrow note previews and detached panels.
- Distinguish source requests from independent plugin permission requests that reuse the same number.
- Keep the last selected subtitle for each slot when loading several files, and distinguish literal backslashes in Unix paths.
- Avoid duplicate subtitle loads and respect manual track selection while external tracks are still loading.
- Save the final seek from the presenter console without writing each intermediate preview.
- Keep consecutive plugin authorization prompts associated with the original browse request.
- Respect progress cleared by another window after regaining write access. Reject invalid percent escapes in plugin bookmarks before saving.
- Hide private photo markers in the command palette and clipboard exports.
- Skip hidden image captions during keyboard navigation and prevent an old caption from being applied to a different picture.
- Preserve the original playlist when stepping back through a long cut-in queue.
- Keep subtitles hidden when adding an external track fails, and respect visibility changes while tracks load.
- Prevent a cancelled browse request from reopening authorization in the same plugin response.
- Keep known progress when a history refresh encounters a damaged file, so repairing it cannot revive an old paused position.
- Revoke plugin access to photo annotations when privacy mode is enabled, including pending results.
- Dismiss Markdown tools when a plugin switches a document to plain text, preserving the text and selection.
- Reject damaged HTTP bookmarks before exporting a backup, while keeping valid private links local.
- Preserve the interrupted playlist when pressing Previous again while a local file, archive entry or plugin stream is still loading.
- Keep the directory scroll position steady across background plugin task state updates during pagination, and retain played items in place in the source playlist with progressive grayed titles and progress underlines reflecting watched progress across sessions.
- Keep playlist episode ranges aligned with episode numbers when an episode is missing. Scrolling and keyboard navigation now follow the same rows.
- Preserve user `On End` playback settings (such as Play Next) when using the built-in Cinema preset across restarts (#393). Open a collapsed sidebar as an auto-dismissing overlay drawer when Windowed Edge-Hover Sidebar or Fit Window to Video is active so browsing WebDAV/plugin sources hides on playback and keeps window fitting enabled (#392, #394). Render toast notifications inside the Settings window and fall back to the default directory with error feedback when the native save dialog rejects an initial directory (#376). Create the shared Windows D3D11 video device with `VIDEO_SUPPORT` and multithread protection and pin Windows `hwdec-threads` to `1` to prevent intermittent `d3d11va` frame corruption (#391).
- Show a primary and a secondary subtitle track at once: pick tracks and load files for each slot from the subtitle popover or settings, and set the secondary subtitle position independently. Drop a subtitle file on the upper half of the video for the secondary slot or the lower half for the primary slot; both halves stay labeled while dragging and only the hovered half is highlighted. In fullscreen and frameless windows the secondary subtitle moves below an overlaid titlebar without changing its saved position. When Follow Primary is enabled, the secondary subtitle stacks directly above the primary subtitle and follows its position with an adjustable gap (#371).
- Expand a notebook panel over the whole window. The video moves into a left column with its subtitle as text below, audio shows only its name and subtitle, and the sidebar button folds the column. Opening a notebook with nothing playing starts expanded.
- Plugins can ask for a separate permission to read audio from the current local video, in segments of up to 15 seconds. Reading stops when the video or audio track changes and is unavailable in privacy mode. The host supports manifest API 0.1.5.
- Plugins can ask to read specific files in your home folder, such as another tool's sign-in. The installation prompt lists every file, access is read-only, and a changed list needs approval again.
- Resume long plugin streams without ending early. Retry the same episode after a failed open and resume each episode at its own position. Keep the latest pause and seek position across quality changes. Stop playback when the source of the current episode is removed.
- Ignore stale directory clicks and queue actions after a refresh or reorder. Keep artwork and playback details consistent across directory, queue and history rows. Return to the right item after removing an interruption. Keep unplayed items in the queue when opening a stream or replaying a history item fails.
- Save the confirmed position in notes and discussions after rapid seeks. Refresh same-second highlights and keep the reading position and translation choice when switching audio tracks.
- Revoke audio analysis on rapid track changes, restore decoder details even when paused, and update the meter when the signal falls silent.

## [v0.0.61] — 2026-12-25

- Keep the window size and position restored by the system when leaving fullscreen with a double-click or Escape (#361).
- Keep Pause After Current selected after playback ends. Playing a manual queue row keeps the entire list, including the last item. Drag rows to reorder, or drop files on the upper or lower half of a row to insert before or after it (#347).
- The second-screen presenter console opens the player’s playlist. Switch to Directory to browse the current folder separately (#324).
- Choose Prefer Iris thumbnails in Windows settings when another provider handles some or all supported formats. Turning it off restores previous bindings unless another app has since taken over (#335).
- Position audio-only subtitles from top to bottom and use the available window width for wrapping (#339).
- Default to stereo for new configurations so multichannel audio is mixed down for headphones and two speakers. Existing channel selections stay unchanged (#344).
- Keep scrolling comments on the display refresh cadence when the player stays visible behind another active window or in low power mode.
- Return keyboard shortcuts to the player when leaving sidebar search or opening a result. Keep the filter text and show the caret only while editing.
- Show plugin covers on sidebar folder rows, in a portrait slot for posters. Badges and actions move below the title, so long names stay readable.
- Move Settings into its own resizable window. Keep watching and controlling the player while adjusting preferences, including on a second display (#361).
- Plugin workbenches can use the player’s queue, synchronized text and audio analysis. Plugins can also provide dockable panels, rich content, multiline editing and video notes. The host supports manifest API 0.1.4 and continues to load existing 0.0.3 and 0.1.x plugins through 0.1.4 (#351, #356, #359).

## [v0.0.60] — 2026-12-24

- Drag media onto the Playlist tab or an empty area to append it, or onto a queue row to insert it before that item. The playing item keeps its number and stays highlighted in place (#347).
- Use `Alt+Shift+1/2/3/4` for 0.5×, 1×, 1.5× and 2× video windows, or `Alt+Shift+0` to fit the desktop. With Fit Window to Video enabled, `-` and `=` resize the window with the picture (#344).
- Press Space to advance a still photo, pause an animation or stop a slideshow. Set a photo as your desktop background from its context menu (#331). Copy media details or save them as UTF-8 text, including available photo EXIF, outside private mode (#332).
- Play 8-bit and 10-bit AVS3 video using software decoding on macOS and Windows. AVS2 remains unsupported (#325).
- Enable optional video thumbnails in Finder and Windows File Explorer without changing the default player. Windows requires the installer (#335).
- Remember playback preferences across media, add portable and single-window modes, support configurable speed steps and display subtitles during audio-only playback (#336, #339, #340).
- Make snapped windows easier to drag away on Windows (#329, #343), switch presentation displays with F11/F12 (#324) and add drag-to-install guidance to the macOS disk image (#330).
- Stabilize scrolling danmaku and improve HLS live stream startup (#266). Let separately installed plugins share workbench tools and confirm actions per window with plugin API 0.1.2 (#338).

## [v0.0.59] — 2026-12-23

- Add a dual-screen fullscreen Presenter Control Window (`投屏控制台`): throwing fullscreen onto another display (e.g. `F12` or titlebar display `2`) opens a lightweight companion console on the original operator screen for play/pause, timeline scrubbing with live remaining time, mute/volume/speed control, silent file/list switching without flashing OSD on the audience screen, and clean fullscreen exit that returns the windowed player to the operator screen (#324).
- Protect photo windows (`WindowOccupancy::Photo`) in multi-window routing so double-clicking or externally opening another photo cascades into a new window instead of replacing the current photo, and let external empty launches (e.g. Windows desktop/Start Menu shortcut) reuse an idle background window or open a new cascaded empty window when the focused window is busy (#326, #327).
- Keep the pinned Media Info card border neutral (`line_strong`) instead of highlighting the entire card outline in accent orange, relying on the accented Pin button to indicate pinned state (#328).

## [v0.0.58] — 2026-12-23

- Add an optional `simultaneous_playback` setting (Settings → Playback → Allow Simultaneous Multi-Window Playback, off by default) synced across windows so multiple windows can play video or audio at the same time while keeping exclusive active playback as the default (#277, #321).
- Fix macOS 1-frame solid-red flashes during live window resize by setting an opaque black backdrop on `IrisVideoLayer` and keeping the layer drawable (with `force` armed upfront) across `set_frame` and reveal Core Animation transactions (#320).
- Keep the Media Info card on the same default side in fullscreen as windowed mode, make it draggable via its header (double-click to reset) with a Pin toggle that resists `Esc`, keep `TopCenter` OSD pills (such as `+5s`) truly centered across the viewport unless overlapped, and let fullscreen `Esc` exit fullscreen directly while keeping Media Info open (#319).
- Upgrade bundled `iris.webdav` to `0.1.3`: filter unsupported non-media files before filename/capacity checks, raise filename limit from `256` to `1,024` UTF-8 bytes (covering full CJK filenames and clamping subtitle attachment labels to `256` bytes), and raise directory `PROPFIND` limits to `32 MiB` / `524,288` XML nodes / `8 MiB` cache / `60s` timeout so large folders load reliably (#317).

## [v0.0.57] — 2026-12-23

- Sync Windows viewport sizing, DPI, and restore bounds cleanly across multi-monitor fullscreen switches.
- Fix custom plugin workbench component slot scoping and horizontal toolbar layout width.
- Cloak Windows windows via DWM before video-surface teardown on close so the video frame and window chrome vanish together without empty-frame residue.
- Switch the bottom control bar to an auto-hiding hover overlay during fullscreen playback (including `Standard` + `Always`) so video fills the entire screen without pillarboxing.
- Add standard bottom-up `CF_DIB` alongside `PNG` and `CF_DIBV5` on Windows screenshot clipboard copies for broad Windows 11 Clipboard History (`Win+V`) and desktop app compatibility, allow shared read access while decoding freshly saved screenshots, and surface clear feedback when Privacy Mode pauses clipboard writes or when 100% volume reaches the default ceiling before enabling 200% boost.
- Map `0–100%` volume linearly in amplitude (`20%` ≈ `-14 dB`, matching browser and mainstream media players) while preserving the `100–200%` boost ceiling.
- Display the normalized video codec badge (such as `H.264`, `HEVC`, `AV1`, `VP9`) alongside resolution and decode mode in the title bar.
- Allow dragging any unzoomed non-fullscreen viewport area to move the window in both standard and frameless modes, and add DPI-aware Windows magnetic window edge snapping to monitor work areas and sibling Iris windows (hold `Shift` to bypass).
- Snap centered 1:1 Windows native photo rendering to whole physical pixels under fractional DPI scaling so 1 px details stay crisp.

## [v0.0.56] — 2026-12-22

- Add an inline After Playback mode picker directly to the viewport right-click menu.
- Copy saved video and photo screenshots to the clipboard by default, with a setting to toggle clipboard copy under Playback → Screenshots.
- Support multiple keyboard shortcuts per action in Settings → Shortcuts (`extra_bindings`), and allow hold-to-boost on any unmodified key bound to seek forward.
- Add hold-to-boost toggle and speed-rate controls directly inside the playback dock Speed popover while keeping mouse-wheel speed scrolling unchanged.
- Normalize container and short video codec names in Media Info, distinguish stream average bitrate from live bitrate, split dropped frames into VO and decoder counts, and add a transparent text-only Stats HUD toggled with `Shift+I`.
- Raise the safe volume boost ceiling to 200% with piecewise volume-bar precision, surface the Volume Boost toggle in the Audio popover, and support right-clicking the volume control to reset to 100%.

## [v0.0.55] — 2026-12-22

- Replace the Windows PowerShell update swap script with a native Rust swap helper for faster, self-contained updates.
- Dock the `Standard` + `Always` bottom control bar below the video viewport so controls stay visible without covering video content.
- Fix `Shift` + mouse wheel shortcuts on Windows and macOS when the system remaps shifted vertical scrolling to horizontal deltas.
- Add opt-in hold-`→` temporary playback speed boost (`2×`, `2.5×`, `3×`) alongside an unbound-by-default `hold_speed_boost` shortcut.
- Surface dormant plugin source summaries (including saved WebDAV servers) immediately in Browse Home, the sidebar, and the command palette, and queue early plugin commands while plugins finish loading at startup.
- Add opt-in windowed edge-hover sidebar reveal with a 180 ms dwell debounce.
- Eliminate the 1 px transparent gap below the bottom control bar at fractional DPI scaling (such as 125%).
- Reduce playback disk I/O with event-driven progress persistence, local in-memory read-ahead caching, rate-limited mpv warnings, buffered log writes, and skipped no-op record rewrites.
- Harden UI overlay stacking, modal guards, focus and drag teardown, D3D11/Win32/photo/plugin state machines, and official plugin state handling.

## [v0.0.54] — 2026-12-21

- Unify modal stacking order so Enter, Escape, and focus handling stay locked to the visible top dialog or prompt.
- Synchronize plugin playback-stop notifications and subtitle revision tracking so active plugins stay aligned with playback state.
- Keep multi-window playback yield symmetric when starting or resuming media across windows.
- Apply consistent bidirectional text and path sanitization across dialogs, logs, and plugins, alongside unified fail-closed write guards for persisted state.
- Localize built-in workbench preset labels and descriptions and unify workbench bar drag behavior.
- Advance the plugin API and bundled official plugins to `0.1.1` while remaining compatible with `0.0.3` and `0.1.0` plugins.
- Bound decoded UI image and SVG caches and harden Windows updater test reliability.

## [v0.0.53] — 2026-12-21

- Build the bundled macOS libmpv without the standalone Swift UI so older macOS runtimes can load it. Keep native subtitle language discovery and VideoToolbox playback.
- Keep the displayed video frame during Windows window resizing and restore the saved position across launches. Hide the video surface when its desktop is inactive.
- Reveal the title bar at the top of full-screen playback on Windows, with minimize, exit full screen and close controls.
- Release the Windows virtual desktop interface before shutdown to prevent a crash when closing a photo.
- Reduce dark edges on small Windows icons against light backgrounds.
- Keep split-view photos visible when restoring a smaller window on Windows.
- Continue shuffled slideshows past unreadable photos across album boundaries.
- Preserve confirmed plugin state during recovery, uninstall and the first run after reinstalling. Report cleanup failures and retain the installation record for a retry.
- Report which part of an update check failed and retry temporary DNS, proxy and connection errors without exposing signed URLs.

## [v0.0.52] — 2026-12-21

### Updates

- Accept complete fixed-length HTTPS responses when a CDN closes without a TLS `close_notify`.
- Keep genuinely truncated update manifests fail-closed.

## [v0.0.51] — 2026-12-21

### Windows playback

- Synchronize the video underlay with the window during resize, restore, virtual desktop return, and pure window moves.
- Avoid detaching the video layer during a pure drag, removing the repeated black flashes.

## [v0.0.50] — 2026-12-21

### Maintenance

- Rebuild the Windows package after the updater transport hardening for end-to-end incremental-update verification.

## [v0.0.49] — 2026-12-21

### Update transport

- Identify manifest, signature, and GitHub API requests with an Iris updater `User-Agent`.
- Allow five bounded manifest attempts within a 45-second deadline so transient Windows CDN connection closures do not fall back to an unusable API response.

## [v0.0.48] — 2026-12-21

### Windows playback and updates

- Reveal the Windows video underlay only after the matching shell frame is presented, and flush DWM after resize presents to keep borders and video aligned after sustained playback.
- Retry transient release-manifest and signature transport failures within a bounded budget while preserving fail-closed behavior for limits, cancellations, client errors, and integrity failures.

## [v0.0.47] — 2026-12-20

### Updates

- Retry transiently truncated release-asset downloads within a bounded time budget before reporting failure.
- Discard each incomplete package before retrying and keep integrity verification fail-closed.

## [v0.0.46] — 2026-12-20

### Windows playback and media

- Synchronize the native video underlay with the shell frame during resize, maximize, restore, and virtual-desktop transitions.
- Persist video and audio equalizer adjustments across media changes and restarts.
- Clarify subtitle scaling limits for bitmap and ASS/SSA subtitles.

### Release safety

- Run the live community-plugin compatibility gate for every packaged build, including local or ad-hoc releases.

> **Release note:** Version **v0.0.11** consolidates the continuous `v0.0.8`–`v0.0.11` development milestones (skipping intermediate `v0.0.8`–`v0.0.10` release tags).

---

## Unreleased

- Iris accepts plugins built for API 0.0.3 throughout the 0.1 series. Source errors identify whether Iris or the plugin needs an update.
- Release builds check the current community directory and published plugin archives against the packaged app.

## [v0.0.45] — 2026-12-20

### Windows playback and window state

- Keep the video underlay aligned with the Iris frame during minimize, restore, maximize, and resize transitions.
- Hide and re-home the video underlay when Windows Virtual Desktop changes, so an inactive desktop cannot leave an unusable overlay behind.

### Updates

- Clear obsolete update packages, staging directories, and partial downloads after a successful installation and relaunch while preserving the swap audit log and recovery material on failure.

## [v0.0.44] — 2026-12-20

### Reliability and privacy

- Prevented private media progress and queue-return anchors from becoming public after leaving privacy mode.
- Hardened fail-closed persistence when source summaries, queues, or history records are malformed or changed concurrently.
- Propagated cancellation through updater staging, ZIP extraction, and delta reconstruction.

### UI and playback

- Stabilized UI identities for filmstrips, galleries, sidebar rows, menus, presets, plugin controls, and timeline ranges so refreshes cannot retarget stale clicks.
- Bounded extreme window geometry and mpv FFI decoding, including defensive cleanup for malformed node payloads.

### Plugins and release safety

- Rejected case-colliding plugin IDs, duplicate official permissions, and unsafe media SDK archive paths.
- Added release provenance checks, pinned workflow linting, package startup smoke tests, and retry-safe artifact handling.

## [v0.0.43] — 2026-12-17

**Iris now requires plugin API `0.0.3`.** Third-party plugins and themes built for earlier versions need an update before they can load. Check for compatible versions in **Settings → Plugins**. The bundled WebDAV and Guides plugins are ready to use. Plugin authors can see the [updated plugin guide](https://github.com/Alpenl/iris/blob/v0.0.43/docs/PLUGINS.md).

### Playback and photos

- Starting or resuming audio or video pauses playback in other Iris windows. You can still browse photos and animations while listening to music.
- Turn on **Dock Precision Controls** in **Settings → Appearance → Window & Controls** to step through video one frame at a time or loop a section of audio or video. The **Study** preset enables these controls by default. Frame stepping is also available from **More** and the video’s right-click menu.
- Local files start loading while Iris prepares a new window. On Windows, large static WebP, BMP and single-page TIFF images open faster, and very wide or tall images fit the window more reliably.

### Workbenches and recovery

- Plugins can provide a custom workbench for each window. Review the workbench before switching, then move the pointer to the top of the window to exit. Playback keeps its position.
- You can add a media source from an empty source list. In workbenches with a single playback page, opening a local video takes you straight to that page. Going back to the catalog and returning preserves playback.
- If a plugin prevents startup, quit Iris and launch it with `--safe-mode`. You can disable or remove the plugin, then restart normally. Local photo viewing and ratings remain available in Safe Mode.

---

## [v0.0.42] — 2026-12-14

### Browsing plugin lists

- Scrolling through Bilibili and other plugin lists now keeps your place and keyboard focus when the next page loads. The list no longer jumps back to the playing item or the first row.
- The “Load more” row shows progress without shifting the list down.

---

## [v0.0.41] — 2026-12-13

**Iris now requires plugin API `0.0.2`.** Third-party plugins and themes built for `0.0.1` need an update before Iris can load them. WebDAV and Guides ship with this release and already use the new API. Plugin authors can follow the [migration guide](https://github.com/Alpenl/iris/blob/v0.0.41/docs/PLUGIN_API_0_0_1_MIGRATION.md).

You can update directly from v0.0.39. The v0.0.40 build stopped before publication because the macOS signing tool could not find the temporary keychain.

### Photos and playback

- Supported local photos now open in the native viewer by default. A preview appears while finer detail loads. Iris falls back to mpv for unsupported formats, sizes or color profiles.
- Switching to mpv keeps photo rotation, mirroring and privacy choices. Changing shortcut presets respects custom navigation keys so turning the page no longer rates a photo by mistake.
- Frameless windows now fit the video even when its dimensions arrive after you switch modes or close the sidebar. Resizing the window yourself cancels the pending adjustment.

### Controls and plugins

- Narrow windows move plugin actions into the More menu. Short windows scroll the active form field into view. Switching WebDAV sign-in methods keeps typing in the form and clears outdated connection results.
- Repeating a WebDAV connection test no longer blocks saving. Plugin updates wait until all windows have finished streaming from that plugin before replacing it.

### Settings and updates

- The two-row control bar has been retired. If Iris cannot read a preset, it keeps the original file, loads the readable presets and blocks incomplete exports. You can still restore settings separately.
- Importing a full settings backup as a shortcut file leaves your shortcuts intact.
- Iris checks the staged app again before installing an update. On macOS, the first update to a persistent self-signed certificate may prompt for Keychain access. Later updates signed with the same certificate can usually reuse that permission.

---

## [v0.0.40] — 2026-12-13 (unpublished)

The macOS signing step failed before publication. All changes are included in v0.0.41.

---

## [v0.0.39] — 2026-12-13

### Frameless windows

- Switch between standard and frameless windows with the button next to the workspace picker. The full top bar stays visible on the home screen and while the sidebar is docked. When watching media on its own, move the pointer to the top edge to reveal the same controls without shifting the picture.
- Entering frameless mode or closing a docked sidebar now fits the window to the video once. This removes the extra space left by the sidebar when the screen and minimum window size allow it. Your continuous fit preference stays unchanged.
- Narrow windows keep the sidebar in a drawer. Opening or closing it leaves the window size alone.

### Controls

- Find the sidebar button on the same side of the top bar in both window modes. The media controls keep their space for playback, photo tools and plugins.
- The media inspector stays clear of the top bar, and opening the workspace menu keeps its button visible.

---

## [v0.0.38] — 2026-12-13

You can update directly from v0.0.35. Packaging checks stopped v0.0.36 and v0.0.37 before publication. We restored a missing dependency license and registered the Windows system library used to check display color profiles. CI now checks both before tagging.

### Browse and compare photos

- Press `Shift+G` to see the current selection as a gallery. Press Enter or double-click a photo to open it. Esc returns to the same spot. Sort a local folder by date taken, or press `I` to see dimensions, camera, lens and exposure details when available.
- Use the arrow keys to browse photos without jumping into videos. Page Up and Page Down include other media. Press `G` for the filmstrip, `P` for a slideshow and `Shift+P` to shuffle. Each slide gets its full interval once the photo is ready. Zooming in pauses the slideshow.
- Double-click a detail for a 1:1 view under the pointer. Click the zoom percentage to choose a scale or fit a long image to the window width. Select a dark, light or checkerboard background for transparency.
- Press `C` to compare two local photos from the same folder. Zoom and pan both sides together while browsing on the right. Hold `Z` to inspect a detail or press `K` to keep the view between photos.
- Local GIF, APNG and animated WebP files loop automatically. Press Space to pause or resume. Iris can also preview supported local RAW and JPEG XL files. The WebDAV plugin now lists APNG files as photos.

### Pick and copy photos

- Rate photos with `1`–`5`, clear a rating with `X` or mark a photo as rejected with `Shift+X`. In mpv Classic, hold Cmd on Mac or Ctrl on Windows with the number keys. Ratings, color labels and reject marks stay in your profile. You can undo and redo edits without changing the originals.
- Press `I` to filter by rating or color, hide rejects or advance after rating. Right-click to copy an image, a file or all filtered originals to a folder. Iris gives conflicting copies new names. Privacy mode hides personal marks and disables editing and copying photos.

### Playback and performance

- Set intro and outro lengths for local videos in the same folder under Settings → Playback → Video ([#250](https://github.com/Alpenl/iris/issues/250)). You can still rewind into the intro or seek into the credits. The rules are inactive in privacy mode.
- Rapid timeline clicks, drags and the next keyboard seek follow the latest target on seekable videos of known length. Timeline previews reuse work at the same position and limit decoder threads.
- Moving between photos and videos in a large local folder reuses the file list and row index. The filmstrip follows rapid selections while Iris skips intermediate loads.
- Try **Native (Experimental)** in the zoom menu to prefetch nearby local photos and show a fitted preview before decoding more detail. Ordinary stills continue to use mpv by default. Photo details indicate when only a reduced preview is available.

### Fixes and recovery

- Skip past a damaged photo without accidentally rating the previous image. Rotating a mirrored photo preserves all four corners. Missing capture dates no longer default to the file modification time.
- If Iris quits during a backup import, the next launch attempts to restore the original settings, shortcuts, bookmarks and presets. If recovery cannot safely finish, Iris preserves the files and explains why startup stopped.
- The always-on-top button matches the neighboring window controls on macOS and Windows. A pinned window keeps its pin symbol visible. Plugin themes `nord` and `warm` now select Glacier and Studio throughout the interface.

### Development and release checks

- Use `scripts/dev.py test photo` for focused tests. Add `--desktop` on an isolated desktop, `--matrix` for the generated image corpus and `--collection` for gallery, animation, copying, previews and reading checks. Check coverage with `report --require-photo` and `report --require-collection`.
- Use `bench photo` and `compare --photo` to compare runs. Export results with `report --bundle` and check the archive with `verify-bundle`. Inspect disk usage with `disk` or preview unused incremental caches with `clean`.
- Release checks compare installed files with the update ZIPs and exercise the previous updater against the signed candidate. Resumed uploads verify existing assets before adding missing files.

## [v0.0.35] — 2026-12-12

### Queues and privacy

- Queues and local playlists now support up to 10,000 items and 8 MiB. Iris warns when changes cannot be saved.
- Saving the shared queue preserves edits and Play Next insertions from other windows.
- Leaving privacy mode restores the previous queue. Folder scans, playback progress and pending history edits respect privacy changes across windows. Old preview jobs can no longer bring back cleared images.

### Settings, backups and updates

- Iris protects settings it cannot safely rewrite, offers a retry after a failed save and warns when a privacy change applies only to the current session. Settings also shows when log writes fail or recover.
- If a backup import fails, Iris restores the original files and identifies any sections it could not recover. Iris asks for confirmation before recovering supported sections of v0.0.11 backups and keeps your current custom presets.
- On macOS, the updater restores the previous app if installation fails or macOS rejects the new app at launch.

### Playback and windows

- Media details and the close button stay below the top controls on hover ([#245](https://github.com/Alpenl/iris/issues/245)). The bottom controls now fit at larger interface sizes. Frameless windows show the sidebar hint only when the sidebar is hidden.
- On macOS, the blue always-on-top button sits beside the three native window buttons. All four reveal their symbols together in standard and frameless windows.
- Plugin media streams continue reading after short HTTP 206 responses. Unavailable recent items now offer plugin setup and removal actions.
- Switching media clears old playback errors and favorite notifications. Iris reports the correct dimensions on load. Rotation and mirroring skip audio and empty windows and preserve the previous orientation if the player rejects the command.
- Iris frees preview textures as they leave the cache and avoids duplicate cleanup of plugin SVG images. The command palette finds interface sizes and runs the correct sidebar commands.

### Development and release checks

- Local checks and CI share one set of file selection rules. CI discovers Python tests and reports which ignored Rust tests ran and which still need manual verification.
- Plugin checks reject empty test runs and compare the plugins loaded by Iris with the published content digests. GitHub Releases and signed update manifests now share the same changelog entry.
- Fixed reentrant input dispatch in devtools, improved window size and inspector checks, and recorded clean shutdowns before macOS exits.

---

## [v0.0.34] — 2026-12-12

### Added
- **4-Tier UI Size (`Small` / `Standard` / `Large` / `Extra Large`, PR #243)**:
  - Replaced the continuous `ui_font_scale` slider and theme `density` multiplier with four deterministic integer size tiers (`Small`, `Standard` default, `Large`, `Extra Large`) scaling typography, icons, control heights, row height, dock height, and titlebar height together (Windows standard titlebar bumped from `30px` to `32px`), while keeping fixed system window control glyphs crisp.
  - Added customizable shortcuts (`Cmd/Ctrl+=`, `Cmd/Ctrl+-`, `Cmd/Ctrl+0`, active inside Settings as well), Command Palette actions, automatic migration from legacy `ui_font_scale` in `settings.conf` and `presets.json`, proportional scaling for plugin theme metrics, and `ui_size`/`sizes` fields in `ui_json`.

### Fixed
- **Full-Canvas Windows Application Icon (PR #242, Fixes #241)**:
  - Added dedicated borderless Windows icon masters (`Resources/AppIcon-windows.svg` and simplified `Resources/AppIcon-windows-small.svg` for `16–32px`) and rebuilt `crates/iris/app.ico` with 15 DPI frames (`16`–`256px`) so taskbar, desktop, and Start Menu icons fill the canvas cleanly at `100%`–`200%` scaling.
- **Full Audit Remediation Across Updater, Plugin Host, Player, Persistence & UI (PR #244)**:
  - **Release CI & Updater / Platform**: Fixed the `media-sdk-release.yml` stale-lock deadlock; hardened Windows swap scripts with cross-volume fallback, directory retry moves, per-file rollback tracking (`$rollbackOk` preserves backup on partial failure), Inno uninstall registry gating, and `WindowsDirDelta` `delete-list.txt` validation; cleaned `$STAGE_LOCAL` and verified executable before macOS swap; switched ZIP/delta extraction to two-pass symlink validation; fixed macOS `begin_window_drag` object retain (`StrongPtr::retain`) and Windows minimized-window (`IsIconic`) bounds guard.
  - **Plugin Host & Official WebDAV Plugin**: Blocked `net_hosts`-only 302 cross-origin public redirect escapes and scoped `RequestGrant` per HTTP range request; fixed `ReadLease::drop` slot release ordering; cancelled in-flight `SourceRequests` on reload/upgrade and prevented uninstall-vs-upgrade resurrection races; fixed `iris-plugin-webdav` `probe_completed` stale-config and `seq`-mismatch races (rebuilt `Resources/Plugins/iris.webdav.irisplugin`); fixed chunked `200 OK` early EOF handling, dev sideload `HostBytes` accounting + Windows reparse-point rejection, and GitHub updater manual-check upgrade + `latest.json` same-repo prefix enforcement.
  - **Player, Persistence & UI**: Hardened HLS hook ordering (`demuxer=lavf`), `QueueOverflow` resync, `Idle`/`Failed` guards, and abortable bounded `VideoPreviewService` shutdown + `clear_all()`; made `records.tsv`/`recent.tsv` strictly fail-closed on corruption; migrated legacy backup `chrome_style` custom presets; blocked `queue.json` persistence and cleared preview caches in privacy mode; synced `PresetRuntime` across windows; hardened log redaction; cleared remaining `Display::Block` layout traps, fixed floating-sidebar fit-to-video calculations and inline plugin form layering, and synced architecture/plugin docs and script gates.

---

## [v0.0.33] — 2026-12-11

### Added
- **One-Shot Fit-to-Video on Entering Frameless Mode (PR #240)**:
  - Entering Frameless mode (`Standard → Frameless`) now performs a one-shot window resize so the active video viewport tightly matches the video's aspect ratio (eliminating black bars while preserving approximate area and window center, without altering the persisted Fit-to-Video setting or locking subsequent manual resizes).
  - When a docked sidebar is open, keeps the sidebar open and refines responsive sidebar width so the video canvas beside the sidebar tightly hugs the video aspect ratio.

### Fixed
- **Settings Segmented Controls Layout Regression (PR #239)**:
  - Restored `.flex().flex_col()` on `#settings-scroll` (with padding on the inner `.w_full().flex_none().flex().flex_col()` wrapper) and converted `setting_row`'s right control container from `Display::Block` to flex so `segmented` option strips render on a single horizontal row without wrapping or overlapping, while preserving full `34px` height for scrollable settings search fields.
- **~40× Faster Windows Post-Update Swap & Log Diagnostics Fixes (PR #238)**:
  - Replaced slow per-file PowerShell `Get-ChildItem` recursion over `compliance/rust-licenses/` (~10.2s) with same-volume atomic `[System.IO.Directory]::Move` subdirectory swaps (with reverse-order rollback and per-file fallback) plus `.NET` `Directory::Enumerate*` and per-phase millisecond timing logs in `swap.log`.
  - Stopped mpv playback / issued `loadfile replace` before cancelling the previous plugin loopback HTTP relay on media switches, eliminating spurious `ffmpeg/error: http: Stream ends prematurely` and `Packet corrupt` errors.
  - Deduplicated Windows `update_display_profile` calls when monitors share the same ICC profile, downgraded expected shutdown `Cancelled` notices/plugin update check cancellations from `WARN` to `DEBUG`, added a 60s identical-message cooldown (`suppressed_since_last`) for guest plugin logs written to `events.jsonl`, and synchronously queried fallback video dimensions when `media_loaded` fires before `video-out-params` arrive.

---

## [v0.0.32] — 2026-12-11

### Added
- **Standalone Frameless Window Toggle Button & Retired `minimal` Preset (PR #237)**:
  - Added a dedicated `Icon::Frameless` (`Resources/Icons/frameless.svg`) toggle button beside the preset pill in the titlebar (preserving the Windows `[Pin, Min, Max, Close]` 4-control cluster) and mirrored it in the frameless sidebar crown and bottom fallback strip, so users can toggle frameless mode freely on top of any active plugin/workspace preset.
  - Removed the redundant built-in `minimal` preset from `PresetManager::builtin_presets()` while migrating legacy `active_preset = minimal` on startup and portable backup import to `default` + `WindowFrame::Frameless` (without clobbering any user-defined custom preset named `minimal`).
- **About Settings Tab (PR #237)**:
  - Added a 7th Settings navigation tab **About** (`SettingsTab::About`, accessible via `1..=7`, `[` / `]`, and global settings search), moved Software Version & Auto-Update into it, and added direct links to the GitHub repository (`Alpenl/iris`), plugin organization (`iris-plugins`), Releases, Issues, and private Security Advisories.

### Fixed
- **Settings Input Compression, Highlight Polish & Plugin Display Names (PR #237)**:
  - Added `.min_h(field_h)` to `render_text_field` and `.flex_none()` to the `#settings-scroll` content wrapper and left-rail search box so Taffy no longer squashes the Plugin Directory search bar (`34px`) or other settings text fields when tabs overflow vertically.
  - Scoped the Appearance custom-font Apply button highlight to unapplied edits (`fonts_dirty`), toned down the installed-card button highlight in Plugin Discover, switched remaining plugin install/uninstall/update toast messages to use `display_name` instead of raw plugin IDs, and removed the trailing ellipsis on the Settings Presets primary button.

---

## [v0.0.31] — 2026-12-11

### Added
- **Independent Window Frame & Playback Dock Settings + Frameless Toggle (PR #235)**:
  - Split `ChromeStylePreference` into orthogonal `WindowFrame` (`Standard` / `Frameless`) and `DockStyle` (`Standard` / `Floating` / `DualRow`), simplified `FitWindowToVideoPreference` to `On` / `Off`, and decoupled plugin themes from window structure so themes contribute appearance hints only and offer a one-click layout suggestion in Settings → Appearance via atomic `set_window_layout`.
  - Wired `toggle_window_frame` (`Cmd/Ctrl+Shift+B`) across the keymap catalog, Command Palette, native app menus, and viewport context menu, and added one-time order-independent legacy `chrome_style` migration for `settings.conf` and `presets.json`.
- **Security Policy & Private Vulnerability Reporting Entry (PR #232)**:
  - Added bilingual `SECURITY.md`, linked private security advisory reporting in `.github/ISSUE_TEMPLATE/config.yml`, and referenced it in `CONTRIBUTING.md`.

### Changed
- **Release & CI Hardening (PR #233)**:
  - Added offline freshness validation to `scripts/release/fetch-media-sdk.py validate`, added a 10-minute timeout and stale-lock warning to the macOS Homebrew fallback in `.github/workflows/check.yml`, stabilized flaky concurrency/stream tests in `iris-app` and `iris-plugin-host`, and documented batch-release guidance in `AGENTS.md` and `docs/DECISIONS.md`.
- **README Workspace Layout & Dependency Summary (PR #235)**:
  - Clarified host vs. plugin crate grouping and dependency directions in `README.md` and `README.zh-CN.md`.

### Fixed
- **Play-Source Plugin Control Scoping & Control Bar / Sidebar Polish (PR #234)**:
  - Scoped media-source and URL-resolver plugin toolbar buttons and status badges to active playback from that plugin (`PluginController::playback_controls_visible`), tightened responsive toolbar caps (`2/4/8/12` across `<1120 / 1120 / 1440 / 1760`) so overflow buttons never push More/Fullscreen off narrow docks, unified stream-quality/audio-track/accent button styling, fixed large-card two-line title clipping in the sidebar, pointed titlebar breadcrumbs to the active playback source rather than the browsed sidebar folder, deduplicated "Continue Watching" on the empty viewport when visible in the sidebar, and cleaned up redundant button ellipses and plugin display names.

---

## [v0.0.30] — 2026-12-11

### Added
- **Privacy Mode & OS Recent Documents Suppression (PR #221)**:
  - Added a persistent `privacy_mode` setting and command palette / titlebar / Settings toggle that hides recent playback history in Browse Home and empty-viewport cards without mutating on-disk records, skips writing recent/resume history while enabled, and clears/suppresses macOS `NSDocumentController` and Windows Shell Jump List (`SHAddToRecentDocs`) entries.
- **High-Contrast Timeline Track, Seekbar Video Preview & Local Video Thumbnails (PR #223)**:
  - Raised timeline track contrast across built-in themes and added a headless `libmpv` `VideoPreviewService` (`VideoPreviewWorker`) powering live seekbar hover frame previews and bounded local video cover thumbnails in the sidebar, plus Windows file-association error localization.
- **WebDAV Servers as Top-Level Locations, Inline Form with Live Probe & Error Recovery (PR #226)**:
  - Promoted configurable/removable remote servers (such as WebDAV connections) to top-level entries in Browse Home 「位置」 with live connection health dots, an inline server configuration form with live WebDAV endpoint/auth probing, and actionable inline error recovery (`UpdateCredentials` / `EditSettings` / `Retry`).
- **Sidebar Phase 3 Responsive Drawer, Narrow/Compact Layouts & Playlist Polish (PR #224)**:
  - Completed Phase 3 of the two-page sidebar redesign: collapsed multi-tab source bars into a dropdown on narrow widths, refined compact header metrics and bottom/floating drawer behavior, and added watched-episode dimming using `Store::watched_ratio` and playlist anchors.
- **Double-Click / Middle-Click "Open File" Action (PR #227)**:
  - Added `MouseAction::OpenFile` (`open_file`) and `PointerCommand::OpenFile` so users can bind video double-click or middle-click to open the file picker in Settings.
- **Release-Build Plugin Developer Mode (PR #225)**:
  - Moved local plugin directory sideloading and hot reload out of `devtools`-only builds behind a default-off `plugin_developer_mode` setting (`设置 → 插件 → 发现`), preserving standard permission review on install and capability expansion.
- **`iris-api` & `iris-plugin-sdk` Crates.io Publishing & Trusted Publishing (PR #220, PR #229)**:
  - Enabled crates.io publishing (`publish = true`, metadata, and READMEs) for `iris-api` and `iris-plugin-sdk` with an automated `plugin-sdk-publish.yml` workflow authenticated via GitHub OIDC Trusted Publishing.

### Changed
- **Community Plugin Directory Decoupled from `iris-plugins` Org Ownership (PR #216)**:
  - Removed `PLUGIN_REGISTRY_ORG` owner filtering so community plugins hosted in any GitHub repository can be listed via `iris-plugins/.github/registry.json` PR review while keeping identical SHA-256 and permission review checks.
- **Async HLS Probe Offloaded from `MpvEventPump` (PR #218)**:
  - Offloaded `on_load` HLS manifest probing onto a bounded `HlsProbeWorker` thread pool with dual `CancelToken` cancellation so slow/stalled remote probes can never block `MpvEventPump` or `mpv_hook_continue` shutdown draining.
- **Windows x64 Live-Window QA Verification Record (PR #228)**:
  - Recorded `v0.0.29` Windows x64 live-window QA results in `docs/TESTING.md`.

### Fixed
- **MKV Embedded Zlib-Compressed Subtitles (PR #219)**:
  - Enabled `-Dzlib=enabled` (and enforced `#define HAVE_ZLIB 1`) in `scripts/release/build-media.py` for LGPL `libmpv` builds and added runtime `demuxer=lavf` fallback so zlib-compressed MKV subtitle tracks load reliably on Windows and macOS.
- **Request-Scoped Public HTTPS 302 Redirects for Confirmed Plugin Origins (PR #222)**:
  - Allowed confirmed plugin origins (such as WebDAV servers redirecting downloads to CDN object storage) to follow request-scoped public HTTPS 302 redirects while maintaining strict SSRF/private-network protections and sensitive-header stripping.

---

## [v0.0.29] — 2026-12-11

### Added
- **Two-Page Sidebar (`Playlist` / `Browse`) & Responsive Narrow-Window Drawer (PR #209, PR #212)**:
  - Reorganized the sidebar into two focused pages (`Playlist` and `Browse`), uniting local folders, plugin media sources, and plugin settings panels cleanly under the new sidebar architecture (`iris-app::sidebar_pages`, `iris::ui::sidebar::playlist`).
  - Added automatic responsive sidebar width sizing and an overlay drawer mode for narrow windows.

### Fixed
- **Play-Source Navigation Isolation (PR #208)**:
  - Kept `Next` / `Previous` playback stepping bound to the active playing source rather than jumping to another folder or source being browsed in the sidebar.
- **Overlay Scrim Theming & WebDAV Copy Clarity (PR #211)**:
  - Aligned overlay backdrop scrims with the active theme's `scrim` token and clarified outcome-focused user messages in `iris-plugin-webdav`.
- **Plugin Host Task Lease Quota Ordering (PR #214)**:
  - Released task quota reservations (`Reservation` and `ReadLease`) before decrementing `outstanding` in `TaskLease::drop` (`iris-plugin-host`), eliminating a race where a caller observing actor quiescence could still encounter leftover quota reservations.

---

## [v0.0.28] — 2026-12-10

### Changed
- **Fast Post-Update Relaunch (Windows & macOS)**:
  - **Windows (`iris-updater`)**: Replaced 100ms `Get-Process` polling and unconditional 150ms post-exit sleep with native Win32 kernel `Process.WaitForExit` + per-file retry on transient lock; replaced double full-tree ~100MB byte copies with O(1) same-volume `[System.IO.File]::Move` swap (keeping full rollback and cross-volume copy fallback); moved backup/staging cleanup, shortcut mtime bumps, `Add-Type`/`SHChangeNotify`, and `ie4uinit.exe -show` to run asynchronously after launching the updated `iris.exe`.
  - **macOS (`iris-updater`)**: Cut exit-wait polling interval to 50ms, skipped redundant whole-bundle `xattr -cr` on same-volume `mv` (already cleared during staging verification), and moved old-bundle/staging removal and `lsregister -f` to execute after `/usr/bin/open -n` launches the updated `Iris.app`.

### Fixed
- **Clear Legacy Plugin API Incompatibility Diagnostics (`iris-plugin-host`)**:
  - Detected unmigrated pre-`0.0.1` plugin archives (such as those containing the retired top-level `"presets"` array) during GitHub install, manual update check, and local `.irisplugin` review so Iris reports a clear localized API-incompatibility message instead of a generic malformed-package error, while silently skipping them during background update checks.

---

## [v0.0.27] — 2026-12-10

### Added
- **Unified 5-State Loop & Auto-Next Playback Modes (PR #201)**:
  - Replaced separate loop/auto-next toggles with a unified 5-state playback mode cycle (`Pause at End`, `Repeat One`, `Play Next`, `Loop Playlist`, `Shuffle`) persisted via `OnEof` and `QueueOrder`, exposed in the playback dock, Minimal-mode controls, viewport context menu, Settings, keyboard shortcut (`L` / `CyclePlaybackMode`), and plugin `playback_modes_v1` snapshots/commands (`set_playback_mode`, `set_queue_order`).
  - Added single-shot `Stop After Current` queue control, guarded natural-EOF auto-stepping against manual seeks/scrubs/frame-steps and single-item source playlists, cleared active `Repeat One` when changing queue order, and preserved `loop-file` across GPU reset reloads.
- **Plugin API v0.0.1 Decoupling, `iris-plugins` Discover Registry & Single Preset (PR #203)**:
  - Introduced `PLUGIN_API_VERSION = "0.0.1"` (`iris-api` / `iris-plugin-sdk`) with Cargo caret (`^`) SemVer compatibility checks across plugin install, review, load, and auto-update, while preserving read-only manifest fallback for `<= v0.0.26` installed plugins so they remain visible in Settings with localized API-incompatibility diagnostics and in-place GitHub upgrade eligibility.
  - Decoupled workspace versioning into 3 tiers: host crates follow `[workspace.package].version` (`0.0.27`), `iris-api`/`iris-plugin-sdk` stay on `0.0.1`, and official/example plugins use independent `0.1.0` versions so host version bumps no longer churn embedded `Resources/Plugins/` Wasm bundles.
  - Scoped the default community Discover catalog to the `iris-plugins` GitHub organization (`https://raw.githubusercontent.com/iris-plugins/.github/main/registry.json`), simplified plugin manifests from multi-preset `presets[]` to singular `preset`, and added Windows titlebar window-control refinements.

### Changed
- **CI Workflow Speed & Stability**:
  - Added `timeout-minutes` bounds to CI jobs and `cargo test` steps in `.github/workflows/check.yml`, enabled `cancel-in-progress` for superseded `push` runs on `main`, and documented batch-PR merge and release guidelines in `AGENTS.md`.

### Fixed
- **Plugin UI Scroll, Hover Ellipsis, Preset Escape Guardrails & Control HTTP Sync (PR #200)**:
  - Fixed sidebar plugin UI scrolling, captioned image flex shrinking, hover ellipsis clipping, preset popover anchoring on first open, and preset escape guardrails.
  - Fixed Control HTTP handle/quota retention across media-only generation advances in `iris-plugin-webdav`, mailbox readiness gating across window transitions, and immediate HTTP handle cancellation cleanup in `iris-plugin-host` without lock reentrancy.

---

## [v0.0.26] — 2026-12-10

### Added
- **Multi-Window Media Playback & Open Routing (PR #197)**:
  - Added multi-window support with `WindowManager`, cascaded secondary window placement, explicit `New Window` (`Cmd/Ctrl+N`, Windows AppMenu, and media context menu "Open in New Window"), and smart open routing (`iris-app::window_routing`): opening another video, photo, folder, URL, drag-and-drop item, or recent item while the active window holds a video, actively playing audio, or an in-flight media load opens in a new cascaded window instead of overwriting the current window (while idle windows, failed-media cards, static photos, paused audio, and in-window navigation reuse the current window).
  - Restored bounded multi-window plugin sessions (`MAX_PLUGIN_WINDOWS = 4`) on a shared `Arc<PluginHost>` with graceful native-only fallback for 5th+ windows, per-window `InlineSvgCache`, app-level singleton `PluginUpdaterHandle` / `UpdaterController` / macOS `MediaKeyBridge` / `IRIS_CONTROL` pipe, atomic ref-counted Windows `SleepPreventer`, cross-window workbench/plugin preset and theme sync, atomic `Store::refresh_from_disk` merges, and MRU-authoritative multi-window quit persistence.
- **Minimal Top Info Bar & Native-Style macOS Pin Traffic Light (PR #193)**:
  - Added a viewport-width Minimal-mode top hover info bar showing the media breadcrumb and playback info with window-drag and double-click zoom support.
  - Rendered macOS Minimal-mode `Pin` as a native-style 4th blue traffic light positioned from runtime native button geometry (`platform::next_traffic_light_slot`), and sized the Standard/Floating traffic-light spacer dynamically so sidebar toggles stay clear of the zoom light on macOS 27.
- **Exclusive Sidebar Plugin Presets (`exclusive_sidebar`, PR #194)**:
  - Added `PresetLayoutSpec.exclusive_sidebar` (`iris-api` / `iris-plugin-sdk`) so a plugin preset holding `Capability::UiSidebar` can exclusively own the sidebar while active (hiding Files/Sources/Queue tabs, the plugin manager bar, other plugins' panels/toolbar buttons/status badges, and local open/recent actions in the empty viewport) without modifying the user's stored sidebar tab, with automatic fallback when no live panel is active.

### Changed
- **Plugin Playback Startup Latency Optimizations (PR #198)**:
  - Added per-`NetworkGrant` HTTP/1.1 keep-alive connection pooling keyed by `(Origin, confirmed_origin_id, ProxyRouteKey)` with non-blocking idle liveness probes (handling TLS 1.3 `NewSessionTicket`), exact connected proxy-route tracking (eliminating loopback proxy fallback poisoning and maintaining fail-closed direct `peer_addr` SSRF re-checks), and transparent idempotent retry on mid-race stale sockets.
  - Added zero-RTT probed continuous stream handoff in `RemoteReader` (with bounded `Range: bytes=0-4095` fallback remembered per origin for strict CDNs) and deadlock-free `IoPool::try_submit_immediate()` so primary video and audio/subtitle attachment probes overlap concurrently while cancelling immediately on primary failure.
- **Compact Windows Titlebar & Unified Minimal Caption Strip (PR #196)**:
  - Lowered default Windows titlebar height to `30px` (`26–41px` across `0.85×–1.35×` UI scale; macOS unchanged at `36px`) with compact `control_h_sm` Windows titlebar buttons, sleek `40px` OS caption buttons, a unified flush `4 × 40px` (`160px`) Minimal-mode caption strip (`Pin` + `Min`/`Max`/`Close`) preserving Win32 4px unmaximized `HTTOP` resize and Win11 Snap Layouts, and a tighter `250px` right-sidebar crown merge threshold.
- **Vector App Icon Master & Refreshed macOS/Windows Icons (PR #191)**:
  - Added pure-vector canonical `Resources/AppIcon.svg` (`1024×1024` Tri-Blade Optical Play Aperture SVG 1.1) and regenerated `Resources/AppIcon.icns` and `crates/iris/app.ico` from the vector master with packaging test coverage.

### Fixed
- **macOS Bash 3.2 CI Empty-Array Expansion (PR #192)**:
  - Updated `.github/workflows/check.yml` rustup install steps to use bash 3.2-safe `${extra_args[@]+"${extra_args[@]}"}` expansion under `set -u`, preventing `macos (macos-15)` failures on PRs that do not touch official plugins.

---

## [v0.0.25] — 2026-12-09

### Added
- **Comfortable 2× Sidebar Cover Rows & Density Toggle**:
  - Added `SidebarRowDensity` (`Compact` 1× / `Comfortable` 2×, defaulting to `Comfortable` with 16:9 cover thumbnails decoded at 160px and 2-line title wrapping via `ui::kit::ellipsis_text_lines`), unified across directory, media source, and queue rows, with quick 1×/2× toggles in the sidebar action bar, context menu, and Appearance settings plus persisted config and preset support.
- **Responsive Sidebar Width**:
  - Added CSS `clamp()`-style proportional responsive sidebar sizing (`directory_width_auto`) backed by a single layout solver across the sidebar shell, dock layout, and plugin sidebar widgets, with seamless manual drag-resize override, double-click resize handle reset to Auto, and Fit-to-Video anti-loop protection.

### Changed
- **Immediate Hover-to-Reveal Bottom Bars & Layout Polish**:
  - Updated both the main playback dock and sidebar bottom status bar to reveal immediately on hover and hide immediately on pointer leave (with a 100ms window-edge reconciliation guard on macOS/Windows and devtools `IRIS_CONTROL` synthetic-pointer support), alongside bottom-bar visual consistency and layout refinements.
- **Calm Minimal-Mode Fit-to-Video**:
  - Refined Minimal-mode window fitting to disable automatic resize by default (`fit_window_to_video = false`), pause fitting while the sidebar is open, preserve the current viewport size with a 1.5% aspect deadband, and apply a portrait vertical cap to avoid jarring window jumps during media switches.

### Fixed
- **Sidebar Tab Bar Hover Truncation**:
  - Fixed top sidebar navigation tabs (e.g. `"媒体库"`) prematurely ellipsizing on hover when ample width is available, using `ui::kit::ellipsis_text` / `ellipsis_text_lines` with boxed `WrappedLine` storage (`ShapedLines`) for DirectWrite/CoreText UTF-8 safety and minimal stack footprint.

---

## [v0.0.24] — 2026-12-08

### Fixed
- **Windows DirectWrite & macOS CoreText `text_ellipsis` UTF-8 Crash Fix (PR #188)**:
  - Replaced `gpui 0.2.2`'s `.line_clamp(1).text_ellipsis()` (whose shared `TextLayout::layout` `runs` vector was mutated in place across Taffy narrow-to-wide measurement passes, panicking on multi-byte UTF-8 boundaries in both Windows DirectWrite and macOS CoreText `MacTextSystem::layout_line`, such as Chinese workspace preset descriptions) with a safe single-line `ui::kit::ellipsis_text` primitive that allocates fresh per-measurement `TextRun`s, flattens all 7 Unicode mandatory line breaks (`\n`, `\r`, `\x0B`, `\x0C`, `\u{0085}`, `\u{2028}`, `\u{2029}`) for DirectWrite safety, and preserves parent styles and alignment.
  - Added UAX #29 grapheme-safe truncation (`snap_prefix_to_grapheme_boundary` preventing severed ZWJ emoji/combining clusters), a bounded 1-shot kerning/fallback underestimate clipping guard, interactive `.hover()` / `.active()` / `.group_hover()` text-color re-decoration in `paint()`, and zero spurious prepaint reshapes on fractional widths (`wrap_width = None` `LineLayoutCache` sharing + 2-pass Taffy measurement reuse).
  - Migrated all 76 UI call sites across 32 files to `ellipsis_text` and added static `crates/iris/clippy.toml` guards disallowing `gpui::styled::Styled::{text_ellipsis, truncate, text_overflow}` and `gpui::style::TextOverflow`.
- **Core, Network, Photo & Updater Reliability (PR #189)**:
  - Bracketed IPv6 literal proxy hosts from macOS `scutil` and Linux KDE `kioslaverc`, validated RFC 1929 SOCKS5 subnegotiation version bytes, and ignored non-finite (`NaN`/`inf`) seek commands before reaching `libmpv`.
  - Preserved personal `baseline.theme_id` when `fallback_rejected_theme` differs from the user baseline, fixed Unicode Titlecase (`Lt`) matching in catalog filters and UI search, and fixed `HEIF` `WindowReader` cursor resync while preventing `probe_remote` from eagerly prefetching unread `meta` bytes.
  - Enforced `MAX_ZIP_ENTRIES`, strict cumulative `MAX_EXTRACTED_BYTES`, and 4096 B Unix symlink target limits in pure-Rust zip extraction, validated `ready.json` payload and delete paths before reuse, and properly classified `Interrupted`, cancelled, and timed-out download reads in `iris-updater`.
- **Plugin Runtime, Orchestration & UI Fixes (PR #189)**:
  - Fixed context-scoped `HostCommand::SetPresets` drops after media switches, exact URI counts in `HostEvent::SelectionGranted`, broadcast filtering for declarative-only or unsubscribed plugins, and a WebSocket close-vs-cancel race (`Socket::connect` child cancellation token and closed-error ordering).
  - Fixed preset switches and plugin uninstalls clearing stale `pending_startup_open_source`, deferred preset `open_source` during async plugin enable/load, preserved fallback baseline plugin themes in `select_active_theme`, localized `"Default Workspace"` and player action error toasts, emitted `presets_changed` on plugin uninstall/GitHub update, fixed LRU thumbnail update eviction, and cleared stale track-OSD/speed-ramp state on media open.
  - Fixed `EditPreset` rename failure handling, active preset row keyboard-focus highlight, centralized default preset naming in `ui/strings/presets.rs`, and shortcut display edge cases for uppercase single keys and non-ASCII chords.

### Performance
- **Core, Media Engine & Updater (`iris-base`, `iris-mpv`, `iris-core`, `iris-updater`, PR #189)**:
  - Accelerated `PlayQueue` push/membership, `PresetManager::is_builtin_id`, `Store` favorite/progress lookups, `MediaUri` formatting, `keymap::find_conflict`, `is_slow_network_path`, `natural_cmp`, catalog filtering, HEIF header/EXIF probing, `coalesce_updates`, HLS playlist rewriting, log redaction, `NO_PROXY`/header validation, and loopback relay throughput (lock-free `WritableSignal` and vectored chunk writes).
  - Reduced FFI and I/O overhead with stack-buffered `iris-mpv` command marshalling, lock-free `CancelToken` drop fast path, 64 KiB HTTP client buffers, and 256 KiB streaming / word-accelerated binary patch application in `iris-updater`.
- **Plugin Host (`iris-plugin-host`, PR #189)**:
  - Added a 256 MiB LRU idle Pulley64 module cache with in-flight compile deduplication, zero-allocation `CookieJar` no-op fast path, direct `match`-based widget and single-pass SVG validation, cached official plugin manifest/archive verification, `BTreeMap::range` timed overlay lookup, inline `Ledger` resource counters, and zero-copy/fast-path host-guest dispatch.
- **App Orchestration & GPUI Frontend (`iris-app`, `iris`, PR #189)**:
  - Added lazy `HashMap` catalog URI/playable indices, revision-cached source/row builds, cached `ActiveThemeSummary` and `Copy` `EffectiveShellConfig` (eliminating per-frame `UiThemeSpec` deep clones), O(1) `catalog_contains_current_photo` lookup, lock-free precomputed icon asset resolution, cache-first inline SVG lookup, zero-alloc `PopoverModel` keyboard bar and multi-field search matching, 60fps overlay glyph reuse, branchless Q23 RGBA→BGRA unpremultiply, pre-rotation remote thumbnail downscaling, and steady-state macOS menu/`NSView`/window-fit FFI elision.

### CI & Tooling
- **Checks, Release Pipeline & Static Gate Speedups (PR #189)**:
  - Added a fail-closed `scripts_only` PR fast-path and `official_plugins_changed` gating in `check.yml`, wired `windows-media` to `changes`, added content-addressed `v2-wasm-fixtures` bundle caching and shared `iris-official-plugins-cargo-v1` Docker Cargo caching, and removed unused Windows toolchain components with explicit `RUSTUP_TOOLCHAIN` pinning on minimal toolchains.
  - Accelerated `scripts/check-project.py` (single-pass caching, regex Rust scanner, parallel suites), `scripts/release/build-delta.py` (SWAR bytewise arithmetic + pipelined downloads/diffing), `scripts/release/package.py` (`--warm-cache-only`, pruned `os.walk`, parallel SHA-256, level-6 source archives), `scripts/release/fetch-media-sdk.py` (Python 3.12-safe streaming test-runtime repack), and `release-package.yml` / `release-build.yml` (Inno Setup caching, parallel tarball extraction, `compression-level: 0` transfers, hardlink staging, and `try...finally` private-key cleanup in `sign-latest-manifest.py`).
- **Canonical Official Plugin Build Workflow (PR #189)**:
  - Added read-only `.github/workflows/official-plugins-build.yml` (`workflow_dispatch`) to build and verify canonical `linux/amd64` `Resources/Plugins/` archives inside the pinned Rust container and upload them as an artifact for hosts without local Docker/Podman.

---

## [v0.0.23] — 2026-12-08

### Added
- **Workspace Presets Switcher & Plugin Presets API (`presets_v1`, PR #185)**:
  - Added built-in workspace presets alongside declarative and dynamic plugin-provided presets (`presets_v1`), backed by a reversible personal-baseline runtime that snapshots user layout/theme/chrome preferences before entering a preset, keeps direct user edits synced cleanly, and restores the personal baseline on exit or when a plugin preset is disabled/uninstalled.
  - Added a `PopoverModel`-backed `Presets` switcher popover, Minimal-mode crown entry, Settings controls, Command Palette commands, hotkeys, and full config/profile backup, reset, and cold-startup integration.
  - Enforced capability checks (`ui_theme` for theme-binding presets, `media_source` for `open_source` presets) across manifest validation, dynamic registration, and activation, with atomic preset activation and rollback-safe theme switching.

### CI & Tooling
- **Plan B CI Optimization for `macos-15-intel` (PR #186)**:
  - Fast-pathed `macos (macos-15-intel)` on `pull_request` via a ~5s `ubuntu-24.04` job (preserving check-name parity for branch protection) while retaining native Intel macOS runtime verification on `main`, `workflow_dispatch`, and scheduled runs.
  - Slimmed native `macos-15-intel` `main` runs with a minimal Rust toolchain, dedicated `iris-cargo-intel-v1` debug cache, and targeted runtime tests (`cargo test` + `run-plugin-v2-ci.py`), keeping macOS `x86_64` release builds unchanged.

---

## [v0.0.22] — 2026-12-08

### Changed
- **Redesigned Workbench Sidebar, Smart Dock Slot Reclamation & Scaled Overlays (PR #183)**:
  - Redesigned the `Tab` workbench sidebar with two-layer navigation chrome (renaming the Sources tab to **Library** / **媒体库**), an in-place filter/search bar, smart media-type capsule chips, middle-ellipsis filenames with overflow clipping, and a local folder queue context action.
  - Merged Minimal-mode sidebar fallback entries (`☰` App Menu on Windows, Settings, UpdatePill, and a blocking-overlay-gated Win32 drag zone) directly into the top frameless `titlebar_h` crown whenever width permits.
  - Added `DockSlotOccupancy::reclaimed_width_for_kind` to reclaim unused plugin toolbar/status and stream-variant reservations for core playback controls (`Volume`, `Speed`, `Audio`, `Subtitles`) while gating plugin slots on true geometric width so narrow docks remain unclipped.
  - Scaled popovers, context menus, command palette, dialogs, and Settings cleanly with `ui_font_scale`, clamping bottom-dock popovers within the player pane so they never cross the sidebar divider.
  - Added keyboard list navigation in `Files` and `Queue` (`SidebarNav` layered alongside `Viewport` so playback/photo/user keymap shortcuts remain active, with async folder cursor synchronization and normalized legacy plugin bookmark matching).
- **Unified UI State, Popover Model & Window Geometry State Machine (PR #184)**:
  - Unified Windows `AppMenu` state inside `OverlayState` with symmetric mutual exclusion, `EscapeStep::CloseAppMenu`, and explicit `reconcile_app_menu()` reconciliation across window, workbench, input, and plugin theme transitions (removing render-time state mutation).
  - Centralized `settings:*` text-input keys under `ui::state::settings_keys` and extracted `OverlayState.backup_include_bookmarks: bool`.
  - Unified all six bottom-dock popovers (`Subtitles`, `Audio`, `Speed`, `Variants`, `PluginOverflow`, `More`) onto a single `PopoverModel<S, A>` source of truth with clamped keyboard focus and zero-allocation idle mouse rendering.
  - Decomposed `WindowChromeState` into `WindowGeometryState` (mutually exclusive `WindowTransition` enum with atomic `FitTracker` baseline updates), `FeedbackState`, and `RenderThrottleState`, and unified off-window pointer-exit checks.

### CI & Tooling
- **Release Cargo Cache Warming, PR Cache Reclamation & macOS Intel Test-Flake Fixes (PR #181)**:
  - Added `.github/workflows/release-cache-warm.yml` to warm missing `iris-release-cargo-v3` caches on `main`, `.github/workflows/cleanup-pr-caches.yml` to reclaim closed-PR caches, and refreshed `check.yml` Cargo caches to `iris-cargo-v4`.
  - Stabilized `crates/iris-plugin-host/src/ui/tests.rs` readiness waits, surfaced captured Python `unittest` output on failure in `scripts/check-project.py`, and tuned `plugin-ui-harness.py` / `test_plugin_ui_harness.py` startup timeouts and concurrency for 3-core macOS Intel runners.

---

## [v0.0.21] — 2026-12-07

### Changed
- **Symmetric Option C Frameless Minimal Window Controls on macOS & Windows (#177, PR #178, PR #180)**:
  - Implemented symmetric frameless 4-button Minimal window controls on both macOS (3 native traffic lights + adjacent top-left Pin) and Windows (top-right Pin + native Minimize/Maximize/Close), revealed on window hover or while the matching-side sidebar is open.
  - Unified `titlebar_h` clearance for matching-side docked sidebars in Minimal mode so controls never overlap sidebar headers or entries.
  - Added cross-platform hover-exit polling and a Win32 live cursor-inside client check (`GetCursorPos` / `WindowFromPoint`) to eliminate GPUI client↔non-client hover races.
- **3D Beveled Aperture-Blade App Icon Refresh (PR #175)**:
  - Refreshed `Resources/AppIcon.icns` and `crates/iris/app.ico` with a procedurally rendered 3D icon featuring three layered beveled aperture blades (gray, red, orange) with cast shadows, a recessed dark play-triangle well, visible side wall, and macOS icon-grid (~77% canvas) proportions.

### Fixed
- **Video Surface Resync on Sidebar Toggle & Rapid Resize (#176, PR #178)**:
  - Fixed toggling the sidebar leaving the video frame stale or stretched by resyncing the video surface on window size changes (`viewport.rs`) and disabling AppKit view autoresizing (`NS_VIEW_NOT_SIZABLE` in `crates/iris/src/video/mac.rs`).
  - Made sequenced programmatic window-bounds application cancellable so rapid double-`Tab` sidebar toggles settle cleanly on the final geometry.
- **Windows `app.ico` Format, Installer Shortcut Icons, Updater Cache Refresh & `WM_SETICON` (#173, PR #180)**:
  - Standardized `crates/iris/app.ico` to use 32-bit BGRA DIB entries for sizes `<= 128px` alongside a `256px` PNG layer for full Windows Shell/Explorer compatibility.
  - Updated `scripts/release/windows-installer.iss` with `SetupIconFile`, explicit shortcut icon binding, existing desktop shortcut refresh, `SHChangeNotify`, and `ie4uinit.exe` icon cache invalidation.
  - Added post-swap icon cache refresh to both Windows (`WINDOWS_SWAP_PS1`: touching Start Menu/Desktop/Taskbar `.lnk` timestamps, `SHChangeNotify`, `ie4uinit.exe`) and macOS (`MACOS_SWAP_SCRIPT`: `touch` + `lsregister -f`) in-place updaters, and bound explicit startup `WM_SETICON` icons on Win32 windows.

---

## [v0.0.20] — 2026-12-07

### Changed
- **Redesigned Transparent-Background 3D App Icon for macOS & Windows (#173, PR #174)**:
  - Replaced the flat opaque-black-background icon with a supersampled (2048×2048 master) transparent-background 3D sculptural aperture-play emblem (overlapping titanium-silver, Iris signal-orange, and sunset-amber blades framing a recessed smoked-sapphire optical lens core).
  - Added `Resources/AppIcon.icns` (`16@1x`–`512@2x` / `1024×1024` canonical Apple RGBA PNG chunks + `TOC`) and updated `crates/iris/app.ico` (`16–256` RGBA PNG layers).

### Fixed
- **Plugin Playback Auto-Start & Synchronized Switch Teardown**:
  - User-initiated video/audio opens (`Session::open_scoped`, `open`, `open_prepared_queue`, `open_remote`) now always unpause `mpv` (preventing mpv's global `pause` property from leaving newly clicked plugin videos paused), while GPU-reset reloads continue preserving pre-reset pause state.
  - `Session::release_scoped` now stops active `PluginScoped` `mpv` playback immediately alongside closing its loopback relay, preventing old audio from continuing after the viewport turns black while switching to another plugin video, and refreshes `NowPlaying` / sleep prevention on `MediaResolveStarted`.
- **Windows Video Surface Seamless Backdrop & Resize Sync**:
  - Mounted a full-client opaque black DirectComposition backdrop visual behind the video swapchain in `WinVideoSurface`, skipped VSync blocking (`Present(0)`) on geometry/resize updates, and synced `bounds_probe` with `.inset_0()` and immediate DPI scale updates so no transparent desktop gap appears above the progress bar at rest or during fast vertical window resizing.
- **macOS Release Bundle App Icon (#173, PR #174)**:
  - Updated `scripts/release/package.py` (`stage_payload`) to fail closed if `Resources/AppIcon.icns` is missing, copy `AppIcon.icns` into `Iris.app/Contents/Resources/`, and declare `"CFBundleIconFile": "AppIcon"` in `Contents/Info.plist`, with unit tests covering native macOS `iconutil` extraction and macOS delta upgrades from iconless bundles.
- **Fullscreen Exit Default-Centred Bounds & Startup Recording (#167, PR #171)**:
  - Recorded active video key, windowed chrome insets, and fit setting in `sync_fullscreen` when scheduling `PendingWindowBounds::DefaultCentered` on fullscreen exit so a subsequent `sync_window_fit` no longer overrides `Enter`'s default-centred bounds when switching videos in fullscreen or using docked chrome.
  - Recorded initial desktop display work bounds at the start of `finish_startup` so sessions launched directly into fullscreen preserve Dock-aware work bounds upon exit.
- **Windows Delta EOL Normalization & macOS DMG Retry (PR #170)**:
  - Normalized CRLF/LF newlines when comparing `scripts/release/windows-installer.iss` against previous releases in `scripts/release/build-delta.py`, preventing false `inno_compatible: false` fallbacks, and added transient `Resource busy` retries to `hdiutil create` in `scripts/release/package.py`.

### Security & CI
- **Dependency Advisory Fix (`RUSTSEC-2026-0649`)**:
  - Updated `serde_json` from `1.0.154` to `1.0.157` across workspace and SDK fixture lockfiles and rebuilt deterministic official Wasm plugins (`Resources/Plugins/`).
- **CI & Release Pipeline Speedups (PR #172)**:
  - Parallelized plugin v2 and UI harness tests, reused the pinned macOS LGPL `media-sdk` in `Checks`, and decoupled per-target release compile jobs from `official-plugins`.

---

## [v0.0.19] — 2026-12-07

### Added
- **PotPlayer-Style Fine & Hold-Accelerated Speed Shortcuts (PR #169)**:
  - Single-tapping `SpeedUp` / `SpeedDown` (any keymap preset — default `]`/`[`, PotPlayer `c`/`x`, or custom bindings) now nudges playback speed by exact `±0.01×` using centesimal integer rounding (`step_speed_by_cents`) with zero floating-point drift.
  - Holding `SpeedUp` / `SpeedDown` smoothly accelerates across three time-normalized phases (`0.70×/s` → `1.60×/s` → `3.20×/s`) across `[0.25×, 4.00×]`, consistent across macOS and Windows OS key-repeat rates. Releasing the key (`on_key_up`), losing window focus, or reversing direction immediately resets back to exact `±0.01×`.
  - Updated `Command::SetSpeed` to optimistically update `PlaybackState::speed` (matching `SetVolume` / `SubDelayBy`) and tracked `target_speed` inside `SpeedShortcutRamp` so rapid taps or lagging async mpv `Speed` echoes never stall or stutter backwards. Command Palette and toolbar triggers step by `±0.01×` (`step_speed_fine`), while scroll-wheel and popover presets retain `SPEED_STEPS`.

### Fixed
- **Remaining Fit-to-Video & `Enter` Window-Cycle Regressions (#167, PR #169)**:
  - Added an `800ms` fullscreen-exit grace window (`fullscreen_exit_grace_until`) and unified display work-area lookup (`effective_windowed_display`) so macOS Space exit transition frames where `NSScreen.visibleFrame` briefly omits the Dock never overwrite `last_windowed_display` or offset `DefaultCentered` / 9:16 fitted windows.
  - Replaced `FitWindowState.user_resized` with unclamped `user_desired_video_size` so clamping a tall portrait video (`480×846`) in `LastCustom` never shrinks subsequent landscape videos (e.g. `1000×563` → 9:16 → 16:9 restores `1000×563`), and stopped `perform_window_size_cycle` from overwriting `custom_window_bounds` while fit-to-video is enabled.

---

## [v0.0.18] — 2026-12-07

### Added
- **Signed Incremental (Delta) Updates (`IRIS-DELTA v1`, PR #168)**:
  - Added pure-safe-Rust delta reconstruction and 3-stream binary patch applier (`crates/iris-updater/src/delta.rs`) with zero new external crates, extending Ed25519-signed `latest.json` (`schema: 1`, backward-compatible optional `deltas`) with canonical `target_tree_sha256` verification, per-file base & target SHA-256 checks, macOS `codesign --verify --deep --strict`, Windows `dir_delta` swap (supporting Portable and Inno-compatible writable installs while preserving `unins000.*` and updating HKCU `DisplayVersion`), and automatic fail-closed fallback to full package downloads on any mismatch or error.
  - Added deterministic pure-Python self-verifying delta generator (`scripts/release/build-delta.py`) integrated into `release-build.yml` (reducing typical patch downloads by ~85%+) alongside publishing `Iris-{version}-windows-x86_64.zip` portable archives.
  - Surfaced incremental download size, progress, and verification status in Settings and titlebar tooltips.

### Fixed
- **Fit-to-Video & `Enter` 3-State Window Cycle (#167, PR #168)**:
  - Deferred fullscreen-to-DefaultCentered target calculation until desktop Space exit (`PendingWindowBounds::DefaultCentered`) and preserved desktop work bounds (`last_windowed_display`), preventing macOS fullscreen Space's Dock-less `visibleFrame` from offsetting centered or 9:16 fitted windows.
  - Cleared macOS `contentAspectRatio` before programmatic `setFrame:` and re-applied it immediately afterward so AppKit never narrows `480×846` below `MIN_WINDOW_SIZE`.
  - Re-fitted `LastCustom` against the active video's aspect ratio (preserving center and video area) when fit-to-video is enabled, stopped recording untouched startup-fitted windows as custom bounds, and allowed `sync_window_fit` to recover windows narrowed below `480×300`.

---

## [v0.0.17] — 2026-12-07

### Added
- **Fit Window to Video & Interactive Aspect-Ratio Lock (#155, PR #166)**:
  - Resizes windowed video playback to match the active video's display dimensions (`1:1` logical pixels, swapping width/height on `90°` / `270°` rotation, clamped within usable display work area including macOS menu bar/Dock and Windows taskbar and above `480×300` min size) with `<= 1pt` aspect accuracy and zero letterbox bars whenever dimensions do not hit the `480×300` minimum window floor (e.g., 9:16 portrait requires `>= 854pt` usable height).
  - Added native interactive resize aspect-ratio locking on macOS (`NSWindow.contentAspectRatio` when chrome-free + gentle post-drag settle when docked chrome is open) and Windows (`WM_SIZING` across all 8 resize edges accounting for DWM frame borders and non-video chrome).
  - Added Option-A sidebar width coordination (widening/narrowing the window by sidebar width to keep the video viewport anchored and bar-free), user-resized area preservation across video switches, and video-fitted `Enter` Default Centered sizing.
  - Added `Settings.fit_window_to_video` (`auto` / `on` / `off`, under **Settings → Appearance → Layout & Overlays**) and `UiShellSpec.fit_window_to_video` (enabled by default in `Minimal` and `example.slate-minimal`), with deterministic rebuild of official Wasm plugins.

### Performance & CI
- **Phase-2 Release & Checks Pipeline Speedup (PR #165)**:
  - Switched Cargo cache keys to external-dependency-only hashes (`scripts/ci-deps-hash.py`) and read-only tag caches (`actions/cache/restore` + `refs/heads/main`-only `actions/cache/save`) to eliminate 10 GiB cache eviction thrashing across version bumps.
  - Parallelized `rust-source` with per-target `compile-*` jobs (`package.py --defer-rust-source` + pre-signing fail-closed `--finalize-unsigned --resume --reuse-rust`), removed `cargo-deny` from compile runners, split the 3-platform `compile -> package` barrier into per-target OS-scoped reusable workflows (`release-compile.yml`, `release-package.yml`), and deduplicated `rust-corresponding-source.tar.gz` artifact uploads while retaining full `SHA256SUMS` verification.

---

## [v0.0.16] — 2026-12-07

### Security & Hardening
- **Inline SVG OOM & Asset-Cache Leak Prevention (PR #163, #164)**:
  - Enforced strict intrinsic dimension & `viewBox` limits (`<= 1024px`) in `validate_safe_svg` and `is_safe_inline_svg`, and replaced unbounded `gpui::img(Arc<Image>)` inline SVG rendering with a bounded, plugin-owned raster cache (`<= 1024×1024`) evicted on plugin disable, uninstall, or reload.
- **Fortified `ResetAppearance` Escape Net & RFC 6265bis Cookie Isolation (PR #163)**:
  - Extended opaque-cover detection in `Slots::has_opaque_cover` and `WindowSession::opaque_overlay_plugin_ids` to cover filled `OverlayNode::Polyline`, multi-node tiled/stacked covers, and `TimedOverlay` vector cues.
  - Blocked plaintext HTTP responses from overwriting or deleting HTTPS `Secure` subdomain cookies (RFC 6265bis §5.6) and expanded `is_public_suffix` with multi-label cloud/NAS shared suffixes (`s3.*.amazonaws.com`, `blob.core.windows.net`, `storage.googleapis.com`, `synology.me`, `myqnapcloud.com`, `quickconnect.to`).
- **Release Packaging Secret & Corresponding-Source Hygiene (PR #161)**:
  - Stripped `SIGNING_ENV` credentials before invoking `iris --check-plugin-runtime` during release packaging, and included all workspace member crates plus `scripts/build-official-plugins.py` in `iris-corresponding-source.tar.gz` so offline Cargo builds succeed from the published source archive.

### Fixed
- **Plugin Playback, SDK & Official WebDAV (PR #163, #164)**:
  - Fixed `ResolvedMedia.chapters` being dropped on real `Session` instances during `Opening` by carrying initial chapters through `ScopedPlayback` into `Loaded`; emitted `HostEvent::MediaClosed` when `cleanup_playback_ref` stops playback.
  - Fixed `iris.webdav` failing when clicking "Play Folder", added `StreamBuilder::byte_identity` for verified `fallback_url` streams, scoped `source_entry_for_plugin` by `plugin_id` to prevent cross-plugin metadata bleed in `FavoritesOnly`, and wired `source_v2` `breadcrumbs`, `badge`, and `description` into the Files sidebar.
- **UI Interaction, Chrome Layout & Auto-Hide Reliability (PR #164)**:
  - Fixed sidebar `Widget::Slider` continuous dragging being cleared on mouse-down when no modal is open; added missing user-driven `WorkspaceChanged` and `QueueChanged` broadcasts.
  - Fixed Settings search/filter inputs failing to cancel active shortcut recording and leaking typed characters into rebinds; re-armed auto-hide across all 5 overlay-dismissal and Windows `< 2px` dock-exit paths.
  - Unified floating dock capsule layout (`pres.floating_dock.capsule`), `margin_bottom` clearance (`viewport`, `pointer`, `popover`), Files sidebar & titlebar `hide_dividers`, and responsive `visible_toolbar_count` (`4/8/12`) in `debug_cmd.rs` & `plugin-ui-harness.py`.
- **Fail-Closed Persistence, Windows Portable Updater & UTF-8 Font Truncation (PR #162)**:
  - Persisted `keymap.json` and `locations.json` to disk before committing in-memory mutations during backup restore and keymap import, propagating `io::Error` instead of silently swallowing write failures.
  - Moved Windows portable updater `$backupDir` under the writable `$env:IRIS_UPD_STAGE` parent and switched copy/rollback operations to `-LiteralPath` so install paths containing `[` / `]` succeed on PowerShell 5.1.
  - Truncated `ui_font` and `mono_font` on UTF-8 byte boundaries (`<= 128` bytes) matching `settings.conf` persistence limits.
- **CI, CLI Scaffold & Documentation Sync (PR #161)**:
  - Fixed `scripts/iris-plugin.py` fallback SDK repository URL (`alpen-lin/iris` → `Alpenl/iris`), fixed `check.yml` `wasm-fixtures` cache restore prefix, aligned `cargo-deny --force` across workflows, wired `scripts/test_plugin_ui_harness.py` into `scripts/check-project.py`, and synced `docs/{ARCHITECTURE,TESTING,PLUGINS}.md`.

---

## [v0.0.15] — 2026-12-07

### Fixed
- **Debug Crash on Disabled Modal Submit & Updater Buttons (#152, PR #157)**:
  - Introduced `kit::button_disabled(...)` omitting `.hover()` and `.active()` and updated both `modal_shell` disabled submit buttons and Settings → Updates `Checking`/`Downloading` states so GPUI's duplicate-interactivity `debug_assert!` can no longer abort debug builds.
- **Bottom Popover & Measurement Anchor Alignment (#153, PR #158)**:
  - Pinned all 13 unpositioned `.absolute().size_full()` measurement/anchor canvases (`controls`, `timeline`, `titlebar`, `sidebar/entries`, `plugin_ui` `+N` overflow, `info`, and `viewport_cards`) with `.inset_0()`, fixing bottom popovers covering their own anchor buttons and downward-shifted `ui_json` anchor bounds.
- **Borderless `hide_dividers` Dock Group Separators (#154, PR #158)**:
  - Threaded `UiShellSpec.hide_dividers` through `render_dock` → `render_dock_controls_row` → `materialize_tokens` → `dock_sep` so `Minimal` / borderless themes (`community.slate` / `example.slate-minimal`) hide vertical dock group lines while preserving exact horizontal button spacing, and documented scope in `iris-api` and `docs/PLUGINS.md`.
- **Fail-Closed Plugin UI Harness & Devtools Diagnostics (#156)**:
  - Exposed `consent_open`, `active_plugin_theme_loaded`, and sorted `installed_plugins` strictly under `#[cfg(any(debug_assertions, feature = "devtools"))]` in `DebugUiSnapshot` and `[iris/control] ui` / `ui_json`.
  - Hardened `scripts/plugin-ui-harness.py` so `install_dev_plugin` waits for `consent_open=True` before sending `key enter`, waits for `consent_open=False`, and asserts both `plugins-v2/installed/<id>.json` on disk and `<id>` in `ui_json.installed_plugins`; `_select_theme_with_retry` verifies `active_plugin_theme_loaded` and manifest-defined colors from each example plugin's `plugin.json`; `validate_ui_snapshot` asserts `bounds.more_menu` lies inside `bounds.dock` when both are present.

### Changed
- **Faster LGPL Release CI Pipeline (PR #159)**:
  - Cached `cargo-deny` (`--force`, isolated from `CARGO_TARGET_DIR`) and Cargo third-party release dependencies (pruning all workspace crates before cache save so Iris always builds fresh from source).
  - Added a shared `ubuntu-24.04` `rust-source` job (`--prepare-rust-only` / fail-closed `--reuse-rust`) and cross-compiled `macos-x86_64` on `macos-15` while keeping native `macos-15-intel` pre-credential runtime verification (`--verify-media-only`) and packaging.

---

## [v0.0.14] — 2026-12-07

### Added
- **Plugin System Freedom Overhaul (`protocol: 2 / ABI: 2` Backward-Compatible, #145, #147, #149, #150, #151, Refs #141, #142)**:
  - Codified Iris's two-layer philosophy: calm, restrained host default UI paired with maximum plugin capability freedom under strict host/OS security redlines and a fortified global `⌘⌥⇧R` / `Ctrl+Alt+Shift+R` escape net (clearing all static/timed overlays and disabling large opaque-cover plugins).
  - Added `ChromeStyle::Minimal` and additive `UiThemeSpec.shell: Option<UiShellSpec>` (`titlebar`, `dock`, `hide_dividers`, `sidebar_entries`, `viewport_drag_window`, `sidebar_width`, `floating_dock_max_width`, `dock_margin`) with authoritative `EffectiveShellConfig` precedence (`User Explicit > Auto + theme.shell > theme.preferred_chrome_style > Standard`), sidebar fallback entry strip (`Pin` / `Settings` / `UpdatePill` / Windows `☰`), viewport/empty-state drag-to-move, and removed paternalistic plugin aesthetic/contrast/divider clamps (keeping opaque `window_bg` safety and built-in WCAG AA tests).
  - Expanded plugin UI & runtime capabilities: width-responsive `UiStatus` (2–6 + clickable `+N` / `SetStatuses`) and `UiToolbar` (4/8/12); removed `OverlayNode::Box` opacity cap; added `OverlayNode::{Polyline, Circle}` vector paths, styled `Text`/`Bars`/`Button`/`TimedCue`, additive `Widget::{Row, Column, Card, Badge, Image}` with depth-4 recursive modal forms, collapsible `SidebarSection`, sized `PluginModal`, `settings_command_id` entry in Plugin Detail, 128 theme icons, `Task::StateList` + 1 MiB / 512-key state storage, inline subtitle `Blob`, public-jar RFC 6265 subdomain cookies (strict exact-origin isolation on private LAN), `user_initiated`-gated `CopyToClipboard`, 37 typed playback/queue/source/workspace `HostCommand`s, `Init.features` discovery, opt-in `subscribe_events`, `HostEvent::Unknown`, and anti-smuggling `decode_exact_with_open_keys` forward compatibility.
  - Added declarative borderless showcase `examples/plugins/slate-minimal/plugin.json`, upgraded `watch-stats` & `virtual-audio` examples + integration tests, and expanded `scripts/plugin-ui-harness.py` regression probes.
- **Default UI Ergonomics: Slimmer Bottom-Zone Dock, `Enter` 3-State Window Cycle & Dynamic Sidebar Toggle (#144)**:
  - Decoupled cursor wake from bottom dock reveal in Fullscreen and `Floating` modes so moving the pointer mid-viewport or opening the sidebar (`Tab`) no longer pops up the bottom dock; slimmed default dock height (`44px → 36px`).
  - Added `Enter` (`cycle_window_size`, `Alt+Enter` in PotPlayer) cycling `Default Centered → Last Custom Windowed → True Fullscreen` with automatic duplicate skipping and no Maximized state in the cycle (preserving existing top-right Maximize/Fullscreen buttons).
  - `SidebarToggle` in the titlebar now follows `directory_side` automatically (moving to the right toolbar edge when the sidebar is docked on the right).
- **Redesigned Settings → Plugins & Reorganized Settings IA (#128, #130, #135)**:
  - Rebuilt **Settings → Plugins** into `Installed / Discover / Permissions` sub-tabs + per-plugin detail page, fixed community registry installs (`example-plugins-v1`), and reorganized Settings into cohesive sub-tabs (`General`: `Basic | Data & Backup`; `Appearance`: `Theme & Fonts | Layout & Overlays`; `Playback`: `Video | Gestures | Photo`; `Tracks`: `Subtitles | Audio`; `Shortcuts`: pinned banners + category/`Modified` filters).

### Fixed
- **Platform-Native macOS & Windows Chrome, Menus & Window Lifecycle (#129, #136, #139)**:
  - Restored native macOS `NSWindow` traffic lights (clamped & resynced across font scaling, resize, Spaces, and fullscreen; hidden cleanly in `Minimal` / `Floating`), fixed 60Hz `synthetic_drag` loop after macOS window drag, added `Edit` (`OsAction` for `NSOpenPanel` `⌘C/V/X/A`) / `Window` / `⌘W` / `⌘M` / `⌘H` menus, `⌘Q` unconditional binding, `⌘1..6` Settings tabs, and Dock icon restore (`on_reopen`).
  - Wired Windows native `WindowControlArea::{Drag, Min, Max, Close}` (Win11 Snap Layouts, uniform 46px captions, `#C42B1C` hover, 4px unmaximized top `HTTOP` resize strip, in-window `☰` App Menu with keyboard navigation), split Windows `Open File…` (`Ctrl+O`) vs `Open Folder…` (`Ctrl+Shift+O`) across all surfaces, fixed multi-monitor startup `display_id`, DWM dark-mode frame refresh, dynamic `WM_DPICHANGED` pinch scaling, OS window title sync, and drag-and-drop overlay isolation.
  - Anchored Layer 3 modal scrims below the docked titlebar so window Close/Min/Max/Drag stay accessible, and fixed click-away / tab-switch / `HostConsent` / popover focus deadlocks.
- **Playback Core, Queue, Remote Search, Dialogs, Text Editing & Accessibility (#131, #132, #133, #137, #138, #140, #143)**:
  - Reset mpv `aid`/`sid` on media switch, fixed `PlayQueue` EOF auto-advance and non-queue folder hijack, replaced false-positive `is_live` URL heuristics with mpv `seekable` derivation, enabled EXIF/ICC/downscale probing for plugin-scoped photos, fixed direct remote Audio resume, and fixed `StateChanged` starvation & over-broad media-generation cancellation of OAuth/storage/origin ops.
  - Fixed left-sidebar scrollbar vs resize handle overlap, `Files` filtered auto-load-more loop & unreset scroll, remote plugin search local-filter drop & feed restore, `Widget::Slider` drag capture, and added failed-media inline Retry card.
  - Fixed Appearance `Apply Fonts` silent data loss, Update pill routing, Auto-Update `Off` UI deadlock, plugin modal single-flight lock, Backup live reconciliation / confirmation / dotted filenames, `TextField` OS word/line shortcuts, double/triple-click/drag selection, undo/redo & horizontal scroll, dark/light WCAG AA palette contrast, remaining GPUI `0.2.2` text ellipsis wrappers, nested popover scroll traps, and bilingual localization of updater/keymap/file-association errors.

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
