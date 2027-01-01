//! Real libmpv transport. The known marker schedule is independent of the
//! decoder. See tests/probes/media for the reversible synthetic input.
mod chapters;

use super::{Playback, Update};
use iris_core::{Action, Session, State};
use std::{
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

pub(super) const CLIP: &[u8] = include_bytes!("../../../tests/probes/media/timeline.mkv");

pub(crate) fn ebml_element(id: &[u8], bytes: &[u8]) -> Vec<u8> {
    let length = (0x1000_0000 | u32::try_from(bytes.len()).unwrap()).to_be_bytes();
    [id, &length, bytes].concat()
}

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
            assert!(
                update
                    .receipts
                    .iter()
                    .all(|r| matches!(r, iris_core::Receipt::Applied(_))),
                "unexpected rejection {:?}",
                update.receipts
            );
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
    frame_luma(u, luma)
}

fn frame_during(u: &Update, start: u64, end: u64, luma: u8) -> bool {
    position_during(u.state.position, start, end) && frame_luma(u, luma)
}

fn position_during(position: Duration, start: u64, end: u64) -> bool {
    (Duration::from_millis(start)..=Duration::from_millis(end)).contains(&position)
}

fn frame_luma(u: &Update, luma: u8) -> bool {
    // Sample away from the subtitle. Limited-range YUV is converted to BGRA.
    let Some(super::Frame::Bgra { bgra, .. }) = &u.frame else {
        return false;
    };
    bgra.get(..3)
        .is_some_and(|rgb| rgb.iter().all(|&v| v.abs_diff(luma) < 10))
}

#[test]
fn end_clock_window_covers_the_final_frame_duration() {
    for position in [5950, 5951, 5976, 6000] {
        assert!(position_during(Duration::from_millis(position), 5950, 6000));
    }
    assert!(!position_during(Duration::from_millis(5949), 5950, 6000));
    assert!(!position_during(Duration::from_millis(6001), 5950, 6000));
}

