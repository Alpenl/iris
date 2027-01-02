//! Sequence commands without blocking the media event loop.
use super::audio_output::{AudioOutput, Progress as OutputProgress};
use super::color::adjustment;
use super::{
    Error, Observed, decoder,
    levels::{self, Change, Write},
};
mod ab_loop;
mod chapter;
mod line;
mod switch;
use iris_core::{Action, Command, Receipt, SubtitleAction};
use iris_mpv::{Event, Format, Mpv, Value};
use std::{
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};
use switch::{Progress, Request, ResumeClock, Switch};

// Temporary observers have a per-command id distinct from the normal
// property subscriptions. A late value must not change the playback state.
pub(super) const LINE_OBSERVER: u64 = 1 << 63;
const BUSY_WAIT: Duration = Duration::from_millis(10);

// One outstanding transport command per session. The client can deliver
// its receipt after newer observations. Never use a receipt as a clock.
#[derive(Default)]
pub(super) struct Receipts {
    // mpv request IDs belong to individual writes. A user command can
    // span multiple writes, retries or a later resume-clock check.
    // `last` is strictly the monotonic request-ID allocator; each in-flight
    // operation tracks its own expected reply ID.
    active: Option<Command>,
    deferred: Option<Command>,
    pub(super) finished: Vec<Receipt>,
    pub(super) output: AudioOutput,
    last: u64,
    pending: Option<PendingReply>,
    pause: Option<PauseChange>,
    switching: Option<Switch>,
    resume_clock: Option<ResumeClock>,
    motion: Option<Motion>,
    line: Option<line::Preparation>,
    paused_chapter: Option<chapter::Paused>,
    loop_change: Option<ab_loop::Change>,
    levels: Option<Change>,
    subtitle: Option<SubtitleWrite>,
    decoding: Option<(decoder::Change, u64)>,
    adjustment: Option<(adjustment::Change, u64)>,
}

struct PendingReply {
    id: u64,
    action: Action,
}

/// A timed-out write may still execute. Wait for its reply before
/// subscribing again so the initial observation samples the completed write.
enum PauseWait {
    Target(bool),
    LateReply,
    FreshSample,
}

struct PauseChange {
    wait: PauseWait,
    deadline: Instant,
}

impl PauseChange {
    fn new(target: bool) -> Self {
        Self {
            wait: PauseWait::Target(target),
            deadline: Instant::now() + Duration::from_secs(3),
        }
    }

    fn confirmed(&self, current: &Observed, event: &Event) -> bool {
        let sample = match event {
            Event::PropertyChange {
                name,
                value: Value::Flag(paused),
                ..
            } if name == "pause" => Some(*paused),
            _ => None,
        };
        match self.wait {
            PauseWait::Target(target) => sample.unwrap_or(current.state.paused) == target,
            PauseWait::LateReply => false,
            PauseWait::FreshSample => sample.is_some(),
        }
    }
}

struct SubtitleWrite {
    action: Action,
    edit: super::subtitles::Edit,
    deadline: Instant,
}

/// mpv can merge consecutive backsteps and a seek clears the native
/// frame counter before it pauses. A command reply alone cannot release
/// the next input in either case.
struct Motion {
    action: Action,
    origin: Duration,
    deadline: Instant,
    waiting: Waiting,
}

enum Waiting {
    NextFrame,
    Seek,
    CheckingLine(u64),
    CheckingClock(u64),
    Confirmed,
    Rejected,
    Restart,
    Settled,
}

impl Motion {
    fn line_observer(&self) -> Option<u64> {
        match self.waiting {
            Waiting::CheckingLine(id) => Some(id),
            _ => None,
        }
    }

    fn begin(action: Action, position: Duration, now: Instant) -> Option<Self> {
        let waiting = match action {
            Action::Replay
            | Action::Seek(_)
            | Action::SeekBy(_)
            | Action::Subtitle(SubtitleAction::SeekLine { .. })
            | Action::FrameBack
            | Action::NextChapter
            | Action::PrevChapter => Waiting::Seek,
            Action::FrameForward => Waiting::NextFrame,
            _ => return None,
        };
        Some(Self {
            action,
            origin: position,
            deadline: now + Duration::from_secs(3),
            waiting,
        })
    }

    fn read_clock(&mut self, event: &Event, current: &mut Observed, now: Instant) {
        let Event::GetPropertyReply {
            id,
            name,
            value,
            error,
        } = event
        else {
            return;
        };
        if !matches!(self.waiting, Waiting::CheckingClock(read) if read == *id) {
            return;
        }
        if now < self.deadline
            && name == "time-pos"
            && *error == 0
            && let Value::Double(clock) = value
            && let Ok(position) = Duration::try_from_secs_f64(*clock)
        {
            current.state.position = position;
            self.waiting = Waiting::Confirmed;
        } else {
            self.waiting = Waiting::Rejected;
        }
    }

    fn observe(&mut self, event: &Event) {
        match event {
            Event::PropertyChange {
                id,
                name,
                value: Value::Flag(false),
            } if name == "seeking" && self.line_observer() == Some(*id) => {
                self.waiting = Waiting::Rejected;
            }
            Event::Seek if !matches!(self.waiting, Waiting::NextFrame) => {
                self.waiting = Waiting::Restart;
            }
            Event::PropertyChange {
                name,
                value: Value::Flag(true),
                ..
            } if name == "pause" && matches!(self.waiting, Waiting::NextFrame) => {
                self.waiting = Waiting::Settled;
            }
            // A forward seek landing directly on `keep-open=yes` EOF may not emit `PlaybackRestart`.
            Event::PlaybackRestart
            | Event::EndFile {
                reason: iris_mpv::EndReason::Eof,
                ..
            } if matches!(self.waiting, Waiting::Restart) => {
                self.waiting = Waiting::Settled;
            }
            Event::PropertyChange {
                name,
                value: Value::Flag(true),
                ..
            } if name == "eof-reached" && matches!(self.waiting, Waiting::Restart) => {
                self.waiting = Waiting::Settled;
            }
            _ => {}
        }
    }

    fn settled(&self, current: &Observed) -> bool {
        if current.seeking {
            return false;
        }
        match self.waiting {
            Waiting::NextFrame => {
                current.state.paused
                    && (current.state.position > self.origin || current.state.ended)
            }
            Waiting::Settled if matches!(self.action, Action::Subtitle(_)) => false,
            Waiting::Settled | Waiting::Confirmed => {
                !matches!(self.action, Action::FrameBack | Action::FrameForward)
                    || current.state.paused
            }
            _ => false,
        }
    }
}

#[derive(Debug, PartialEq)]
enum Reply {
    Stale,
    Done,
    Rejected(Action),
    Retire,
    Resume,
}

// Resolve only at dispatch, after the previous seek has restarted. During
// a paused audio reconfiguration mpv's relative seek base can differ from
// the displayed frame. While playing, leave the advancing clock to mpv.
fn seek_at_dispatch(action: Action, observed: &Observed) -> Action {
    let Action::SeekBy(seconds) = action else {
        return action;
    };
    if !observed.state.paused {
        return action;
    }
    let delta = Duration::from_secs(u64::from(seconds.unsigned_abs()));
    let position = observed.state.position;
    let target = if seconds < 0 {
        position.saturating_sub(delta)
    } else {
        position.saturating_add(delta)
    };
    Action::Seek(target.min(observed.state.duration.unwrap_or(Duration::MAX)))
}

// At natural EOF, libmpv's `frame-back-step` can leave the clock on a
// post-video audio timestamp (e.g. 5.96s after a 5.95s final frame) so the
// next backstep lands on the same final frame again. Pausing and seeking to
// `duration` clamps cleanly onto the final video frame PTS.
fn eof_frame_back_target(observed: &Observed) -> Option<(bool, Duration)> {
    observed
        .state
        .ended
        .then_some(observed.state.duration)
        .flatten()
        .map(|duration| (!observed.state.paused, duration))
}

impl Receipts {
    pub(super) fn settle(&mut self, failed: Option<Action>) {
        if failed.is_some() {
            self.paused_chapter = None;
        }
        if failed.is_none() && !self.ready() {
            return;
        }
        let Some(command) = self.active.take() else {
            return;
        };
        if failed.is_some() {
            self.finished.push(Receipt::Rejected(command));
        } else if self.resume_clock.is_some()
            && matches!(
                command.action(),
                Action::CycleAudio | Action::SelectAudio(_)
            )
            && self.deferred.is_none()
        {
            self.deferred = Some(command);
        } else {
            self.finished.push(Receipt::Applied(command));
        }
    }

    fn finish_resume(&mut self, failed: bool) {
        if let Some(command) = self.deferred.take() {
            let receipt = if failed {
                Receipt::Rejected
            } else {
                Receipt::Applied
            };
            self.finished.push(receipt(command));
        }
    }

    pub(super) fn idle_wait(&self) -> Duration {
        if self.switching.is_some()
            || self.output.busy()
            || self.adjustment.is_some()
            || self
                .line
                .as_ref()
                .is_some_and(line::Preparation::awaiting_cache_read)
        {
            BUSY_WAIT
        } else {
            Duration::from_millis(250)
        }
    }

    fn restoring(&self) -> bool {
        self.switching.as_ref().is_some_and(Switch::restoring)
            || self.subtitle.as_ref().is_some_and(|write| {
                matches!(write.edit, super::subtitles::Edit::DisableRevokedTrack)
            })
    }

    pub(super) fn observe(
        &mut self,
        client: &Mpv,
        current: &mut Observed,
        event: &Event,
    ) -> Result<Option<Action>, Error> {
        let now = Instant::now();
        if let Some(motion) = &mut self.motion {
            let observer = motion.line_observer();
            motion.observe(event);
            motion.read_clock(event, current, now);
            if let Some(id) = observer
                && motion.line_observer().is_none()
            {
                client.unobserve_property(id).map_err(|_| Error::Decoder)?;
            }
        }
        if let Some(line) = &mut self.line {
            line.observe(current, event, now);
        }
        self.chapter_event(event);
        self.output.observe(event, now);
        self.audio_event(event, current, now);
        if let Some((change, serial)) = &mut self.adjustment {
            change.observe(*serial, event);
            return Ok(None);
        }
        if let Some((change, serial)) = &mut self.decoding {
            change.observe(*serial, event);
            return Ok(None);
        }
        if self.loop_change.is_some() {
            return self.observe_loop(current, event, |id, request| {
                request.send(client, id).is_ok()
            });
        }
        if let Event::CommandReply { id, error } = *event
            && id > 1
        {
            match self.reply(id, error) {
                Reply::Retire => return Err(Error::Decoder),
                Reply::Rejected(action) => return Ok(Some(action)),
                Reply::Resume => return Ok(self.set_paused(client, false)),
                Reply::Done | Reply::Stale => {}
            }
        }
        if self.pending.is_none()
            && let Some(pause) = &self.pause
            && now < pause.deadline
            && pause.confirmed(current, event)
        {
            self.pause = None;
        }
        Ok(None)
    }

    fn audio_event(&mut self, event: &Event, current: &mut Observed, now: Instant) {
        if let Some(change) = self.switching.as_mut() {
            change.observe(event, current, now);
        }
        if let Some(clock) = self.resume_clock.as_mut() {
            clock.observe(event, now);
        }
    }

