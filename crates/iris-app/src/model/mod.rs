//! Unified headless [`AppModel`] facade (`crates/iris-app/src/model/`).
//!
//! Coordinates [`PlaybackOrchestrator`], [`CatalogController`], [`PluginController`],
//! and [`WorkbenchController`] behind non-public fields so external presentation crates
//! (`crates/iris`) can only read domain snapshots or invoke semantic domain commands.

mod catalog_ops;
mod debug;
mod photo_edits;
mod playback_ops;
mod plugin_ops;
mod presets_ops;
mod workbench_ops;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use futures::channel::mpsc::UnboundedReceiver;
use iris_core::catalog::SidebarMode;
use iris_core::keymap::Keymap;
use iris_core::locale::{AppLocale, UiLocale};
use iris_core::player::{Command, Session, SessionUpdate};
use iris_core::safe_mode::{LaunchMode, SafeModeReason};
use iris_core::settings::{OnEof, Settings};
use iris_core::store::Store;
use iris_plugin_host::{PluginHost, PluginUpdaterHandle, SafeModeInventory};
use iris_updater::{UpdaterEvent, UpdaterState};

use crate::catalog::CatalogController;
use crate::playback::{
    PlaybackOrchestrator, PlaybackView, ReadableSubtitleTrack, SessionPort, VideoAttachSlot,
    WindowShutdownCoordinator,
};
use crate::plugins::{
    ActiveCustomWorkbench, CatalogVisitManager, PluginContext, PluginController,
    WorkbenchExitOutcome,
};
use crate::updater::{UpdaterController, UpdaterTransition};
use crate::window_routing::WindowOccupancy;
use crate::workbench::{
    StartupWorkbench, WindowStateSnapshot, WorkbenchController, WorkbenchDomainChanges,
    WorkbenchSyncSnapshot,
};

pub use catalog_ops::{LocalOpenIntent, MediaOpenCommit};
#[cfg(any(debug_assertions, feature = "devtools"))]
pub use debug::{
    DebugBoundsJson, DebugColorsJson, DebugPluginsJson, DebugRect, DebugShellJson, DebugSizesJson,
    DebugStateSnapshot, DebugToolbarButtonJson, DebugUiJson, DebugUiSnapshot, DebugWindowSize,
    debug_json_rect, debug_json_string, parse_debug_filter,
};
pub use photo_edits::{HostAnnotationCompletion, PhotoHistoryAction};
pub use presets_ops::{
    GuardedPresetSwitchOutcome, PresetDeleteOutcome, PresetSaveOutcome, PresetSwitchOutcome,
};
pub use workbench_ops::{
    EffectiveShellConfig, PortableImportOutcome, ResetAppearanceOutcome, ThemeSelectError,
};

/// Unified headless application model for a single player window.
///
/// All internal sub-controllers are non-`pub` (`pub(crate)`), preventing presentation
/// layers (`crates/iris`) from directly reading or mutating internal fields or bypassing
/// cross-domain invariants (Fail-Closed settings persistence, `UiTheme` capability checks,
/// load fencing, and two-phase native shutdown ordering).
pub struct AppModel<S = Session> {
    pub(crate) playback: PlaybackOrchestrator<S>,
    pub(crate) catalog: CatalogController,
    pub(crate) plugins: PluginController,
    pub(crate) workbench: WorkbenchController,
    pub(crate) updater: UpdaterController,
    pub(crate) launch_mode: LaunchMode,
    pub(crate) custom_workbench: Option<ActiveCustomWorkbench>,
    pub(crate) pending_workbench_exit: Option<WorkbenchExitOutcome>,
    pub(crate) approved_custom_workbenches: BTreeMap<String, (String, [u8; 32])>,
    pub(crate) last_workbench_fault_notice: Option<String>,
    pub(crate) system_locale_tag: Option<String>,
    pub(crate) active_locale: UiLocale,
    pub(crate) last_non_loop_on_eof: OnEof,
    pub(crate) queue_pause_after_each: bool,
    /// Transient percent offset that moves the secondary subtitle below the
    /// overlay titlebar. Never persisted; the user setting stays untouched.
    pub(crate) secondary_sub_titlebar_clearance: i64,
    /// Admitted native queue loads can still fail before the session reports Loaded.
    opening_native_queue: Option<(
        u64,
        iris_core::media_uri::MediaUri,
        Option<crate::QueueReplay>,
    )>,
    privacy_epoch: u64,
    photo_edits: photo_edits::PhotoEdits,
}

