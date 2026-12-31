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
            Some(time) => client.set_property_f64_with_reply(id, key, time.as_secs_f64()),
            None => client.command_with_reply(id, &["set", key, "no"]),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    ReadClock {
        audio: Option<AudioTrack>,
        duration: Duration,
    },
    First {
        then: Request,
        undo: Request,
    },
    Last {
        undo: Option<Request>,
    },
    Restore,
}

#[derive(Clone, Copy)]
pub(super) struct Change {
    action: Action,
    target: AbLoop,
    step: Step,
    deadline: Instant,
}

fn plan(from: AbLoop, to: AbLoop) -> Option<(Request, Step)> {
    use AbLoop::{Off, Range, Start};
    use Request::{A, B};
    let single = Step::Last { undo: None };
    Some(match (from, to) {
        (Off, Start(a)) => (A(Some(a)), single),
        (Start(_), Off) => (A(None), single),
        (Range { end, .. }, Off) => (
            B(None),
            Step::First {
                then: A(None),
                undo: B(Some(end)),
            },
        ),
        (Start(a), Range { start, end }) if a != start => (
            A(Some(start)),
            Step::First {
                then: B(Some(end)),
                undo: A(Some(a)),
            },
        ),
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
        change: Change,
        request: Request,
        issue: impl FnOnce(u64, Request) -> bool,
    ) -> bool {
        self.last = self.next_id();
        if !issue(self.last, request) {
            return false;
        }
        self.loop_change = Some(change);
        true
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
            // A seek's restart can precede the corresponding time-pos notification.
            // Read the clock only after the motion fence, never use the old picture.
            let Some(duration) = current.state.duration else {
                return Some(action);
            };
            let audio = current.state.audio;
            if current.seeking || (!current.can_step_frames() && audio.is_none()) {
                return Some(action);
            }
            (Request::ReadClock, Step::ReadClock { audio, duration })
        };
        let change = Change {
            action,
            target: AbLoop::Off,
            step,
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
        if matches!(change.step, Step::ReadClock { .. }) {
            Ok(Some(change.action))
        } else {
            // A missing write reply leaves the native policy unknown.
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
        if let Step::ReadClock { audio, duration } = change.step {
            // A matching request ID cannot authorize a sample from a
            // previous route. Once writes start, still finish or undo them.
            let interrupted = match event {
                Event::Seek | Event::StartFile(_) | Event::FileLoaded | Event::EndFile { .. } => {
                    true
                }
                // A timed video frame keeps its own clock through an
                // output reconfiguration if its track is unchanged.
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
            if *id != self.last {
                return Ok(None);
            }
            self.loop_change = None;
            let (0, "time-pos", Value::Double(seconds)) = (*error, name.as_str(), value) else {
                return rejected;
            };
            let before = current.state.ab_loop;
            let Some(target) = self
                .mark_position(current, *seconds)
                .and_then(|position| before.mark(position, duration))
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
        if id != self.last {
            return Ok(None);
        }
        self.loop_change = None;
        let undo = match (change.step, error >= 0) {
            (Step::First { then, undo }, true) => {
                change.step = Step::Last { undo: Some(undo) };
                if self.send_loop(change, then, &mut issue) {
                    return Ok(None);
                }
                undo
            }
            (Step::Last { .. }, true) => {
                current.state.ab_loop = change.target;
                return Ok(None);
            }
            (Step::Last { undo: Some(undo) }, false) => undo,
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
        let mut current = Observed {
            has_frame: true,
            ..Observed::default()
        };
        current.state.duration = Some(Duration::from_secs(12));
        current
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
        let mut current = timed();
        current.has_frame = false;
        current.no_video = true;
        current.state.paused = true;
        current.property("track-list", crate::worker::tests::audio_tracks(&[3, 17]));
        current.property("aid", Value::Str("3".into()));
        current
    }

    #[test]
    fn marks_follow_the_latest_track_and_ignore_superseded_reads() {
        let mut r = Receipts::default();
        let mut current = paused_audio();
        let mark = Action::CycleAbLoop;
        let read = |_, request| request == ReadClock;
        for (name, updated) in [
            ("aid", Value::Str("17".into())),
            ("aid", Value::Str("3".into())),
            ("track-list", crate::worker::tests::audio_tracks(&[3, 42])),
            ("duration", Value::Double(15.)),
        ] {
            assert_eq!(r.start_loop(mark, &current, read), None);
            current.property(name, updated);
            let stale = clock(r.last, 5.);
            assert_eq!(
                r.observe_loop(&mut current, &stale, |_, _| panic!("stale clock")),
                Ok(Some(mark))
            );
            assert!(r.ready());
            assert_eq!(current.state.ab_loop, AbLoop::Off);
        }
        let late = clock(r.last, 5.);
        assert_eq!(r.start_loop(mark, &current, read), None);
        current.property("track-list", crate::worker::tests::audio_tracks(&[3, 42]));
        assert_eq!(
            r.observe_loop(&mut current, &late, |_, _| panic!()),
            Ok(None)
        );
        let position = Duration::from_millis(1375);
        let fresh = clock(r.last, 1.375);
        assert_eq!(
            r.observe_loop(&mut current, &fresh, |_, op| op == A(Some(position))),
            Ok(None)
        );
        assert_eq!(
            r.observe_loop(&mut current, &reply(r.last, 0), |_, _| panic!()),
            Ok(None)
        );
        assert_eq!(current.state.ab_loop, AbLoop::Start(position));
    }

    #[test]
    fn losing_the_audio_route_or_reaching_eof_invalidates_only_the_in_flight_read() {
        let mut current = paused_audio();
        let mark = Action::CycleAbLoop;
        let mut r = Receipts::default();
        for event in [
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
            assert_eq!(r.start_loop(mark, &current, |_, op| op == ReadClock), None);
            let stale = clock(r.last, 5.);
            assert_eq!(
                r.observe_loop(&mut current, &event, |_, _| panic!()),
                Ok(Some(mark))
            );
            assert_eq!(
                r.observe_loop(&mut current, &stale, |_, _| panic!()),
                Ok(None)
            );
            assert!(r.ready());
            assert_eq!(current.state.ab_loop, AbLoop::Off);
        }
        current.state.ended = true;
        assert_eq!(r.start_loop(mark, &current, |_, op| op == ReadClock), None);
        let end = current.state.duration.unwrap();
        assert_eq!(
            r.observe_loop(&mut current, &clock(r.last, 12.), |_, op| op
                == A(Some(end))),
            Ok(None)
        );
        assert_eq!(
            r.observe_loop(&mut current, &Event::AudioReconfig, |_, _| panic!()),
            Ok(None)
        );
        assert_eq!(
            r.observe_loop(&mut current, &reply(r.last, 0), |_, _| panic!()),
            Ok(None)
        );
        assert_eq!(current.state.ab_loop, AbLoop::Start(end));
    }

    #[test]
    fn reconfiguring_audio_does_not_discard_an_unchanged_video_clock() {
        let mut current = timed();
        current.property("track-list", crate::worker::tests::audio_tracks(&[3]));
        current.property("aid", Value::Str("3".into()));
        let mut r = Receipts::default();
        assert_eq!(
            r.start_loop(Action::CycleAbLoop, &current, |_, op| op == ReadClock),
            None
        );
        assert_eq!(
            r.observe_loop(&mut current, &Event::AudioReconfig, |_, _| panic!()),
            Ok(None)
        );
        let at = Duration::from_secs(4);
        assert_eq!(
            r.observe_loop(&mut current, &clock(r.last, 4.), |_, op| op == A(Some(at))),
            Ok(None)
        );
        assert_eq!(
            r.observe_loop(&mut current, &reply(r.last, 0), |_, _| panic!()),
            Ok(None)
        );
        assert_eq!(current.state.ab_loop, AbLoop::Start(at));
    }

    #[test]
    fn non_crossing_marks_only_change_the_selected_native_endpoint() {
        let t = Duration::from_secs;
        let mut current = timed();
        let mut r = Receipts::default();
        for (second, expected) in [
            (1, A(Some(t(1)))),
            (9, B(Some(t(9)))),
            (8, B(Some(t(8)))),
            (3, A(Some(t(3)))),
        ] {
            let before = current.state.ab_loop;
            assert_eq!(
                r.start_loop(Action::CycleAbLoop, &current, |_, op| op == ReadClock),
                None
            );
            let at = clock(r.last, f64::from(second));
            assert_eq!(
                r.observe_loop(&mut current, &at, |_, op| op == expected),
                Ok(None)
            );
            assert_eq!(current.state.ab_loop, before);
            assert!(!r.ready());
            assert_eq!(
                r.observe_loop(&mut current, &reply(r.last, 0), |_, _| panic!()),
                Ok(None)
            );
            assert!(r.ready());
        }
        assert_eq!(
            current.state.ab_loop,
            AbLoop::Range {
                start: t(3),
                end: t(8)
            }
        );
    }

    #[test]
    fn a_missing_write_receipt_cannot_release_a_session_with_unknown_loop_state() {
        let mut current = timed();
        current.state.ab_loop = AbLoop::Start(Duration::from_secs(1));
        let mut r = Receipts::default();
        assert_eq!(
            r.start_loop(Action::ClearAbLoop, &current, |_, op| op == A(None)),
            None
        );
        assert_eq!(
            r.poll_loop(Instant::now() + Duration::from_secs(4)),
            Err(Error::Decoder)
        );
    }

    #[test]
    fn late_or_invalid_clocks_cannot_mark_a_previous_frame() {
        let mut current = timed();
        let mut r = Receipts::default();
        let mark = Action::CycleAbLoop;
        current.seeking = true;
        assert_eq!(r.start_loop(mark, &current, |_, _| panic!()), Some(mark));
        current.seeking = false;
        let read = |_, op| op == ReadClock;
        assert_eq!(r.start_loop(mark, &current, read), None);
        let stale = r.last;
        assert_eq!(
            r.poll_loop(Instant::now() + Duration::from_secs(4)),
            Ok(Some(mark))
        );
        for seconds in [f64::NAN, f64::INFINITY, -1., 13.] {
            assert_eq!(r.start_loop(mark, &current, read), None);
            assert_eq!(
                r.observe_loop(&mut current, &clock(stale, 3.), |_, _| panic!()),
                Ok(None)
            );
            assert!(!r.ready());
            assert_eq!(
                r.observe_loop(&mut current, &clock(r.last, seconds), |_, _| panic!()),
                Ok(Some(mark))
            );
            assert!(r.ready());
        }
        assert_eq!(r.start_loop(mark, &current, read), None);
        assert_eq!(
            r.observe_loop(&mut current, &Event::Seek, |_, _| panic!()),
            Ok(Some(mark))
        );
        assert_eq!(current.state.ab_loop, AbLoop::Off);
    }

    #[test]
    fn a_failed_second_write_restores_the_previous_pair_before_accepting_more_input() {
        let t = Duration::from_secs;
        let mut current = timed();
        let original = AbLoop::Range {
            start: t(2),
            end: t(9),
        };
        current.state.ab_loop = original;
        let clear = Action::ClearAbLoop;
        for restored in [true, false] {
            let mut r = Receipts::default();
            assert_eq!(r.start_loop(clear, &current, |_, op| op == B(None)), None);
            let first = r.last;
            assert_eq!(
                r.observe_loop(&mut current, &reply(first, 0), |_, op| op == A(None)),
                Ok(None)
            );
            assert_eq!(
                r.observe_loop(&mut current, &reply(first, -1), |_, _| panic!()),
                Ok(None)
            );
            assert_eq!(current.state.ab_loop, original);
            assert_eq!(
                r.observe_loop(&mut current, &reply(r.last, -1), |_, op| op
                    == B(Some(t(9)))),
                Ok(None)
            );
            assert!(!r.ready());
            let result = r.observe_loop(
                &mut current,
                &reply(r.last, if restored { 0 } else { -1 }),
                |_, _| panic!(),
            );
            assert_eq!(
                result,
                if restored {
                    Ok(Some(clear))
                } else {
                    Err(Error::Decoder)
                }
            );
            assert_eq!(current.state.ab_loop, original);
        }
    }

    #[test]
    fn reverse_mark_waits_for_both_writes_and_failed_enqueue_undoes_the_first() {
        let t = Duration::from_secs;
        let original = AbLoop::Start(t(9));
        let pair = AbLoop::Range {
            start: t(2),
            end: t(9),
        };
        let mark = Action::CycleAbLoop;
        for enqueue in [true, false] {
            let mut r = Receipts::default();
            let mut current = timed();
            current.state.ab_loop = original;
            assert_eq!(r.start_loop(mark, &current, |_, op| op == ReadClock), None);
            assert_eq!(
                r.observe_loop(&mut current, &clock(r.last, 2.), |_, op| op
                    == A(Some(t(2)))),
                Ok(None)
            );
            let mut writes = vec![];
            assert_eq!(
                r.observe_loop(&mut current, &reply(r.last, 0), |_, op| {
                    writes.push(op);
                    enqueue || op == A(Some(t(9)))
                }),
                Ok(None)
            );
            assert_eq!(current.state.ab_loop, original);
            assert_eq!(writes[0], B(Some(t(9))));
            if !enqueue {
                assert_eq!(writes[1], A(Some(t(9))));
            }
            let result = r.observe_loop(&mut current, &reply(r.last, 0), |_, _| panic!());
            assert_eq!(result, Ok((!enqueue).then_some(mark)));
            assert_eq!(current.state.ab_loop, if enqueue { pair } else { original });
            assert!(r.ready());
        }
    }
}
