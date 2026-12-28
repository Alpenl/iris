//! Cross-window state synchronization, singleton updater mirroring, exclusive timed-media
//! playback claims, and macOS Now Playing / media-key arbitration.

use crate::ui::strings::feedback;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, BorrowAppContext};
use iris_app::updater::UpdaterToast;
use iris_app::{AUTO_CHECK_INTERVAL, UpdateApplyAction, UpdaterEvent, WorkbenchController};
use iris_core::backup::{BackupSelection, BackupSummary};
use iris_core::portable_import::PortableProfileFile;
use iris_core::settings::Settings;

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
    PresetDisabled(Arc<iris_app::PresetPeerStops>),
    Uninstalled(String),
    Reloaded(Vec<String>),
    ResetAppearance(Vec<String>),
}

/// File reads may finish out of order, even across windows. A successful
/// restore or edit supersedes older requests only for the sections it saved.
#[derive(Default)]
pub(in crate::ui) struct ProfileImports {
    issued: u64,
    settings: u64,
    saved_settings: Option<Arc<Settings>>,
    keymap: u64,
    bookmarks: u64,
    presets: u64,
}

/// Only a pending presets restore needs the references that were live at
/// launch. Each custom preset can have up to four shortcuts plus the selection.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
enum PresetReference {
    Active(String),
    Shortcut(String, String),
}

pub(in crate::ui) struct ProfileRequest {
    id: u64,
    pub(in crate::ui) selected: BackupSelection,
    references: BTreeSet<PresetReference>,
}

fn preset_references(
    wb: &WorkbenchController,
    settings: bool,
    keymap: bool,
) -> BTreeSet<PresetReference> {
    let custom = |id: &str| wb.presets().get(id).is_some_and(|p| p.is_custom());
    let mut refs = BTreeSet::new();
    let active = &wb.saved_settings().active_preset;
    if settings && custom(active) {
        refs.insert(PresetReference::Active(active.clone()));
    }
    if keymap {
        for (id, key) in wb.keymap().bindings().preset_bindings() {
            if custom(id) {
                refs.insert(PresetReference::Shortcut(id.to_owned(), key.to_owned()));
            }
        }
    }
    refs
}

impl ProfileImports {
    pub(in crate::ui) fn begin(
        &mut self,
        wb: &WorkbenchController,
        selected: BackupSelection,
    ) -> ProfileRequest {
        self.observe_settings(self.issued, wb);
        self.issued += 1;
        ProfileRequest {
            id: self.issued,
            selected,
            references: preset_references(wb, selected.presets, selected.presets),
        }
    }

    fn observe_settings(&mut self, request: u64, wb: &WorkbenchController) {
        let saved = wb.saved_settings();
        if let Some(before) = &self.saved_settings {
            if Arc::ptr_eq(before, saved) {
                return;
            }
            if before != saved {
                self.settings = self.settings.max(request);
            }
        }
        self.saved_settings = Some(Arc::clone(saved));
    }

    pub(in crate::ui) fn remaining(
        &self,
        request: &ProfileRequest,
        wb: &WorkbenchController,
    ) -> Option<BackupSelection> {
        let mut selected = request.selected;
        let settings_saved = self.settings >= request.id;
        let keymap_saved = self.keymap >= request.id;
        selected.settings &= !settings_saved;
        selected.keymap &= !keymap_saved;
        selected.bookmarks &= self.bookmarks < request.id;
        selected.presets &= self.presets < request.id;
        // A prior file must not delete a newly selected or newly bound preset.
        // Unchanged or removed references do not block an explicit replacement.
        if selected.presets && (settings_saved || keymap_saved) {
            selected.presets =
                preset_references(wb, settings_saved, keymap_saved).is_subset(&request.references);
        }
        selected.any().then_some(selected)
    }

    pub(in crate::ui) fn restored(
        &mut self,
        request: &ProfileRequest,
        summary: &BackupSummary,
        wb: &WorkbenchController,
    ) {
        // Reconciliation can save a new selection even on a presets-only
        // restore. Attribute it to the original request, never to a later read.
        let request = request.id;
        self.observe_settings(request, wb);
        if summary.has_settings {
            self.settings = request;
        }
        if summary.keymap_override_count.is_some() {
            self.keymap = request;
        }
        if summary.bookmark_count.is_some() {
            self.bookmarks = request;
        }
        if summary.preset_count.is_some() {
            self.presets = request;
        }
    }

    pub(in crate::ui) fn saved(&mut self, files: &[PortableProfileFile]) {
        use PortableProfileFile as File;
        // Direct edits and portable copies commit synchronously on the UI thread.
        let request = self.issued;
        for file in files {
            match file {
                File::Settings => self.settings = request,
                File::Keymap => self.keymap = request,
                File::Bookmarks => self.bookmarks = request,
                File::Presets => self.presets = request,
                _ => {}
            }
        }
    }
}

