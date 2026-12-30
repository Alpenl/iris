use super::*;
use iris_app::{
    AudioTrack, Player,
    audio_output::{Channels, OutputDevice, OutputFormat, OutputRequest},
};

fn live(revision: u64, selected: u8, count: u8) -> OutputSnapshot {
    let devices = (0..count)
        .map(|index| OutputDevice {
            fingerprint: None,
            choice: DeviceChoice { revision, index },
            label: "private-device-name".to_owned(),
        })
        .collect::<Vec<_>>();
    OutputSnapshot {
        devices: devices.into(),
        status: OutputStatus::Ready,
        selected: Some(DeviceChoice {
            revision,
            index: selected,
        }),
        actual: Some(OutputFormat {
            channels: 2,
            layout: Some(Channels::Stereo),
            sample_rate: 48_000,
            encoding: Encoding::Pcm,
        }),
        ..Default::default()
    }
}

fn state(s: &OutputSnapshot, ms: u64) -> State {
    State {
        position: Duration::from_millis(ms),
        duration: Some(Duration::from_secs(90)),
        speed_percent: 100,
        audio: Some(AudioTrack {
            ordinal: 1,
            count: 1,
            revision: 3,
        }),
        output_menu: s.menu(),
        ..Default::default()
    }
}

fn choose(player: &mut Player, id: LoadId, s: &OutputSnapshot, index: usize) -> Command {
    assert!(player.observe(id, state(s, 0)));
    player
        .command(Action::AudioOutput(OutputRequest {
            device: s.devices[index].choice,
            policy: s.policy,
        }))
        .unwrap()
}

fn start(removal: bool) -> (Probe, Command, Player) {
    let s = live(1, 0, 3);
    let mut player = Player::default();
    let id = player.open("silence.wav".into()).unwrap().id();
    let command = choose(&mut player, id, &s, 1);
    let mut probe = Probe::new(id, state(&s, 0), removal);
    assert!(probe.track(command, &s, Duration::ZERO));
    (probe, command, player)
}

fn tick(
    p: &mut Probe,
    s: &OutputSnapshot,
    t: u64,
    position: u64,
    r: &[Receipt],
) -> Option<&'static str> {
    p.advance(Duration::from_millis(t), state(s, position), s, r)
}

#[test]
fn unplug_requires_a_smaller_revoked_menu_and_an_explicit_fresh_selection() {
    let (mut p, command, mut player) = start(true);
    let s = live(1, 1, 3);
    let stale = choose(&mut player, p.owner, &s, 1);
    assert_eq!(tick(&mut p, &s, 10, 10, &[Receipt::Applied(stale)]), None);
    assert_eq!(
        tick(&mut p, &s, 20, 20, &[Receipt::Applied(command)]),
        Some("switched")
    );
    assert_eq!(tick(&mut p, &s, 170, 170, &[]), None);
    assert_eq!(tick(&mut p, &s, 320, 320, &[]), Some("moving"));
    let mut lost = live(2, 2, 3);
    assert_eq!(tick(&mut p, &lost, 430, 430, &[]), None);
    lost.status = OutputStatus::Reselect;
    lost.selected = None;
    lost.actual = None;
    // A reordered menu or a temporary loss of the audio format is insufficient.
    assert_eq!(tick(&mut p, &lost, 540, 540, &[]), None);
    assert!(!p.track(command, &s, p.elapsed));
    lost.devices = live(3, 0, 2).devices;
    assert_eq!(tick(&mut p, &lost, 690, 690, &[]), Some("missing"));
    assert!(!p.track(command, &lost, p.elapsed));
    let selection = choose(&mut player, p.owner, &lost, 0);
    assert!(p.track(selection, &lost, p.elapsed));
    let fresh = live(3, 0, 2);
    assert_eq!(
        tick(&mut p, &fresh, 800, 800, &[Receipt::Applied(command)]),
        None
    );
    assert_eq!(
        tick(&mut p, &fresh, 900, 900, &[Receipt::Applied(selection)]),
        Some("recovered")
    );
    assert_eq!(tick(&mut p, &fresh, 1030, 1030, &[]), None);
    assert_eq!(tick(&mut p, &fresh, 1180, 1180, &[]), Some("continued"));
    assert!(matches!(p.stage, Stage::Done));
}

