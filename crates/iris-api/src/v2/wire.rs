use super::{
    Capability, Generation, Id, Role, WireU64,
    enhance::{AnnotationEdit, Chapter, EnhancementResource, OverlayWindow, SubtitleFormat},
    source::{PlaybackSnapshot, ResolvedMedia, SourceDescriptor, SourcePage},
    stream::{ManifestFormat, StreamContext},
};
use crate::{
    ChromeLayoutSpec, OverlayNode, PluginModal, SidebarPanel, SourceManageAction, StatusBadge,
    ToolbarButton, UiThemeSpec,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// T is the versioned completed-task result. Hosts serialize only results defined
/// by the submitted operation; guests deserialize typed structs from `task_result`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HostEvent<T> {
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
        host_version: String,
        role: Role,
        generation: Generation,
        capabilities: BTreeSet<Capability>,
        features: BTreeSet<String>,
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
    ModalSubmit {
        id: String,
        values: BTreeMap<String, String>,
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
    Shutdown,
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
pub enum HostCommand {
    TogglePlayback,
    SeekRelative {
        seconds: f64,
    },
    SeekAbsolute {
        seconds: f64,
    },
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
    SelectAudioTrack {
        id: Option<i64>,
    },
    ToggleSubtitles,
    SetSubtitleDelay {
        seconds: f64,
    },
    CycleAspect,
    TakeScreenshot,
    ToggleFullscreen,
    ActivatePreset {
        id: String,
    },
    ShowToast {
        message: String,
    },
    SetSidebar {
        panel: Option<Box<SidebarPanel>>,
    },
    SetStatus {
        badge: Option<Box<StatusBadge>>,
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
        chrome: Option<ChromeLayoutSpec>,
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
    /// A resolution always answers a live host request. Opening an unsolicited
    /// remote URI cannot be disguised as a source response.
    ResolveStream {
        request_id: Id,
        media: Box<ResolvedMedia>,
    },
    SourceError {
        request_id: Id,
        message: String,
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
        #[serde(default)]
        skip: Vec<super::enhance::SkipRange>,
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
                grants.contains(&Capability::UiModal)
                    && (grants.contains(&Capability::NetHttp)
                        || grants.contains(&Capability::NetWs)
                        || grants.contains(&Capability::NetTcp))
            }
            Self::ResolveStream { .. }
            | Self::SourceError { .. }
            | Self::UpdateStreamContext { .. }
            | Self::UpdateManifest { .. } => {
                grants.contains(&Capability::MediaSource)
                    || grants.contains(&Capability::UrlResolver)
            }
            Self::TogglePlayback
            | Self::SeekRelative { .. }
            | Self::SeekAbsolute { .. }
            | Self::SetSpeed { .. }
            | Self::SetVolume { .. }
            | Self::ToggleMute
            | Self::OpenNext
            | Self::OpenPrevious
            | Self::ToggleFavorite
            | Self::SetAbLoop { .. }
            | Self::ClearAbLoop
            | Self::SelectSubtitleTrack { .. }
            | Self::SelectAudioTrack { .. }
            | Self::ToggleSubtitles
            | Self::SetSubtitleDelay { .. }
            | Self::CycleAspect
            | Self::TakeScreenshot
            | Self::ToggleFullscreen
            | Self::ActivatePreset { .. } => grants.contains(&Capability::ControlPlayback),
            Self::ShowToast { .. } => grants.contains(&Capability::Notifications),
            Self::SetSidebar { .. } => grants.contains(&Capability::UiSidebar),
            Self::SetStatus { .. } => grants.contains(&Capability::UiStatus),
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
            | Self::ProvideSourcePage { .. } => grants.contains(&Capability::MediaSource),
            Self::AttachSubtitle { .. }
            | Self::AttachAudioTrack { .. }
            | Self::SetMonitorLut { .. }
            | Self::SetTimelineMeta { .. } => grants.contains(&Capability::MediaEnhance),
            Self::EditAnnotation { .. } | Self::ReadAnnotation { .. } => {
                grants.contains(&Capability::Annotations)
            }
            Self::Log { .. } => true,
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
            Self::UpdateStreamContext { context, .. } => out.push(context.blob),
            Self::UpdateManifest { document, .. } => out.push(*document),
            Self::SetTimedOverlay { cues, .. } | Self::AppendTimedCues { cues, .. } => {
                out.push(*cues)
            }
            Self::TogglePlayback
            | Self::SeekRelative { .. }
            | Self::SeekAbsolute { .. }
            | Self::SetSpeed { .. }
            | Self::SetVolume { .. }
            | Self::ToggleMute
            | Self::OpenNext
            | Self::OpenPrevious
            | Self::ToggleFavorite
            | Self::SetAbLoop { .. }
            | Self::ClearAbLoop
            | Self::SelectSubtitleTrack { .. }
            | Self::SelectAudioTrack { .. }
            | Self::ToggleSubtitles
            | Self::SetSubtitleDelay { .. }
            | Self::CycleAspect
            | Self::TakeScreenshot
            | Self::ToggleFullscreen
            | Self::ActivatePreset { .. }
            | Self::ShowToast { .. }
            | Self::SetSidebar { .. }
            | Self::SetStatus { .. }
            | Self::SetOverlay { .. }
            | Self::SetToolbar { .. }
            | Self::OpenModal { .. }
            | Self::CloseModal { .. }
            | Self::SetTheme { .. }
            | Self::SetSources { .. }
            | Self::RefreshSource { .. }
            | Self::ProvideSourcePage { .. }
            | Self::SourceError { .. }
            | Self::AttachSubtitle { .. }
            | Self::AttachAudioTrack { .. }
            | Self::SetMonitorLut { .. }
            | Self::SetTimelineMeta { .. }
            | Self::ClearTimedOverlay { .. }
            | Self::EditAnnotation { .. }
            | Self::ReadAnnotation { .. }
            | Self::RequestOrigin { .. }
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
    fn host_command_authorization_handles_ws_origin_and_url_resolver() {
        let req_origin = HostCommand::RequestOrigin {
            request_id: Id(1),
            origin: "wss://stream.example".into(),
        };
        assert!(!req_origin.authorized(&BTreeSet::from([Capability::UiModal])));
        assert!(!req_origin.authorized(&BTreeSet::from([Capability::NetWs])));
        assert!(!req_origin.authorized(&BTreeSet::from([Capability::NetTcp])));
        assert!(req_origin.authorized(&BTreeSet::from([Capability::UiModal, Capability::NetHttp])));
        assert!(req_origin.authorized(&BTreeSet::from([Capability::UiModal, Capability::NetWs])));
        assert!(req_origin.authorized(&BTreeSet::from([Capability::UiModal, Capability::NetTcp])));

        let err_cmd = HostCommand::SourceError {
            request_id: Id(2),
            message: "failed".into(),
        };
        assert!(err_cmd.authorized(&BTreeSet::from([Capability::MediaSource])));
        assert!(err_cmd.authorized(&BTreeSet::from([Capability::UrlResolver])));
        assert!(!err_cmd.authorized(&BTreeSet::from([Capability::UiModal])));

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
            HostCommand::SelectSubtitleTrack { id: Some(2) },
            HostCommand::SelectAudioTrack { id: None },
            HostCommand::ToggleSubtitles,
            HostCommand::SetSubtitleDelay { seconds: -0.5 },
            HostCommand::CycleAspect,
            HostCommand::TakeScreenshot,
            HostCommand::ToggleFullscreen,
            HostCommand::ActivatePreset {
                id: "review".into(),
            },
        ] {
            assert!(cmd.authorized(&playback_grant), "{cmd:?} should authorize");
            assert!(!cmd.authorized(&denied_grant), "{cmd:?} should deny");
            assert!(cmd.blobs().is_empty());
        }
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
}
