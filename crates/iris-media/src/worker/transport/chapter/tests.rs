use super::super::{Motion, ab_loop::Request};
use super::*;
use iris_core::AbLoop;

fn audio() -> Observed {
    let mut current = Observed {
        loaded: true,
        no_video: true,
        audio_samples: true,
        audio_output: true,
        ..Observed::default()
    };
    current.property("track-list", crate::worker::tests::audio_tracks(&[3, 17]));
    current.property("aid", Value::Str("3".into()));
    current.state.chapter = Some(Chapter {
        ordinal: 1,
        count: 3,
    });
    current.state.paused = true;
    current.state.duration = Some(Duration::from_secs(4));
    current
}

fn value(id: u64, name: &str, value: Value) -> Event {
    Event::GetPropertyReply {
        id,
        name: name.into(),
        value,
        error: 0,
    }
}

fn request_clock(
    r: &mut Receipts,
    c: &mut Observed,
    action: Action,
    index: usize,
    raw: f64,
    now: Instant,
) {
    assert!(r.ready());
    r.chapter_command(action, c);
    r.pending = Some(action);
    r.motion = Motion::begin(action, c.state.position, now);
    r.chapter_event(&Event::Seek);
    r.motion.as_mut().unwrap().observe(&Event::Seek);
    assert!(!r.poll_chapter(c, now, |_, _, _| panic!("missing restart")));
    r.motion.as_mut().unwrap().observe(&Event::PlaybackRestart);
    assert!(!r.poll_chapter(c, now, |_, _, _| panic!("missing receipt")));
    r.pending = None;
    c.state.position = Duration::try_from_secs_f64(raw).unwrap();
    let observed = c.state.position;
    let start = format!("chapter-list/{index}/time");
    for (name, format, answer) in [
        ("chapter", Format::Int, Some(Value::Int(index as i64))),
        (&start, Format::Double, Some(Value::Double(index as f64))),
        ("time-pos", Format::Double, None),
    ] {
        let stale = r.last;
        assert!(r.poll_chapter(c, now, |id, key, fmt| {
            assert_ne!(stale, id);
            assert_eq!((key, fmt), (name, format));
            true
        }));
        r.chapter_event(&value(stale, name, Value::None));
        assert!(r.poll_chapter(c, now, |_, _, _| panic!("duplicate query")));
        assert!(!r.ready());
        assert_eq!(c.state.position, observed, "still waiting for the clock");
        if let Some(answer) = answer {
            r.chapter_event(&value(r.last, name, answer));
        }
    }
}

fn land(r: &mut Receipts, c: &mut Observed, action: Action, index: usize, raw: f64) {
    let now = Instant::now();
    let from = c.state.chapter.unwrap().ordinal;
    request_clock(r, c, action, index, raw, now);
    r.chapter_event(&value(r.last, "time-pos", Value::Double(raw)));
    if from != index + 1 && r.paused_chapter.is_some() {
        assert!(r.poll_chapter(c, now, |_, _, _| panic!()));
        assert!(!r.ready(), "the observed chapter is still the previous one");
        assert_eq!(c.state.position, Duration::try_from_secs_f64(raw).unwrap());
    }
    c.state.chapter.as_mut().unwrap().ordinal = index + 1;
    assert!(!r.poll_chapter(c, now, |_, _, _| panic!()));
    assert_eq!(r.poll_motion(c, now), None);
    assert!(r.ready());
}

#[test]
fn clock_read_cannot_overwrite_a_conflicting_observation_or_outlive_its_motion() {
    for expired in [false, true] {
        let mut c = audio();
        let mut r = Receipts::default();
        let mut now = Instant::now();
        request_clock(&mut r, &mut c, Action::NextChapter, 1, 0.94, now);
        c.state.chapter.as_mut().unwrap().ordinal = 2;
        if expired {
            now += Duration::from_secs(3);
        } else {
            r.chapter_event(&Event::PropertyChange {
                id: 2,
                name: "time-pos".into(),
                value: Value::Double(1.375),
            });
            c.property("time-pos", Value::Double(1.375));
        }
        let observed = c.state.position;
        r.chapter_event(&value(r.last, "time-pos", Value::Double(0.94)));
        assert!(!r.poll_chapter(&mut c, now, |_, _, _| panic!()));
        assert_eq!(
            r.poll_motion(&c, now),
            expired.then_some(Action::NextChapter)
        );
        assert!(r.ready());
        assert_eq!(c.state.position, observed);
        assert!(r.paused_chapter.is_none());
    }
}

