use super::menu::{Row, device_name};
use super::model::{Item, Level, Model, Page, Step};
use crate::ui::kit::Appearance;
use iris_app::{Action, LoadId, Player, Receipt, State, audio_output::*};

fn snapshot(revision: u64) -> OutputSnapshot {
    let devices = ["", "USB", "USB", ""]
        .into_iter()
        .enumerate()
        .map(|(index, name)| OutputDevice {
            fingerprint: (index != 0).then_some([index as u8; 32]),
            choice: DeviceChoice {
                revision,
                index: index as u8,
            },
            label: name.to_owned(),
        })
        .collect::<Vec<_>>();
    OutputSnapshot {
        selected: Some(devices[0].choice),
        devices: devices.into(),
        status: OutputStatus::Ready,
        actual: Some(OutputFormat {
            channels: 2,
            layout: Some(Channels::Stereo),
            sample_rate: 48_000,
            encoding: Encoding::Pcm,
        }),
        ..Default::default()
    }
}

fn started(snapshot: &OutputSnapshot) -> (Player, LoadId, Model) {
    let mut player = Player::default();
    let id = player.open("sample.flac".into()).unwrap().id();
    assert!(player.observe(
        id,
        State {
            output_menu: snapshot.menu(),
            ..Default::default()
        }
    ));
    let mut model = Model::default();
    assert!(model.observe(id, snapshot, &[]));
    (player, id, model)
}

fn items(model: &Model, page: Page) -> Vec<Item> {
    model
        .rows(page, Appearance::default())
        .into_iter()
        .flat_map(|row| match row {
            Row::Buttons(buttons) => buttons,
            _ => Vec::new(),
        })
        .collect()
}

fn send(player: &Player, model: &mut Model, item: Item) -> iris_app::Command {
    let cmd = player.command(model.action(item).unwrap()).unwrap();
    model.submitted(cmd);
    cmd
}

#[test]
fn no_verified_output_never_enables_pcm_controls_or_trusts_automatic() {
    for status in [
        OutputStatus::Waiting,
        OutputStatus::Applying,
        OutputStatus::Restoring,
        OutputStatus::Ready,
    ] {
        let mut snap = snapshot(1);
        snap.status = status;
        snap.actual = None;
        let (_, _, model) = started(&snap);
        for page in [Page::Devices, Page::Channels, Page::Effects] {
            assert!(
                items(&model, page)
                    .iter()
                    .all(|item| matches!(item, Item::Page(_) | Item::Close))
            );
        }
        assert!(model.action(Item::Device(snap.devices[1].choice)).is_none());
        assert!(model.action(Item::Channel(Channels::Mono)).is_none());
        assert!(model.action(Item::Preset(Equalizer::Voice)).is_none());
    }
    let (_, _, empty) = started(&OutputSnapshot {
        status: OutputStatus::Reselect,
        ..Default::default()
    });
    assert!(empty.status(Appearance::default()).contains("设备"));
    assert!(
        !items(&empty, Page::Devices)
            .iter()
            .any(|it| matches!(it, Item::Device(_)))
    );
}

#[test]
fn lost_devices_require_current_menu_identity_and_reselect_resets_to_pcm() {
    let (first, a) = (snapshot(5), Appearance::default());
    let (_, id, mut model) = started(&first);
    let old = first.devices[1].choice;
    assert_ne!(
        device_name(&first.devices[1], a),
        device_name(&first.devices[2], a)
    );
    assert!(!device_name(&first.devices[3], a).is_empty());
    assert_eq!(device_name(&first.devices[0], a), "自动选择");
    let mut lost = snapshot(6);
    lost.selected = None;
    lost.actual = None;
    lost.status = OutputStatus::Reselect;
    lost.policy.channels = Channels::Surround71;
    lost.policy.passthrough = Passthrough::All;
    assert!(model.observe(id, &lost, &[]));
    assert!(
        model.action(Item::Device(old)).is_none()
            && model.action(Item::Channel(Channels::Mono)).is_none()
    );
    assert!(items(&model, Page::Effects).contains(&Item::Page(Page::Devices)));
    for dev in &*lost.devices {
        assert_eq!(
            model.action(Item::Device(dev.choice)),
            Some(Action::AudioOutput(OutputRequest {
                device: dev.choice,
                policy: OutputPolicy::default()
            }))
        );
    }
    let again = snapshot(7);
    assert!(model.observe(id, &again, &[]));
    assert!(
        model.action(Item::Device(old)).is_none()
            && model
                .action(Item::Device(again.devices[1].choice))
                .is_some()
    );
}

