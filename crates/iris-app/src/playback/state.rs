//! Single authoritative playback domain state (`PlaybackOrchestrator` / `PlaybackController`),
//! generation-bound `PendingSubtitles`, GPU reset recovery predicate, and sleep/NowPlaying targets.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use futures::channel::mpsc::UnboundedReceiver;
use iris_core::library::{self, Kind};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::ownership::{
    AutomationOutcome, AutomationOwner, ControlledStateKey, SessionOwnership,
};
use iris_core::player::{
    AudioDevice, Command, MediaStats, PlaybackState, Session, SessionUpdate, SubtitleSlot,
    TrackKind, TransportEffect,
};
use iris_core::settings::{HoldSpeedBoostRate, MAX_SPEED, MIN_SPEED};

use super::ports::{NowPlayingSnapshot, SessionPort};
use super::shutdown::VideoAttachSlot;
use super::speed_boost::{SpeedBoostTrigger, TemporarySpeedBoost};
use super::view::{PlaybackView, ReadableSubtitleTrack};

pub const STATS_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
pub const NOW_PLAYING_MIN_INTERVAL: Duration = Duration::from_secs(2);
pub const VOLUME_ANNOUNCE_WINDOW: Duration = Duration::from_secs(1);

struct PendingAutomation {
    id: u64,
    active: AutomationOwner,
    challenger: AutomationOwner,
    command: Command,
}

#[derive(Default)]
struct AutomationRequests {
    sequence: u64,
    conflicts: BTreeMap<ControlledStateKey, PendingAutomation>,
    // Staged speed ownership is visible to arbitration only. The active
    // owner and preference stay unchanged until the player accepts the speed.
    held_speed: Option<(f64, SessionOwnership)>,
}

const SPEED: ControlledStateKey = ControlledStateKey::PlaybackSpeed;

impl AutomationRequests {
    fn invalidate_replaced_owner(&mut self, key: ControlledStateKey, next: &SessionOwnership) {
        if self
            .conflicts
            .get(&key)
            .is_some_and(|p| next.active_owner(key) != Some(&p.active))
        {
            self.conflicts.remove(&key);
        }
    }

    fn candidate(&self, current: &SessionOwnership, key: ControlledStateKey) -> SessionOwnership {
        let mut next = current.clone();
        if key == SPEED
            && let Some((_, staged)) = &self.held_speed
        {
            next.commit_key_from(SPEED, staged);
        }
        next
    }
}

pub struct AutomationContext<'a> {
    // Actions and stream replies can arrive in the same plugin poll. Borrow the
    // orchestrator's claim so each reply sees all accepted commands before it.
    pub(crate) playback_claim: &'a mut PlaybackClaimState,
    ownership: &'a mut SessionOwnership,
    boost: &'a TemporarySpeedBoost,
    baseline: &'a mut Option<f64>,
    requests: &'a mut AutomationRequests,
    folder_playback: &'a mut Option<super::folder_skip::FolderPlayback>,
    eof_advance_guard: &'a mut EofAdvanceGuard,
}

impl AutomationContext<'_> {
    pub(crate) fn on_transport_executed(&mut self, forward_frame: bool, effect: TransportEffect) {
        if forward_frame && effect == TransportEffect::Step {
            self.eof_advance_guard.arm_frame_step();
        }
        if matches!(effect, TransportEffect::Seek | TransportEffect::Step)
            && let Some(active) = self.folder_playback.as_mut()
        {
            active.interrupt();
        }
    }

    pub(crate) fn conflict_id(&self, key: ControlledStateKey) -> u64 {
        self.requests.conflicts[&key].id
    }

    pub(crate) fn apply<S: SessionPort>(
        &mut self,
        session: &mut S,
        owner: AutomationOwner,
        key: ControlledStateKey,
        command: Command,
    ) -> (AutomationOutcome, Result<()>) {
        let mut candidate = self.requests.candidate(self.ownership, key);
        let outcome = candidate.request_automation(key, owner);
        match &outcome {
            AutomationOutcome::ConflictPending {
                active_owner,
                challenger,
            } => {
                self.requests.sequence = self
                    .requests
                    .sequence
                    .checked_add(1)
                    .expect("automation request id exhausted");
                self.requests.conflicts.insert(
                    key,
                    PendingAutomation {
                        id: self.requests.sequence,
                        active: active_owner.clone(),
                        challenger: challenger.clone(),
                        command,
                    },
                );
            }
            AutomationOutcome::Applied => {
                return match self.commit(session, key, candidate, command) {
                    Ok(status) => (status, Ok(())),
                    Err(err) => (AutomationOutcome::Failed, Err(err)),
                };
            }
            _ => {}
        }
        (outcome, Ok(()))
    }

    fn commit<S: SessionPort>(
        &mut self,
        session: &mut S,
        key: ControlledStateKey,
        candidate: SessionOwnership,
        command: Command,
    ) -> Result<AutomationOutcome> {
        if let Command::SetSpeed(speed) = command {
            if !speed.is_finite() {
                return Err(anyhow!("invalid automation speed"));
            }
            let speed = speed.clamp(MIN_SPEED, MAX_SPEED);
            if self.boost.is_active() {
                self.requests.invalidate_replaced_owner(key, &candidate);
                self.requests.held_speed = Some((speed, candidate));
                return Ok(AutomationOutcome::Deferred);
            }
            self.baseline.get_or_insert(session.state().speed);
            session.execute(Command::SetSpeed(speed))?;
        } else {
            session.execute(command)?;
        }
        self.requests.invalidate_replaced_owner(key, &candidate);
        *self.ownership = candidate;
        Ok(AutomationOutcome::Applied)
    }
}