#[test]
fn an_unfinished_chapter_motion_times_out_without_publishing_the_next_start() {
    let mut c = audio();
    let mut r = Receipts::default();
    let now = Instant::now();
    let next = Action::NextChapter;
    r.chapter_command(next, &c);
    r.motion = Motion::begin(next, c.state.position, now);
    r.motion.as_mut().unwrap().observe(&Event::Seek);
    r.chapter_event(&Event::Seek);
    let deadline = now + Duration::from_secs(3);
    assert!(!r.poll_chapter(&mut c, deadline, |_, _, _| panic!()));
    assert_eq!(r.poll_motion(&c, deadline), Some(next));
    r.settle(Some(next));
    r.chapter_event(&Event::PlaybackRestart);
    assert!(r.ready());
    assert!(r.paused_chapter.is_none());
    assert_eq!(c.state.position, Duration::ZERO);
}

#[test]
fn first_chapter_cannot_turn_a_negative_clock_into_a_valid_mark() {
    let mut c = audio();
    let mut r = Receipts::default();
    land(&mut r, &mut c, Action::PrevChapter, 0, 0.);
    let mark = Action::CycleAbLoop;
    assert_eq!(
        r.start_loop(mark, &c, |_, op| op == Request::ReadClock),
        None
    );
    let bad = value(r.last, "time-pos", Value::Double(-0.064));
    assert_eq!(
        r.observe_loop(&mut c, &bad, |_, _| panic!("invalid mark")),
        Ok(Some(mark))
    );
    assert_eq!(c.state.ab_loop, AbLoop::Off);
}

#[test]
fn an_unchanged_track_preserves_the_landing_but_a_new_seek_revokes_it() {
    let mut c = audio();
    let mut r = Receipts::default();
    land(&mut r, &mut c, Action::NextChapter, 1, 0.94);
    r.chapter_event(&Event::PropertyChange {
        id: 15,
        name: "aid".into(),
        value: Value::Str("3".into()),
    });
    assert_eq!(r.mark_position(&mut c, 0.94), Some(Duration::from_secs(1)));
    for seeking in [true, false] {
        r.chapter_event(&Event::PropertyChange {
            id: 19,
            name: "seeking".into(),
            value: Value::Flag(seeking),
        });
        c.property("seeking", Value::Flag(seeking));
    }
    assert_eq!(
        r.mark_position(&mut c, 0.94),
        Some(Duration::from_millis(940))
    );
}

#[test]
fn a_newer_direct_clock_can_disprove_a_paused_landing() {
    let mut c = audio();
    let mut r = Receipts::default();
    land(&mut r, &mut c, Action::NextChapter, 1, 0.94);
    let mark = Action::CycleAbLoop;
    assert_eq!(
        r.start_loop(mark, &c, |_, op| op == Request::ReadClock),
        None
    );
    let fresh = value(r.last, "time-pos", Value::Double(1.125));
    let at = Duration::from_millis(1125);
    assert_eq!(
        r.observe_loop(&mut c, &fresh, |_, op| op == Request::A(Some(at))),
        Ok(None)
    );
    assert!(!r.poll_chapter(&mut c, Instant::now(), |_, _, _| panic!()));
    assert_eq!(c.state.position, at);
    assert!(r.paused_chapter.is_none());
    assert_eq!(c.state.ab_loop, AbLoop::Off);
    let written = Event::CommandReply {
        id: r.last,
        error: 0,
    };
    assert_eq!(r.observe_loop(&mut c, &written, |_, _| panic!()), Ok(None));
    assert_eq!(c.state.ab_loop, AbLoop::Start(at));
}