#[test]
fn only_an_exact_applied_command_and_a_verified_format_start_the_clock() {
    for case in 0..6 {
        let (mut p, cmd, mut player) = start(false);
        let mut s = live(1, 1, 3);
        let mut r = Receipt::Applied(cmd);
        match case {
            0 => r = Receipt::Rejected(cmd),
            1 => s.selected = Some(s.devices[0].choice),
            2 => s = live(2, 1, 3),
            3 => s.actual = None,
            4 => s.policy.channels = Channels::Mono,
            _ => s.actual.as_mut().unwrap().sample_rate = 0,
        }
        let other = player.open("other.wav".into()).unwrap().id();
        p.observe(other, state(&s, 0), &s, &[r]);
        assert!(matches!(p.stage, Stage::Awaiting { .. }));
        let expected = if case == 0 { "rejected" } else { "unverified" };
        assert_eq!(tick(&mut p, &s, 100, 100, &[r]), Some(expected));
        assert!(matches!(p.stage, Stage::Done));
    }
}

#[test]
fn seek_pause_stale_menu_and_a_single_late_tick_never_prove_continuity() {
    let s = live(1, 1, 3);
    for case in 0..7 {
        let (mut p, cmd, _) = start(false);
        assert_eq!(
            tick(&mut p, &s, 10, 10, &[Receipt::Applied(cmd)]),
            Some("switched")
        );
        assert_eq!(tick(&mut p, &s, 310, 310, &[]), None);
        let mut next = state(&s, 410);
        let mut time = 410;
        match case {
            0 => next.paused = true,
            1 => next.position = Duration::ZERO,
            2 => next.position = Duration::from_secs(20),
            3 => next.muted = !next.muted,
            4 => next.output_menu = None,
            5 => time = 6_000,
            _ => {}
        }
        let expected = match case {
            3 | 4 => "interference",
            6 => "moving",
            _ => "interrupted",
        };
        assert_eq!(
            p.advance(Duration::from_millis(time), next, &s, &[]),
            Some(expected)
        );
        assert!(matches!(p.stage, Stage::Done));
    }
}

#[test]
fn probe_requires_the_devtools_fixture_and_emits_no_device_names() {
    let root = std::env::temp_dir().join("iris-audio-output-example");
    assert!(synthetic(&root, &root.join("silence.wav")));
    assert!(!synthetic(&root, &root.join("another.wav")));
    assert!(!synthetic(&root, &root.join("subdir/silence.wav")));
    assert!(!synthetic(
        Path::new("iris-audio-output-test"),
        Path::new("iris-audio-output-test/silence.wav")
    ));
    let mut s = live(8811, 1, 3);
    assert!(usable(state(&s, 400)));
    let text = report("moving", Duration::from_millis(410), state(&s, 400), &s);
    assert_eq!(
        text,
        "iris-probe: audio-output moving 410 400 3 1 2 48000 pcm"
    );
    s.status = OutputStatus::Waiting;
    assert_eq!(
        report("unavailable", Duration::ZERO, state(&s, 0), &s),
        "iris-probe: audio-output unavailable 0 0 3 -1 0 0 none"
    );
}

#[test]
fn a_reset_before_an_applied_reply_is_not_continuous_playback() {
    let s = live(1, 0, 3);
    let mut player = Player::default();
    let id = player.open("silence.wav".into()).unwrap().id();
    let switch = choose(&mut player, id, &s, 1);
    let mut probe = Probe::new(id, state(&s, 20_000), false);
    assert!(probe.track(switch, &s, Duration::ZERO));
    assert_eq!(
        tick(
            &mut probe,
            &live(1, 1, 3),
            100,
            0,
            &[Receipt::Applied(switch)]
        ),
        Some("interrupted")
    );
}

#[test]
fn stale_owner_automatic_selection_and_non_device_controls_cannot_start_a_trial() {
    let s = live(1, 0, 3);
    let mut player = Player::default();
    let id = player.open("silence.wav".into()).unwrap().id();
    let mut p = Probe::new(id, state(&s, 0), false);
    let auto = choose(&mut player, id, &s, 0);
    let selected = choose(&mut player, id, &s, 1);
    assert!(!p.track(auto, &s, Duration::ZERO));
    assert!(!p.track(selected, &live(2, 0, 3), Duration::ZERO));
    assert!(!p.track(
        player.command(Action::Mute(true)).unwrap(),
        &s,
        Duration::ZERO
    ));
    let other = player.open("other.wav".into()).unwrap().id();
    assert!(!p.track(choose(&mut player, other, &s, 1), &s, Duration::ZERO));
    assert!(matches!(p.stage, Stage::Select));
}