    pub(super) fn dispatch(
        &mut self,
        client: &Mpv,
        current: &mut Observed,
        commands: &Receiver<Command>,
    ) -> Result<Option<Action>, Error> {
        if self.poll_chapter(current, Instant::now(), |id, name, format| {
            client.get_property_async(id, name, format).is_ok()
        }) {
            return Ok(None);
        }
        if self.output.busy() {
            let serial = self.next_id();
            let moving = !current.state.paused && !current.state.ended;
            let progress = self.output.poll(client, serial, moving, Instant::now());
            return self.output_progress(progress, serial);
        }
        if self.loop_change.is_some() {
            return self.poll_loop(Instant::now());
        }
        if self.adjusting() {
            return Ok(self.poll_adjustment(client, current, Instant::now()));
        }
        if self.decoding.is_some() {
            return Ok(self.poll_decoder(current, Instant::now(), |id, request| {
                request.send(client, id).is_ok()
            }));
        }
        if self.switching.is_some() || self.resume_clock.is_some() {
            let restoring = self.switching.as_ref().is_some_and(Switch::restoring);
            let resuming = self.resume_clock.is_some();
            let failure = self.poll_switch(current, Instant::now(), |serial, request| {
                request.send(client, serial).is_ok()
            });
            if resuming && self.resume_clock.is_none() {
                // A speed/level command can be awaiting its own reply.
                self.finish_resume(failure.is_some());
            } else if let Some(failed) = failure {
                // Never let another operation inherit a temporary seek policy.
                // A failed restore retires this isolated client.
                if restoring {
                    return Err(Error::Decoder);
                }
                return Ok(Some(failed));
            }
        }
        if self.line.is_some() {
            return self.poll_line(client, current, Instant::now());
        }
        if let Some(failed) = self.poll_pause(client, current, Instant::now())? {
            return Ok(Some(failed));
        }
        let serial = self.next_id();
        if self.pending.is_none()
            && let Some(motion) = &mut self.motion
        {
            match motion.waiting {
                // A read inside the command dispatch can see seeking=false
                // before mpv executes a queued sub-seek. A new observer is
                // sampled after execute_queued_seek in the next playloop.
                // A boundary is accepted by mpv but emits no Seek.
                Waiting::Seek
                    if matches!(
                        motion.action,
                        Action::Subtitle(SubtitleAction::SeekLine { .. })
                    ) =>
                {
                    let id = LINE_OBSERVER | serial;
                    client
                        .observe_property(id, "seeking", Format::Flag)
                        .map_err(|_| Error::Decoder)?;
                    self.last = serial;
                    motion.waiting = Waiting::CheckingLine(id);
                }
                // On a paused VFR seek mpv can report PlaybackRestart before it
                // replaces the requested time with the actual decoded frame PTS.
                // Resolve the next input only against that frame.
                Waiting::Settled
                    if !current.seeking
                        && (matches!(motion.action, Action::Subtitle(_))
                            || (current.state.paused
                                && current.state.can_step_frames
                                && !current.state.ended)) =>
                {
                    motion.waiting = if client
                        .get_property_async(serial, "time-pos", Format::Double)
                        .is_ok()
                    {
                        self.last = serial;
                        Waiting::CheckingClock(serial)
                    } else {
                        Waiting::Rejected
                    };
                }
                _ => {}
            }
        }
        let observer = self.motion.as_ref().and_then(Motion::line_observer);
        let outcome = self.poll_motion(current, Instant::now());
        if let Some(id) = observer
            && !matches!(outcome, Ok(None))
        {
            client.unobserve_property(id).map_err(|_| Error::Decoder)?;
        }
        if let Some(failed) = outcome? {
            // A native forward step can temporarily unpause the player.
            // A subsequent seek would discard its automatic pause.
            if failed == Action::FrameForward {
                // The user still receives the original rejected action if
                // the backend cannot enqueue the recovery command.
                self.set_paused(client, true);
            }
            return Ok(Some(failed));
        }
        if self.levels.is_some()
            && let Some(failed) =
                self.poll_levels(current, Instant::now(), |id, w| w.send(client, id))
        {
            return Ok(Some(failed));
        }
        if self.subtitle.is_some()
            && let Some(failed) = self.poll_subtitle(current, Instant::now(), |id, args| {
                client.command_with_reply(id, args).is_ok()
            })?
        {
            return Ok(Some(failed));
        }
        if self.ready() {
            self.settle(None);
            if let Ok(command) = commands.try_recv() {
                self.active = Some(command);
                return Ok(self.submit(client, command, current));
            }
        }
        Ok(None)
    }

    fn poll_pause(
        &mut self,
        client: &Mpv,
        current: &mut Observed,
        now: Instant,
    ) -> Result<Option<Action>, Error> {
        let serial = self.next_id();
        let Some(pause) = &mut self.pause else {
            return Ok(None);
        };
        let timed_out = now >= pause.deadline;
        if timed_out {
            if !matches!(pause.wait, PauseWait::Target(_)) {
                // No trustworthy state within the recovery budget. As for
                // subtitle writes, retire this load rather than guess.
                return Err(Error::Decoder);
            }
            self.motion = None;
            pause.wait = PauseWait::LateReply;
            pause.deadline = now + Duration::from_secs(3);
        }
        if matches!(pause.wait, PauseWait::LateReply) && self.pending.is_none() {
            // mpv coalesces changes, but sends every new subscription an
            // initial value. Keep its id distinct from line and color ids.
            let observer = (1 << 62) | serial;
            client
                .unobserve_property(current.pause_observer)
                .and_then(|()| client.observe_property(observer, "pause", Format::Flag))
                .map_err(|_| Error::Decoder)?;
            current.pause_observer = observer;
            self.last = serial;
            pause.wait = PauseWait::FreshSample;
        }
        Ok(timed_out.then_some(Action::Toggle))
    }

    fn poll_subtitle(
        &mut self,
        current: &mut Observed,
        now: Instant,
        issue: impl FnOnce(u64, &[&str]) -> bool,
    ) -> Result<Option<Action>, Error> {
        let Some(write) = self.subtitle.take() else {
            return Ok(None);
        };
        if now >= write.deadline {
            // A timed-out native subtitle write may still execute later in
            // mpv, leaving sid or sub-delay diverged from the host model.
            self.pending = None;
            return Err(Error::Decoder);
        }
        if self.pending.is_none() && current.subtitles.revoked(&write.edit) {
            // The native write succeeded, but its sid may now refer to
            // a different track. Disable it with a fresh budget before
            // admitting another command, and retire if cleanup fails.
            let serial = self.alloc_id();
            if !issue(serial, &["set", "sid", "no"]) {
                return Err(Error::Decoder);
            }
            self.pending = Some(PendingReply {
                id: serial,
                action: write.action,
            });
            self.subtitle = Some(SubtitleWrite {
                action: write.action,
                edit: super::subtitles::Edit::DisableRevokedTrack,
                deadline: now + Duration::from_secs(3),
            });
            return Ok(None);
        }
        if self.pending.is_some() || !current.subtitles.confirmed(&write.edit) {
            self.subtitle = Some(write);
            return Ok(None);
        }
        if !current.subtitles.commit(write.edit) {
            return Ok(Some(write.action));
        }
        Ok(None)
    }

    fn output_progress(
        &mut self,
        progress: OutputProgress,
        serial: u64,
    ) -> Result<Option<Action>, Error> {
        match progress {
            OutputProgress::Sent => {
                self.last = serial;
                Ok(None)
            }
            OutputProgress::Wait | OutputProgress::Applied => Ok(None),
            OutputProgress::Rejected => self
                .active
                .map(Command::action)
                .map(Some)
                .ok_or(Error::Audio),
            OutputProgress::Retire => Err(Error::Audio),
        }
    }

    fn ready(&self) -> bool {
        !self.output.busy()
            && self.pending.is_none()
            && self.pause.is_none()
            && self.switching.is_none()
            && self.motion.is_none()
            && self.line.is_none()
            && self.loop_change.is_none()
            && self.levels.is_none()
            && self.subtitle.is_none()
            && self.decoding.is_none()
            && !self.adjusting()
    }

    pub(super) fn adjusting(&self) -> bool {
        self.adjustment.is_some()
    }

    pub(super) fn adjustment_redraw(&self) -> bool {
        self.adjustment
            .as_ref()
            .is_some_and(|(change, _)| change.redraw())
    }

    pub(super) fn adjustment_presented(&mut self, now: Instant) -> bool {
        let Some((change, _)) = self.adjustment.take_if(|(change, _)| change.presented(now)) else {
            return false;
        };
        self.settle(change.restoring().then(|| change.action()));
        true
    }

    fn poll_adjustment(
        &mut self,
        client: &Mpv,
        current: &mut Observed,
        now: Instant,
    ) -> Option<Action> {
        loop {
            let serial = self.next_id();
            let (change, expected) = self.adjustment.as_mut()?;
            match change.poll(current, now) {
                adjustment::Progress::Send(request) => {
                    let sent = request.send(client, serial);
                    change.sent(request, sent);
                    if sent {
                        *expected = serial;
                        self.last = serial;
                        return None;
                    }
                    // A failed enqueue may need to undo an earlier write.
                    // A failed undo disables the controls for this load.
                }
                adjustment::Progress::Wait => return None,
                adjustment::Progress::Unconfirmed => {
                    current.adjustments.disable();
                    break;
                }
                adjustment::Progress::Reject => break,
            }
        }
        self.adjustment.take().map(|(change, _)| change.action())
    }

    pub(super) fn decoder_action(&self) -> Option<Action> {
        self.decoding.as_ref().map(|(change, _)| change.action)
    }

    fn poll_decoder(
        &mut self,
        current: &mut Observed,
        now: Instant,
        issue: impl FnOnce(u64, decoder::Request) -> bool,
    ) -> Option<Action> {
        let id = self.next_id();
        let (change, expected) = self.decoding.as_mut()?;
        match change.poll(current, now) {
            decoder::Progress::Wait => return None,
            decoder::Progress::Applied => {
                self.decoding = None;
                return None;
            }
            decoder::Progress::Send(request) if issue(id, request) => {
                *expected = id;
                self.last = id;
                return None;
            }
            decoder::Progress::Rejected | decoder::Progress::Send(_) => {}
        }
        self.decoding.take().map(|(change, _)| change.action)
    }

    fn poll_motion(&mut self, current: &Observed, now: Instant) -> Result<Option<Action>, Error> {
        let Some(motion) = self.motion.as_ref() else {
            return Ok(None);
        };
        // A native sub-seek shares its deadline with frame preparation.
        // It can still be queued when the budget expires. The same client
        // must not attribute that later Seek or Restart to the next input.
        if now >= motion.deadline
            && matches!(
                motion.action,
                Action::Subtitle(SubtitleAction::SeekLine { .. })
            )
            && (self.pending.is_some()
                || current.seeking
                || !matches!(motion.waiting, Waiting::Confirmed | Waiting::Rejected))
        {
            return Err(Error::Decoder);
        }
        // Recheck the deadline even if both the reply and the restart
        // arrived in this poll. A late receipt cannot confirm a new mark.
        if now >= motion.deadline || matches!(motion.waiting, Waiting::Rejected) {
            // Replay may have already queued its resume. The pause fence
            // still owns that write even if the seek itself timed out.
            if self.pause.is_none() {
                self.pending = None;
            }
            return Ok(self.motion.take().map(|motion| motion.action));
        }
        if self.pending.is_none() && motion.settled(current) {
            // An independent A–B loop restart can also produce Seek and
            // PlaybackRestart. Confirm the direction and the track actually
            // selected at dispatch before attributing the motion to a line.
            if let Action::Subtitle(request @ SubtitleAction::SeekLine { forward, .. }) =
                motion.action
                && ((if forward {
                    current.state.position <= motion.origin
                } else {
                    current.state.position >= motion.origin
                }) || current.subtitles.resolve_line(
                    request,
                    motion.origin,
                    current.state.duration,
                ) != Some(motion.action))
            {
                return Ok(self.motion.take().map(|motion| motion.action));
            }
            self.motion = None;
        }
        Ok(None)
    }

    fn poll_switch(
        &mut self,
        current: &Observed,
        now: Instant,
        issue: impl FnOnce(u64, Request) -> bool,
    ) -> Option<Action> {
        let serial = self.next_id();
        let (action, progress) = if let Some(change) = self.switching.as_mut() {
            (
                change.action,
                change.poll(current, self.pending.is_some(), now),
            )
        } else {
            let clock = self.resume_clock.as_mut()?;
            (clock.action, clock.poll(current, now, serial))
        };
        match progress {
            Progress::Wait => return None,
            Progress::Done => {
                self.switching = None;
                self.resume_clock = None;
                return None;
            }
            Progress::CheckOnResume(target) => {
                self.switching = None;
                self.resume_clock = Some(ResumeClock::new(target, action, now));
                return None;
            }
            Progress::Send(request) => {
                self.last = serial;
                if issue(serial, request) {
                    if let Some(change) = self.switching.as_mut() {
                        change.sent(serial);
                    }
                    if !matches!(request, Request::SampleRate | Request::Clock) {
                        self.pending = Some(PendingReply { id: serial, action });
                    }
                    return None;
                }
            }
            Progress::Reject => {}
        }
        if self.switching.is_some() {
            self.pending = None;
        }
        self.resume_clock = None;
        self.switching = None;
        Some(action)
    }

    fn poll_levels(
        &mut self,
        current: &Observed,
        now: Instant,
        issue: impl FnOnce(u64, Write) -> bool,
    ) -> Option<Action> {
        let id = self.next_id();
        let change = self.levels.as_mut()?;
        match change.poll(&current.state, self.pending.is_some(), now) {
            levels::Progress::Wait => return None,
            levels::Progress::Done => {
                self.levels = None;
                return None;
            }
            levels::Progress::Send(write) if issue(id, write) => {
                self.last = id;
                self.pending = Some(PendingReply {
                    id,
                    action: change.action,
                });
                return None;
            }
            levels::Progress::Send(_) | levels::Progress::Reject => {}
        }
        self.pending = None;
        self.levels.take().map(|change| change.action)
    }

    fn next_id(&self) -> u64 {
        // 0 ignores replies and 1 is reserved for loadfile.
        self.last.wrapping_add(1).max(2)
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id();
        self.last = id;
        id
    }