#[test]
fn explicit_track_mute_gain_and_sync_roundtrip_on_the_null_sink() {
    use iris_core::{AudioLevels, AudioTrack};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("audio-controls.mkv");
    std::fs::write(&file, CLIP).unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let levels = AudioLevels {
        volume: 72,
        muted: true,
        volume_boost: false,
    };
    let player = Playback::start_with_output(
        id,
        file,
        levels,
        crate::PlaybackOptions::new(super::VideoOutput::Software),
        move || {
            let _ = tx.try_send(());
        },
    )
    .unwrap();
    let loaded = wait(&player, &rx, |u| {
        u.state.audio.is_some_and(|t| t.count == 2)
    });
    assert_eq!(loaded.volume, 72);
    assert!(loaded.muted && !loaded.volume_boost);
    assert!(session.observe(id, loaded));
    let mut apply = |action, check: &dyn Fn(State) -> bool| {
        player.send(session.command(action).unwrap()).unwrap();
        let state = wait(&player, &rx, |u| check(u.state));
        assert!(session.observe(id, state));
        state
    };
    let paused = apply(Action::Toggle, &|s| s.paused);
    let target = 3 - paused.audio.unwrap().ordinal;
    let selected = apply(
        Action::SelectAudio(AudioTrack {
            ordinal: target,
            ..paused.audio.unwrap()
        }),
        &|s| s.audio.is_some_and(|t| t.ordinal == target),
    );
    assert!(selected.paused && selected.muted);
    apply(Action::AudioDelayMs(-50), &|s| s.audio_delay_ms == -50);
    apply(Action::Volume(37), &|s| s.volume == 37 && !s.muted);
    apply(Action::VolumeBoost(true), &|s| s.volume_boost);
    apply(Action::Volume(255), &|s| s.volume == 200);
    apply(Action::Mute(true), &|s| s.muted);
    apply(Action::VolumeBoost(false), &|s| {
        s.volume == 100 && !s.volume_boost && s.muted
    });
    apply(Action::AudioDelayMs(15), &|s| s.audio_delay_ms == 15);
    let end = apply(Action::AudioDelayMs(0), &|s| s.audio_delay_ms == 0);
    assert!(end.paused && end.muted && end.audio.unwrap().ordinal == target);
    player.shutdown().unwrap();
    dir.close().unwrap();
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

#[test]
fn consecutive_relative_seeks_and_steps_use_real_frame_times() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("frames.mkv");
    std::fs::write(&file, CLIP).unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let player = Playback::start(id, file, 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    let loaded = wait(&player, &rx, |u| u.state.duration.is_some());
    assert!(session.observe(id, loaded));
    assert!(loaded.can_step_frames);
    let send = |action| player.send(session.command(action).unwrap()).unwrap();
    let at = |action, millis, luma| {
        send(action);
        wait(&player, &rx, |u| {
            u.state.paused && frame_at(u, millis, luma)
        });
    };
    let at_last_frame = |action| {
        send(action);
        wait(&player, &rx, |u| {
            !u.state.ended && u.state.paused && frame_during(u, 5950, 6000, 232)
        });
    };
    let settle_last_frame = |action| {
        send(action);
        wait(&player, &rx, |u| {
            !u.state.ended && u.state.paused && position_during(u.state.position, 5950, 6000)
        });
    };
    let seek = |ms| Action::Seek(Duration::from_millis(ms));
    send(Action::Toggle);
    wait(&player, &rx, |u| u.state.paused);
    at(seek(3100), 3100, 133);

    // Two key presses before a new observation must advance twice.
    send(Action::SeekBy(1));
    at(Action::SeekBy(1), 5100, 232);

    // 50 ms becomes 100 ms, then a missing interval between 1.9 and 3 s.
    at(seek(950), 950, 30);
    at(Action::FrameForward, 1000, 75);
    at(Action::FrameForward, 1100, 75);
    at(Action::FrameBack, 1000, 75);
    at(Action::FrameBack, 950, 30);
    at(seek(1900), 1900, 75);
    assert!(loaded.pitch_correction);
    send(Action::PitchCorrection(false));
    wait(&player, &rx, |u| {
        !u.state.pitch_correction && u.state.paused
    });
    send(Action::SpeedPercent(0));
    wait(&player, &rx, |u| {
        u.state.speed_percent == 25 && !u.state.pitch_correction
    });
    send(Action::PitchCorrection(true));
    wait(&player, &rx, |u| {
        u.state.pitch_correction && u.state.speed_percent == 25
    });
    at(Action::FrameForward, 3000, 133);
    send(Action::SpeedPercent(u16::MAX));
    wait(&player, &rx, |u| {
        u.state.speed_percent == 400 && u.state.pitch_correction
    });
    at(Action::FrameBack, 1900, 75);
    send(Action::SpeedPercent(100));
    wait(&player, &rx, |u| u.state.speed_percent == 100);

    // The last transition changes from 100 ms back to 50 ms.
    at(seek(4900), 4900, 185);
    at(Action::FrameForward, 5000, 232);
    at(Action::FrameForward, 5050, 232);
    at(seek(3000), 3000, 133);
    at(Action::FrameBack, 1900, 75);

    // Backsteps must not merge. A seek must not cancel the automatic
    // pause of an immediately preceding forward step.
    send(Action::FrameBack);
    at(Action::FrameBack, 1700, 75);
    send(Action::FrameForward);
    at(Action::FrameForward, 1900, 75);
    send(seek(3050));
    at(Action::FrameBack, 3000, 133);
    send(Action::FrameForward);
    at(seek(1250), 1300, 75);

    at(Action::SeekBy(-30), 0, 30);
    send(Action::FrameBack);
    at(Action::FrameForward, 50, 30);
    // Clamping to the end and leaving EOF may expose the audio clock anywhere
    // inside the final 50 ms video frame. The following exact step proves the
    // player is not stuck on that frame.
    at_last_frame(Action::SeekBy(30));
    at(seek(5400), 5400, 232);
    send(Action::Toggle);
    wait(&player, &rx, |u| u.state.ended);

    // The last picture is already displayed at natural EOF, so mpv need not
    // publish another copy while leaving EOF. The following step must render
    // the previous frame.
    settle_last_frame(Action::FrameBack);
    at(Action::FrameBack, 5900, 232);
    at(seek(3200), 3200, 133);
    send(Action::Toggle);
    wait(&player, &rx, |u| {
        !u.state.paused && u.state.position >= Duration::from_millis(3300)
    });
    send(Action::FrameForward);
    wait(&player, &rx, |u| u.state.paused && u.frame.is_some());
    player.shutdown().unwrap();
    dir.close().unwrap();
}