#[test]
fn pending_request_survives_stale_or_foreign_receipts_and_never_predicts_success() {
    let (snap, a) = (snapshot(1), Appearance::default());
    let (player, id, mut model) = started(&snap);
    let action = model.action(Item::Preset(Equalizer::Voice)).unwrap();
    let (first, current) = (
        player.command(action).unwrap(),
        player.command(action).unwrap(),
    );
    model.submitted(first);
    assert!(model.action(Item::Channel(Channels::Mono)).is_none());
    assert!(
        model.observe(id, &snap, &[Receipt::Rejected(first)]) && model.status(a).contains("未")
    );
    model.submitted(current);
    let (other, other_id, _) = started(&snap);
    let foreign = other.command(action).unwrap();
    assert!(!model.observe(other_id, &snapshot(2), &[Receipt::Applied(foreign)]));
    assert!(!model.observe(
        id,
        &snap,
        &[Receipt::Rejected(first), Receipt::Applied(foreign)]
    ));
    assert!(model.action(Item::Preset(Equalizer::Voice)).is_none());
    assert_eq!(model.snapshot.effects, AudioEffects::default());
    let mut actual = snap.clone();
    actual.effects.equalizer = Equalizer::Voice;
    assert!(model.observe(
        id,
        &actual,
        &[Receipt::Rejected(first), Receipt::Applied(current)]
    ));
    assert!(model.status(a).contains("已确认") && model.action(Item::ResetEffects).is_some());
    assert_eq!(model.snapshot.effects, actual.effects);
    assert!(!model.observe(id, &actual, &[Receipt::Rejected(first)]));
}

#[test]
fn merged_disconnect_outranks_success_and_failed_enqueue_does_not_lock_the_dialog() {
    let (snap, a) = (snapshot(3), Appearance::default());
    let (player, id, mut model) = started(&snap);
    model.submission_failed();
    assert!(model.status(a).contains("未"));
    let cmd = send(&player, &mut model, Item::Channel(Channels::Mono));
    let disconnected = OutputSnapshot {
        status: OutputStatus::Reselect,
        devices: snapshot(4).devices,
        ..Default::default()
    };
    model.observe(id, &disconnected, &[Receipt::Applied(cmd)]);
    assert!(model.status(a).contains("重新选择") && !model.status(a).contains("已确认"));
    assert!(
        model
            .action(Item::Device(disconnected.devices[0].choice))
            .is_some()
    );
}

#[test]
fn passthrough_follows_the_confirmed_device_in_each_window() {
    let mut a = snapshot(1);
    a.selected = Some(a.devices[1].choice);
    a.policy.passthrough = Passthrough::All;
    let (_, _, first) = started(&a);
    let mut b = snapshot(2);
    let (player, id, mut second) = started(&b);
    let all = Item::Pass(Passthrough::All);
    let selected = |model: &Model| model.selected(Page::Channels, all);
    assert_eq!(selected(&first), Some(true));
    assert_eq!(selected(&second), Some(false));
    let command = send(&player, &mut second, all);
    let Action::AudioOutput(request) = command.action() else {
        panic!("expected an output request")
    };
    assert_eq!(Some(request.device), b.selected);
    assert_eq!(request.policy.passthrough, Passthrough::All);
    assert_eq!(selected(&second), Some(false));
    b.policy = request.policy;
    assert!(second.observe(id, &b, &[Receipt::Applied(command)]));
    assert_eq!(selected(&second), Some(true));
    assert_eq!(
        second.confirmed_route().unwrap().policy.passthrough,
        Passthrough::Off
    );
    assert_eq!(selected(&first), Some(true));
}