/// Concrete window playback controller backed by [`iris_core::player::Session`].
pub type PlaybackController = PlaybackOrchestrator<Session>;

/// Tracks held speed-shortcut repeat state so a single tap nudges playback speed
/// by `±0.01×`, while holding the shortcut smoothly accelerates across
/// `[MIN_SPEED, MAX_SPEED]` regardless of OS key-repeat rate.
#[derive(Clone, Copy, Debug)]
pub(super) struct SpeedShortcutRamp {
    pub(super) direction: i8,
    pub(super) repeat_started_at: Option<Instant>,
    pub(super) last_event_at: Instant,
    pub(super) carry: f64,
    pub(super) target_speed: f64,
}

/// One external subtitle waiting for the current media load to settle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSubtitle {
    pub path: PathBuf,
    pub slot: SubtitleSlot,
}

/// Subtitle selections follow the load generation that owns them, including across folder scans.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingSubtitles {
    generation: u64,
    entries: Vec<PendingSubtitle>,
}

impl PendingSubtitles {
    pub fn add(&mut self, generation: u64, entries: Vec<PendingSubtitle>) {
        if self.generation == generation && !self.entries.is_empty() {
            self.entries.extend(entries);
        } else {
            self.generation = generation;
            self.entries = entries;
        }
    }

    pub fn take(&mut self, generation: u64) -> Vec<PendingSubtitle> {
        let entries = std::mem::take(&mut self.entries);
        if self.generation == generation {
            entries
        } else {
            Vec::new()
        }
    }