impl AppModel<Session> {
    /// Opens a live window model sharing an app-level `Arc<PluginHost>` and singleton
    /// `Arc<PluginUpdaterHandle>`. The per-window `UpdaterController` starts disabled
    /// and receives mirrored [`UpdaterState`] updates from the app-level updater owner.
    pub fn open_shared_window(
        session: Session,
        plugin_host: Arc<PluginHost>,
        github_updater: Arc<PluginUpdaterHandle>,
        startup: StartupWorkbench,
        now: Instant,
    ) -> anyhow::Result<(
        Self,
        UnboundedReceiver<SessionUpdate>,
        UnboundedReceiver<()>,
    )> {
        let (playback, session_rx) = PlaybackOrchestrator::open_window(session, now)?;
        let (workbench, locations) = startup.into_parts();
        let launch_mode = if plugin_host.is_safe_mode() {
            LaunchMode::SafeMode(SafeModeReason::CliFlag)
        } else {
            LaunchMode::Normal
        };
        let (plugins, plugin_wake_rx) = if launch_mode.is_safe_mode() {
            PluginController::open_safe_mode_window(plugin_host, now)
        } else {
            PluginController::open_shared_window(
                plugin_host,
                github_updater,
                &workbench.settings.disabled_plugins,
                &workbench.settings.theme_id,
                now,
            )
        };
        let preset_sidebar_mode = (!launch_mode.is_safe_mode())
            .then(|| {
                workbench
                    .startup_preset_transition
                    .as_ref()
                    .and_then(|t| t.sidebar_mode)
            })
            .flatten();
        let mut catalog = CatalogController::with_stores(
            locations,
            Store::load(),
            preset_sidebar_mode.unwrap_or(SidebarMode::Browse),
            workbench.settings.sort_by,
            workbench.settings.sort_order,
        );
        if let Some(mode) = preset_sidebar_mode {
            catalog.set_sidebar_mode(mode);
        }
        let mut model =
            Self::from_parts_with_mode(playback, catalog, plugins, workbench, launch_mode);
        model.apply_startup_session_settings();
        Ok((model, session_rx, plugin_wake_rx))
    }

    /// Opens a Safe Mode window against a Safe Mode [`PluginHost`]: skips plugin themes,
    /// plugin presets, plugin workbenches, and plugin auto-updater polling while keeping
    /// local playback and native photo annotations operational.
    pub fn open_safe_mode_window(
        session: Session,
        plugin_host: Arc<PluginHost>,
        startup: StartupWorkbench,
        reason: SafeModeReason,
        now: Instant,
    ) -> anyhow::Result<(
        Self,
        UnboundedReceiver<SessionUpdate>,
        UnboundedReceiver<()>,
    )> {
        let (playback, session_rx) = PlaybackOrchestrator::open_window(session, now)?;
        let (workbench, locations) = startup.into_parts();
        let (plugins, plugin_wake_rx) = PluginController::open_safe_mode_window(plugin_host, now);
        let catalog = CatalogController::with_stores(
            locations,
            Store::load(),
            SidebarMode::Browse,
            workbench.settings.sort_by,
            workbench.settings.sort_order,
        );
        let mut model = Self::from_parts_with_mode(
            playback,
            catalog,
            plugins,
            workbench,
            LaunchMode::SafeMode(reason),
        );
        model.apply_startup_session_settings();
        Ok((model, session_rx, plugin_wake_rx))
    }