#[test]
fn passthrough_and_pcm_filter_controls_exclude_each_other() {
    let mut snap = snapshot(1);
    snap.effects.gain = MixLevel::new(1.0);
    let (_, id, mut model) = started(&snap);
    assert!(model.action(Item::Pass(Passthrough::All)).is_none());
    assert!(!items(&model, Page::Channels).contains(&Item::Pass(Passthrough::Ac3Dts)));
    assert!(model.action(Item::ResetEffects).is_some());
    snap.effects = AudioEffects::default();
    model.observe(id, &snap, &[]);
    assert!(model.action(Item::Pass(Passthrough::Ac3Dts)).is_some());
    snap.policy.passthrough = Passthrough::All;
    snap.status = OutputStatus::PcmFallback;
    model.observe(id, &snap, &[]);
    assert!(model.status(Appearance::default()).contains("PCM"));
    assert!(model.status(Appearance::default()).contains("直通"));
    assert!(model.action(Item::Preset(Equalizer::BassBoost)).is_none());
    assert!(model.action(Item::Pass(Passthrough::Off)).is_some());
    assert!(model.action(Item::Normalize).is_none());
    assert!(model.action(Item::ResetOutput).is_some());
    let Action::AudioOutput(request) = model.action(Item::Device(snap.devices[1].choice)).unwrap()
    else {
        panic!()
    };
    assert_eq!(request.policy.passthrough, Passthrough::Off);
    snap.status = OutputStatus::Ready;
    snap.actual.as_mut().unwrap().encoding = Encoding::TrueHd;
    model.observe(id, &snap, &[]);
    assert!(model.status(Appearance::default()).contains("TrueHD"));
    assert!(model.action(Item::Preset(Equalizer::Cinema)).is_none());
    assert!(model.action(Item::Pass(Passthrough::Off)).is_some());
}

#[test]
fn independent_half_db_steps_preserve_other_fields_and_never_exceed_limits() {
    let mut snap = snapshot(4);
    snap.effects.equalizer = Equalizer::LateNight;
    snap.policy.downmix.center = MixLevel::new(11.8);
    snap.policy.downmix.surround = MixLevel::new(-12.0);
    snap.policy.downmix.normalize = true;
    let (_, _, model) = started(&snap);
    let Action::AudioOutput(request) = model
        .action(Item::Adjust(Level::Center, Step::More))
        .unwrap()
    else {
        panic!()
    };
    let mut expected = snap.policy;
    expected.downmix.center = MixLevel::new(12.);
    assert_eq!(request.policy, expected);
    assert!(
        model
            .action(Item::Adjust(Level::Surround, Step::Less))
            .is_none()
    );
    let Action::AudioOutput(request) = model
        .action(Item::Adjust(Level::Surround, Step::Zero))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(request.policy.downmix.surround, MixLevel::default());
    assert_eq!(request.policy.downmix.center, snap.policy.downmix.center);
    for (step, tenths) in [(Step::More, 5), (Step::Less, -5)] {
        let Action::AudioEffects { device, effects } =
            model.action(Item::Adjust(Level::Gain, step)).unwrap()
        else {
            panic!()
        };
        assert_eq!(device, snap.selected.unwrap());
        assert_eq!(effects.gain.tenths(), tenths);
        assert_eq!(effects.equalizer, Equalizer::LateNight);
    }
}

#[test]
fn six_speakers_without_layout_do_not_imply_subwoofer_or_requested_layout() {
    let mut snap = snapshot(8);
    snap.policy.channels = Channels::AutoSafe;
    snap.actual = Some(OutputFormat {
        channels: 6,
        layout: None,
        sample_rate: 44_100,
        encoding: Encoding::Pcm,
    });
    let (_, _, model) = started(&snap);
    let status = model.status(Appearance::default());
    assert!(status.contains("6 声道"));
    assert!(status.contains("44100"));
    assert!(!status.contains("5.1"));
}

