//! Sequence commands without blocking the media event loop.
use super::Observed;
use iris_core::{Action, Command};
use iris_mpv::{Event, Format, Mpv, Value};
use std::{
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

// One outstanding transport command per session. The client can deliver
// its receipt after newer observations. Never use a receipt as a clock.
#[derive(Default)]
pub(super) struct Receipts {
    last: u64,
    pending: Option<Action>,
    switching: Option<Switch>,
}

/// libmpv can acknowledge 'set aid' while the decoder still has the old
/// audio clock. Wait for an audio reconfiguration and query a fresh PTS on
/// that route. The query is async so rendering and cancellation keep working.
struct Switch {
    target: u32,
    deadline: Instant,
    configured: bool,
    check: AudioCheck,
    retry_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum AudioCheck {
    Clock,
    ReadingClock,
    SampleRate,
    ReadingSampleRate,
    Confirmed { paused_only: bool },
    Discard,
}

impl Switch {
    fn new(target: u32, now: Instant) -> Self {
        Self {
            target,
            deadline: now + Duration::from_secs(3),
            configured: false,
            check: AudioCheck::Clock,
            retry_at: now,
        }
    }

    fn matches(&self, current: &Observed) -> bool {
        self.configured
            && current.aid == Some(self.target)
            && current.audio_output
            && current.audio_samples
            && !current.seeking
    }
}

#[derive(Debug, PartialEq)]
enum Reply {
    Stale,
    Done,
    Rejected(Action),
    Resume,
}

impl Receipts {
    pub(super) fn idle_wait(&self) -> Duration {
        Duration::from_millis(if self.switching.is_some() { 10 } else { 250 })
    }

    pub(super) fn observe(
        &mut self,
        client: &Mpv,
        current: &Observed,
        event: &Event,
    ) -> Option<Action> {
        if self.switching.is_some() {
            self.audio_event(event, current, Instant::now());
        }
        if let Event::CommandReply { id, error } = *event
            && id > 1
        {
            match self.reply(id, error) {
                Reply::Rejected(action) => return Some(action),
                Reply::Resume => return self.submit(client, Action::Toggle, true, current),
                Reply::Done | Reply::Stale => {}
            }
        }
        None
    }

    pub(super) fn dispatch(
        &mut self,
        client: &Mpv,
        current: &Observed,
        commands: &Receiver<Command>,
    ) -> Option<Action> {
        if self.switching.is_some()
            && let Some(failure) =
                self.poll_switch(current, Instant::now(), |serial, name, format| {
                    client.get_property_async(serial, name, format).is_ok()
                })
        {
            return Some(failure);
        }
        if self.ready()
            && let Ok(command) = commands.try_recv()
        {
            return self.submit(client, command.action(), false, current);
        }
        None
    }

    fn ready(&self) -> bool {
        self.pending.is_none() && self.switching.is_none()
    }

    fn audio_event(&mut self, event: &Event, current: &Observed, now: Instant) {
        let Some(change) = self.switching.as_mut() else {
            return;
        };
        match event {
            Event::AudioReconfig => {
                change.configured = true;
                change.retry_at = now;
                // A newer decoder configuration invalidates any pending read.
                change.check = match change.check {
                    AudioCheck::Clock | AudioCheck::SampleRate | AudioCheck::Confirmed { .. } => {
                        AudioCheck::Clock
                    }
                    _ => AudioCheck::Discard,
                };
            }
            Event::GetPropertyReply {
                id,
                name,
                error,
                value,
            } if *id == self.last => {
                let confirmed = match change.check {
                    // Paused time stretching can withhold audio-pts indefinitely.
                    // Read the decoder sample rate again on this exact route.
                    AudioCheck::ReadingClock
                        if *error == iris_mpv::PROPERTY_UNAVAILABLE && current.state.paused =>
                    {
                        change.check = AudioCheck::SampleRate;
                        return;
                    }
                    AudioCheck::ReadingClock => {
                        name == "audio-pts" && matches!(value,Value::Double(v) if v.is_finite())
                    }
                    AudioCheck::ReadingSampleRate => {
                        current.state.paused
                            && name == "audio-params/samplerate"
                            && matches!(value, Value::Int(rate) if *rate>0)
                    }
                    AudioCheck::Discard => false,
                    _ => return,
                };
                if confirmed && *error == 0 && change.matches(current) && now < change.deadline {
                    // Wait for the event queue to drain. A newer decoder
                    // reconfiguration in the same batch invalidates this reply.
                    change.check = AudioCheck::Confirmed {
                        paused_only: change.check == AudioCheck::ReadingSampleRate,
                    };
                } else {
                    change.check = AudioCheck::Clock;
                    change.retry_at = now + Duration::from_millis(10);
                }
            }
            _ => {}
        }
    }

    fn poll_switch(
        &mut self,
        current: &Observed,
        now: Instant,
        query: impl FnOnce(u64, &str, Format) -> bool,
    ) -> Option<Action> {
        let change = self.switching.as_mut()?;
        if now >= change.deadline {
            self.pending = None;
            self.switching = None;
            return Some(Action::CycleAudio);
        }
        match change.check {
            AudioCheck::Confirmed { paused_only } => {
                if change.matches(current) && (!paused_only || current.state.paused) {
                    self.switching = None;
                    return None;
                }
                change.check = AudioCheck::Clock;
            }
            AudioCheck::SampleRate if !current.state.paused => change.check = AudioCheck::Clock,
            _ => {}
        }
        if self.pending.is_none() && now >= change.retry_at && change.matches(current) {
            let (next, property, format) = match change.check {
                AudioCheck::Clock => (AudioCheck::ReadingClock, "audio-pts", Format::Double),
                AudioCheck::SampleRate => (
                    AudioCheck::ReadingSampleRate,
                    "audio-params/samplerate",
                    Format::Int,
                ),
                _ => return None,
            };
            self.last = self.last.wrapping_add(1).max(2);
            if !query(self.last, property, format) {
                self.switching = None;
                return Some(Action::CycleAudio);
            }
            change.check = next;
        }
        None
    }

    fn begin(&mut self, action: Action) -> u64 {
        debug_assert!(self.ready());
        // 0 ignores replies and 1 is reserved for loadfile.
        self.last = self.last.wrapping_add(1).max(2);
        self.pending = Some(action);
        self.last
    }

    fn reply(&mut self, id: u64, error: i32) -> Reply {
        if id != self.last {
            return Reply::Stale;
        }
        let Some(action) = self.pending.take() else {
            return Reply::Stale;
        };
        if error < 0 {
            self.switching = None;
            return Reply::Rejected(action);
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
        let id = self.begin(action);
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
                    return self.pending.take();
                };
                self.switching = Some(Switch::new(target, Instant::now()));
                client.command_with_reply(id, &["set", "aid", &target.to_string()])
            }
        };
        if queued.is_err() {
            self.switching = None;
            self.pending.take()
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change_at(now: Instant) -> (Receipts, Observed) {
        let mut receipts = Receipts::default();
        receipts.begin(Action::CycleAudio);
        receipts.switching = Some(Switch::new(17, now));
        let mut current = Observed::default();
        current.property("track-list", Value::AudioTracks(vec![3, 17]));
        current.property("aid", Value::Str("3".to_owned()));
        assert_eq!(current.next_audio(), Some(17));
        current.property("current-ao", Value::Str("null".to_owned()));
        current.property("audio-params/samplerate", Value::Int(16000));
        (receipts, current)
    }

    #[test]
    fn reconfiguration_must_match_the_track_clock_and_current_request() {
        let now = Instant::now();
        let (mut receipts, mut current) = change_at(now);
        let wait = |r: &mut Receipts, c: &Observed| {
            assert!(
                r.poll_switch(c, now, |_, _, _| panic!("query too early"))
                    .is_none()
            );
            assert!(!r.ready());
        };
        wait(&mut receipts, &current);
        let accepted = receipts.last;
        assert_eq!(receipts.reply(accepted, 0), Reply::Done);
        wait(&mut receipts, &current);
        receipts.audio_event(&Event::AudioReconfig, &current, now);
        wait(&mut receipts, &current);
        current.property("aid", Value::Str("17".to_owned()));
        assert_eq!(current.next_audio(), Some(3));
        current.property("seeking", Value::Flag(true));
        wait(&mut receipts, &current);
        current.property("seeking", Value::Flag(false));
        current.property("current-ao", Value::None);
        wait(&mut receipts, &current);
        current.property("current-ao", Value::Str("null".to_owned()));
        current.property("audio-params/samplerate", Value::None);
        wait(&mut receipts, &current);
        current.property("audio-params/samplerate", Value::Int(16000));
        let query = |r: &mut Receipts, t| {
            assert_eq!(
                r.poll_switch(&current, t, |_, prop, _| prop == "audio-pts"),
                None
            );
            r.last
        };
        let first = query(&mut receipts, now);
        assert_ne!(first, accepted);
        let clock = |id| Event::GetPropertyReply {
            id,
            error: 0,
            name: "audio-pts".into(),
            value: Value::Double(3.),
        };
        receipts.audio_event(&clock(accepted), &current, now);
        wait(&mut receipts, &current);
        receipts.audio_event(&Event::AudioReconfig, &current, now);
        receipts.audio_event(&clock(first), &current, now);
        let later = now + Duration::from_millis(20);
        let second = query(&mut receipts, later);
        assert_ne!(first, second);
        receipts.audio_event(&clock(first), &current, later);
        assert!(!receipts.ready());
        receipts.audio_event(&clock(second), &current, later);
        // The same batch can still invalidate this answer.
        assert!(!receipts.ready());
        receipts.audio_event(&Event::AudioReconfig, &current, later);
        let third = query(&mut receipts, later);
        assert_ne!(third, second);
        receipts.audio_event(&clock(third), &current, later);
        assert_eq!(
            receipts.poll_switch(&current, later, |_, _, _| panic!()),
            None
        );
        assert!(receipts.ready());
    }

    #[test]
    fn missing_paused_pts_requires_new_format_and_timeout_revokes_the_read() {
        let now = Instant::now();
        let (mut receipts, mut current) = change_at(now);
        current.property("aid", Value::Str("17".to_owned()));
        receipts.audio_event(&Event::AudioReconfig, &current, now);
        assert_eq!(receipts.reply(receipts.last, 0), Reply::Done);
        assert_eq!(receipts.poll_switch(&current, now, |_, _, _| true), None);
        let absent = Event::GetPropertyReply {
            id: receipts.last,
            error: iris_mpv::PROPERTY_UNAVAILABLE,
            name: String::new(),
            value: Value::None,
        };
        receipts.audio_event(&absent, &current, now);
        assert!(!receipts.ready());
        let now = now + Duration::from_millis(20);
        assert_eq!(
            receipts.poll_switch(&current, now, |_, name, _| name == "audio-pts"),
            None,
            "a playing track needs a real clock"
        );
        current.property("pause", Value::Flag(true));
        let unavailable = |id| Event::GetPropertyReply {
            id,
            error: iris_mpv::PROPERTY_UNAVAILABLE,
            name: String::new(),
            value: Value::None,
        };
        receipts.audio_event(&unavailable(receipts.last), &current, now);
        assert_eq!(
            receipts.poll_switch(&current, now, |_, name, _| name
                == "audio-params/samplerate"),
            None
        );
        let format = Event::GetPropertyReply {
            id: receipts.last,
            error: 0,
            name: "audio-params/samplerate".into(),
            value: Value::Int(16000),
        };
        receipts.audio_event(&format, &current, now);
        current.property("pause", Value::Flag(false));
        assert_eq!(
            receipts.poll_switch(&current, now, |_, name, _| name == "audio-pts"),
            None
        );
        assert!(
            !receipts.ready(),
            "the paused fallback expired before dispatch"
        );
        current.property("pause", Value::Flag(true));
        receipts.audio_event(&unavailable(receipts.last), &current, now);
        assert_eq!(
            receipts.poll_switch(&current, now, |_, name, _| name
                == "audio-params/samplerate"),
            None
        );
        receipts.audio_event(
            &Event::GetPropertyReply {
                id: receipts.last,
                error: 0,
                name: "audio-params/samplerate".into(),
                value: Value::Int(16000),
            },
            &current,
            now,
        );
        assert_eq!(
            receipts.poll_switch(&current, now, |_, _, _| panic!()),
            None
        );
        assert!(receipts.ready());

        let (mut receipts, _) = change_at(now);
        let stale = receipts.last;
        assert_eq!(
            receipts.poll_switch(&current, now + Duration::from_secs(4), |_, _, _| panic!()),
            Some(Action::CycleAudio)
        );
        assert!(receipts.ready());
        let active = receipts.begin(Action::Toggle);
        assert_eq!(receipts.reply(stale, 0), Reply::Stale);
        assert_eq!(receipts.reply(active, 0), Reply::Done);
    }

    #[test]
    fn delayed_or_failed_controls_cannot_end_the_player() {
        let mut receipts = Receipts::default();
        let first = receipts.begin(Action::Toggle);
        assert_eq!(receipts.reply(first + 1, -1), Reply::Stale);
        assert!(!receipts.ready());
        assert_eq!(receipts.reply(first, -1), Reply::Rejected(Action::Toggle));
        let replay = receipts.begin(Action::Replay);
        assert_eq!(receipts.reply(first, -1), Reply::Stale);
        assert_eq!(receipts.reply(replay, 0), Reply::Resume);
        assert!(receipts.ready());
    }
}