    /// Consumes the one-shot [`VideoAttachSlot`] so `crates/iris/src/ui/` can attach
    /// the platform `VideoSurface` exactly once during window startup.
    pub fn take_video_attach_slot(&mut self) -> Option<VideoAttachSlot<'_>> {
        self.playback.take_video_attach_slot()
    }
}

impl<S> AppModel<S> {
    /// Deterministic constructor assembling pre-built sub-controllers (used by `open_shared_window`
    /// and headless unit/contract tests).
    pub fn from_parts(
        playback: PlaybackOrchestrator<S>,
        catalog: CatalogController,
        plugins: PluginController,
        workbench: WorkbenchController,
    ) -> Self {
        let mode = if plugins.is_safe_mode() {
            LaunchMode::SafeMode(SafeModeReason::CliFlag)
        } else {
            LaunchMode::Normal
        };
        Self::from_parts_with_mode(playback, catalog, plugins, workbench, mode)
    }

    /// Deterministic constructor with an explicit [`LaunchMode`] for Normal or Safe Mode testing.
    pub fn from_parts_with_mode(
        mut playback: PlaybackOrchestrator<S>,
        mut catalog: CatalogController,
        plugins: PluginController,
        mut workbench: WorkbenchController,
        launch_mode: LaunchMode,
    ) -> Self {
        if launch_mode.is_safe_mode() {
            // Never activate deferred plugin presets or plugin source navigation in Safe Mode
            // without overwriting the user's persisted `settings.conf`.
            workbench.pending_startup_preset = None;
            workbench.pending_startup_open_source = None;
            workbench.startup_preset_transition = None;
        }
        playback.set_privacy_mode(workbench.settings.privacy_mode);
        catalog.sync_queue_privacy(workbench.settings.privacy_mode);
        let last_non_loop_on_eof = if workbench.settings.on_eof.is_loop_file() {
            OnEof::Pause
        } else {
            workbench.settings.on_eof
        };
        Self {
            playback,
            catalog,
            plugins,
            workbench,
            updater: UpdaterController::disabled(),
            launch_mode,
            custom_workbench: None,
            pending_workbench_exit: None,
            approved_custom_workbenches: BTreeMap::new(),
            last_workbench_fault_notice: None,
            system_locale_tag: None,
            active_locale: UiLocale::default(),
            last_non_loop_on_eof,
            queue_pause_after_each: false,
            secondary_sub_titlebar_clearance: 0,
            opening_native_queue: None,
            privacy_epoch: 0,
            photo_edits: Default::default(),
        }
    }

    /// Returns this window's active [`LaunchMode`] (`Normal` or `SafeMode(reason)`).
    pub const fn launch_mode(&self) -> LaunchMode {
        self.launch_mode
    }

    /// Returns `true` when this window is running in Safe Mode (plugins/workbenches/plugin updater off).
    pub const fn is_safe_mode(&self) -> bool {
        self.launch_mode.is_safe_mode() || self.plugins.is_safe_mode()
    }

    pub(super) fn sync_last_non_loop_on_eof(&mut self) {
        if !self.workbench.settings.on_eof.is_loop_file() {
            self.last_non_loop_on_eof = self.workbench.settings.on_eof;
        }
    }

    /// Reads installed plugin metadata on disk without instantiating or running any plugin code.
    pub fn safe_mode_inventory(&self) -> SafeModeInventory {
        self.plugins.safe_mode_inventory()
    }

    /// Disables `plugin_id` in Safe Mode by persisting `disabled_plugins` via Fail-Closed save.
    ///
    /// Returns `Err` and does NOT claim the plugin was disabled if `settings.conf` is
    /// write-blocked or cannot be persisted to disk.
    pub fn safe_mode_disable_plugin(&mut self, plugin_id: &str) -> Result<(), String> {
        self.workbench.safe_mode_disable_plugin(plugin_id)
    }

    /// Uninstalls a third-party plugin directly on disk in Safe Mode without executing Wasm.
    pub fn safe_mode_uninstall_plugin(
        &mut self,
        plugin_id: &str,
        delete_data: bool,
    ) -> Result<(), String> {
        self.plugins
            .safe_mode_uninstall(plugin_id, delete_data)
            .map_err(|code| crate::i18n::error_code_label(self.active_locale, code).to_owned())
    }