#[test]
fn every_visible_control_has_a_unique_action_or_confirmed_selection() {
    let mut snap = snapshot(13);
    snap.policy.downmix.surround = MixLevel::new(0.5);
    let (player, id, model) = started(&snap);
    let en = Appearance::default().with_english(true);
    let zh = Appearance::default();
    assert_eq!(model.caption(Item::Page(Page::Devices), en), "Devices");
    assert_eq!(model.caption(Item::Page(Page::Devices), zh), "设备");
    for page in [Page::Devices, Page::Channels, Page::Effects] {
        let page_items = items(&model, page);
        assert!(page_items.contains(&Item::Close));
        for (i, &item) in page_items.iter().enumerate() {
            assert!(!page_items[..i].contains(&item));
            for a in [zh, en] {
                let label = model.caption(item, a);
                let name = model.accessible(item, &label, a);
                assert!(!label.is_empty() && !name.is_empty());
                if let Item::Adjust(_, _) = item {
                    assert!(name.contains("dB"));
                }
            }
            if matches!(item, Item::Page(_) | Item::Close) {
                continue;
            }
            if let Some(action) = model.action(item) {
                assert_eq!(player.command(action).unwrap().id(), id);
            } else {
                assert_eq!(model.selected(page, item), Some(true));
            }
        }
    }
    let next = snapshot(14).devices[1].choice;
    assert_eq!(model.caption(Item::Device(next), en), "Device unavailable");
    assert!(model.action(Item::Device(next)).is_none());
}

#[test]
fn only_verified_effects_unlock_passthrough_and_restoration_is_visible() {
    let mut snap = snapshot(9);
    snap.effects.equalizer = Equalizer::Voice;
    let (player, id, mut model) = started(&snap);
    let current = send(&player, &mut model, Item::ResetEffects);
    let mut busy = snap.clone();
    busy.actual = None;
    busy.status = OutputStatus::Applying;
    assert!(model.observe(id, &busy, &[]));
    assert!(model.status(Appearance::default()).contains("正在确认"));
    busy.status = OutputStatus::Restoring;
    assert!(model.observe(id, &busy, &[]));
    assert!(model.status(Appearance::default()).contains("正在恢复"));
    assert!(model.observe(id, &snap, &[Receipt::Rejected(current)]));
    assert!(model.action(Item::Pass(Passthrough::All)).is_none());
    assert_eq!(
        model.selected(Page::Effects, Item::Preset(Equalizer::Voice)),
        Some(true)
    );
    let retry = send(&player, &mut model, Item::ResetEffects);
    snap.effects = AudioEffects::default();
    model.observe(id, &snap, &[]);
    assert!(model.action(Item::Pass(Passthrough::All)).is_none());
    model.observe(id, &snap, &[Receipt::Applied(retry)]);
    assert!(model.action(Item::Pass(Passthrough::All)).is_some());
}

#[test]
fn selecting_or_reselecting_a_device_never_reuses_the_old_bitstream() {
    let mut snap = snapshot(3);
    snap.policy.passthrough = Passthrough::Ac3Dts;
    snap.policy.channels = Channels::Surround51;
    snap.policy.downmix.lfe = true;
    snap.actual.as_mut().unwrap().encoding = Encoding::Dts;
    let (_, id, mut model) = started(&snap);
    let device = snap.devices[1].choice;
    let expected = OutputPolicy {
        passthrough: Passthrough::Off,
        ..snap.policy
    };
    assert_eq!(
        model.action(Item::Device(device)),
        Some(Action::AudioOutput(OutputRequest {
            device,
            policy: expected
        }))
    );
    snap.selected = None;
    snap.status = OutputStatus::Reselect;
    snap.actual = None;
    model.observe(id, &snap, &[]);
    assert_eq!(
        model.action(Item::Device(device)),
        Some(Action::AudioOutput(OutputRequest {
            device,
            policy: OutputPolicy::default()
        }))
    );
}

