//! Cross-window state synchronization, singleton updater mirroring, exclusive timed-media
//! playback claims, and macOS Now Playing / media-key arbitration.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use gpui::App;
use iris_app::{AUTO_CHECK_INTERVAL, UpdateApplyAction, UpdaterEvent, WorkbenchSyncSnapshot};
use iris_core::locale::UiLocale;
use iris_core::settings::AutoUpdateMode;

use super::placement::{resolve_playback_claim_winner, select_macos_now_playing_owner};
use super::{STARTUP_UPDATE_CHECK_DELAY, WindowManager};
use crate::platform;
use crate::ui::WindowShell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PeriodicCheckOutcome {
    Next(Duration),
    Stop,
}

fn periodic_check_when_empty(shutting_down: bool, pending_opens: usize) -> PeriodicCheckOutcome {
    if shutting_down || pending_opens == 0 {
        PeriodicCheckOutcome::Stop
    } else {
        PeriodicCheckOutcome::Next(STARTUP_UPDATE_CHECK_DELAY)
    }
}

/// Plugin lifecycle mutation broadcast from one window to all sibling windows so stale
/// plugin detail views, slider drags, form fields, and per-window SVG caches clear cleanly.
#[derive(Clone, Debug)]
pub(in crate::ui) enum PluginLifecycleBroadcast {
    Disabled(String),
    Uninstalled(String),
    Reloaded(Vec<String>),
    ResetAppearance(Vec<String>),
}

impl WindowManager {
    /// Snapshot each edit before deferring. The source may close, or switch privacy
    /// twice in one turn, before GPUI runs the broadcast.
    pub(in crate::ui) fn defer_workbench_sync(source: &WindowShell, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let source_id = source.window_id;
        let mgr = cx.global_mut::<Self>();
        if mgr.shutting_down_app {
            return;
        }
        if let Some(win) = mgr.windows.iter_mut().find(|w| w.id == source_id) {
            win.pending_workbench_edits += 1;
        }
        let snap = source.app.export_workbench_sync_snapshot();
        let loc = source.ui_locale();
        cx.defer(move |cx| Self::broadcast_workbench_sync(source_id, &snap, loc, cx));
    }

