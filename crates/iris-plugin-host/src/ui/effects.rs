//! Typed [`WindowAction`] classification and ownership-complete [`ReadyEffect`] handles
//! surfaced by [`super::WindowSession`].
use super::{Event, PollReport};
use crate::{
    actor::Update, enhancement::Attachment, hub::Binding, ledger::Reservation, lut::MonitorLut,
    overlay::OverlayFrame,
};
use iris_api::v2::{
    AspectMode as ApiAspectMode, AudioChannelsMode as ApiAudioChannelsMode,
    AudioEqPreset as ApiAudioEqPreset, DeinterlaceMode as ApiDeinterlaceMode, ErrorCode,
    Generation, HostCommand, QueueOrder as ApiQueueOrder, SidebarTab as ApiSidebarTab,
    enhance::{HeatRange, SkipRange},
    source::PlaylistEntry,
};
use iris_core::{
    catalog::{QueueOrder, SidebarMode},
    player::{AspectMode, Chapter, Command as PlayerCommand, ExternalTrack, MonitorLutFilter},
    settings::{AudioChannelsMode, AudioEqPreset, DeinterlaceMode},
    store::AnnotationSnapshot,
};
use std::{sync::Arc, time::Duration};

pub const POLL_NOTICE_LIMIT: usize = 16;
pub const POLL_ACTION_LIMIT: usize = 32;
pub const POLL_EFFECT_LIMIT: usize = 16;
pub const REMOTE_THUMB_SCRATCH_BYTES: u64 = 4 << 20;
pub const REMOTE_THUMB_LEASE_BYTES: u64 = 128 << 10;

/// Opaque enhancement command handle retaining the decoded `Update` and `Blob`
/// reservations until [`super::WindowSession::execute_enhancement`] runs.
pub struct EnhancementRequest {
    pub(super) binding: Arc<Binding>,
    pub(super) update: Arc<Update>,
    pub(super) index: usize,
}

impl EnhancementRequest {
    pub(super) fn command(&self) -> &HostCommand {
        &self.update.commands[self.index]
    }
}

/// Application-facing typed plugin action surfaced by [`super::WindowSession::poll`].
pub enum ActionKind {
    CheckDependency {
        request_id: iris_api::v2::Id,
        dependency: String,
    },
    DeliverText {
        request_id: iris_api::v2::Id,
        dependency: String,
        text: String,
    },
    ResolveDelivery {
        delivery_id: iris_api::v2::Id,
        outcome: iris_api::v2::DeliveryOutcome,
    },
    Player(PlayerCommand),
    StopPlayback,
    StepQueue {
        delta: isize,
    },
    ToggleFavorite,
    CycleAspect,
    TakeScreenshot {
        allow_clipboard: bool,
    },
    ToggleFullscreen,
    SetPortraitWindow {
        enabled: bool,
    },
    SetAlwaysOnTop {
        enabled: bool,
    },
    QueueRemove {
        revision: u64,
        index: u32,
    },
    QueueClear,
    QueuePlayIndex {
        revision: u64,
        index: u32,
    },
    SetQueueOrder {
        order: QueueOrder,
    },
    OpenSourceEntry {
        start: Option<iris_api::v2::source::PlaybackStart>,
        source_id: String,
        entry_id: String,
        variant: Option<String>,
        title: Option<String>,
    },
    OpenSourceFolder {
        source_id: String,
        folder_id: Option<String>,
    },
    QueueAdd {
        items: Vec<PlaylistEntry>,
        play_next: bool,
    },
    SwitchVariant {
        variant_id: String,
    },
    ShowToast {
        message: String,
    },
    ShowOsd {
        message: String,
    },
    FocusSidebar {
        open: Option<bool>,
        mode: Option<SidebarMode>,
    },
    CopyToClipboard {
        text: String,
    },
    ActivatePreset {
        active: bool,
    },
    RefreshSource {
        source_id: String,
    },
    Enhancement(EnhancementRequest),
}

/// Identity carried back to the sender of a host-mediated action. A pending
/// delivery must not keep a dismissed form alive or retain its input fields.
pub struct ActionOrigin {
    pub binding: Arc<Binding>,
    pub(super) submission: Option<std::sync::Weak<()>>,
}

