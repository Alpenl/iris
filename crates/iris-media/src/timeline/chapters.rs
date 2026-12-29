use super::{CLIP, wait};
use crate::{Error, Playback, Update};
use iris_core::{AbLoop, Action, Chapter, Session, State};
use std::{
    cell::Cell,
    sync::mpsc,
    time::{Duration, Instant},
};

/// A four-second silent 8 kHz PCM Matroska with chapters at 0, 1 and 2 s.
/// Keep the reviewed sample intact. Only its EBML header is shared.
fn chapter_audio() -> Vec<u8> {
    fn element(id: &[u8], bytes: &[u8]) -> Vec<u8> {
        let length = (0x1000_0000 | u32::try_from(bytes.len()).unwrap()).to_be_bytes();
        [id, &length, bytes].concat()
    }
    let info = [
        element(&[0x2a, 0xd7, 0xb1], &1_000_000_u32.to_be_bytes()),
        element(&[0x44, 0x89], &4000_f64.to_be_bytes()),
    ]
    .concat();
    let audio = [
        element(&[0xb5], &8000_f64.to_be_bytes()),
        element(&[0x9f], &[1]),
        element(&[0x62, 0x64], &[16]),
    ]
    .concat();
    let track = [
        element(&[0xd7], &[1]),
        element(&[0x73, 0xc5], &[1]),
        element(&[0x83], &[2]),
        element(&[0x86], b"A_PCM/INT/LIT"),
        element(&[0xe1], &audio),
    ]
    .concat();
    let mut chapters = vec![];
    for n in 0..3_u8 {
        let mut chapter = element(&[0x73, 0xc4], &[n + 1]);
        chapter.extend(element(
            &[0x91],
            &(u64::from(n) * 1_000_000_000).to_be_bytes(),
        ));
        chapter.extend(element(&[0x80], &element(&[0x85], b"same; # stop")));
        chapters.extend(element(&[0xb6], &chapter));
    }
    let mut cluster = element(&[0xe7], &[0]);
    for n in 0..40_i16 {
        let mut packet = [0; 1604];
        packet[0] = 0x81;
        packet[1..3].copy_from_slice(&(100 * n).to_be_bytes());
        packet[3] = 0x80;
        cluster.extend(element(&[0xa3], &packet));
    }
    let segment = [
        element(&[0x15, 0x49, 0xa9, 0x66], &info),
        element(&[0x16, 0x54, 0xae, 0x6b], &element(&[0xae], &track)),
        element(
            &[0x10, 0x43, 0xa7, 0x70],
            &element(&[0x45, 0xb9], &chapters),
        ),
        element(&[0x1f, 0x43, 0xb6, 0x75], &cluster),
    ]
    .concat();
    let segment_id = [0x18, 0x53, 0x80, 0x67];
    assert_eq!(CLIP[40..44], segment_id);
    let mut file = CLIP[..40].to_vec();
    file.extend(element(&segment_id, &segment));
    file
}

// A lone time-pos near A cannot distinguish a stalled clock from one
// that keeps restarting before the expected high-water mark. Preserve
// wait's receipt checks and deadline, including while the sink is silent.
fn stage(
    player: &Playback,
    rx: &mpsc::Receiver<()>,
    label: &str,
    accept: impl Fn(&Update) -> bool,
) -> State {
    let began = Instant::now();
    let previous = Cell::new(None::<Duration>);
    let peak = Cell::new(Duration::ZERO);
    eprintln!("chapter probe: waiting for {label}");
    wait(player, rx, |update| {
        let position = update.state.position;
        let last = previous.replace(Some(position));
        peak.set(peak.get().max(position));
        let reached = accept(update);
        if reached
            || last.is_none_or(|old| position.saturating_add(Duration::from_millis(200)) < old)
        {
            eprintln!(
                "  {label} +{:?}: position={position:?} previous={last:?} peak={:?} reached={reached}",
                began.elapsed(),
                peak.get()
            );
        }
        reached
    })
}

