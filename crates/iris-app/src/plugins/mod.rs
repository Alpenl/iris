//! Headless [`PluginController`] vertical slice: single owner of `PluginHost`,
//! `WindowSession`, modal submit state, source browse/resolve correlation, stream
//! playlist & variant metadata, host consent sheets, and enhancement/overlay state.

mod catalog_visits;
mod commands;
mod consent;
mod custom_workbench;
mod delivery;
mod directory;
mod dispatch;
mod enhance;
mod github;
mod lifecycle;
mod modal;
mod ports;
mod presets;
mod queries;
mod queue;
mod reconcile;
mod sources;
mod thumbnails;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedReceiver;
use iris_api::UiThemeSpec;
use iris_api::v2::{Capability, ErrorCode, Generation, Id, source::PlaybackSnapshot};
use iris_core::catalog::{QueueOrder, SidebarMode};
use iris_core::locale::UiLocale;
use iris_core::settings::OnEof;
use iris_plugin_host::{
    OverlayFrame, PluginHost, PluginInfo, PluginLifecycleSnapshot, PluginUpdaterHandle,
    SafeModeInventory, WindowSession,
};

pub use crate::i18n::error_code_label;
pub use catalog_visits::{
    CatalogEntryKey, CatalogEntryTarget, CatalogGridWindow, CatalogPaginationError, CatalogVisit,
    CatalogVisitEntry, CatalogVisitManager, MAX_STALE_REQUERY_PAGES, NewCatalogVisit,
    PageApplyOutcome, StaleCursorRecoveryAction, VisitPaginationState, WorkbenchNavigation,
    WorkbenchNavigationOutcome, WorkbenchPageMount, WorkbenchPageTarget,
};
pub use commands::{PluginPlaylistStep, ResolveEntryParams, SourceBrowseParams};
pub use consent::REVIEW_EXPIRY;
pub use custom_workbench::{
    ActiveCustomWorkbench, AuxiliaryAction, ButtonMeaning, ButtonReleaseOutcome,
    DIAL_CONFIRM_TIMEOUT, DIAL_CONFIRM_TOLERANCE_SECS, DialAdjustment, DialCancelReason,
    DialPendingConfirm, DialReleaseOutcome, DialStepOutcome, MAX_AUXILIARY_WINDOWS_PER_WORKBENCH,
    RangeDragState, RangeGeometry, RangeScale, WorkbenchButtonState, WorkbenchConsentPrompt,
    WorkbenchEnterOutcome, WorkbenchExitOutcome, WorkbenchExitReason, WorkbenchPageEntry,
    WorkbenchPageState, WorkbenchPages, WorkbenchRangeState, build_workbench_consent_prompt,
    format_workbench_numeric_binding, resolve_workbench_text,
};
pub use directory::{
    AuditCapabilityGroup, CapabilityAuditEntry, CapabilityAuditGroup, DependencyStatus,
    PluginDirectoryState, PluginThemeOption, PluginThemeStatus, capability_audit_groups,
    dependency_status, filtered_registry_entries, plugin_theme_options, plugin_theme_status_for,
};
pub(crate) use dispatch::queue_item_from_entry;
pub use enhance::{PendingHostAnnotation, can_seek_skip_range};
pub use github::{PLUGIN_AUTO_CHECK_INTERVAL, PluginGithubCardState, PluginGithubMirror};
pub use iris_api::SourceErrorKind;
pub use iris_plugin_host::{
    ActivePluginTheme, DEFAULT_PLUGIN_REGISTRY_URL, DiagnosticSource,
    MAX_DIAGNOSTIC_LOGS_PER_PLUGIN, MAX_DIAGNOSTIC_PLUGINS, PluginDiagnosticsSnapshot,
    PluginLogEntry, PluginRegistry, QuotaItem, RegistryEntry, RegistryKind, RuntimeReason,
    RuntimeState, SafeModePluginRecord, SourceError,
};
pub use lifecycle::{
    MAX_PENDING_INTENTS, PENDING_INTENT_TTL, PendingIntentKind, ScopedPendingIntent,
    SourceEntryActionParams,
};
pub use modal::{PluginModalState, ViewTimerSlot, run_view_timer};
pub(crate) use ports::PluginPlaybackMutation;
pub use ports::{
    OpenUrlOutcome, PlayerProgress, PluginBatchOutcome, PluginContext, PluginDomainChanges,
    PluginSideEffect, SessionPort,
};
pub use queries::PluginMediaSource;
pub use queue::QueuedSourceEntry;
pub use sources::{
    ActiveSource, ActiveStreamMeta, PendingBrowseRequest, PendingResolveRequest, PluginSourceView,
    ResolveIntent, SOURCE_TIMEOUT, SourceHealth, find_plugin_playlist_index, remote_search_query,
    resolve_playlist_current, should_record_progress, should_suppress_playback_error_toast,
};
pub(crate) use sources::{ConfirmedStreamItem, PlaybackOrigin, SelectedSource};
pub use thumbnails::{
    CoverRequest, MAX_REMOTE_THUMB_CONCURRENT, QUOTA_RETRY_COOLDOWN, StartedThumbnailFetch,
    ThumbKey, ThumbnailCache, ThumbnailFetchKey,
};

use consent::HostConsentState;
use enhance::AnnotationJobState;
use github::GithubPluginOrchestrator;
use sources::{BrowseState, StreamPlaybackState};

const TICK_MIN_INTERVAL: Duration = Duration::from_millis(200);

