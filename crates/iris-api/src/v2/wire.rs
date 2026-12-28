use super::{
    Capability, Generation, Id, Role, WireU64,
    enhance::{AnnotationEdit, Chapter, EnhancementResource, OverlayWindow, SubtitleFormat},
    source::{
        PlaybackSnapshot, PlaylistEntry, ResolvedMedia, SourceDescriptor, SourceEntrySummary,
        SourcePage,
    },
    stream::{ManifestFormat, StreamContext},
};
pub use crate::source::SourceErrorKind;
pub use crate::workbench::{
    AspectMode, AudioChannelsMode, AudioEqPreset, DeinterlaceMode, QueueOrder, SidebarTab,
};
use crate::{
    DecorNode, OverlayNode, PluginModal, PresetSpec, SidebarPanel, SourceManageAction, StatusBadge,
    ToolbarButton, UiThemeSpec,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ComponentChange {
    Begin,
    Refresh,
    End,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ComponentInput {
    Trigger,
    SetBool {
        field: String,
        expected: bool,
        desired: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ComponentValue {
    DurationMs(WireU64),
    Bool(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ComponentOutcome {
    Applied,
    Rejected { reason: ComponentRejection },
    Failed { code: ComponentFailure },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ComponentRejection {
    Conflict,
    Preset,
    Unavailable,
    Denied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ComponentFailure {
    Unavailable,
    InvalidState,
}

/// T is the versioned completed-task result. Hosts serialize only results defined
/// by the submitted operation; guests deserialize typed structs from `task_result`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HostEvent<T> {
    /// The source may request a first frame for this cached video (API 0.0.10).
    VideoPreloaded {
        preload_id: Id,
        resource: crate::RemoteResource,
    },
    DependencyAvailability {
        request_id: Id,
        available: bool,
    },
    ReceiveText {
        delivery_id: Id,
        sender: String,
        contract: super::DeliveryContract,
        text: String,
    },
    DeliveryResult {
        request_id: Id,
        outcome: super::DeliveryOutcome,
    },
    CollectionRead {
        request: crate::content::CollectionRead,
    },
    ContentAction {
        action: crate::content::ContentAction,
    },
    ComponentUse {
        use_id: Id,
        change: ComponentChange,
    },
    ComponentCommand {
        use_id: Id,
        component_id: String,
        command_id: String,
        input: ComponentInput,
    },
    /// ControlStore multiplexes windows; replies and asynchronous tasks inherit
    /// this host scope. StreamStore events remain unwrapped.
    Window {
        window: Id,
        generation: Generation,
        body: Box<HostEvent<T>>,
    },
    WindowOpened {
        snapshot: Option<PlaybackSnapshot>,
    },
    WindowClosed {
        window: Id,
    },
    Init {
        protocol: u32,
        abi: u32,
        api_version: String,
        host_version: String,
        role: Role,
        generation: Generation,
        capabilities: BTreeSet<Capability>,
        snapshot: Option<PlaybackSnapshot>,
    },
    MediaOpened {
        generation: Generation,
        snapshot: PlaybackSnapshot,
    },
    StateChanged {
        generation: Generation,
        snapshot: PlaybackSnapshot,
    },
    Tick {
        generation: Generation,
        position: f64,
        duration: f64,
        paused: bool,
    },
    Command {
        id: String,
        snapshot: Option<PlaybackSnapshot>,
    },
    Action {
        id: String,
        value: Option<String>,
        snapshot: Option<PlaybackSnapshot>,
    },
    DockPanelOpened {
        panel_id: String,
        mount_id: Id,
    },
    DockPanelClosed {
        mount_id: Id,
    },
    DockPanelAction {
        mount_id: Id,
        revision: WireU64,
        id: String,
        value: Option<String>,
        snapshot: Option<PlaybackSnapshot>,
        editor: Option<crate::EditorTarget>,
    },
    TextAreaReady {
        session_id: Id,
        surface: crate::TextSurface,
        field_id: String,
        document_id: String,
    },
    TextAreaSubmit {
        session_id: Id,
        delivery_id: Id,
        revision: WireU64,
        cause: crate::TextSubmitCause,
        text_blob: Id,
    },
    TextAreaWriteResult {
        session_id: Id,
        request_id: Id,
        revision: WireU64,
        result: crate::TextWriteResult,
    },
    TextAreaClosed {
        session_id: Id,
    },
    ModalSubmit {
        id: String,
        values: BTreeMap<String, String>,
        /// Optional [`crate::ModalAction::id`] when triggered via `PluginModal.secondary_actions`;
        /// `None` for the primary submit action.
        #[serde(default)]
        action: Option<String>,
    },
    ModalCancel {
        id: String,
    },
    SourceBrowse {
        request_id: Id,
        source_id: String,
        folder_id: Option<String>,
        page: Option<String>,
        query: Option<String>,
        #[serde(default)]
        filters: BTreeMap<String, String>,
    },
    SourceResolve {
        request_id: Id,
        source_id: String,
        folder_id: Option<String>,
        entry_id: String,
        variant: Option<String>,
    },
    SourceManage {
        source_id: String,
        action: SourceManageAction,
    },
    ResolveUrl {
        request_id: Id,
        url: String,
    },
    RequestCancelled {
        request_id: Id,
    },
    Completed {
        operation_id: Id,
        generation: Generation,
        result: T,
    },
    StreamInit {
        /// For directional preloads, the host only needs this many bytes
        /// of the logical stream. Avoid speculative reads past the probe.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_bytes: Option<u32>,
        session: Id,
        generation: Generation,
        context_blob: Id,
    },
    StreamRead {
        request_id: Id,
        generation: Generation,
        resource_id: String,
        offset: WireU64,
        len: u32,
    },
    StreamReadCancelled {
        request_id: Id,
        generation: Generation,
    },
    StreamContextChanged {
        session: Id,
        generation: Generation,
        context_blob: Id,
    },
    StreamRefreshRequested {
        session: Id,
        generation: Generation,
        reason: String,
    },
    /// Receipt for host admission or an atomic stream update. The outer Window
    /// scope uses the control generation; this is the independent stream epoch.
    StreamStatus {
        request_id: Option<Id>,
        session: Id,
        generation: Generation,
        manifest_revision: Id,
        context_version: Id,
    },
    OverlayWindowChanged {
        media: Id,
        generation: Generation,
        window: OverlayWindow,
    },
    SelectionGranted {
        selection: Id,
        media: Id,
        count: u32,
    },
    AnnotationResult {
        request_id: Id,
        selection: Id,
        result: super::Reply<super::enhance::AnnotationPage>,
    },
    OriginGranted {
        request_id: Id,
        origin: String,
        grant: Option<Id>,
        insecure_auth: bool,
    },
    /// Opt-in (`subscribe_events: ["media_closed"]`): emitted when media stops/closes.
    MediaClosed {
        generation: Generation,
    },
    /// Opt-in (`subscribe_events: ["media_ended"]`): emitted when playback reaches EOF.
    MediaEnded {
        generation: Generation,
    },
    /// Opt-in (`subscribe_events: ["seeked"]`): emitted after a seek settles.
    Seeked {
        generation: Generation,
        position: f64,
    },
    /// Opt-in (`subscribe_events: ["workspace_changed"]`): emitted when locale, theme,
    /// fullscreen, always-on-top, or sidebar state changes.
    WorkspaceChanged {
        locale: String,
        theme_mode: String,
        active_theme_id: String,
        fullscreen: bool,
        always_on_top: bool,
        sidebar_open: bool,
        sidebar_mode: SidebarTab,
    },
    /// Opt-in (`subscribe_events: ["queue_changed"]`): emitted when the play queue changes.
    QueueChanged {
        len: u32,
        current_index: Option<u32>,
        order: QueueOrder,
    },
    /// Dispatched when a user invokes a custom right-click [`crate::v2::source::EntryActionSpec`]
    /// declared on one of this plugin's own [`crate::v2::source::SourceEntry`] items.
    SourceEntryAction {
        source_id: String,
        folder_id: Option<String>,
        entry_id: String,
        action_id: String,
    },
    /// Dispatched exclusively to the owning plugin when its preset becomes active.
    PresetActivated,
    /// Dispatched exclusively to the owning plugin when its active preset is exited.
    PresetDeactivated,
    /// Requests decorative [`DecorNode`] primitives for a declared workbench `ViewNode::Region`.
    WorkbenchRegionRequest {
        region_id: String,
        width: f32,
        height: f32,
        generation: Generation,
        position: f64,
        duration: f64,
        paused: bool,
    },
    /// Dispatched when the user requests translating a readable text subtitle track.
    ///
    /// Wire semantics of `source_blob` depend on `Manifest.subtitle_transfer.mode`:
    /// - [`SubtitleTransferMode::LocalOnly`](super::SubtitleTransferMode::LocalOnly):
    ///   `source_blob` is a readable host-allocated Blob handle containing the UTF-8 source
    ///   subtitle document (consume with `take_blob`).
    /// - [`SubtitleTransferMode::HostMediated`](super::SubtitleTransferMode::HostMediated):
    ///   subtitle plaintext NEVER enters Wasm memory. `source_blob` is an **opaque transfer
    ///   reference ID** (calling `take_blob` on it fails with [`ErrorCode::StaleHandle`](super::ErrorCode::StaleHandle)).
    ///   Pass `source_blob` verbatim as [`HostCommand::ExecuteScopedSubtitleTransfer::transfer_id`]
    ///   along with a UTF-8 request template (`<= MESSAGE_LIMIT`, 64 KiB) containing `"{{subtitle}}"`
    ///   for host-side substitution.
    SubtitleTranslateRequest {
        request_id: Id,
        media: Id,
        generation: Generation,
        track_id: i64,
        #[serde(default)]
        source_lang: Option<String>,
        target_lang: String,
        format: SubtitleFormat,
        /// Readable source Blob handle in `LocalOnly` mode, or an opaque transfer reference ID
        /// in `HostMediated` mode (must be echoed as `ExecuteScopedSubtitleTransfer.transfer_id`;
        /// never call `take_blob` on it in `HostMediated` mode).
        source_blob: Id,
        /// Zero-based index in this installation's declared endpoints. Absent for local translation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        endpoint_index: Option<u8>,
    },
    /// Delivers the host-mediated result of [`HostCommand::ExecuteScopedSubtitleTransfer`].
    SubtitleTransferCompleted {
        request_id: Id,
        transfer_id: Id,
        #[serde(default)]
        status: Option<u16>,
        #[serde(default)]
        response_blob: Option<Id>,
        #[serde(default)]
        error_code: Option<i32>,
        #[serde(default)]
        error_message: Option<String>,
    },
    Shutdown,
    /// Forward-compatibility fallback for future host events unknown to older guests.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum AutoRuleValue {
    SetSpeed { speed: f64 },
    SetAspect { mode: AspectMode },
    CycleAspect,
    SelectSubtitleTrack { id: Option<i64> },
    SelectSecondarySubtitleTrack { id: Option<i64> },
    ToggleSubtitles,
    ToggleSecondarySubtitles,
    SetDeinterlace { mode: DeinterlaceMode },
    SetAudioEqPreset { preset: AudioEqPreset },
}

impl AutoRuleValue {
    /// Reuse the ordinary playback command's argument validation and dispatch.
    pub fn command(&self) -> HostCommand {
        match *self {
            Self::SetSpeed { speed } => HostCommand::SetSpeed { speed },
            Self::SetAspect { mode } => HostCommand::SetAspect { mode },
            Self::CycleAspect => HostCommand::CycleAspect,
            Self::SelectSubtitleTrack { id } => HostCommand::SelectSubtitleTrack { id },
            Self::SelectSecondarySubtitleTrack { id } => {
                HostCommand::SelectSecondarySubtitleTrack { id }
            }
            Self::ToggleSubtitles => HostCommand::ToggleSubtitles,
            Self::ToggleSecondarySubtitles => HostCommand::ToggleSecondarySubtitles,
            Self::SetDeinterlace { mode } => HostCommand::SetDeinterlace { mode },
            Self::SetAudioEqPreset { preset } => HostCommand::SetAudioEqPreset { preset },
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostCommand {
    CheckDependency {
        request_id: Id,
        dependency: String,
    },
    DeliverText {
        request_id: Id,
        dependency: String,
        text: String,
    },
    ResolveDelivery {
        delivery_id: Id,
        outcome: super::DeliveryOutcome,
    },
    CollectionBatch {
        batch: crate::content::CollectionBatch,
    },
    CollectionChanged {
        mount_id: Id,
    },
    CollectionError {
        mount_id: Id,
        request_id: Id,
        retryable: bool,
    },
    ContentResult {
        invocation_id: Id,
        outcome: crate::content::ContentOutcome,
        message: Option<String>,
    },
    /// Only legal in the initiating component callback. Never queued as an action.
    ComponentResult {
        outcome: ComponentOutcome,
    },
    ComponentState {
        use_id: Id,
        revision: WireU64,
        values: BTreeMap<String, ComponentValue>,
    },
    /// Apply one controlled change with explicit authorship. Requires API 0.1.4.
    ApplyAutoRule {
        rule_id: String,
        value: AutoRuleValue,
    },
    TogglePlayback,
    SetPaused {
        paused: bool,
    },
    StopPlayback,
    SeekRelative {
        seconds: f64,
    },
    SeekAbsolute {
        seconds: f64,
    },
    SeekPercent {
        percent: f64,
    },
    FrameStep,
    FrameBackStep,
    NextChapter,
    PrevChapter,
    SelectChapter {
        index: u32,
    },
    SubSeekPrev,
    SubSeekNext,
    SetSpeed {
        speed: f64,
    },
    SetVolume {
        volume: f64,
    },
    ToggleMute,
    OpenNext,
    OpenPrevious,
    ToggleFavorite,
    SetAbLoop {
        start: f64,
        end: f64,
    },
    ClearAbLoop,
    SelectSubtitleTrack {
        id: Option<i64>,
    },
    SelectSecondarySubtitleTrack {
        id: Option<i64>,
    },
    SelectAudioTrack {
        id: Option<i64>,
    },
    ToggleSubtitles,
    ToggleSecondarySubtitles,
    SetSubtitleDelay {
        seconds: f64,
    },
    SetSubtitlePosition {
        pos: i64,
    },
    SetAudioDelay {
        seconds: f64,
    },
    SetAudioEqPreset {
        preset: AudioEqPreset,
    },
    SetAudioChannels {
        channels: AudioChannelsMode,
    },
    SetLoop {
        enabled: bool,
    },
    CycleAspect,
    SetAspect {
        mode: AspectMode,
    },
    RotateMedia {
        delta_deg: i32,
    },
    ToggleHFlip,
    ToggleVFlip,
    SetVideoEq {
        brightness: i32,
        contrast: i32,
        saturation: i32,
        gamma: i32,
    },
    ResetVideoEq,
    SetDeinterlace {
        mode: DeinterlaceMode,
    },
    TakeScreenshot,
    ToggleFullscreen,
    /// API 0.0.10. Request a window-local presentation during a user gesture.
    SetPortraitWindow {
        enabled: bool,
    },
    SetAlwaysOnTop {
        enabled: bool,
    },
    QueueRemove {
        index: u32,
    },
    QueueClear,
    QueuePlayIndex {
        index: u32,
    },
    SetQueueOrder {
        order: QueueOrder,
    },
    /// Opens an entry from the calling plugin's own `MediaSource`.
    OpenSourceEntry {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<super::source::PlaybackStart>,
        source_id: String,
        entry_id: String,
        #[serde(default)]
        variant: Option<String>,
        #[serde(default)]
        title: Option<String>,
    },
    /// Navigates the Files sidebar to a folder in the calling plugin's own `MediaSource`.
    OpenSourceFolder {
        source_id: String,
        #[serde(default)]
        folder_id: Option<String>,
    },
    /// Enqueues entries scoped strictly to the calling plugin's own `MediaSource`.
    QueueAdd {
        items: Vec<PlaylistEntry>,
        #[serde(default)]
        play_next: bool,
    },
    /// Switches quality/CDN variant on the calling plugin's own active stream.
    SwitchVariant {
        variant_id: String,
    },
    ShowToast {
        message: String,
    },
    ShowOsd {
        message: String,
    },
    OpenDockPanel {
        panel_id: String,
    },
    SetDockPanel {
        mount_id: Id,
        revision: WireU64,
        widgets: Vec<crate::Widget>,
    },
    CloseDockPanel {
        mount_id: Id,
    },
    WriteTextArea {
        session_id: Id,
        request_id: Id,
        base_revision: WireU64,
        edit: crate::TextEdit,
    },
    ResolveTextAreaSubmit {
        session_id: Id,
        delivery_id: Id,
        revision: WireU64,
        outcome: crate::TextSubmitOutcome,
    },
    SetSidebar {
        panel: Option<Box<SidebarPanel>>,
    },
    FocusSidebar {
        #[serde(default)]
        open: Option<bool>,
        #[serde(default)]
        mode: Option<SidebarTab>,
    },
    SetStatuses {
        #[serde(default)]
        badges: Vec<StatusBadge>,
    },
    SetOverlay {
        #[serde(default)]
        nodes: Vec<OverlayNode>,
    },
    SetToolbar {
        #[serde(default)]
        buttons: Vec<ToolbarButton>,
    },
    OpenModal {
        modal: Box<PluginModal>,
    },
    CloseModal {
        id: Option<String>,
    },
    SetTheme {
        theme: Option<Box<UiThemeSpec>>,
    },
    /// Dynamically replaces or clears this plugin's contributed workspace preset.
    SetPreset {
        preset: Option<Box<PresetSpec>>,
    },
    /// Switches to this plugin's own preset (`active: true`) or exits its active preset
    /// back to `"default"` (`active: false`). Strictly requires a user-initiated event turn.
    ActivatePreset {
        active: bool,
    },
    SetSources {
        #[serde(default)]
        sources: Vec<SourceDescriptor>,
    },
    RefreshSource {
        source_id: String,
    },
    ProvideSourcePage {
        request_id: Id,
        page: Box<SourcePage>,
    },
    /// Replace this window's optional video read-ahead list. API 0.0.10.
    /// No playback is initiated. Empty clears the list.
    PreloadVideos {
        videos: Vec<crate::RemoteResource>,
        /// Optional mapping from a declared vertical gesture to a zero-based video index.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        swipe_targets: BTreeMap<super::ViewportGesture, u8>,
    },
    /// Decode the first frame for a vertical swipe. An absent source uses
    /// the preloaded bytes directly. A guest may supply a RandomAccess source.
    PredecodeVideo {
        preload_id: Id,
        gesture: super::ViewportGesture,
        source: Option<Box<super::stream::StreamSource>>,
    },
    /// A resolution always answers a live host request. Opening an unsolicited
    /// remote URI cannot be disguised as a source response.
    ResolveStream {
        request_id: Id,
        media: Box<ResolvedMedia>,
    },
    SourceError {
        request_id: Id,
        message: String,
        #[serde(default)]
        kind: SourceErrorKind,
        #[serde(default)]
        focus_field: Option<String>,
    },
    UpdateStreamContext {
        session: Id,
        expected_version: Id,
        context: StreamContext,
    },
    UpdateManifest {
        session: Id,
        expected_revision: Id,
        format: ManifestFormat,
        document: Id,
    },
    AttachSubtitle {
        media: Id,
        generation: Generation,
        id: String,
        label: String,
        lang: Option<String>,
        format: SubtitleFormat,
        resource: EnhancementResource,
    },
    AttachAudioTrack {
        media: Id,
        generation: Generation,
        id: String,
        label: String,
        lang: Option<String>,
        resource: EnhancementResource,
    },
    SetMonitorLut {
        media: Id,
        generation: Generation,
        artifact: Option<Id>,
    },
    SetTimelineMeta {
        media: Id,
        generation: Generation,
        chapters: Vec<Chapter>,
        #[serde(default)]
        heat: Vec<super::enhance::HeatRange>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        activity: Vec<super::enhance::ActivitySample>,
        #[serde(default)]
        skip: Vec<super::enhance::SkipRange>,
    },
    /// Replace one complete track for this media generation after validation.
    SetTimedText {
        media: Id,
        generation: Generation,
        track: String,
        revision: Id,
        segments: Id,
    },
    /// `cues` is a Blob containing strict JSON Vec<TimedCue>. Each transfer is
    /// bounded by CHUNK_LIMIT; total residency is independently limited.
    SetTimedOverlay {
        media: Id,
        generation: Generation,
        track: String,
        window_revision: Id,
        cues: Id,
    },
    AppendTimedCues {
        media: Id,
        generation: Generation,
        track: String,
        window_revision: Id,
        cues: Id,
    },
    ClearTimedOverlay {
        media: Id,
        generation: Generation,
        track: String,
    },
    EditAnnotation {
        request_id: Id,
        selection: Id,
        edit: AnnotationEdit,
    },
    ReadAnnotation {
        request_id: Id,
        selection: Id,
        index: u32,
        marker_offset: u32,
    },
    /// A separate host-owned confirmation sheet, never a plugin-provided form.
    RequestOrigin {
        request_id: Id,
        origin: String,
    },
    /// Copies bounded UTF-8 text (<= 64 KiB) to the clipboard. Host strictly enforces
    /// that this command only executes during user-initiated event turns (`Command`,
    /// clicked `Action`, `ModalSubmit`, `SourceEntryAction`), never `Tick` or `ViewTimer`.
    CopyToClipboard {
        text: String,
    },
    /// Updates a declared workbench `ViewNode::Region` with strictly non-interactive vector decor.
    SetWorkbenchRegion {
        region_id: String,
        generation: Generation,
        #[serde(default)]
        nodes: Vec<DecorNode>,
    },
    /// Publishes dynamic lightweight entry summaries for one of this plugin's own `MediaSource`s.
    PublishSourceSummaries {
        source_id: String,
        #[serde(default)]
        folder_id: Option<String>,
        #[serde(default)]
        entries: Vec<SourceEntrySummary>,
    },
    /// Requests the host to perform a strictly scoped, single-use, user-consented HTTPS subtitle
    /// translation transfer to a declared `Manifest.subtitle_transfer.endpoints` URL in
    /// [`SubtitleTransferMode::HostMediated`](super::SubtitleTransferMode::HostMediated) mode.
    ExecuteScopedSubtitleTransfer {
        request_id: Id,
        /// Must match [`HostEvent::SubtitleTranslateRequest::source_blob`] (the host-issued
        /// opaque transfer reference ID).
        transfer_id: Id,
        endpoint: String,
        #[serde(default)]
        content_type: Option<String>,
        #[serde(default)]
        headers: Vec<(String, String)>,
        /// Host-allocated Blob handle containing the bounded UTF-8 request payload template
        /// (`<= MESSAGE_LIMIT`, 64 KiB). The host substitutes every `"{{subtitle}}"` placeholder
        /// in host memory (JSON-string-escaped when `content_type` is `application/json` or
        /// `*+json`); an empty template sends raw subtitle text.
        payload_blob: Id,
    },
    /// Submits a translated UTF-8 subtitle document answering an active [`HostEvent::SubtitleTranslateRequest`].
    SubmitTranslatedSubtitle {
        request_id: Id,
        media: Id,
        generation: Generation,
        label: String,
        lang: String,
        format: SubtitleFormat,
        /// Host-allocated Blob handle containing the translated UTF-8 subtitle payload.
        subtitle_blob: Id,
    },
    /// Structured diagnostic log emitted to host logs (redacted and rate-limited).
    Log {
        level: LogLevel,
        message: String,
    },
}
impl HostCommand {
    pub fn authorized(&self, grants: &BTreeSet<Capability>) -> bool {
        match self {
            Self::RequestOrigin { .. } => {
                grants.contains(&Capability::NetHttp)
                    || grants.contains(&Capability::NetWs)
                    || grants.contains(&Capability::NetTcp)
            }
            Self::ResolveStream { .. }
            | Self::SourceError { .. }
            | Self::UpdateStreamContext { .. }
            | Self::UpdateManifest { .. }
            | Self::SwitchVariant { .. } => {
                grants.contains(&Capability::MediaSource)
                    || grants.contains(&Capability::UrlResolver)
            }
            Self::PreloadVideos { .. } | Self::PredecodeVideo { .. } => {
                grants.contains(&Capability::MediaSource)
                    && grants.contains(&Capability::ControlPlayback)
                    && grants.contains(&Capability::NetHttp)
            }
            Self::QueueAdd { .. } => {
                grants.contains(&Capability::MediaSource)
                    && grants.contains(&Capability::ControlPlayback)
            }
            Self::TogglePlayback
            | Self::SetPaused { .. }
            | Self::StopPlayback
            | Self::SeekRelative { .. }
            | Self::SeekAbsolute { .. }
            | Self::SeekPercent { .. }
            | Self::FrameStep
            | Self::FrameBackStep
            | Self::NextChapter
            | Self::PrevChapter
            | Self::SelectChapter { .. }
            | Self::SubSeekPrev
            | Self::SubSeekNext
            | Self::ApplyAutoRule { .. }
            | Self::SetSpeed { .. }
            | Self::SetVolume { .. }
            | Self::ToggleMute
            | Self::OpenNext
            | Self::OpenPrevious
            | Self::ToggleFavorite
            | Self::SetAbLoop { .. }
            | Self::ClearAbLoop
            | Self::SelectSubtitleTrack { .. }
            | Self::SelectSecondarySubtitleTrack { .. }
            | Self::SelectAudioTrack { .. }
            | Self::ToggleSubtitles
            | Self::ToggleSecondarySubtitles
            | Self::SetSubtitleDelay { .. }
            | Self::SetSubtitlePosition { .. }
            | Self::SetAudioDelay { .. }
            | Self::SetAudioEqPreset { .. }
            | Self::SetAudioChannels { .. }
            | Self::SetLoop { .. }
            | Self::CycleAspect
            | Self::SetAspect { .. }
            | Self::RotateMedia { .. }
            | Self::ToggleHFlip
            | Self::ToggleVFlip
            | Self::SetVideoEq { .. }
            | Self::ResetVideoEq
            | Self::SetDeinterlace { .. }
            | Self::TakeScreenshot
            | Self::ToggleFullscreen
            | Self::SetPortraitWindow { .. }
            | Self::SetAlwaysOnTop { .. }
            | Self::QueueRemove { .. }
            | Self::QueueClear
            | Self::QueuePlayIndex { .. }
            | Self::SetQueueOrder { .. } => grants.contains(&Capability::ControlPlayback),
            Self::ShowToast { .. } | Self::ShowOsd { .. } => {
                grants.contains(&Capability::Notifications)
            }
            Self::OpenDockPanel { .. }
            | Self::SetDockPanel { .. }
            | Self::CloseDockPanel { .. } => grants.contains(&Capability::UiDockPanel),
            Self::WriteTextArea { .. } | Self::ResolveTextAreaSubmit { .. } => {
                grants.contains(&Capability::UiDockPanel) || grants.contains(&Capability::UiSidebar)
            }
            Self::ContentResult { .. } => {
                grants.contains(&Capability::UiSidebar)
                    || grants.contains(&Capability::UiModal)
                    || grants.contains(&Capability::UiDockPanel)
            }
            Self::CollectionBatch { .. }
            | Self::CollectionChanged { .. }
            | Self::CollectionError { .. } => {
                grants.contains(&Capability::UiSidebar) || grants.contains(&Capability::UiDockPanel)
            }
            Self::SetSidebar { .. } | Self::FocusSidebar { .. } => {
                grants.contains(&Capability::UiSidebar)
            }
            Self::SetStatuses { .. } => grants.contains(&Capability::UiStatus),
            Self::SetOverlay { .. }
            | Self::SetTimedOverlay { .. }
            | Self::AppendTimedCues { .. }
            | Self::ClearTimedOverlay { .. } => grants.contains(&Capability::UiOverlay),
            Self::SetToolbar { .. } => grants.contains(&Capability::UiToolbar),
            Self::OpenModal { .. } | Self::CloseModal { .. } => {
                grants.contains(&Capability::UiModal)
            }
            Self::SetTheme { .. } => grants.contains(&Capability::UiTheme),
            Self::SetSources { .. }
            | Self::RefreshSource { .. }
            | Self::ProvideSourcePage { .. }
            | Self::PublishSourceSummaries { .. }
            | Self::OpenSourceEntry { .. }
            | Self::OpenSourceFolder { .. } => grants.contains(&Capability::MediaSource),
            Self::AttachSubtitle { .. }
            | Self::AttachAudioTrack { .. }
            | Self::SetMonitorLut { .. }
            | Self::SetTimelineMeta { .. } => grants.contains(&Capability::MediaEnhance),
            Self::SetTimedText { .. } => {
                grants.contains(&Capability::MediaEnhance)
                    || grants.contains(&Capability::MediaSource)
            }
            Self::ExecuteScopedSubtitleTransfer { .. } | Self::SubmitTranslatedSubtitle { .. } => {
                grants.contains(&Capability::SubtitleTranslate)
            }
            Self::EditAnnotation { .. } | Self::ReadAnnotation { .. } => {
                grants.contains(&Capability::Annotations)
            }
            Self::CheckDependency { .. }
            | Self::DeliverText { .. }
            | Self::ResolveDelivery { .. }
            | Self::CopyToClipboard { .. }
            | Self::Log { .. }
            | Self::SetPreset { .. }
            | Self::ActivatePreset { .. }
            | Self::ComponentResult { .. }
            | Self::ComponentState { .. }
            | Self::SetWorkbenchRegion { .. } => true,
        }
    }

    /// The host transfers only explicitly named Blob capabilities out of the
    /// returning Store; referenced files/artifacts/session handles are separate.
    ///
    /// The match is exhaustive on purpose: a new variant that carries a Blob
    /// must be classified here, or the host would never detach that Blob.
    pub fn blobs(&self) -> Vec<Id> {
        use super::stream::StreamSource;
        let mut out = Vec::new();
        match self {
            Self::PredecodeVideo { source, .. } => {
                if let Some(StreamSource::RandomAccess { context, .. }) = source.as_deref() {
                    out.push(context.blob);
                }
            }
            Self::ResolveStream { media, .. } => match &media.stream.source {
                StreamSource::DirectHttp { identity, .. } => {
                    if let Some(identity) = identity {
                        out.push(identity.hashes);
                    }
                }
                StreamSource::RandomAccess { context, .. } => out.push(context.blob),
                StreamSource::VirtualManifest {
                    document, context, ..
                } => {
                    out.push(*document);
                    if let Some(context) = context {
                        out.push(context.blob);
                    }
                }
            },
            Self::WriteTextArea { edit, .. } => out.push(edit.blob()),
            Self::UpdateStreamContext { context, .. } => out.push(context.blob),
            Self::UpdateManifest { document, .. } => out.push(*document),
            Self::SetTimedOverlay { cues, .. } | Self::AppendTimedCues { cues, .. } => {
                out.push(*cues)
            }
            Self::AttachSubtitle { resource, .. } | Self::AttachAudioTrack { resource, .. } => {
                if let EnhancementResource::Blob { blob } = resource {
                    out.push(*blob);
                }
            }
            Self::ExecuteScopedSubtitleTransfer { payload_blob, .. } => out.push(*payload_blob),
            Self::SetTimedText { segments, .. } => out.push(*segments),
            Self::SubmitTranslatedSubtitle { subtitle_blob, .. } => out.push(*subtitle_blob),
            Self::TogglePlayback
            | Self::SetPaused { .. }
            | Self::StopPlayback
            | Self::SeekRelative { .. }
            | Self::SeekAbsolute { .. }
            | Self::SeekPercent { .. }
            | Self::FrameStep
            | Self::FrameBackStep
            | Self::NextChapter
            | Self::PrevChapter
            | Self::SelectChapter { .. }
            | Self::SubSeekPrev
            | Self::SubSeekNext
            | Self::ApplyAutoRule { .. }
            | Self::SetSpeed { .. }
            | Self::SetVolume { .. }
            | Self::ToggleMute
            | Self::OpenNext
            | Self::OpenPrevious
            | Self::ToggleFavorite
            | Self::SetAbLoop { .. }
            | Self::ClearAbLoop
            | Self::SelectSubtitleTrack { .. }
            | Self::SelectSecondarySubtitleTrack { .. }
            | Self::SelectAudioTrack { .. }
            | Self::ToggleSubtitles
            | Self::ToggleSecondarySubtitles
            | Self::SetSubtitleDelay { .. }
            | Self::SetSubtitlePosition { .. }
            | Self::SetAudioDelay { .. }
            | Self::SetAudioEqPreset { .. }
            | Self::SetAudioChannels { .. }
            | Self::SetLoop { .. }
            | Self::CycleAspect
            | Self::SetAspect { .. }
            | Self::RotateMedia { .. }
            | Self::ToggleHFlip
            | Self::ToggleVFlip
            | Self::SetVideoEq { .. }
            | Self::ResetVideoEq
            | Self::SetDeinterlace { .. }
            | Self::TakeScreenshot
            | Self::ToggleFullscreen
            | Self::PreloadVideos { .. }
            | Self::SetPortraitWindow { .. }
            | Self::SetAlwaysOnTop { .. }
            | Self::QueueRemove { .. }
            | Self::QueueClear
            | Self::QueuePlayIndex { .. }
            | Self::SetQueueOrder { .. }
            | Self::OpenSourceEntry { .. }
            | Self::OpenSourceFolder { .. }
            | Self::QueueAdd { .. }
            | Self::SwitchVariant { .. }
            | Self::ShowToast { .. }
            | Self::ShowOsd { .. }
            | Self::OpenDockPanel { .. }
            | Self::SetDockPanel { .. }
            | Self::CloseDockPanel { .. }
            | Self::ResolveTextAreaSubmit { .. }
            | Self::CollectionBatch { .. }
            | Self::CollectionChanged { .. }
            | Self::CollectionError { .. }
            | Self::ContentResult { .. }
            | Self::SetSidebar { .. }
            | Self::FocusSidebar { .. }
            | Self::SetStatuses { .. }
            | Self::SetOverlay { .. }
            | Self::SetToolbar { .. }
            | Self::OpenModal { .. }
            | Self::CloseModal { .. }
            | Self::SetTheme { .. }
            | Self::SetPreset { .. }
            | Self::ActivatePreset { .. }
            | Self::SetSources { .. }
            | Self::RefreshSource { .. }
            | Self::ProvideSourcePage { .. }
            | Self::SourceError { .. }
            | Self::SetMonitorLut { .. }
            | Self::SetTimelineMeta { .. }
            | Self::ClearTimedOverlay { .. }
            | Self::EditAnnotation { .. }
            | Self::ReadAnnotation { .. }
            | Self::RequestOrigin { .. }
            | Self::ComponentResult { .. }
            | Self::ComponentState { .. }
            | Self::SetWorkbenchRegion { .. }
            | Self::PublishSourceSummaries { .. }
            | Self::CheckDependency { .. }
            | Self::DeliverText { .. }
            | Self::ResolveDelivery { .. }
            | Self::CopyToClipboard { .. }
            | Self::Log { .. } => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::HostCommand;
    use crate::v2::{Capability, Id, stream::ManifestFormat};
    use std::collections::BTreeSet;

    #[test]
    fn automation_commands_are_typed_and_require_playback_control() {
        let wire = r#"{"command":"apply_auto_rule","rule_id":"podcast","value":{"command":"set_speed","speed":1.5}}"#;
        let command: HostCommand = serde_json::from_str(wire).unwrap();
        assert_eq!(serde_json::to_string(&command).unwrap(), wire);
        assert!(!command.authorized(&BTreeSet::new()));
        assert!(command.authorized(&BTreeSet::from([Capability::ControlPlayback])));
        for invalid in ["apply_auto_rule", "take_screenshot", "set_volume"] {
            assert!(
                serde_json::from_str::<HostCommand>(&wire.replace("set_speed", invalid)).is_err()
            );
        }
    }

    #[test]
    fn host_command_authorization_handles_ws_origin_and_url_resolver() {
        let req_origin = HostCommand::RequestOrigin {
            request_id: Id(1),
            origin: "wss://stream.example".into(),
        };
        assert!(!req_origin.authorized(&BTreeSet::from([Capability::UiModal])));
        assert!(req_origin.authorized(&BTreeSet::from([Capability::NetHttp])));
        assert!(req_origin.authorized(&BTreeSet::from([Capability::NetWs])));
        assert!(req_origin.authorized(&BTreeSet::from([Capability::NetTcp])));
        assert!(req_origin.authorized(&BTreeSet::from([Capability::UiModal, Capability::NetHttp])));

        let err_cmd = HostCommand::SourceError {
            request_id: Id(2),
            message: "failed".into(),
            kind: super::SourceErrorKind::Auth,
            focus_field: Some("password".into()),
        };
        assert!(err_cmd.authorized(&BTreeSet::from([Capability::MediaSource])));
        assert!(err_cmd.authorized(&BTreeSet::from([Capability::UrlResolver])));
        assert!(!err_cmd.authorized(&BTreeSet::from([Capability::UiModal])));
        let err_roundtrip: HostCommand =
            serde_json::from_str(&serde_json::to_string(&err_cmd).unwrap()).unwrap();
        assert!(matches!(
            err_roundtrip,
            HostCommand::SourceError {
                request_id: Id(2),
                kind: super::SourceErrorKind::Auth,
                focus_field: Some(ref f),
                ..
            } if f == "password"
        ));
        let err_default: HostCommand = serde_json::from_str(
            r#"{"command":"source_error","request_id":"3","message":"timeout"}"#,
        )
        .unwrap();
        assert!(matches!(
            err_default,
            HostCommand::SourceError {
                request_id: Id(3),
                kind: super::SourceErrorKind::Network,
                focus_field: None,
                ..
            }
        ));
        // Removed legacy SetStatus command is strictly rejected.
        assert!(
            serde_json::from_str::<HostCommand>(r#"{"command":"set_status","badge":null}"#)
                .is_err()
        );

        let manifest_cmd = HostCommand::UpdateManifest {
            session: Id(1),
            expected_revision: Id(1),
            format: ManifestFormat::VirtualHls,
            document: Id(2),
        };
        assert!(manifest_cmd.authorized(&BTreeSet::from([Capability::UrlResolver])));

        let playback_grant = BTreeSet::from([Capability::ControlPlayback]);
        let denied_grant = BTreeSet::from([Capability::Notifications]);
        for cmd in [
            HostCommand::SetPaused { paused: true },
            HostCommand::StopPlayback,
            HostCommand::SeekPercent { percent: 50.0 },
            HostCommand::FrameStep,
            HostCommand::FrameBackStep,
            HostCommand::NextChapter,
            HostCommand::PrevChapter,
            HostCommand::SelectChapter { index: 1 },
            HostCommand::SubSeekPrev,
            HostCommand::SubSeekNext,
            HostCommand::SelectSubtitleTrack { id: Some(2) },
            HostCommand::SelectSecondarySubtitleTrack { id: Some(3) },
            HostCommand::SelectAudioTrack { id: None },
            HostCommand::ToggleSubtitles,
            HostCommand::ToggleSecondarySubtitles,
            HostCommand::SetSubtitleDelay { seconds: -0.5 },
            HostCommand::SetSubtitlePosition { pos: 95 },
            HostCommand::SetAudioDelay { seconds: 0.1 },
            HostCommand::SetAudioEqPreset {
                preset: super::AudioEqPreset::Cinema,
            },
            HostCommand::SetAudioChannels {
                channels: super::AudioChannelsMode::Stereo,
            },
            HostCommand::SetLoop { enabled: true },
            HostCommand::CycleAspect,
            HostCommand::SetAspect {
                mode: super::AspectMode::Ratio21x9,
            },
            HostCommand::RotateMedia { delta_deg: 90 },
            HostCommand::ToggleHFlip,
            HostCommand::ToggleVFlip,
            HostCommand::SetVideoEq {
                brightness: 5,
                contrast: 10,
                saturation: 0,
                gamma: -5,
            },
            HostCommand::ResetVideoEq,
            HostCommand::SetDeinterlace {
                mode: super::DeinterlaceMode::Yes,
            },
            HostCommand::TakeScreenshot,
            HostCommand::ToggleFullscreen,
            HostCommand::SetPortraitWindow { enabled: true },
            HostCommand::SetAlwaysOnTop { enabled: true },
            HostCommand::QueueRemove { index: 0 },
            HostCommand::QueueClear,
            HostCommand::QueuePlayIndex { index: 0 },
            HostCommand::SetQueueOrder {
                order: super::QueueOrder::Shuffle,
            },
        ] {
            assert!(cmd.authorized(&playback_grant), "{cmd:?} should authorize");
            assert!(!cmd.authorized(&denied_grant), "{cmd:?} should deny");
            assert!(cmd.blobs().is_empty());
        }

        // MediaSource / UrlResolver / composite capability gates.
        let open_entry = HostCommand::OpenSourceEntry {
            start: None,
            source_id: "src".into(),
            entry_id: "e1".into(),
            variant: None,
            title: None,
        };
        assert!(open_entry.authorized(&BTreeSet::from([Capability::MediaSource])));
        assert!(!open_entry.authorized(&BTreeSet::from([Capability::ControlPlayback])));

        let open_folder = HostCommand::OpenSourceFolder {
            source_id: "src".into(),
            folder_id: Some("/movies".into()),
        };
        assert!(open_folder.authorized(&BTreeSet::from([Capability::MediaSource])));

        let queue_add = HostCommand::QueueAdd {
            items: Vec::new(),
            play_next: true,
        };
        assert!(!queue_add.authorized(&BTreeSet::from([Capability::MediaSource])));
        assert!(!queue_add.authorized(&BTreeSet::from([Capability::ControlPlayback])));
        assert!(queue_add.authorized(&BTreeSet::from([
            Capability::MediaSource,
            Capability::ControlPlayback,
        ])));

        let switch_variant = HostCommand::SwitchVariant {
            variant_id: "1080p".into(),
        };
        assert!(switch_variant.authorized(&BTreeSet::from([Capability::MediaSource])));
        assert!(switch_variant.authorized(&BTreeSet::from([Capability::UrlResolver])));
        assert!(!switch_variant.authorized(&BTreeSet::from([Capability::ControlPlayback])));

        assert!(
            HostCommand::ShowOsd {
                message: "Hi".into()
            }
            .authorized(&BTreeSet::from([Capability::Notifications]))
        );
        assert!(
            HostCommand::FocusSidebar {
                open: Some(true),
                mode: Some(super::SidebarTab::Browse),
            }
            .authorized(&BTreeSet::from([Capability::UiSidebar]))
        );
        assert!(
            HostCommand::SetStatuses { badges: Vec::new() }
                .authorized(&BTreeSet::from([Capability::UiStatus]))
        );
        assert!(
            HostCommand::CopyToClipboard {
                text: "clip".into()
            }
            .authorized(&BTreeSet::new())
        );

        // Inline subtitle Blob must be detached by HostCommand::blobs().
        let inline_sub = HostCommand::AttachSubtitle {
            media: Id(1),
            generation: crate::v2::Generation::default(),
            id: "sub-1".into(),
            label: "English".into(),
            lang: Some("en".into()),
            format: crate::v2::enhance::SubtitleFormat::SubRip,
            resource: crate::v2::enhance::EnhancementResource::Blob { blob: Id(77) },
        };
        assert!(inline_sub.authorized(&BTreeSet::from([Capability::MediaEnhance])));
        assert_eq!(inline_sub.blobs(), vec![Id(77)]);
    }

    #[test]
    fn host_event_unknown_and_opt_in_events_roundtrip_safely() {
        use super::{HostEvent, QueueOrder, SidebarTab};

        // Unknown future host event degrades to HostEvent::Unknown (both top-level and inside Window).
        let unknown: HostEvent<serde_json::Value> =
            serde_json::from_str(r#"{"event":"future_v3_magic","payload":{"a":[1,2,3]}}"#).unwrap();
        assert!(matches!(unknown, HostEvent::Unknown));

        let wrapped_unknown: HostEvent<serde_json::Value> = serde_json::from_str(
            r#"{"event":"window","window":"1","generation":{"media":"0","seek":"0","context":"0"},"body":{"event":"future_v3_magic","x":42}}"#,
        )
        .unwrap();
        assert!(matches!(
            wrapped_unknown,
            HostEvent::Window { body, .. } if matches!(*body, HostEvent::Unknown)
        ));

        // New opt-in events round-trip cleanly.
        let ws = HostEvent::<serde_json::Value>::WorkspaceChanged {
            locale: "en".into(),
            theme_mode: "dark".into(),
            active_theme_id: "graphite".into(),
            fullscreen: false,
            always_on_top: true,
            sidebar_open: true,
            sidebar_mode: SidebarTab::Playlist,
        };
        let ws_decoded: HostEvent<serde_json::Value> =
            serde_json::from_str(&serde_json::to_string(&ws).unwrap()).unwrap();
        assert!(matches!(
            ws_decoded,
            HostEvent::WorkspaceChanged {
                sidebar_mode: SidebarTab::Playlist,
                always_on_top: true,
                ..
            }
        ));

        let submit = HostEvent::<serde_json::Value>::ModalSubmit {
            id: "webdav.add".into(),
            values: std::collections::BTreeMap::from([("auth".into(), "basic".into())]),
            action: Some("test".into()),
        };
        let submit_decoded: HostEvent<serde_json::Value> =
            serde_json::from_str(&serde_json::to_string(&submit).unwrap()).unwrap();
        assert!(matches!(
            submit_decoded,
            HostEvent::ModalSubmit {
                ref id,
                action: Some(ref act),
                ..
            } if id == "webdav.add" && act == "test"
        ));
        let primary_submit: HostEvent<serde_json::Value> =
            serde_json::from_str(r#"{"event":"modal_submit","id":"m","values":{}}"#).unwrap();
        assert!(matches!(
            primary_submit,
            HostEvent::ModalSubmit { action: None, .. }
        ));

        let qc = HostEvent::<serde_json::Value>::QueueChanged {
            len: 5,
            current_index: Some(2),
            order: QueueOrder::Shuffle,
        };
        let qc_decoded: HostEvent<serde_json::Value> =
            serde_json::from_str(&serde_json::to_string(&qc).unwrap()).unwrap();
        assert!(matches!(
            qc_decoded,
            HostEvent::QueueChanged {
                len: 5,
                current_index: Some(2),
                order: QueueOrder::Shuffle,
            }
        ));

        // Typed snake_case enums reject arbitrary raw mpv strings.
        assert!(
            serde_json::from_str::<HostCommand>(r#"{"command":"set_aspect","mode":"16:9; quit"}"#)
                .is_err()
        );
        assert!(
            serde_json::from_str::<HostCommand>(
                r#"{"command":"set_audio_eq_preset","preset":"lavfi=[evil]"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn host_to_guest_wire_types_ignore_unknown_fields_while_guest_to_host_stays_strict() {
        use super::HostEvent;
        use crate::v2::{
            Manifest, Reply,
            enhance::{AnnotationPage, OverlayWindow},
            source::PlaybackSnapshot,
            task_result::StoreRead,
        };

        // Host -> Guest types tolerate additive fields from newer hosts.
        let ev: HostEvent<serde_json::Value> =
            serde_json::from_str(r#"{"event":"window_closed","window":"7","future_flag":true}"#)
                .unwrap();
        assert!(matches!(ev, HostEvent::WindowClosed { window: Id(7) }));

        let snap: PlaybackSnapshot = serde_json::from_str(
            r#"{"media":null,"uri":null,"title":null,"kind":null,"position":1.0,"duration":2.0,"paused":false,"volume":100.0,"muted":false,"speed":1.0,"favorite":false,"chapter":null,"is_live":false,"buffering":false,"future_hdr":"pq"}"#,
        )
        .unwrap();
        assert_eq!(snap.position, 1.0);
        assert!(snap.tracks.is_empty());
        assert_eq!(snap.video_width, None);
        assert!(!snap.fullscreen);

        let snap_rich: PlaybackSnapshot = serde_json::from_str(
            r#"{"media":"2","uri":null,"title":null,"kind":"video","position":10.0,"duration":60.0,"paused":false,"volume":80.0,"muted":false,"speed":1.0,"favorite":false,"chapter":0,"is_live":false,"buffering":false,"tracks":[{"id":1,"kind":"sub","title":"中文","lang":"zh","codec":"ass","selected":true,"external":false,"future_track_flag":1}],"video_width":3840,"video_height":2160,"hwdec":"videotoolbox","subs_visible":true,"sub_delay":0.25,"fullscreen":true,"ab_start":5.0,"ab_end":20.0}"#,
        )
        .unwrap();
        assert_eq!(snap_rich.tracks.len(), 1);
        assert_eq!(snap_rich.video_width, Some(3840));
        assert_eq!(snap_rich.video_height, Some(2160));
        assert_eq!(snap_rich.hwdec.as_deref(), Some("videotoolbox"));
        assert!(snap_rich.subs_visible);
        assert_eq!(snap_rich.sub_delay, 0.25);
        assert!(snap_rich.fullscreen);
        assert_eq!(snap_rich.ab_start, Some(5.0));
        assert_eq!(snap_rich.ab_end, Some(20.0));

        let read: StoreRead =
            serde_json::from_str(r#"{"store_value":"ok","revision":"1","future_meta":123}"#)
                .unwrap();
        assert_eq!(read.store_value.as_deref(), Some("ok"));

        let win: OverlayWindow = serde_json::from_str(
            r#"{"revision":"1","start_ms":"0","end_ms":"1000","future":true}"#,
        )
        .unwrap();
        assert_eq!(win.revision, Id(1));

        let page: AnnotationPage = serde_json::from_str(
            r#"{"index":0,"rating":3,"color":null,"markers":[],"next_marker":null,"future":1}"#,
        )
        .unwrap();
        assert_eq!(page.rating, 3);

        // Guest -> Host types remain strictly deny_unknown_fields, while serializing
        // empty `sensitive_keys` so `decode_exact` accepts `"sensitive_keys": []`.
        assert!(
            serde_json::from_str::<HostCommand>(r#"{"command":"set_speed","speed":1.5,"extra":1}"#)
                .is_err()
        );
        assert!(serde_json::from_str::<Reply<HostCommand>>(r#"{"ok":[],"extra":1}"#).is_err());
        let manifest: Manifest = serde_json::from_str(
            r#"{"id":"acme.demo","name":"Demo","version":"1.0.0","protocol":2,"abi":2,"entry":"plugin.wasm","sensitive_keys":[]}"#,
        )
        .unwrap();
        assert!(manifest.sensitive_keys.is_empty());
        assert_eq!(
            serde_json::to_value(&manifest)
                .unwrap()
                .get("sensitive_keys"),
            Some(&serde_json::json!([]))
        );
        assert!(
            serde_json::from_str::<Manifest>(
                r#"{"id":"acme.demo","name":"Demo","version":"1.0.0","protocol":2,"abi":2,"entry":"plugin.wasm","unknown_field":1}"#
            )
            .is_err()
        );
    }

    #[test]
    fn api_0_0_3_workbench_region_source_summary_and_subtitle_transfer_wire_contracts() {
        use super::{HostCommand, HostEvent};
        use crate::v2::{
            Capability, Generation, Id, enhance::SubtitleFormat, source::SourceEntrySummary,
        };
        use crate::{Color, DecorNode};
        use std::collections::BTreeSet;

        // 1. New HostEvents round-trip cleanly and ignore additive future fields.
        let region_req: HostEvent<serde_json::Value> = serde_json::from_str(
            r#"{"event":"workbench_region_request","region_id":"tonearm","width":240.0,"height":240.0,"generation":{"media":"1","seek":"2","context":"3"},"position":42.5,"duration":240.0,"paused":false,"future_hz":60}"#,
        )
        .unwrap();
        assert!(matches!(
            region_req,
            HostEvent::WorkbenchRegionRequest { ref region_id, paused: false, .. } if region_id == "tonearm"
        ));

        let sub_req: HostEvent<serde_json::Value> = serde_json::from_str(
            r#"{"event":"subtitle_translate_request","request_id":"10","media":"2","generation":{"media":"2","seek":"0","context":"1"},"track_id":3,"source_lang":"ja","target_lang":"zh-Hans","format":"sub_rip","source_blob":"99"}"#,
        )
        .unwrap();
        assert!(matches!(
            sub_req,
            HostEvent::SubtitleTranslateRequest {
                request_id: Id(10),
                track_id: 3,
                format: SubtitleFormat::SubRip,
                source_blob: Id(99),
                ..
            }
        ));

        let transfer_done: HostEvent<serde_json::Value> = serde_json::from_str(
            r#"{"event":"subtitle_transfer_completed","request_id":"10","transfer_id":"11","status":200,"response_blob":"100"}"#,
        )
        .unwrap();
        assert!(matches!(
            transfer_done,
            HostEvent::SubtitleTransferCompleted {
                request_id: Id(10),
                transfer_id: Id(11),
                status: Some(200),
                response_blob: Some(Id(100)),
                error_code: None,
                error_message: None,
            }
        ));

        // 2. SetWorkbenchRegion authorization, roundtrip, and strict unknown-field rejection.
        let set_region = HostCommand::SetWorkbenchRegion {
            region_id: "tonearm".into(),
            generation: Generation::default(),
            nodes: vec![DecorNode::Line {
                x1: 0.0,
                y1: 0.0,
                x2: 20.0,
                y2: 40.0,
                width: 2.0,
                color: Color::Accent,
                opacity: 1.0,
            }],
        };
        assert!(set_region.authorized(&BTreeSet::new()));
        assert!(set_region.blobs().is_empty());
        let encoded_region = serde_json::to_string(&set_region).unwrap();
        let decoded_region: HostCommand = serde_json::from_str(&encoded_region).unwrap();
        assert!(matches!(
            decoded_region,
            HostCommand::SetWorkbenchRegion { ref region_id, ref nodes, .. }
                if region_id == "tonearm" && nodes.len() == 1
        ));
        assert!(
            serde_json::from_str::<HostCommand>(
                r#"{"command":"set_workbench_region","region_id":"r","generation":{"media":"0","seek":"0","context":"0"},"extra":1}"#
            )
            .is_err()
        );

        // 3. PublishSourceSummaries requires MediaSource, carries no blobs, and validates summaries.
        let pub_summaries = HostCommand::PublishSourceSummaries {
            source_id: "nas".into(),
            folder_id: Some("/movies".into()),
            entries: vec![SourceEntrySummary {
                entry_id: "m1".into(),
                display_name: "Film 1".into(),
                icon: Some("film".into()),
            }],
        };
        assert!(pub_summaries.authorized(&BTreeSet::from([Capability::MediaSource])));
        assert!(!pub_summaries.authorized(&BTreeSet::from([Capability::ReadState])));
        assert!(pub_summaries.blobs().is_empty());

        // 4. ExecuteScopedSubtitleTransfer & SubmitTranslatedSubtitle require SubtitleTranslate
        // and detach their respective Blobs via HostCommand::blobs()!
        let exec_transfer = HostCommand::ExecuteScopedSubtitleTransfer {
            request_id: Id(10),
            transfer_id: Id(11),
            endpoint: "https://translate.example.com/v1/subtitles".into(),
            content_type: Some("application/json".into()),
            headers: vec![("Accept".into(), "application/json".into())],
            payload_blob: Id(501),
        };
        assert!(exec_transfer.authorized(&BTreeSet::from([Capability::SubtitleTranslate])));
        assert!(!exec_transfer.authorized(&BTreeSet::from([Capability::NetHttp])));
        assert_eq!(exec_transfer.blobs(), vec![Id(501)]);
        let encoded_exec = serde_json::to_string(&exec_transfer).unwrap();
        let decoded_exec: HostCommand = serde_json::from_str(&encoded_exec).unwrap();
        assert_eq!(decoded_exec.blobs(), vec![Id(501)]);

        let submit_sub = HostCommand::SubmitTranslatedSubtitle {
            request_id: Id(10),
            media: Id(2),
            generation: Generation::default(),
            label: "Chinese (Translated)".into(),
            lang: "zh-Hans".into(),
            format: SubtitleFormat::WebVtt,
            subtitle_blob: Id(502),
        };
        assert!(submit_sub.authorized(&BTreeSet::from([Capability::SubtitleTranslate])));
        assert!(!submit_sub.authorized(&BTreeSet::from([Capability::MediaEnhance])));
        assert_eq!(submit_sub.blobs(), vec![Id(502)]);
        let encoded_submit = serde_json::to_string(&submit_sub).unwrap();
        let decoded_submit: HostCommand = serde_json::from_str(&encoded_submit).unwrap();
        assert_eq!(decoded_submit.blobs(), vec![Id(502)]);
    }
}