impl WindowManager {
    pub(in crate::ui) fn profile_imports(cx: &mut App) -> &mut ProfileImports {
        &mut cx.global_mut::<Self>().profile_imports
    }

    /// Commit the shared preferences before the next edit can read a sibling.
    /// A queued snapshot could skip a privacy edge or undo an unrelated edit
    /// made in the same GPUI update. Only the window presentation may wait.
    pub(in crate::ui) fn sync_workbench(source: &WindowShell, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let mgr = cx.global_mut::<Self>();
        if mgr.shutting_down_app {
            return;
        }
        let imports = &mut mgr.profile_imports;
        if imports.issued != 0 {
            imports.observe_settings(imports.issued, source.app.workbench());
        }
        if let Some((telemetry, _)) = &mgr.telemetry {
            telemetry.configure(source.app.telemetry_policy());
        }
        mgr.updater.set_locale(source.ui_locale());
        let mode_changed = mgr
            .updater
            .set_mode(source.settings().auto_update, Instant::now());
        let siblings: Vec<_> = mgr
            .windows
            .iter()
            .filter(|win| win.id != source.window_id && win.is_live())
            .filter_map(|win| win.shell.upgrade())
            .collect();
        // Commit policy even in a single window. Mirroring reads the current
        // state after the initiating shell is released.
        if mode_changed {
            cx.defer(|cx| Self::mirror_app_updater_state(None, cx));
        }
        if siblings.is_empty() {
            return;
        }
        let snap = source.app.export_workbench_sync_snapshot();
        for sibling in siblings {
            sibling.update(cx, |shell, cx| {
                shell.apply_synced_workbench_snapshot(&snap, cx)
            });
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
                shell.app.catalog_mut().observe_recent_clear();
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

    /// Update each peer's in-memory state before the deferred disk refresh.
    /// Never reborrow the importing shell or perform I/O in this callback.
    pub(in crate::ui) fn update_import_peers(
        source_id: u64,
        cx: &mut App,
        update: impl Fn(&mut iris_app::AppModel),
    ) {
        for win in Self::live_windows(cx) {
            if win.id != source_id
                && let Some(shell) = win.shell.upgrade()
            {
                shell.update(cx, |shell, _| update(&mut shell.app));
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

    /// Only shared update checks and directory notifications use this target.
    /// Install and review receipts stay with the window that requested them.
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
            .map(|e| e.read(cx).plugins().export_github_mirror());
        let Some(mirror) = mirror else {
            return;
        };
        for win in windows {
            if win.id == source_id {
                continue;
            }
            if let Some(shell) = win.shell.upgrade() {
                shell.update(cx, |shell, cx| {
                    if shell.app.plugins_mut().apply_github_mirror(&mirror) {
                        shell.schedule_next_dependency(cx);
                        if shell.overlays.settings_open {
                            shell.notify_ui(cx);
                        }
                    }
                });
            }
        }
    }

    pub(super) fn drain_shared_github_updater(cx: &mut App) {
        Self::poll_github_windows(true, cx);
    }

    pub(in crate::ui) fn maybe_flush_deferred_github_updates(cx: &mut App) {
        Self::poll_github_windows(false, cx);
    }

    /// Each window consumes its own downloads. Only one window drains shared
    /// check/registry events. All updates wait for playback in every window.
    fn poll_github_windows(drain_shared: bool, cx: &mut App) {
        if !cx.has_global::<Self>()
            || cx.global::<Self>().shutting_down_app
            || cx.global::<Self>().plugin_updater.is_none()
        {
            return;
        }
        let windows = Self::live_windows(cx);
        let shared_target = cx
            .global::<Self>()
            .plugin_updater_target
            .filter(|id| windows.iter().any(|w| w.id == *id))
            .or_else(|| windows.first().map(|w| w.id));
        for target in &windows {
            let shared = drain_shared && shared_target == Some(target.id);
            if drain_shared
                && !shared
                && !target
                    .shell
                    .upgrade()
                    .is_some_and(|shell| shell.read(cx).app.plugins().has_github_downloads())
            {
                continue;
            }
            let mut active_elsewhere = BTreeSet::new();
            for other in &windows {
                if other.id != target.id
                    && let Some(shell) = other.shell.upgrade()
                {
                    active_elsewhere.extend(shell.read(cx).app.active_playing_plugin_ids());
                }
            }
            let _ = target.handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    let out = if shared {
                        shell
                            .app
                            .drain_shared_github_updater_events(&active_elsewhere)
                    } else {
                        shell.app.poll_window_github_updates(&active_elsewhere)
                    };
                    if super::super::views::plugin_outcome_non_empty(&out) {
                        shell.apply_plugin_outcome(out, Some(window), cx);
                    }
                });
            });
        }
        if drain_shared && let Some(target) = shared_target {
            Self::broadcast_github_mirror(target, cx);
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
        let now = Instant::now();
        cx.global_mut::<Self>().updater.check_for_updates(None, now);
        if cx.global::<Self>().plugin_updater.is_none() {
            return PeriodicCheckOutcome::Next(AUTO_CHECK_INTERVAL);
        }
        // Trigger a single app-wide GitHub plugin auto-check on the MRU window.
        let mru_id = windows[0].id;
        cx.global_mut::<Self>().plugin_updater_target = Some(mru_id);
        if let Some(shell) = windows[0].shell.upgrade() {
            shell.update(cx, |shell, cx| {
                let (started_plg, _) = shell
                    .app
                    .plugins_mut()
                    .check_github_updates(false, None, now);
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
        if delta.state_changed || delta.toast.is_some() {
            Self::mirror_app_updater_state(delta.toast, cx);
        }
    }

    fn mirror_app_updater_state(toast: Option<UpdaterToast>, cx: &mut App) {
        let Some(mgr) = cx.try_global::<Self>().filter(|mgr| !mgr.shutting_down_app) else {
            return;
        };
        let next_state = mgr.updater.state().clone();
        let windows = Self::live_windows(cx);
        for (ix, win) in windows.into_iter().enumerate() {
            let toast = toast
                .as_ref()
                .and_then(|toast| toast.for_window(win.id, ix == 0));
            let state = next_state.clone();
            if let Some(shell) = win.shell.upgrade() {
                shell.update(cx, |shell, cx| {
                    shell.on_mirrored_updater_state(state, toast, cx);
                });
            }
        }
    }

    pub(in crate::ui) fn trigger_manual_update_check(source_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let started = cx
            .global_mut::<Self>()
            .updater
            .check_for_updates(Some(source_id), Instant::now());
        let windows = Self::live_windows(cx);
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
                    shell.show_toast(feedback::updater_busy(loc), cx);
                }
            });
        }
    }

