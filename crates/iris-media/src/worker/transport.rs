//! Sequence commands without blocking the media event loop.
use super::audio_output::{AudioOutput, Progress as OutputProgress};
use super::color::adjustment;
use super::{
    Error, Observed, decoder,
    levels::{self, Change, Write},
};
mod ab_loop;
mod chapter;
mod switch;
use iris_core::{Action, Command, Receipt};
use iris_mpv::{Event, Format, Mpv, Value};
use std::{
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};
use switch::{Progress, Request, ResumeClock, Switch};

// One outstanding transport command per session. The client can deliver
// its receipt after newer observations. Never use a receipt as a clock.
#[derive(Default)]
pub(super) struct Receipts {
    // mpv request IDs belong to individual writes. A user command can
    // span multiple writes, retries or a later resume-clock check.
    active: Option<Command>,
    deferred: Option<Command>,
    pub(super) finished: Vec<Receipt>,
    pub(super) output: AudioOutput,
    last: u64,
    pending: Option<Action>,
    switching: Option<Switch>,
    resume_clock: Option<ResumeClock>,
    motion: Option<Motion>,
    paused_chapter: Option<chapter::Paused>,
    loop_change: Option<ab_loop::Change>,
    levels: Option<Change>,
    decoding: Option<decoder::Change>,
    adjustment: Option<adjustment::Change>,
}

/// mpv can merge consecutive backsteps and a seek clears the native
/// frame counter before it pauses. A command reply alone cannot release
/// the next input in either case.
struct Motion {
    action: Action,
    deadline: Instant,
    waiting: Waiting,
}

enum Waiting {
    NextFrame(Duration),
    Seek,
    Restart,
    Settled,
}

impl Motion {
    fn begin(action: Action, position: Duration, now: Instant) -> Option<Self> {
        let waiting = match action {
            Action::Replay
            | Action::Seek(_)
            | Action::SeekBy(_)
            | Action::FrameBack
            | Action::NextChapter
            | Action::PrevChapter => Waiting::Seek,
            Action::FrameForward => Waiting::NextFrame(position),
            _ => return None,
        };
        Some(Self {
            action,
            deadline: now + Duration::from_secs(3),
            waiting,
        })
    }

