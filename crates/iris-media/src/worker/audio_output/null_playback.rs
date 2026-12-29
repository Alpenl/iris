//! Real event pump, isolated timed null sink. A visible video frame or a
//! moving clock does not confirm a sound device.
use super::*;
use crate::{Playback, timeline::CLIP};
use iris_core::{Action, AudioTrack, Receipt, Session, State};
use std::sync::mpsc::sync_channel;

#[test]
fn stale_settings_are_rejected_and_the_same_null_sink_playback_keeps_moving() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("output-interruption.mkv");
    std::fs::write(&path, CLIP).unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();

    // Model two queued clicks from a revoked device menu. This is not
    // proof of any route, so only the reselect menu has been exposed.
    let old = OutputSnapshot {
        status: OutputStatus::Reselect,
        devices: AudioOutput::default().snapshot().devices,
        ..Default::default()
    };
    assert!(session.observe(
        id,
        State {
            output_menu: old.menu(),
            ..State::default()
        }
    ));
    let device = old.devices[0].choice;
    let route = Action::AudioOutput(OutputRequest {
        device,
        policy: Default::default(),
    });
    let stale_route = session.command(route).unwrap();
    let effects = Action::AudioEffects {
        device,
        effects: AudioEffects {
            equalizer: Equalizer::Voice,
            ..Default::default()
        },
    };
    let stale_effect = session.command(effects).unwrap();

    let (wake, updates) = sync_channel(1);
    let player = Playback::start(id, path, 0, move || {
        let _ = wake.try_send(());
    })
    .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    let mut expected: Option<(usize, [Receipt; 4])> = None;
    let mut receipts = Vec::new();
    let mut resumed = None;
    loop {
        updates
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|error| {
                panic!("no update: {error}, receipts={receipts:?}, resumed={resumed:?}")
            });
        let Some(delivery) = player.take() else {
            continue;
        };
        let update = delivery.unwrap();
        assert_eq!(update.id, id);
        assert!(session.observe(id, update.state));
        assert_eq!(update.output.status, OutputStatus::Waiting);
        assert!(update.output.actual.is_none() && update.output.selected.is_none());
        assert!(update.output.menu().is_none() && update.state.output_menu.is_none());
        assert_eq!(update.output.effects, AudioEffects::default());
        assert!(session.command(route).is_none() && session.command(effects).is_none());
        assert!(!update.state.ended && Instant::now() < until);
        receipts.extend(update.receipts);
        if let Some((ordinal, order)) = &expected {
            assert!(
                order.starts_with(&receipts),
                "bad receipt order {receipts:?}"
            );
            if receipts.len() == order.len() {
                assert_eq!(update.state.audio.map(|t| t.ordinal), Some(*ordinal));
                let start = *resumed.get_or_insert(update.state.position);
                if update.state.position.saturating_sub(start) >= Duration::from_millis(250) {
                    assert!(!update.state.paused);
                    assert_eq!(update.state.audio_delay_ms, 50);
                    assert_eq!(update.state.volume, 0);
                    break;
                }
            }
        } else if let Some(track) = update.state.audio.filter(|track| track.count == 2)
            && update.state.position >= Duration::from_millis(50)
        {
            // A genuine track switch still has to read back the new sample
            // rate and audio PTS before the delay command can run.
            let ordinal = 3 - track.ordinal;
            let select = session
                .command(Action::SelectAudio(AudioTrack { ordinal, ..track }))
                .unwrap();
            let delay = session.command(Action::AudioDelayMs(50)).unwrap();
            for command in [stale_route, stale_effect, select, delay] {
                player.send(command).unwrap();
            }
            expected = Some((
                ordinal,
                [
                    Receipt::Rejected(stale_route),
                    Receipt::Rejected(stale_effect),
                    Receipt::Applied(select),
                    Receipt::Applied(delay),
                ],
            ));
        }
    }
    player.shutdown().unwrap();
    dir.close().unwrap();
}