impl From<Arc<Binding>> for ActionOrigin {
    fn from(binding: Arc<Binding>) -> Self {
        Self {
            binding,
            submission: None,
        }
    }
}

impl ActionOrigin {
    pub fn is_modal_reply(&self) -> bool {
        self.submission.is_some()
    }
}

/// Scoped action bound to a live plugin installation and window [`Generation`].
pub struct WindowAction {
    plugin_id: String,
    owner: String,
    generation: Generation,
    window_scoped: bool,
    seek_tolerant: bool,
    pub origin: ActionOrigin,
    pub rule_id: Option<String>,
    pub kind: ActionKind,
}

impl WindowAction {
    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn content_digest(&self) -> [u8; 32] {
        self.origin.binding.installed.digest
    }

    pub fn auto_rules(&self) -> &[iris_api::v2::AutoRuleSpec] {
        &self.origin.binding.manifest.auto_rules
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    pub fn is_live(&self, current: Generation) -> bool {
        if !self.origin.binding.is_live() {
            return false;
        }
        if !self.window_scoped {
            return true;
        }
        if self.seek_tolerant {
            self.generation.media == current.media && self.generation.context == current.context
        } else {
            self.generation == current
        }
    }
}

fn map_aspect_mode(mode: ApiAspectMode) -> AspectMode {
    match mode {
        ApiAspectMode::Original => AspectMode::Original,
        ApiAspectMode::Ratio16x9 => AspectMode::Ratio16x9,
        ApiAspectMode::Ratio4x3 => AspectMode::Ratio4x3,
        ApiAspectMode::Ratio21x9 => AspectMode::Ratio21x9,
        ApiAspectMode::FillCrop => AspectMode::FillCrop,
    }
}

fn map_audio_eq_preset(preset: ApiAudioEqPreset) -> AudioEqPreset {
    match preset {
        ApiAudioEqPreset::Flat => AudioEqPreset::Flat,
        ApiAudioEqPreset::Voice => AudioEqPreset::Voice,
        ApiAudioEqPreset::BassBoost => AudioEqPreset::BassBoost,
        ApiAudioEqPreset::Cinema => AudioEqPreset::Cinema,
        ApiAudioEqPreset::LateNight => AudioEqPreset::LateNight,
    }
}

fn map_audio_channels(mode: ApiAudioChannelsMode) -> AudioChannelsMode {
    match mode {
        ApiAudioChannelsMode::AutoSafe => AudioChannelsMode::AutoSafe,
        ApiAudioChannelsMode::Stereo => AudioChannelsMode::Stereo,
        ApiAudioChannelsMode::Mono => AudioChannelsMode::Mono,
    }
}

fn map_deinterlace_mode(mode: ApiDeinterlaceMode) -> DeinterlaceMode {
    match mode {
        ApiDeinterlaceMode::Auto => DeinterlaceMode::Auto,
        ApiDeinterlaceMode::Yes => DeinterlaceMode::Yes,
        ApiDeinterlaceMode::No => DeinterlaceMode::No,
    }
}

fn map_queue_order(order: ApiQueueOrder) -> QueueOrder {
    match order {
        ApiQueueOrder::Sequential => QueueOrder::Sequential,
        ApiQueueOrder::RepeatAll => QueueOrder::RepeatAll,
        ApiQueueOrder::Shuffle => QueueOrder::Shuffle,
    }
}

fn map_sidebar_tab(tab: ApiSidebarTab) -> SidebarMode {
    match tab {
        ApiSidebarTab::Browse => SidebarMode::Browse,
        ApiSidebarTab::Playlist => SidebarMode::Playlist,
    }
}

pub(super) fn classify_command(
    binding: &Arc<Binding>,
    update: &Arc<Update>,
    index: usize,
) -> Option<WindowAction> {
    let expanded;
    let (command, rule_id) = match &update.commands[index] {
        HostCommand::ApplyAutoRule { rule_id, value } => {
            expanded = value.command();
            (&expanded, Some(rule_id.clone()))
        }
        command => (command, None),
    };
    let kind = match command {
        HostCommand::OpenDockPanel { .. }
        | HostCommand::SetDockPanel { .. }
        | HostCommand::CloseDockPanel { .. }
        | HostCommand::WriteTextArea { .. }
        | HostCommand::ResolveTextAreaSubmit { .. }
        | HostCommand::ComponentResult { .. }
        | HostCommand::ComponentState { .. } => return None,
        HostCommand::ApplyAutoRule { .. } => unreachable!("AutoRuleValue cannot nest"),
        HostCommand::TogglePlayback => ActionKind::Player(PlayerCommand::TogglePlayback),
        HostCommand::SetPaused { paused } => ActionKind::Player(PlayerCommand::SetPaused(*paused)),
        HostCommand::StopPlayback => ActionKind::StopPlayback,
        HostCommand::SeekRelative { seconds } => {
            ActionKind::Player(PlayerCommand::SeekRelative(*seconds))
        }
        HostCommand::SeekAbsolute { seconds } => {
            ActionKind::Player(PlayerCommand::SeekAbsolute(*seconds))
        }
        HostCommand::SeekPercent { percent } => {
            ActionKind::Player(PlayerCommand::SeekPercent(*percent))
        }
        HostCommand::FrameStep => ActionKind::Player(PlayerCommand::FrameStep),
        HostCommand::FrameBackStep => ActionKind::Player(PlayerCommand::FrameBackStep),
        HostCommand::NextChapter => ActionKind::Player(PlayerCommand::NextChapter),
        HostCommand::PrevChapter => ActionKind::Player(PlayerCommand::PrevChapter),
        HostCommand::SelectChapter { index } => {
            ActionKind::Player(PlayerCommand::SelectChapter(*index as usize))
        }
        HostCommand::SubSeekPrev => ActionKind::Player(PlayerCommand::SubSeekPrev),
        HostCommand::SubSeekNext => ActionKind::Player(PlayerCommand::SubSeekNext),
        HostCommand::SetSpeed { speed } => ActionKind::Player(PlayerCommand::SetSpeed(*speed)),
        HostCommand::SetVolume { volume } => ActionKind::Player(PlayerCommand::SetVolume(*volume)),
        HostCommand::ToggleMute => ActionKind::Player(PlayerCommand::ToggleMute),
        HostCommand::SetAbLoop { start, end } => ActionKind::Player(PlayerCommand::SetAbLoop {
            start: *start,
            end: *end,
        }),
        HostCommand::ClearAbLoop => ActionKind::Player(PlayerCommand::ClearAbLoop),
        HostCommand::SelectSubtitleTrack { id } => {
            ActionKind::Player(PlayerCommand::SelectSubtitle(*id))
        }
        HostCommand::SelectSecondarySubtitleTrack { id } => {
            ActionKind::Player(PlayerCommand::SelectSecondarySubtitle(*id))
        }
        HostCommand::SelectAudioTrack { id } => ActionKind::Player(PlayerCommand::SelectAudio(*id)),
        HostCommand::ToggleSubtitles => ActionKind::Player(PlayerCommand::ToggleSubtitles),
        HostCommand::ToggleSecondarySubtitles => {
            ActionKind::Player(PlayerCommand::ToggleSecondarySubtitles)
        }
        HostCommand::SetSubtitleDelay { seconds } => {
            ActionKind::Player(PlayerCommand::SetSubDelay(*seconds))
        }
        HostCommand::SetSubtitlePosition { pos } => {
            ActionKind::Player(PlayerCommand::SetSubPos(*pos))
        }
        HostCommand::SetAudioDelay { seconds } => {
            ActionKind::Player(PlayerCommand::SetAudioDelay(*seconds))
        }
        HostCommand::SetAudioEqPreset { preset } => ActionKind::Player(
            PlayerCommand::SetAudioEqPreset(map_audio_eq_preset(*preset)),
        ),
        HostCommand::SetAudioChannels { channels } => ActionKind::Player(
            PlayerCommand::SetAudioChannels(map_audio_channels(*channels)),
        ),
        HostCommand::SetLoop { enabled } => ActionKind::Player(PlayerCommand::SetLoop(*enabled)),
        HostCommand::CycleAspect => ActionKind::CycleAspect,
        HostCommand::SetAspect { mode } => {
            ActionKind::Player(PlayerCommand::SetAspect(map_aspect_mode(*mode)))
        }
        HostCommand::RotateMedia { delta_deg } => {
            ActionKind::Player(PlayerCommand::RotateMedia(i64::from(*delta_deg)))
        }
        HostCommand::ToggleHFlip => ActionKind::Player(PlayerCommand::ToggleHFlip),
        HostCommand::ToggleVFlip => ActionKind::Player(PlayerCommand::ToggleVFlip),
        HostCommand::SetVideoEq {
            brightness,
            contrast,
            saturation,
            gamma,
        } => ActionKind::Player(PlayerCommand::SetVideoEq {
            brightness: i64::from(*brightness),
            contrast: i64::from(*contrast),
            saturation: i64::from(*saturation),
            gamma: i64::from(*gamma),
        }),
        HostCommand::ResetVideoEq => ActionKind::Player(PlayerCommand::ResetVideoEq),
        HostCommand::SetDeinterlace { mode } => {
            ActionKind::Player(PlayerCommand::SetDeinterlace(map_deinterlace_mode(*mode)))
        }
        // Background playback control may save a frame, but cannot write to
        // the clipboard through the player's automatic screenshot copy.
        HostCommand::TakeScreenshot => ActionKind::TakeScreenshot {
            allow_clipboard: update.user_initiated,
        },
        HostCommand::ToggleFullscreen => ActionKind::ToggleFullscreen,
        HostCommand::SetPortraitWindow { enabled } => {
            if !update.user_initiated {
                return None;
            }
            ActionKind::SetPortraitWindow { enabled: *enabled }
        }
        HostCommand::SetAlwaysOnTop { enabled } => ActionKind::SetAlwaysOnTop { enabled: *enabled },
        HostCommand::OpenNext => ActionKind::StepQueue { delta: 1 },
        HostCommand::OpenPrevious => ActionKind::StepQueue { delta: -1 },
        HostCommand::ToggleFavorite => ActionKind::ToggleFavorite,
        HostCommand::QueueRemove { index } => ActionKind::QueueRemove {
            revision: update.queue_revision?,
            index: *index,
        },
        HostCommand::QueueClear => ActionKind::QueueClear,
        HostCommand::QueuePlayIndex { index } => ActionKind::QueuePlayIndex {
            revision: update.queue_revision?,
            index: *index,
        },
        HostCommand::SetQueueOrder { order } => ActionKind::SetQueueOrder {
            order: map_queue_order(*order),
        },
        HostCommand::OpenSourceEntry {
            start,
            source_id,
            entry_id,
            variant,
            title,
        } => ActionKind::OpenSourceEntry {
            start: *start,
            source_id: source_id.clone(),
            entry_id: entry_id.clone(),
            variant: variant.clone(),
            title: title.clone(),
        },
        HostCommand::OpenSourceFolder {
            source_id,
            folder_id,
        } => ActionKind::OpenSourceFolder {
            source_id: source_id.clone(),
            folder_id: folder_id.clone(),
        },
        HostCommand::QueueAdd { items, play_next } => ActionKind::QueueAdd {
            items: items.clone(),
            play_next: *play_next,
        },
        HostCommand::SwitchVariant { variant_id } => ActionKind::SwitchVariant {
            variant_id: variant_id.clone(),
        },
        HostCommand::ShowToast { message } => ActionKind::ShowToast {
            message: message.clone(),
        },
        HostCommand::ShowOsd { message } => ActionKind::ShowOsd {
            message: message.clone(),
        },
        HostCommand::FocusSidebar { open, mode } => ActionKind::FocusSidebar {
            open: *open,
            mode: mode.map(map_sidebar_tab),
        },
        HostCommand::CheckDependency {
            request_id,
            dependency,
        } => ActionKind::CheckDependency {
            request_id: *request_id,
            dependency: dependency.clone(),
        },
        HostCommand::DeliverText {
            request_id,
            dependency,
            text,
        } => {
            if !update.user_initiated {
                return None;
            }
            ActionKind::DeliverText {
                request_id: *request_id,
                dependency: dependency.clone(),
                text: text.clone(),
            }
        }
        HostCommand::ResolveDelivery {
            delivery_id,
            outcome,
        } => ActionKind::ResolveDelivery {
            delivery_id: *delivery_id,
            outcome: *outcome,
        },
        HostCommand::CopyToClipboard { text } => {
            if !update.user_initiated {
                return None;
            }
            ActionKind::CopyToClipboard { text: text.clone() }
        }
        HostCommand::ActivatePreset { active } => {
            if !update.user_initiated {
                return None;
            }
            ActionKind::ActivatePreset { active: *active }
        }
        HostCommand::RefreshSource { source_id } => ActionKind::RefreshSource {
            source_id: source_id.clone(),
        },
        HostCommand::SetTimelineMeta { .. }
        | HostCommand::SetMonitorLut { .. }
        | HostCommand::AttachSubtitle { .. }
        | HostCommand::AttachAudioTrack { .. }
        | HostCommand::SetTimedText { .. }
        | HostCommand::SetTimedOverlay { .. }
        | HostCommand::AppendTimedCues { .. }
        | HostCommand::ClearTimedOverlay { .. }
        | HostCommand::UpdateManifest { .. }
        | HostCommand::UpdateStreamContext { .. }
        | HostCommand::EditAnnotation { .. }
        | HostCommand::ReadAnnotation { .. }
        | HostCommand::SubmitTranslatedSubtitle { .. } => {
            ActionKind::Enhancement(EnhancementRequest {
                binding: binding.clone(),
                update: update.clone(),
                index,
            })
        }
        // Applied to UI slots by `Slots::apply` before this is consulted.
        HostCommand::CollectionBatch { .. }
        | HostCommand::CollectionChanged { .. }
        | HostCommand::CollectionError { .. }
        | HostCommand::ContentResult { .. }
        | HostCommand::SetSidebar { .. }
        | HostCommand::SetStatuses { .. }
        | HostCommand::SetOverlay { .. }
        | HostCommand::SetToolbar { .. }
        | HostCommand::OpenModal { .. }
        | HostCommand::CloseModal { .. }
        | HostCommand::SetTheme { .. }
        | HostCommand::SetPreset { .. }
        | HostCommand::SetWorkbenchRegion { .. } => return None,
        // Consumed by the runtime / hub (catalog, stream requests, consent, logging).
        HostCommand::SetSources { .. }
        | HostCommand::PublishSourceSummaries { .. }
        | HostCommand::ExecuteScopedSubtitleTransfer { .. }
        | HostCommand::ProvideSourcePage { .. }
        | HostCommand::PreloadVideos { .. }
        | HostCommand::PredecodeVideo { .. }
        | HostCommand::ResolveStream { .. }
        | HostCommand::SourceError { .. }
        | HostCommand::RequestOrigin { .. }
        | HostCommand::Log { .. } => return None,
    };
    let seek_tolerant = crate::scope::media_update(&update.commands[index]);
    Some(WindowAction {
        plugin_id: binding.installed.plugin_id.clone(),
        owner: binding.installed.installation_id.clone(),
        generation: update.generation,
        window_scoped: update.window.is_some(),
        seek_tolerant,
        rule_id,
        origin: ActionOrigin {
            binding: binding.clone(),
            submission: update.modal_submission().cloned(),
        },
        kind,
    })
}

/// Ownership-preserving handle for plugin timeline chapters, heat, and skip ranges.
pub struct TimelineLease {
    pub(super) binding: Arc<Binding>,
    pub(super) update: Arc<Update>,
    pub(super) index: usize,
}

impl TimelineLease {
    pub fn owner(&self) -> &str {
        &self.binding.installed.installation_id
    }