    fn broadcast_workbench_sync(
        source_id: u64,
        snap: &WorkbenchSyncSnapshot,
        loc: UiLocale,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() {
            return;
        }
        {
            let mgr = cx.global_mut::<Self>();
            if let Some(win) = mgr.windows.iter_mut().find(|w| w.id == source_id) {
                win.pending_workbench_edits = win.pending_workbench_edits.saturating_sub(1);
            }
            if mgr.syncing_workbench || mgr.shutting_down_app {
                return;
            }
            mgr.syncing_workbench = true;
            mgr.updater.set_locale(loc);
        }
        for win in Self::live_windows(cx) {
            if win.id == source_id {
                continue;
            }
            // A sibling with its own later edit queued must not be rolled back.
            // It still needs write guards and preview invalidation.
            if win.pending_workbench_edits > 0 {
                if let Some(shell) = win.shell.upgrade() {
                    shell.update(cx, |shell, cx| {
                        let blocked = shell.app.inherit_workbench_write_blocks(snap);
                        let privacy_changed =
                            shell.settings().privacy_mode != snap.active_settings.privacy_mode;
                        if privacy_changed {
                            shell.clear_history_previews(cx);
                        }
                        if blocked || privacy_changed {
                            shell.notify_ui(cx);
                        }
                    });
                }
                continue;
            }
            let updated = win.handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    shell.apply_synced_workbench_snapshot(snap, Some(window), cx);
                });
            });
            if updated.is_err()
                && let Some(shell) = win.shell.upgrade()
            {
                shell.update(cx, |shell, cx| {
                    shell.apply_synced_workbench_snapshot(snap, None, cx);
                });
            }
        }
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>().syncing_workbench = false;
        }
    }

    /// Run synchronously on the UI thread, before any sibling can open a new
    /// item or flush a pre-clear push. Never reborrow the initiating shell.
    pub(in crate::ui) fn broadcast_history_cleared(source_id: u64, cx: &mut App) {
        let Some(mgr) = cx.try_global::<Self>() else {
            return;
        };
        let siblings: Vec<_> = mgr
            .windows
            .iter()
            .filter(|win| win.id != source_id && win.is_live())
            .filter_map(|win| win.shell.upgrade())
            .collect();
        for sibling in siblings {
            sibling.update(cx, |shell, cx| {
                shell.app.observe_recent_clear();
                shell.clear_history_previews(cx);
                shell.notify_ui(cx);
            });
        }
    }

    /// Share the immutable committed view without re-reading files on the UI thread.
    pub(in crate::ui) fn broadcast_photo_annotations(
        source_id: u64,
        snapshot: iris_core::store::AnnotationSnapshot,
        cx: &mut App,
    ) {
        for win in Self::live_windows(cx) {
            if win.id != source_id
                && let Some(shell) = win.shell.upgrade()
            {
                shell.update(cx, |shell, cx| {
                    if shell.app.accept_shared_photo_annotations(snapshot.clone()) {
                        shell.ensure_filmstrip_thumbnails(cx);
                        if shell.catalog_ui.sidebar_kb_active {
                            shell.clamp_sidebar_kb_cursor();
                        }
                        shell.notify_ui(cx);
                    }
                });
            }
        }
    }

    /// Apply just the committed folder preference, without rebroadcasting unrelated settings.
    pub(in crate::ui) fn broadcast_folder_skip(source_id: u64, cx: &mut App) {
        for win in Self::live_windows(cx) {
            if win.id != source_id
                && let Some(shell) = win.shell.upgrade()
            {
                shell.update(cx, |shell, cx| {
                    if shell.app.refresh_folder_skip() {
                        shell.notify_ui(cx);
                    }
                });
            }
        }
    }

    /// The UI thread already holds the importer’s records.lock. Only retire
    /// pending edits here. The normal post-import broadcast refreshes views.
    pub(in crate::ui) fn retire_imported_edits(
        source_id: u64,
        files: &[iris_core::portable_import::PortableProfileFile],
        cx: &mut App,
    ) {
        for win in Self::live_windows(cx) {
            if win.id != source_id
                && let Some(shell) = win.shell.upgrade()
            {
                shell.update(cx, |shell, _| shell.app.retire_imported_edits(files));
            }
        }
    }

    /// Reloads shared bookmarks and `Store` records/recent/favorites on sibling windows after
    /// `source_id` mutates shared persistence (favorites, bookmarks, recent, progress reset).
    pub(in crate::ui) fn broadcast_store_sync(source_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        {
            let mgr = cx.global_mut::<Self>();
            if mgr.syncing_stores || mgr.shutting_down_app {
                return;
            }
            mgr.syncing_stores = true;
        }
        let windows = Self::live_windows(cx);
        for win in windows {
            if win.id == source_id {
                continue;
            }
            if let Some(shell) = win.shell.upgrade() {
                shell.update(cx, |shell, cx| {
                    shell.refresh_shared_stores(cx);
                });
            }
        }
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>().syncing_stores = false;
        }
    }

    /// Synchronizes plugin enable/disable/uninstall/reload/reset cleanup across sibling windows
    /// so stale `plugin_detail`, `active_slider_drag`, `text_inputs`, and per-window SVG caches
    /// clear immediately across every open window.
    pub(in crate::ui) fn broadcast_plugin_lifecycle(
        source_id: u64,
        event: PluginLifecycleBroadcast,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        for win in windows {
            if win.id == source_id {
                continue;
            }
            let ev = event.clone();
            let _ = win.handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    shell.on_peer_plugin_lifecycle(&ev, window, cx);
                });
            });
        }
    }

    /// Records the window that initiated a GitHub plugin fetch/review/directory request so
    /// the resulting `HostConsent` / `ReviewSummary` modal lands deterministically on it.
    pub(in crate::ui) fn set_plugin_updater_target(window_id: u64, cx: &mut App) {
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>().plugin_updater_target = Some(window_id);
        }
    }

    /// Mirrors shared GitHub installer / community directory UI state from `source_id` to siblings.
    pub(in crate::ui) fn broadcast_github_mirror(source_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        let mirror = windows
            .iter()
            .find(|w| w.id == source_id)
            .and_then(|w| w.shell.upgrade())
            .map(|e| e.read(cx).app.export_plugin_github_mirror());
        let Some(mirror) = mirror else {
            return;
        };
        for win in windows {
            if win.id == source_id {
                continue;
            }
            if let Some(shell) = win.shell.upgrade() {
                shell.update(cx, |shell, cx| {
                    if shell.app.apply_plugin_github_mirror(&mirror) && shell.overlays.settings_open
                    {
                        shell.notify_ui(cx);
                    }
                });
            }
        }
    }

    pub(super) fn drain_shared_github_updater(cx: &mut App) {
        if !cx.has_global::<Self>()
            || cx.global::<Self>().shutting_down_app
            || cx.global::<Self>().plugin_updater.is_none()
        {
            return;
        }
        let windows = Self::live_windows(cx);
        if windows.is_empty() {
            return;
        }
        let target_id = cx
            .global::<Self>()
            .plugin_updater_target
            .filter(|id| windows.iter().any(|w| w.id == *id))
            .unwrap_or(windows[0].id);

        let mut active_elsewhere = BTreeSet::new();
        for w in &windows {
            if w.id != target_id
                && let Some(shell) = w.shell.upgrade()
            {
                active_elsewhere.extend(shell.read(cx).app.active_playing_plugin_ids());
            }
        }

        if let Some(target) = windows.iter().find(|w| w.id == target_id) {
            let _ = target.handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    let out = shell
                        .app
                        .drain_shared_github_updater_events(&active_elsewhere);
                    shell.apply_plugin_outcome(out, Some(window), cx);
                });
            });
            Self::broadcast_github_mirror(target_id, cx);
        }
    }

    /// Checks whether any window holds deferred playback-idle GitHub updates and flushes
    /// those whose plugin is no longer playing in *any* open window.
    pub(in crate::ui) fn maybe_flush_deferred_github_updates(cx: &mut App) {
        if !cx.has_global::<Self>()
            || cx.global::<Self>().shutting_down_app
            || cx.global::<Self>().plugin_updater.is_none()
        {
            return;
        }
        let windows = Self::live_windows(cx);
        for target in &windows {
            let mut active_elsewhere = BTreeSet::new();
            for other in &windows {
                if other.id != target.id
                    && let Some(shell) = other.shell.upgrade()
                {
                    active_elsewhere.extend(shell.read(cx).app.active_playing_plugin_ids());
                }
            }
            let flushed = target
                .handle
                .update(cx, |iris, window, cx| {
                    iris.shell_entity().update(cx, |shell, cx| {
                        let out = shell
                            .app
                            .flush_shared_idle_github_updates(&active_elsewhere);
                        let non_empty = out.status_changed
                            || out.claimed_playback
                            || out.dirty_slots != Default::default()
                            || out.domain != Default::default()
                            || !out.effects.is_empty();
                        if non_empty {
                            shell.apply_plugin_outcome(out, Some(window), cx);
                        }
                        non_empty
                    })
                })
                .unwrap_or(false);
            if flushed {
                Self::broadcast_github_mirror(target.id, cx);
            }
        }
    }

    // ---- App-level client UpdaterController coordination ----

    pub(super) fn run_periodic_auto_checks(cx: &mut App) -> PeriodicCheckOutcome {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return PeriodicCheckOutcome::Stop;
        }
        let windows = Self::live_windows(cx);
        if windows.is_empty() {
            let mgr = cx.global::<Self>();
            return periodic_check_when_empty(mgr.shutting_down_app, mgr.pending_opens);
        }
        let (mode, now) = match windows.first().and_then(|w| w.shell.upgrade()) {
            Some(shell) => (shell.read(cx).settings().auto_update, Instant::now()),
            None => {
                let mgr = cx.global::<Self>();
                return periodic_check_when_empty(mgr.shutting_down_app, mgr.pending_opens);
            }
        };
        let _ = cx
            .global_mut::<Self>()
            .updater
            .check_for_updates(false, mode, now);
        if cx.global::<Self>().plugin_updater.is_none() {
            return PeriodicCheckOutcome::Next(AUTO_CHECK_INTERVAL);
        }
        // Trigger a single app-wide GitHub plugin auto-check on the MRU window.
        let mru_id = windows[0].id;
        cx.global_mut::<Self>().plugin_updater_target = Some(mru_id);
        if let Some(shell) = windows[0].shell.upgrade() {
            shell.update(cx, |shell, cx| {
                let (started_plg, _) = shell.app.check_github_plugin_updates(false, None, now);
                if started_plg && shell.overlays.settings_open {
                    shell.notify_ui(cx);
                }
            });
            Self::broadcast_github_mirror(mru_id, cx);
        }
        PeriodicCheckOutcome::Next(AUTO_CHECK_INTERVAL)
    }

    pub(super) fn on_app_updater_event(event: UpdaterEvent, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let delta = cx.global_mut::<Self>().updater.apply_event(event);
        Self::mirror_app_updater_state(delta.toast, cx);
    }

    fn mirror_app_updater_state(toast: Option<(String, bool)>, cx: &mut App) {
        let next_state = cx.global::<Self>().updater.state().clone();
        let windows = Self::live_windows(cx);
        for (ix, win) in windows.into_iter().enumerate() {
            let toast = if ix == 0 { toast.clone() } else { None };
            let state = next_state.clone();
            if let Some(shell) = win.shell.upgrade() {
                shell.update(cx, |shell, cx| {
                    shell.on_mirrored_updater_state(state, toast, cx);
                });
            }
        }
    }

    pub(in crate::ui) fn trigger_manual_update_check(source_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let windows = Self::live_windows(cx);
        let mode = windows
            .iter()
            .find(|w| w.id == source_id)
            .and_then(|w| w.shell.upgrade())
            .map(|e| e.read(cx).settings().auto_update)
            .unwrap_or_default();
        let started = cx
            .global_mut::<Self>()
            .updater
            .check_for_updates(true, mode, Instant::now());
        if let Some(shell) = windows
            .iter()
            .find(|w| w.id == source_id)
            .and_then(|w| w.shell.upgrade())
        {
            shell.update(cx, |shell, cx| {
                if started {
                    shell.notify_ui(cx);
                } else {
                    let loc = shell.ui_locale();
                    shell.show_toast(
                        loc.pick("正在执行更新任务，请稍候…", "Update task already running…"),
                        cx,
                    );
                }
            });
        }
    }

    pub(in crate::ui) fn trigger_update_download(source_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let (started, fallback_url) = {
            let mgr = cx.global_mut::<Self>();
            if mgr.updater.download_available() {
                (true, None)
            } else {
                let url = match mgr.updater.state() {
                    iris_app::UpdaterState::Available { info, .. } => Some(info.html_url.clone()),
                    iris_app::UpdaterState::Error {
                        retry_info: Some(info),
                        ..
                    } => Some(info.html_url.clone()),
                    _ => None,
                };
                (false, url)
            }
        };
        let windows = Self::live_windows(cx);
        if started {
            if let Some(shell) = windows
                .iter()
                .find(|w| w.id == source_id)
                .and_then(|w| w.shell.upgrade())
            {
                shell.update(cx, |shell, cx| {
                    let loc = shell.ui_locale();
                    shell.show_toast(
                        loc.pick(
                            "正在后台下载并校验新版本更新包…",
                            "Downloading and verifying update in background…",
                        ),
                        cx,
                    );
                    shell.notify_ui(cx);
                });
            }
        } else if let Some(url) = fallback_url {
            cx.open_url(&url);
        }
    }

    pub(in crate::ui) fn apply_ready_update_and_restart(
        source_id: u64,
        approved: BTreeSet<u64>,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let verify = match cx.global_mut::<Self>().updater.prepare_relaunch() {
            Ok(verify) => verify,
            Err(message) => {
                Self::handle_update_action(source_id, UpdateApplyAction::Unavailable(message), cx);
                return;
            }
        };
        cx.spawn(async move |cx| {
            let checked = cx
                .background_executor()
                .spawn(async move { verify() })
                .await;
            cx.update(|cx| {
                if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
                    return;
                }
                // No helper may launch while a draft revision lacks consent.
                // Re-verify the staged payload after any time spent in a prompt.
                if Self::unapproved_drafts(&approved, cx).is_some()
                    && cx.global_mut::<Self>().updater.defer_relaunch(&checked)
                {
                    Self::request_update_restart(source_id, approved, cx);
                    return;
                }
                if let Some((action, transition)) =
                    cx.global_mut::<Self>().updater.finish_relaunch(checked)
                {
                    if transition.state_changed
                        && !matches!(action, UpdateApplyAction::Unavailable(_))
                    {
                        Self::mirror_app_updater_state(transition.toast, cx);
                    }
                    Self::handle_update_action(source_id, action, cx);
                }
            });
        })
        .detach();
    }

    fn handle_update_action(source_id: u64, action: UpdateApplyAction, cx: &mut App) {
        match action {
            UpdateApplyAction::SpawnedInPlace { .. } => {
                Self::shutdown_all_for_quit(cx);
                cx.quit();
            }
            UpdateApplyAction::RevealStaged { path, reason } => {
                cx.reveal_path(&path);
                if let Some(shell) = Self::live_windows(cx)
                    .iter()
                    .find(|w| w.id == source_id)
                    .and_then(|w| w.shell.upgrade())
                {
                    shell.update(cx, |shell, cx| shell.show_toast(reason, cx));
                }
            }
            UpdateApplyAction::Unavailable(msg) => {
                // A damaged download transitions to a retryable error in every
                // window, including when the requesting window has since closed.
                Self::mirror_app_updater_state(None, cx);
                if let Some(shell) = Self::live_windows(cx)
                    .iter()
                    .find(|w| w.id == source_id)
                    .and_then(|w| w.shell.upgrade())
                {
                    shell.update(cx, |shell, cx| shell.show_error_toast(msg, cx));
                }
            }
        }
    }

    pub(in crate::ui) fn on_auto_update_mode_changed(mode: AutoUpdateMode, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        {
            let mgr = cx.global_mut::<Self>();
            match mode {
                AutoUpdateMode::AutoDownload => {
                    if !mgr.updater.download_available() {
                        let _ = mgr.updater.check_for_updates(false, mode, Instant::now());
                    }
                }
                AutoUpdateMode::NotifyOnly => {
                    let _ = mgr.updater.check_for_updates(false, mode, Instant::now());
                }
                AutoUpdateMode::Off => {
                    let _ = mgr.updater.cancel_and_reset();
                }
            }
        }
        Self::mirror_app_updater_state(None, cx);
    }

    // ---- Process-wide exclusive active playback & macOS Now Playing arbitration ----

    /// Schedules deferred cross-window exclusive active playback coordination for
    /// `active_window_id`. Multiple claims queued in the same GPUI turn are resolved
    /// once in reverse chronological order (newest live still-claiming window wins),
    /// so an earlier claim never pauses a newer claimant and a closed/paused claimant
    /// falls back cleanly to the previous live claimant.
    pub(in crate::ui) fn defer_claim_active_playback(active_window_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let schedule = {
            let mgr = cx.global_mut::<Self>();
            if mgr.shutting_down_app {
                return;
            }
            let was_empty = mgr.pending_playback_claims.is_empty();
            mgr.pending_playback_claims
                .retain(|&id| id != active_window_id);
            mgr.pending_playback_claims.push(active_window_id);
            was_empty
        };
        if schedule {
            cx.defer(Self::flush_playback_claims);
        }
    }

    fn flush_playback_claims(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let claimants = {
            let mgr = cx.global_mut::<Self>();
            if mgr.shutting_down_app {
                mgr.pending_playback_claims.clear();
                return;
            }
            std::mem::take(&mut mgr.pending_playback_claims)
        };
        if claimants.is_empty() {
            return;
        }
        let windows = Self::live_windows(cx);
        let winner = resolve_playback_claim_winner(&claimants, |id| {
            windows
                .iter()
                .find(|w| w.id == id)
                .and_then(|w| w.shell.upgrade())
                .is_some_and(|shell| shell.read(cx).app.holds_active_playback_claim())
        });
        if let Some(winner_id) = winner {
            Self::claim_active_playback(winner_id, cx);
        }
    }

    /// Enforces process-wide exclusive active timed playback (`Kind::Video | Kind::Audio`):
    /// when `active_window_id` still holds an active playback claim and
    /// `simultaneous_playback` is off, silently pauses every sibling window (and marks
    /// in-flight non-photo sibling loads to open paused) without showing a background pause
    /// OSD, then refreshes macOS Now Playing focus.
    ///
    /// When `simultaneous_playback` is enabled, sibling windows are left playing while macOS
    /// Now Playing owner arbitration still follows the latest claimant.
    pub(in crate::ui) fn claim_active_playback(active_window_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        let (still_claiming, simultaneous_playback) = windows
            .iter()
            .find(|w| w.id == active_window_id)
            .and_then(|w| w.shell.upgrade())
            .map(|shell| {
                let app = &shell.read(cx).app;
                (
                    app.holds_active_playback_claim(),
                    app.settings().simultaneous_playback,
                )
            })
            .unwrap_or((false, false));
        if !still_claiming {
            return;
        }
        if should_yield_siblings_on_playback_claim(still_claiming, simultaneous_playback) {
            for win in &windows {
                if win.id == active_window_id {
                    continue;
                }
                if let Some(shell) = win.shell.upgrade() {
                    shell.update(cx, |shell, cx| {
                        if shell.app.yield_playback_to_sibling() {
                            shell.notify_ui(cx);
                        }
                    });
                }
            }
        }
        if platform::IS_MACOS && cx.has_global::<Self>() {
            let mgr = cx.global_mut::<Self>();
            if !mgr.shutting_down_app {
                mgr.now_playing_owner = Some(active_window_id);
            }
        }
        Self::refresh_macos_now_playing(cx);
    }

    pub(in crate::ui) fn refresh_macos_now_playing(cx: &mut App) {
        if !platform::IS_MACOS
            || !cx.has_global::<Self>()
            || cx.global::<Self>().shutting_down_app
            || cx.global::<Self>().media_keys.is_none()
        {
            return;
        }
        let windows = Self::live_windows(cx);
        let current_owner = cx.global::<Self>().now_playing_owner;
        let mut candidates = Vec::with_capacity(windows.len());
        let mut snapshots = Vec::with_capacity(windows.len());
        for w in &windows {
            if let Some(shell) = w.shell.upgrade() {
                let m = shell.read(cx);
                let np = m.app.current_now_playing_snapshot();
                let view = m.playback_view();
                let loaded = view.is_loaded();
                let st = view.state().clone();
                let has_media = np.is_some();
                let playing = has_media && m.app.holds_active_playback_claim();
                candidates.push((w.id, has_media, playing));
                snapshots.push((w.id, np, loaded, st));
            }
        }
        let next_owner = select_macos_now_playing_owner(current_owner, &candidates);
        let chosen = next_owner.and_then(|owner_id| {
            snapshots
                .into_iter()
                .find(|(id, _, _, _)| *id == owner_id)
                .and_then(|(_, np, loaded, st)| np.map(|info| (info, loaded, st)))
        });

        let mgr = cx.global_mut::<Self>();
        mgr.now_playing_owner = next_owner;
        if let Some(bridge) = mgr.media_keys.as_mut() {
            let media = chosen
                .as_ref()
                .map(|(info, loaded, st)| platform::NowPlaying {
                    title: std::borrow::Cow::Borrowed(info.title.as_str()),
                    is_video: info.is_video,
                    loaded: *loaded,
                    state: st,
                });
            bridge.update_now_playing(media);
        }
    }

    pub(super) fn dispatch_macos_media_key(key: platform::MediaKey, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        let target_id = cx
            .global::<Self>()
            .now_playing_owner
            .filter(|id| windows.iter().any(|w| w.id == *id))
            .or_else(|| windows.first().map(|w| w.id));
        if let Some(shell) = target_id
            .and_then(|id| windows.iter().find(|w| w.id == id))
            .and_then(|w| w.shell.upgrade())
        {
            shell.update(cx, |shell, cx| shell.handle_platform_media_key(key, cx));
        }
    }
}