    pub fn advance(&mut self, from: u64, to: u64) {
        if self.generation == from && !self.entries.is_empty() {
            self.generation = to;
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Pure predicate deciding whether `Session::recover_unloaded_after_gpu_reset` should run
/// after the 120ms settle window following a native `VideoSurface` device reset.
pub const fn should_recover_after_gpu_reset(
    reset_gen: u64,
    current_gen: u64,
    kind: Option<Kind>,
    loaded: bool,
    restored_vid: bool,
) -> bool {
    if reset_gen != current_gen {
        return false;
    }
    match kind {
        Some(Kind::Photo) => true,
        Some(Kind::Video) if restored_vid && loaded => false,
        _ => true,
    }
}

// A forward frame step temporarily makes mpv report pause=no. It must
// neither take playback from a sibling nor invert a subsequent Play.
const fn running(state: &PlaybackState) -> bool {
    !state.paused && !state.ended && !state.seek_status.advancing_frame()
}

/// Pure predicate identifying active timed (`Video` / `Audio`) playback.
/// Still photos, unloaded/opening media, paused items, and EOF-settled items return `false`.
pub const fn is_actively_playing(kind: Option<Kind>, loaded: bool, state: &PlaybackState) -> bool {
    matches!(kind, Some(Kind::Video | Kind::Audio)) && loaded && running(state)
}

/// Pure target-state calculation for the platform display sleep preventer (`IOPMAssertion` / `SetThreadExecutionState`).
pub const fn should_prevent_display_sleep(
    kind: Option<Kind>,
    loaded: bool,
    state: &PlaybackState,
) -> bool {
    matches!(kind, Some(Kind::Video)) && loaded && running(state)
}

/// Computes the target Now Playing metadata snapshot for `session`, or `None` when idle/photo/unloaded.
pub fn compute_now_playing<S: SessionPort>(
    session: PlaybackView<'_, S>,
) -> Option<NowPlayingSnapshot> {
    match session.kind() {
        Some(kind @ (Kind::Video | Kind::Audio)) if session.is_loaded() => {
            let title = session.current_title().map(str::to_owned).or_else(|| {
                session
                    .current()
                    .and_then(Path::file_name)
                    .map(|name| name.to_string_lossy().into_owned())
            })?;
            Some(NowPlayingSnapshot {
                title,
                is_video: kind == Kind::Video,
            })
        }
        _ => None,
    }
}

/// Explicit state machine governing cross-window exclusive playback claims and
/// asynchronous mpv `SetPaused` acknowledgement fencing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackClaimState {
    /// No pending explicit unpause or sibling yield suppression.
    #[default]
    Active,
    /// An explicit unpause is pending. A sibling yield before its reply and
    /// matching observation must still send `SetPaused(true)`.
    UnpausePending,
    /// Timed playback or an in-flight timed media load was yielded to a sibling
    /// window, or an explicit pause is awaiting acknowledgement.
    Yielded {
        /// Load generation of an in-flight timed prepare/open that must stay paused
        /// once opened/loaded.
        load_generation: Option<u64>,
        /// Suppress stale unpause and load notifications until both the
        /// latest pause command and its matching property are confirmed.
        awaiting_pause_ack: bool,
    },
}

impl PlaybackClaimState {
    pub(super) const fn yielded_load_generation(self) -> Option<u64> {
        match self {
            Self::Yielded {
                load_generation, ..
            } => load_generation,
            Self::Active | Self::UnpausePending => None,
        }
    }

    pub(super) const fn is_awaiting_pause_ack(self) -> bool {
        matches!(
            self,
            Self::Yielded {
                awaiting_pause_ack: true,
                ..
            }
        )
    }

    pub(super) const fn is_unpause_pending(self) -> bool {
        matches!(self, Self::UnpausePending)
    }

    pub(crate) const fn is_effectively_paused(self, state: &PlaybackState) -> bool {
        if self.is_unpause_pending() {
            state.ended
        } else {
            self.is_awaiting_pause_ack() || !running(state)
        }
    }

    pub(crate) fn toggle_command(self, state: &PlaybackState) -> (Command, bool) {
        let target = !self.is_effectively_paused(state);
        let command = if self.is_awaiting_pause_ack()
            || self.is_unpause_pending()
            || state.seek_status.advancing_frame()
        {
            Command::SetPaused(target)
        } else {
            Command::TogglePlayback
        };
        (command, target)
    }

    /// Apply a successful command immediately. An old session snapshot may still
    /// precede both the command and the reply that replaces the playing stream.
    pub(crate) fn record_pause_intent<S: SessionPort>(
        &mut self,
        session: &S,
        paused: bool,
    ) -> bool {
        if !matches!(session.kind(), Some(Kind::Video | Kind::Audio)) || session.is_failed() {
            *self = Self::Active;
            return false;
        }
        let st = session.state();
        *self = if paused {
            let load_generation = self.yielded_load_generation();
            let awaiting_pause_ack = st.pause_receipt.is_some()
                || !st.paused
                || self.is_unpause_pending()
                || self.is_awaiting_pause_ack();
            if awaiting_pause_ack || load_generation.is_some() {
                Self::Yielded {
                    load_generation,
                    awaiting_pause_ack,
                }
            } else {
                Self::Active
            }
        } else if st.pause_receipt.is_some()
            || st.paused
            || st.ended
            || self.is_awaiting_pause_ack()
        {
            Self::UnpausePending
        } else {
            Self::Active
        };
        !paused
    }

    /// Clears `awaiting_pause_ack` once mpv reports `Paused(true)` while preserving any
    /// `load_generation` yield mark for an in-flight or not-yet-loaded timed file.
    pub(super) fn acknowledge_pause(&mut self) {
        if let Self::Yielded {
            load_generation,
            awaiting_pause_ack: true,
        } = *self
        {
            *self = match load_generation {
                Some(gen_id) => Self::Yielded {
                    load_generation: Some(gen_id),
                    awaiting_pause_ack: false,
                },
                None => Self::Active,
            };
        }
    }
}

/// An explicit selection or Previous may restore a consumed row only after
/// its own stream loads, while that exact history and queue are still current.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueReplay {
    pub(crate) revision: u64,
    pub(crate) index: usize,
    pub(crate) previous: bool,
}

/// A surface rejection changes the renderer of an existing photograph.
/// Only a user selection can change history, stream ownership or the album.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalOpenIntent {
    Select,
    Replay(QueueReplay),
    PhotoFallback,
}

impl LocalOpenIntent {
    pub(crate) fn replay(self) -> Option<QueueReplay> {
        match self {
            Self::Replay(target) => Some(target),
            Self::Select | Self::PhotoFallback => None,
        }
    }
}

/// External media load lifecycle and generation fencing owned outside [`Session`].
#[derive(Clone, Debug, Default)]
pub(super) struct MediaLoadState {
    pub(super) generation: u64,
    /// Generation of the currently committed (opened) media item; advances only on
    /// commit/stop so starting and cancelling a new load keeps `FolderPlayback` alive
    /// for the still-playing file.
    pub(super) committed_generation: u64,
    /// The preparation owns its intent until cancellation or admission.
    pub(super) pending_local: Option<(MediaUri, LocalOpenIntent)>,
    /// Failed preparation is a navigation anchor, never the playing identity.
    pub(super) failed_photo: Option<MediaUri>,
    pub(super) loading_visible: bool,
    pub(super) pending_photo_actual: bool,
}

/// Deferred OSD announcement latches awaiting mpv property confirmation events.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct DeferredOsdAnnouncements {
    pub(super) audio: bool,
    pub(super) sub: bool,
    pub(super) volume: Option<Instant>,
}