    pub(in crate::ui) fn trigger_update_download(source_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let started = cx
            .global_mut::<Self>()
            .updater
            .download_available(source_id);
        let windows = Self::live_windows(cx);
        if started {
            Self::mirror_app_updater_state(None, cx);
            if let Some(shell) = windows
                .iter()
                .find(|w| w.id == source_id)
                .and_then(|w| w.shell.upgrade())
            {
                shell.update(cx, |shell, cx| {
                    let loc = shell.ui_locale();
                    shell.show_toast(feedback::downloading_update(loc), cx);
                    shell.notify_ui(cx);
                });
            }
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
                .is_some_and(|shell| shell.read(cx).playback().holds_active_playback_claim())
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
                let shell = shell.read(cx);
                (
                    shell.playback().holds_active_playback_claim(),
                    shell.settings().simultaneous_playback,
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
        cx.update_global::<Self, _>(|manager, cx| {
            let candidates = manager
                .windows
                .iter()
                .filter(|w| w.is_live())
                .filter_map(|w| {
                    let shell = w.shell.upgrade()?;
                    let model = shell.read(cx);
                    let view = model.playback_view();
                    let media = iris_app::compute_now_playing(view)
                        .map(|info| platform::NowPlaying::new(info, view));
                    let playing = media.is_some() && model.playback().holds_active_playback_claim();
                    Some((w.id, playing, media))
                });
            let chosen = select_macos_now_playing_owner(manager.now_playing_owner, candidates);
            manager.now_playing_owner = chosen.as_ref().map(|(id, _)| *id);
            if let Some(bridge) = &mut manager.media_keys {
                bridge.update_now_playing(chosen.map(|(_, media)| media));
            }
        });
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
    use iris_app::WorkbenchController;
    use iris_core::bookmarks::LocationStore;

    use super::{
        BackupSelection, PeriodicCheckOutcome, PortableProfileFile, ProfileImports,
        STARTUP_UPDATE_CHECK_DELAY, periodic_check_when_empty,
        should_yield_siblings_on_playback_claim,
    };

    #[test]
    fn profile_imports_supersede_only_sections_committed_by_newer_requests() {
        let mut wb = WorkbenchController::new(Default::default(), Default::default());
        let mut locations = LocationStore::default();
        let all = BackupSelection::all();
        let scope = |bits: u8| BackupSelection {
            settings: bits & 1 != 0,
            keymap: bits & 2 != 0,
            bookmarks: bits & 4 != 0,
            presets: bits & 8 != 0,
        };
        for bits in 1..16 {
            let mut imports = ProfileImports::default();
            let mut file = imports.begin(&wb, all);
            let paste = imports.begin(&wb, all);
            // Starting, cancelling or failing another request is not a commit.
            assert_eq!(imports.remaining(&file, &wb), Some(all));
            let bytes = wb
                .export_profile_bundle_json("1", scope(bits), &[])
                .unwrap();
            // The UI selected everything, but the bundle contains a subset.
            let result = wb
                .import_profile_bundle_bytes(bytes.as_bytes(), all, &mut locations)
                .unwrap();
            imports.restored(&paste, &result.summary, &wb);
            for requested in 1..16 {
                file.selected = scope(requested);
                let expected = scope(requested & !bits);
                assert_eq!(
                    imports.remaining(&file, &wb),
                    expected.any().then_some(expected)
                );
            }
            let next = imports.begin(&wb, all);
            assert_eq!(imports.remaining(&next, &wb), Some(all));
        }
    }

    #[test]
    fn profile_imports_track_portable_copies_without_suppressing_unrelated_sections() {
        use PortableProfileFile as File;

        let wb = WorkbenchController::new(Default::default(), Default::default());
        let mut imports = ProfileImports::default();
        let all = BackupSelection::all();
        let old = imports.begin(&wb, all);
        imports.saved(&[File::Queue, File::Records]);
        assert_eq!(imports.remaining(&old, &wb), Some(all));
        imports.saved(&[File::Presets, File::Settings]);
        let remaining = BackupSelection {
            settings: false,
            presets: false,
            ..all
        };
        assert_eq!(imports.remaining(&old, &wb), Some(remaining));
        let fresh = imports.begin(&wb, all);
        imports.saved(&[File::Bookmarks, File::Keymap]);
        assert_eq!(imports.remaining(&old, &wb), None);
        assert_eq!(
            imports.remaining(&fresh, &wb),
            Some(BackupSelection {
                bookmarks: false,
                keymap: false,
                ..all
            })
        );
    }

    #[test]
    fn profile_imports_protect_new_custom_preset_references_only_from_older_reads() {
        let all = BackupSelection::all();
        let presets = BackupSelection {
            settings: false,
            keymap: false,
            bookmarks: false,
            presets: true,
        };
        let custom = br#"{"schema_version":1,"app_version":"1","sections":{"presets":[{"id":"desk","name":"Desk"}]}}"#;
        let shortcut = |key: &str| {
            format!(r#"{{"scheme":"iris_default","overrides":{{"preset:desk":"{key}"}}}}"#)
        };
        for (previous, selected, old_key, new_key, protect) in [
            ("default", "desk", "alt-1", "alt-1", true),
            ("desk", "desk", "", "alt-1", true),
            ("desk", "desk", "alt-1", "alt-2", true),
            ("desk", "desk", "alt-1", "alt-1", false),
            ("desk", "desk", "alt-1", "", false),
            ("desk", "cinema", "", "", false),
            ("desk", "plugin:reader", "", "", false),
        ] {
            let mut wb = WorkbenchController::new(
                super::Settings {
                    active_preset: previous.into(),
                    ..Default::default()
                },
                Default::default(),
            );
            let mut locations = LocationStore::default();
            wb.import_profile_bundle_bytes(custom, all, &mut locations)
                .unwrap();
            wb.import_keymap_json(&shortcut(old_key)).unwrap();
            let mut imports = ProfileImports::default();
            let file = imports.begin(&wb, all);
            let earlier_presets = imports.begin(&wb, presets);
            // Same values from another window and a rejected edit install nothing.
            let peer = WorkbenchController::new(wb.settings().clone(), Default::default());
            imports.observe_settings(imports.issued, &peer);
            assert!(wb.import_keymap_json("{").is_err());
            assert_eq!(imports.remaining(&file, &wb), Some(all));
            wb.import_keymap_json(&shortcut(new_key)).unwrap();
            imports.saved(&[PortableProfileFile::Keymap]);
            let json = format!(
                r#"{{"schema_version":1,"app_version":"1","sections":{{"settings_conf":"active_preset = {selected}\nui_font = Menlo\n"}}}}"#
            );
            wb.import_profile_bundle_bytes(json.as_bytes(), all, &mut locations)
                .unwrap();
            imports.observe_settings(imports.issued, &wb);
            let remaining = BackupSelection {
                settings: false,
                keymap: false,
                presets: !protect,
                ..all
            };
            assert_eq!(imports.remaining(&file, &wb), Some(remaining));
            assert_eq!(
                imports.remaining(&earlier_presets, &wb),
                (!protect).then_some(presets)
            );
            // A new explicit presets-only restore can still remove the active preset.
            let fresh = imports.begin(&wb, presets);
            assert_eq!(imports.remaining(&fresh, &wb), Some(presets));
            let empty = br#"{"schema_version":1,"app_version":"1","sections":{"presets":[]}}"#;
            wb.import_profile_bundle_bytes(empty, presets, &mut locations)
                .unwrap();
            assert!(wb.presets().get("desk").is_none());
        }
    }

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
