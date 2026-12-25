//! Background libmpv event pump, load/preloaded hooks, and event translation.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use iris_mpv::{Event, Mpv, Value};
use serde_json::json;

use crate::logging::{self, EventLevel};
use crate::player::inspect::{audio_devices_or_auto, parse_audio_device_list_json};
use iris_base::rt::{CancelToken, ThreadRole, spawn_thread};

use super::super::ScopedStream;
use super::super::audio::{self, AnalysisSlot};
use super::super::model::{SessionEvent, SessionUpdate, bound_sub_text, mpv_volume_to_ui};
use super::super::recovery::VideoRecoveryHandle;
use super::super::relay::Service;
use super::super::scoped;
use super::references::{apply_hls_options, clear_hls_overrides, disable_hls};

struct DispatchTimer {
    started: Instant,
    event: &'static str,
}

fn dispatch_event_label(event: &Event) -> &'static str {
    match event {
        Event::Shutdown => "shutdown",
        Event::CommandReply { .. } => "command_reply",
        Event::GetPropertyReply { .. } => "get_property_reply",
        Event::Log { .. } => "log",
        Event::StartFile(_) => "start_file",
        Event::EndFile { .. } => "end_file",
        Event::FileLoaded => "file_loaded",
        Event::VideoReconfig => "video_reconfig",
        Event::AudioReconfig => "audio_reconfig",
        Event::Seek => "seek",
        Event::PlaybackRestart => "playback_restart",
        Event::PropertyChange { .. } => "property_change",
        Event::QueueOverflow => "queue_overflow",
        Event::Hook {
            userdata: HOOK_LOAD,
            ..
        } => "hook_load",
        Event::Hook {
            userdata: HOOK_PRELOADED,
            ..
        } => "hook_preloaded",
        Event::Hook { .. } => "hook_other",
        Event::Other(_) => "other",
    }
}

fn dispatch_is_slow(elapsed: Duration) -> bool {
    elapsed > Duration::from_millis(50)
}

impl DispatchTimer {
    fn new(event: &Event) -> Self {
        Self {
            started: Instant::now(),
            event: dispatch_event_label(event),
        }
    }

    fn report(&self, elapsed: Duration) {
        if dispatch_is_slow(elapsed) {
            log::warn!(
                "mpv dispatch slow: event={} elapsed_ms={:.3}",
                self.event,
                elapsed.as_secs_f64() * 1000.0,
            );
        }
    }
}

impl Drop for DispatchTimer {
    fn drop(&mut self) {
        self.report(self.started.elapsed());
    }
}

pub(super) const HOOK_LOAD: u64 = 1;
pub(super) const HOOK_PRELOADED: u64 = 2;
const EVENT_WAIT_TIMEOUT: Duration = Duration::from_millis(100);
const MPV_LOG_COOLDOWN: Duration = Duration::from_secs(5);
const MPV_LOG_MAX_TRACKED: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
struct MpvLogSummary {
    mapped: log::Level,
    prefix: String,
    level: String,
    detail: String,
    suppressed: u32,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct MpvLogEmission {
    summaries: Vec<MpvLogSummary>,
    overflow_suppressed: u32,
    emit_current: Option<u32>,
}

struct TrackedMpvLog {
    mapped: log::Level,
    prefix: String,
    level: String,
    detail: String,
    last_emitted: Instant,
    suppressed: u32,
}

#[derive(Default)]
struct MpvLogLimiter {
    entries: Vec<TrackedMpvLog>,
    overflow_window_start: Option<Instant>,
    overflow_suppressed: u32,
}

impl MpvLogLimiter {
    fn drain_expired(
        &mut self,
        now: Instant,
        keep_key: Option<(&str, &str, &str)>,
        out: &mut MpvLogEmission,
    ) {
        let mut i = 0;
        while i < self.entries.len() {
            let is_kept = keep_key.is_some_and(|(p, l, d)| {
                self.entries[i].prefix == p
                    && self.entries[i].level == l
                    && self.entries[i].detail == d
            });
            if !is_kept
                && now.saturating_duration_since(self.entries[i].last_emitted) >= MPV_LOG_COOLDOWN
            {
                let expired = self.entries.swap_remove(i);
                if expired.suppressed > 0 {
                    out.summaries.push(MpvLogSummary {
                        mapped: expired.mapped,
                        prefix: expired.prefix,
                        level: expired.level,
                        detail: expired.detail,
                        suppressed: expired.suppressed,
                    });
                }
            } else {
                i += 1;
            }
        }
        if self.overflow_suppressed > 0
            && self
                .overflow_window_start
                .is_some_and(|t| now.saturating_duration_since(t) >= MPV_LOG_COOLDOWN)
        {
            out.overflow_suppressed = std::mem::take(&mut self.overflow_suppressed);
            self.overflow_window_start = None;
        }
    }

    fn record(
        &mut self,
        prefix: &str,
        level: &str,
        detail: &str,
        mapped: log::Level,
        now: Instant,
    ) -> MpvLogEmission {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| e.prefix == prefix && e.level == level && e.detail == detail)
            && now.saturating_duration_since(entry.last_emitted) < MPV_LOG_COOLDOWN
        {
            entry.suppressed = entry.suppressed.saturating_add(1);
            return MpvLogEmission::default();
        }

        let mut out = MpvLogEmission::default();
        self.drain_expired(now, Some((prefix, level, detail)), &mut out);

        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| e.prefix == prefix && e.level == level && e.detail == detail)
        {
            let suppressed = std::mem::take(&mut entry.suppressed);
            entry.last_emitted = now;
            out.emit_current = Some(suppressed);
            return out;
        }

        if self.entries.len() < MPV_LOG_MAX_TRACKED {
            self.entries.push(TrackedMpvLog {
                mapped,
                prefix: prefix.to_owned(),
                level: level.to_owned(),
                detail: detail.to_owned(),
                last_emitted: now,
                suppressed: 0,
            });
            out.emit_current = Some(0);
        } else {
            self.overflow_window_start.get_or_insert(now);
            self.overflow_suppressed = self.overflow_suppressed.saturating_add(1);
        }
        out
    }

    fn drain_suppressed(&mut self) -> MpvLogEmission {
        let mut out = MpvLogEmission::default();
        for entry in self.entries.drain(..) {
            if entry.suppressed > 0 {
                out.summaries.push(MpvLogSummary {
                    mapped: entry.mapped,
                    prefix: entry.prefix,
                    level: entry.level,
                    detail: entry.detail,
                    suppressed: entry.suppressed,
                });
            }
        }
        out.overflow_suppressed = std::mem::take(&mut self.overflow_suppressed);
        self.overflow_window_start = None;
        out
    }
}

fn emit_mpv_log_emission(
    emission: MpvLogEmission,
    current: Option<(log::Level, &str, &str, &str)>,
) {
    for summary in emission.summaries {
        log::log!(
            target: "iris::mpv",
            summary.mapped,
            "{}/{}: {} ({} suppressed)",
            summary.prefix,
            summary.level,
            summary.detail,
            summary.suppressed,
        );
    }
    if emission.overflow_suppressed > 0 {
        log::warn!(
            target: "iris::mpv",
            "mpv log rate limit: {} additional messages suppressed",
            emission.overflow_suppressed,
        );
    }
    if let (Some(suppressed), Some((mapped, prefix, level, detail))) =
        (emission.emit_current, current)
    {
        if suppressed > 0 {
            log::log!(
                target: "iris::mpv",
                mapped,
                "{prefix}/{level}: {detail} ({suppressed} suppressed)",
            );
        } else {
            log::log!(target: "iris::mpv", mapped, "{prefix}/{level}: {detail}");
        }
    }
}

