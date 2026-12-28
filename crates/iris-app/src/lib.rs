//! Headless application orchestration layer (`iris-app`).
//!
//! Coordinates `iris-core` domain engines and the `iris-plugin-host` facade without
//! depending on `gpui`, native windowing crates, or `iris-mpv` directly.

pub mod account;
pub mod catalog;
pub mod i18n;
pub mod model;
pub mod playback;
pub mod plugins;
mod service;
pub mod sidebar_pages;
pub(crate) mod state_util;
pub mod telemetry;
pub mod updater;
pub mod window_routing;
pub mod workbench;

pub use iris_core::locale::{AppLocale, UiLocale};
pub use iris_core::ownership::{
    AutomationOutcome, AutomationOwner, ControlledStateKey, SessionOwnership, StateChangeSource,
};
pub use iris_core::safe_mode::{
    LaunchMode, SafeModeReason, StartupDecision, StartupHealthStore, resolve_launch_mode,
};
pub use iris_core::text::{CaseInsensitiveNeedle, contains_lowercased_needle};

pub use catalog::{
    BookmarkAction, CatalogController, CatalogCounts, CatalogPage, CompletedFavoriteScan,
    DirParent, DirRow, DirectStreamTarget, FavoriteScanJob, LocalRefreshOutcome,
    LocalRefreshTicket, OpenBatchPlan, OpenMediaBatchAction, PhotoColorFilter, PhotoFilter,
    PhotoRatingFilter, PlaylistExportOutcome, PlaylistImportOutcome, QueueOrder, StepAction,
    StepOptions, StoreFlushIntent, StoreFlushReceipt, TrashedPhotoOutcome, can_step_queue,
    default_playlist_export_dir, export_queue_to_m3u8_file, fav_uri_to_catalog_item,
    load_playlist_from_path, parse_direct_stream_input, plan_open_paths,
    playlist_entries_to_queue_items, resolve_queue_paths,
};
pub use iris_updater::{UpdaterEvent, UpdaterState};
pub use model::{
    AppModel, EffectiveShellConfig, GuardedPresetSwitchOutcome, HostAnnotationCompletion,
    MediaOpenCommit, PhotoHistoryAction, PortableImportOutcome, PresetDeleteOutcome,
    PresetPeerStops, PresetStream, PresetSwitchOutcome, PresetSwitchPrompt, PresetSwitchRequest,
    ResetAppearanceOutcome, ThemeSelectError,
};
#[cfg(any(debug_assertions, feature = "devtools"))]
pub use model::{
    DebugBoundsJson, DebugColorsJson, DebugPluginsJson, DebugRect, DebugShellJson, DebugSizesJson,
    DebugStateSnapshot, DebugToolbarButtonJson, DebugUiJson, DebugUiSnapshot, DebugWindowSize,
    debug_json_rect, debug_json_string, parse_debug_filter,
};
pub use playback::{
    CompletedScreenshot, EofOutcome, EqChannel, HOLD_RIGHT_SPEED_BOOST_DELAY, LocalOpenIntent,
    MediaKeyInput, MediaKeyOutcome, NowPlayingSnapshot, PendingSubtitle, PendingSubtitles,
    PlaybackActionOutcome, PlaybackClaimState, PlaybackController, PlaybackDomainChanges,
    PlaybackEventReport, PlaybackOrchestrator, PlaybackView, PlayerProgress, QueueReplay,
    ReadableSubtitleTrack, SessionPort, SlideshowContext, SlideshowInterval, SlideshowState,
    SlideshowTick, SpeedBoostCancelReason, SpeedBoostInputOutcome, SpeedBoostTrigger,
    SubtitleFlushOutcome, VideoAttachSlot, WindowShutdownCoordinator, aspect_label,
    audio_channels_label, audio_eq_preset_label, audio_passthrough_label, compute_now_playing,
    controlled_state_key_for_command, deinterlace_label, is_actively_playing,
    player_action_error_label, should_prevent_display_sleep, should_recover_after_gpu_reset,
    track_detail, track_name, video_eq_profile_label,
};
pub use plugins::{
    ActiveCustomWorkbench, ActivePluginTheme, ActiveSource, ActiveStreamMeta, AuditCapabilityGroup,
    AuxiliaryAction, ButtonMeaning, ButtonReleaseOutcome, CapabilityAuditEntry,
    CapabilityAuditGroup, CatalogEntryKey, CatalogEntryTarget, CatalogGridWindow,
    CatalogPaginationError, CatalogVisit, CatalogVisitEntry, CatalogVisitManager, CoverRequest,
    DEFAULT_PLUGIN_REGISTRY_URL, DIAL_CONFIRM_TIMEOUT, DIAL_CONFIRM_TOLERANCE_SECS,
    DependencyStatus, DiagnosticSource, DialAdjustment, DialCancelReason, DialPendingConfirm,
    DialReleaseOutcome, DialStepOutcome, MAX_AUXILIARY_WINDOWS_PER_WORKBENCH,
    MAX_DIAGNOSTIC_LOGS_PER_PLUGIN, MAX_DIAGNOSTIC_PLUGINS, MAX_PENDING_INTENTS,
    MAX_STALE_REQUERY_PAGES, NewCatalogVisit, OpenUrlOutcome, PENDING_INTENT_TTL,
    PLUGIN_AUTO_CHECK_INTERVAL, PageApplyOutcome, PendingHostAnnotation, PendingIntentKind,
    PluginBatchOutcome, PluginContext, PluginController, PluginDiagnosticsSnapshot,
    PluginDirectoryState, PluginDomainChanges, PluginGithubCardState, PluginGithubMirror,
    PluginLogEntry, PluginMediaSource, PluginModalState, PluginRegistry, PluginSideEffect,
    PluginSourceView, PluginThemeOption, PluginThemeStatus, QuotaItem, RangeDragState,
    RangeGeometry, RangeScale, RegistryEntry, RegistryKind, ResolveEntryParams, RuntimeReason,
    RuntimeState, SafeModePluginRecord, ScopedPendingIntent, SourceBrowseParams,
    SourceEntryActionParams, SourceError, SourceErrorKind, SourceHealth, StaleCursorRecoveryAction,
    StartedThumbnailFetch, ThumbKey, ThumbnailCache, ThumbnailFetchKey, ViewTimerSlot,
    VisitPaginationState, WorkbenchButtonState, WorkbenchConsentPrompt, WorkbenchEnterOutcome,
    WorkbenchExitOutcome, WorkbenchExitReason, WorkbenchNavigation, WorkbenchNavigationOutcome,
    WorkbenchPageEntry, WorkbenchPageMount, WorkbenchPageState, WorkbenchPageTarget,
    WorkbenchPages, WorkbenchRangeState, build_workbench_consent_prompt, can_seek_skip_range,
    capability_audit_groups, dependency_status, error_code_label, filtered_registry_entries,
    find_plugin_playlist_index, format_workbench_numeric_binding, plugin_theme_options,
    plugin_theme_status_for, remote_search_query, resolve_playlist_current, resolve_workbench_text,
    run_view_timer, should_record_progress, should_suppress_playback_error_toast,
};
pub use sidebar_pages::{BrowseRecentItem, browse_home_recent_items};
pub use updater::{AUTO_CHECK_INTERVAL, UpdateApplyAction, UpdaterController, UpdaterTransition};
pub use window_routing::{
    OpenBatchTarget, OpenOrigin, OpenRouteDecision, WindowOccupancy, classify_open_paths,
    drop_media_opens_new_window, is_plugin_package_path, route_open_request,
};
pub use workbench::{
    BOTTOM_DRAWER_HEIGHT_RATIO, BOTTOM_DRAWER_MIN_H, BOTTOM_DRAWER_TOP_CLEARANCE,
    COMPACT_SIDEBAR_WINDOW_H, FIT_ASPECT_DEADBAND, FitWindowRect, InitialWindowMode,
    InitialWindowState, MIN_DOCKED_SIDEBAR_WINDOW_W, MIN_SIDE_DRAWER_WINDOW_W, MIN_WINDOW_SIZE,
    NARROW_SIDEBAR_LAYOUT_W, PORTRAIT_ASPECT_RATIO, PersistMode, PresetDeleteStep,
    PresetSwitchStep, ResizeEdge, SIDE_DRAWER_MAX_W, ShortcutRecordMode, ShortcutRecordOutcome,
    SidebarLayoutMode, SidebarWidthParams, StartupWorkbench, WindowFitAnchor, WindowStateSnapshot,
    WorkRect, WorkbenchController, WorkbenchDomainChanges, WorkbenchSyncSnapshot,
    apply_appearance_reset_defaults, aspect_within_deadband, compute_auto_sidebar_width,
    compute_bottom_drawer_height, compute_fitted_window_rect, compute_side_drawer_width,
    constrain_aspect_resize_rect, effective_video_display_size, fit_video_viewport_size,
    initial_window_state, max_sidebar_width, resolve_responsive_sidebar_width,
    resolve_sidebar_layout_mode, sidebar_compact_height_at, sidebar_is_narrow_at,
};

#[cfg(test)]
mod test_support;