impl DeferredOsdAnnouncements {
    pub(super) fn clear(&mut self) {
        self.audio = false;
        self.sub = false;
        self.volume = None;
    }
}

/// Tracks user scrub-seek and forward frame-step interactions that must suppress
/// automatic EOF advance and folder-skip jumps until playback cleanly resumes or
/// absorbs the resulting EOF.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EofAdvanceGuard {
    /// Armed by timeline scrub/click (`seek_percent`) until playback settles before EOF
    /// or absorbs a single resulting `Ended(true)` without triggering auto-advance.
    scrub_seek_pending: bool,
    /// Armed by forward `frame_step` so stepping onto the final frame never auto-advances.
    frame_step_pending: bool,
}

impl EofAdvanceGuard {
    pub(super) fn reset(&mut self) {
        self.scrub_seek_pending = false;
        self.frame_step_pending = false;
    }

    pub(super) fn arm_scrub_seek(&mut self) {
        self.scrub_seek_pending = true;
    }

    pub(super) fn arm_frame_step(&mut self) {
        self.frame_step_pending = true;
    }

    pub(super) const fn is_active(&self) -> bool {
        self.scrub_seek_pending || self.frame_step_pending
    }

    pub(super) fn on_unpaused(&mut self) {
        self.frame_step_pending = false;
    }

    pub(super) fn on_playback_progress(
        &mut self,
        scrub_seeking: bool,
        paused: bool,
        ended: bool,
        saw_ended_now: bool,
        duration: f64,
        saw_position: Option<f64>,
    ) {
        if !scrub_seeking
            && !paused
            && !ended
            && !saw_ended_now
            && duration.is_finite()
            && duration > 0.0
            && saw_position.is_some_and(|p| p < (duration - 0.5).max(duration * 0.9))
        {
            self.scrub_seek_pending = false;
        }
    }

    pub(super) const fn suppresses_eof_auto_advance(
        &self,
        scrub_seeking: bool,
        was_paused: bool,
        paused: bool,
        seeked: bool,
    ) -> bool {
        scrub_seeking
            || self.scrub_seek_pending
            || self.frame_step_pending
            || (was_paused && (paused || seeked))
    }

    pub(super) fn on_eof_absorbed(&mut self, scrub_seeking: bool) {
        if !scrub_seeking {
            self.scrub_seek_pending = false;
        }
        self.frame_step_pending = false;
    }
}

/// Single authoritative owner of playback session state, `load_generation` fencing,
/// deferred external subtitles, stats and audio-device caches, track/volume OSD
/// announcement flags, and Now Playing throttle state.
pub struct PlaybackOrchestrator<S = Session> {
    pub(super) session: S,
    pub(super) surface_attached: bool,
    pub(super) load: MediaLoadState,
    pub(super) pending_subtitles: PendingSubtitles,
    pub(super) cached_stats: Option<MediaStats>,
    pub(super) last_stats_refresh: Instant,
    /// Last list from [`SessionEvent::AudioDevices`](iris_core::player::SessionEvent), so
    /// rendering never blocks on the mpv core.
    pub(super) audio_devices: Vec<AudioDevice>,
    pub(super) deferred_osd: DeferredOsdAnnouncements,
    pub(super) last_nonzero_volume: f64,
    pub(super) speed_ramp: Option<SpeedShortcutRamp>,
    pub(super) temp_speed_boost: TemporarySpeedBoost,
    pub(super) last_now_playing: Instant,
    pub(super) locale: UiLocale,
    pub(super) eof_advance_guard: EofAdvanceGuard,
    pub(super) folder_playback: Option<super::folder_skip::FolderPlayback>,
    pub(super) privacy_mode: bool,
    pub(super) subtitle_track_revisions: BTreeMap<i64, u64>,
    pub(super) subtitle_revision_seq: u64,
    pub(super) ownership: SessionOwnership,
    // Keep the baseline until explicit takeover. mpv may report the old override
    // for several ticks after restoration, including the last tick before shutdown.
    speed_before_automation: Option<f64>,
    requests: AutomationRequests,
    pub(super) playback_claim: PlaybackClaimState,
    /// A confirmed seek position is ready to persist on scrub release.
    pub(super) seek_progress_ready: bool,
    pub(super) pending_screenshot_clipboard: BTreeMap<u64, bool>,
}

impl PlaybackOrchestrator<Session> {
    pub fn frame_capture(&self) -> iris_core::player::FrameCapture {
        self.session.frame_capture()
    }

    /// Initializes a window-bound `PlaybackController` and extracts its single `SessionUpdate` stream.
    pub fn open_window(
        session: Session,
        now: Instant,
    ) -> Result<(Self, UnboundedReceiver<SessionUpdate>)> {
        let rx = session
            .events()
            .ok_or_else(|| anyhow!("session event receiver already taken"))?;
        Ok((Self::new(session, now), rx))
    }

