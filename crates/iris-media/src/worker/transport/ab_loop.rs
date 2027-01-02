//! One native property write at a time. Leave keep-open and loop-file
//! untouched, including on clear. Never publish a half-adjusted range.
use super::{Action, Duration, Error, Event, Format, Instant, Mpv, Observed, Receipts, Value};
use iris_core::{AbLoop, AudioTrack};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Request {
    ReadClock,
    A(Option<Duration>),
    B(Option<Duration>),
}

impl Request {
    pub(super) fn send(self, client: &Mpv, id: u64) -> iris_mpv::Result<()> {
        let (key, time) = match self {
            Self::ReadClock => return client.get_property_async(id, "time-pos", Format::Double),
            Self::A(time) => ("ab-loop-a", time),
            Self::B(time) => ("ab-loop-b", time),
        };
        match time {
            Some(t) => client.set_property_f64_with_reply(id, key, t.as_secs_f64()),
            None => client.command_with_reply(id, &["set", key, "no"]),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    ReadClock(Option<AudioTrack>, Duration),
    First(Request, Request),
    Last(Option<Request>),
    Restore,
}

#[derive(Clone, Copy)]
pub(super) struct Change {
    action: Action,
    target: AbLoop,
    step: Step,
    serial: u64,
    deadline: Instant,
}

fn plan(from: AbLoop, to: AbLoop) -> Option<(Request, Step)> {
    use AbLoop::{Off, Range, Start};
    use Request::{A, B};
    let single = Step::Last(None);
    Some(match (from, to) {
        (Off, Start(a)) => (A(Some(a)), single),
        (Start(_), Off) => (A(None), single),
        (Range { end, .. }, Off) => (B(None), Step::First(A(None), B(Some(end)))),
        (Start(a), Range { start, end }) if a != start => {
            (A(Some(start)), Step::First(B(Some(end)), A(Some(a))))
        }
        (Start(_), Range { end, .. }) => (B(Some(end)), single),
        (Range { start: a, end: b }, Range { start, end }) if start == a && end != b => {
            (B(Some(end)), single)
        }
        (Range { start: a, end: b }, Range { start, end }) if start != a && end == b => {
            (A(Some(start)), single)
        }
        _ => return None,
    })
}

impl Receipts {
    fn send_loop(
        &mut self,
        mut change: Change,
        request: Request,
        issue: impl FnOnce(u64, Request) -> bool,
    ) -> bool {
        let id = self.alloc_id();
        issue(id, request) && {
            change.serial = id;
            self.loop_change = Some(change);
            true
        }
    }

    pub(super) fn start_loop(
        &mut self,
        action: Action,
        current: &Observed,
        issue: impl FnOnce(u64, Request) -> bool,
    ) -> Option<Action> {
        let (write, step) = if action == Action::ClearAbLoop {
            plan(current.state.ab_loop, AbLoop::Off)?
        } else {
            let Some(duration) = current.state.duration else {
                return Some(action);
            };
            let audio = current.state.audio;
            if current.seeking || (!current.can_step_frames() && audio.is_none()) {
                return Some(action);
            }
            (Request::ReadClock, Step::ReadClock(audio, duration))
        };
        let change = Change {
            action,
            target: AbLoop::Off,
            step,
            serial: 0,
            deadline: Instant::now() + Duration::from_secs(3),
        };
        (!self.send_loop(change, write, issue)).then_some(action)
    }

    pub(super) fn poll_loop(&mut self, now: Instant) -> Result<Option<Action>, Error> {
        let Some(change) = self.loop_change else {
            return Ok(None);
        };
        if now < change.deadline {
            return Ok(None);
        }
        self.loop_change = None;
        if matches!(change.step, Step::ReadClock(..)) {
            Ok(Some(change.action))
        } else {
            Err(Error::Decoder)
        }
    }

    pub(super) fn observe_loop(
        &mut self,
        current: &mut Observed,
        event: &Event,
        mut issue: impl FnMut(u64, Request) -> bool,
    ) -> Result<Option<Action>, Error> {
        let Some(mut change) = self.loop_change else {
            return Ok(None);
        };
        let now = Instant::now();
        if now >= change.deadline {
            return self.poll_loop(now);
        }
        let rejected = Ok(Some(change.action));
        if let Step::ReadClock(audio, duration) = change.step {
            let interrupted = match event {
                Event::Seek | Event::StartFile(_) | Event::FileLoaded | Event::EndFile { .. } => {
                    true
                }
                Event::AudioReconfig => audio.is_some() && !current.can_step_frames(),
                Event::PropertyChange {
                    name,
                    value: Value::Flag(true),
                    ..
                } => name == "eof-reached" && !current.state.ended,
                _ => false,
            };
            if current.seeking
                || interrupted
                || current.state.audio != audio
                || current.state.duration != Some(duration)
            {
                self.loop_change = None;
                return rejected;
            }
            let Event::GetPropertyReply {
                id,
                name,
                error,
                value,
            } = event
            else {
                return Ok(None);
            };
            if *id != change.serial {
                return Ok(None);
            }
            self.loop_change = None;
            let (0, "time-pos", Value::Double(seconds)) = (*error, name.as_str(), value) else {
                return rejected;
            };
            let before = current.state.ab_loop;
            let Some(target) = self
                .mark_position(current, *seconds)
                .and_then(|pos| before.mark(pos, duration))
            else {
                return rejected;
            };
            let Some((write, step)) = plan(before, target) else {
                return Ok(None);
            };
            change.target = target;
            change.step = step;
            return Ok((!self.send_loop(change, write, issue)).then_some(change.action));
        }
        let Event::CommandReply { id, error } = *event else {
            return Ok(None);
        };
        if id != change.serial {
            return Ok(None);
        }
        self.loop_change = None;
        let undo = match (change.step, error >= 0) {
            (Step::First(then, undo), true) => {
                change.step = Step::Last(Some(undo));
                if self.send_loop(change, then, &mut issue) {
                    return Ok(None);
                }
                undo
            }
            (Step::Last(_), true) => {
                current.state.ab_loop = change.target;
                return Ok(None);
            }
            (Step::Last(Some(undo)), false) => undo,
            (Step::Restore, false) => return Err(Error::Decoder),
            _ => return rejected,
        };
        change.step = Step::Restore;
        if !self.send_loop(change, undo, issue) {
            return Err(Error::Decoder);
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Request::{A, B, ReadClock};

    fn timed() -> Observed {
        let mut c = Observed {
            has_frame: true,
            ..Observed::default()
        };
        c.state.duration = Some(Duration::from_secs(12));
        c
    }

    fn clock(id: u64, seconds: f64) -> Event {
        Event::GetPropertyReply {
            id,
            name: "time-pos".into(),
            error: 0,
            value: Value::Double(seconds),
        }
    }

    fn reply(id: u64, error: i32) -> Event {
        Event::CommandReply { id, error }
    }

    fn paused_audio() -> Observed {
        let mut c = timed();
        c.has_frame = false;
        c.no_video = true;
        c.state.paused = true;
        c.property("track-list", crate::worker::tests::audio_tracks(&[3, 17]));
        c.property("aid", Value::Str("3".into()));
        c
    }

    fn start_read(r: &mut Receipts, c: &Observed) {
        assert_eq!(
            r.start_loop(Action::CycleAbLoop, c, |_, op| op == ReadClock),
            None
        );
    }

    fn observe_only(
        ev: &Event,
        r: &mut Receipts,
        c: &mut Observed,
    ) -> Result<Option<Action>, Error> {
        r.observe_loop(c, ev, |_, _| panic!("unexpected loop write"))
    }

    fn observe_write(ev: &Event, r: &mut Receipts, c: &mut Observed, expected: Request) {
        assert_eq!(r.observe_loop(c, ev, |_, op| op == expected), Ok(None));
    }

    #[test]
    fn marks_follow_the_latest_track_and_ignore_superseded_reads() {
        let (mut r, mut c, mark) = (Receipts::default(), paused_audio(), Action::CycleAbLoop);
        for (name, updated) in [
            ("aid", Value::Str("17".into())),
            ("aid", Value::Str("3".into())),
            ("track-list", crate::worker::tests::audio_tracks(&[3, 42])),
            ("duration", Value::Double(15.)),
        ] {
            start_read(&mut r, &c);
            c.property(name, updated);
            assert_eq!(
                observe_only(&clock(r.last, 5.), &mut r, &mut c),
                Ok(Some(mark))
            );
            assert!(r.ready() && c.state.ab_loop == AbLoop::Off);
        }
        let late = clock(r.last, 5.);
        start_read(&mut r, &c);
        c.property("track-list", crate::worker::tests::audio_tracks(&[3, 42]));
        assert_eq!(observe_only(&late, &mut r, &mut c), Ok(None));
        let pos = Duration::from_millis(1375);
        observe_write(&clock(r.last, 1.375), &mut r, &mut c, A(Some(pos)));
        assert_eq!(observe_only(&reply(r.last, 0), &mut r, &mut c), Ok(None));
        assert_eq!(c.state.ab_loop, AbLoop::Start(pos));
    }

    #[test]
    fn losing_the_audio_route_or_reaching_eof_invalidates_only_the_in_flight_read() {
        let (mut c, mark, mut r) = (paused_audio(), Action::CycleAbLoop, Receipts::default());
        for ev in [
            Event::AudioReconfig,
            Event::StartFile(42),
            Event::FileLoaded,
            Event::EndFile {
                reason: iris_mpv::EndReason::Eof,
                error: 0,
                playlist_entry_id: 1,
            },
            Event::PropertyChange {
                id: 11,
                name: "eof-reached".into(),
                value: Value::Flag(true),
            },
        ] {
            start_read(&mut r, &c);
            let stale = clock(r.last, 5.);
            assert_eq!(observe_only(&ev, &mut r, &mut c), Ok(Some(mark)));
            assert_eq!(observe_only(&stale, &mut r, &mut c), Ok(None));
            assert!(r.ready() && c.state.ab_loop == AbLoop::Off);
        }
        c.state.ended = true;
        start_read(&mut r, &c);
        let end = c.state.duration.unwrap();
        observe_write(&clock(r.last, 12.), &mut r, &mut c, A(Some(end)));
        assert_eq!(
            observe_only(&Event::AudioReconfig, &mut r, &mut c),
            Ok(None)
        );
        assert_eq!(observe_only(&reply(r.last, 0), &mut r, &mut c), Ok(None));
        assert_eq!(c.state.ab_loop, AbLoop::Start(end));
    }

    #[test]
    fn reconfiguring_audio_does_not_discard_an_unchanged_video_clock() {
        let mut c = timed();
        c.property("track-list", crate::worker::tests::audio_tracks(&[3]));
        c.property("aid", Value::Str("3".into()));
        let mut r = Receipts::default();
        start_read(&mut r, &c);
        assert_eq!(
            observe_only(&Event::AudioReconfig, &mut r, &mut c),
            Ok(None)
        );
        let at = Duration::from_secs(4);
        observe_write(&clock(r.last, 4.), &mut r, &mut c, A(Some(at)));
        assert_eq!(observe_only(&reply(r.last, 0), &mut r, &mut c), Ok(None));
        assert_eq!(c.state.ab_loop, AbLoop::Start(at));
    }

    #[test]
    fn non_crossing_marks_only_change_the_selected_native_endpoint() {
        let t = Duration::from_secs;
        let (mut c, mut r) = (timed(), Receipts::default());
        for (sec, expected) in [
            (1, A(Some(t(1)))),
            (9, B(Some(t(9)))),
            (8, B(Some(t(8)))),
            (3, A(Some(t(3)))),
        ] {
            let before = c.state.ab_loop;
            start_read(&mut r, &c);
            observe_write(&clock(r.last, f64::from(sec)), &mut r, &mut c, expected);
            assert!(c.state.ab_loop == before && !r.ready());
            assert_eq!(observe_only(&reply(r.last, 0), &mut r, &mut c), Ok(None));
            assert!(r.ready());
        }
        assert_eq!(
            c.state.ab_loop,
            AbLoop::Range {
                start: t(3),
                end: t(8)
            }
        );
    }

    #[test]
    fn a_missing_write_receipt_cannot_release_a_session_with_unknown_loop_state() {
        let (mut c, mut r) = (timed(), Receipts::default());
        c.state.ab_loop = AbLoop::Start(Duration::from_secs(1));
        assert_eq!(
            r.start_loop(Action::ClearAbLoop, &c, |_, op| op == A(None)),
            None
        );
        assert_eq!(
            r.poll_loop(Instant::now() + Duration::from_secs(4)),
            Err(Error::Decoder)
        );
    }

    #[test]
    fn late_or_invalid_clocks_cannot_mark_a_previous_frame() {
        let (mut c, mut r, mark) = (timed(), Receipts::default(), Action::CycleAbLoop);
        c.seeking = true;
        assert_eq!(r.start_loop(mark, &c, |_, _| panic!()), Some(mark));
        c.seeking = false;
        start_read(&mut r, &c);
        let stale = r.last;
        assert_eq!(
            r.poll_loop(Instant::now() + Duration::from_secs(4)),
            Ok(Some(mark))
        );
        for s in [f64::NAN, f64::INFINITY, -1., 13.] {
            start_read(&mut r, &c);
            assert_eq!(observe_only(&clock(stale, 3.), &mut r, &mut c), Ok(None));
            assert!(!r.ready());
            assert_eq!(
                observe_only(&clock(r.last, s), &mut r, &mut c),
                Ok(Some(mark))
            );
            assert!(r.ready());
        }
        start_read(&mut r, &c);
        assert_eq!(observe_only(&Event::Seek, &mut r, &mut c), Ok(Some(mark)));
        assert_eq!(c.state.ab_loop, AbLoop::Off);
    }

    #[test]
    fn a_failed_second_write_restores_the_previous_pair_before_accepting_more_input() {
        let t = Duration::from_secs;
        let mut c = timed();
        let original = AbLoop::Range {
            start: t(2),
            end: t(9),
        };
        c.state.ab_loop = original;
        let clear = Action::ClearAbLoop;
        for restored in [true, false] {
            let mut r = Receipts::default();
            assert_eq!(r.start_loop(clear, &c, |_, op| op == B(None)), None);
            let first = r.last;
            observe_write(&reply(first, 0), &mut r, &mut c, A(None));
            assert_eq!(observe_only(&reply(first, -1), &mut r, &mut c), Ok(None));
            assert_eq!(c.state.ab_loop, original);
            observe_write(&reply(r.last, -1), &mut r, &mut c, B(Some(t(9))));
            assert!(!r.ready());
            let res = observe_only(
                &reply(r.last, if restored { 0 } else { -1 }),
                &mut r,
                &mut c,
            );
            assert_eq!(
                res,
                if restored {
                    Ok(Some(clear))
                } else {
                    Err(Error::Decoder)
                }
            );
            assert_eq!(c.state.ab_loop, original);
        }
    }

    #[test]
    fn reverse_mark_waits_for_both_writes_and_failed_enqueue_undoes_the_first() {
        let t = Duration::from_secs;
        let (original, pair, mark) = (
            AbLoop::Start(t(9)),
            AbLoop::Range {
                start: t(2),
                end: t(9),
            },
            Action::CycleAbLoop,
        );
        for enqueue in [true, false] {
            let (mut r, mut c) = (Receipts::default(), timed());
            c.state.ab_loop = original;
            start_read(&mut r, &c);
            observe_write(&clock(r.last, 2.), &mut r, &mut c, A(Some(t(2))));
            let mut writes = vec![];
            let ok = reply(r.last, 0);
            assert_eq!(
                r.observe_loop(&mut c, &ok, |_, op| {
                    writes.push(op);
                    enqueue || op == A(Some(t(9)))
                }),
                Ok(None)
            );
            assert_eq!((c.state.ab_loop, writes[0]), (original, B(Some(t(9)))));
            if !enqueue {
                assert_eq!(writes[1], A(Some(t(9))));
            }
            assert_eq!(
                observe_only(&reply(r.last, 0), &mut r, &mut c),
                Ok((!enqueue).then_some(mark))
            );
            assert_eq!(c.state.ab_loop, if enqueue { pair } else { original });
            assert!(r.ready());
        }
    }
}
