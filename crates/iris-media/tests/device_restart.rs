//! Opt-in local hardware check. Pure silence, zero player volume. Never
//! change system settings or print a device identifier.
use iris_core::{Action, Receipt, Session, audio_output::*};
use iris_media::{AudioRoute, Playback, PlaybackOptions, Update, VideoOutput};
use std::{
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

fn play(
    file: &Path,
    route: AudioRoute,
    mut step: impl FnMut(&Playback, &Session, &Update) -> bool,
) {
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let mut options = PlaybackOptions::new(VideoOutput::Software);
    options.audio = route;
    let media = Playback::start_with_output(id, file.into(), 0.into(), options, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut last = None;
    loop {
        if rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_err()
            || Instant::now() > deadline
        {
            panic!("no verified output transition, last status {last:?}");
        }
        if let Some(result) = media.take() {
            let update = result.expect("real playback");
            assert!(session.observe(id, update.state));
            last = Some(update.output.status);
            if step(&media, &session, &update) {
                break;
            }
        }
    }
    media.shutdown().unwrap();
}

#[test]
#[ignore = "requires a real audio system with a selectable non-default device entry"]
fn manual_route_survives_independent_players_and_a_missing_device_starts_muted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("silence.wav");
    let samples = 48000u32 * 12 * 2;
    let mut data = b"RIFF".to_vec();
    data.extend((36 + samples).to_le_bytes());
    data.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    data.extend(48000u32.to_le_bytes());
    data.extend(96000u32.to_le_bytes());
    data.extend(b"\x02\0\x10\0data");
    data.extend(samples.to_le_bytes());
    data.resize(data.len() + samples as usize, 0);
    std::fs::write(&path, data).unwrap();
    let policy = OutputPolicy {
        channels: Channels::Stereo,
        passthrough: Passthrough::Ac3Dts,
        ..Default::default()
    };
    let mut saved = AudioRoute::default();
    let mut submitted = None;
    play(&path, saved, |media, session, u| {
        if let Some(command) = submitted {
            if let Some(receipt) = u.receipts.iter().find(|r| r.command() == command) {
                assert!(
                    matches!(receipt, Receipt::Applied(_)),
                    "route edit rejected at {:?}, status {:?}, index {:?}",
                    u.state.position,
                    u.output.status,
                    u.output.selected.map(|x| x.index)
                );
                let choice = u.output.selected.unwrap();
                assert_eq!(u.output.status, OutputStatus::PcmFallback);
                assert!(u.stats.audio_active && u.output.actual.is_some());
                saved = AudioRoute {
                    device: u.output.devices[usize::from(choice.index)].fingerprint,
                    policy: u.output.policy,
                };
                assert!(saved.device.is_some() && saved.policy == policy);
                println!("Verified manual device and PCM fallback on the actual output.");
                return true;
            }
        } else if u.output.status == OutputStatus::Ready
            && let Some(row) = u.output.devices.get(1)
        {
            let command = session
                .command(Action::AudioOutput(OutputRequest {
                    device: row.choice,
                    policy,
                }))
                .unwrap();
            media.send(command).unwrap();
            submitted = Some(command);
        }
        false
    });
    for _ in 0..2 {
        play(&path, saved, |_, _, u| {
            if u.state.position < Duration::from_millis(300) || !u.stats.audio_active {
                return false;
            }
            let choice = u
                .output
                .selected
                .expect("missing selected device after reload");
            assert_eq!(u.output.status, OutputStatus::PcmFallback);
            assert_eq!(u.output.policy, policy);
            assert!(u.output.devices[usize::from(choice.index)].fingerprint == saved.device);
            println!("Verified output clock, same device, policy and PCM on a fresh player.");
            true
        });
    }
    play(
        &path,
        AudioRoute {
            device: Some([0xff; 32]),
            policy,
        },
        |_, _, u| {
            if !u.stats.audio_active {
                return false;
            }
            assert!(u.state.muted);
            if u.output.status == OutputStatus::Waiting {
                assert!(u.state.output_menu.is_none());
                return false;
            }
            assert_eq!(u.output.status, OutputStatus::Reselect);
            assert!(u.output.selected.is_none() && u.output.menu().is_some());
            assert_eq!(u.output.policy.passthrough, Passthrough::Off);
            println!("Missing device: muted, passthrough off, device menu selectable.");
            true
        },
    );
}

#[test]
fn bitstream_requires_the_same_named_receiver_on_the_next_load() {
    let mut route = AudioRoute::default();
    route.policy.passthrough = Passthrough::All;
    assert_eq!(route.for_next_load().policy.passthrough, Passthrough::Off);
    route.device = Some([2; 32]);
    assert_eq!(route.for_next_load().policy.passthrough, Passthrough::All);
}