    /// Issues a narrow one-shot [`VideoAttachSlot`] token for `crates/iris/src/video::attach`
    /// during window initialization without `iris-app` ever calling `render_handle()` or `video_recovery()`.
    pub fn take_video_attach_slot(&mut self) -> Option<VideoAttachSlot<'_>> {
        if self.surface_attached {
            return None;
        }
        self.surface_attached = true;
        Some(VideoAttachSlot::new(&self.session))
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub fn debug_mpv_property(&self, name: &str) -> Result<String> {
        self.session.debug_property(name)
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub fn debug_mpv_command(&self, args: &[&str]) -> Result<()> {
        self.session.debug_command(args)
    }
}

impl<S> PlaybackOrchestrator<S> {
    pub fn new(session: S, now: Instant) -> Self {
        Self {
            session,
            surface_attached: false,
            load: MediaLoadState::default(),
            pending_subtitles: PendingSubtitles::default(),
            cached_stats: None,
            last_stats_refresh: now,
            audio_devices: vec![AudioDevice {
                name: "auto".into(),
                description: String::new(),
            }],
            deferred_osd: DeferredOsdAnnouncements::default(),
            last_nonzero_volume: 50.0,
            speed_ramp: None,
            temp_speed_boost: TemporarySpeedBoost::default(),
            last_now_playing: now.checked_sub(Duration::from_secs(10)).unwrap_or(now),
            locale: UiLocale::default(),
            eof_advance_guard: EofAdvanceGuard::default(),
            folder_playback: None,
            privacy_mode: false,
            subtitle_track_revisions: BTreeMap::new(),
            subtitle_revision_seq: 1,
            ownership: SessionOwnership::new(),
            speed_before_automation: None,
            requests: AutomationRequests::default(),
            playback_claim: PlaybackClaimState::Active,
            seek_progress_ready: false,
            pending_screenshot_clipboard: BTreeMap::new(),
        }
    }

    /// Consumes a scrub-deferred seek flush after an explicit progress save (e.g.
    /// non-drag timeline release, window blur, file switch, or shutdown) while leaving
    /// an in-flight `AwaitingPosition` seek armed for its incoming post-seek timestamp.
    pub(crate) fn clear_ready_seek_progress_flush(&mut self) {
        self.seek_progress_ready = false;
    }

    pub fn set_privacy_mode(&mut self, enabled: bool) {
        self.privacy_mode = enabled;
    }

    pub const fn privacy_mode(&self) -> bool {
        self.privacy_mode
    }

    pub fn ownership(&self) -> &SessionOwnership {
        &self.ownership
    }

    pub fn is_speed_owned_by_automation(&self) -> bool {
        self.ownership.is_speed_owned_by_automation()
    }

    pub const fn temporary_speed_boost_rate(&self) -> Option<HoldSpeedBoostRate> {
        self.temp_speed_boost.active_rate()
    }

    pub fn set_photo_background(
        &mut self,
        background: iris_core::photo::PhotoBackground,
    ) -> Result<()>
    where
        S: SessionPort,
    {
        self.session.set_photo_background(background)
    }

    pub const fn temporary_speed_boost_trigger(&self) -> Option<SpeedBoostTrigger> {
        self.temp_speed_boost.active_trigger()
    }

    pub const fn is_temporary_speed_boost_active(&self) -> bool {
        self.temp_speed_boost.is_active()
    }

    pub const fn has_pending_right_speed_boost(&self) -> bool {
        self.temp_speed_boost.is_pending_right_hold()
    }

    pub fn pending_hold_right_key(&self) -> Option<&iris_core::keymap::HeldKey> {
        self.temp_speed_boost.pending_right_hold_key()
    }

    pub fn hold_right_key(&self) -> Option<&iris_core::keymap::HeldKey> {
        self.temp_speed_boost.hold_right_key()
    }

    fn manual_takeover(&mut self, key: ControlledStateKey) {
        self.requests.conflicts.remove(&key);
        if key == SPEED {
            self.temp_speed_boost
                .cancel(super::SpeedBoostCancelReason::SupersededByExplicitSpeedChange);
            self.requests.held_speed = None;
            self.speed_before_automation = None;
        }
    }

    pub fn record_user_ownership(&mut self, key: ControlledStateKey) {
        self.manual_takeover(key);
        self.ownership.record_user_change(key);
    }

    pub fn record_preset_ownership(&mut self, key: ControlledStateKey) {
        self.manual_takeover(key);
        self.ownership.record_preset_change(key);
    }

    pub fn pending_automation_id(&self, key: ControlledStateKey) -> Option<u64> {
        self.requests.conflicts.get(&key).map(|p| p.id)
    }

    pub fn cancel_automation_conflict(&mut self, key: ControlledStateKey, id: u64) {
        if self.pending_automation_id(key) == Some(id) {
            self.requests.conflicts.remove(&key);
        }
    }

    pub fn subtitle_track_revision(&self, track_id: i64) -> u64 {
        self.subtitle_track_revisions
            .get(&track_id)
            .copied()
            .unwrap_or(1)
    }

