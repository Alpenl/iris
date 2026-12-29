//! Sequence commands without blocking the media event loop.
use super::{Error, Observed};
mod switch;
use iris_core::{Action, Command};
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
    last: u64,
    pending: Option<Action>,
    switching: Option<Switch>,
    resume_clock: Option<ResumeClock>,
}

#[derive(Debug, PartialEq)]
enum Reply {
    Stale,
    Done,
    Rejected(Action),
    Retire,
    Resume,
}

impl Receipts {
    pub(super) fn idle_wait(&self) -> Duration {
        Duration::from_millis(if self.switching.is_some() { 10 } else { 250 })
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
        self.audio_event(event, current, Instant::now());
        if let Event::CommandReply { id, error } = *event
            && id > 1
        {
            match self.reply(id, error) {
                Reply::Retire => return Err(Error::Decoder),
                Reply::Rejected(action) => return Ok(Some(action)),
                Reply::Resume => return Ok(self.submit(client, Action::Toggle, true, current)),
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
        current: &Observed,
        commands: &Receiver<Command>,
    ) -> Result<Option<Action>, Error> {
        if self.switching.is_some() || self.resume_clock.is_some() {
            let restoring = self.restoring();
            if let Some(failed) = self.poll_switch(current, Instant::now(), |serial, request| {
                request.send(client, serial).is_ok()
            }) {
                // Never let another operation inherit a temporary seek policy.
                // A failed restore retires this isolated client.
                if restoring {
                    return Err(Error::Decoder);
                }
                return Ok(Some(failed));
            }
        }
        if self.ready()
            && let Ok(command) = commands.try_recv()
        {
            return Ok(self.submit(client, command.action(), false, current));
        }
        Ok(None)
    }

    fn ready(&self) -> bool {
        self.pending.is_none() && self.switching.is_none()
    }

    fn poll_switch(
        &mut self,
        current: &Observed,
        now: Instant,
        issue: impl FnOnce(u64, Request) -> bool,
    ) -> Option<Action> {
        let serial = self.next_id();
        let progress = if let Some(change) = self.switching.as_mut() {
            change.poll(current, self.pending.is_some(), now)
        } else {
            // A resumed clock query has its own receipt. Never displace a
            // control awaiting its command reply from the same player.
            self.resume_clock
                .as_mut()?
                .poll(current, now, self.pending.is_none().then_some(serial))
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
                self.resume_clock = Some(ResumeClock::new(target, now));
                return None;
            }
            Progress::Send(request) => {
                self.last = serial;
                if issue(self.last, request) {
                    if !matches!(request, Request::SampleRate | Request::Clock) {
                        self.pending = Some(Action::CycleAudio);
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
        Some(Action::CycleAudio)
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

    fn submit(
        &mut self,
        client: &Mpv,
        action: Action,
        resume: bool,
        observed: &Observed,
    ) -> Option<Action> {
        debug_assert!(self.ready());
        let id = self.next_id();
        let queued = match action {
            Action::Toggle if resume => client.command_with_reply(id, &["set", "pause", "no"]),
            Action::Toggle => client.command_with_reply(id, &["cycle", "pause"]),
            Action::Replay => client.command_with_reply(id, &["seek", "0", "absolute+exact"]),
            Action::Seek(at) => client.command_with_reply(
                id,
                &["seek", &at.as_secs_f64().to_string(), "absolute+exact"],
            ),
            Action::Volume(level) => client.set_property_f64_with_reply(id, "volume", level.into()),
            Action::SpeedPercent(speed) => {
                client.set_property_f64_with_reply(id, "speed", f64::from(speed) / 100.)
            }
            Action::CycleAudio => {
                let Some(target) = observed.next_audio() else {
                    return Some(action);
                };
                let now = Instant::now();
                self.resume_clock = None;
                self.switching = Some(Switch::new(target, now));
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

    fn change_at(now: Instant) -> (Receipts, Observed) {
        let mut receipts = Receipts {
            switching: Some(Switch::new(17, now)),
            ..Receipts::default()
        };
        let mut current = Observed::default();
        current.property("track-list", Value::AudioTracks(vec![3, 17]));
        current.property("aid", Value::Str("3".to_owned()));
        assert_eq!(current.next_audio(), Some(17));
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
        assert_eq!(c.next_audio(), Some(3));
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

    #[test]
    fn paused_video_resyncs_once_and_waits_for_restore_before_seeking() {
        let now = Instant::now();
        let (mut receipts, mut current) = change_at(now);
        current.property("aid", Value::Str("17".into()));
        current.property("pause", Value::Flag(true));
        current.has_frame = true;
        receipts.audio_event(&Event::AudioReconfig, &mut current, now);
        assert_eq!(receipts.reply(receipts.last, 0), Reply::Done);
        let rate = request(&mut receipts, &current, now, Request::SampleRate);
        receipts.audio_event(&answer(rate, "", Value::None), &mut current, now);
        let enable = request(&mut receipts, &current, now, Request::EnablePreroll);
        wait(&mut receipts, &current, now);
        assert_eq!(receipts.reply(enable, 0), Reply::Done);
        let seek = request(&mut receipts, &current, now, Request::Resync);
        // A restart may precede its receipt. Neither one alone releases commands.
        receipts.audio_event(&Event::PlaybackRestart, &mut current, now);
        wait(&mut receipts, &current, now);
        assert_eq!(receipts.reply(seek, 0), Reply::Done);
        let restore = request(&mut receipts, &current, now, Request::Restore);
        assert_eq!(receipts.reply(seek, 0), Reply::Stale);
        wait(&mut receipts, &current, now);
        receipts.audio_event(
            &Event::CommandReply {
                id: restore,
                error: 0,
            },
            &mut current,
            now,
        );
        assert_eq!(receipts.reply(restore, 0), Reply::Done);
        assert!(!receipts.restoring());
        let rate = request(&mut receipts, &current, now, Request::SampleRate);
        receipts.audio_event(&answer(rate, "", Value::None), &mut current, now);
        wait(&mut receipts, &current, now);
        let later = now + Duration::from_millis(20);
        request(&mut receipts, &current, later, Request::SampleRate);
    }

    #[test]
    fn in_flight_seek_precedes_selection_and_failed_restore_retires_the_client() {
        let now = Instant::now();
        let mut receipts = Receipts {
            switching: Some(Switch::new(17, now)),
            ..Receipts::default()
        };
        let mut current = Observed {
            seeking: true,
            has_frame: true,
            audio_output: true,
            ..Observed::default()
        };
        wait(&mut receipts, &current, now);
        current.seeking = false;
        let select = request(&mut receipts, &current, now, Request::Select(17));
        assert_eq!(receipts.reply(select, 0), Reply::Done);
        current.property("pause", Value::Flag(true));
        current.property("aid", Value::Str("17".into()));
        receipts.audio_event(&Event::AudioReconfig, &mut current, now);
        let rate = request(&mut receipts, &current, now, Request::SampleRate);
        receipts.audio_event(&answer(rate, "", Value::None), &mut current, now);
        let enable = request(&mut receipts, &current, now, Request::EnablePreroll);
        assert_eq!(receipts.reply(enable, 0), Reply::Done);
        let seek = request(&mut receipts, &current, now, Request::Resync);
        assert_eq!(receipts.reply(seek, 0), Reply::Done);
        wait(&mut receipts, &current, now);
        receipts.audio_event(&Event::PlaybackRestart, &mut current, now);
        let restore = request(&mut receipts, &current, now, Request::Restore);
        assert_eq!(receipts.reply(restore, -1), Reply::Retire);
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