    pub fn plugin_id(&self) -> &str {
        &self.binding.installed.plugin_id
    }

    pub fn is_live(&self) -> bool {
        self.binding.is_live() && !self.update.is_cancelled()
    }

    pub fn chapters(&self) -> Vec<Chapter> {
        match &self.update.commands[self.index] {
            HostCommand::SetTimelineMeta { chapters, .. } => chapters
                .iter()
                .map(|c| Chapter {
                    time: c.start_ms.0 as f64 / 1000.,
                    title: c.title.clone(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn activity(&self) -> &[iris_api::v2::enhance::ActivitySample] {
        match &self.update.commands[self.index] {
            HostCommand::SetTimelineMeta { activity, .. } if self.is_live() => activity,
            _ => &[],
        }
    }

    pub fn ranges(&self) -> Option<(&[HeatRange], &[SkipRange])> {
        if !self.is_live() {
            return None;
        }
        match &self.update.commands[self.index] {
            HostCommand::SetTimelineMeta { heat, skip, .. } => Some((heat, skip)),
            _ => None,
        }
    }
}

/// Ownership-preserving handle for a prepared subtitle or audio attachment.
/// Dropping without applying unregisters the loopback route and frees `Ledger` quotas.
pub struct ReadyAttachment {
    pub(super) track: Arc<Attachment>,
    pub(super) _worker_lease: Reservation,
}

impl ReadyAttachment {
    pub fn into_external_track(self) -> Arc<dyn ExternalTrack> {
        self.track
    }
}

/// Ownership-preserving handle for a validated `.cube` monitor LUT artifact.
/// Dropping without applying releases the `Artifact` and schedules temp-file cleanup.
pub struct ReadyMonitorLut {
    pub(super) owner: String,
    pub(super) lut: Arc<MonitorLut>,
    pub(super) _worker_lease: Reservation,
}

impl ReadyMonitorLut {
    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn into_filter(self) -> (String, Arc<dyn MonitorLutFilter>) {
        (self.owner, self.lut)
    }
}

/// Ownership-preserving handle for a completed timed-overlay bank mutation.
pub struct ReadyOverlayUpdate {
    pub(super) _worker_lease: Reservation,
}

/// Ownership-preserving handle for a completed `StreamSession` manifest/context update.
pub struct ReadyStreamUpdate {
    pub plugin_id: String,
    pub(super) _worker_lease: Reservation,
}

/// Ownership-preserving handle for a completed plugin annotation read/edit transaction.
pub struct ReadyAnnotations {
    pub plugin_id: String,
    pub snapshot: Option<AnnotationSnapshot>,
    pub event: Event,
    pub(super) _worker_lease: Reservation,
}

/// Ownership-complete background/immediate effect surfaced by [`super::WindowSession`].
/// Never degrades capabilities into raw file paths or raw URL strings.
pub enum ReadyEffect {
    Timeline(TimelineLease),
    Attachment(ReadyAttachment),
    MonitorLut(ReadyMonitorLut),
    ClearMonitorLut { owner: String },
    TimedOverlay(ReadyOverlayUpdate),
    TimedTextChanged,
    StreamUpdated(ReadyStreamUpdate),
    Annotations(Box<ReadyAnnotations>),
    Failed { plugin_id: String, code: ErrorCode },
}

/// Decoded remote thumbnail paired with its `HostBytes` cache reservation (`None` images
/// release the reservation immediately upon construction).
pub struct RetainedThumbnail<T> {
    pub image: Option<T>,
    _lease: Option<Reservation>,
}

impl<T> RetainedThumbnail<T> {
    pub(crate) fn new(image: Option<T>, lease: Reservation) -> Self {
        let lease = image.is_some().then_some(lease);
        Self {
            image,
            _lease: lease,
        }
    }
}

/// Synchronous result of [`super::WindowSession::execute_enhancement`].
pub enum EnhancementOutcome {
    Queued,
    Immediate(ReadyEffect),
    Noop,
    Rejected {
        code: ErrorCode,
        superseded: bool,
        report: PollReport,
    },
}

/// Summary of revoked dead-plugin enhancements returned by [`super::WindowSession::reconcile_enhancements`].
#[derive(Default)]
pub struct RevokedEnhancements {
    pub revoked_owners: Vec<String>,
    pub clear_timeline: bool,
    pub clear_lut: bool,
}

/// Outcome of advancing timed overlays in [`super::WindowSession::step_overlay_frame`].
pub enum OverlayStep {
    Empty,
    Busy {
        retry_after: Option<Duration>,
    },
    Updated {
        frame: Option<Arc<OverlayFrame>>,
        reports: Vec<PollReport>,
    },
}

pub(super) fn is_superseded_error(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::StaleHandle | ErrorCode::Cancelled | ErrorCode::OutOfWindow
    )
}