    /// Returns this window's multi-tab/multi-page catalog visit manager (strictly window-local).
    pub fn catalog_visits(&self) -> &CatalogVisitManager {
        &self.plugins.catalog_visits
    }

    /// Mutable access to this window's multi-tab/multi-page catalog visit manager.
    pub fn catalog_visits_mut(&mut self) -> &mut CatalogVisitManager {
        &mut self.plugins.catalog_visits
    }

    /// Resolves the UI locale for the current settings against an optional OS/environment tag.
    pub fn ui_locale(&self, system_tag: Option<&str>) -> UiLocale {
        self.workbench.ui_locale(system_tag)
    }

    /// Returns the currently active UI locale synced across all controllers.
    pub const fn active_ui_locale(&self) -> UiLocale {
        self.active_locale
    }

    /// Stores the platform/environment locale tag and synchronizes the resolved [`UiLocale`]
    /// across every sub-controller.
    pub fn set_system_locale_tag(&mut self, system_tag: Option<String>) -> UiLocale {
        self.system_locale_tag = system_tag;
        let loc = self.ui_locale(self.system_locale_tag.as_deref());
        self.sync_resolved_locale(loc);
        loc
    }

    /// Updates persisted `settings.locale`, re-resolves the active [`UiLocale`], and propagates
    /// it to every sub-controller.
    pub fn set_locale(
        &mut self,
        locale: AppLocale,
    ) -> Option<crate::workbench::WorkbenchDomainChanges> {
        let changes = self.workbench.set_locale(locale)?;
        let loc = self.ui_locale(self.system_locale_tag.as_deref());
        self.sync_resolved_locale(loc);
        Some(changes)
    }

    fn sync_resolved_locale(&mut self, locale: UiLocale) {
        self.active_locale = locale;
        iris_plugin_host::PluginRegistry::set_error_locale(locale);
        self.playback.set_locale(locale);
        self.catalog.set_locale(locale);
        self.plugins.set_locale(locale);
        self.updater.set_locale(locale);
        self.workbench.set_resolved_locale(locale);
        self.refresh_custom_workbench_locale();
    }

    pub fn set_updater_controller(&mut self, mut updater: UpdaterController) {
        updater.set_locale(self.active_locale);
        self.updater = updater;
    }

    pub fn take_updater_receiver(&mut self) -> Option<UnboundedReceiver<UpdaterEvent>> {
        self.updater.take_receiver()
    }

    pub fn updater_state(&self) -> &UpdaterState {
        self.updater.state()
    }

    pub fn check_for_updates(&mut self, manual: bool, now: Instant) -> bool {
        let mode = self.workbench.settings.auto_update;
        self.updater.check_for_updates(manual, mode, now)
    }

    pub fn download_available_update(&mut self) -> bool {
        self.updater.download_available()
    }

    pub fn on_updater_event(&mut self, event: UpdaterEvent) -> UpdaterTransition {
        self.updater.apply_event(event)
    }

    pub fn mirror_updater_state(&mut self, next: UpdaterState) -> UpdaterTransition {
        self.updater.mirror_state(next)
    }

    pub fn clone_workbench_for_secondary_window(&self) -> StartupWorkbench {
        let mut startup = self.workbench.clone_for_secondary_window();
        let locations = self.catalog.locations();
        if locations.has_restore_conflict() {
            startup.locations = Some(locations.clone());
        }
        startup
    }

    pub fn export_workbench_sync_snapshot(&self) -> WorkbenchSyncSnapshot {
        let mut snap = self.workbench.export_sync_snapshot();
        let locations = self.catalog.locations();
        if locations.has_restore_conflict() {
            snap.blocked_locations_path = locations.persistence_path();
        }
        snap
    }