pub(super) mod prop {
    pub const TIME_POS: u64 = 1;
    pub const DURATION: u64 = 2;
    pub const PAUSE: u64 = 3;
    pub const VOLUME: u64 = 4;
    pub const SPEED: u64 = 5;
    pub const VIDEO_W: u64 = 6;
    pub const VIDEO_H: u64 = 7;
    pub const HWDEC: u64 = 8;
    pub const SUB_VISIBLE: u64 = 9;
    pub const EOF: u64 = 10;
    pub const AUDIO: u64 = 11;
    pub const ROTATION: u64 = 12;
    pub const MUTE: u64 = 13;
    pub const SUB: u64 = 14;
    pub const TRACK_COUNT: u64 = 15;
    pub const LOOP_FILE: u64 = 16;
    pub const SUB_DELAY: u64 = 17;
    pub const CHAPTER: u64 = 18;
    pub const CHAPTER_COUNT: u64 = 19;
    pub const PAUSED_FOR_CACHE: u64 = 20;
    pub const CACHE_TIME: u64 = 21;
    pub const SOURCE_ROTATION: u64 = 22;
    pub const AB_START: u64 = 23;
    pub const AB_END: u64 = 24;
    pub const AUDIO_DEVICES: u64 = 25;
    pub const SECONDARY_SUB: u64 = 26;
    pub const SECONDARY_SUB_VISIBLE: u64 = 27;
    pub const AUDIO_DELAY: u64 = 28;
    pub const SUB_POS: u64 = 29;
    pub const SEEKABLE: u64 = 30;
    pub const SUB_TEXT: u64 = 31;
    pub const VIDEO_FORMAT: u64 = 32;
    pub const AUDIO_PARAMS: u64 = 33;
    pub const AUDIO_BITRATE: u64 = 34;
    pub const SECONDARY_SUB_POS: u64 = 35;
    pub const SECONDARY_SUB_TEXT: u64 = 36;
}

pub(in crate::player) struct EventPump {
    pub(in crate::player) audio: Arc<AnalysisSlot>,
    shutdown: CancelToken,
    relay: Arc<Mutex<Weak<Service>>>,
    scoped: Arc<Mutex<Weak<dyn ScopedStream>>>,
    recovery: VideoRecoveryHandle,
    thread: Cell<Option<JoinHandle<()>>>,
}

struct PendingLoadHook {
    id: u64,
    entry_id: Option<i64>,
    result_rx: mpsc::Receiver<Result<Option<String>>>,
    probe_cancel: CancelToken,
}

/// Wakes `MpvEventPump` even if the probe worker unwinds before finishing.
/// Weak is used solely for waking `wait_event`; `MpvEventPump` owns a strong
/// `Arc<Mpv>` for its entire lifetime and unconditionally continues every hook.
struct WakeOnDrop(Weak<Mpv>);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        if let Some(mpv) = self.0.upgrade() {
            mpv.wakeup();
        }
    }
}

fn reset_hls_policy(mpv: &Mpv, hls: &mut bool) {
    if *hls {
        let _ = disable_hls(mpv);
        *hls = false;
    } else {
        let _ = clear_hls_overrides(mpv);
    }
}

fn matches_scoped_root(root_url: Result<String>, open_path: &iris_mpv::Result<String>) -> bool {
    matches!((root_url, open_path), (Ok(root), Ok(path)) if root == *path)
}

fn finish_load_hook(mpv: &Mpv, id: u64, hls: &mut bool, result: Result<Option<String>>) {
    match result {
        Ok(Some(playlist)) => {
            if apply_hls_options(mpv, &playlist).is_ok() {
                *hls = true;
            } else {
                let _ = disable_hls(mpv);
                log::warn!("could not prepare scoped HLS playback");
                *hls = false;
            }
        }
        Ok(None) => {
            if *hls {
                let _ = disable_hls(mpv);
                *hls = false;
            }
        }
        Err(_) => {
            reset_hls_policy(mpv, hls);
            log::warn!("could not prepare scoped HLS playback");
        }
    }
    // SAFETY: `id` came from an `Event::Hook` delivered to this handle, and this
    // function is called only after removing the `PendingLoadHook` from the queue,
    // guaranteeing single continuation on the `MpvEventPump` thread.
    let _ = unsafe { mpv.continue_hook(id) };
}

fn cancel_pending_hooks(mpv: &Mpv, pending_hooks: &mut VecDeque<PendingLoadHook>, hls: &mut bool) {
    while let Some(hook) = pending_hooks.pop_front() {
        hook.probe_cancel.cancel();
        reset_hls_policy(mpv, hls);
        // SAFETY: `hook.id` came from an `Event::Hook` delivered to this handle
        // and popping it guarantees `continue_hook` is called at most once.
        let _ = unsafe { mpv.continue_hook(hook.id) };
    }
}

fn cancel_pending_hooks_matching(
    mpv: &Mpv,
    pending_hooks: &mut VecDeque<PendingLoadHook>,
    hls: &mut bool,
    mut predicate: impl FnMut(&PendingLoadHook) -> bool,
) {
    let mut i = 0;
    while i < pending_hooks.len() {
        if predicate(&pending_hooks[i]) {
            if let Some(hook) = pending_hooks.remove(i) {
                hook.probe_cancel.cancel();
                reset_hls_policy(mpv, hls);
                // SAFETY: `hook.id` came from an `Event::Hook` delivered to this handle
                // and removing it guarantees `continue_hook` is called at most once.
                let _ = unsafe { mpv.continue_hook(hook.id) };
            }
        } else {
            i += 1;
        }
    }
}