    pub fn bump_subtitle_track_revision(&mut self, track_id: i64) -> u64 {
        self.subtitle_revision_seq = self.subtitle_revision_seq.saturating_add(1).max(2);
        let next = self.subtitle_revision_seq;
        self.subtitle_track_revisions.insert(track_id, next);
        next
    }

    pub(crate) fn session_and_ownership_mut(&mut self) -> (&mut S, AutomationContext<'_>) {
        (
            &mut self.session,
            AutomationContext {
                playback_claim: &mut self.playback_claim,
                ownership: &mut self.ownership,
                boost: &self.temp_speed_boost,
                baseline: &mut self.speed_before_automation,
                requests: &mut self.requests,
                folder_playback: &mut self.folder_playback,
                eof_advance_guard: &mut self.eof_advance_guard,
            },
        )
    }

    pub fn set_locale(&mut self, locale: UiLocale) {
        self.locale = locale;
    }

    pub const fn locale(&self) -> UiLocale {
        self.locale
    }

    /// Full session access stays inside iris-app; renderers use [`Self::view`].
    pub(crate) fn session(&self) -> &S {
        &self.session
    }

    pub(crate) fn session_mut(&mut self) -> &mut S {
        &mut self.session
    }

    pub const fn load_generation(&self) -> u64 {
        self.load.generation
    }

    /// Generation of the open media item. Data that belongs to the item is fenced by this,
    /// so it stays valid while another load is still being prepared.
    pub const fn committed_generation(&self) -> u64 {
        self.load.committed_generation
    }

    pub fn failed_photo(&self) -> Option<&Path> {
        self.load
            .failed_photo
            .as_ref()
            .and_then(MediaUri::as_local_path)
    }

    pub fn failed_photo_uri(&self) -> Option<&MediaUri> {
        self.load.failed_photo.as_ref()
    }

    pub(crate) fn remember_failed_photo(&mut self, uri: MediaUri) {
        self.load.failed_photo = Some(uri);
    }

    pub fn dismiss_failed_photo(&mut self) {
        self.load.failed_photo = None;
    }

    pub fn pending_path(&self) -> Option<&Path> {
        self.pending_uri().and_then(MediaUri::as_local_path)
    }

    pub fn pending_uri(&self) -> Option<&MediaUri> {
        self.pending_local_open().map(|(uri, _)| uri)
    }

    pub(crate) fn pending_local_open(&self) -> Option<&(MediaUri, LocalOpenIntent)> {
        self.load.pending_local.as_ref()
    }

    /// A superseded prepare must not borrow the newer target.
    pub fn pending_path_for(&self, generation: u64) -> Option<&Path> {
        self.pending_path()
            .filter(|_| self.load.generation == generation)
    }

    pub fn pending_uri_for(&self, generation: u64) -> Option<&MediaUri> {
        self.pending_uri()
            .filter(|_| self.load.generation == generation)
    }

    pub const fn loading_visible(&self) -> bool {
        self.load.loading_visible
    }

    pub fn take_pending_photo_actual(&mut self) -> bool {
        std::mem::replace(&mut self.load.pending_photo_actual, false)
    }

    /// Output devices as last reported by mpv; `auto` until the first report arrives.
    pub fn audio_devices(&self) -> &[AudioDevice] {
        &self.audio_devices
    }

    pub fn cached_stats(&self) -> Option<&MediaStats> {
        self.cached_stats.as_ref()
    }

    pub const fn playback_claim_state(&self) -> PlaybackClaimState {
        self.playback_claim
    }

    pub(crate) fn clear_playback_claim(&mut self) {
        self.playback_claim = PlaybackClaimState::Active;
    }

    pub(super) fn clear_yielded_load_generation(&mut self) {
        if let PlaybackClaimState::Yielded {
            load_generation: Some(_),
            awaiting_pause_ack,
        } = self.playback_claim
        {
            self.playback_claim = if awaiting_pause_ack {
                PlaybackClaimState::Yielded {
                    load_generation: None,
                    awaiting_pause_ack: true,
                }
            } else {
                PlaybackClaimState::Active
            };
        }
    }

    pub(super) const fn is_yielded(&self) -> bool {
        match self.playback_claim {
            PlaybackClaimState::Yielded {
                load_generation,
                awaiting_pause_ack,
            } => {
                awaiting_pause_ack
                    || matches!(load_generation, Some(generation) if generation == self.load.generation)
            }
            PlaybackClaimState::Active | PlaybackClaimState::UnpausePending => false,
        }
    }
}

impl<S: SessionPort> PlaybackOrchestrator<S> {
    pub fn resolve_automation_conflict(
        &mut self,
        key: ControlledStateKey,
        id: u64,
        winner: AutomationOwner,
    ) -> Result<()> {
        let Some(pending) = self.requests.conflicts.get(&key) else {
            return Ok(());
        };
        let mut candidate = self.requests.candidate(&self.ownership, key);
        if pending.id != id
            || candidate.active_owner(key) != Some(&pending.active)
            || (winner != pending.active && winner != pending.challenger)
        {
            return Ok(());
        }
        let pending = self.requests.conflicts.remove(&key).unwrap();
        candidate.resolve_conflict(key, winner.clone());
        if winner == pending.active {
            if key == SPEED
                && let Some((_, staged)) = &mut self.requests.held_speed
            {
                *staged = candidate;
            } else {
                self.ownership = candidate;
            }
            return Ok(());
        }
        let (session, mut automation) = self.session_and_ownership_mut();
        automation
            .commit(session, key, candidate, pending.command)
            .map(|_| ())
    }

