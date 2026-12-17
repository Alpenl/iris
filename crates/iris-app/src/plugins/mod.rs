//! Headless [`PluginController`] vertical slice: single owner of `PluginHost`,
//! `WindowSession`, modal submit state, source browse/resolve correlation, stream
//! playlist & variant metadata, host consent sheets, and enhancement/overlay state.

mod catalog_visits;
mod commands;
mod consent;
mod custom_workbench;
mod diagnostics;
mod directory;
mod dispatch;
mod enhance;
mod github;
mod lifecycle;
mod modal;
mod ports;
mod presets;
mod sources;
mod thumbnails;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedReceiver;
use iris_api::v2::{
    Capability, ComponentSlotSpec, ErrorCode, Generation, Id, SubtitleTransferSpec, WireU64,
    enhance::{Chapter as ApiChapter, HeatRange, SkipRange},
    source::{
        PlaybackSnapshot, PlaylistEntry, SourceDescriptor, SourceEntry, SourceEntrySummary,
        SourceFilter,
    },
};
use iris_api::{
    CommandSpec, DecorNode, OverlayNode, PluginModal, SidebarPanel, SourceProviderSpec,
    StatusBadge, ToolbarButton, UiThemeSpec, WorkbenchSpec,
};
use iris_core::catalog::{QueueOrder, SidebarMode};
use iris_core::locale::UiLocale;
use iris_core::player::AspectMode;
use iris_core::settings::OnEof;
use iris_core::store::Store;
use iris_plugin_host::{
    BeginSubtitleTranslationParams, OriginSummary, OverlayFrame, PluginHost, PluginInfo,
    PluginLifecycleSnapshot, PluginUpdaterHandle, ReviewSummary, SafeModeInventory,
    SubtitleTransferGrant, ValidatedWorkbenchBundle, WindowSession,
};

pub use crate::i18n::error_code_label;
pub use catalog_visits::{
    CatalogEntryKey, CatalogGridWindow, CatalogHistorySnapshot, CatalogPaginationError,
    CatalogVisit, CatalogVisitEntry, CatalogVisitManager, InFlightPlayEntry,
    MAX_STALE_REQUERY_PAGES, NewCatalogVisit, PageApplyOutcome, PlayEntryGate,
    StaleCursorRecoveryAction,
};
pub use commands::PluginPlaylistStep;
pub use consent::REVIEW_EXPIRY;
pub use custom_workbench::{
    ActiveCustomWorkbench, AuxiliaryAction, ButtonMeaning, ButtonReleaseOutcome,
    DIAL_CONFIRM_TIMEOUT, DIAL_CONFIRM_TOLERANCE_SECS, DialAdjustment, DialCancelReason,
    DialDragState, DialPendingConfirm, DialReleaseOutcome, DialStepOutcome,
    MAX_AUXILIARY_WINDOWS_PER_WORKBENCH, WorkbenchButtonState, WorkbenchConsentPrompt,
    WorkbenchDialState, WorkbenchEnterOutcome, WorkbenchExitOutcome, WorkbenchExitReason,
    WorkbenchPageEntry, WorkbenchPageState, build_workbench_consent_prompt,
    format_workbench_numeric_binding, resolve_workbench_text,
};
pub use directory::{
    AuditCapabilityGroup, CapabilityAuditEntry, CapabilityAuditGroup, PluginDirectoryState,
    PluginThemeOption, PluginThemeStatus, capability_audit_groups, filtered_registry_entries,
    plugin_theme_options, plugin_theme_status_for,
};
pub use enhance::{PendingHostAnnotation, can_seek_skip_range};
pub use github::{PLUGIN_AUTO_CHECK_INTERVAL, PluginGithubCardState, PluginGithubMirror};
pub use iris_api::SourceErrorKind;
pub use iris_plugin_host::{
    DEFAULT_PLUGIN_REGISTRY_URL, DiagnosticSource, MAX_DIAGNOSTIC_LOGS_PER_PLUGIN,
    MAX_DIAGNOSTIC_PLUGINS, PluginDiagnosticsSnapshot, PluginLogEntry, PluginRegistry, QuotaItem,
    RegistryEntry, RegistryKind, RuntimeReason, RuntimeState, SafeModePluginRecord, SourceError,
};
pub use lifecycle::{
    MAX_PENDING_INTENTS, PENDING_INTENT_TTL, PendingIntentKind, ScopedPendingIntent,
};
pub use modal::{PluginModalState, ViewTimerSlot, run_view_timer};
pub(crate) use ports::PluginPlaybackMutation;
pub use ports::{
    OpenUrlOutcome, PlayerProgress, PluginBatchOutcome, PluginContext, PluginDomainChanges,
    PluginSideEffect, SessionPort,
};
pub use sources::{
    ActiveSource, ActiveStreamMeta, PendingBrowseRequest, PendingResolveRequest, PluginSourceView,
    SOURCE_TIMEOUT, SourceHealth, StreamReply, find_plugin_playlist_index, remote_search_query,
    resolve_playlist_current, should_record_progress, should_suppress_playback_error_toast,
};
pub use thumbnails::{
    MAX_REMOTE_THUMB_CONCURRENT, QUOTA_RETRY_COOLDOWN, StartedThumbnailFetch, ThumbKey,
    ThumbnailCache, ThumbnailFetchKey,
};

use consent::HostConsentState;
use enhance::{AnnotationJobState, step_overlay_frame_inner, timeline_ranges_view};
use github::GithubPluginOrchestrator;
use modal::{resolve_modal_timer, resolve_sidebar_timers};
use sources::{BrowseState, StreamPlaybackState};

const TICK_MIN_INTERVAL: Duration = Duration::from_millis(200);

/// Cached workspace, queue, and codec metadata mirrored into `PlaybackSnapshot` and
/// opt-in `WorkspaceChanged` / `QueueChanged` plugin events.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct WorkspaceSnapshotMeta {
    pub locale: String,
    pub theme_mode: String,
    pub active_theme_id: String,
    pub fullscreen: bool,
    pub always_on_top: bool,
    pub sidebar_open: bool,
    pub sidebar_mode: SidebarMode,
    pub queue_len: u32,
    pub queue_index: Option<u32>,
    pub queue_order: QueueOrder,
    pub on_eof: OnEof,
    pub video_fps: Option<f64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WorkspaceEventDigest {
    pub locale: String,
    pub theme_mode: String,
    pub active_theme_id: String,
    pub fullscreen: bool,
    pub always_on_top: bool,
    pub sidebar_open: bool,
    pub sidebar_mode: SidebarMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QueueEventDigest {
    pub len: u32,
    pub current_index: Option<u32>,
    pub order: QueueOrder,
}

/// Lightweight non-allocating summary of the active plugin theme's layout/mode hints,
/// kept in sync with [`WindowSession`] so hot-path shell/chrome queries never clone
/// [`UiThemeSpec`] (with its 26 color/font strings and up to 128 SVG icon documents).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ActiveThemeSummary {
    pub mode: Option<iris_api::ThemeMode>,
    pub shell: Option<iris_api::UiShellSpec>,
}

