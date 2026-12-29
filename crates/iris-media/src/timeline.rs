//! Real libmpv transport. The known marker schedule is independent of the
//! decoder. See tests/probes/media for the reversible synthetic input.
use super::{Playback, Update};
use iris_core::{Action, Session, State};
use std::{
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

pub(super) const CLIP: &[u8] = include_bytes!("../../../tests/probes/media/timeline.mkv");

fn wait(player: &Playback, wake: &Receiver<()>, accept: impl Fn(&Update) -> bool) -> State {
    let until = Instant::now() + Duration::from_secs(5);
    let mut last = None;
    // A frame and its matching clock can arrive in separate updates. Retain
    // only the newest frame observed after this action, never across seeks.
    let mut latest_frame = None;
    loop {
        if wake
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .is_err()
        {
            panic!("did not reach the expected frame, last observation {last:?}");
        }
        if let Some(next) = player.take() {
            let mut update = next.expect("read local tracks");
            update.frame = update.frame.or(latest_frame.take());
            assert!(update.rejected.is_none(), "rejected {:?}", update.rejected);
            last = Some(update.state);
            if accept(&update) {
                return update.state;
            }
            latest_frame = update.frame;
        }
        assert!(Instant::now() < until, "frame deadline {last:?}");
    }
}

fn frame_at(u: &Update, millis: u64, luma: u8) -> bool {
    if u.state.position.abs_diff(Duration::from_millis(millis)) > Duration::from_millis(10) {
        return false;
    }
    // Sample away from the subtitle. Limited-range YUV is converted to BGRA.
    let Some(super::Frame::Bgra { bgra, .. }) = &u.frame else {
        return false;
    };
    bgra.get(..3)
        .is_some_and(|rgb| rgb.iter().all(|&v| v.abs_diff(luma) < 10))
}

#[test]
fn track_switch_fences_immediate_seeks_and_eof_keeps_the_clock() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("same-title.mkv");
    std::fs::write(&file, CLIP).unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let player = Playback::start(id, file, 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    let loaded = wait(&player, &rx, |u| {
        u.state.audio.is_some_and(|track| track.count == 2) && u.state.duration.is_some()
    });
    assert!(session.observe(id, loaded));
    let send = |action| player.send(session.command(action).unwrap()).unwrap();
    let seek = |ms| send(Action::Seek(Duration::from_millis(ms)));
    send(Action::Toggle);
    wait(&player, &rx, |u| u.state.paused);
    // [2s, 3s) has no samples. Never publish the requested time as an
    // observed position just because the command was accepted.
    seek(2350);
    wait(&player, &rx, |u| frame_at(u, 3000, 133));
    let mut expected = loaded.audio.unwrap().ordinal;
    // Keep the original 16 repeated switches, then include the last frame:
    // the demuxer can be out of packets even though playback is paused.
    let near_end = [5200, 5600, 5750, 5800, 5850, 5900, 5950, 5400];
    for (round, anchor) in std::iter::repeat_n(5400, 16).chain(near_end).enumerate() {
        seek(anchor);
        wait(&player, &rx, |u| frame_at(u, anchor, 232));
        expected = 3 - expected;
        send(Action::CycleAudio);
        let speed = if round >= 8 && round % 2 == 0 {
            150
        } else {
            100
        };
        if round >= 8 {
            send(Action::SpeedPercent(speed));
        }
        seek(1400);
        wait(&player, &rx, |u| {
            let position = u.state.position;
            assert!(
                !u.state.ended
                    && [anchor, 1400]
                        .iter()
                        .any(|&ms| position.abs_diff(Duration::from_millis(ms))
                            <= Duration::from_millis(10)),
                "round={round} unexpected clock after switching at {anchor}ms: {:?}",
                u.state
            );
            u.state.paused
                && u.state.audio.is_some_and(|a| a.ordinal == expected)
                && u.state.speed_percent == speed
                && frame_at(u, 1400, 75)
        });
    }
    // At non-unit speed mpv can withhold audio-pts until playback resumes.
    // Play through the gap beyond the clock deadline without a rejection.
    send(Action::SpeedPercent(125));
    wait(&player, &rx, |u| u.state.speed_percent == 125);
    expected = 3 - expected;
    send(Action::CycleAudio);
    seek(100);
    wait(&player, &rx, |u| {
        u.state.paused
            && u.state.audio.is_some_and(|a| a.ordinal == expected)
            && frame_at(u, 100, 30)
    });
    send(Action::Toggle);
    for millis in [1000, 3200, 5250] {
        wait(&player, &rx, |u| {
            !u.state.paused
                && !u.state.ended
                && u.state.speed_percent == 125
                && u.state.audio.is_some_and(|a| a.ordinal == expected)
                && u.state.position >= Duration::from_millis(millis)
        });
    }
    send(Action::Toggle);
    wait(&player, &rx, |u| u.state.paused);
    send(Action::SpeedPercent(100));
    wait(&player, &rx, |u| u.state.speed_percent == 100);
    seek(5400);
    wait(&player, &rx, |u| frame_at(u, 5400, 232));
    send(Action::Toggle);
    let end = wait(&player, &rx, |u| u.state.ended);
    assert!(
        end.position.abs_diff(Duration::from_millis(5950)) < Duration::from_millis(100),
        "{end:?}"
    );
    assert_eq!(end.timeline_position(), end.duration.unwrap());
    assert!(session.observe(id, end));
    player
        .send(session.command(Action::Toggle).unwrap())
        .unwrap();
    wait(&player, &rx, |u| {
        !u.state.ended
            && !u.state.paused
            && u.state.position < Duration::from_secs(1)
            && u.frame.is_some()
    });
    player
        .send(session.command(Action::CycleAudio).unwrap())
        .unwrap();
    let closing = Instant::now();
    player.shutdown().unwrap();
    assert!(
        closing.elapsed() < Duration::from_secs(3),
        "shutdown waited for an audio timeout"
    );
    dir.close().unwrap();
}