    /// End a hold by submitting the staged target, falling back to the
    /// previously accepted speed if submission fails. Preserve the baseline
    /// even when the player also rejects the restore.
    pub(super) fn finish_speed_hold(&mut self, restore: f64) -> Result<()> {
        let mut failure = None;
        if let Some((speed, staged)) = self.requests.held_speed.take() {
            self.speed_before_automation.get_or_insert(restore);
            match self.session.execute(Command::SetSpeed(speed)) {
                Ok(_) => {
                    self.ownership.commit_key_from(SPEED, &staged);
                    return Ok(());
                }
                Err(err) => {
                    self.requests.conflicts.remove(&SPEED);
                    failure = Some(err);
                }
            }
        }
        if let Err(err) = self.session.execute(Command::SetSpeed(restore)) {
            self.speed_before_automation.get_or_insert(restore);
            return Err(err);
        }
        failure.map_or(Ok(()), Err)
    }

    pub fn release_automation_owner(&mut self, plugin_id: &str) -> Vec<ControlledStateKey> {
        self.retain_automation_owners(|_, owner| owner.plugin_id != plugin_id)
    }

    pub(crate) fn retain_automation_owners(
        &mut self,
        valid: impl Fn(ControlledStateKey, &AutomationOwner) -> bool,
    ) -> Vec<ControlledStateKey> {
        let released = self.ownership.retain_owners(&valid);
        if let Some((_, staged)) = &mut self.requests.held_speed
            && staged.retain_owners(&valid).contains(&SPEED)
        {
            self.requests.held_speed = None;
        }
        self.requests
            .conflicts
            .retain(|&key, p| valid(key, &p.active) && valid(key, &p.challenger));
        if released.contains(&ControlledStateKey::PlaybackSpeed) {
            self.restore_automation_speed();
        }
        released
    }

    fn restore_automation_speed(&mut self) {
        if let Some(speed) = self.speed_before_automation
            && !self.temp_speed_boost.update_pre_boost_speed(speed)
            && self.session.state().speed != speed
            && let Err(err) = self.session.execute(Command::SetSpeed(speed))
        {
            log::warn!("restoring playback speed failed: {err:#}");
        }
    }

    pub(super) fn reset_media_ownership(&mut self) {
        self.requests.conflicts.clear();
        self.requests.held_speed = None;
        // A previous release can have failed after dropping the owner's grant.
        self.restore_automation_speed();
        self.ownership.on_media_changed();
    }

    /// Read-only, non-blocking view of the session for renderers.
    pub fn view(&self) -> PlaybackView<'_, S> {
        self.view_with_privacy(self.privacy_mode)
    }