fn drain_ready_load_hooks(
    mpv: &Mpv,
    pending_hooks: &mut VecDeque<PendingLoadHook>,
    hls: &mut bool,
) {
    let mut i = 0;
    while i < pending_hooks.len() {
        match pending_hooks[i].result_rx.try_recv() {
            Ok(result) => {
                if let Some(hook) = pending_hooks.remove(i) {
                    finish_load_hook(mpv, hook.id, hls, result);
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                if let Some(hook) = pending_hooks.remove(i) {
                    finish_load_hook(
                        mpv,
                        hook.id,
                        hls,
                        Err(anyhow!("HLS probe worker exited without result")),
                    );
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                i += 1;
            }
        }
    }
}

impl EventPump {
    pub(in crate::player) fn set_scoped(
        &self,
        scoped: Weak<dyn ScopedStream>,
    ) -> Weak<dyn ScopedStream> {
        std::mem::replace(
            &mut *self.scoped.lock().unwrap_or_else(PoisonError::into_inner),
            scoped,
        )
    }

    pub(in crate::player) fn set_relay(&self, relay: Weak<Service>) -> Weak<Service> {
        std::mem::replace(
            &mut *self.relay.lock().unwrap_or_else(PoisonError::into_inner),
            relay,
        )
    }

    pub(in crate::player) fn stop(&self, mpv: &Mpv) {
        if let Some(thread) = self.thread.take() {
            // Cancel any in-flight HLS probes and queue `quit` before waking the
            // pump so every pending hook is continued into an already-queued shutdown.
            self.shutdown.cancel();
            if mpv.command_async(&["quit"]).is_err() {
                self.recovery.on_shutdown();
            }
            mpv.wakeup();
            let _ = thread.join();
            self.recovery.on_shutdown();
        }
    }
}

pub(in crate::player) fn active_playlist_entry_id(mpv: &Mpv) -> Option<i64> {
    let pos: i64 = mpv
        .get_property_string("playlist-playing-pos")
        .ok()?
        .parse()
        .ok()
        .filter(|&p| p >= 0)?;
    mpv.get_property_string(&format!("playlist/{pos}/id"))
        .ok()?
        .parse()
        .ok()
}

enum DispatchAction {
    Forward(Option<i64>),
    Continue,
    Break,
}

struct PumpLoop {
    audio: Arc<AnalysisSlot>,
    mpv: Arc<Mpv>,
    tx: UnboundedSender<SessionUpdate>,
    shutdown: CancelToken,
    source: Arc<Mutex<Weak<Service>>>,
    scoped_source: Arc<Mutex<Weak<dyn ScopedStream>>>,
    recovery: VideoRecoveryHandle,
    playing: Option<i64>,
    hls: bool,
    restricted: bool,
    pending_hooks: VecDeque<PendingLoadHook>,
    log_limiter: MpvLogLimiter,
    last_decode_burst: Option<Instant>,
    suppressed_decode_errors: u32,
}

// The selected track may change before the decoder is ready. Even when
// audio-params stays identical, mpv notifies once the reused AO is attached.
fn audio_parameters_changed(event: &Event) -> bool {
    matches!(
        event,
        Event::AudioReconfig
            | Event::FileLoaded
            | Event::PropertyChange {
                id: prop::AUDIO | prop::AUDIO_PARAMS,
                ..
            }
    )
}

impl PumpLoop {
    fn run(mut self) {
        let mut next_sample: Option<Instant> = None;
        let mut seek_entry = None;
        while !self.shutdown.is_cancelled() {
            drain_ready_load_hooks(&self.mpv, &mut self.pending_hooks, &mut self.hls);
            if next_sample.is_some_and(|due| due <= Instant::now()) {
                next_sample = self.audio.flush(Instant::now());
            }
            let timeout = next_sample.map_or(EVENT_WAIT_TIMEOUT, |due| {
                due.saturating_duration_since(Instant::now())
                    .min(EVENT_WAIT_TIMEOUT)
            });
            let Some(raw) = self.mpv.wait_event(timeout.as_secs_f64()) else {
                continue;
            };
            let _dispatch_timer = DispatchTimer::new(&raw);
            if let Event::PropertyChange {
                id: id @ audio::OBSERVER_BASE..,
                value,
                ..
            } = raw
            {
                next_sample = self.audio.publish(id, value, Instant::now());
                continue;
            }
            if let Event::PropertyChange {
                id,
                ref name,
                ref value,
            } = raw
                && id >= super::STEP_OBSERVER_BASE
            {
                // A subtitle seek may be queued behind a preceding decode.
                // Wait for restart before confirming the landed time-pos.
                if name == "seeking" && matches!(value, Value::Flag(true)) {
                    continue;
                }
                let _ = self.mpv.unobserve_property(id);
                if name == "seeking" {
                    // The last time-pos change can still name the requested
                    // cue (e.g. 4.11s) rather than its displayed frame (4.2s).
                    self.publish_position(self.playing);
                }
                let _ = self.tx.unbounded_send(SessionUpdate {
                    playlist_entry_id: self.playing,
                    event: SessionEvent::StepObserved {
                        id: id - super::STEP_OBSERVER_BASE,
                        waiting_for_pause: name == "pause" && matches!(value, Value::Flag(false)),
                    },
                });
                continue;
            }
            let scope = match self.dispatch_event(&raw) {
                DispatchAction::Forward(scope) => scope,
                DispatchAction::Continue => continue,
                DispatchAction::Break => break,
            };
            let refresh_audio = audio_parameters_changed(&raw);
            if let Some(event) = SessionEvent::from_backend(raw) {
                match event {
                    // mpv keeps pause across files. Scope its observations to the
                    // entry like position, and seed a new entry even when the value
                    // did not change or changed before the new StartFile.
                    SessionEvent::Loaded
                        if let Ok(paused) = self.mpv.get_property_string("pause") =>
                    {
                        let _ = self.tx.unbounded_send(SessionUpdate {
                            playlist_entry_id: scope,
                            event: SessionEvent::Paused(paused == "yes"),
                        });
                    }
                    // mpv can omit an unchanged time-pos (e.g. seeking to the
                    // current frame while paused). On restart, confirm the clock
                    // on this pump thread only if the observer hasn't done so.
                    SessionEvent::Seek => seek_entry = scope,
                    SessionEvent::Position(_) => seek_entry = None,
                    SessionEvent::PlaybackRestart if seek_entry.take() == scope => {
                        self.publish_position(scope);
                    }
                    _ => {}
                }
                let _ = self.tx.unbounded_send(SessionUpdate {
                    playlist_entry_id: scope,
                    event,
                });
            }
            if refresh_audio && let Some(entry) = scope {
                // Property reads are synchronous but not atomic. Discard a
                // snapshot spanning a second selection or a file change.
                let Ok(track) = self.mpv.get_property_string("aid") else {
                    continue;
                };
                let params = audio::read_parameters(&self.mpv);
                if self
                    .mpv
                    .get_property_string("aid")
                    .is_ok_and(|aid| aid == track)
                    && active_playlist_entry_id(&self.mpv) == Some(entry)
                {
                    let _ = self.tx.unbounded_send(SessionUpdate {
                        playlist_entry_id: Some(entry),
                        event: SessionEvent::AudioParameters {
                            track,
                            parameters: Box::new(params),
                        },
                    });
                }
            }
        }
        emit_mpv_log_emission(self.log_limiter.drain_suppressed(), None);
        cancel_pending_hooks(&self.mpv, &mut self.pending_hooks, &mut self.hls);
    }

    fn publish_position(&self, scope: Option<i64>) {
        if scope.is_some()
            && let Ok(position) = self.mpv.get_property_f64("time-pos")
            && position.is_finite()
            && active_playlist_entry_id(&self.mpv) == scope
        {
            let _ = self.tx.unbounded_send(SessionUpdate {
                playlist_entry_id: scope,
                event: SessionEvent::Position(position),
            });
        }
    }

    fn dispatch_event(&mut self, raw: &Event) -> DispatchAction {
        match raw {
            Event::Shutdown => {
                cancel_pending_hooks(&self.mpv, &mut self.pending_hooks, &mut self.hls);
                self.recovery.on_shutdown();
                DispatchAction::Break
            }
            Event::CommandReply { .. } => DispatchAction::Forward(None),
            Event::GetPropertyReply {
                id, error, value, ..
            } => {
                self.recovery.on_property_reply(*id, *error, value);
                DispatchAction::Continue
            }
            Event::StartFile(id) => {
                cancel_pending_hooks_matching(
                    &self.mpv,
                    &mut self.pending_hooks,
                    &mut self.hls,
                    |h| h.entry_id != Some(*id),
                );
                self.hls = false;
                self.restricted = false;
                self.playing = Some(*id);
                self.recovery.on_start_file(*id);
                DispatchAction::Continue
            }
            Event::EndFile {
                playlist_entry_id, ..
            } => {
                cancel_pending_hooks_matching(
                    &self.mpv,
                    &mut self.pending_hooks,
                    &mut self.hls,
                    |h| h.entry_id == Some(*playlist_entry_id),
                );
                self.recovery.on_end_file(*playlist_entry_id);
                if self.playing == Some(*playlist_entry_id) {
                    self.playing = None;
                    self.hls = false;
                    self.restricted = false;
                }
                DispatchAction::Forward(Some(*playlist_entry_id))
            }
            Event::Hook { userdata, id } => {
                self.handle_hook(*userdata, *id);
                DispatchAction::Continue
            }
            Event::QueueOverflow => DispatchAction::Forward(self.handle_queue_overflow()),
            Event::Log {
                prefix,
                level,
                text,
            } => {
                self.handle_log(prefix, level, text);
                DispatchAction::Continue
            }
            // Clear before accepting subsequent measurements. The UI can
            // consume this seek after the first post-seek frame has arrived.
            Event::Seek if self.playing.is_some() => {
                self.audio.invalidate();
                DispatchAction::Forward(self.playing)
            }
            // Pause also exists while idle, before StartFile.
            Event::PropertyChange {
                id: prop::PAUSE, ..
            } => DispatchAction::Forward(self.playing),
            Event::PropertyChange { id, .. }
                if matches!(
                    *id,
                    prop::VOLUME
                        | prop::MUTE
                        | prop::SPEED
                        | prop::SUB_VISIBLE
                        | prop::SECONDARY_SUB_VISIBLE
                        | prop::SUB_POS
                        | prop::SECONDARY_SUB_POS
                        | prop::AUDIO_DEVICES
                ) =>
            {
                DispatchAction::Forward(None)
            }
            _ => match self.playing {
                Some(id) => DispatchAction::Forward(Some(id)),
                None => DispatchAction::Continue,
            },
        }
    }

    fn handle_hook(&mut self, userdata: u64, id: u64) {
        match userdata {
            HOOK_LOAD => {
                if self.handle_load_hook(id) {
                    return;
                }
            }
            HOOK_PRELOADED if self.restricted => {
                if scoped::restore_attachment_policy(&self.mpv).is_err() {
                    log::error!("could not restore scoped attachment policy");
                    let _ = self.mpv.command_async(&["stop"]);
                }
                self.restricted = false;
            }
            HOOK_PRELOADED if self.hls => {
                // The HLS demuxer captures its open policy. Future
                // attachments must see the restrictive defaults.
                if disable_hls(&self.mpv).is_err() {
                    log::error!("could not restore mpv reference policy");
                    let _ = self.mpv.command_async(&["stop"]);
                }
                self.hls = false;
            }
            _ => (),
        }
        // SAFETY: This event came from this handle's wait_event call, and this
        // is its only continuation after completing the hook's work.
        let _ = unsafe { self.mpv.continue_hook(id) };
    }

    /// Handles `HOOK_LOAD`. Returns `true` when the hook was deferred to a background
    /// HLS probe worker (so the caller must not continue it yet).
    fn handle_load_hook(&mut self, id: u64) -> bool {
        let open_path = self.mpv.get_property_string("stream-open-filename");
        self.restricted = self
            .scoped_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .upgrade()
            .is_some_and(|session| matches_scoped_root(session.root_url(), &open_path));
        let Some(service) = self
            .source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .upgrade()
        else {
            return false;
        };
        if self.shutdown.is_cancelled() {
            reset_hls_policy(&self.mpv, &mut self.hls);
            return false;
        }
        let Ok(path) = open_path else {
            reset_hls_policy(&self.mpv, &mut self.hls);
            log::warn!("could not prepare scoped HLS playback");
            return false;
        };
        let Ok(probe_cancel) = self.shutdown.child() else {
            reset_hls_policy(&self.mpv, &mut self.hls);
            return false;
        };
        self.spawn_hls_probe(id, service, path, probe_cancel)
    }

    fn spawn_hls_probe(
        &mut self,
        id: u64,
        service: Arc<Service>,
        path: String,
        probe_cancel: CancelToken,
    ) -> bool {
        let (result_tx, result_rx) = mpsc::channel();
        let worker_cancel = probe_cancel.clone();
        let worker_mpv = Arc::downgrade(&self.mpv);
        match spawn_thread(ThreadRole::HlsProbeWorker, move || {
            // Declare `_wake` first so it drops last (after `result_tx` sends or
            // disconnects on unwind), ensuring `MpvEventPump` always wakes up.
            let _wake = WakeOnDrop(worker_mpv);
            let result_tx = result_tx;
            let result = service.playlist_url_cancellable(&path, &worker_cancel);
            let _ = result_tx.send(result);
        }) {
            Ok(_handle) => {
                self.pending_hooks.push_back(PendingLoadHook {
                    id,
                    entry_id: self.playing,
                    result_rx,
                    probe_cancel,
                });
                true
            }
            Err(err) => {
                probe_cancel.cancel();
                reset_hls_policy(&self.mpv, &mut self.hls);
                log::warn!("could not spawn HLS probe worker: {err}");
                false
            }
        }
    }

    fn handle_queue_overflow(&mut self) -> Option<i64> {
        let prev_playing = self.playing;
        let playing = active_playlist_entry_id(&self.mpv);
        self.playing = playing;
        cancel_pending_hooks_matching(&self.mpv, &mut self.pending_hooks, &mut self.hls, |h| {
            playing.is_none() || h.entry_id != playing
        });
        if playing != prev_playing || playing.is_none() {
            if self.hls {
                let _ = disable_hls(&self.mpv);
            }
            self.hls = false;
            self.restricted = false;
        }
        self.recovery.on_overflow(playing);
        log::warn!("mpv event queue overflow; resyncing active entry {playing:?}");
        None
    }

    fn handle_log(&mut self, prefix: &str, level: &str, text: &str) {
        let detail = logging::redact_text(text.trim_end());
        let mapped = match level {
            "fatal" | "error" => log::Level::Error,
            "warn" => log::Level::Warn,
            "info" => log::Level::Info,
            _ => log::Level::Debug,
        };
        let now = Instant::now();
        let emission = self.log_limiter.record(prefix, level, &detail, mapped, now);
        emit_mpv_log_emission(emission, Some((mapped, prefix, level, &detail)));
        if prefix == "vd" && detail.contains("Attempting next decoding method") {
            logging::event(
                EventLevel::Warn,
                "player",
                "decode_fallback",
                json!({ "prefix": prefix, "detail": detail }),
            );
            return;
        }
        if !(matches!(prefix, "vd" | "vo" | "d3d11") || (prefix == "ffmpeg" && level == "error")) {
            return;
        }
        let due = self
            .last_decode_burst
            .is_none_or(|t| now.duration_since(t) >= MPV_LOG_COOLDOWN);
        if due {
            let skipped = std::mem::take(&mut self.suppressed_decode_errors);
            self.last_decode_burst = Some(now);
            logging::event(
                EventLevel::Warn,
                "player",
                "mpv_diagnostic",
                json!({
                    "prefix": prefix,
                    "mpv_level": level,
                    "detail": detail,
                    "suppressed_since_last": skipped,
                }),
            );
        } else {
            self.suppressed_decode_errors = self.suppressed_decode_errors.saturating_add(1);
        }
    }
}

pub(in crate::player) fn spawn_event_pump(
    mpv: Arc<Mpv>,
    recovery: VideoRecoveryHandle,
) -> Result<(EventPump, UnboundedReceiver<SessionUpdate>)> {
    // Unbounded on purpose. mpv coalesces property changes (one pending change
    // per observed property), log lines never reach `tx`, and the remaining
    // events follow playlist and user actions, so the inflow while the UI is
    // slow is limited by mpv's own update rate. A bounded channel would have to
    // either block this thread, which also owns `continue_hook` and is joined
    // by `EventPump::stop` on the UI thread (the thread that drains `rx`), or
    // drop updates such as `EndFile` and `CommandReply` that the session state
    // relies on.
    let (tx, rx) = unbounded();
    let shutdown = CancelToken::new();
    let relay = Arc::new(Mutex::new(Weak::<Service>::new()));
    let scoped_ref = Arc::new(Mutex::new(scoped::empty_scoped()));
    let audio = Arc::new(AnalysisSlot::default());
    let pump_loop = PumpLoop {
        audio: audio.clone(),
        mpv,
        tx,
        shutdown: shutdown.clone(),
        source: relay.clone(),
        scoped_source: scoped_ref.clone(),
        recovery: recovery.clone(),
        playing: None,
        hls: false,
        restricted: false,
        pending_hooks: VecDeque::new(),
        log_limiter: MpvLogLimiter::default(),
        last_decode_burst: None,
        suppressed_decode_errors: 0,
    };
    let thread = spawn_thread(ThreadRole::MpvEventPump, move || pump_loop.run())?;
    Ok((
        EventPump {
            audio,
            shutdown,
            relay,
            scoped: scoped_ref,
            recovery,
            thread: Cell::new(Some(thread)),
        },
        rx,
    ))
}

impl SessionEvent {
    pub(super) fn from_backend(event: Event) -> Option<Self> {
        Some(match event {
            Event::Seek => Self::Seek,
            Event::CommandReply { id, error } => Self::CommandReply { id, error },
            Event::PropertyChange { id, value, .. } => match (id, value) {
                // Unavailable is not a confirmed seek to zero.
                (prop::TIME_POS, Value::Double(v)) if v.is_finite() => Self::Position(v),
                (prop::DURATION, Value::Double(v)) => Self::Duration(v),
                (prop::PAUSE, Value::Flag(v)) => Self::Paused(v),
                (prop::VOLUME, Value::Double(v)) => Self::Volume(mpv_volume_to_ui(v)),
                (prop::MUTE, Value::Flag(v)) => Self::Muted(v),
                (prop::SPEED, Value::Double(v)) => Self::Speed(v),
                (prop::VIDEO_W, Value::Int(v)) => Self::Width(v),
                (prop::VIDEO_H, Value::Int(v)) => Self::Height(v),
                (prop::HWDEC, Value::Str(v)) => Self::Hardware(v),
                (prop::HWDEC, Value::None) => Self::Hardware(String::new()),
                (prop::VIDEO_FORMAT, Value::Str(v)) => Self::VideoCodec(v),
                (prop::VIDEO_FORMAT, Value::None) => Self::VideoCodec(String::new()),
                (prop::SUB_VISIBLE, Value::Flag(v)) => Self::Subtitles(v),
                (prop::SUB, Value::Str(v)) => Self::SubtitleTrack(v),
                (prop::SUB, Value::None) => Self::SubtitleTrack(String::new()),
                (prop::SUB_DELAY, Value::Double(v)) => Self::SubDelay(v),
                (prop::EOF, Value::Flag(v)) => Self::Ended(v),
                (prop::AUDIO_BITRATE, Value::Int(v)) => {
                    Self::AudioBitrate((v > 0).then_some(v as u64))
                }
                (prop::AUDIO_BITRATE, Value::None) => Self::AudioBitrate(None),
                (prop::AUDIO, Value::Str(v)) => Self::Audio(v),
                (prop::AUDIO, Value::None) => Self::Audio(String::new()),
                (prop::ROTATION, Value::Int(v)) => Self::Rotation(v),
                (prop::SOURCE_ROTATION, Value::Int(v)) => Self::SourceRotation(v),
                (prop::TRACK_COUNT, Value::Int(_)) => Self::TracksChanged,
                (prop::LOOP_FILE, Value::Str(v)) => Self::LoopFile(v == "inf" || v == "yes"),
                (prop::AB_START, Value::Str(v)) => {
                    Self::AbStart(v.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.))
                }
                (prop::AB_END, Value::Str(v)) => {
                    Self::AbEnd(v.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.))
                }
                (prop::CHAPTER, Value::Int(v)) => Self::Chapter(v),
                (prop::CHAPTER, Value::None) => Self::Chapter(-1),
                (prop::CHAPTER_COUNT, Value::Int(_)) => Self::ChaptersChanged,
                (prop::PAUSED_FOR_CACHE, Value::Flag(v)) => Self::Buffering(v),
                (prop::PAUSED_FOR_CACHE, Value::None) => Self::Buffering(false),
                (prop::CACHE_TIME, Value::Double(v)) => Self::CacheEnd(Some(v)),
                (prop::CACHE_TIME, Value::None) => Self::CacheEnd(None),
                (prop::AUDIO_DEVICES, Value::Str(v)) => {
                    Self::AudioDevices(audio_devices_or_auto(parse_audio_device_list_json(&v)))
                }
                (prop::AUDIO_DEVICES, Value::None) => {
                    Self::AudioDevices(audio_devices_or_auto(Vec::new()))
                }
                (prop::SECONDARY_SUB, Value::Str(v)) => Self::SecondarySubtitleTrack(v),
                (prop::SECONDARY_SUB, Value::None) => Self::SecondarySubtitleTrack(String::new()),
                (prop::SECONDARY_SUB_VISIBLE, Value::Flag(v)) => Self::SecondarySubtitles(v),
                (prop::AUDIO_DELAY, Value::Double(v)) => Self::AudioDelay(v),
                (prop::SUB_POS, Value::Int(v)) => Self::SubPos(v),
                (prop::SECONDARY_SUB_POS, Value::Int(v)) => Self::SecondarySubPos(v),
                (prop::SEEKABLE, Value::Flag(v)) => Self::Seekable(v),
                (prop::SUB_TEXT, Value::Str(v)) => Self::SubTextChanged(bound_sub_text(&v)),
                (prop::SUB_TEXT, Value::None) => Self::SubTextChanged(None),
                (prop::SECONDARY_SUB_TEXT, Value::Str(v)) => {
                    Self::SecondarySubTextChanged(bound_sub_text(&v))
                }
                (prop::SECONDARY_SUB_TEXT, Value::None) => Self::SecondarySubTextChanged(None),
                _ => return None,
            },
            Event::FileLoaded => Self::Loaded,
            Event::PlaybackRestart => Self::PlaybackRestart,
            Event::VideoReconfig => Self::Reconfigured,
            Event::QueueOverflow => Self::QueueOverflow,
            Event::EndFile {
                reason: iris_mpv::EndReason::Error,
                error,
                ..
            } => Self::Error(error),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod timing_tests {
    use super::*;

    #[test]
    fn same_format_track_refreshes_at_selection_and_decoder_ready_even_while_paused() {
        let selected = Event::PropertyChange {
            id: prop::AUDIO,
            name: "aid".into(),
            value: Value::Str("2".into()),
        };
        assert!(audio_parameters_changed(&selected));
        // No restart, progress or new audio-params value is required.
        assert!(audio_parameters_changed(&Event::AudioReconfig));
        assert!(!audio_parameters_changed(&Event::PropertyChange {
            id: prop::AUDIO_BITRATE,
            name: "audio-bitrate".into(),
            value: Value::Int(1500),
        }));
    }

    #[test]
    fn dispatch_warns_strictly_above_fifty_ms() {
        let threshold = Duration::from_millis(50);
        assert!(!dispatch_is_slow(threshold - Duration::from_nanos(1)));
        assert!(!dispatch_is_slow(threshold));
        assert!(dispatch_is_slow(threshold + Duration::from_nanos(1)));
    }

    #[test]
    fn dispatch_tags_exclude_payloads_and_distinguish_hooks() {
        for (event, tag) in [
            (
                Event::Hook {
                    userdata: HOOK_LOAD,
                    id: 99,
                },
                "hook_load",
            ),
            (
                Event::Hook {
                    userdata: HOOK_PRELOADED,
                    id: 99,
                },
                "hook_preloaded",
            ),
            (
                Event::Hook {
                    userdata: 999,
                    id: 99,
                },
                "hook_other",
            ),
            (
                Event::Log {
                    prefix: "secret".into(),
                    level: "secret".into(),
                    text: "secret".into(),
                },
                "log",
            ),
            (
                Event::PropertyChange {
                    id: 99,
                    name: "secret".into(),
                    value: Value::Str("secret".into()),
                },
                "property_change",
            ),
            (Event::Other(999), "other"),
        ] {
            assert_eq!(dispatch_event_label(&event), tag);
        }
    }
    #[test]
    fn matches_scoped_root_rejects_error_pairs() {
        let mpv_err = || {
            Err(iris_mpv::Error {
                code: -1,
                context: "unavailable".into(),
            })
        };
        assert!(!matches_scoped_root(
            Err(anyhow!("no scoped root")),
            &mpv_err()
        ));
        assert!(!matches_scoped_root(
            Ok("http://127.0.0.1:9/root.mp4".into()),
            &mpv_err()
        ));
        assert!(!matches_scoped_root(
            Err(anyhow!("no scoped root")),
            &Ok("http://127.0.0.1:9/root.mp4".into())
        ));
        assert!(!matches_scoped_root(
            Ok("http://127.0.0.1:9/a.mp4".into()),
            &Ok("http://127.0.0.1:9/b.mp4".into())
        ));
        assert!(matches_scoped_root(
            Ok("http://127.0.0.1:9/root.mp4".into()),
            &Ok("http://127.0.0.1:9/root.mp4".into())
        ));
    }

    #[test]
    fn sub_text_property_is_trimmed_and_bounded_to_four_kib_utf8() {
        assert_eq!(
            SessionEvent::from_backend(Event::PropertyChange {
                id: prop::SUB_TEXT,
                name: "sub-text".into(),
                value: Value::Str("  Hello\nWorld  ".into()),
            }),
            Some(SessionEvent::SubTextChanged(Some("Hello\nWorld".into())))
        );
        assert_eq!(
            SessionEvent::from_backend(Event::PropertyChange {
                id: prop::SUB_TEXT,
                name: "sub-text".into(),
                value: Value::Str("   \n\t  ".into()),
            }),
            Some(SessionEvent::SubTextChanged(None))
        );
        assert_eq!(
            SessionEvent::from_backend(Event::PropertyChange {
                id: prop::SUB_TEXT,
                name: "sub-text".into(),
                value: Value::None,
            }),
            Some(SessionEvent::SubTextChanged(None))
        );

        // Multi-byte UTF-8 (3 bytes per char): 2000 CJK chars = 6000 bytes > 4096.
        let giant = "字".repeat(2000);
        let Some(SessionEvent::SubTextChanged(Some(bounded))) =
            SessionEvent::from_backend(Event::PropertyChange {
                id: prop::SUB_TEXT,
                name: "sub-text".into(),
                value: Value::Str(giant),
            })
        else {
            panic!("expected bounded SubTextChanged");
        };
        assert!(bounded.len() <= crate::player::MAX_SUB_TEXT_BYTES);
        assert_eq!(bounded.len(), (crate::player::MAX_SUB_TEXT_BYTES / 3) * 3);
        assert!(bounded.chars().all(|c| c == '字'));
    }

    #[test]
    fn sub_text_property_rejects_terminal_controls_and_bidi_overrides() {
        for unsafe_text in ["safe\u{1b}[31m", "safe\u{202e}cue", "safe\0cue"] {
            assert_eq!(
                SessionEvent::from_backend(Event::PropertyChange {
                    id: prop::SUB_TEXT,
                    name: "sub-text".into(),
                    value: Value::Str(unsafe_text.into()),
                }),
                Some(SessionEvent::SubTextChanged(None))
            );
        }
        assert_eq!(
            SessionEvent::from_backend(Event::PropertyChange {
                id: prop::SUB_TEXT,
                name: "sub-text".into(),
                value: Value::Str("first\nsecond\tline".into()),
            }),
            Some(SessionEvent::SubTextChanged(Some(
                "first\nsecond\tline".into()
            )))
        );
    }

    #[test]
    fn mpv_log_limiter_preserves_first_and_distinct_messages_and_summarizes_repeats() {
        let mut limiter = MpvLogLimiter::default();
        let t0 = Instant::now();

        // First occurrence emits immediately with zero suppressed count.
        let first = limiter.record("vd", "warn", "frame drop", log::Level::Warn, t0);
        assert_eq!(first.emit_current, Some(0));
        assert!(first.summaries.is_empty());
        assert_eq!(first.overflow_suppressed, 0);

        // Identical repeats inside the cooldown window are suppressed.
        for ms in [100, 500, 4999] {
            let repeat = limiter.record(
                "vd",
                "warn",
                "frame drop",
                log::Level::Warn,
                t0 + Duration::from_millis(ms),
            );
            assert_eq!(repeat, MpvLogEmission::default());
        }

        // Distinct message (different detail or escalated level) emits immediately.
        let distinct = limiter.record(
            "ao",
            "error",
            "audio underrun",
            log::Level::Error,
            t0 + Duration::from_millis(600),
        );
        assert_eq!(distinct.emit_current, Some(0));
        let escalated = limiter.record(
            "vd",
            "error",
            "frame drop",
            log::Level::Error,
            t0 + Duration::from_millis(700),
        );
        assert_eq!(escalated.emit_current, Some(0));

        // Alternating repeats of distinct keys stay suppressed independently.
        assert_eq!(
            limiter.record(
                "ao",
                "error",
                "audio underrun",
                log::Level::Error,
                t0 + Duration::from_millis(800),
            ),
            MpvLogEmission::default()
        );
        assert_eq!(
            limiter.record(
                "vd",
                "warn",
                "frame drop",
                log::Level::Warn,
                t0 + Duration::from_millis(900),
            ),
            MpvLogEmission::default()
        );

        // Once cooldown elapses, the repeating message emits with its exact suppressed count.
        let resumed = limiter.record(
            "vd",
            "warn",
            "frame drop",
            log::Level::Warn,
            t0 + MPV_LOG_COOLDOWN,
        );
        assert_eq!(resumed.emit_current, Some(4));
        assert!(resumed.summaries.is_empty());

        // When another key expires without recurring, its suppressed count is emitted as a summary.
        let later = limiter.record(
            "ffmpeg",
            "error",
            "corrupt packet",
            log::Level::Error,
            t0 + MPV_LOG_COOLDOWN + Duration::from_millis(700),
        );
        assert_eq!(later.emit_current, Some(0));
        assert_eq!(
            later.summaries,
            vec![MpvLogSummary {
                mapped: log::Level::Error,
                prefix: "ao".into(),
                level: "error".into(),
                detail: "audio underrun".into(),
                suppressed: 1,
            }]
        );

        // Shutdown drain emits nothing if nothing new was suppressed.
        assert_eq!(limiter.drain_suppressed(), MpvLogEmission::default());
    }

    #[test]
    fn mpv_log_limiter_caps_distinct_message_storms_and_drains_on_shutdown() {
        let mut limiter = MpvLogLimiter::default();
        let t0 = Instant::now();

        for i in 0..MPV_LOG_MAX_TRACKED {
            let emitted = limiter.record(
                "ffmpeg",
                "warn",
                &format!("unique warning {i}"),
                log::Level::Warn,
                t0,
            );
            assert_eq!(emitted.emit_current, Some(0));
        }

        // Distinct messages beyond the per-window cap are suppressed into the overflow counter.
        for i in 0..5 {
            let dropped = limiter.record(
                "ffmpeg",
                "warn",
                &format!("storm warning {i}"),
                log::Level::Warn,
                t0 + Duration::from_millis(100),
            );
            assert_eq!(dropped, MpvLogEmission::default());
        }

        // After cooldown elapses, overflow summary is reported and new messages emit again.
        let after = limiter.record(
            "ffmpeg",
            "warn",
            "post-storm warning",
            log::Level::Warn,
            t0 + MPV_LOG_COOLDOWN + Duration::from_millis(200),
        );
        assert_eq!(after.overflow_suppressed, 5);
        assert_eq!(after.emit_current, Some(0));

        // Repeat once before shutdown and confirm drain_suppressed flushes the pending count.
        assert_eq!(
            limiter.record(
                "ffmpeg",
                "warn",
                "post-storm warning",
                log::Level::Warn,
                t0 + MPV_LOG_COOLDOWN + Duration::from_millis(300),
            ),
            MpvLogEmission::default()
        );
        let drained = limiter.drain_suppressed();
        assert_eq!(drained.overflow_suppressed, 0);
        assert_eq!(
            drained.summaries,
            vec![MpvLogSummary {
                mapped: log::Level::Warn,
                prefix: "ffmpeg".into(),
                level: "warn".into(),
                detail: "post-storm warning".into(),
                suppressed: 1,
            }]
        );
    }
}

#[cfg(test)]
pub(in crate::player) static HLS_PROBE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod async_hls_probe_tests {
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use iris_base::net::loopback_http::read_request;
    use iris_base::rt::{ThreadRole, budget, spawn_thread};

    use super::HLS_PROBE_TEST_LOCK;
    use crate::library::Kind;
    use crate::media_uri::MediaUri;
    use crate::player::{RemoteMediaRequest, Session, SessionEvent};
    use crate::settings::Settings;

    fn silent_mp3() -> Vec<u8> {
        let mut frame = [0u8; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
        frame.repeat(20)
    }

    #[test]
    fn slow_hls_probe_does_not_block_get_property_reply_or_shutdown() {
        let _guard = HLS_PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (probe_started_tx, probe_started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let Ok((mut socket, _)) = listener.accept() else {
                return;
            };
            let _ = read_request(&mut socket, Duration::from_secs(5), 24 * 1024);
            let _ = probe_started_tx.send(());
            // Hold the response for up to 10s (simulating a stalled upstream) until released.
            let _ = release_rx.recv_timeout(Duration::from_secs(10));
        });

        let mut session = Session::new_headless(true).unwrap();
        let recovery = session.video_recovery();
        let playback_url = format!("http://{addr}/slow.m3u8");
        session
            .open_remote(
                RemoteMediaRequest {
                    uri: MediaUri::HttpUrl(playback_url.clone()),
                    playback_url,
                    title: "Slow probe fixture".into(),
                    headers: BTreeMap::new(),
                    kind: Kind::Audio,
                    is_live: false,
                    photo: None,
                    subtitles: Vec::new(),
                },
                &Settings::default(),
                0.0,
            )
            .unwrap();

        probe_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("HLS probe worker never contacted upstream server");

        // 1. GetPropertyReply must be serviced promptly while HOOK_LOAD probe is blocked.
        let query_started = Instant::now();
        let (wake, woke) = mpsc::sync_channel(1);
        let reply_rx = recovery
            .request_active_vid(wake)
            .expect("request_active_vid failed")
            .expect("active playlist entry must be tracked before HOOK_LOAD");
        woke.recv_timeout(Duration::from_millis(500))
            .expect("MpvEventPump failed to deliver GetPropertyReply within 500ms during in-flight HOOK_LOAD");
        reply_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("VideoRecoveryHandle reply channel never received result");
        let query_elapsed = query_started.elapsed();
        assert!(
            query_elapsed < Duration::from_millis(500),
            "GetPropertyReply took {query_elapsed:?} (expected < 500ms)"
        );

        // 2. Session::shutdown while the 10s upstream is still blocked must finish promptly.
        let shutdown_started = Instant::now();
        session.shutdown();
        let shutdown_elapsed = shutdown_started.elapsed();
        assert!(
            shutdown_elapsed < Duration::from_secs(1),
            "Session::shutdown took {shutdown_elapsed:?} (expected < 1s without hanging join)"
        );

        let _ = release_tx.send(());
        server.join().unwrap();
    }

    #[test]
    fn slow_hls_probe_completes_playback_and_restores_reference_policy() {
        let _guard = HLS_PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let (probe_started_tx, probe_started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let server = thread::spawn(move || {
            let mut probe_released = false;
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok((mut socket, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let Ok(raw) = read_request(&mut socket, Duration::from_secs(5), 24 * 1024) else {
                    continue;
                };
                let req = String::from_utf8_lossy(&raw);
                let path = req.split_ascii_whitespace().nth(1).unwrap_or("/");
                if path == "/hls/index.m3u8" && !probe_released {
                    let _ = probe_started_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(10));
                    probe_released = true;
                }
                let (status, content_type, body): (&str, &str, Vec<u8>) = match path {
                    "/hls/index.m3u8" => (
                        "200 OK",
                        "application/vnd.apple.mpegurl",
                        concat!(
                            "#EXTM3U\n",
                            "#EXT-X-VERSION:3\n",
                            "#EXT-X-TARGETDURATION:1\n",
                            "#EXT-X-MEDIA-SEQUENCE:0\n",
                            "#EXTINF:0.5,\n",
                            "seg0.mp3\n",
                            "#EXT-X-ENDLIST\n",
                        )
                        .as_bytes()
                        .to_vec(),
                    ),
                    "/hls/seg0.mp3" => ("200 OK", "audio/mpeg", silent_mp3()),
                    _ => ("404 Not Found", "text/plain", Vec::new()),
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(&body);
            }
        });

        let mut session = Session::new_headless(false).unwrap();
        let recovery = session.video_recovery();
        let mut events = session.events().unwrap();
        let playback_url = format!("http://{addr}/hls/index.m3u8");
        session
            .open_remote(
                RemoteMediaRequest {
                    uri: MediaUri::HttpUrl(playback_url.clone()),
                    playback_url,
                    title: "Delayed HLS completion".into(),
                    headers: BTreeMap::new(),
                    kind: Kind::Audio,
                    is_live: false,
                    photo: None,
                    subtitles: Vec::new(),
                },
                &Settings::default(),
                0.0,
            )
            .unwrap();

        probe_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("HLS probe worker never contacted upstream server");

        // Confirm pump stays responsive while probe is held.
        let (wake, woke) = mpsc::sync_channel(1);
        let reply_rx = recovery.request_active_vid(wake).unwrap().unwrap();
        woke.recv_timeout(Duration::from_millis(500)).unwrap();
        reply_rx.recv_timeout(Duration::from_millis(500)).unwrap();

        // Release probe and verify async HLS setup + HOOK_PRELOADED policy restore.
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !session.is_loaded() {
            if let Ok(update) = events.try_recv() {
                if let Some(SessionEvent::Error(code)) = session.apply_update(&update) {
                    panic!("delayed HLS playback failed: {code}");
                }
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(session.is_loaded(), "delayed HLS stream never loaded");
        assert_eq!(
            session
                .mpv
                .get_property_string("file-local-options/access-references")
                .unwrap(),
            "no"
        );
        assert_eq!(
            session
                .mpv
                .get_property_string("file-local-options/demuxer")
                .unwrap(),
            ""
        );

        session.shutdown();
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
    }

    #[test]
    fn mid_probe_rapid_media_switch_cancels_superseded_hook_without_hls_leak() {
        let _guard = HLS_PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let (probe_started_tx, probe_started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let server = thread::spawn(move || {
            let mut slow_handlers = Vec::new();
            let release_rx = Arc::new(Mutex::new(release_rx));
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok((mut socket, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let Ok(raw) = read_request(&mut socket, Duration::from_secs(5), 24 * 1024) else {
                    continue;
                };
                let req = String::from_utf8_lossy(&raw);
                let path = req
                    .split_ascii_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_owned();
                if path == "/slow1.m3u8" {
                    let probe_tx = probe_started_tx.clone();
                    let rel_rx = Arc::clone(&release_rx);
                    slow_handlers.push(thread::spawn(move || {
                        let _ = probe_tx.send(());
                        let _ = rel_rx
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .recv_timeout(Duration::from_secs(10));
                        let body = concat!(
                            "#EXTM3U\n",
                            "#EXT-X-VERSION:3\n",
                            "#EXT-X-TARGETDURATION:1\n",
                            "#EXT-X-MEDIA-SEQUENCE:0\n",
                            "#EXTINF:0.5,\n",
                            "seg0.mp3\n",
                            "#EXT-X-ENDLIST\n",
                        );
                        let _ = write!(
                            socket,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                    }));
                } else if path == "/fast2.mp3" {
                    let body = silent_mp3();
                    let _ = write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(&body);
                } else {
                    let _ = write!(
                        socket,
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                }
            }
            for handle in slow_handlers {
                let _ = handle.join();
            }
        });

        let mut session = Session::new_headless(true).unwrap();
        let mut events = session.events().unwrap();
        let slow_url = format!("http://{addr}/slow1.m3u8");
        session
            .open_remote(
                RemoteMediaRequest {
                    uri: MediaUri::HttpUrl(slow_url.clone()),
                    playback_url: slow_url,
                    title: "Slow HLS".into(),
                    headers: BTreeMap::new(),
                    kind: Kind::Audio,
                    is_live: false,
                    photo: None,
                    subtitles: Vec::new(),
                },
                &Settings::default(),
                0.0,
            )
            .unwrap();

        probe_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first HLS probe worker never contacted upstream");

        // Rapidly switch to a second remote stream while the first probe is still blocked,
        // then release the first probe so its HLS result arrives late.
        let fast_url = format!("http://{addr}/fast2.mp3");
        session
            .open_remote(
                RemoteMediaRequest {
                    uri: MediaUri::HttpUrl(fast_url.clone()),
                    playback_url: fast_url,
                    title: "Fast MP3".into(),
                    headers: BTreeMap::new(),
                    kind: Kind::Audio,
                    is_live: false,
                    photo: None,
                    subtitles: Vec::new(),
                },
                &Settings::default(),
                0.0,
            )
            .unwrap();
        let _ = release_tx.send(());

        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !session.is_loaded() {
            if let Ok(update) = events.try_recv() {
                if let Some(SessionEvent::Error(code)) = session.apply_update(&update) {
                    panic!("rapid switch target failed to load: {code}");
                }
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(session.is_loaded(), "rapid switch target never loaded");
        assert_eq!(
            session
                .mpv
                .get_property_string("file-local-options/access-references")
                .unwrap(),
            "no"
        );
        assert_eq!(
            session
                .mpv
                .get_property_string("file-local-options/demuxer-lavf-format")
                .unwrap(),
            ""
        );

        // Switching from a DirectRemote session to a local non-zlib MKV must clear the
        // pump's relay reference BEFORE `loadfile_with_options` so `demuxer=lavf` survives.
        let dir = crate::test_util::TestDir::new("remote-to-local-mkv");
        let mkv_path = dir.join("local.mkv");
        std::fs::write(
            &mkv_path,
            super::super::tests::build_zlib_subtitle_mkv("cue1", "cue2"),
        )
        .unwrap();
        session.mpv_has_zlib = false;
        session
            .load(&mkv_path, Some(Kind::Audio), None, 0.0, true)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !session.is_loaded() {
            if let Ok(update) = events.try_recv() {
                if let Some(SessionEvent::Error(code)) = session.apply_update(&update) {
                    panic!("local MKV after remote switch failed: {code}");
                }
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(session.is_loaded(), "local MKV never loaded");
        assert_eq!(
            session.mpv.get_property_string("current-demuxer").unwrap(),
            "lavf"
        );

        session.shutdown();
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
    }

    #[test]
    fn hls_probe_budget_exhaustion_falls_back_and_preserves_non_zlib_mkv_lavf_demuxer() {
        let _guard = HLS_PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        struct ProbeSlotHolders {
            release: Vec<mpsc::Sender<()>>,
            handles: Vec<thread::JoinHandle<()>>,
        }
        impl Drop for ProbeSlotHolders {
            fn drop(&mut self) {
                for tx in self.release.drain(..) {
                    let _ = tx.send(());
                }
                for h in self.handles.drain(..) {
                    let _ = h.join();
                }
            }
        }

        let mut holders = ProbeSlotHolders {
            release: Vec::new(),
            handles: Vec::new(),
        };
        for _ in 0..budget::HLS_PROBE_WORKERS_GLOBAL {
            let (tx, rx) = mpsc::channel();
            let handle = spawn_thread(ThreadRole::HlsProbeWorker, move || {
                let _ = rx.recv_timeout(Duration::from_secs(15));
            })
            .expect("fill HlsProbeWorker budget slot");
            holders.release.push(tx);
            holders.handles.push(handle);
        }
        assert!(
            spawn_thread(ThreadRole::HlsProbeWorker, || {}).is_err(),
            "all HlsProbeWorker slots should be exhausted"
        );

        let mkv_bytes = Arc::new(super::super::tests::build_zlib_subtitle_mkv(
            "remote-utf8",
            "remote-ass",
        ));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let mkv_bg = Arc::clone(&mkv_bytes);
        let server = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let Ok((mut socket, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                if read_request(&mut socket, Duration::from_secs(5), 24 * 1024).is_err() {
                    continue;
                }
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: video/x-matroska\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    mkv_bg.len()
                );
                let _ = socket.write_all(&mkv_bg);
            }
        });

        let mut session = Session::new_headless(true).unwrap();
        session.mpv_has_zlib = false;
        let mut events = session.events().unwrap();
        let playback_url = format!("http://{addr}/episode.mkv");
        session
            .open_remote(
                RemoteMediaRequest {
                    uri: MediaUri::HttpUrl(playback_url.clone()),
                    playback_url,
                    title: "Episode 01.mkv".into(),
                    headers: BTreeMap::new(),
                    kind: Kind::Audio,
                    is_live: false,
                    photo: None,
                    subtitles: Vec::new(),
                },
                &Settings::default(),
                0.0,
            )
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !session.is_loaded() {
            if let Ok(update) = events.try_recv() {
                if let Some(SessionEvent::Error(code)) = session.apply_update(&update) {
                    panic!("remote MKV failed under HlsProbeWorker exhaustion: {code}");
                }
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(
            session.is_loaded(),
            "remote MKV must still load via WouldBlock fallback"
        );
        assert_eq!(
            session.mpv.get_property_string("current-demuxer").unwrap(),
            "lavf",
            "WouldBlock HLS fallback must preserve file-local demuxer=lavf for non-zlib MKV"
        );
        assert_eq!(
            session
                .mpv
                .get_property_string("file-local-options/access-references")
                .unwrap(),
            "no"
        );
        assert_eq!(
            session
                .mpv
                .get_property_string("file-local-options/demuxer-lavf-format")
                .unwrap(),
            ""
        );
        assert_eq!(
            session
                .mpv
                .get_property_string("file-local-options/demuxer-lavf-o")
                .unwrap(),
            ""
        );

        session.shutdown();
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
        drop(holders);
    }
}