    /// A sibling can have a newer edit queued. Adopt the source's file protections
    /// independently of whether the rest of this snapshot can be applied.
    pub fn inherit_workbench_write_blocks(&mut self, snap: &WorkbenchSyncSnapshot) -> bool {
        let mut changed = false;
        let locations = self.catalog.locations();
        if snap.blocked_locations_path.is_some()
            && !locations.has_restore_conflict()
            && locations.persistence_path() == snap.blocked_locations_path
        {
            self.catalog.locations_mut().block_writes();
            changed = true;
        }
        if snap.preset_rt.is_settings_write_blocked()
            && !self.workbench.is_settings_write_blocked()
            && self.workbench.preset_rt.settings_path() == snap.preset_rt.settings_path()
        {
            self.workbench.preset_rt.block_settings_writes();
            changed = true;
        }
        if snap.keymap.is_write_blocked()
            && !self.workbench.keymap.is_write_blocked()
            && self.workbench.keymap.persistence_path() == snap.keymap.persistence_path()
        {
            self.workbench.keymap.block_writes();
            changed = true;
        }
        if snap.presets.is_write_blocked()
            && !self.workbench.presets.is_write_blocked()
            && self.workbench.presets.persistence_path() == snap.presets.persistence_path()
        {
            self.workbench.presets.block_writes();
            changed = true;
        }
        changed
    }

    pub fn playback(&self) -> &PlaybackOrchestrator<S> {
        &self.playback
    }

    pub fn playback_mut(&mut self) -> &mut PlaybackOrchestrator<S> {
        &mut self.playback
    }

    /// Read-only, non-blocking view of the playback session for renderers.
    pub fn playback_view(&self) -> PlaybackView<'_, S>
    where
        S: SessionPort,
    {
        self.playback
            .view_with_privacy(self.workbench.settings.privacy_mode)
    }

    /// Readable text subtitle tracks on the active media paired with their monotonic `content_revision`.
    pub fn readable_subtitle_tracks(&self) -> Vec<ReadableSubtitleTrack>
    where
        S: SessionPort,
    {
        self.playback.readable_subtitle_tracks()
    }

    /// Current monotonic `content_revision` for subtitle track `track_id`.
    pub fn subtitle_track_revision(&self, track_id: i64) -> u64 {
        self.playback.subtitle_track_revision(track_id)
    }

    pub fn catalog(&self) -> &CatalogController {
        &self.catalog
    }

    pub fn plugins(&self) -> &PluginController {
        &self.plugins
    }

    pub fn workbench(&self) -> &WorkbenchController {
        &self.workbench
    }

    pub fn workbench_mut(&mut self) -> &mut WorkbenchController {
        &mut self.workbench
    }

    pub fn settings(&self) -> &Settings {
        self.workbench.settings()
    }

    pub fn keymap(&self) -> &Keymap {
        self.workbench.keymap()
    }
}

impl<S: SessionPort> AppModel<S> {
    /// Applies restored startup settings, initial photo canvas background, audio output
    /// device, remembered volume/mute/speed/subtitle visibility, and any cold-startup
    /// preset transition (`speed` / `aspect`) onto the playback session.
    pub fn apply_startup_session_settings(&mut self) {
        let settings = self.session_settings();
        let startup_tr = self.workbench.startup_preset_transition.take();
        let session = self.playback.session_mut();
        session.apply_settings(&settings);
        session.set_initial_photo_background(settings.photo_background);
        if settings.audio_device != "auto" && !settings.audio_device.is_empty() {
            let _ = session.execute(Command::SetAudioDevice(settings.audio_device.clone()));
        }
        if let Some(vol) = settings.volume {
            let _ = session.execute(Command::SetVolume(vol));
        }
        // Apply remembered mute AFTER SetVolume because SetVolume(> 0) clears mute.
        if settings.muted {
            let _ = session.execute(Command::SetMute(true));
        }
        if let Some(speed) = startup_tr.as_ref().and_then(|t| t.speed) {
            let _ = session.execute(Command::SetSpeed(speed));
        } else if let Some(speed) = settings.speed {
            let _ = session.execute(Command::SetSpeed(speed));
        }
        if !settings.sub_visible {
            let _ = session.execute(Command::SetSubVisibility(false));
        }
        if let Some(aspect) = startup_tr.as_ref().and_then(|t| t.aspect) {
            let _ = session.execute(Command::SetAspect(aspect));
        }
    }