#[test]
fn consecutive_chapters_reverse_marks_three_native_loops_then_normal_eof() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("same; # stop.mka");
    std::fs::write(&path, chapter_audio()).unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let open = |id| {
        let (tx, rx) = mpsc::sync_channel(1);
        let player = Playback::start(id, path.clone(), 0, move || {
            let _ = tx.try_send(());
        })
        .unwrap();
        (player, rx)
    };
    let (player, rx) = open(id);
    let ms = Duration::from_millis;
    let chapter = |ordinal| Some(Chapter { ordinal, count: 3 });
    let initial = stage(&player, &rx, "initial chapter and audio", |u| {
        let Some(info) = u.timeline.as_ref().filter(|m| !m.chapters.is_empty()) else {
            return false;
        };
        assert_eq!(info.chapters.as_ref(), &[ms(0), ms(1000), ms(2000)]);
        u.state.chapter == chapter(1) && u.state.duration.is_some() && u.state.audio.is_some()
    });
    assert!(session.observe(id, initial));
    let send = |action| player.send(session.command(action).unwrap()).unwrap();
    send(Action::Toggle);
    stage(&player, &rx, "pause", |u| u.state.paused);
    // Do not drain the first seek's notifications before pressing Next again.
    send(Action::NextChapter);
    send(Action::NextChapter);
    send(Action::CycleAbLoop);
    let marked = stage(
        &player,
        &rx,
        "two next chapters and first mark at 2s",
        |u| {
            u.state.paused
                && u.state.chapter == chapter(3)
                && matches!(u.state.ab_loop, AbLoop::Start(t) if t.abs_diff(ms(2000)) < ms(30))
        },
    );
    assert!(marked.position.abs_diff(ms(2000)) < ms(30));
    send(Action::PrevChapter);
    send(Action::CycleAbLoop);
    let range = stage(&player, &rx, "reverse mark at 1s", |u| {
        u.state.paused
            && u.state.chapter == chapter(2)
            && matches!(u.state.ab_loop, AbLoop::Range { start, end }
                if start.abs_diff(ms(1000)) < ms(30) && end.abs_diff(ms(2000)) < ms(30))
    });
    send(Action::Toggle);
    for lap in 1..=3 {
        stage(
            &player,
            &rx,
            &format!("lap {lap}/3: forward to 1.6s"),
            |u| {
                assert_eq!(u.state.ab_loop, range.ab_loop);
                assert!(!u.state.ended && u.state.position < ms(2200));
                !u.state.paused && u.state.position >= ms(1600)
            },
        );
        stage(&player, &rx, &format!("lap {lap}/3: return to A"), |u| {
            assert!(!u.state.ended && u.state.position < ms(2200));
            assert_eq!(u.state.ab_loop, range.ab_loop);
            !u.state.paused && (ms(950)..ms(1300)).contains(&u.state.position)
        });
    }
    send(Action::ClearAbLoop);
    stage(&player, &rx, "clear A–B", |u| {
        u.state.ab_loop == AbLoop::Off
    });
    // Cross B on the normal playback clock before waiting for the end.
    // This distinguishes a loop surviving clear from a stall on the last
    // stretch. Keep each transition under the same frame deadline as a lap.
    stage(&player, &rx, "past former B after clear", |u| {
        assert_eq!(u.state.ab_loop, AbLoop::Off);
        assert!(!u.state.ended && !u.state.paused);
        u.state.position >= ms(2200)
    });
    stage(&player, &rx, "normal EOF after clear", |u| {
        assert_eq!(u.state.ab_loop, AbLoop::Off);
        u.state.ended
    });
    // Leave this load with a new, active interval. Closing must not rely on
    // the earlier successful clear to isolate the next playback.
    send(Action::Seek(ms(1000)));
    send(Action::CycleAbLoop);
    send(Action::Seek(ms(2000)));
    send(Action::CycleAbLoop);
    let active = stage(&player, &rx, "new range before retiring load", |u| {
        matches!(u.state.ab_loop, AbLoop::Range { .. })
    });
    let old = session.command(Action::NextChapter).unwrap();
    let clear = session.command(Action::ClearAbLoop).unwrap();
    player.cancel();
    assert_eq!(player.send(old), Err(Error::Closed));
    player.shutdown().unwrap();

    let fresh = session.begin().unwrap();
    let (player, rx) = open(fresh);
    assert_eq!(player.send(old), Err(Error::Closed));
    assert_eq!(player.send(clear), Err(Error::Closed));
    let clean = stage(&player, &rx, "first chapter of replacement", |u| {
        u.state.chapter == chapter(1)
    });
    assert_eq!(clean.ab_loop, AbLoop::Off);
    assert!(!session.observe(id, marked));
    assert!(!session.observe(id, active));
    player.shutdown().unwrap();
    directory.close().unwrap();
}