    fn reply(&mut self, id: u64, error: i32) -> Reply {
        if self.pending.as_ref().is_none_or(|pending| pending.id != id) {
            return Reply::Stale;
        }
        let action = self.pending.take().unwrap().action;
        if error < 0 {
            let restoring = self.restoring();
            self.motion = None;
            self.levels = None;
            self.subtitle = None;
            self.pause = None;
            self.switching = None;
            return if restoring {
                Reply::Retire
            } else {
                Reply::Rejected(action)
            };
        }
        if action == Action::Replay {
            Reply::Resume
        } else {
            Reply::Done
        }
    }

    fn set_paused(&mut self, client: &Mpv, paused: bool) -> Option<Action> {
        // Replay resumes after the seek reply. Keep later input fenced until
        // the restart event, pause observation, and this reply have arrived.
        debug_assert!(self.pending.is_none() && self.switching.is_none());
        let id = self.next_id();
        let value = if paused { "yes" } else { "no" };
        if client
            .command_with_reply(id, &["set", "pause", value])
            .is_err()
        {
            self.motion = None;
            self.pause = None;
            return Some(Action::Toggle);
        }
        self.last = id;
        self.pending = Some(PendingReply {
            id,
            action: Action::Toggle,
        });
        self.pause = Some(PauseChange::new(paused));
        None
    }