#[test]
fn a_running_clock_cannot_replace_a_missing_command_receipt() {
    let (mut p, cmd, _) = start(false);
    let s = live(1, 1, 3);
    assert_eq!(tick(&mut p, &s, 100, 100, &[]), None);
    assert_eq!(
        tick(&mut p, &s, 9_000, 9_000, &[Receipt::Applied(cmd)]),
        Some("unverified")
    );
    assert!(matches!(p.stage, Stage::Done));
}

#[test]
fn contradictory_receipts_in_a_coalesced_update_do_not_verify_the_route() {
    let s = live(1, 1, 3);
    for (first, second) in [(true, false), (false, true), (true, true)] {
        let (mut p, cmd, _) = start(false);
        let receipts = [first, second].map(|ok| {
            if ok {
                Receipt::Applied(cmd)
            } else {
                Receipt::Rejected(cmd)
            }
        });
        assert_eq!(tick(&mut p, &s, 100, 100, &receipts), Some("interference"));
        assert!(matches!(p.stage, Stage::Done));
    }
}

#[test]
fn a_duplicate_or_reversed_reply_during_measurement_cannot_confirm_playback() {
    for duplicate in [true, false] {
        let (mut p, cmd, mut player) = start(false);
        let s = live(1, 1, 3);
        let other = choose(&mut player, p.owner, &s, 1);
        assert_eq!(
            tick(&mut p, &s, 100, 100, &[Receipt::Applied(cmd)]),
            Some("switched")
        );
        assert_eq!(
            tick(&mut p, &s, 250, 250, &[Receipt::Rejected(other)]),
            None
        );
        let late = if duplicate {
            Receipt::Applied(cmd)
        } else {
            Receipt::Rejected(cmd)
        };
        assert_eq!(tick(&mut p, &s, 400, 400, &[late]), Some("interference"));
        assert!(matches!(p.stage, Stage::Done));
    }
}

#[test]
fn an_older_observation_cannot_accept_a_reply_or_rewind_the_clock() {
    let (mut p, cmd, _) = start(false);
    let s = live(1, 1, 3);
    assert_eq!(tick(&mut p, &s, 1_000, 1_000, &[]), None);
    assert_eq!(tick(&mut p, &s, 950, 950, &[Receipt::Applied(cmd)]), None);
    assert_eq!(p.saved.position, Duration::from_secs(1));
    assert_eq!(
        tick(&mut p, &s, 1_250, 1_250, &[Receipt::Applied(cmd)]),
        Some("switched")
    );
}

#[test]
fn repeated_old_receipts_cannot_extend_the_new_command_deadline() {
    let (mut p, cmd, mut player) = start(false);
    let s = live(1, 1, 3);
    let other = choose(&mut player, p.owner, &s, 1);
    for ms in [1_000, 4_000, 7_999] {
        assert_eq!(tick(&mut p, &s, ms, ms, &[Receipt::Applied(other)]), None);
    }
    assert_eq!(tick(&mut p, &s, 8_001, 8_001, &[]), Some("unverified"));
    assert_eq!(
        tick(&mut p, &s, 9_000, 9_000, &[Receipt::Applied(cmd)]),
        None
    );
    assert!(matches!(p.stage, Stage::Done));
}

#[test]
fn a_changed_policy_during_measurement_cannot_certify_the_old_request() {
    let (mut p, cmd, _) = start(false);
    let mut s = live(1, 1, 3);
    assert_eq!(
        tick(&mut p, &s, 100, 100, &[Receipt::Applied(cmd)]),
        Some("switched")
    );
    assert_eq!(tick(&mut p, &s, 250, 250, &[]), None);
    s.policy.channels = Channels::Mono;
    assert_eq!(tick(&mut p, &s, 400, 400, &[]), Some("interrupted"));
}

#[test]
fn the_receipt_window_starts_when_the_operator_selects_a_device() {
    let original = live(1, 0, 3);
    let selected = live(1, 1, 3);
    let mut player = Player::default();
    let id = player.open("silence.wav".into()).unwrap().id();
    let command = choose(&mut player, id, &original, 1);
    let mut p = Probe::new(id, state(&original, 0), false);
    assert_eq!(tick(&mut p, &original, 10_000, 10_000, &[]), None);
    assert!(p.track(command, &original, Duration::from_secs(12)));
    let applied = [Receipt::Applied(command)];
    assert_eq!(tick(&mut p, &selected, 11_999, 11_999, &applied), None);
    assert_eq!(p.saved.position, Duration::from_secs(10));
    assert_eq!(
        tick(&mut p, &selected, 20_000, 20_000, &applied),
        Some("switched")
    );
}
