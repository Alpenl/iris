use super::*;
use iris_app::Player;

fn playing() -> (Player, LoadId, State) {
    let mut player = Player::default();
    let id = player.open("trial.mkv".into()).unwrap().id();
    let state = State {
        can_step_frames: true,
        hwdec: Some(Hwdec::Off),
        hwdec_active: Some(false),
        deinterlace: Some(DeinterlaceMode::Auto),
        ..State::default()
    };
    assert!(player.observe(id, state));
    (player, id, state)
}

#[test]
fn a_slow_first_frame_must_not_take_the_media_keys_from_a_later_user_command() {
    use crate::ui::CommandOrigin;
    use iris_app::transport_target::TransportTargets;
    let (slow, a, state) = playing();
    let (recent, b, _) = playing();
    let mut targets = TransportTargets::default();
    targets.advance(None, a);
    targets.advance(None, b);
    let mut deliver = |origin: CommandOrigin<'_>, player: &Player, id, action| {
        let command = player.command(action).unwrap();
        if origin.claims_transport(action) {
            targets.submitted(command);
        }
        targets.observe(id, player.phase(), &[Receipt::Applied(command)]);
        targets.target()
    };
    let control = Action::Mute(true);
    assert_eq!(deliver(CommandOrigin::User, &recent, b, control), Some(b));
    let initial = Decoding::for_load(false).initial(state, true).unwrap();
    assert_eq!(
        deliver(CommandOrigin::Preferences, &slow, a, initial),
        Some(b)
    );
    assert_eq!(
        deliver(
            CommandOrigin::Preferences,
            &slow,
            a,
            Action::PitchCorrection(false)
        ),
        Some(b)
    );
    assert_eq!(deliver(CommandOrigin::User, &slow, a, initial), Some(a));
    assert!(!CommandOrigin::User.claims_transport(Action::Replay));
}

#[test]
fn software_recovery_does_not_repeat_the_hardware_request_when_observation_is_delayed() {
    let (_, id, mut state) = playing();
    state.paused = true;
    let mut resumed = Decoding::for_load(true);
    assert_eq!(
        resumed.initial(
            State {
                hwdec: None,
                ..state
            },
            true
        ),
        None
    );
    assert_eq!(resumed.initial(state, true), None);
    assert!(
        resumed
            .control(Some(id), state, DecodeChoice::ALL[0], Appearance::default())
            .enabled()
    );
    let mut ordinary = Decoding::for_load(false);
    assert_eq!(
        ordinary.initial(
            State {
                hwdec: None,
                ..state
            },
            true
        ),
        None
    );
    assert_eq!(
        ordinary.initial(state, true),
        Some(Action::Hwdec(Hwdec::AutoSafe))
    );
    assert_eq!(ordinary.initial(state, true), None);
    let mut disabled = Decoding::for_load(false);
    state.hwdec = Some(Hwdec::AutoSafe);
    assert_eq!(
        disabled.initial(state, false),
        Some(Action::Hwdec(Hwdec::Off))
    );
}

#[test]
fn five_stable_choices_emit_the_exact_playback_actions_in_two_languages() {
    let en = Appearance::default().with_english(true);
    let mut ids = std::collections::BTreeSet::new();
    let all = DecodeChoice::ALL;
    for (choice, action, zh, english) in [
        (
            all[0],
            Action::Hwdec(Hwdec::AutoSafe),
            "硬件解码",
            "Hardware",
        ),
        (all[1], Action::Hwdec(Hwdec::Off), "软件解码", "Software"),
        (
            all[2],
            Action::Deinterlace(DeinterlaceMode::Auto),
            "去隔行",
            "Auto",
        ),
        (
            all[3],
            Action::Deinterlace(DeinterlaceMode::Yes),
            "开启",
            "On",
        ),
        (
            all[4],
            Action::Deinterlace(DeinterlaceMode::No),
            "关闭",
            "Off",
        ),
    ] {
        assert!(ids.insert(choice.id()));
        assert_eq!(
            (choice.action(), DecodeChoice::from_action(action)),
            (action, Some(choice))
        );
        assert!(
            choice.name(Appearance::default()).contains(zh) && choice.name(en).contains(english)
        );
    }
    assert_eq!(DecodeChoice::from_action(Action::Toggle), None);
}

#[test]
fn unknown_capabilities_disable_only_their_group_and_never_report_a_selection() {
    let (_, id, mut state) = playing();
    let (settings, a) = (Decoding::default(), Appearance::default());
    for decoding in [false, true] {
        state.hwdec = decoding.then_some(Hwdec::AutoSafe);
        state.deinterlace = (!decoding).then_some(DeinterlaceMode::Yes);
        for choice in DecodeChoice::ALL {
            let c = settings.control(Some(id), state, choice, a);
            let ok = decoding == matches!(choice, DecodeChoice::Hardware(_));
            assert_eq!(
                (c.enabled(), c.selected.is_some(), c.reason().is_some()),
                (ok, ok, !ok)
            );
        }
    }
    for bad in [
        State {
            ended: true,
            ..state
        },
        State {
            still_image: true,
            ..state
        },
        State {
            can_step_frames: false,
            ..state
        },
    ] {
        for choice in DecodeChoice::ALL {
            assert!(!settings.control(Some(id), bad, choice, a).enabled());
        }
    }
    assert!(
        !settings
            .control(None, state, DecodeChoice::ALL[3], a)
            .enabled()
    );
}