    fn submit(
        &mut self,
        client: &Mpv,
        command: Command,
        observed: &mut Observed,
    ) -> Option<Action> {
        debug_assert!(self.ready());
        let action = command.action();
        self.chapter_command(action, observed);
        let id = self.next_id();
        let resolved = if let Action::Subtitle(request @ SubtitleAction::SeekLine { .. }) = action {
            let Some(target) = observed.subtitles.resolve_line(
                request,
                observed.state.position,
                observed.state.duration,
            ) else {
                return Some(action);
            };
            target
        } else {
            action
        };
        let queued = match seek_at_dispatch(resolved, observed) {
            Action::Toggle => return self.set_paused(client, !observed.state.paused),
            Action::Replay => client.command_with_reply(id, &["seek", "0", "absolute+exact"]),
            Action::Seek(at) => client.command_with_reply(
                id,
                &["seek", &at.as_secs_f64().to_string(), "absolute+exact"],
            ),
            Action::SeekBy(seconds) => {
                client.command_with_reply(id, &["seek", &seconds.to_string(), "relative+exact"])
            }
            // A queued input can outlive the last playable frame.
            Action::FrameForward if observed.state.ended => return Some(action),
            Action::FrameForward | Action::FrameBack if !observed.can_step_frames() => {
                return Some(action);
            }
            Action::FrameForward => client.command_with_reply(id, &["frame-step"]),
            Action::FrameBack => {
                if let Some((pause_first, duration)) = eof_frame_back_target(observed) {
                    if pause_first && client.command_async(&["set", "pause", "yes"]).is_err() {
                        return Some(action);
                    }
                    client.command_with_reply(
                        id,
                        &[
                            "seek",
                            &duration.as_secs_f64().to_string(),
                            "absolute+exact",
                        ],
                    )
                } else {
                    client.command_with_reply(id, &["frame-back-step"])
                }
            }
            // Keep the direction relative until the worker has settled the
            // previous motion. Native previous also restarts a long chapter.
            Action::PrevChapter if observed.state.chapter.is_some() => {
                client.command_with_reply(id, &["add", "chapter", "-1"])
            }
            Action::NextChapter if observed.state.chapter.is_some_and(|c| c.ordinal < c.count) => {
                client.command_with_reply(id, &["add", "chapter", "1"])
            }
            Action::PrevChapter | Action::NextChapter => return Some(action),
            Action::CycleAbLoop | Action::ClearAbLoop => {
                return self.start_loop(action, observed, |id, request| {
                    request.send(client, id).is_ok()
                });
            }
            Action::AudioOutput(request) => {
                return (observed.seeking || !self.output.begin(request, Instant::now()))
                    .then_some(action);
            }
            Action::AudioEffects { device, effects } => {
                return (observed.seeking
                    || !self.output.begin_effects(device, effects, Instant::now()))
                .then_some(action);
            }
            Action::Subtitle(request @ SubtitleAction::SeekLine { .. })
                if line::Preparation::needed(observed) =>
            {
                return self.start_line(client, request, observed.state.position);
            }
            Action::Subtitle(SubtitleAction::SeekLine { forward, .. }) => {
                client.command_with_reply(id, &["sub-seek", if forward { "1" } else { "-1" }])
            }
            Action::Subtitle(_) => {
                let Some(edit) = observed.subtitles.prepare(command) else {
                    return Some(action);
                };
                let Some(write) = observed.subtitles.player_write(&edit) else {
                    return (!observed.subtitles.commit(edit)).then_some(action);
                };
                let queued = client.command_with_reply(id, &write.each_ref().map(String::as_str));
                if queued.is_ok() {
                    self.subtitle = Some(SubtitleWrite {
                        action,
                        edit,
                        deadline: Instant::now() + Duration::from_secs(3),
                    });
                }
                queued
            }
            Action::VideoAdjust(target) => {
                let now = Instant::now();
                let Some(change) = adjustment::Change::new(target, observed, now) else {
                    return Some(action);
                };
                self.adjustment = Some((change, 0));
                return self.poll_adjustment(client, observed, now);
            }
            Action::Hwdec(_) | Action::Deinterlace(_) => {
                let now = Instant::now();
                let Some(change) = decoder::Change::new(action, observed, now) else {
                    return Some(action);
                };
                self.decoding = Some((change, 0));
                return self.poll_decoder(observed, now, |id, request| {
                    request.send(client, id).is_ok()
                });
            }
            Action::Volume(_)
            | Action::Mute(_)
            | Action::VolumeBoost(_)
            | Action::AudioDelayMs(_)
            | Action::SpeedPercent(_)
            | Action::PitchCorrection(_) => {
                let Some(change) = Change::new(action, &observed.state, Instant::now()) else {
                    return Some(action);
                };
                self.levels = Some(change);
                return self.poll_levels(observed, Instant::now(), |id, w| w.send(client, id));
            }
            Action::Video(change) => {
                // Local presentation work has no mpv command receipt.
                let Some(previous) = observed.layout().filter(|_| observed.has_frame) else {
                    return Some(action);
                };
                observed.transform.apply(change);
                // A no-op reset on a paused frame may never draw again.
                if observed.layout() != Some(previous) || !observed.pending_video.is_empty() {
                    observed.pending_video.push(command);
                    self.active = None;
                }
                return None;
            }
            Action::CycleAudio | Action::SelectAudio(_) => {
                let Some(target) = observed.audio_target(action) else {
                    return Some(action);
                };
                if Some(target) == observed.aid {
                    // An already selected track does not trigger a reconfiguration.
                    return None;
                }
                let now = Instant::now();
                // A new selection supersedes a previously selected paused
                // track. Its deferred clock no longer belongs to this route.
                self.resume_clock = None;
                self.finish_resume(false);
                self.switching = Some(Switch::new(target, observed.track_revision, action, now));
                return self.poll_switch(observed, now, |serial, request| {
                    request.send(client, serial).is_ok()
                });
            }
        };
        if queued.is_err() {
            return Some(action);
        }
        self.last = id;
        self.pending = Some(PendingReply { id, action });
        self.motion = Motion::begin(resolved, observed.state.position, Instant::now());
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(receipts: &mut Receipts, action: Action) -> u64 {
        assert!(receipts.ready());
        let id = receipts.alloc_id();
        receipts.pending = Some(PendingReply { id, action });
        id
    }

    fn set_tracks(c: &mut Observed, ids: &[u32], active: &str) {
        c.property("track-list", crate::worker::tests::audio_tracks(ids));
        if !active.is_empty() {
            c.property("aid", Value::Str(active.into()));
        }
    }

    fn session_for(state: iris_core::State) -> iris_core::Session {
        let mut s = iris_core::Session::default();
        let id = s.begin().unwrap();
        assert!(s.observe(id, state));
        s
    }

    #[test]
    fn rejected_native_caption_writes_preserve_the_confirmed_pair_and_delay() {
        use super::super::subtitles::{SubtitleInput, SubtitleTrack, Subtitles};
        use iris_core::SubtitleSlot::Primary;
        let session = session_for(iris_core::State::default());
        let command = |change| session.command(Action::Subtitle(change)).unwrap();
        let attach = command(SubtitleAction::Attach(Primary));
        let input = SubtitleInput::default();
        let track = SubtitleTrack::parse("lrc", "[00:00]opening").unwrap();
        input.enqueue(attach, track, || Ok(())).unwrap();
        let mut current = Observed {
            subtitles: Subtitles::new(attach.id(), input),
            ..Observed::default()
        };
        current.subtitles.embedded_tracks(&[iris_mpv::Track {
            kind: iris_mpv::TrackKind::Subtitle,
            id: 3,
            language: "es".into(),
            title: String::new(),
        }]);
        assert!(current.subtitles.apply(attach));
        let before = current.subtitles.snapshot(Duration::ZERO);
        assert_eq!(before.primary.as_deref(), Some("opening"));
        let client = super::super::open(0.into()).unwrap();
        let mut receipts = Receipts::default();
        for change in [
            before.select_embedded(Some(3)),
            SubtitleAction::DelayByMs(200),
        ] {
            let cmd = command(change);
            receipts.active = Some(cmd);
            assert_eq!(receipts.submit(&client, cmd, &mut current), None);
            let serial = receipts.last;
            assert_eq!(receipts.reply(serial.wrapping_sub(1), 0), Reply::Stale);
            assert!(!receipts.ready());
            assert_eq!(current.subtitles.snapshot(Duration::ZERO), before);
            assert_eq!(receipts.reply(serial, -1), Reply::Rejected(cmd.action()));
            receipts.settle(Some(cmd.action()));
            assert_eq!(receipts.finished.pop(), Some(Receipt::Rejected(cmd)));
            assert!(receipts.ready());
            assert_eq!(current.subtitles.snapshot(Duration::ZERO), before);
        }
        // The native write was accepted, but the menu has been replaced.
        // A second, distinct write must disable the unverified new sid.
        let cmd = command(before.select_embedded(Some(3)));
        receipts.active = Some(cmd);
        assert_eq!(receipts.submit(&client, cmd, &mut current), None);
        let old = receipts.last;
        current.subtitles.embedded_tracks(&[iris_mpv::Track {
            kind: iris_mpv::TrackKind::Subtitle,
            id: 3,
            language: "ja".into(),
            title: String::new(),
        }]);
        current.subtitles.embedded_selected(Some(3));
        let (_, queue) = std::sync::mpsc::sync_channel(1);
        assert_eq!(receipts.reply(old, 0), Reply::Done);
        assert_eq!(receipts.dispatch(&client, &mut current, &queue), Ok(None));
        assert_ne!(old, receipts.last);
        assert_eq!(receipts.reply(old, 0), Reply::Stale);
        assert_eq!(receipts.reply(receipts.last, 0), Reply::Done);
        assert_eq!(receipts.dispatch(&client, &mut current, &queue), Ok(None));
        assert!(!receipts.ready());
        current.subtitles.embedded_selected(None);
        let failure = receipts.dispatch(&client, &mut current, &queue).unwrap();
        assert_eq!(failure, Some(cmd.action()));
        receipts.settle(failure);
        assert_eq!(receipts.finished, [Receipt::Rejected(cmd)]);
        assert_eq!(
            current.subtitles.snapshot(Duration::ZERO).primary,
            before.primary
        );
    }

    #[test]
    fn a_paused_frame_read_cannot_accept_a_stale_invalid_or_expired_time() {
        let now = Instant::now();
        let mut current = Observed::default();
        current.state.paused = true;
        let mut motion = Motion::begin(Action::SeekBy(2), Duration::ZERO, now).unwrap();
        let time = |id, t| answer(id, "time-pos", Value::Double(t));
        motion.waiting = Waiting::CheckingClock(5);
        motion.read_clock(&time(4, 1.0), &mut current, now);
        assert!(!motion.settled(&current));
        motion.observe(&Event::Seek);
        motion.read_clock(&time(5, 2.0), &mut current, now);
        assert!(!motion.settled(&current));
        motion.waiting = Waiting::CheckingClock(6);
        motion.read_clock(&time(6, f64::NAN), &mut current, now);
        assert!(matches!(motion.waiting, Waiting::Rejected));
        motion.waiting = Waiting::CheckingClock(7);
        motion.read_clock(&time(7, 2.1), &mut current, motion.deadline);
        assert!(matches!(motion.waiting, Waiting::Rejected));
        assert_eq!(current.state.position, Duration::ZERO);
        motion.waiting = Waiting::CheckingClock(8);
        motion.read_clock(&time(8, 3.0), &mut current, now);
        assert!(motion.settled(&current));
        assert_eq!(current.state.position, Duration::from_secs(3));
    }

    #[test]
    fn an_unconfirmed_native_line_never_releases_the_next_input_on_timeout() {
        let now = Instant::now();
        let current = Observed::default();
        let action = Action::Subtitle(SubtitleAction::SeekLine {
            revision: 1,
            forward: true,
        });
        for (pending, waiting) in [
            (true, Waiting::Seek),
            (false, Waiting::Seek),
            (false, Waiting::CheckingLine(LINE_OBSERVER | 3)),
            (false, Waiting::Restart),
            (false, Waiting::CheckingClock(4)),
        ] {
            let mut r = Receipts::default();
            let id = started(&mut r, action);
            if !pending {
                assert_eq!(r.reply(id, 0), Reply::Done);
            }
            // Most of the budget was used to prepare the paused frame.
            let deadline = now + Duration::from_millis(1);
            r.motion = Some(Motion {
                action,
                origin: Duration::from_millis(1400),
                deadline,
                waiting,
            });
            assert!(r.poll_motion(&current, now).unwrap().is_none() && !r.ready());
            assert_eq!(r.poll_motion(&current, deadline), Err(Error::Decoder));
            assert!(!r.ready());
        }
    }

    #[test]
    fn a_false_seeking_read_cannot_reject_a_queued_subtitle_seek() {
        let now = Instant::now();
        let mut current = Observed::default();
        current.state.duration = Some(Duration::from_secs(5));
        current.subtitles.embedded_tracks(&[iris_mpv::Track {
            kind: iris_mpv::TrackKind::Subtitle,
            id: 1,
            title: String::new(),
            language: String::new(),
        }]);
        current.subtitles.embedded_selected(Some(1));
        let action = Action::Subtitle(
            current
                .subtitles
                .snapshot(Duration::ZERO)
                .seek_line(true, current.state.duration)
                .unwrap(),
        );
        let mut r = Receipts::default();
        let id = started(&mut r, action);
        r.motion = Motion::begin(action, Duration::ZERO, now);
        assert_eq!(r.reply(id, 0), Reply::Done);
        let observation = (id + 1) | LINE_OBSERVER;
        let flag = |id| Event::PropertyChange {
            id,
            name: "seeking".into(),
            value: Value::Flag(false),
        };
        r.motion.as_mut().unwrap().waiting = Waiting::CheckingLine(observation);
        r.motion.as_mut().unwrap().observe(&flag(observation - 1));
        r.motion
            .as_mut()
            .unwrap()
            .observe(&answer(id + 1, "seeking", Value::Flag(false)));
        assert!(r.poll_motion(&current, now).unwrap().is_none() && !r.ready());
        let motion = r.motion.as_mut().unwrap();
        motion.observe(&Event::Seek);
        motion.observe(&flag(observation));
        motion.observe(&answer(5, "seeking", Value::Flag(false)));
        assert!(!motion.settled(&Observed::default()));
        motion.observe(&Event::PlaybackRestart);
        assert!(!motion.settled(&current));
        motion.waiting = Waiting::CheckingClock(6);
        motion.read_clock(
            &answer(6, "time-pos", Value::Double(2.0)),
            &mut current,
            now,
        );
        assert!(r.poll_motion(&current, now).unwrap().is_none() && r.ready());
        // A loop back to 2s is not a successful forward line from 4s.
        r.motion = Motion::begin(action, Duration::from_secs(4), now);
        r.motion.as_mut().unwrap().waiting = Waiting::Confirmed;
        assert_eq!(r.poll_motion(&current, now).unwrap(), Some(action));
        current.subtitles.embedded_selected(None);
        current.subtitles.embedded_selected(Some(1));
        r.motion = Motion::begin(action, Duration::ZERO, now);
        r.motion.as_mut().unwrap().waiting = Waiting::Confirmed;
        assert_eq!(r.poll_motion(&current, now).unwrap(), Some(action));
        r.motion = Motion::begin(action, Duration::ZERO, now);
        let motion = r.motion.as_mut().unwrap();
        motion.waiting = Waiting::CheckingLine(observation + 1);
        motion.observe(&flag(observation + 1));
        assert_eq!(r.poll_motion(&current, now).unwrap(), Some(action));
        assert!(r.ready());
    }

    #[test]
    fn decoder_writes_and_readbacks_own_one_receipt_even_after_a_timeout() {
        use iris_core::DeinterlaceMode;
        let (now, action) = (Instant::now(), Action::Deinterlace(DeinterlaceMode::Yes));
        let mut c = Observed {
            loaded: true,
            has_frame: true,
            ..Observed::default()
        };
        c.state.can_step_frames = true;
        c.property("vid", Value::Str("3".into()));
        c.property("deinterlace", Value::Str("no".into()));
        c.decoder.publish(&mut c.state, None);
        let session = session_for(c.state);
        let (mut r, mut old) = (Receipts::default(), 0);
        for (queued, complete) in [(false, false), (true, false), (true, true)] {
            let command = session.command(action).unwrap();
            assert!(r.ready());
            r.active = Some(command);
            r.decoding = decoder::Change::new(action, &c, now).map(|change| (change, 0));
            assert_eq!(r.decoder_action(), Some(action));
            let mut failed = r.poll_decoder(&mut c, now, |_, req| {
                assert_eq!(req, decoder::Request::Set("deinterlace", "yes"));
                queued
            });
            if queued {
                let write = r.last;
                assert!(write > old);
                r.decoding.as_mut().unwrap().0.observe(
                    write,
                    &Event::CommandReply {
                        id: write,
                        error: 0,
                    },
                );
                c.property("deinterlace", Value::Str("yes".into()));
                assert_eq!(
                    r.poll_decoder(&mut c, now, |_, req| {
                        assert_eq!(req, decoder::Request::Read("deinterlace"));
                        true
                    }),
                    None
                );
                let read = r.last;
                assert!(read > write);
                let reply = |id| answer(id, "deinterlace", Value::Str("yes".into()));
                r.decoding.as_mut().unwrap().0.observe(read, &reply(old));
                assert_eq!(r.poll_decoder(&mut c, now, |_, _| panic!()), None);
                r.settle(None);
                assert!(r.finished.is_empty());
                r.decoding.as_mut().unwrap().0.observe(read, &reply(read));
                let when = now
                    + if complete {
                        Duration::ZERO
                    } else {
                        Duration::from_secs(3)
                    };
                failed = r.poll_decoder(&mut c, when, |_, _| panic!());
                old = read;
            }
            assert_eq!(failed, (!complete).then_some(action));
            r.settle(failed);
            r.settle(None);
            let expected = if complete {
                Receipt::Applied(command)
            } else {
                Receipt::Rejected(command)
            };
            assert_eq!(r.finished, [expected]);
            r.finished.clear();
            assert!(r.ready());
        }
    }

    #[test]
    fn a_device_transaction_holds_the_transport_until_its_own_receipt() {
        use iris_core::audio_output::{OutputRequest, OutputStatus};
        let mut r = Receipts::default();
        let mut snap = r.output.snapshot();
        snap.status = OutputStatus::Reselect;
        let req = OutputRequest {
            device: snap.devices[0].choice,
            policy: snap.policy,
        };
        let session = session_for(iris_core::State {
            output_menu: snap.menu(),
            ..Default::default()
        });
        let cmd = session.command(Action::AudioOutput(req)).unwrap();
        assert!(!AudioOutput::default().begin(req, Instant::now()));
        r.active = Some(cmd);
        assert!(r.output.begin(req, Instant::now()) && !r.ready());
        let id = r.next_id();
        assert_eq!(r.output_progress(OutputProgress::Sent, id), Ok(None));
        assert!(r.reply(id, 0) == Reply::Stale && r.next_id() > id);
        r.settle(None);
        assert!(r.finished.is_empty());
        assert_eq!(
            r.output_progress(OutputProgress::Retire, id),
            Err(Error::Audio)
        );
        let failed = r.output_progress(OutputProgress::Rejected, id).unwrap();
        r.settle(failed);
        assert_eq!(r.finished, [Receipt::Rejected(cmd)]);
    }

    #[test]
    fn resumed_track_and_new_control_complete_exactly_once() {
        let now = Instant::now();
        let (mut r, mut current) = paused_without_clock(now);
        // Re-observing the same menu must keep this request alive until
        // its clock deadline. Changed menus are rejected immediately.
        set_tracks(&mut current, &[3, 17], "");
        let session = session_for(current.state);
        let track = session.command(Action::CycleAudio).unwrap();
        let speed = session.command(Action::SpeedPercent(150)).unwrap();
        r.active = Some(track);
        r.settle(None);
        assert!(r.finished.is_empty() && r.deferred == Some(track));

        current.property("pause", Value::Flag(false));
        let _clock = request(&mut r, &current, now, Request::Clock);
        r.active = Some(speed);
        let serial = started(&mut r, speed.action());
        let failed = r.poll_switch(&current, now + Duration::from_secs(4), |_, _| panic!());
        assert_eq!(failed, Some(track.action()));
        r.finish_resume(failed.is_some());
        r.settle(None);
        assert_eq!(r.active, Some(speed));
        assert_eq!(r.reply(serial, -1), Reply::Rejected(speed.action()));
        r.settle(Some(speed.action()));
        assert_eq!(r.reply(serial, -1), Reply::Stale);
        r.settle(None);
        assert_eq!(r.finished, [track, speed].map(Receipt::Rejected));
    }

    #[test]
    fn rate_and_pitch_need_their_own_observation_and_reply() {
        let mut current = Observed::default();
        let session = session_for(current.state);
        for (action, write) in [
            (Action::SpeedPercent(150), Write::Speed(150)),
            (Action::PitchCorrection(false), Write::Pitch(false)),
        ] {
            let (command, now) = (session.command(action).unwrap(), Instant::now());
            let mut r = Receipts {
                active: Some(command),
                levels: Change::new(action, &current.state, now),
                ..Receipts::default()
            };
            assert_eq!(r.poll_levels(&current, now, |_, w| w == write), None);
            assert_eq!(r.reply(r.last, 0), Reply::Done);
            assert_eq!(r.poll_levels(&current, now, |_, _| panic!()), None);
            r.settle(None);
            assert!(r.finished.is_empty());
            match write {
                Write::Speed(_) => current.property("speed", Value::Double(1.5)),
                Write::Pitch(_) => current.property("audio-pitch-correction", Value::Flag(false)),
                _ => unreachable!(),
            }
            assert_eq!(r.poll_levels(&current, now, |_, _| panic!()), None);
            r.settle(None);
            r.settle(None);
            assert_eq!(r.finished, [Receipt::Applied(command)]);
        }
    }

    #[test]
    fn late_restart_and_success_reply_cannot_revive_an_expired_seek() {
        let (now, current) = (Instant::now(), Observed::default());
        for action in [Action::SeekBy(5), Action::NextChapter, Action::PrevChapter] {
            for late in [Duration::ZERO, Duration::from_millis(1)] {
                let mut r = Receipts::default();
                let serial = started(&mut r, action);
                r.motion = Motion::begin(action, Duration::ZERO, now);
                let m = r.motion.as_mut().unwrap();
                let expires = m.deadline;
                m.observe(&Event::Seek);
                m.observe(&Event::PlaybackRestart);
                assert_eq!(r.reply(serial, 0), Reply::Done);
                assert_eq!(
                    r.poll_motion(&current, expires + late).unwrap(),
                    Some(action)
                );
                assert!(r.ready());
                assert_eq!(r.reply(serial, 0), Reply::Stale);
                assert_eq!(r.poll_motion(&current, expires + late).unwrap(), None);
            }
        }
    }

    #[test]
    fn chapter_navigation_fences_later_marks_until_seek_restart_and_reply() {
        let (now, current, mut r) = (Instant::now(), Observed::default(), Receipts::default());
        for action in [Action::NextChapter, Action::PrevChapter] {
            let id = started(&mut r, action);
            r.motion = Motion::begin(action, Duration::ZERO, now);
            r.motion.as_mut().unwrap().observe(&Event::PlaybackRestart);
            assert_eq!(r.reply(id, 0), Reply::Done);
            assert!(r.poll_motion(&current, now).unwrap().is_none() && !r.ready());
            r.motion.as_mut().unwrap().observe(&Event::Seek);
            assert!(r.poll_motion(&current, now).unwrap().is_none() && !r.ready());
            r.motion.as_mut().unwrap().observe(&Event::PlaybackRestart);
            assert!(r.poll_motion(&current, now).unwrap().is_none() && r.ready());
        }
    }

    #[test]
    fn paused_deltas_use_the_latest_displayed_frame_and_never_publish_a_target() {
        let mut c = Observed::default();
        c.state.duration = Some(Duration::from_secs(10));
        c.state.position = Duration::from_millis(1500);
        let forward = Action::SeekBy(5);
        assert_eq!(seek_at_dispatch(forward, &c), forward);
        c.state.paused = true;
        let at = |ms| Action::Seek(Duration::from_millis(ms));
        assert_eq!(seek_at_dispatch(forward, &c), at(6500));
        assert_eq!(c.state.position, Duration::from_millis(1500));
        assert_eq!(seek_at_dispatch(Action::SeekBy(i32::MIN), &c), at(0));
        c.state.position = Duration::from_millis(6500);
        assert_eq!(seek_at_dispatch(forward, &c), at(10000));
        assert_eq!(seek_at_dispatch(Action::SeekBy(-5), &c), at(1500));
        assert_eq!(seek_at_dispatch(Action::FrameBack, &c), Action::FrameBack);
    }

    #[test]
    fn frame_back_waits_for_both_seek_restart_and_its_own_reply() {
        let (now, mut r, mut c) = (Instant::now(), Receipts::default(), Observed::default());
        c.state.paused = true;
        let id = started(&mut r, Action::FrameBack);
        r.motion = Motion::begin(Action::FrameBack, c.state.position, now);
        let m = r.motion.as_mut().unwrap();
        m.observe(&Event::PlaybackRestart);
        assert!(!m.settled(&c));
        m.observe(&Event::Seek);
        m.observe(&Event::PlaybackRestart);
        assert!(r.poll_motion(&c, now).unwrap().is_none() && !r.ready());
        assert_eq!(r.reply(id, 0), Reply::Done);
        c.seeking = true;
        assert!(r.poll_motion(&c, now).unwrap().is_none() && !r.ready());
        c.seeking = false;
        assert!(r.poll_motion(&c, now).unwrap().is_none() && r.ready());

        let id = started(&mut r, Action::FrameBack);
        r.motion = Motion::begin(Action::FrameBack, c.state.position, now);
        assert_eq!(r.reply(id, -1), Reply::Rejected(Action::FrameBack));
        assert!(r.ready());
    }

    #[test]
    fn forward_step_requires_a_pause_and_timeouts_revoke_late_replies() {
        let (now, mut r, mut c) = (Instant::now(), Receipts::default(), Observed::default());
        let id = started(&mut r, Action::FrameForward);
        r.motion = Motion::begin(Action::FrameForward, c.state.position, now);
        assert_eq!(r.reply(id, 0), Reply::Done);
        c.state.position = Duration::from_millis(50);
        assert!(r.poll_motion(&c, now).unwrap().is_none() && !r.ready());
        c.state.paused = true;
        assert!(r.poll_motion(&c, now).unwrap().is_none() && r.ready());

        let action = Action::SeekBy(-30);
        let late = started(&mut r, action);
        r.motion = Motion::begin(action, c.state.position, now);
        assert_eq!(
            r.poll_motion(&c, now + Duration::from_secs(4)).unwrap(),
            Some(action)
        );
        let next = started(&mut r, Action::Volume(12));
        assert_eq!(
            (r.reply(late, 0), r.reply(next, 0)),
            (Reply::Stale, Reply::Done)
        );
    }

    #[test]
    fn a_timed_out_native_step_restores_pause_before_another_input() {
        let client = super::super::open(0.into()).unwrap();
        let (mut current, mut r) = (Observed::default(), Receipts::default());
        let late = started(&mut r, Action::FrameForward);
        r.motion = Motion::begin(
            Action::FrameForward,
            Duration::ZERO,
            Instant::now() - Duration::from_secs(4),
        );
        let (_tx, rx) = std::sync::mpsc::sync_channel(1);
        assert_eq!(
            r.dispatch(&client, &mut current, &rx),
            Ok(Some(Action::FrameForward))
        );
        assert!(!r.ready() && r.reply(late, 0) == Reply::Stale);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !r.ready() || !current.state.paused {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero());
            let event = client.wait_event(rem.as_secs_f64()).unwrap();
            assert_eq!(r.observe(&client, &mut current, &event), Ok(None));
            current.event(event).unwrap();
        }
    }