    /// Phase 1a of two-phase native window shutdown: stops `WindowSession`, `PluginHost`, and background updater.
    pub fn shutdown_plugins(&self) {
        self.updater.shutdown();
        self.plugins.shutdown();
    }

    /// Phase 1b of two-phase native window shutdown: flushes `Store` playback progress
    /// synchronously, commits window geometry/mode, and flushes any pending deferred
    /// global memory edits to `settings.conf`.
    pub fn persist_shutdown_state(&mut self, window_state_to_save: Option<WindowStateSnapshot>) {
        self.playback.clear_ready_seek_progress_flush();
        let progress = self.plugins.player_progress(self.playback.session());
        self.catalog.flush_on_shutdown(
            progress,
            self.workbench.settings.resume_playback,
            self.plugins.scoped_released(),
            self.workbench.settings.privacy_mode,
        );
        self.playback
            .cancel_temporary_speed_boost(crate::playback::SpeedBoostCancelReason::ResetToIdle);
        let effective_window_state = sanitize_window_state_for_custom_workbench(
            window_state_to_save,
            self.custom_workbench.as_ref(),
        );
        self.workbench
            .persist_shutdown_baseline(effective_window_state);
    }

    /// Classifies this window's current media occupancy for multi-window open routing.
    pub fn window_occupancy(&self) -> WindowOccupancy {
        let session = self.playback.session();
        let st = session.state();
        WindowOccupancy::from_state(
            session.kind(),
            session.is_loaded(),
            st.paused,
            st.ended,
            self.has_media_load_pending(),
            session.is_failed(),
        )
    }

    /// Computes the current Now Playing metadata snapshot for this window without
    /// mutating throttle timers (used by app-level macOS Now Playing arbitration).
    pub fn current_now_playing_snapshot(&self) -> Option<crate::playback::NowPlayingSnapshot> {
        crate::playback::compute_now_playing(self.playback.view())
    }

    /// Applies a sibling window's [`WorkbenchSyncSnapshot`] in memory (no disk write),
    /// synchronizing resolved locale, active plugin theme selection, and mpv session
    /// settings while preserving window-local layout/geometry/pin/volume/speed state.
    pub fn apply_workbench_sync_snapshot(
        &mut self,
        snap: &WorkbenchSyncSnapshot,
    ) -> WorkbenchDomainChanges {
        let previous_settings = self.workbench.settings.clone();
        let mut changes = self.workbench.apply_sync_snapshot(snap);
        changes.changed |= self.inherit_workbench_write_blocks(snap);
        self.sync_last_non_loop_on_eof();
        self.sync_privacy();
        if changes.locale_changed {
            let loc = self.ui_locale(self.system_locale_tag.as_deref());
            self.sync_resolved_locale(loc);
        }
        if changes.theme_changed && !self.is_safe_mode() {
            let theme_id = self.workbench.settings.theme_id.clone();
            if self.plugins.select_theme(&theme_id).is_err() {
                let _ = self.plugins.select_theme("graphite");
            }
        }
        // Write guards, save retries, and remembered-baseline updates (`speed`, `volume`,
        // `muted`, `sub_visible`, photo preferences) propagate the shared baseline for
        // future windows and relaunches without replaying live mpv config on open siblings.
        if !self
            .workbench
            .settings
            .live_session_config_eq(&previous_settings)
        {
            let session_settings = self.session_settings();
            self.playback
                .session_mut()
                .apply_settings(&session_settings);
        }
        changes
    }