#[test]
fn only_the_matching_receipt_can_finish_a_request_and_the_readback_owns_the_value() {
    let (mut player, id, mut state) = playing();
    let a = Appearance::default();
    let next = DecodeChoice::ALL[0];
    let cmd = player.command(next.action()).unwrap();
    let duplicate = player.command(next.action()).unwrap();
    let mut settings = Decoding::default();
    settings.submitted(cmd);
    let old = settings.control(Some(id), state, next, a);
    assert_eq!(old.selected, Some(false));
    assert!(old.busy.is_some());
    settings.observe(id, state, &[Receipt::Applied(duplicate)]);
    assert!(settings.pending(id));
    settings.observe(id, state, &[Receipt::Applied(cmd)]);
    assert!(!settings.pending(id));
    assert!(settings.status(id, state, a).contains("未确认"));
    assert_eq!(
        settings.control(Some(id), state, next, a).selected,
        Some(false)
    );

    let retry = player.command(next.action()).unwrap();
    settings.submitted(retry);
    state.hwdec = Some(Hwdec::AutoSafe);
    settings.observe(id, state, &[Receipt::Applied(retry)]);
    assert_eq!(
        settings.control(Some(id), state, next, a).selected,
        Some(true)
    );
    assert!(settings.status(id, state, a).contains("回退"));
    state.hwdec_active = None;
    assert!(settings.status(id, state, a).contains("尚未确认"));
    state.hwdec_active = Some(true);
    assert!(settings.status(id, state, a).contains("正在使用硬件解码"));

    let again = player.open("trial.mkv".into()).unwrap().id();
    assert!(player.observe(again, state));
    let new_command = player.command(DecodeChoice::ALL[4].action()).unwrap();
    settings.submitted(new_command);
    settings.observe(id, state, &[Receipt::Rejected(cmd)]);
    assert!(settings.pending(again));
    settings.observe(again, state, &[Receipt::Rejected(new_command)]);
    assert!(settings.status(again, state, a).contains("去隔行"));
    assert_eq!(
        settings
            .control(Some(again), state, DecodeChoice::ALL[4], a)
            .selected,
        Some(false)
    );
    settings.not_queued(again);
    assert!(settings.status(again, state, a).contains("未提交"));
}

#[test]
fn active_hardware_and_requested_mode_are_independent() {
    let (player, id, mut state) = playing();
    let settings = Decoding::default();
    let en = Appearance::default().with_english(true);
    state.hwdec_active = Some(true);
    assert!(settings.status(id, state, en).contains("still active"));
    state.hwdec = Some(Hwdec::AutoSafe);
    state.hwdec_active = Some(false);
    assert!(settings.status(id, state, en).contains("fallback"));
    assert!(
        settings
            .control(Some(id), state, DecodeChoice::ALL[3], en)
            .enabled()
    );
    assert_eq!(player.state().hwdec, Some(Hwdec::Off));
}

#[test]
fn confirmed_deinterlace_does_not_change_the_decoder_or_imply_filtered_output() {
    let (mut player, id, mut state) = playing();
    let a = Appearance::default();
    let choice = DecodeChoice::Deinterlace(DeinterlaceMode::Yes);
    let command = player.command(choice.action()).unwrap();
    let mut settings = Decoding::default();
    settings.submitted(command);
    assert!(settings.show_decoder_in_tip(id, state));
    assert!(!settings.show_decoder_in_tip(
        id,
        State {
            ended: true,
            ..state
        }
    ));
    let previous = DecodeChoice::Deinterlace(DeinterlaceMode::Auto);
    assert_eq!(
        settings.control(Some(id), state, previous, a).selected,
        Some(true)
    );
    assert!(
        DecodeChoice::ALL
            .into_iter()
            .all(|row| !settings.control(Some(id), state, row, a).enabled())
    );
    state.deinterlace = Some(DeinterlaceMode::Yes);
    assert!(player.observe(id, state));
    settings.observe(id, player.state(), &[Receipt::Applied(command)]);
    assert!(!settings.show_decoder_in_tip(id, state));
    assert_eq!(
        settings.control(Some(id), state, previous, a).selected,
        Some(false)
    );
    assert_eq!(
        settings.control(Some(id), state, choice, a).selected,
        Some(true)
    );
    assert_eq!(settings.status(id, state, a), "正在使用软件解码");
    let next = player.open("second.mkv".into()).unwrap().id();
    settings.not_queued(id);
    assert!(settings.show_decoder_in_tip(id, state));
    assert!(!settings.show_decoder_in_tip(next, state));
}