#[test]
fn ordinary_paused_seek_near_a_chapter_marks_only_the_fresh_clock() {
    let mut c = audio();
    let mut r = Receipts::default();
    land(&mut r, &mut c, Action::NextChapter, 1, 0.94);
    let stale = value(r.last, "time-pos", Value::Double(0.94));
    let seek = Action::Seek(Duration::from_millis(975));
    let now = Instant::now();
    r.chapter_command(seek, &c);
    r.motion = Motion::begin(seek, c.state.position, now);
    assert_eq!(c.state.position, Duration::from_secs(1));
    for event in [Event::Seek, Event::PlaybackRestart] {
        r.motion.as_mut().unwrap().observe(&event);
        r.chapter_event(&event);
    }
    c.property("time-pos", Value::Double(0.96));
    assert!(!r.poll_chapter(&mut c, now, |_, _, _| panic!()));
    assert_eq!(r.poll_motion(&c, now), None);
    assert!(r.ready());
    let at = Duration::from_millis(960);
    assert_eq!(c.state.position, at);
    assert_eq!(
        r.start_loop(Action::CycleAbLoop, &c, |_, op| op == Request::ReadClock),
        None
    );
    assert_eq!(r.observe_loop(&mut c, &stale, |_, _| panic!()), Ok(None));
    let fresh = value(r.last, "time-pos", Value::Double(0.96));
    assert_eq!(
        r.observe_loop(&mut c, &fresh, |_, op| op == Request::A(Some(at))),
        Ok(None)
    );
    let written = Event::CommandReply {
        id: r.last,
        error: 0,
    };
    assert_eq!(r.observe_loop(&mut c, &written, |_, _| panic!()), Ok(None));
    assert_eq!(c.state.ab_loop, AbLoop::Start(at));
}

#[test]
fn paused_audio_chapters_use_confirmed_starts_for_late_clock_and_reverse_marks() {
    let mut c = audio();
    let mut r = Receipts::default();
    let one = Duration::from_secs(1);
    let two = Duration::from_secs(2);
    land(&mut r, &mut c, Action::NextChapter, 1, 1.);
    land(&mut r, &mut c, Action::NextChapter, 2, 1.93664426);
    assert_eq!(c.state.position, two);
    for (raw, expected) in [
        (1.93664426, vec![Request::A(Some(two))]),
        (
            0.93664426,
            vec![Request::A(Some(one)), Request::B(Some(two))],
        ),
    ] {
        if raw < 1. {
            land(&mut r, &mut c, Action::PrevChapter, 1, 1.);
        }
        // A coalesced time-pos can regress even after the restart and
        // the chapter's own confirmed clock read.
        r.chapter_event(&Event::PropertyChange {
            id: 2,
            name: "time-pos".into(),
            value: Value::Double(raw),
        });
        c.state.position = Duration::try_from_secs_f64(raw).unwrap();
        assert!(!r.poll_chapter(&mut c, Instant::now(), |_, _, _| panic!()));
        assert_eq!(c.state.position, if raw < 1. { one } else { two });
        r.chapter_command(Action::CycleAbLoop, &c);
        assert_eq!(
            r.start_loop(Action::CycleAbLoop, &c, |_, op| op == Request::ReadClock),
            None
        );
        let mut event = value(r.last, "time-pos", Value::Double(raw));
        for op in expected {
            assert_eq!(
                r.observe_loop(&mut c, &event, |_, request| request == op),
                Ok(None)
            );
            event = Event::CommandReply {
                id: r.last,
                error: 0,
            };
        }
        assert_eq!(r.observe_loop(&mut c, &event, |_, _| panic!()), Ok(None));
    }
    assert_eq!(
        c.state.ab_loop,
        AbLoop::Range {
            start: one,
            end: two
        }
    );
}