/// Changes are compared to the original immutable chapter table. The wire
/// list is materialized only for delivery to chapter readers.
#[derive(Clone, Debug, PartialEq)]
struct BroadcastState {
    fields: PlaybackSnapshot,
    chapters: Arc<[iris_core::player::Chapter]>,
}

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
    pub queue_revision: u64,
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

impl WorkspaceSnapshotMeta {
    fn queue_digest(&self) -> QueueEventDigest {
        QueueEventDigest {
            revision: self.queue_revision,
            len: self.queue_len,
            current_index: self.queue_index,
            order: self.queue_order,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QueueEventDigest {
    pub revision: u64,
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
    pub direction: Option<iris_api::LayoutDirection>,
}

struct OpenWindowConfig<'a> {
    host: Arc<PluginHost>,
    owns_host: bool,
    github_updater: Option<Arc<PluginUpdaterHandle>>,
    owns_github_updater: bool,
    safe_mode: bool,
    disabled_plugins: &'a [String],
    theme_id: &'a str,
    now: Instant,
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
    pub(crate) catalog_visits: CatalogVisitManager,
    pending_group: Option<catalog_visits::PendingPlaybackGroup>,
    browse: BrowseState,
    stream: StreamPlaybackState,
    deliveries: delivery::Deliveries,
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
    last_state_snapshot: Option<BroadcastState>,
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
        Self::open_window_inner(OpenWindowConfig {
            host: Arc::new(host),
            owns_host: true,
            github_updater: (!safe_mode).then(|| Arc::new(PluginUpdaterHandle::disabled())),
            owns_github_updater: !safe_mode,
            safe_mode,
            disabled_plugins,
            theme_id,
            now,
        })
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
        Self::open_window_inner(OpenWindowConfig {
            host,
            owns_host: false,
            github_updater: (!safe_mode).then_some(github_updater),
            owns_github_updater: false,
            safe_mode,
            disabled_plugins,
            theme_id,
            now,
        })
    }

    /// Opens a Safe Mode window session against a Safe Mode [`PluginHost`]:
    /// skips plugin themes, plugin presets, plugin workbenches, and sets the GitHub
    /// plugin auto-updater handle to `None` (zero background polling or Wasm execution).
    pub fn open_safe_mode_window(
        host: Arc<PluginHost>,
        now: Instant,
    ) -> (Self, UnboundedReceiver<()>) {
        Self::open_window_inner(OpenWindowConfig {
            host,
            owns_host: false,
            github_updater: None,
            owns_github_updater: false,
            safe_mode: true,
            disabled_plugins: &[],
            theme_id: "graphite",
            now,
        })
    }

    fn open_window_inner(cfg: OpenWindowConfig<'_>) -> (Self, UnboundedReceiver<()>) {
        let effective_theme_id = if cfg.safe_mode {
            "graphite"
        } else {
            cfg.theme_id
        };
        let (window, wake_rx) = if cfg.safe_mode {
            PluginHost::disconnected_window()
        } else {
            cfg.host
                .open_window(cfg.disabled_plugins, effective_theme_id)
        };
        let mut modal = PluginModalState::default();
        if !cfg.safe_mode
            && let Some((_, _, session)) = window.active_modal_session()
        {
            modal.on_presentation(Some(session));
        }
        let mut github = GithubPluginOrchestrator::default();
        github.handle = if cfg.safe_mode {
            None
        } else {
            cfg.github_updater
        };
        let mut ctrl = Self {
            host: cfg.host,
            owns_host: cfg.owns_host,
            owns_github_updater: cfg.owns_github_updater && !cfg.safe_mode,
            safe_mode: cfg.safe_mode,
            window,
            last_tick: cfg.now,
            pending_intents: Vec::new(),
            deferred_preset_activation: None,
            subtitle_track_revisions: BTreeMap::new(),
            alive_workbench_ids: BTreeSet::new(),
            deliveries: Default::default(),
            catalog_visits: CatalogVisitManager::new(),
            pending_group: None,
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
            selected_theme_plugin: (!cfg.safe_mode)
                .then(|| {
                    effective_theme_id
                        .strip_prefix("plugin:")
                        .map(str::to_owned)
                })
                .flatten(),
            cached_theme_summary: None,
            cached_state_listener_bindings: Vec::new(),
            last_state_snapshot: None,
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
    pub fn safe_mode_uninstall(
        &self,
        plugin_id: &str,
        installation_id: &str,
        delete_data: bool,
    ) -> Result<(), ErrorCode> {
        self.host
            .safe_mode_uninstall(plugin_id, installation_id, delete_data)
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
        for download in self.github.downloads() {
            download.cancel();
        }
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

    pub(crate) fn component_window(
        &mut self,
    ) -> Result<&mut WindowSession, iris_api::v2::ErrorCode> {
        if self.safe_mode {
            return Err(iris_api::v2::ErrorCode::Denied);
        }
        Ok(&mut self.window)
    }

    pub fn unmount_component(&mut self, generation: u64) {
        self.close_mounted_visits(generation);
        if let Ok(window) = self.component_window() {
            window.unmount_component(generation);
        }
    }

    pub fn set_component_native(&mut self, plugin: &str, active: bool) -> Result<(), ErrorCode> {
        self.component_window()?
            .set_component_native(plugin, active)
    }

    pub fn catalog_visits(&self) -> &CatalogVisitManager {
        &self.catalog_visits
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

    pub(super) fn refresh_theme_summary_with(&mut self, active: Option<&UiThemeSpec>) {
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
                    direction: t.direction,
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
}

#[cfg(test)]
mod tests;