    fn observe(&mut self, event: &Event) {
        match event {
            Event::Seek if !matches!(self.waiting, Waiting::NextFrame(_)) => {
                self.waiting = Waiting::Restart;
            }
            // A backstep's updated time-pos may arrive after PlaybackRestart.
            // A fresh pause also confirms a step back to the old clock value.
            Event::PropertyChange {
                name,
                value: Value::Flag(true),
                ..
            } if name == "pause" && matches!(self.waiting, Waiting::NextFrame(_)) => {
                self.waiting = Waiting::Settled;
            }
            Event::PlaybackRestart if matches!(self.waiting, Waiting::Restart) => {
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
            Waiting::NextFrame(start) => {
                current.state.paused && (current.state.position > start || current.state.ended)
            }
            Waiting::Settled => {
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

#[derive(Debug, PartialEq, Eq)]
enum FrameBackPlan {
    StepBack,
    SeekToEnd {
        pause_first: bool,
        duration: Duration,
    },
}

// At natural EOF, libmpv's `frame-back-step` can leave the clock on a
// post-video audio timestamp (e.g. 5.96s after a 5.95s final frame) so the
// next backstep lands on the same final frame again. Pausing and seeking to
// `duration` clamps cleanly onto the final video frame PTS.
fn frame_back_plan(observed: &Observed) -> FrameBackPlan {
    if observed.state.ended
        && let Some(duration) = observed.state.duration
    {
        FrameBackPlan::SeekToEnd {
            pause_first: !observed.state.paused,
            duration,
        }
    } else {
        FrameBackPlan::StepBack
    }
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
            // An internal pause after a timed-out step has no second owner.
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
            self.finished.push(if failed {
                Receipt::Rejected(command)
            } else {
                Receipt::Applied(command)
            });
        }
    }

    pub(super) fn idle_wait(&self) -> Duration {
        Duration::from_millis(
            if self.switching.is_some() || self.output.busy() || self.adjusting() {
                10
            } else {
                250
            },
        )
    }

    fn restoring(&self) -> bool {
        self.switching.as_ref().is_some_and(Switch::restoring)
    }

    pub(super) fn observe(
        &mut self,
        client: &Mpv,
        current: &mut Observed,
        event: &Event,
    ) -> Result<Option<Action>, Error> {
        if let Some(motion) = &mut self.motion {
            motion.observe(event);
        }
        self.chapter_event(event);
        let now = Instant::now();
        self.output.observe(event, now);
        self.audio_event(event, current, now);
        if let Some(change) = &mut self.adjustment {
            change.observe(self.last, event);
            return Ok(None);
        }
        if let Some(change) = &mut self.decoding {
            change.observe(self.last, event);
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
        Ok(None)
    }

    fn audio_event(&mut self, event: &Event, current: &mut Observed, now: Instant) {
        if let Some(change) = self.switching.as_mut() {
            change.observe(self.last, event, current, now);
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
            let restoring = self.restoring();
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
        if let Some(failed) = self.poll_motion(current, Instant::now()) {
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
            && let Some(failed) = self.advance_levels(client, current)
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
            && self.switching.is_none()
            && self.motion.is_none()
            && self.loop_change.is_none()
            && self.levels.is_none()
            && self.decoding.is_none()
            && !self.adjusting()
    }

    pub(super) fn adjusting(&self) -> bool {
        self.adjustment.is_some()
    }

    pub(super) fn adjustment_redraw(&self) -> bool {
        self.adjustment
            .as_ref()
            .is_some_and(adjustment::Change::redraw)
    }

    pub(super) fn adjustment_presented(&mut self, now: Instant) -> bool {
        let Some(change) = self.adjustment.take_if(|c| c.presented(now)) else {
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
            let change = self.adjustment.as_mut()?;
            match change.poll(current, now) {
                adjustment::Progress::Send(request) => {
                    let sent = request.send(client, serial);
                    change.sent(request, sent);
                    if sent {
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
        self.adjustment.take().map(|change| change.action())
    }

    pub(super) fn decoder_action(&self) -> Option<Action> {
        self.decoding.as_ref().map(|change| change.action)
    }

    fn poll_decoder(
        &mut self,
        current: &mut Observed,
        now: Instant,
        issue: impl FnOnce(u64, decoder::Request) -> bool,
    ) -> Option<Action> {
        let id = self.next_id();
        let change = self.decoding.as_mut()?;
        match change.poll(current, now) {
            decoder::Progress::Wait => return None,
            decoder::Progress::Applied => {
                self.decoding = None;
                return None;
            }
            decoder::Progress::Send(request) if issue(id, request) => {
                self.last = id;
                return None;
            }
            decoder::Progress::Rejected | decoder::Progress::Send(_) => {}
        }
        self.decoding.take().map(|change| change.action)
    }

    fn poll_motion(&mut self, current: &Observed, now: Instant) -> Option<Action> {
        let motion = self.motion.as_ref()?;
        // Recheck the deadline even if both the reply and the restart
        // arrived in this poll. A late receipt cannot confirm a new mark.
        if now >= motion.deadline {
            self.pending = None;
            return self.motion.take().map(|motion| motion.action);
        }
        if self.pending.is_none() && motion.settled(current) {
            self.motion = None;
        }
        None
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
            // A resumed clock query has its own receipt. Never displace a
            // control awaiting its command reply from the same player.
            let clock = self.resume_clock.as_mut()?;
            (
                clock.action,
                clock.poll(current, now, self.pending.is_none().then_some(serial)),
            )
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
                if issue(self.last, request) {
                    if !matches!(request, Request::SampleRate | Request::Clock) {
                        self.pending = Some(action);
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

    fn advance_levels(&mut self, client: &Mpv, current: &Observed) -> Option<Action> {
        self.poll_levels(current, Instant::now(), |id, write| {
            match write {
                Write::Volume(v) => {
                    client.set_property_f64_with_reply(id, "volume", levels::mpv_volume(v))
                }
                Write::Muted(muted) => client
                    .command_with_reply(id, &["set", "mute", if muted { "yes" } else { "no" }]),
                Write::Boost(enabled) => client.command_with_reply(
                    id,
                    &["set", "volume-max", if enabled { "200" } else { "100" }],
                ),
                Write::Delay(ms) => {
                    client.set_property_f64_with_reply(id, "audio-delay", f64::from(ms) / 1000.)
                }
                Write::Speed(speed) => {
                    client.set_property_f64_with_reply(id, "speed", f64::from(speed) / 100.)
                }
                Write::Pitch(enabled) => client.command_with_reply(
                    id,
                    &[
                        "set",
                        "audio-pitch-correction",
                        if enabled { "yes" } else { "no" },
                    ],
                ),
            }
            .is_ok()
        })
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
                self.pending = Some(change.action);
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

    fn reply(&mut self, id: u64, error: i32) -> Reply {
        if id != self.last {
            return Reply::Stale;
        }
        let Some(action) = self.pending.take() else {
            return Reply::Stale;
        };
        if error < 0 {
            self.motion = None;
            self.levels = None;
            let restoring = self.restoring();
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
        // Replay resumes after the seek reply. Keep later input fenced
        // until both the restart event and this new reply have arrived.
        debug_assert!(self.pending.is_none() && self.switching.is_none());
        let id = self.next_id();
        let value = if paused { "yes" } else { "no" };
        if client
            .command_with_reply(id, &["set", "pause", value])
            .is_err()
        {
            self.motion = None;
            return Some(Action::Toggle);
        }
        self.last = id;
        self.pending = Some(Action::Toggle);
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
        let queued = match seek_at_dispatch(action, observed) {
            Action::Toggle => client.command_with_reply(id, &["cycle", "pause"]),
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
            Action::FrameBack => match frame_back_plan(observed) {
                FrameBackPlan::SeekToEnd {
                    pause_first,
                    duration,
                } => {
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
                }
                FrameBackPlan::StepBack => client.command_with_reply(id, &["frame-back-step"]),
            },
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
            Action::Subtitle(change) => {
                if !observed.subtitles.apply(command) {
                    return Some(action);
                }
                let write = observed.subtitles.player_write(change)?;
                client.command_with_reply(id, &write.each_ref().map(String::as_str))
            }
            Action::VideoAdjust(target) => {
                let now = Instant::now();
                let Some(change) = adjustment::Change::new(target, observed, now) else {
                    return Some(action);
                };
                self.adjustment = Some(change);
                return self.poll_adjustment(client, observed, now);
            }
            Action::Hwdec(_) | Action::Deinterlace(_) => {
                let now = Instant::now();
                let Some(change) = decoder::Change::new(action, observed, now) else {
                    return Some(action);
                };
                self.decoding = Some(change);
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
                return self.advance_levels(client, observed);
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
                self.switching = Some(Switch::new(target, action, now));
                return self.poll_switch(observed, now, |serial, request| {
                    request.send(client, serial).is_ok()
                });
            }
        };
        if queued.is_err() {
            return Some(action);
        }
        self.last = id;
        self.pending = Some(action);
        self.motion = Motion::begin(action, observed.state.position, Instant::now());
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(receipts: &mut Receipts, action: Action) -> u64 {
        assert!(receipts.ready());
        receipts.last = receipts.next_id();
        receipts.pending = Some(action);
        receipts.last
    }

    #[test]
    fn decoder_writes_and_readbacks_own_one_receipt_even_after_a_timeout() {
        use iris_core::DeinterlaceMode;
        let now = Instant::now();
        let action = Action::Deinterlace(DeinterlaceMode::Yes);
        let mut session = iris_core::Session::default();
        let id = session.begin().unwrap();
        let mut c = Observed {
            loaded: true,
            has_frame: true,
            ..Observed::default()
        };
        c.state.can_step_frames = true;
        c.property("vid", Value::Str("3".into()));
        c.property("deinterlace", Value::Str("no".into()));
        c.decoder.publish(&mut c.state, None);
        assert!(session.observe(id, c.state));
        let mut r = Receipts::default();
        let mut old = 0;
        for (queued, complete) in [(false, false), (true, false), (true, true)] {
            let command = session.command(action).unwrap();
            assert!(r.ready());
            r.active = Some(command);
            r.decoding = decoder::Change::new(action, &c, now);
            assert_eq!(r.decoder_action(), Some(action));
            let mut failed = r.poll_decoder(&mut c, now, |_, request| {
                assert_eq!(request, decoder::Request::Set("deinterlace", "yes"));
                queued
            });
            if queued {
                let write = r.last;
                assert!(write > old);
                r.decoding.as_mut().unwrap().observe(
                    write,
                    &Event::CommandReply {
                        id: write,
                        error: 0,
                    },
                );
                c.property("deinterlace", Value::Str("yes".into()));
                assert_eq!(
                    r.poll_decoder(&mut c, now, |_, request| {
                        assert_eq!(request, decoder::Request::Read("deinterlace"));
                        true
                    }),
                    None
                );
                let read = r.last;
                assert!(read > write);
                let reply = |id| Event::GetPropertyReply {
                    id,
                    error: 0,
                    name: "deinterlace".into(),
                    value: Value::Str("yes".into()),
                };
                r.decoding.as_mut().unwrap().observe(read, &reply(old));
                assert_eq!(r.poll_decoder(&mut c, now, |_, _| panic!()), None);
                r.settle(None);
                assert!(r.finished.is_empty());
                r.decoding.as_mut().unwrap().observe(read, &reply(read));
                let when = if complete {
                    now
                } else {
                    now + Duration::from_secs(3)
                };
                failed = r.poll_decoder(&mut c, when, |_, _| panic!());
                old = read;
            }
            assert_eq!(failed, (!complete).then_some(action));
            r.settle(failed);
            r.settle(None);
            assert_eq!(
                r.finished,
                [if complete {
                    Receipt::Applied(command)
                } else {
                    Receipt::Rejected(command)
                }]
            );
            r.finished.clear();
            assert!(r.ready());
        }
    }

    #[test]
    fn a_device_transaction_holds_the_transport_until_its_own_receipt() {
        use iris_core::audio_output::{OutputRequest, OutputStatus};
        let mut r = Receipts::default();
        let mut snapshot = r.output.snapshot();
        snapshot.status = OutputStatus::Reselect;
        let request = OutputRequest {
            device: snapshot.devices[0].choice,
            policy: snapshot.policy,
        };
        let mut session = iris_core::Session::default();
        let id = session.begin().unwrap();
        assert!(session.observe(
            id,
            iris_core::State {
                output_menu: snapshot.menu(),
                ..iris_core::State::default()
            }
        ));
        let command = session.command(Action::AudioOutput(request)).unwrap();
        assert!(
            !AudioOutput::default().begin(request, Instant::now()),
            "stale menu"
        );
        r.active = Some(command);
        assert!(r.output.begin(request, Instant::now()));
        assert!(!r.ready());
        let serial = r.next_id();
        assert_eq!(r.output_progress(OutputProgress::Sent, serial), Ok(None));
        assert_eq!(r.reply(serial, 0), Reply::Stale);
        assert!(r.next_id() > serial);
        r.settle(None);
        assert!(r.finished.is_empty());
        assert_eq!(
            r.output_progress(OutputProgress::Retire, serial),
            Err(Error::Audio)
        );
        let failed = r.output_progress(OutputProgress::Rejected, serial).unwrap();
        r.settle(failed);
        assert_eq!(r.finished, [Receipt::Rejected(command)]);
    }

    #[test]
    fn resumed_track_and_new_control_complete_exactly_once() {
        let mut session = iris_core::Session::default();
        let id = session.begin().unwrap();
        let now = Instant::now();
        let (mut r, mut current) = paused_without_clock(now);
        current.property("track-list", crate::worker::tests::audio_tracks(&[7, 17]));
        assert!(session.observe(id, current.state));
        let track = session.command(Action::CycleAudio).unwrap();
        let speed = session.command(Action::SpeedPercent(150)).unwrap();
        r.active = Some(track);
        r.settle(None);
        assert!(r.finished.is_empty());
        assert_eq!(r.deferred, Some(track));

        current.property("pause", Value::Flag(false));
        let _clock = request(&mut r, &current, now, Request::Clock);
        r.active = Some(speed);
        let serial = started(&mut r, speed.action());
        let later = now + Duration::from_secs(4);
        let failed = r.poll_switch(&current, later, |_, _| panic!());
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
        let mut session = iris_core::Session::default();
        let id = session.begin().unwrap();
        let mut current = Observed::default();
        assert!(session.observe(id, current.state));
        for (action, write) in [
            (Action::SpeedPercent(150), Write::Speed(150)),
            (Action::PitchCorrection(false), Write::Pitch(false)),
        ] {
            let command = session.command(action).unwrap();
            let now = Instant::now();
            let mut r = Receipts {
                active: Some(command),
                levels: Change::new(action, &current.state, now),
                ..Receipts::default()
            };
            assert_eq!(r.poll_levels(&current, now, |_, w| w == write), None);
            let serial = r.last;
            assert_eq!(r.reply(serial, 0), Reply::Done);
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
        let now = Instant::now();
        let current = Observed::default();
        for action in [Action::SeekBy(5), Action::NextChapter, Action::PrevChapter] {
            for late in [Duration::ZERO, Duration::from_millis(1)] {
                let mut receipts = Receipts::default();
                let serial = started(&mut receipts, action);
                receipts.motion = Motion::begin(action, Duration::ZERO, now);
                let motion = receipts.motion.as_mut().unwrap();
                let expires = motion.deadline;
                motion.observe(&Event::Seek);
                motion.observe(&Event::PlaybackRestart);
                assert_eq!(receipts.reply(serial, 0), Reply::Done);
                assert_eq!(receipts.poll_motion(&current, expires + late), Some(action));
                assert!(receipts.ready());
                assert_eq!(receipts.reply(serial, 0), Reply::Stale);
                assert_eq!(receipts.poll_motion(&current, expires + late), None);
            }
        }
    }

    #[test]
    fn chapter_navigation_fences_later_marks_until_seek_restart_and_reply() {
        let now = Instant::now();
        let current = Observed::default();
        let mut receipts = Receipts::default();
        for action in [Action::NextChapter, Action::PrevChapter] {
            let id = started(&mut receipts, action);
            receipts.motion = Motion::begin(action, Duration::ZERO, now);
            receipts
                .motion
                .as_mut()
                .unwrap()
                .observe(&Event::PlaybackRestart);
            assert_eq!(receipts.reply(id, 0), Reply::Done);
            assert_eq!(receipts.poll_motion(&current, now), None);
            assert!(!receipts.ready());
            receipts.motion.as_mut().unwrap().observe(&Event::Seek);
            assert_eq!(receipts.poll_motion(&current, now), None);
            assert!(!receipts.ready());
            receipts
                .motion
                .as_mut()
                .unwrap()
                .observe(&Event::PlaybackRestart);
            assert_eq!(receipts.poll_motion(&current, now), None);
            assert!(receipts.ready());
        }
    }

    #[test]
    fn paused_deltas_use_the_latest_displayed_frame_and_never_publish_a_target() {
        let mut current = Observed::default();
        current.state.duration = Some(Duration::from_secs(10));
        current.state.position = Duration::from_millis(1500);
        let forward = Action::SeekBy(5);
        assert_eq!(seek_at_dispatch(forward, &current), forward);
        current.state.paused = true;
        let at = |ms| Action::Seek(Duration::from_millis(ms));
        assert_eq!(seek_at_dispatch(forward, &current), at(6500));
        assert_eq!(current.state.position, Duration::from_millis(1500));
        assert_eq!(seek_at_dispatch(Action::SeekBy(i32::MIN), &current), at(0));
        current.state.position = Duration::from_millis(6500);
        assert_eq!(seek_at_dispatch(forward, &current), at(10000));
        assert_eq!(seek_at_dispatch(Action::SeekBy(-5), &current), at(1500));
        assert_eq!(
            seek_at_dispatch(Action::FrameBack, &current),
            Action::FrameBack
        );
    }

    #[test]
    fn frame_back_waits_for_both_seek_restart_and_its_own_reply() {
        let now = Instant::now();
        let mut r = Receipts::default();
        let mut c = Observed::default();
        c.state.paused = true;
        let id = started(&mut r, Action::FrameBack);
        r.motion = Motion::begin(Action::FrameBack, c.state.position, now);
        let motion = r.motion.as_mut().unwrap();
        motion.observe(&Event::PlaybackRestart);
        assert!(
            !motion.settled(&c),
            "an unrelated restart cannot finish a step"
        );
        motion.observe(&Event::Seek);
        motion.observe(&Event::PlaybackRestart);
        assert_eq!(r.poll_motion(&c, now), None);
        assert!(!r.ready(), "the command reply is still outstanding");
        assert_eq!(r.reply(id, 0), Reply::Done);
        c.seeking = true;
        assert_eq!(r.poll_motion(&c, now), None);
        assert!(!r.ready());
        c.seeking = false;
        assert_eq!(r.poll_motion(&c, now), None);
        assert!(r.ready());

        let id = started(&mut r, Action::FrameBack);
        r.motion = Motion::begin(Action::FrameBack, c.state.position, now);
        assert_eq!(r.reply(id, -1), Reply::Rejected(Action::FrameBack));
        assert!(r.ready());
    }

    #[test]
    fn forward_step_requires_a_pause_and_timeouts_revoke_late_replies() {
        let now = Instant::now();
        let mut r = Receipts::default();
        let mut c = Observed::default();
        let id = started(&mut r, Action::FrameForward);
        r.motion = Motion::begin(Action::FrameForward, c.state.position, now);
        assert_eq!(r.reply(id, 0), Reply::Done);
        c.state.position = Duration::from_millis(50);
        assert_eq!(r.poll_motion(&c, now), None);
        assert!(!r.ready(), "the native frame counter has not paused yet");
        c.state.paused = true;
        assert_eq!(r.poll_motion(&c, now), None);
        assert!(r.ready());

        let action = Action::SeekBy(-30);
        let late = started(&mut r, action);
        r.motion = Motion::begin(action, c.state.position, now);
        assert_eq!(
            r.poll_motion(&c, now + Duration::from_secs(4)),
            Some(action)
        );
        let next = started(&mut r, Action::Volume(12));
        assert_eq!(r.reply(late, 0), Reply::Stale);
        assert_eq!(r.reply(next, 0), Reply::Done);
    }

    #[test]
    fn a_timed_out_native_step_restores_pause_before_another_input() {
        let client = super::super::open(0.into()).unwrap();
        let mut current = Observed::default();
        let mut r = Receipts::default();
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
        assert!(!r.ready(), "the automatic pause is still pending");
        assert_eq!(r.reply(late, 0), Reply::Stale);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !r.ready() || !current.state.paused {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "no native pause after a timeout");
            let event = client.wait_event(remaining.as_secs_f64()).unwrap();
            assert_eq!(r.observe(&client, &mut current, &event), Ok(None));
            current.event(event).unwrap();
        }
    }

    fn change_at(now: Instant) -> (Receipts, Observed) {
        let mut receipts = Receipts {
            switching: Some(Switch::new(17, Action::CycleAudio, now)),
            ..Receipts::default()
        };
        let mut current = Observed::default();
        current.property("track-list", crate::worker::tests::audio_tracks(&[3, 17]));
        current.property("aid", Value::Str("3".to_owned()));
        assert_eq!(current.audio_target(Action::CycleAudio), Some(17));
        current.property("current-ao", Value::Str("null".to_owned()));
        current.property("audio-params/samplerate", Value::Int(16000));
        request(&mut receipts, &current, now, Request::Select(17));
        (receipts, current)
    }

    const RATE: &str = "audio-params/samplerate";
    const PTS: &str = "audio-pts";

    fn request(r: &mut Receipts, c: &Observed, now: Instant, expected: Request) -> u64 {
        let mut requested = None;
        assert_eq!(
            r.poll_switch(c, now, |serial, op| {
                assert_eq!(op, expected);
                requested = Some(serial);
                true
            }),
            None
        );
        requested.expect("missing audio route query")
    }
    fn wait(r: &mut Receipts, c: &Observed, now: Instant) {
        assert_eq!(
            r.poll_switch(c, now, |_, _| panic!("query too early")),
            None
        );
        assert!(!r.ready());
    }

    fn answer(id: u64, name: &str, value: Value) -> Event {
        Event::GetPropertyReply {
            id,
            error: if value == Value::None {
                iris_mpv::PROPERTY_UNAVAILABLE
            } else {
                0
            },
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
        assert!(c.ready());
        assert!(
            !r.ready(),
            "sample rate alone must not release the queued seek"
        );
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
        c.property("seeking", Value::Flag(true));
        wait(&mut r, &c, now);
        c.property("seeking", Value::Flag(false));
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
        // An event later in the same batch can invalidate this answer.
        assert!(!r.ready());
        r.audio_event(&Event::AudioReconfig, &mut c, later);
        let third = check(&mut r, &mut c, later);
        r.audio_event(&clock(third), &mut c, later);
        assert_eq!(r.poll_switch(&c, later, |_, _| panic!()), None);
        assert!(r.ready());
    }

    #[test]
    fn missing_paused_pts_requires_new_format_and_timeout_revokes_the_read() {
        let now = Instant::now();
        let (mut r, mut c) = change_at(now);
        c.property("aid", Value::Str("17".into()));
        r.audio_event(&Event::AudioReconfig, &mut c, now);
        assert_eq!(r.reply(r.last, 0), Reply::Done);
        let missing = |r: &mut Receipts, c: &mut Observed, t| {
            let format = request(r, c, t, Request::SampleRate);
            r.audio_event(&answer(format, RATE, Value::Int(16000)), c, t);
            let id = request(r, c, t, Request::Clock);
            r.audio_event(&answer(id, "", Value::None), c, t);
        };
        missing(&mut r, &mut c, now);
        wait(&mut r, &c, now);
        let later = now + Duration::from_millis(20);
        c.property("pause", Value::Flag(true));
        missing(&mut r, &mut c, later);
        c.property("pause", Value::Flag(false));
        // Even a successful paused fallback expires if playback resumes before dispatch.
        c.property("seeking", Value::Flag(true));
        wait(&mut r, &c, later);
        c.property("seeking", Value::Flag(false));
        c.property("pause", Value::Flag(true));
        missing(&mut r, &mut c, later);
        assert_eq!(r.poll_switch(&c, later, |_, _| panic!()), None);
        assert!(r.ready());

        let (mut r, _) = change_at(now);
        let stale = r.last;
        assert_eq!(
            r.poll_switch(&c, now + Duration::from_secs(4), |_, _| panic!()),
            Some(Action::CycleAudio)
        );
        assert!(r.ready());
        let active = started(&mut r, Action::Toggle);
        assert_eq!(r.reply(stale, 0), Reply::Stale);
        assert_eq!(r.reply(active, 0), Reply::Done);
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
        assert_eq!(r.poll_switch(&c, now, |_, _| panic!()), None);
        assert!(r.ready(), "a paused track must still accept commands");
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
        assert_eq!(r.reply(speed, 0), Reply::Done);
        assert_eq!(rejected, Some(Action::CycleAudio));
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
            Some(Action::CycleAudio),
            "a moving video clock cannot confirm the selected audio"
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
    fn resumed_clock_does_not_penalize_pausing_eof_or_removed_tracks() {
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
            assert_eq!(
                r.poll_switch(&c, now + Duration::from_secs(8), |_, _| panic!()),
                None
            );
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
        // A restart may precede its receipt. Neither one alone releases commands.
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
        assert_eq!(r.reply(restore, 0), Reply::Done);
        assert!(!r.restoring());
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
            switching: Some(Switch::new(17, Action::CycleAudio, now)),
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
        // A transient position during reconfiguration must not become the
        // destination of the in-place recovery or a speculative UI clock.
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

        // A late restart from the track change precedes the resync's own Seek.
        r.audio_event(&Event::PlaybackRestart, &mut c, now);
        assert_eq!(r.reply(seek, 0), Reply::Done);
        wait(&mut r, &c, now);
        assert!(r.restoring());
        r.audio_event(&Event::Seek, &mut c, now);
        c.property("seeking", Value::Flag(true));
        r.audio_event(&Event::PlaybackRestart, &mut c, now);
        wait(&mut r, &c, now);
        c.property("seeking", Value::Flag(false));
        // A new Seek in the same batch invalidates the earlier restart.
        r.audio_event(&Event::Seek, &mut c, now);
        wait(&mut r, &c, now);
        r.audio_event(&Event::PlaybackRestart, &mut c, now);
        request(&mut r, &c, now, Request::Restore);
    }

    #[test]
    fn in_flight_seek_precedes_selection_and_failed_restore_retires_the_client() {
        let now = Instant::now();
        let mut r = Receipts {
            switching: Some(Switch::new(17, Action::CycleAudio, now)),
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
    fn direct_selection_checks_the_actual_list_again_before_a_deferred_switch() {
        let now = Instant::now();
        let mut current = Observed::default();
        current.property(
            "track-list",
            crate::worker::tests::audio_tracks(&[3, 17, 42]),
        );
        current.property("aid", Value::Str("3".into()));
        let choice = iris_core::AudioTrack {
            ordinal: 3,
            ..current.state.audio.unwrap()
        };
        let action = Action::SelectAudio(choice);
        assert_eq!(current.audio_target(action), Some(42));
        assert_eq!(current.audio_target(Action::CycleAudio), Some(17));
        let mut receipts = Receipts {
            switching: Some(Switch::new(42, action, now)),
            ..Receipts::default()
        };
        current.seeking = true;
        wait(&mut receipts, &current, now);
        current.property(
            "track-list",
            crate::worker::tests::audio_tracks(&[3, 42, 17]),
        );
        current.seeking = false;
        assert_eq!(current.audio_target(action), None);
        assert_eq!(
            receipts.poll_switch(&current, now, |_, _| panic!("stale track")),
            Some(action)
        );
        assert!(receipts.ready());
        // Returning to the original order does not revive the old menu.
        current.property(
            "track-list",
            crate::worker::tests::audio_tracks(&[3, 17, 42]),
        );
        assert_eq!(current.audio_target(action), None);
    }

    #[test]
    fn a_selected_track_keeps_its_own_failure_identity_through_pause_and_resume() {
        let now = Instant::now();
        let mut current = Observed::default();
        current.property("track-list", crate::worker::tests::audio_tracks(&[3, 17]));
        current.property("aid", Value::Str("3".into()));
        current.property("current-ao", Value::Str("null".into()));
        let action = Action::SelectAudio(iris_core::AudioTrack {
            ordinal: 2,
            ..current.state.audio.unwrap()
        });
        let mut receipts = Receipts {
            switching: Some(Switch::new(17, action, now)),
            ..Receipts::default()
        };
        let select = request(&mut receipts, &current, now, Request::Select(17));
        current.state.paused = true;
        current.property("aid", Value::Str("17".into()));
        current.property("track-list", crate::worker::tests::audio_tracks(&[3, 17]));
        receipts.audio_event(&Event::AudioReconfig, &mut current, now);
        assert_eq!(receipts.reply(select, 0), Reply::Done);
        let rate = request(&mut receipts, &current, now, Request::SampleRate);
        receipts.audio_event(&answer(rate, RATE, Value::Int(48000)), &mut current, now);
        let pts = request(&mut receipts, &current, now, Request::Clock);
        receipts.audio_event(&answer(pts, "", Value::None), &mut current, now);
        assert_eq!(receipts.poll_switch(&current, now, |_, _| panic!()), None);
        current.state.paused = false;
        let resumed = request(&mut receipts, &current, now, Request::Clock);
        assert_ne!(resumed, pts);
        receipts.audio_event(&answer(pts, PTS, Value::Double(1.)), &mut current, now);
        assert_eq!(
            receipts.poll_switch(&current, now + Duration::from_secs(4), |_, _| panic!()),
            Some(action)
        );
        assert!(receipts.ready());
    }

    #[test]
    fn level_receipts_never_release_an_unconfirmed_or_newer_write() {
        let now = Instant::now();
        let mut current = Observed::default();
        current.state.muted = true;
        let action = Action::Volume(38);
        let mut r = Receipts {
            levels: Change::new(action, &current.state, now),
            ..Receipts::default()
        };
        assert_eq!(
            r.poll_levels(&current, now, |_, write| write == Write::Volume(38)),
            None
        );
        let gain = r.last;
        assert_eq!(r.reply(gain, 0), Reply::Done);
        assert!(!r.ready());
        assert_eq!(
            r.poll_levels(&current, now, |_, _| panic!("too soon")),
            None
        );
        current.property("volume", Value::Double(levels::mpv_volume(38)));
        assert_eq!(
            r.poll_levels(&current, now, |_, write| write == Write::Muted(false)),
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
        assert_eq!(r.reply(stale, 0), Reply::Stale);
        assert_eq!(r.reply(fresh, 0), Reply::Done);
        assert!(r.ready());
    }

    #[test]
    fn eof_frame_back_plans_exact_seek_to_duration_with_pause_when_playing() {
        let mut observed = Observed::default();
        observed.state.duration = Some(Duration::from_secs(6));
        assert_eq!(frame_back_plan(&observed), FrameBackPlan::StepBack);

        observed.state.ended = true;
        observed.state.paused = false;
        assert_eq!(
            frame_back_plan(&observed),
            FrameBackPlan::SeekToEnd {
                pause_first: true,
                duration: Duration::from_secs(6),
            }
        );

        observed.state.paused = true;
        assert_eq!(
            frame_back_plan(&observed),
            FrameBackPlan::SeekToEnd {
                pause_first: false,
                duration: Duration::from_secs(6),
            }
        );

        observed.state.duration = None;
        assert_eq!(frame_back_plan(&observed), FrameBackPlan::StepBack);
    }

    #[test]
    fn delayed_or_failed_controls_cannot_end_the_player() {
        let mut receipts = Receipts::default();
        let first = started(&mut receipts, Action::Toggle);
        assert_eq!(receipts.reply(first + 1, -1), Reply::Stale);
        assert!(!receipts.ready());
        assert_eq!(receipts.reply(first, -1), Reply::Rejected(Action::Toggle));
        let replay = started(&mut receipts, Action::Replay);
        assert_eq!(receipts.reply(first, -1), Reply::Stale);
        assert_eq!(receipts.reply(replay, 0), Reply::Resume);
        assert!(receipts.ready());
    }
}