    /// Read-only, non-blocking view of the session with explicit privacy redaction override.
    pub fn view_with_privacy(&self, privacy_mode: bool) -> PlaybackView<'_, S> {
        PlaybackView::new(
            &self.session,
            self.locale,
            privacy_mode,
            &self.subtitle_track_revisions,
        )
    }

    /// Lists all text-based subtitle tracks along with their current per-track `content_revision`.
    pub fn readable_subtitle_tracks(&self) -> Vec<ReadableSubtitleTrack> {
        self.view().readable_subtitle_tracks()
    }

    /// Bumps `content_revision` for every subtitle track currently present in the session
    /// (called on media open and subtitle track updates), pruning removed track IDs, and
    /// returns `(track_id, revision)` pairs.
    pub fn bump_all_subtitle_track_revisions(&mut self, clear_prior: bool) -> Vec<(i64, u64)> {
        let ids: Vec<i64> = self
            .session
            .tracks_of(TrackKind::Sub)
            .into_iter()
            .map(|tr| tr.id)
            .collect();
        if clear_prior {
            self.subtitle_track_revisions.clear();
        } else {
            self.subtitle_track_revisions
                .retain(|id, _| ids.contains(id));
        }
        let mut updated = Vec::with_capacity(ids.len());
        for id in ids {
            let rev = self.bump_subtitle_track_revision(id);
            updated.push((id, rev));
        }
        updated
    }

    fn uri_is_photo(uri: &MediaUri) -> bool {
        match uri {
            MediaUri::Local(path) => library::kind_of(path) == Some(Kind::Photo),
            MediaUri::Archive { entry, .. } => {
                library::kind_of(Path::new(entry)) == Some(Kind::Photo)
            }
            MediaUri::HttpUrl(_) | MediaUri::Plugin { .. } => false,
        }
    }

    /// Unified selection URI across local and archive photos.
    pub fn photo_selection_uri(&self) -> Option<MediaUri> {
        self.pending_uri()
            .cloned()
            .or_else(|| self.failed_photo_uri().cloned())
            .or_else(|| self.session.current_media_uri())
    }

    /// Only repeated local or archive photo turns contend with an earlier still decode.
    /// The first turn, other media and remote opens stay immediate.
    pub fn should_coalesce_photo_uri(&self, target: &MediaUri) -> bool {
        let view = self.view();
        view.kind() == Some(Kind::Photo)
            && view
                .current_media_uri()
                .is_some_and(|u| u.as_local_path().is_some() || u.is_archive())
            && (view.photo_decode_pending() || self.pending_uri().is_some_and(Self::uri_is_photo))
            && Self::uri_is_photo(target)
    }

    pub fn should_coalesce_photo_open(&self, target: &Path) -> bool {
        self.should_coalesce_photo_uri(&MediaUri::Local(target.to_path_buf()))
    }

    /// Target state for the platform display sleep preventer.
    pub fn should_prevent_sleep(&self) -> bool {
        should_prevent_display_sleep(
            self.session.kind(),
            self.session.is_loaded(),
            self.session.state(),
        )
    }

    /// Returns `true` when this orchestrator is actively playing timed (`Video` / `Audio`) media.
    pub fn is_actively_playing(&self) -> bool {
        is_actively_playing(
            self.session.kind(),
            self.session.is_loaded(),
            self.session.state(),
        )
    }

    /// Returns `true` when temporary hold-to-boost speed may engage (actively playing
    /// non-live video or audio).
    pub fn can_engage_temporary_speed_boost(&self) -> bool {
        self.is_actively_playing() && !self.session.state().is_live
    }

    /// User/preset speed without transient automation or hold-to-boost overrides.
    pub fn effective_baseline_speed(&self) -> f64 {
        self.speed_before_automation
            .or_else(|| self.temp_speed_boost.pre_boost_speed())
            .unwrap_or(self.session.state().speed)
    }

    pub(super) fn sanitized_current_speed(&self) -> f64 {
        let cur = self.session.state().speed;
        if cur.is_finite() {
            cur.clamp(MIN_SPEED, MAX_SPEED)
        } else {
            1.0
        }
    }

    pub(super) fn is_timed_media(&self) -> bool {
        matches!(self.session.kind(), Some(Kind::Video | Kind::Audio)) && !self.session.is_failed()
    }

    /// Returns `true` right after a media open commits iff this window opened timed (`Video` /
    /// `Audio`) media unpaused and was not yielded to a sibling while preparing.
    pub fn should_claim_playback_after_open(&self, media_load_pending: bool) -> bool {
        if media_load_pending || !self.is_timed_media() || self.is_yielded() {
            return false;
        }
        running(self.session.state())
    }

    /// Returns `true` when this window currently holds a non-yielded active, opening-unpaused,
    /// or unpausing timed playback claim (guards deferred cross-window claim tasks against races).
    pub fn holds_active_playback_claim(&self) -> bool {
        if !self.is_timed_media() || self.is_yielded() {
            return false;
        }
        running(self.session.state()) || self.playback_claim.is_unpause_pending()
    }

    /// Concise media badge string (`LIVE · 1920×1080 · 硬解 videotoolbox`, colour profile, or `音频`).
    pub fn media_info(&self) -> Option<String> {
        use std::fmt::Write as _;

        let kind = self.session.kind()?;
        let st = self.session.state();
        let (w, h) = self.session.display_size();
        let mut out = String::with_capacity(48);
        let push_sep = |buf: &mut String| {
            if !buf.is_empty() {
                buf.push_str(" · ");
            }
        };
        if st.is_live {
            out.push_str("LIVE");
        }
        if w > 0 && h > 0 && kind != Kind::Audio {
            push_sep(&mut out);
            let _ = write!(out, "{w}×{h}");
        }
        match kind {
            Kind::Video => {
                if let Some(codec) = iris_core::player::format_video_codec_badge(&st.video_codec) {
                    push_sep(&mut out);
                    out.push_str(&codec);
                }
                push_sep(&mut out);
                crate::i18n::write_hwdec_badge(self.locale, &st.hwdec, &mut out);
            }
            Kind::Photo => {
                if let Some(colour) = st.photo_colour {
                    push_sep(&mut out);
                    let _ = write!(out, "{colour}");
                }
            }
            Kind::Audio => {
                push_sep(&mut out);
                out.push_str(crate::i18n::audio_kind_label(self.locale));
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// Transitions playback cleanly back to idle/welcome state (cancelling in-flight loads,
    /// clearing failed-photo anchors, subtitles, speed boosts, and ownership before calling
    /// [`SessionPort::stop`]).
    pub fn stop_to_idle(&mut self) -> Result<()> {
        self.on_media_stopped();
        self.session.stop()
    }

    /// Shuts down the owned playback session (MUST be called only after `VideoSurface` is dropped).
    pub fn shutdown(&self) {
        self.session.shutdown();
    }
}