/// Single authoritative owner of plugin orchestration state across an application window.
pub struct PluginController {
    host: Arc<PluginHost>,
    owns_host: bool,
    owns_github_updater: bool,
    safe_mode: bool,
    window: WindowSession,
    last_tick: Instant,
    pending_intents: Vec<ScopedPendingIntent>,
    deferred_preset_activation: Option<String>,
    subtitle_track_revisions: BTreeMap<i64, u64>,
    alive_workbench_ids: BTreeSet<Id>,
    browse: BrowseState,
    stream: StreamPlaybackState,
    consent: HostConsentState,
    modal: PluginModalState,
    overlay_frame: Option<Arc<OverlayFrame>>,
    annotations: AnnotationJobState,
    github: GithubPluginOrchestrator,
    directory: PluginDirectoryState,
    workspace_meta: WorkspaceSnapshotMeta,
    selected_theme_plugin: Option<String>,
    cached_theme_summary: Option<(
        String,
        Option<Arc<iris_plugin_host::Binding>>,
        ActiveThemeSummary,
    )>,
    cached_state_listener_bindings: Vec<Arc<iris_plugin_host::Binding>>,
    last_state_snapshot: Option<PlaybackSnapshot>,
    last_state_media_uri: Option<iris_core::media_uri::MediaUri>,
    last_workspace_event: Option<WorkspaceEventDigest>,
    last_queue_event: Option<QueueEventDigest>,
    locale: UiLocale,
}

impl PluginController {
    /// Opens a window session against an owned `host`, seeding initial theme overrides.
    pub fn open_window(
        host: PluginHost,
        disabled_plugins: &[String],
        theme_id: &str,
        now: Instant,
    ) -> (Self, UnboundedReceiver<()>) {
        let safe_mode = host.is_safe_mode();
        Self::open_window_inner(
            Arc::new(host),
            true,
            (!safe_mode).then(|| Arc::new(PluginUpdaterHandle::disabled())),
            !safe_mode,
            safe_mode,
            disabled_plugins,
            theme_id,
            now,
        )
    }

    /// Opens a window session against a shared app-level `Arc<PluginHost>` and shared
    /// singleton `Arc<PluginUpdaterHandle>`. Closing this window shuts down only its
    /// [`WindowSession`], leaving the shared `PluginHost` and GitHub updater alive for
    /// sibling windows until app quit.
    pub fn open_shared_window(
        host: Arc<PluginHost>,
        github_updater: Arc<PluginUpdaterHandle>,
        disabled_plugins: &[String],
        theme_id: &str,
        now: Instant,
    ) -> (Self, UnboundedReceiver<()>) {
        let safe_mode = host.is_safe_mode();
        Self::open_window_inner(
            host,
            false,
            (!safe_mode).then_some(github_updater),
            false,
            safe_mode,
            disabled_plugins,
            theme_id,
            now,
        )
    }

    /// Opens a Safe Mode window session against a Safe Mode [`PluginHost`]:
    /// skips plugin themes, plugin presets, plugin workbenches, and sets the GitHub
    /// plugin auto-updater handle to `None` (zero background polling or Wasm execution).
    pub fn open_safe_mode_window(
        host: Arc<PluginHost>,
        now: Instant,
    ) -> (Self, UnboundedReceiver<()>) {
        Self::open_window_inner(host, false, None, false, true, &[], "graphite", now)
    }

    #[allow(clippy::too_many_arguments)]
    fn open_window_inner(
        host: Arc<PluginHost>,
        owns_host: bool,
        github_updater: Option<Arc<PluginUpdaterHandle>>,
        owns_github_updater: bool,
        safe_mode: bool,
        disabled_plugins: &[String],
        theme_id: &str,
        now: Instant,
    ) -> (Self, UnboundedReceiver<()>) {
        let effective_theme_id = if safe_mode { "graphite" } else { theme_id };
        let (window, wake_rx) = host.open_window(disabled_plugins, effective_theme_id);
        let mut modal = PluginModalState::default();
        if !safe_mode && window.active_modal().is_some() {
            modal.mark_focus_pending();
        }
        let mut github = GithubPluginOrchestrator::default();
        github.handle = if safe_mode { None } else { github_updater };
        let mut ctrl = Self {
            host,
            owns_host,
            owns_github_updater: owns_github_updater && !safe_mode,
            safe_mode,
            window,
            last_tick: now,
            pending_intents: Vec::new(),
            deferred_preset_activation: None,
            subtitle_track_revisions: BTreeMap::new(),
            alive_workbench_ids: BTreeSet::new(),
            browse: BrowseState::default(),
            stream: StreamPlaybackState::default(),
            consent: HostConsentState::default(),
            modal,
            overlay_frame: None,
            annotations: AnnotationJobState::default(),
            github,
            directory: PluginDirectoryState::default(),
            workspace_meta: WorkspaceSnapshotMeta {
                locale: "zh-hans".into(),
                theme_mode: "dark".into(),
                active_theme_id: effective_theme_id.to_owned(),
                ..WorkspaceSnapshotMeta::default()
            },
            selected_theme_plugin: (!safe_mode)
                .then(|| {
                    effective_theme_id
                        .strip_prefix("plugin:")
                        .map(str::to_owned)
                })
                .flatten(),
            cached_theme_summary: None,
            cached_state_listener_bindings: Vec::new(),
            last_state_snapshot: None,
            last_state_media_uri: None,
            last_workspace_event: None,
            last_queue_event: None,
            locale: UiLocale::default(),
        };
        ctrl.refresh_window_slot_cache();
        (ctrl, wake_rx)
    }

    pub const fn is_safe_mode(&self) -> bool {
        self.safe_mode
    }

    /// Reads installed plugin metadata on disk without executing any plugin code.
    pub fn safe_mode_inventory(&self) -> SafeModeInventory {
        self.host.read_safe_mode_inventory()
    }

    /// Uninstalls an installed third-party plugin directly on disk in Safe Mode.
    pub fn safe_mode_uninstall(&self, plugin_id: &str, delete_data: bool) -> Result<(), ErrorCode> {
        self.host.safe_mode_uninstall(plugin_id, delete_data)
    }

    /// Returns atomic plugin lifecycle counters from the underlying [`PluginHost`].
    pub fn telemetry(&self) -> PluginLifecycleSnapshot {
        self.host.telemetry()
    }

    pub fn set_locale(&mut self, locale: UiLocale) {
        self.locale = locale;
    }

    pub const fn locale(&self) -> UiLocale {
        self.locale
    }

    pub(crate) fn cancel_host_annotations(&self) {
        self.annotations.cancel_in_flight();
    }