const fn should_yield_siblings_on_playback_claim(
    still_claiming: bool,
    simultaneous_playback: bool,
) -> bool {
    still_claiming && !simultaneous_playback
}

#[cfg(test)]
mod tests {
    use super::{
        PeriodicCheckOutcome, STARTUP_UPDATE_CHECK_DELAY, periodic_check_when_empty,
        should_yield_siblings_on_playback_claim,
    };

    #[test]
    fn simultaneous_playback_skips_sibling_yield_without_breaking_exclusive_default() {
        assert!(should_yield_siblings_on_playback_claim(true, false));
        assert!(!should_yield_siblings_on_playback_claim(true, true));
        assert!(!should_yield_siblings_on_playback_claim(false, false));
        assert!(!should_yield_siblings_on_playback_claim(false, true));
    }

    #[test]
    fn periodic_auto_check_retries_during_transient_pending_open_gap() {
        assert_eq!(
            periodic_check_when_empty(false, 1),
            PeriodicCheckOutcome::Next(STARTUP_UPDATE_CHECK_DELAY)
        );
        assert_eq!(
            periodic_check_when_empty(false, 0),
            PeriodicCheckOutcome::Stop
        );
        assert_eq!(
            periodic_check_when_empty(true, 1),
            PeriodicCheckOutcome::Stop
        );
    }
}