    /// Reloads shared bookmarks and `Store` records/recent/annotations from disk (merging
    /// any pending local edits safely under lock) and rebuilds catalog rows.
    pub fn refresh_shared_stores(&mut self) -> bool {
        let favs_changed = self.with_progress_sync(|app, _| app.catalog.refresh_shared_stores());
        self.photo_edits.observe(self.catalog.store());
        self.rebuild_directory_rows();
        favs_changed
    }

    /// Executes the idempotent 6-step two-phase window shutdown sequence via `coordinator`,
    /// guaranteeing that `drop_video_surface_first` completes strictly BEFORE `Session::shutdown()`.
    /// Multi-window app quit flushes playback progress on every window while persisting
    /// `settings.conf` only for the focused/MRU window (`persist_settings = true`).
    pub fn shutdown_with_coordinator_and_persist(
        &mut self,
        coordinator: &mut WindowShutdownCoordinator,
        window_state_to_save: Option<WindowStateSnapshot>,
        persist_settings: bool,
        disable_sleep_preventer: impl FnOnce(),
        release_media_keys: impl FnOnce(),
        drop_video_surface_first: impl FnOnce(),
    ) -> bool {
        if coordinator.is_done() {
            return false;
        }
        // Once the UI stops presenting frames, mpv can starve its audio
        // output while plugins and stores finish. Freeze playback before
        // draining them, keeping the surface alive until native teardown.
        let session = self.playback.session_mut();
        let state = session.state();
        if session.is_loaded() && !state.paused && !state.ended {
            let _ = session.execute(Command::SetPaused(true));
        }
        self.playback.clear_ready_seek_progress_flush();
        let effective_window_state = sanitize_window_state_for_custom_workbench(
            window_state_to_save,
            self.custom_workbench.as_ref(),
        );
        self.playback
            .cancel_temporary_speed_boost(crate::playback::SpeedBoostCancelReason::ResetToIdle);
        if let Some(wb) = self.custom_workbench.take() {
            self.plugins
                .close_workbench_instance(wb.workbench_instance_id);
            let _ = self.plugins.release_plugin_ui(&wb.plugin_id);
        }
        let Self {
            playback,
            catalog,
            plugins,
            workbench,
            updater,
            ..
        } = self;
        coordinator.run_once(
            disable_sleep_preventer,
            release_media_keys,
            || {
                updater.shutdown();
                plugins.shutdown();
            },
            || {
                let progress = plugins.player_progress(playback.session());
                catalog.flush_on_shutdown(
                    progress,
                    workbench.settings.resume_playback,
                    plugins.scoped_released(),
                    workbench.settings.privacy_mode,
                );
                if persist_settings {
                    workbench.persist_shutdown_baseline(effective_window_state);
                } else if workbench.has_deferred_save() {
                    let _ = workbench.flush_deferred_save();
                }
            },
            drop_video_surface_first,
            || playback.shutdown(),
        )
    }

    pub(super) fn sync_plugin_workspace_fields(&mut self) {
        let locale = match self.active_locale {
            UiLocale::ZhHans => "zh-hans",
            UiLocale::En => "en",
        };
        let active_theme_id = self.workbench.settings.theme_id.as_str();
        let theme_mode = self
            .plugins
            .active_theme_summary()
            .and_then(|t| t.mode)
            .map(|mode| match mode {
                iris_api::ThemeMode::Light => "light",
                iris_api::ThemeMode::Dark => "dark",
            })
            .unwrap_or_else(|| {
                if matches!(active_theme_id, "daylight" | "paper") {
                    "light"
                } else {
                    "dark"
                }
            });
        let always_on_top = self.workbench.settings.always_on_top_mode.should_pin(false);
        let sidebar_open = self.workbench.settings.directory_open;
        let sidebar_mode = self.catalog.sidebar_mode();
        let effective_on_eof = self.effective_playback_mode();
        let meta = self.plugins.workspace_meta_mut();
        update_string_in_place(&mut meta.locale, locale);
        update_string_in_place(&mut meta.theme_mode, theme_mode);
        update_string_in_place(&mut meta.active_theme_id, active_theme_id);
        meta.always_on_top = always_on_top;
        meta.sidebar_open = sidebar_open;
        meta.sidebar_mode = sidebar_mode;
        meta.on_eof = effective_on_eof;
    }