    fn change_at(now: Instant) -> (Receipts, Observed) {
        let mut c = Observed::default();
        set_tracks(&mut c, &[3, 17], "3");
        let mut r = Receipts {
            switching: Some(Switch::new(17, c.track_revision, Action::CycleAudio, now)),
            ..Receipts::default()
        };
        assert_eq!(c.audio_target(Action::CycleAudio), Some(17));
        c.property("current-ao", Value::Str("null".into()));
        c.property(RATE, Value::Int(16000));
        request(&mut r, &c, now, Request::Select(17));
        (r, c)
    }

    const RATE: &str = "audio-params/samplerate";
    const PTS: &str = "audio-pts";

    fn request(r: &mut Receipts, c: &Observed, now: Instant, expected: Request) -> u64 {
        let mut id = None;
        assert_eq!(
            r.poll_switch(c, now, |s, op| {
                assert_eq!(op, expected);
                id = Some(s);
                true
            }),
            None
        );
        id.unwrap()
    }

    fn wait(r: &mut Receipts, c: &Observed, now: Instant) {
        assert_eq!(
            r.poll_switch(c, now, |_, _| panic!("query too early")),
            None
        );
        assert!(!r.ready());
    }

    fn answer(id: u64, name: &str, value: Value) -> Event {
        let error = if value == Value::None {
            iris_mpv::PROPERTY_UNAVAILABLE
        } else {
            0
        };
        Event::GetPropertyReply {
            id,
            error,
            name: name.into(),
            value,
        }
    }

    #[test]
    fn switching_reads_the_route_even_when_no_new_sample_rate_notification_arrives() {
        let now = Instant::now();
        let (mut r, mut c) = change_at(now);
        c.property("aid", Value::Str("17".into()));
        c.property(RATE, Value::None);
        c.loaded = true;
        c.no_video = true;
        assert!(!c.ready());
        r.audio_event(&Event::AudioReconfig, &mut c, now);
        assert_eq!(r.reply(r.last, 0), Reply::Done);
        let stale = request(&mut r, &c, now, Request::SampleRate);
        r.audio_event(&Event::AudioReconfig, &mut c, now);
        r.audio_event(&answer(stale, RATE, Value::Int(16000)), &mut c, now);
        assert!(!c.ready());
        wait(&mut r, &c, now);
        let later = now + Duration::from_millis(20);
        let invalid = request(&mut r, &c, later, Request::SampleRate);
        r.audio_event(&answer(invalid, RATE, Value::Int(0)), &mut c, later);
        wait(&mut r, &c, later);
        assert!(!c.ready());
        let later = later + Duration::from_millis(20);
        let fresh = request(&mut r, &c, later, Request::SampleRate);
        r.audio_event(&answer(stale, RATE, Value::Int(16000)), &mut c, later);
        assert!(!c.ready());
        r.audio_event(&answer(fresh, RATE, Value::Int(16000)), &mut c, later);
        assert!(c.ready() && !r.ready());
        request(&mut r, &c, later, Request::Clock);
    }

    #[test]
    fn reconfiguration_must_match_the_track_clock_and_current_request() {
        let now = Instant::now();
        let (mut r, mut c) = change_at(now);
        wait(&mut r, &c, now);
        let accepted = r.last;
        assert_eq!(r.reply(accepted, 0), Reply::Done);
        wait(&mut r, &c, now);
        r.audio_event(&Event::AudioReconfig, &mut c, now);
        wait(&mut r, &c, now);
        c.property("aid", Value::Str("17".into()));
        assert_eq!(c.audio_target(Action::CycleAudio), Some(3));
        for (k, v) in [
            ("seeking", Value::Flag(true)),
            ("seeking", Value::Flag(false)),
        ] {
            c.property(k, v);
            if c.seeking {
                wait(&mut r, &c, now);
            }
        }
        c.property("current-ao", Value::None);
        wait(&mut r, &c, now);
        c.property("current-ao", Value::Str("null".into()));
        let check = |r: &mut Receipts, c: &mut Observed, t| {
            let id = request(r, c, t, Request::SampleRate);
            r.audio_event(&answer(id, RATE, Value::Int(16000)), c, t);
            request(r, c, t, Request::Clock)
        };
        let first = check(&mut r, &mut c, now);
        let clock = |id| answer(id, PTS, Value::Double(3.));
        r.audio_event(&clock(accepted), &mut c, now);
        wait(&mut r, &c, now);
        r.audio_event(&Event::AudioReconfig, &mut c, now);
        r.audio_event(&clock(first), &mut c, now);
        let later = now + Duration::from_millis(20);
        let second = check(&mut r, &mut c, later);
        assert_ne!(first, second);
        r.audio_event(&clock(first), &mut c, later);
        assert!(!r.ready());
        r.audio_event(&clock(second), &mut c, later);
        assert!(!r.ready());
        r.audio_event(&Event::AudioReconfig, &mut c, later);
        let third = check(&mut r, &mut c, later);
        r.audio_event(&clock(third), &mut c, later);
        assert!(r.poll_switch(&c, later, |_, _| panic!()).is_none() && r.ready());
    }

    #[test]
    fn missing_paused_pts_requires_new_format_and_timeout_revokes_the_read() {
        let now = Instant::now();
        let (mut r, mut c) = change_at(now);
        c.property("aid", Value::Str("17".into()));
        r.audio_event(&Event::AudioReconfig, &mut c, now);
        assert_eq!(r.reply(r.last, 0), Reply::Done);
        let missing = |r: &mut Receipts, c: &mut Observed, t| {
            let fmt = request(r, c, t, Request::SampleRate);
            r.audio_event(&answer(fmt, RATE, Value::Int(16000)), c, t);
            let id = request(r, c, t, Request::Clock);
            r.audio_event(&answer(id, "", Value::None), c, t);
        };
        missing(&mut r, &mut c, now);
        wait(&mut r, &c, now);
        let later = now + Duration::from_millis(20);
        c.property("pause", Value::Flag(true));
        missing(&mut r, &mut c, later);
        c.property("pause", Value::Flag(false));
        c.property("seeking", Value::Flag(true));
        wait(&mut r, &c, later);
        c.property("seeking", Value::Flag(false));
        c.property("pause", Value::Flag(true));
        missing(&mut r, &mut c, later);
        assert!(r.poll_switch(&c, later, |_, _| panic!()).is_none() && r.ready());

        let (mut r, _) = change_at(now);
        let stale = r.last;
        assert_eq!(
            r.poll_switch(&c, now + Duration::from_secs(4), |_, _| panic!()),
            Some(Action::CycleAudio)
        );
        assert!(r.ready());
        let active = started(&mut r, Action::Toggle);
        assert_eq!(
            (r.reply(stale, 0), r.reply(active, 0)),
            (Reply::Stale, Reply::Done)
        );
        assert!(r.ready());
    }

    fn paused_without_clock(now: Instant) -> (Receipts, Observed) {
        let (mut r, mut c) = change_at(now);
        c.property("aid", Value::Str("17".into()));
        c.property("pause", Value::Flag(true));
        c.property("speed", Value::Double(1.5));
        c.has_frame = true;
        r.audio_event(&Event::AudioReconfig, &mut c, now);
        assert_eq!(r.reply(r.last, 0), Reply::Done);
        let rate = request(&mut r, &c, now, Request::SampleRate);
        r.audio_event(&answer(rate, RATE, Value::Int(16000)), &mut c, now);
        let clock = request(&mut r, &c, now, Request::Clock);
        r.audio_event(&answer(clock, "", Value::None), &mut c, now);
        assert!(r.poll_switch(&c, now, |_, _| panic!()).is_none() && r.ready());
        (r, c)
    }

    #[test]
    fn resumed_clock_deadline_while_waiting_for_speed() {
        let now = Instant::now();
        let (mut r, mut c) = paused_without_clock(now);
        c.property("pause", Value::Flag(false));
        let clock = request(&mut r, &c, now, Request::Clock);
        let speed = started(&mut r, Action::SpeedPercent(150));
        let later = now + Duration::from_secs(4);
        r.audio_event(&answer(clock, PTS, Value::Double(1.4)), &mut c, later);
        let rejected = r.poll_switch(&c, later, |_, _| panic!());
        assert_eq!(
            (r.reply(speed, 0), rejected),
            (Reply::Done, Some(Action::CycleAudio))
        );
    }

    #[test]
    fn paused_switch_needs_a_clock_after_a_later_resume() {
        let now = Instant::now();
        let (mut r, mut c) = paused_without_clock(now);
        let later = now + Duration::from_secs(60);
        assert_eq!(r.poll_switch(&c, later, |_, _| panic!()), None);
        c.property("pause", Value::Flag(false));
        let clock = request(&mut r, &c, later, Request::Clock);
        r.audio_event(&answer(clock, "", Value::None), &mut c, later);
        assert_eq!(
            r.poll_switch(&c, later + Duration::from_secs(4), |_, _| panic!()),
            Some(Action::CycleAudio)
        );
        assert!(r.ready());
    }