    /// Shuts down the active window session, and tears down the underlying `PluginHost`
    /// and `PluginUpdaterHandle` only when exclusively owned by this controller.
    pub fn shutdown(&self) {
        self.cancel_host_annotations();
        if self.owns_github_updater
            && let Some(handle) = self.github.handle.as_ref()
        {
            handle.shutdown();
        }
        self.window.shutdown();
        if self.owns_host {
            self.host.shutdown();
        }
    }

    pub fn host(&self) -> &PluginHost {
        &self.host
    }

    pub fn shared_host(&self) -> Arc<PluginHost> {
        Arc::clone(&self.host)
    }

    pub fn window(&self) -> &WindowSession {
        &self.window
    }

    pub fn list(&self) -> &[PluginInfo] {
        self.window.list()
    }

    /// The manifest name users know a plugin by, falling back to its id.
    pub fn display_name(&self, plugin_id: &str) -> String {
        self.list()
            .iter()
            .find(|info| info.id == plugin_id)
            .and_then(|info| {
                info.binding
                    .as_ref()
                    .map(|b| b.manifest.name.trim().to_owned())
                    .or_else(|| info.manifest.as_deref().map(|m| m.name.trim().to_owned()))
            })
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| plugin_id.to_owned())
    }

    pub fn is_ready(&self, plugin_id: &str) -> bool {
        self.window.is_ready(plugin_id)
    }

    /// Returns `true` only after this window has polled and synced `plugin_id`'s
    /// attached state (including replayed global `SetTheme` / `SetPresets` commands).
    pub fn is_synced(&self, plugin_id: &str) -> bool {
        self.window.is_synced(plugin_id)
    }

    /// Keep the preset while an enabled plugin is transitioning. A pending
    /// uninstall may fail and the same installation will be attached again.
    pub fn is_plugin_attaching_or_loading(&self, plugin_id: &str) -> bool {
        self.list().iter().any(|p| {
            p.id == plugin_id
                && p.enabled
                && (matches!(
                    p.status,
                    iris_plugin_host::PluginStatus::Dormant
                        | iris_plugin_host::PluginStatus::Loading
                        | iris_plugin_host::PluginStatus::Stopping
                ) || (p.status == iris_plugin_host::PluginStatus::Ready
                    && !self.window.is_synced(plugin_id)))
        })
    }

    pub fn generation(&self) -> Generation {
        self.window.generation()
    }

    pub fn has_state_listeners(&self) -> bool {
        self.cached_state_listener_bindings
            .iter()
            .any(|b| b.is_live())
    }

    fn is_static_theme_plugin_available(&self, plugin_id: &str) -> bool {
        self.window.list().iter().any(|p| {
            p.id == plugin_id
                && p.enabled
                && matches!(
                    p.status,
                    iris_plugin_host::PluginStatus::Dormant
                        | iris_plugin_host::PluginStatus::Loading
                        | iris_plugin_host::PluginStatus::Ready
                )
                && p.has_ui_theme_grant()
        })
    }

    pub(crate) fn active_theme_summary(&self) -> Option<&ActiveThemeSummary> {
        if self.safe_mode {
            return None;
        }
        let selected = self.selected_theme_plugin.as_deref()?;
        let (pid, binding, summary) = self.cached_theme_summary.as_ref()?;
        if pid != selected {
            return None;
        }
        let valid = match binding {
            Some(b) => b.is_live(),
            None => self.is_static_theme_plugin_available(pid),
        };
        valid.then_some(summary)
    }

    pub(super) fn refresh_theme_summary(&mut self) {
        if self.safe_mode {
            self.cached_theme_summary = None;
            return;
        }
        let active = self
            .selected_theme_plugin
            .as_ref()
            .and_then(|_| self.window.active_theme());
        self.refresh_theme_summary_with(active.as_ref());
    }

    fn refresh_theme_summary_with(&mut self, active: Option<&UiThemeSpec>) {
        self.cached_theme_summary = active.and_then(|t| {
            let pid = self.selected_theme_plugin.as_deref()?;
            let info = self.window.list().iter().find(|p| {
                p.id == pid
                    && p.enabled
                    && matches!(
                        p.status,
                        iris_plugin_host::PluginStatus::Dormant
                            | iris_plugin_host::PluginStatus::Loading
                            | iris_plugin_host::PluginStatus::Ready
                    )
                    && p.has_ui_theme_grant()
            })?;
            let binding = info.binding.as_ref().filter(|b| b.is_live()).cloned();
            Some((
                pid.to_owned(),
                binding,
                ActiveThemeSummary {
                    mode: t.mode,
                    shell: t.shell.clone(),
                },
            ))
        });
    }

    pub(super) fn refresh_state_listeners(&mut self) {
        self.cached_state_listener_bindings.clear();
        if !self.window.has_state_listeners() {
            return;
        }
        for p in self.window.list() {
            if p.enabled
                && p.status == iris_plugin_host::PluginStatus::Ready
                && self.window.is_ready(&p.id)
                && let Some(b) = p.binding.as_ref().filter(|b| {
                    b.is_live()
                        && (b.installed.grants.contains(&Capability::ReadState)
                            || b.installed.grants.contains(&Capability::UiOverlay)
                            || b.installed.grants.contains(&Capability::MediaEnhance))
                })
            {
                self.cached_state_listener_bindings.push(b.clone());
            }
        }
    }

    pub(super) fn refresh_window_slot_cache(&mut self) {
        self.refresh_theme_summary();
        self.refresh_state_listeners();
    }

    pub fn source_providers(&self) -> Vec<(String, SourceProviderSpec)> {
        if self.safe_mode {
            return Vec::new();
        }
        self.window.source_providers()
    }

    pub fn media_sources(&self) -> Vec<(&str, &str, &SourceDescriptor)> {
        if self.safe_mode {
            return Vec::new();
        }
        self.window.media_sources()
    }

    /// Returns static source entry summaries published by enabled `MediaSource` plugins
    /// (including `Dormant` plugins such as WebDAV showing `"家庭 NAS"` without booting Wasm).
    pub fn source_summaries(&self) -> Vec<(&str, &str, &[SourceEntrySummary])> {
        if self.safe_mode {
            return Vec::new();
        }
        self.window.source_summaries()
    }

    /// Requests on-demand activation of a `Dormant` enabled plugin for this window.
    pub fn activate_plugin(&self, plugin_id: &str) -> Result<(), ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        self.window.activate_plugin(plugin_id)
    }

    /// Releases this window's active UI dependency on `plugin_id` so it may transition to `Standby`.
    pub fn release_plugin_ui(&self, plugin_id: &str) -> Result<(), ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        self.window.release_plugin_ui(plugin_id)
    }

    /// Requests a single explicit manual retry for a `FaultSuspended` or auto-paused plugin.
    pub fn retry_suspended_plugin(&self, plugin_id: &str) -> Result<(), ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        self.window.retry_suspended_plugin(plugin_id)
    }

    /// Lists enabled plugins declaring a declarative custom workbench.
    pub fn workbenches(&self) -> Vec<(&str, &str, &WorkbenchSpec)> {
        if self.safe_mode {
            return Vec::new();
        }
        self.window.workbenches()
    }

    /// Returns the validated immutable workbench bundle for `plugin_id`, if available.
    pub fn workbench_bundle(&self, plugin_id: &str) -> Option<Arc<ValidatedWorkbenchBundle>> {
        if self.safe_mode {
            return None;
        }
        self.window.workbench_bundle(plugin_id)
    }

    /// Lists validated component slots contributed by enabled plugins (optionally filtered by `slot_kind`).
    pub fn component_slots(
        &self,
        slot_kind: Option<&str>,
    ) -> Vec<(&str, &ComponentSlotSpec, Arc<ValidatedWorkbenchBundle>)> {
        if self.safe_mode {
            return Vec::new();
        }
        self.window.component_slots(slot_kind)
    }

    /// Lists enabled plugins authorized for scoped subtitle translation (`SubtitleTranslate`, zero raw net).
    pub fn subtitle_translators(&self) -> Vec<(&str, &str, &SubtitleTransferSpec)> {
        if self.safe_mode {
            return Vec::new();
        }
        self.window.subtitle_translators()
    }

    /// Content-addressed immutable package asset lookup strictly keyed by
    /// `(installation_id, content_digest, normalized_path)`.
    pub fn load_plugin_asset(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
        normalized_path: &str,
    ) -> Option<Arc<[u8]>> {
        if self.safe_mode {
            return None;
        }
        self.window
            .load_package_asset(installation_id, content_digest, normalized_path)
            .or_else(|| {
                self.host
                    .load_package_asset(installation_id, content_digest, normalized_path)
            })
    }

    /// Allocates and registers a live custom workbench instance identifier on this window.
    pub fn open_workbench_instance(&mut self) -> Result<Id, ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        let id = self.window.open_workbench_instance()?;
        self.alive_workbench_ids.insert(id);
        Ok(id)
    }

    /// Closes a custom workbench instance, revoking subtitle translation grants and dropping
    /// pending workbench-scoped intents.
    pub fn close_workbench_instance(&mut self, workbench_instance_id: Id) {
        self.alive_workbench_ids.remove(&workbench_instance_id);
        self.cancel_pending_intents_for_workbench(workbench_instance_id);
        self.window.close_workbench_instance(workbench_instance_id);
    }

    /// Updates the current subtitle track revision on `WindowSession`, revoking any grants
    /// or pending subtitle translation intents bound to older revisions of `track_id`.
    pub fn set_subtitle_track_revision(&mut self, track_id: i64, revision: u64) {
        self.subtitle_track_revisions.insert(track_id, revision);
        self.drop_stale_subtitle_translation_intents(track_id, revision);
        if !self.safe_mode {
            self.window.set_subtitle_track_revision(track_id, revision);
        }
    }

    /// Explicitly revokes an active subtitle translation grant.
    pub fn revoke_subtitle_translation(&self, grant_id: Id) -> bool {
        if self.safe_mode {
            return false;
        }
        self.window.revoke_subtitle_translation(grant_id)
    }

    /// Starts a scoped, single-use subtitle translation request immediately on `WindowSession`.
    pub fn begin_subtitle_translation(
        &mut self,
        params: BeginSubtitleTranslationParams,
    ) -> Result<SubtitleTransferGrant, ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        self.window.begin_subtitle_translation(params)
    }

    /// Requests a declarative workbench region update (`DecorNode`s). If the plugin is `Dormant`
    /// or `Loading`, activates it on demand and enqueues a [`ScopedPendingIntent`] that revalidates
    /// digest/generation/capability before delivering at most once upon `Ready`.
    pub fn request_workbench_region(
        &mut self,
        plugin_id: &str,
        region_id: &str,
        canvas_size: [f32; 2],
        duration_secs: f64,
        chapters: &[ApiChapter],
        now: Instant,
    ) -> Result<(), ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        if !iris_api::is_valid_id(plugin_id)
            || !iris_api::is_valid_id(region_id)
            || !canvas_size[0].is_finite()
            || !canvas_size[1].is_finite()
            || canvas_size[0] <= 0.0
            || canvas_size[1] <= 0.0
            || !duration_secs.is_finite()
            || duration_secs < 0.0
        {
            return Err(ErrorCode::InvalidArgument);
        }
        let Some(info) = self.window.list().iter().find(|p| p.id == plugin_id) else {
            return Err(ErrorCode::StaleHandle);
        };
        if !info.enabled {
            return Err(ErrorCode::StaleHandle);
        }
        if !chapters.is_empty() && !info.has_capability(Capability::ReadChapters) {
            return Err(ErrorCode::Denied);
        }
        let has_region = info
            .workbench
            .as_ref()
            .is_some_and(|bundle| bundle.has_region(region_id));
        if !has_region {
            return Err(ErrorCode::InvalidArgument);
        }
        // Pure declarative workbenches without Wasm code do not handle region requests.
        let has_wasm = info
            .manifest
            .as_deref()
            .is_some_and(|manifest| manifest.entry.is_some());
        if !has_wasm {
            return Ok(());
        }
        if self.window.is_ready(plugin_id) {
            return self.window.request_workbench_region(
                plugin_id,
                region_id,
                canvas_size,
                duration_secs,
                chapters,
            );
        }
        match info.status {
            iris_plugin_host::PluginStatus::Dormant
            | iris_plugin_host::PluginStatus::Loading
            | iris_plugin_host::PluginStatus::Ready => {
                self.enqueue_pending_intent_for_plugin(
                    plugin_id,
                    PendingIntentKind::WorkbenchRegion {
                        region_id: region_id.to_owned(),
                        canvas_size,
                        duration_secs,
                        chapters: chapters.to_vec(),
                    },
                    now,
                )?;
                Ok(())
            }
            iris_plugin_host::PluginStatus::FaultSuspended => Err(ErrorCode::Denied),
            iris_plugin_host::PluginStatus::Failed(code) => Err(code),
            _ => Err(ErrorCode::StaleHandle),
        }
    }

    /// Returns the currently active decorative nodes for `(plugin_id, region_id)`.
    pub fn workbench_region_nodes(&self, plugin_id: &str, region_id: &str) -> &[DecorNode] {
        if self.safe_mode {
            return &[];
        }
        self.window.workbench_region_nodes(plugin_id, region_id)
    }

    /// Advances the seek generation on `WindowSession` without advancing media generation
    /// (preserving active full-track subtitle translation grants across ordinary seeks).
    pub fn notify_seek_advanced(&mut self) {
        if !self.safe_mode {
            let _ = self.window.advance_seek();
        }
    }

    pub fn commands(&self) -> Vec<(&str, &str, &CommandSpec)> {
        if self.safe_mode {
            return Vec::new();
        }
        self.window.commands()
    }

    /// Returns all sanitized, capability-enforced workspace presets contributed by enabled plugins.
    pub fn plugin_presets(&self) -> Vec<iris_core::preset::WorkspacePreset> {
        if self.safe_mode {
            return Vec::new();
        }
        presets::plugin_presets_as_workspace(&self.window)
    }

    pub(crate) fn find_plugin_preset(
        &self,
        full_id: &str,
    ) -> Option<iris_core::preset::WorkspacePreset> {
        if self.safe_mode {
            return None;
        }
        presets::find_plugin_preset(&self.window, full_id)
    }

    pub(crate) fn find_plugin_preset_name(&self, full_id: &str) -> Option<String> {
        if self.safe_mode {
            return None;
        }
        presets::find_plugin_preset_name(&self.window, full_id)
    }

    pub(crate) fn preset_claims_sidebar(&self, plugin_id: &str) -> bool {
        if self.safe_mode {
            return false;
        }
        presets::preset_claims_sidebar(&self.window, plugin_id)
    }

    pub(crate) fn plugin_preset_ids(&self) -> Vec<String> {
        if self.safe_mode {
            return Vec::new();
        }
        presets::plugin_preset_ids(&self.window)
    }

    /// Raw manifest/runtime preset specification contributed by `plugin_id` (if enabled).
    pub fn preset_for_plugin(&self, plugin_id: &str) -> Option<iris_api::PresetSpec> {
        if self.safe_mode {
            return None;
        }
        self.window.preset_for(plugin_id).cloned()
    }

    pub fn url_resolvers(&self, url: Option<&str>) -> Vec<(String, String)> {
        self.window.url_resolvers(url)
    }

    pub fn sidebar_panels(&self) -> Vec<(&str, &SidebarPanel)> {
        self.window.sidebar_panels()
    }

    pub fn status_badges(&self) -> Vec<(&str, &StatusBadge)> {
        self.window.status_badges()
    }

    pub fn toolbar_buttons(&self) -> Vec<(&str, &ToolbarButton)> {
        self.window.toolbar_buttons()
    }

    /// Whether `plugin_id`'s control-bar contributions (toolbar buttons, status badges)
    /// belong on screen now. A media-source or URL-resolver plugin's controls act on its
    /// own streams, so they show only while that plugin's stream is playing; other
    /// plugins' controls always show.
    pub fn playback_controls_visible(&self, plugin_id: &str) -> bool {
        let provides_media = self.window.list().iter().any(|p| {
            p.id == plugin_id
                && (p.has_capability(Capability::MediaSource)
                    || p.has_capability(Capability::UrlResolver))
        });
        !provides_media || self.window.has_active_stream_for(Some(plugin_id))
    }

    pub fn overlay_nodes(&self) -> impl Iterator<Item = (&str, &OverlayNode)> {
        self.window.overlay_nodes()
    }

    pub fn active_modal(&self) -> Option<(&str, &PluginModal)> {
        self.window.active_modal()
    }

    pub fn active_theme(&self) -> Option<UiThemeSpec> {
        if self.safe_mode {
            return None;
        }
        self.window.active_theme()
    }

    pub fn select_theme(&mut self, theme_id: &str) -> Result<Option<UiThemeSpec>, ErrorCode> {
        let desired = theme_id.strip_prefix("plugin:").map(str::to_owned);
        if self.safe_mode {
            if desired.is_some() {
                return Err(ErrorCode::Denied);
            }
            self.selected_theme_plugin = None;
            self.cached_theme_summary = None;
            return Ok(None);
        }
        self.window.select_theme(desired.clone())?;
        self.selected_theme_plugin = desired;
        let active = self.window.active_theme();
        self.refresh_theme_summary_with(active.as_ref());
        Ok(active)
    }

    pub fn selectable_plugin_themes(&self) -> Vec<PluginThemeOption> {
        if self.safe_mode {
            return Vec::new();
        }
        plugin_theme_options(self.window.list())
    }

    pub fn plugin_theme_status(&self, plugin_id: &str, active_theme_id: &str) -> PluginThemeStatus {
        self.window
            .list()
            .iter()
            .find(|p| p.id == plugin_id)
            .map_or(PluginThemeStatus::None, |info| {
                plugin_theme_status_for(info, active_theme_id)
            })
    }

    pub(crate) fn active_theme_display_name(&self, active_theme_id: &str) -> Option<String> {
        let active_spec = self.window.active_theme()?;
        let pid = active_theme_id.strip_prefix("plugin:")?;
        Some(directory::plugin_theme_display_name(
            self.window.list(),
            pid,
            Some(&active_spec),
        ))
    }

    pub fn modal(&self) -> &PluginModalState {
        &self.modal
    }

    pub fn modal_mut(&mut self) -> &mut PluginModalState {
        &mut self.modal
    }

    pub fn has_host_consent(&self) -> bool {
        self.consent.has_active()
    }

    pub fn review_summary(&self) -> Option<&Arc<ReviewSummary>> {
        self.consent.review.as_ref()
    }

    pub fn origin_summary(&self) -> Option<&Arc<OriginSummary>> {
        self.consent.origin.as_ref()
    }

    pub fn active_consent_id(&self) -> Option<Id> {
        self.consent.active_id()
    }

    pub fn is_consent_busy(&self, id: Id) -> bool {
        self.consent.is_busy(id)
    }

    pub fn insecure_auth(&self) -> bool {
        self.consent.insecure_auth
    }

    pub fn toggle_insecure_auth(&mut self, origin_id: Id) -> bool {
        self.consent.toggle_insecure_auth(origin_id)
    }

    pub fn keep_identity(&self) -> bool {
        self.consent.keep_identity
    }

    pub fn toggle_keep_identity(&mut self, review_id: Id) -> bool {
        self.consent.toggle_keep_identity(review_id)
    }

    /// Returns `(plugin_id, action_id, clamped_interval_ms)` for the active modal's timer when unblocked.
    pub fn active_modal_timer(&self) -> Option<(String, String, u32)> {
        resolve_modal_timer(self.has_host_consent(), self.window.active_modal())
    }

    /// Returns `(plugin_id, action_id, clamped_interval_ms)` for all active sidebar panels when unblocked.
    pub fn sidebar_panel_timers(&self) -> Vec<(String, String, u32)> {
        let panels = self.window.sidebar_panels();
        resolve_sidebar_timers(self.has_host_consent(), self.window.active_modal(), &panels)
    }

    pub fn source_entries<'a>(
        &'a self,
        source_id: &'a str,
    ) -> impl Iterator<Item = &'a SourceEntry> {
        self.browse.entries(source_id)
    }

    pub(crate) fn browse_pages_rev(&self) -> u64 {
        self.browse.pages_rev
    }

    /// Looks up a cached `SourceEntry` strictly scoped to `plugin_id`'s active browse view
    /// so cross-plugin entries sharing `source_id`/`entry_id` never bleed metadata or actions.
    pub fn source_entry_for_plugin(
        &self,
        plugin_id: &str,
        source_id: &str,
        entry_id: &str,
    ) -> Option<&SourceEntry> {
        if !self
            .browse
            .view
            .as_ref()
            .is_some_and(|(owner, _)| owner == plugin_id)
        {
            return None;
        }
        self.browse.find_entry(source_id, entry_id)
    }

    pub fn source_filters(&self) -> &[SourceFilter] {
        &self.browse.source_filters
    }

    pub fn set_source_filter_value(&mut self, filter_id: &str, value: Option<String>) {
        if let Some(f) = self
            .browse
            .source_filters
            .iter_mut()
            .find(|f| f.id == filter_id)
        {
            f.selected = value.clone();
        }
        if let Some(val) = value {
            self.browse.filter_values.insert(filter_id.to_owned(), val);
        } else {
            self.browse.filter_values.remove(filter_id);
        }
    }

    pub fn active_browse_view(&self) -> Option<&(String, Id)> {
        self.browse.view.as_ref()
    }

    pub fn page_binding(&self) -> Option<&Arc<iris_plugin_host::Binding>> {
        self.browse.page_binding.as_ref()
    }

    pub fn pages(&self) -> &[Arc<iris_plugin_host::AcceptedPage>] {
        &self.browse.pages
    }

    pub fn has_pending_resolve(&self) -> bool {
        self.browse.pending_resolve.is_some() || self.has_pending_resolve_intent()
    }

    pub fn has_pending_browse(&self) -> bool {
        self.browse.pending_browse.is_some() || self.has_pending_browse_intent()
    }

    pub fn has_pending_pagination(&self) -> bool {
        self.browse
            .pending_browse
            .as_ref()
            .is_some_and(|r| r.append)
    }

    pub fn active_stream_meta(&self) -> Option<&ActiveStreamMeta> {
        self.stream.active_stream_meta.as_ref()
    }

    pub fn clear_active_stream_meta(&mut self) {
        self.stream.active_stream_meta = None;
    }

    pub fn scoped_released(&self) -> bool {
        self.stream.scoped_released
    }

    pub fn playlist(&self) -> &[PlaylistEntry] {
        &self.stream.playlist
    }

    pub fn overlay_frame(&self) -> Option<&Arc<OverlayFrame>> {
        self.overlay_frame.as_ref()
    }

    pub fn timeline_ranges(&self) -> Option<(&[HeatRange], &[SkipRange])> {
        timeline_ranges_view(&self.window).or_else(|| {
            let (binding, heat, skip) = self.stream.resolved_timeline.as_ref()?;
            binding
                .is_live()
                .then_some((heat.as_slice(), skip.as_slice()))
        })
    }

    pub fn set_window_fullscreen(&mut self, fullscreen: bool) {
        self.workspace_meta.fullscreen = fullscreen;
    }

    pub(crate) fn workspace_meta_mut(&mut self) -> &mut WorkspaceSnapshotMeta {
        &mut self.workspace_meta
    }

    pub(crate) fn is_tick_due(&self, now: Instant) -> bool {
        self.has_state_listeners()
            && now.saturating_duration_since(self.last_tick) >= TICK_MIN_INTERVAL
    }

    pub(crate) fn is_workspace_event_dirty(&self) -> bool {
        self.last_workspace_event.as_ref().is_none_or(|prev| {
            prev.fullscreen != self.workspace_meta.fullscreen
                || prev.always_on_top != self.workspace_meta.always_on_top
                || prev.sidebar_open != self.workspace_meta.sidebar_open
                || prev.sidebar_mode != self.workspace_meta.sidebar_mode
                || prev.locale != self.workspace_meta.locale
                || prev.theme_mode != self.workspace_meta.theme_mode
                || prev.active_theme_id != self.workspace_meta.active_theme_id
        })
    }

    pub(crate) fn is_queue_event_dirty(&self) -> bool {
        self.last_queue_event.as_ref().is_none_or(|prev| {
            prev.len != self.workspace_meta.queue_len
                || prev.current_index != self.workspace_meta.queue_index
                || prev.order != self.workspace_meta.queue_order
        })
    }

    pub(super) fn clear_last_state_snapshot(&mut self) {
        self.last_state_snapshot = None;
        self.last_state_media_uri = None;
    }

    pub fn playback_snapshot<P: SessionPort>(&self, player: &P, store: &Store) -> PlaybackSnapshot {
        let fav = player
            .current_media_uri()
            .is_some_and(|u| store.is_favorite(&u));
        let mut snap = self
            .window
            .playback_snapshot(&player.playback_snapshot_input(), fav);
        let st = player.state();
        snap.chapters = st
            .chapters
            .iter()
            .map(|c| ApiChapter {
                start_ms: WireU64((c.time.max(0.) * 1000.) as u64),
                title: c.title.clone(),
            })
            .collect();
        snap.loop_file = st.loop_file;
        snap.on_eof = Some(self.workspace_meta.on_eof.wire_name().to_owned());
        snap.aspect = Some(aspect_wire_name(st.aspect).to_owned());
        snap.rotation = st.rotation as i32;
        snap.hflip = st.hflip;
        snap.vflip = st.vflip;
        snap.audio_delay = st.audio_delay;
        snap.sub_pos = st.sub_pos;
        snap.secondary_subs_visible = st.secondary_subs_visible;
        snap.secondary_sub_track = st.secondary_sub.parse::<i64>().ok();
        snap.ended = st.ended;
        snap.cache_duration = st.cache_duration;
        snap.max_volume = st.max_volume;
        snap.video_fps = self.workspace_meta.video_fps;
        snap.video_codec = self.workspace_meta.video_codec.clone();
        snap.audio_codec = self.workspace_meta.audio_codec.clone();
        snap.fullscreen = self.workspace_meta.fullscreen;
        snap.always_on_top = self.workspace_meta.always_on_top;
        snap.sidebar_open = self.workspace_meta.sidebar_open;
        snap.sidebar_mode = Some(sidebar_wire_name(self.workspace_meta.sidebar_mode).to_owned());
        snap.locale =
            (!self.workspace_meta.locale.is_empty()).then(|| self.workspace_meta.locale.clone());
        snap.theme_mode = (!self.workspace_meta.theme_mode.is_empty())
            .then(|| self.workspace_meta.theme_mode.clone());
        snap.queue_len = self.workspace_meta.queue_len;
        snap.queue_index = self.workspace_meta.queue_index;
        snap.queue_order = Some(queue_order_wire_name(self.workspace_meta.queue_order).to_owned());
        snap
    }

    pub fn bind_current_file<P: SessionPort>(&self, player: &P) {
        let path = player.current().map(std::path::Path::to_owned);
        self.window.set_current_local_file(path);
    }

    pub fn precheck_capability(
        &self,
        plugin_id: &str,
        capability: Capability,
    ) -> Result<(), ErrorCode> {
        self.window.precheck_capability(plugin_id, capability)
    }

    pub fn source_badge(&self, plugin_id: &str, source_id: &str) -> String {
        let sources = self.window.media_sources();
        let found = sources
            .iter()
            .copied()
            .find(|(pid, _, desc)| *pid == plugin_id && desc.id == source_id)
            .or_else(|| {
                sources
                    .iter()
                    .copied()
                    .find(|(pid, _, _)| *pid == plugin_id)
            });
        if let Some((_, pname, desc)) = found {
            if let Some(badge) = desc
                .badge
                .as_deref()
                .map(str::trim)
                .filter(|b| !b.is_empty())
            {
                return badge.to_owned();
            }
            if !pname.trim().is_empty() {
                return pname.to_owned();
            }
        }
        if let Some(entry) = self.find_source_summary(plugin_id, source_id)
            && !entry.display_name.trim().is_empty()
        {
            return entry.display_name.clone();
        }
        self.locale.pick("插件源", "Plugin Source").into()
    }

    pub fn source_icon_name(&self, plugin_id: &str, source_id: &str) -> Option<String> {
        let sources = self.window.media_sources();
        sources
            .iter()
            .find(|(pid, _, desc)| *pid == plugin_id && desc.id == source_id)
            .or_else(|| sources.iter().find(|(pid, _, _)| *pid == plugin_id))
            .and_then(|(_, _, desc)| desc.icon.clone())
            .or_else(|| {
                self.find_source_summary(plugin_id, source_id)
                    .and_then(|entry| entry.icon.clone())
            })
    }

    pub(super) fn find_source_summary(
        &self,
        plugin_id: &str,
        source_id: &str,
    ) -> Option<&SourceEntrySummary> {
        self.source_summaries()
            .into_iter()
            .filter(|(pid, _, _)| *pid == plugin_id)
            .flat_map(|(_, _, entries)| entries.iter())
            .find(|entry| entry.entry_id == source_id)
    }

    /// Synchronizes plugin stream ownership after a non-plugin or plugin media open finishes.
    pub fn sync_media_open_state<P: SessionPort>(&mut self, player: &P) {
        self.stream.scoped_released = false;
        if !player.has_scoped_stream() {
            self.window.clear_active_stream();
            self.stream.stream_plugin = None;
            self.stream.active_stream_meta = None;
            self.stream.clear_playlist();
            self.stream.clear_resolved_timeline();
        }
    }

    pub fn close_browse(&mut self, active_source: &mut ActiveSource) -> PluginBatchOutcome {
        self.cancel_pending_browse_intents(None, None);
        self.browse.close_view(&self.window, active_source)
    }

    /// Cancels any in-flight plugin `resolve` request without disturbing directory browsing.
    pub fn cancel_resolve_load(&mut self) -> bool {
        let cancelled_intent = self.cancel_pending_resolve_intents(None, None);
        let Some(pending) = self.browse.cancel_resolve() else {
            return cancelled_intent;
        };
        let _ = self
            .window
            .cancel_request(&pending.plugin_id, pending.req_id);
        true
    }

    pub fn cancel_requests_for(
        &mut self,
        active_source: &mut ActiveSource,
        pid: Option<&str>,
        sid: Option<&str>,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        let had_pending_browse_intent = self.cancel_pending_browse_intents(pid, sid);
        if had_pending_browse_intent
            || self.browse.has_browse_for(pid, sid)
            || matches!(
                active_source,
                ActiveSource::Plugin(view)
                    if pid.is_none_or(|id| id == view.plugin_id)
                        && sid.is_none_or(|id| id == view.source_id)
            )
        {
            out.merge(self.close_browse(active_source));
        }
        let had_resolve_intent = self.cancel_pending_resolve_intents(pid, sid);
        if had_resolve_intent
            || (self.browse.has_media_load_for(pid, sid) && self.cancel_resolve_load())
        {
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
        }
        out
    }

    pub fn source_health(&self, plugin_id: &str, source_id: &str) -> Option<SourceHealth> {
        self.browse.source_health(plugin_id, source_id)
    }

    pub fn reconcile_active_source(
        &mut self,
        active_source: &mut ActiveSource,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        // Prune cached last-seen listings / health for sources that no longer exist.
        let live_sources: Vec<(String, String, String, String, bool, Option<String>)> = self
            .window
            .media_sources()
            .into_iter()
            .map(|(pid, pname, src)| {
                (
                    pid.to_owned(),
                    pname.to_owned(),
                    src.id.clone(),
                    src.name.clone(),
                    src.supports_search,
                    src.auth_command_id.clone(),
                )
            })
            .collect();
        let live_summaries: Vec<(String, String)> = self
            .source_summaries()
            .into_iter()
            .flat_map(|(pid, _, entries)| {
                entries
                    .iter()
                    .map(move |entry| (pid.to_owned(), entry.entry_id.clone()))
            })
            .collect();
        self.browse.retain_live_sources(|pid, sid| {
            live_sources
                .iter()
                .any(|(live_pid, _, live_sid, _, _, _)| live_pid == pid && live_sid == sid)
                || live_summaries
                    .iter()
                    .any(|(sum_pid, sum_sid)| sum_pid == pid && sum_sid == sid)
        });
        let ActiveSource::Plugin(ps) = active_source else {
            return out;
        };
        if let Some((_, fresh_pname, _, fresh_name, fresh_search, fresh_auth)) = live_sources
            .iter()
            .find(|(pid, _, sid, _, _, _)| pid == &ps.plugin_id && sid == &ps.source_id)
        {
            let mut updated = false;
            if ps.plugin_name != *fresh_pname {
                ps.plugin_name = fresh_pname.clone();
                updated = true;
            }
            if ps.source_name != *fresh_name {
                if ps.folder_id.is_none() || ps.folder_id.as_deref() == Some("/") {
                    ps.title = fresh_name.clone();
                }
                ps.source_name = fresh_name.clone();
                updated = true;
            }
            if ps.supports_search != *fresh_search {
                ps.supports_search = *fresh_search;
                updated = true;
            }
            if ps.auth_command_id != *fresh_auth {
                ps.auth_command_id = fresh_auth.clone();
                updated = true;
            }
            if updated {
                out.domain.catalog_changed = true;
            }
        } else if self.has_pending_browse_intent_for(&ps.plugin_id, &ps.source_id)
            || live_summaries
                .iter()
                .any(|(pid, sid)| pid == &ps.plugin_id && sid == &ps.source_id)
        {
            // Keep the loading placeholder while a Dormant source plugin wakes up.
        } else {
            let (pid, sid) = (ps.plugin_id.clone(), ps.source_id.clone());
            self.browse.evict_last_seen(Some(&pid), Some(&sid));
            out.merge(self.cancel_requests_for(active_source, Some(&pid), Some(&sid)));
            *active_source = ActiveSource::Local;
            out.domain.catalog_changed = true;
        }
        out
    }

    /// Advances the media generation, releasing any active `ScopedStream` and resetting
    /// timed overlays while preserving context-scoped `Origin` consent prompts.
    pub fn advance_media<P: SessionPort>(&mut self, player: &mut P) -> (bool, PluginBatchOutcome) {
        self.annotations.media_changed();
        self.clear_last_state_snapshot();
        self.subtitle_track_revisions.clear();
        let mut out = PluginBatchOutcome::default();
        let had_scoped = player.has_scoped_stream();
        if had_scoped {
            player.release_scoped();
        }
        match self.window.advance_media() {
            Ok(()) => {
                self.drop_stale_pending_intents_on_media_change();
                if had_scoped {
                    self.stream.scoped_released = true;
                    out.domain.playback_changed = true;
                }
                self.stream.stream_plugin = None;
                if self.stream.active_stream_meta.take().is_some() {
                    out.domain.stream_meta_cleared = true;
                }
                self.stream.clear_playlist();
                self.stream.clear_resolved_timeline();
                out.merge(self.reset_timed_overlays());
                (true, out)
            }
            Err(error) => {
                if had_scoped {
                    self.stream.scoped_released = true;
                    out.domain.playback_changed = true;
                    if self.stream.active_stream_meta.take().is_some() {
                        out.domain.stream_meta_cleared = true;
                    }
                }
                log::warn!("advance_plugin_media failed: {error:?}");
                let prefix = self
                    .locale
                    .pick("媒体切换暂未完成", "Media switch incomplete");
                out.push_toast(
                    format!(
                        "{prefix} · {}",
                        crate::i18n::error_code_label(self.locale, error)
                    ),
                    true,
                );
                (false, out)
            }
        }
    }

    pub fn reset_timed_overlays(&mut self) -> PluginBatchOutcome {
        self.window.reset_timed_overlays();
        let had = self.overlay_frame.take().is_some();
        let mut out = PluginBatchOutcome::default();
        if had {
            out.domain.overlay_changed = true;
        }
        out.effects.push(PluginSideEffect::ClearAllGlyphs);
        out.effects.push(PluginSideEffect::ClearOverlayWake);
        out
    }

    pub fn sync_overlay_clock<P: SessionPort>(
        &mut self,
        player: &P,
        now: Instant,
    ) -> PluginBatchOutcome {
        let st = player.state();
        self.window.update_overlay_clock(
            st.time_pos,
            st.speed,
            st.paused || st.ended || !st.loaded,
            st.buffering,
            st.duration,
            now,
        );
        let mut out = PluginBatchOutcome::default();
        out.effects.push(PluginSideEffect::ClearOverlayWake);
        out
    }

    pub fn advance_seek<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        self.notify_seek_advanced();
        if self.overlay_frame.take().is_some() {
            out.domain.overlay_changed = true;
        }
        out.effects.push(PluginSideEffect::ClearAllGlyphs);
        out.effects.push(PluginSideEffect::ClearOverlayWake);
        if let Some(report) = self.window.advance_overlay_seek() {
            out.merge(self.apply_poll_report_ref(&mut ctx, report, now));
        }
        out
    }

    pub fn reconcile_enhancements<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.reconcile_enhancements_ref(&mut ctx, now)
    }

    fn reconcile_enhancements_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let (media_loaded, position_ms) = {
            let st = ctx.player.state();
            (st.loaded, (st.time_pos.max(0.) * 1000.) as u64)
        };
        let (revoked, reports) = self
            .window
            .reconcile_enhancements(media_loaded, position_ms, now);
        let mut out = PluginBatchOutcome::default();
        let revoked_any = !revoked.revoked_owners.is_empty();
        for owner in revoked.revoked_owners {
            ctx.player.revoke_plugin_tracks(&owner);
            out.effects.push(PluginSideEffect::ClearOwnerGlyphs(owner));
        }
        if revoked.clear_timeline {
            ctx.player.flush_deferred();
            out.domain.timeline_changed = true;
        }
        if revoked.clear_lut {
            let _ = ctx.player.set_monitor_lut(None);
            out.domain.lut_changed = true;
        }
        for report in reports {
            out.merge(self.apply_poll_report_ref(ctx, report, now));
        }
        if revoked_any {
            out.domain.playback_changed = true;
            out.domain.overlay_changed = true;
            out.merge(self.step_timed_overlay_frame_ref(ctx, now));
        }
        out
    }

    pub fn update_overlay_window<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let media_loaded = ctx.player.state().loaded;
        let mut out = PluginBatchOutcome::default();
        for report in self.window.update_overlay_window(media_loaded, now) {
            out.merge(self.apply_poll_report_ref(&mut ctx, report, now));
        }
        out
    }

    pub fn step_timed_overlay_frame<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.step_timed_overlay_frame_ref(&mut ctx, now)
    }

    fn step_timed_overlay_frame_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let media_loaded = ctx.player.state().loaded;
        let (reports, mut out) =
            step_overlay_frame_inner(&mut self.window, media_loaded, &mut self.overlay_frame, now);
        for report in reports {
            out.merge(self.apply_poll_report_ref(ctx, report, now));
        }
        out
    }

    pub fn reconcile_lifetimes<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = self.reconcile_lifetimes_ref(&mut ctx, now);
        out.merge(self.drain_pending_intents_ref(&mut ctx, now));
        out
    }

    fn reconcile_lifetimes_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = self.reconcile_enhancements_ref(ctx, now);
        if self.stream.reconcile_live(&self.window) {
            out.domain.stream_meta_cleared = true;
        }
        if self
            .browse
            .page_binding
            .as_ref()
            .is_some_and(|b| !b.is_live())
        {
            out.merge(self.close_browse(ctx.active_source));
            *ctx.active_source = ActiveSource::Local;
            out.domain.catalog_changed = true;
        }
        let has_modal = self.window.active_modal().is_some();
        let current_gen = self.window.generation();
        out.merge(self.consent.reconcile(
            &self.window,
            current_gen,
            has_modal,
            &mut self.modal,
            now,
        ));
        if self.owns_github_updater {
            out.merge(self.flush_idle_github_updates_ref(ctx.player, None));
        }
        out
    }
}

fn aspect_wire_name(aspect: AspectMode) -> &'static str {
    match aspect {
        AspectMode::Original => "original",
        AspectMode::Ratio16x9 => "ratio16x9",
        AspectMode::Ratio4x3 => "ratio4x3",
        AspectMode::Ratio21x9 => "ratio21x9",
        AspectMode::FillCrop => "fill_crop",
    }
}

fn sidebar_wire_name(mode: SidebarMode) -> &'static str {
    match mode {
        SidebarMode::Browse => "browse",
        SidebarMode::Playlist => "playlist",
    }
}

fn queue_order_wire_name(order: QueueOrder) -> &'static str {
    match order {
        QueueOrder::Sequential => "sequential",
        QueueOrder::RepeatAll => "repeat_all",
        QueueOrder::Shuffle => "shuffle",
    }
}

#[cfg(test)]
mod tests;