    pub(super) fn sync_plugin_queue_fields(&mut self) {
        let queue_len = self.catalog.queue().len() as u32;
        let queue_index = if queue_len == 0 {
            None
        } else {
            self.loaded_media_uri()
                .filter(|u| self.catalog.is_queue_active(Some(u)))
                .and_then(|u| self.catalog.current_queue_index(&u))
                .map(|ix| ix as u32)
        };
        let queue_order = self.catalog.queue_order();
        let revision = self.catalog.queue().revision();
        let meta = self.plugins.workspace_meta_mut();
        meta.queue_len = queue_len;
        meta.queue_index = queue_index;
        meta.queue_order = queue_order;
        if meta.queue_revision != revision {
            meta.queue_revision = revision;
            self.plugins.window().set_queue_revision(revision);
        }
    }

    pub(super) fn sync_plugin_context_meta(&mut self) {
        self.sync_plugin_workspace_fields();
        self.sync_plugin_queue_fields();
        let (video_fps, video_codec) = self
            .playback
            .cached_stats()
            .map(|s| {
                (
                    s.video_fps,
                    (!s.video_codec.trim().is_empty()).then_some(s.video_codec.as_str()),
                )
            })
            .unwrap_or((None, None));
        let audio_codec = self
            .playback
            .session()
            .state()
            .audio_parameters
            .codec
            .as_deref();
        let meta = self.plugins.workspace_meta_mut();
        meta.video_fps = video_fps;
        update_opt_string_in_place(&mut meta.video_codec, video_codec);
        update_opt_string_in_place(&mut meta.audio_codec, audio_codec);
    }

    pub(super) fn with_plugin_ctx<R>(
        &mut self,
        f: impl FnOnce(&mut PluginController, PluginContext<'_, S>) -> R,
    ) -> R {
        self.sync_plugin_context_meta();
        // A plugin edit may finish a deferred refresh. Ordinary polls have
        // no pending edits and need no progress snapshot.
        if self.catalog.store().is_dirty() {
            self.with_progress_sync(|app, _| app.run_plugin_ctx(f))
        } else {
            self.run_plugin_ctx(f)
        }
    }

    fn run_plugin_ctx<R>(
        &mut self,
        f: impl FnOnce(&mut PluginController, PluginContext<'_, S>) -> R,
    ) -> R {
        let plugins = &mut self.plugins;
        let (player, ownership) = self.playback.session_and_ownership_mut();
        let settings = &self.workbench.settings;
        self.catalog.with_plugin_parts(|store, active_source| {
            f(
                plugins,
                PluginContext {
                    player,
                    store,
                    settings,
                    active_source,
                    ownership: Some(ownership),
                },
            )
        })
    }
}

fn sanitize_window_state_for_custom_workbench(
    window_state_to_save: Option<WindowStateSnapshot>,
    active_workbench: Option<&ActiveCustomWorkbench>,
) -> Option<WindowStateSnapshot> {
    let mut snap = window_state_to_save?;
    if let Some(wb) = active_workbench {
        // Never persist a custom mini workbench's window size into `settings.conf`:
        // restore `pre_enter_normal_size` if captured, or suppress size overwrite.
        snap.normal_size = wb.pre_enter_normal_size.map(|(w, h)| (w as f32, h as f32));
    }
    Some(snap)
}

fn update_string_in_place(dst: &mut String, src: &str) {
    if dst.as_str() != src {
        dst.clear();
        dst.push_str(src);
    }
}

fn update_opt_string_in_place(dst: &mut Option<String>, src: Option<&str>) {
    match (dst.as_mut(), src) {
        (Some(existing), Some(val)) => update_string_in_place(existing, val),
        (None, Some(val)) => *dst = Some(val.to_owned()),
        (Some(_), None) => *dst = None,
        (None, None) => {}
    }
}

#[cfg(test)]
mod tests;