    #[test]
    fn resumed_clock_rechecks_after_a_seek_and_keeps_control_receipts() {
        let now = Instant::now();
        let (mut r, mut c) = paused_without_clock(now);
        c.property("pause", Value::Flag(false));
        let stale = request(&mut r, &c, now, Request::Clock);
        r.audio_event(&Event::Seek, &mut c, now);
        c.property("seeking", Value::Flag(true));
        let later = now + Duration::from_secs(6);
        assert_eq!(r.poll_switch(&c, later, |_, _| panic!()), None);
        c.property("seeking", Value::Flag(false));
        let second = request(&mut r, &c, later, Request::Clock);
        let valid = |id| answer(id, PTS, Value::Double(1.4));
        r.audio_event(&valid(second), &mut c, later);
        r.audio_event(&Event::AudioReconfig, &mut c, later);
        let retry = later + Duration::from_millis(100);
        let third = request(&mut r, &c, retry, Request::Clock);
        let speed = started(&mut r, Action::SpeedPercent(100));
        r.audio_event(&valid(stale), &mut c, retry);
        r.audio_event(&answer(third, PTS, Value::Double(f64::NAN)), &mut c, retry);
        assert_eq!(r.poll_switch(&c, retry, |_, _| panic!()), None);
        assert_eq!(r.reply(speed, 0), Reply::Done);
        let retry = retry + Duration::from_millis(100);
        let fresh = request(&mut r, &c, retry, Request::Clock);
        r.audio_event(&valid(fresh), &mut c, retry);
        assert_eq!(r.poll_switch(&c, retry, |_, _| panic!()), None);
        assert_eq!(
            r.poll_switch(&c, retry + Duration::from_secs(6), |_, _| panic!()),
            None
        );
    }

    #[test]
    fn resumed_clock_survives_pausing_and_eof_but_rejects_removed_or_changed_tracks() {
        let now = Instant::now();
        for (name, value) in [
            ("pause", Value::Flag(true)),
            ("eof-reached", Value::Flag(true)),
            ("aid", Value::Str("no".into())),
            ("aid", Value::Str("3".into())),
        ] {
            let (mut r, mut c) = paused_without_clock(now);
            c.property("pause", Value::Flag(false));
            let _ = request(&mut r, &c, now, Request::Clock);
            c.property(name, value);
            let result = r.poll_switch(&c, now + Duration::from_secs(8), |_, _| panic!());
            assert_eq!(result, (name == "aid").then_some(Action::CycleAudio));
            assert!(r.ready());
        }
    }

    fn enable_paused_preroll(r: &mut Receipts, c: &mut Observed, now: Instant) {
        let rate = request(r, c, now, Request::SampleRate);
        r.audio_event(&answer(rate, "", Value::None), c, now);
        let enable = request(r, c, now, Request::EnablePreroll);
        wait(r, c, now);
        assert_eq!(r.reply(enable, 0), Reply::Done);
    }

    #[test]
    fn paused_video_resyncs_once_and_waits_for_restore_before_seeking() {
        let now = Instant::now();
        let (mut r, mut c) = change_at(now);
        c.property("aid", Value::Str("17".into()));
        c.property("pause", Value::Flag(true));
        c.has_frame = true;
        r.audio_event(&Event::AudioReconfig, &mut c, now);
        assert_eq!(r.reply(r.last, 0), Reply::Done);
        enable_paused_preroll(&mut r, &mut c, now);
        let seek = request(&mut r, &c, now, Request::Resync(Duration::ZERO));
        r.audio_event(&Event::Seek, &mut c, now);
        r.audio_event(&Event::PlaybackRestart, &mut c, now);
        wait(&mut r, &c, now);
        assert_eq!(r.reply(seek, 0), Reply::Done);
        let restore = request(&mut r, &c, now, Request::Restore);
        assert_eq!(r.reply(seek, 0), Reply::Stale);
        wait(&mut r, &c, now);
        r.audio_event(
            &Event::CommandReply {
                id: restore,
                error: 0,
            },
            &mut c,
            now,
        );
        assert!(r.reply(restore, 0) == Reply::Done && !r.restoring());
        let rate = request(&mut r, &c, now, Request::SampleRate);
        r.audio_event(&answer(rate, "", Value::None), &mut c, now);
        wait(&mut r, &c, now);
        request(
            &mut r,
            &c,
            now + Duration::from_millis(20),
            Request::SampleRate,
        );
    }

    #[test]
    fn paused_resync_ignores_an_unrelated_restart_and_waits_for_seek_completion() {
        let now = Instant::now();
        let mut r = Receipts {
            switching: Some(Switch::new(17, 0, Action::CycleAudio, now)),
            ..Receipts::default()
        };
        let mut c = Observed {
            has_frame: true,
            audio_output: true,
            ..Observed::default()
        };
        c.property("pause", Value::Flag(true));
        c.property("time-pos", Value::Double(1.5));
        let select = request(&mut r, &c, now, Request::Select(17));
        assert_eq!(r.reply(select, 0), Reply::Done);
        c.property("aid", Value::Str("17".into()));
        r.audio_event(&Event::AudioReconfig, &mut c, now);
        c.property("time-pos", Value::Double(2.0));
        enable_paused_preroll(&mut r, &mut c, now);
        c.property("seeking", Value::Flag(true));
        wait(&mut r, &c, now);
        c.property("seeking", Value::Flag(false));
        let seek = request(
            &mut r,
            &c,
            now,
            Request::Resync(Duration::from_millis(1500)),
        );
        assert_eq!(c.state.position, Duration::from_secs(2));

        r.audio_event(&Event::PlaybackRestart, &mut c, now);
        assert_eq!(r.reply(seek, 0), Reply::Done);
        wait(&mut r, &c, now);
        assert!(r.restoring());
        r.audio_event(&Event::Seek, &mut c, now);
        c.property("seeking", Value::Flag(true));
        r.audio_event(&Event::PlaybackRestart, &mut c, now);
        wait(&mut r, &c, now);
        c.property("seeking", Value::Flag(false));
        r.audio_event(&Event::Seek, &mut c, now);
        wait(&mut r, &c, now);
        r.audio_event(&Event::PlaybackRestart, &mut c, now);
        request(&mut r, &c, now, Request::Restore);
    }

    #[test]
    fn in_flight_seek_precedes_selection_and_failed_restore_retires_the_client() {
        let now = Instant::now();
        let mut r = Receipts {
            switching: Some(Switch::new(17, 0, Action::CycleAudio, now)),
            ..Receipts::default()
        };
        let mut c = Observed {
            seeking: true,
            has_frame: true,
            audio_output: true,
            ..Observed::default()
        };
        wait(&mut r, &c, now);
        c.seeking = false;
        let select = request(&mut r, &c, now, Request::Select(17));
        assert_eq!(r.reply(select, 0), Reply::Done);
        c.property("pause", Value::Flag(true));
        c.property("aid", Value::Str("17".into()));
        r.audio_event(&Event::AudioReconfig, &mut c, now);
        enable_paused_preroll(&mut r, &mut c, now);
        let seek = request(&mut r, &c, now, Request::Resync(Duration::ZERO));
        assert_eq!(r.reply(seek, 0), Reply::Done);
        wait(&mut r, &c, now);
        r.audio_event(&Event::Seek, &mut c, now);
        r.audio_event(&Event::PlaybackRestart, &mut c, now);
        let restore = request(&mut r, &c, now, Request::Restore);
        assert_eq!(r.reply(restore, -1), Reply::Retire);
    }

    #[test]
    fn a_deferred_cycle_rejects_a_reordered_or_reused_track_list_before_sending() {
        for restored in [false, true] {
            let mut current = Observed::default();
            set_tracks(&mut current, &[3, 17, 42], "3");
            current.seeking = true;
            let mut r = Receipts::default();
            let cmd = session_for(current.state)
                .command(Action::CycleAudio)
                .unwrap();
            let client = super::super::open(0.into()).unwrap();
            assert_eq!(r.submit(&client, cmd, &mut current), None);
            let now = Instant::now();
            wait(&mut r, &current, now);
            set_tracks(&mut current, &[3, 42, 17], "3");
            if restored {
                set_tracks(&mut current, &[3, 17, 42], "3");
            }
            current.seeking = false;
            assert_eq!(
                r.poll_switch(&current, now, |_, _| panic!("old selection sent")),
                Some(cmd.action())
            );
            assert!(r.ready());
        }
    }

    #[test]
    fn a_paused_track_cannot_claim_a_changed_route_with_a_late_clock() {
        for ids in [[7, 17], [17, 3]] {
            let now = Instant::now();
            let (mut r, mut current) = paused_without_clock(now);
            let command = session_for(current.state)
                .command(Action::CycleAudio)
                .unwrap();
            r.deferred = Some(command);
            current.state.paused = false;
            let read = request(&mut r, &current, now, Request::Clock);
            set_tracks(&mut current, &ids, "17");
            r.audio_event(&answer(read, PTS, Value::Double(1.5)), &mut current, now);
            let client = super::super::open(0.into()).unwrap();
            let (_, queue) = std::sync::mpsc::sync_channel(1);
            assert_eq!(r.dispatch(&client, &mut current, &queue), Ok(None));
            assert_eq!(r.finished, [Receipt::Rejected(command)]);
        }
    }

    #[test]
    fn direct_selection_checks_the_actual_list_again_before_a_deferred_switch() {
        let (now, mut current) = (Instant::now(), Observed::default());
        set_tracks(&mut current, &[3, 17, 42], "3");
        let action = Action::SelectAudio(iris_core::AudioTrack {
            ordinal: 3,
            ..current.state.audio.unwrap()
        });
        assert_eq!(current.audio_target(action), Some(42));
        assert_eq!(current.audio_target(Action::CycleAudio), Some(17));
        let mut r = Receipts {
            switching: Some(Switch::new(42, current.track_revision, action, now)),
            ..Receipts::default()
        };
        current.seeking = true;
        wait(&mut r, &current, now);
        set_tracks(&mut current, &[3, 42, 17], "");
        current.seeking = false;
        assert_eq!(current.audio_target(action), None);
        assert_eq!(
            r.poll_switch(&current, now, |_, _| panic!("stale track")),
            Some(action)
        );
        assert!(r.ready());
        set_tracks(&mut current, &[3, 17, 42], "");
        assert_eq!(current.audio_target(action), None);
    }

    #[test]
    fn a_selected_track_keeps_its_own_failure_identity_through_pause_and_resume() {
        let (now, mut current) = (Instant::now(), Observed::default());
        set_tracks(&mut current, &[3, 17], "3");
        current.property("current-ao", Value::Str("null".into()));
        let action = Action::SelectAudio(iris_core::AudioTrack {
            ordinal: 2,
            ..current.state.audio.unwrap()
        });
        let mut r = Receipts {
            switching: Some(Switch::new(17, current.track_revision, action, now)),
            ..Receipts::default()
        };
        let select = request(&mut r, &current, now, Request::Select(17));
        current.state.paused = true;
        set_tracks(&mut current, &[3, 17], "17");
        r.audio_event(&Event::AudioReconfig, &mut current, now);
        assert_eq!(r.reply(select, 0), Reply::Done);
        let rate = request(&mut r, &current, now, Request::SampleRate);
        r.audio_event(&answer(rate, RATE, Value::Int(48000)), &mut current, now);
        let pts = request(&mut r, &current, now, Request::Clock);
        r.audio_event(&answer(pts, "", Value::None), &mut current, now);
        assert_eq!(r.poll_switch(&current, now, |_, _| panic!()), None);
        current.state.paused = false;
        let resumed = request(&mut r, &current, now, Request::Clock);
        assert_ne!(resumed, pts);
        r.audio_event(&answer(pts, PTS, Value::Double(1.)), &mut current, now);
        assert_eq!(
            r.poll_switch(&current, now + Duration::from_secs(4), |_, _| panic!()),
            Some(action)
        );
        assert!(r.ready());
    }

    #[test]
    fn level_receipts_never_release_an_unconfirmed_or_newer_write() {
        let (now, mut current) = (Instant::now(), Observed::default());
        current.state.muted = true;
        let action = Action::Volume(38);
        let mut r = Receipts {
            levels: Change::new(action, &current.state, now),
            ..Receipts::default()
        };
        assert_eq!(
            r.poll_levels(&current, now, |_, w| w == Write::Volume(38)),
            None
        );
        let gain = r.last;
        assert!(r.reply(gain, 0) == Reply::Done && !r.ready());
        assert_eq!(
            r.poll_levels(&current, now, |_, _| panic!("too soon")),
            None
        );
        current.property("volume", Value::Double(levels::mpv_volume(38)));
        assert_eq!(
            r.poll_levels(&current, now, |_, w| w == Write::Muted(false)),
            None
        );
        let unmute = r.last;
        assert_ne!(gain, unmute);
        assert_eq!(r.reply(gain, 0), Reply::Stale);
        assert_eq!(r.reply(unmute, -1), Reply::Rejected(action));
        assert!(current.state.muted && r.ready());

        let action = Action::AudioDelayMs(-50);
        r.levels = Change::new(action, &current.state, now);
        assert_eq!(r.poll_levels(&current, now, |_, _| false), Some(action));
        assert!(r.ready());
        r.levels = Change::new(action, &current.state, now);
        assert_eq!(r.poll_levels(&current, now, |_, _| true), None);
        let stale = r.last;
        assert_eq!(
            r.poll_levels(&current, now + Duration::from_secs(4), |_, _| panic!()),
            Some(action)
        );
        let fresh = started(&mut r, Action::Toggle);
        assert_eq!(
            (r.reply(stale, 0), r.reply(fresh, 0)),
            (Reply::Stale, Reply::Done)
        );
        assert!(r.ready());
    }