#[test]
fn playback_other_motions_or_invalidated_routes_cannot_reuse_a_landing() {
    for action in [
        Action::Toggle,
        Action::Replay,
        Action::Seek(Duration::ZERO),
        Action::SeekBy(-5),
        Action::CycleAudio,
        Action::SelectAudio(AudioTrack {
            ordinal: 2,
            count: 2,
            revision: 1,
        }),
        Action::NextChapter,
        Action::PrevChapter,
    ] {
        let mut c = audio();
        let mut r = Receipts::default();
        land(&mut r, &mut c, Action::NextChapter, 1, 0.94);
        r.chapter_command(action, &c);
        assert_eq!(
            r.mark_position(&mut c, 0.94),
            Some(Duration::from_millis(940))
        );
    }
    for event in [
        Event::Seek,
        Event::AudioReconfig,
        Event::StartFile(2),
        Event::FileLoaded,
        Event::PropertyChange {
            id: 11,
            name: "eof-reached".into(),
            value: Value::Flag(true),
        },
        Event::PropertyChange {
            id: 15,
            name: "aid".into(),
            value: Value::Str("17".into()),
        },
        Event::PropertyChange {
            id: 1,
            name: "pause".into(),
            value: Value::Flag(false),
        },
        Event::PropertyChange {
            id: 2,
            name: "time-pos".into(),
            value: Value::Double(1.5),
        },
    ] {
        let mut c = audio();
        let mut r = Receipts::default();
        land(&mut r, &mut c, Action::NextChapter, 1, 0.94);
        r.chapter_event(&event);
        assert_eq!(
            r.mark_position(&mut c, 0.94),
            Some(Duration::from_millis(940))
        );
    }
}

#[test]
fn never_align_video_unpaused_or_disagreeing_clocks() {
    let mut c = audio();
    let mut r = Receipts::default();
    c.no_video = false;
    r.chapter_command(Action::NextChapter, &c);
    assert!(r.paused_chapter.is_none());
    c.no_video = true;
    c.state.paused = false;
    r.chapter_command(Action::NextChapter, &c);
    assert!(r.paused_chapter.is_none());
    c.state.paused = true;
    land(&mut r, &mut c, Action::NextChapter, 1, 1.5);
    assert_eq!(c.state.position, Duration::from_millis(1500));
    assert!(r.paused_chapter.is_none());
    land(&mut r, &mut c, Action::NextChapter, 2, 1.1);
    assert_eq!(c.state.position, Duration::from_millis(1100));
    assert!(r.paused_chapter.is_none());
    land(&mut r, &mut c, Action::PrevChapter, 2, 1.94);
    assert_eq!(c.state.position, Duration::from_secs(2));
    c.state.audio.as_mut().unwrap().revision += 1;
    assert_eq!(
        r.mark_position(&mut c, 1.94),
        Some(Duration::from_millis(1940))
    );
}

#[test]
fn failed_timed_out_or_malformed_reads_cannot_reactivate_the_chapter() {
    let mut c = audio();
    let mut r = Receipts::default();
    land(&mut r, &mut c, Action::NextChapter, 1, 0.94);
    r.settle(Some(Action::CycleAbLoop));
    assert!(r.paused_chapter.is_none());
    let now = Instant::now();
    let next = Action::NextChapter;
    for outcome in 0..5 {
        r.chapter_command(next, &c);
        r.motion = Motion::begin(next, c.state.position, now);
        let motion = r.motion.as_mut().unwrap();
        motion.observe(&Event::Seek);
        motion.observe(&Event::PlaybackRestart);
        assert!(r.poll_chapter(&mut c, now, |_, _, _| true));
        let id = r.last;
        let index = value(id, "chapter", Value::Int(2));
        match outcome {
            0 => r.chapter_event(&value(id, "chapter", Value::Int(1))),
            1 => r.chapter_event(&value(id, "wrong-key", Value::Int(2))),
            2 => r.chapter_event(&Event::GetPropertyReply {
                id,
                name: "chapter".into(),
                value: Value::Int(2),
                error: -1,
            }),
            3 => {
                r.chapter_event(&index);
                assert!(r.poll_chapter(&mut c, now, |_, _, _| true));
                r.chapter_event(&value(
                    r.last,
                    "chapter-list/2/time",
                    Value::Double(f64::NAN),
                ));
            }
            _ => assert!(!r.poll_chapter(&mut c, now + Duration::from_secs(3), |_, _, _| panic!())),
        }
        r.chapter_event(&index);
        assert!(r.paused_chapter.is_none());
        assert_eq!(
            r.mark_position(&mut c, 0.94),
            Some(Duration::from_millis(940))
        );
        assert_eq!(r.poll_motion(&c, now), None);
    }
}