#[test]
fn incompatible_format_reports_real_pcm_and_requires_explicit_recovery() {
    let mut snap = snapshot(15);
    snap.policy.channels = Channels::Surround71;
    snap.status = OutputStatus::Reselect;
    let (_, _, model) = started(&snap);
    let a = Appearance::default();
    let status = model.status(a);
    assert!(status.contains("双声道") && status.contains("重新选择"));
    assert!(!status.contains("7.1"));
    let auto = snap.selected.unwrap();
    assert_eq!(
        model.selected(Page::Devices, Item::Device(auto)),
        Some(false)
    );
    assert_eq!(
        model.action(Item::Device(auto)),
        Some(Action::AudioOutput(OutputRequest {
            device: auto,
            policy: OutputPolicy::default(),
        }))
    );
}

#[test]
fn routes_are_saved_only_from_the_matching_successful_worker_receipt() {
    let mut snap = snapshot(8);
    let (player, id, mut model) = started(&snap);
    let dev = Item::Device(snap.devices[1].choice);
    let action = model.action(dev).unwrap();
    let request = send(&player, &mut model, dev);
    assert!(model.routing() && model.confirmed_route().is_none());
    snap.selected = Some(snap.devices[1].choice);
    model.observe(id, &snap, &[Receipt::Rejected(request)]);
    assert!(model.confirmed_route().is_none());
    let command = player.command(action).unwrap();
    model.submitted(command);
    model.observe(id, &snap, &[Receipt::Applied(command)]);
    assert_eq!(model.confirmed_route().unwrap().device, Some([1; 32]));
    model.submitted(player.command(action).unwrap());
    model.observe(id, &snapshot(9), &[Receipt::Applied(command)]);
    assert!(model.confirmed_route().is_none());
}

#[test]
fn automatic_output_passthrough_is_stripped_for_next_load_while_named_device_preserves_it() {
    let mut snap = snapshot(10);
    snap.policy.channels = Channels::Surround51;
    let (player, id, mut model) = started(&snap);
    let cmd = send(&player, &mut model, Item::Pass(Passthrough::All));
    snap.policy.passthrough = Passthrough::All;
    model.observe(id, &snap, &[Receipt::Applied(cmd)]);
    let auto_route = model.confirmed_route().unwrap();
    assert_eq!(auto_route.device, None);
    assert_eq!(auto_route.policy.channels, Channels::Surround51);
    assert_eq!(auto_route.policy.passthrough, Passthrough::Off);

    // Switching from automatic+passthrough to a named device strips passthrough.
    let named_item = Item::Device(snap.devices[1].choice);
    let Action::AudioOutput(req) = model.action(named_item).unwrap() else {
        panic!();
    };
    assert_eq!(req.policy.passthrough, Passthrough::Off);
    let cmd = send(&player, &mut model, named_item);
    snap.selected = Some(snap.devices[1].choice);
    snap.policy.passthrough = Passthrough::Off;
    model.observe(id, &snap, &[Receipt::Applied(cmd)]);
    let named_pcm = model.confirmed_route().unwrap();
    assert_eq!(named_pcm.device, Some([1; 32]));
    assert_eq!(named_pcm.policy.passthrough, Passthrough::Off);

    // Explicitly opting into passthrough on the named device preserves it.
    let cmd = send(&player, &mut model, Item::Pass(Passthrough::Ac3Dts));
    snap.policy.passthrough = Passthrough::Ac3Dts;
    model.observe(id, &snap, &[Receipt::Applied(cmd)]);
    let named_route = model.confirmed_route().unwrap();
    assert_eq!(named_route.device, Some([1; 32]));
    assert_eq!(named_route.policy.passthrough, Passthrough::Ac3Dts);

    // Switching back to automatic from that named device clears passthrough.
    let Action::AudioOutput(req) = model.action(Item::Device(snap.devices[0].choice)).unwrap()
    else {
        panic!();
    };
    assert_eq!(req.policy.passthrough, Passthrough::Off);
}