    #[test]
    fn eof_frame_back_plans_exact_seek_to_duration_with_pause_when_playing() {
        let mut obs = Observed::default();
        obs.state.duration = Some(Duration::from_secs(6));
        assert_eq!(eof_frame_back_target(&obs), None);
        obs.state.ended = true;
        for paused in [false, true] {
            obs.state.paused = paused;
            assert_eq!(
                eof_frame_back_target(&obs),
                Some((!paused, Duration::from_secs(6)))
            );
        }
        obs.state.duration = None;
        assert_eq!(eof_frame_back_target(&obs), None);
    }

    #[test]
    fn delayed_or_failed_controls_cannot_end_the_player() {
        let mut r = Receipts::default();
        let first = started(&mut r, Action::Toggle);
        assert!(r.reply(first + 1, -1) == Reply::Stale && !r.ready());
        assert_eq!(r.reply(first, -1), Reply::Rejected(Action::Toggle));
        let replay = started(&mut r, Action::Replay);
        assert_eq!(
            (r.reply(first, -1), r.reply(replay, 0)),
            (Reply::Stale, Reply::Resume)
        );
        assert!(r.ready());
    }

    #[test]
    fn forward_seek_landing_on_eof_settles_without_playback_restart_timeout() {
        let now = Instant::now();
        for use_end in [false, true] {
            let (mut r, mut cur, act) =
                (Receipts::default(), Observed::default(), Action::SeekBy(10));
            let serial = started(&mut r, act);
            r.motion = Motion::begin(act, Duration::from_secs(5), now);
            cur.seeking = true;
            let eof_prop = Event::PropertyChange {
                id: 11,
                name: "eof-reached".into(),
                value: Value::Flag(true),
            };
            r.motion.as_mut().unwrap().observe(&eof_prop);
            assert!(!r.ready());
            r.motion.as_mut().unwrap().observe(&Event::Seek);
            let ev = if use_end {
                Event::EndFile {
                    reason: iris_mpv::EndReason::Eof,
                    error: 0,
                    playlist_entry_id: 1,
                }
            } else {
                eof_prop
            };
            r.motion.as_mut().unwrap().observe(&ev);
            assert_eq!(r.reply(serial, 0), Reply::Done);
            assert!(r.poll_motion(&cur, now).unwrap().is_none() && !r.ready());
            cur.seeking = false;
            assert!(r.poll_motion(&cur, now).unwrap().is_none() && r.ready());
        }
    }

    fn paused_video_with_embedded_subtitles(now: Instant) -> (Receipts, Observed, SubtitleAction) {
        let (r, mut c) = paused_without_clock(now);
        c.loaded = true;
        c.state.duration = Some(Duration::from_secs(30));
        c.state.position = Duration::from_millis(1400);
        c.state.can_step_frames = true;
        c.subtitles.embedded_tracks(&[iris_mpv::Track {
            kind: iris_mpv::TrackKind::Subtitle,
            id: 1,
            language: "en".into(),
            title: String::new(),
        }]);
        c.subtitles.embedded_selected(Some(1));
        let seek_line = c
            .subtitles
            .snapshot(c.state.position)
            .seek_line(true, c.state.duration)
            .unwrap();
        (r, c, seek_line)
    }

    #[test]
    fn ir052_toggle_waits_for_pause_observation_before_dispatching_queued_commands() {
        let now = Instant::now();
        let (mut r, mut c, seek_line) = paused_video_with_embedded_subtitles(now);
        let client = super::super::open(0.into()).unwrap();
        let session = session_for(c.state);
        let toggle = session.command(Action::Toggle).unwrap();
        let line_cmd = session.command(Action::Subtitle(seek_line)).unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        tx.send(toggle).unwrap();
        tx.send(line_cmd).unwrap();

        // Dispatch Toggle while paused.
        assert_eq!(r.dispatch(&client, &mut c, &rx), Ok(None));
        assert_eq!(r.active, Some(toggle));
        let toggle_id = r.last;

        // CommandReply(ok) arrives BEFORE PropertyChange("pause", false).
        assert_eq!(
            r.observe(
                &client,
                &mut c,
                &Event::CommandReply {
                    id: toggle_id,
                    error: 0,
                },
            ),
            Ok(None)
        );
        // Must remain not-ready until PropertyChange("pause", false) confirms unpause.
        assert!(
            !r.ready(),
            "IR-052: Toggle cleared ready() before PropertyChange(\"pause\", false)"
        );
        assert_eq!(r.dispatch(&client, &mut c, &rx), Ok(None));
        assert_eq!(
            r.active,
            Some(toggle),
            "IR-052: queued SeekLine dispatched against stale paused=true"
        );
        assert!(r.line.is_none());

        // Now PropertyChange("pause", false) arrives -> Toggle finishes and SeekLine
        // dispatches directly in playing mode (no paused line::Preparation).
        let unpause = Event::PropertyChange {
            id: 1,
            name: "pause".into(),
            value: Value::Flag(false),
        };
        assert_eq!(r.observe(&client, &mut c, &unpause), Ok(None));
        r.settle(None);
        c.event(unpause).unwrap();
        assert!(r.ready() && !c.state.paused);
        assert_eq!(r.finished, [Receipt::Applied(toggle)]);
        assert_eq!(r.dispatch(&client, &mut c, &rx), Ok(None));
        assert_eq!(r.active, Some(line_cmd));
        assert!(
            r.line.is_none() && r.motion.is_some(),
            "SeekLine after confirmed unpause should issue sub-seek directly"
        );
    }

    #[test]
    fn ir007_resume_clock_probe_cannot_clobber_active_line_preparation_reply_id() {
        let now = Instant::now();
        let (mut r, mut c, seek_line) = paused_video_with_embedded_subtitles(now);
        let client = super::super::open(0.into()).unwrap();
        let session = session_for(c.state);
        let audio_cmd = session.command(Action::CycleAudio).unwrap();
        let line_cmd = session.command(Action::Subtitle(seek_line)).unwrap();
        r.deferred = Some(audio_cmd);
        r.active = Some(line_cmd);
        assert_eq!(r.submit(&client, line_cmd, &mut c), None);
        assert!(r.line.is_some());

        // Spontaneous unpause while line::Preparation is active:
        // line transitions to RestorePreroll and awaits its own CommandReply.
        c.property("pause", Value::Flag(false));
        assert_eq!(r.poll_line(&client, &c, now), Ok(None));
        let restore_preroll_id = r.last;

        // ResumeClock polls and sends Request::Clock, advancing r.last.
        let clock_id = request(&mut r, &c, now, Request::Clock);
        assert_ne!(clock_id, restore_preroll_id);

        // RestorePreroll's CommandReply arrives; line must match its own serial
        // instead of dropping it against the clobbered r.last.
        assert_eq!(
            r.observe(
                &client,
                &mut c,
                &Event::CommandReply {
                    id: restore_preroll_id,
                    error: 0,
                },
            ),
            Ok(None)
        );
        // Must advance to Next::Restore (set demuxer-max-back-bytes 0) immediately,
        // not drop restore_preroll_id and stall into 3s Err(Decoder).
        assert_eq!(
            r.poll_line(&client, &c, now + Duration::from_millis(100)),
            Ok(None)
        );
        let restore_back_id = r.last;
        assert_ne!(restore_back_id, restore_preroll_id);
        assert_ne!(restore_back_id, clock_id);
        assert_eq!(
            r.observe(
                &client,
                &mut c,
                &Event::CommandReply {
                    id: restore_back_id,
                    error: 0,
                },
            ),
            Ok(None)
        );
        assert_eq!(
            r.poll_line(&client, &c, now + Duration::from_millis(200)),
            Ok(Some(Action::Subtitle(seek_line)))
        );
        r.settle(Some(Action::Subtitle(seek_line)));

        // Meanwhile ResumeClock still accepts its own clock_id and settles deferred CycleAudio.
        let pts = answer(clock_id, PTS, Value::Double(1.5));
        assert_eq!(r.observe(&client, &mut c, &pts), Ok(None));
        let (_, rx) = std::sync::mpsc::sync_channel(1);
        assert_eq!(r.dispatch(&client, &mut c, &rx), Ok(None));
        assert_eq!(
            r.finished,
            [Receipt::Rejected(line_cmd), Receipt::Applied(audio_cmd)]
        );

        // ResumeClock polling while a foreground PendingReply is in flight must also keep
        // the foreground reply ID intact.
        let (mut r2, mut c2) = paused_without_clock(now);
        c2.property("pause", Value::Flag(false));
        let speed_id = started(&mut r2, Action::SpeedPercent(125));
        let probe_id = request(&mut r2, &c2, now, Request::Clock);
        assert_ne!(probe_id, speed_id);
        assert_eq!(r2.reply(speed_id, 0), Reply::Done);
    }

    #[test]
    fn ir051_subtitle_write_timeout_and_revoked_cleanup_fail_closed() {
        use super::super::subtitles::{SubtitleInput, SubtitleTrack, Subtitles};
        use iris_core::SubtitleSlot::Primary;
        let session = session_for(iris_core::State::default());
        let command = |change| session.command(Action::Subtitle(change)).unwrap();
        let attach = command(SubtitleAction::Attach(Primary));
        let input = SubtitleInput::default();
        let track = SubtitleTrack::parse("lrc", "[00:00]opening").unwrap();
        input.enqueue(attach, track, || Ok(())).unwrap();
        let mut current = Observed {
            subtitles: Subtitles::new(attach.id(), input),
            ..Observed::default()
        };
        current.subtitles.embedded_tracks(&[iris_mpv::Track {
            kind: iris_mpv::TrackKind::Subtitle,
            id: 3,
            language: "es".into(),
            title: String::new(),
        }]);
        assert!(current.subtitles.apply(attach));
        let before = current.subtitles.snapshot(Duration::ZERO);
        let client = super::super::open(0.into()).unwrap();
        let now = Instant::now();

        // (a) & (b): Timeout on set sid or set sub-delay must retire the uncertain mpv client.
        for change in [
            before.select_embedded(Some(3)),
            SubtitleAction::DelayByMs(200),
        ] {
            let mut r = Receipts::default();
            let cmd = command(change);
            r.active = Some(cmd);
            assert_eq!(r.submit(&client, cmd, &mut current), None);
            let deadline = r.subtitle.as_ref().unwrap().deadline;
            assert_eq!(
                r.poll_subtitle(&mut current, deadline, |_, _| panic!()),
                Err(Error::Decoder),
                "IR-051: timed-out subtitle write soft-rejected instead of retiring client"
            );
            assert!(r.pending.is_none());
        }

        // (c): DisableRevokedTrack gets a fresh 3s budget and survives past the original deadline.
        let mut r = Receipts::default();
        let cmd = command(before.select_embedded(Some(3)));
        r.active = Some(cmd);
        assert_eq!(r.submit(&client, cmd, &mut current), None);
        let old_id = r.last;
        let old_deadline = now + Duration::from_secs(3);
        r.subtitle.as_mut().unwrap().deadline = old_deadline;
        current.subtitles.embedded_tracks(&[iris_mpv::Track {
            kind: iris_mpv::TrackKind::Subtitle,
            id: 3,
            language: "ja".into(),
            title: String::new(),
        }]);
        current.subtitles.embedded_selected(Some(3));
        assert_eq!(r.reply(old_id, 0), Reply::Done);
        let at_revoked = now + Duration::from_millis(2900);
        let mut issued = None;
        assert_eq!(
            r.poll_subtitle(&mut current, at_revoked, |id, args| {
                assert_eq!(args, ["set", "sid", "no"]);
                issued = Some(id);
                true
            }),
            Ok(None)
        );
        let cleanup_id = issued.unwrap();
        assert_ne!(cleanup_id, old_id);
        // Past old_deadline (3.0s), fresh budget (5.9s) must still wait and complete cleanly.
        assert_eq!(
            r.poll_subtitle(&mut current, now + Duration::from_millis(3500), |_, _| {
                panic!()
            }),
            Ok(None)
        );
        assert_eq!(r.reply(cleanup_id, 0), Reply::Done);
        current.subtitles.embedded_selected(None);
        assert_eq!(
            r.poll_subtitle(&mut current, now + Duration::from_millis(3600), |_, _| {
                panic!()
            }),
            Ok(Some(cmd.action()))
        );
        assert!(r.ready());

        // (d): DisableRevokedTrack enqueue failure, negative reply, and fresh-budget timeout all retire.
        for mode in ["enqueue_err", "reply_err", "timeout"] {
            let before = current.subtitles.snapshot(Duration::ZERO);
            let mut r = Receipts::default();
            let cmd = command(before.select_embedded(Some(3)));
            r.active = Some(cmd);
            assert_eq!(r.submit(&client, cmd, &mut current), None);
            let old_id = r.last;
            current.subtitles.embedded_tracks(&[iris_mpv::Track {
                kind: iris_mpv::TrackKind::Subtitle,
                id: 3,
                language: if mode == "enqueue_err" {
                    "fr"
                } else if mode == "reply_err" {
                    "de"
                } else {
                    "ko"
                }
                .into(),
                title: String::new(),
            }]);
            current.subtitles.embedded_selected(Some(3));
            assert_eq!(r.reply(old_id, 0), Reply::Done);
            let at = now + Duration::from_millis(2900);
            if mode == "enqueue_err" {
                assert_eq!(
                    r.poll_subtitle(&mut current, at, |_, _| false),
                    Err(Error::Decoder)
                );
            } else {
                assert_eq!(r.poll_subtitle(&mut current, at, |_, _| true), Ok(None));
                if mode == "reply_err" {
                    assert_eq!(r.reply(r.last, -1), Reply::Retire);
                } else {
                    assert_eq!(
                        r.poll_subtitle(&mut current, at + Duration::from_secs(3), |_, _| {
                            panic!()
                        }),
                        Err(Error::Decoder)
                    );
                }
            }
            // Reset embedded track back to unselected before next subcase.
            current.subtitles.embedded_selected(None);
        }
    }

    #[test]
    fn timed_out_toggle_resamples_pause_before_dispatching_the_next_toggle() {
        let client = super::super::open(0.into()).unwrap();
        let mut c = Observed::default();
        let session = session_for(c.state);
        let first = session.command(Action::Toggle).unwrap();
        let second = session.command(Action::Toggle).unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        tx.send(first).unwrap();
        tx.send(second).unwrap();
        let mut r = Receipts::default();
        assert_eq!(r.dispatch(&client, &mut c, &rx), Ok(None));
        let first_id = r.last;
        let old = c.pause_observer;
        let pause = |id, paused| Event::PropertyChange {
            id,
            name: "pause".into(),
            value: Value::Flag(paused),
        };
        // Deliver mpv's actual reply but suppress the old subscription.
        let deadline = Instant::now() + Duration::from_secs(2);
        while r.pending.is_some() {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero());
            let event = client.wait_event(rem.as_secs_f64()).unwrap();
            if matches!(event, Event::CommandReply { id, .. } if id == first_id) {
                c.pump_event(&client, &mut r, event).unwrap();
            }
        }
        // mpv accepted the pause but the original notification did not arrive.
        r.pause.as_mut().unwrap().deadline = Instant::now();
        let failure = r.dispatch(&client, &mut c, &rx).unwrap();
        assert_eq!(failure, Some(Action::Toggle));
        r.settle(failure);
        assert_eq!(r.finished, [Receipt::Rejected(first)]);
        assert_eq!(r.dispatch(&client, &mut c, &rx), Ok(None));
        assert!(
            r.active.is_none(),
            "second toggle used the pre-timeout state"
        );
        let fresh = c.pause_observer;
        assert_ne!(fresh, old);
        c.pump_event(&client, &mut r, pause(old, true)).unwrap();
        assert!(!r.ready() && !c.state.paused);
        // The replacement subscription must produce a real initial sample
        // even though the player has not changed state again.
        while !r.ready() {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero());
            let event = client.wait_event(rem.as_secs_f64()).unwrap();
            c.pump_event(&client, &mut r, event).unwrap();
        }
        assert!(c.state.paused);
        assert_eq!(r.dispatch(&client, &mut c, &rx), Ok(None));
        assert_eq!(r.active, Some(second));
        assert!(matches!(
            r.pause.as_ref().unwrap().wait,
            PauseWait::Target(false)
        ));
        let reply = Event::CommandReply {
            id: r.last,
            error: 0,
        };
        c.pump_event(&client, &mut r, reply).unwrap();
        c.pump_event(&client, &mut r, pause(old, false)).unwrap();
        assert!(!r.ready() && c.state.paused);
        c.pump_event(&client, &mut r, pause(fresh, false)).unwrap();
        c.pump_event(&client, &mut r, pause(old, true)).unwrap();
        assert!(r.ready() && !c.state.paused);
        assert_eq!(
            r.finished,
            [Receipt::Rejected(first), Receipt::Applied(second)]
        );
    }

    #[test]
    fn timed_out_pause_waits_for_a_late_reply_and_bounds_recovery() {
        for deliver_reply in [false, true] {
            let client = super::super::open(0.into()).unwrap();
            let (mut c, mut r) = (Observed::default(), Receipts::default());
            let cmd = session_for(c.state).command(Action::Toggle).unwrap();
            r.active = Some(cmd);
            assert_eq!(r.submit(&client, cmd, &mut c), None);
            let id = r.last;
            let old = c.pause_observer;
            let deadline = r.pause.as_ref().unwrap().deadline;
            let failed = r.poll_pause(&client, &mut c, deadline).unwrap();
            assert_eq!(failed, Some(Action::Toggle));
            r.settle(failed);
            assert!(!r.ready());
            assert_eq!(c.pause_observer, old);
            if deliver_reply {
                c.pump_event(&client, &mut r, Event::CommandReply { id, error: 0 })
                    .unwrap();
                assert_eq!(r.poll_pause(&client, &mut c, deadline), Ok(None));
                assert_ne!(c.pause_observer, old);
                assert!(!r.ready());
            }
            let recovery = r.pause.as_ref().unwrap().deadline;
            assert_eq!(r.poll_pause(&client, &mut c, recovery), Err(Error::Decoder));
            assert_eq!(r.finished, [Receipt::Rejected(cmd)]);
        }
    }

    #[test]
    fn a_replay_seek_timeout_preserves_the_pending_resume() {
        let client = super::super::open(0.into()).unwrap();
        let mut c = Observed::default();
        c.state.paused = true;
        c.state.duration = Some(Duration::from_secs(30));
        let replay = session_for(c.state).command(Action::Replay).unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        tx.send(replay).unwrap();
        let mut r = Receipts::default();
        assert_eq!(r.dispatch(&client, &mut c, &rx), Ok(None));
        let seek = Event::CommandReply {
            id: r.last,
            error: 0,
        };
        c.pump_event(&client, &mut r, seek).unwrap();
        let resume = r.last;
        r.motion.as_mut().unwrap().deadline = Instant::now();
        let failure = r.dispatch(&client, &mut c, &rx).unwrap();
        assert_eq!(failure, Some(Action::Replay));
        r.settle(failure);
        assert_eq!(r.pending.as_ref().unwrap().id, resume);
        c.pump_event(
            &client,
            &mut r,
            Event::CommandReply {
                id: resume,
                error: 0,
            },
        )
        .unwrap();
        assert!(!r.ready());
        let playing = Event::PropertyChange {
            id: c.pause_observer,
            name: "pause".into(),
            value: Value::Flag(false),
        };
        c.pump_event(&client, &mut r, playing).unwrap();
        assert!(r.ready() && !c.state.paused);
        assert_eq!(r.finished, [Receipt::Rejected(replay)]);
    }

    #[test]
    fn ir052_toggle_controls_replay_pause_confirmation_and_timeouts() {
        let now = Instant::now();
        let client = super::super::open(0.into()).unwrap();

        // 1. Playing -> Toggle (pause) -> SeekBy waits for PropertyChange("pause", true)
        //    so SeekBy resolves in paused absolute mode instead of playing relative mode.
        let mut c = Observed {
            loaded: true,
            has_frame: true,
            ..Observed::default()
        };
        c.state.paused = false;
        c.state.position = Duration::from_secs(10);
        c.state.duration = Some(Duration::from_secs(60));
        let session = session_for(c.state);
        let toggle = session.command(Action::Toggle).unwrap();
        let seek_by = session.command(Action::SeekBy(5)).unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        tx.send(toggle).unwrap();
        tx.send(seek_by).unwrap();
        let mut r = Receipts::default();
        assert_eq!(r.dispatch(&client, &mut c, &rx), Ok(None));
        let toggle_id = r.last;
        assert_eq!(
            r.observe(
                &client,
                &mut c,
                &Event::CommandReply {
                    id: toggle_id,
                    error: 0,
                },
            ),
            Ok(None)
        );
        assert!(!r.ready());
        assert_eq!(r.dispatch(&client, &mut c, &rx), Ok(None));
        assert_eq!(r.active, Some(toggle));
        let paused_ev = Event::PropertyChange {
            id: 1,
            name: "pause".into(),
            value: Value::Flag(true),
        };
        assert_eq!(r.observe(&client, &mut c, &paused_ev), Ok(None));
        r.settle(None);
        c.event(paused_ev).unwrap();
        assert!(r.ready() && c.state.paused);
        assert_eq!(r.finished, [Receipt::Applied(toggle)]);
        assert_eq!(
            seek_at_dispatch(Action::SeekBy(5), &c),
            Action::Seek(Duration::from_secs(15))
        );

        // 2. PropertyChange("pause") arriving BEFORE CommandReply(ok) still holds ready() until
        //    CommandReply arrives, then completes immediately without waiting for another event.
        let mut r = Receipts::default();
        let cmd = session.command(Action::Toggle).unwrap();
        r.active = Some(cmd);
        assert_eq!(r.submit(&client, cmd, &mut c), None);
        let id = r.last;
        let unpause_ev = Event::PropertyChange {
            id: 1,
            name: "pause".into(),
            value: Value::Flag(false),
        };
        assert_eq!(r.observe(&client, &mut c, &unpause_ev), Ok(None));
        c.event(unpause_ev).unwrap();
        assert!(
            !r.ready(),
            "Toggle must wait for CommandReply even after PropertyChange"
        );
        assert_eq!(
            r.observe(&client, &mut c, &Event::CommandReply { id, error: 0 }),
            Ok(None)
        );
        r.settle(None);
        assert!(r.ready() && !c.state.paused);
        assert_eq!(r.finished, [Receipt::Applied(cmd)]);

        // 3. Toggle negative CommandReply rejects cleanly; 3s timeout without PropertyChange rejects cleanly.
        let mut r = Receipts::default();
        let cmd = session.command(Action::Toggle).unwrap();
        r.active = Some(cmd);
        assert_eq!(r.submit(&client, cmd, &mut c), None);
        assert_eq!(
            r.observe(
                &client,
                &mut c,
                &Event::CommandReply {
                    id: r.last,
                    error: -1
                }
            ),
            Ok(Some(Action::Toggle))
        );
        assert!(r.ready());

        let mut r = Receipts::default();
        let cmd = session.command(Action::Toggle).unwrap();
        r.active = Some(cmd);
        assert_eq!(r.submit(&client, cmd, &mut c), None);
        let id = r.last;
        let deadline = r.pause.as_ref().unwrap().deadline;
        assert_eq!(
            r.observe(&client, &mut c, &Event::CommandReply { id, error: 0 }),
            Ok(None)
        );
        assert!(!r.ready());
        assert_eq!(
            r.poll_pause(&client, &mut c, deadline),
            Ok(Some(Action::Toggle))
        );
        assert!(!r.ready());

        // 4. Replay from paused waits for PropertyChange("pause", false);
        //    normal control: Replay while already playing confirms on CommandReply without hanging.
        for was_paused in [true, false] {
            let mut c = Observed {
                loaded: true,
                has_frame: true,
                ..Observed::default()
            };
            c.state.paused = was_paused;
            c.state.duration = Some(Duration::from_secs(30));
            let session = session_for(c.state);
            let replay = session.command(Action::Replay).unwrap();
            let mut r = Receipts {
                active: Some(replay),
                ..Receipts::default()
            };
            assert_eq!(r.submit(&client, replay, &mut c), None);
            let seek_id = r.last;
            // Seek completes and triggers set_paused(false).
            assert_eq!(
                r.observe(
                    &client,
                    &mut c,
                    &Event::CommandReply {
                        id: seek_id,
                        error: 0
                    }
                ),
                Ok(None)
            );
            let unpause_id = r.last;
            assert_ne!(unpause_id, seek_id);
            r.motion.as_mut().unwrap().observe(&Event::Seek);
            r.motion.as_mut().unwrap().observe(&Event::PlaybackRestart);
            assert_eq!(
                r.observe(
                    &client,
                    &mut c,
                    &Event::CommandReply {
                        id: unpause_id,
                        error: 0,
                    },
                ),
                Ok(None)
            );
            assert_eq!(r.poll_motion(&c, now), Ok(None));
            if was_paused {
                assert!(
                    !r.ready(),
                    "Paused Replay must wait for PropertyChange(\"pause\", false)"
                );
                let ev = Event::PropertyChange {
                    id: 1,
                    name: "pause".into(),
                    value: Value::Flag(false),
                };
                assert_eq!(r.observe(&client, &mut c, &ev), Ok(None));
                c.event(ev).unwrap();
                assert!(r.ready());
            } else {
                assert!(
                    r.ready(),
                    "Playing Replay must not hang waiting for redundant pause event"
                );
            }
        }
    }
}
