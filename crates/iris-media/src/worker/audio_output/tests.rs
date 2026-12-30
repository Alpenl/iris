mod interruption;

use super::*;
use iris_core::audio_output::{Channels, Downmix, MixLevel, OutputPolicy};
use std::time::Duration;

fn output() -> AudioOutput {
    let mut output = AudioOutput::default();
    output
        .devices
        .replace([("wasapi/headset", "Same"), ("wasapi/desk", "Same")].into_iter());
    output
}

fn request(output: &AudioOutput, index: usize) -> OutputRequest {
    OutputRequest {
        device: output.snapshot().devices[index].choice,
        policy: OutputPolicy::default(),
    }
}

fn read_reply(id: u64, field: Field, value: Value) -> Event {
    Event::GetPropertyReply {
        id,
        name: field.name().into(),
        error: 0,
        value,
    }
}

fn healthy(id: u64, operation: Operation, target: &Route) -> Event {
    let Operation::Read(field) = operation else {
        return Event::CommandReply { id, error: 0 };
    };
    let value = match field {
        Field::Driver => Value::Str("wasapi".into()),
        Field::Layout => Value::Str(target.option(Field::Channels)),
        Field::Rate => Value::Int(48000),
        Field::Format => Value::Str("floatp".into()),
        Field::Clock => Value::Double(0.125),
        _ => Value::Str(target.option(field)),
    };
    read_reply(id, field, value)
}

fn drive(
    output: &mut AudioOutput,
    now: Instant,
    first: u64,
    moving: bool,
    mut reply: impl FnMut(u64, Operation, &Route) -> Event,
) -> Progress {
    for serial in first..first + 48 {
        let mut response = None;
        let progress = output.advance(serial, moving, now, |op, target| {
            response = Some(reply(serial, op, target));
            true
        });
        match progress {
            Progress::Sent => output.observe(&response.unwrap(), now),
            other => return other,
        }
    }
    panic!("unbounded output transaction")
}

#[test]
fn selection_needs_observed_configuration_an_active_driver_and_the_correct_clock_reply() {
    let mut output = output();
    let now = Instant::now();
    let choice = request(&output, 1);
    assert!(output.begin(choice, now));
    assert!(!output.begin(choice, now));
    let mut writes = Vec::new();
    let mut clock_id = None;
    assert_eq!(
        drive(&mut output, now, 2, true, |id, op, route| {
            if let Operation::Set(field) = op {
                writes.push((field, route.option(field)));
            }
            if op == Operation::Read(Field::Clock) {
                clock_id = Some(id);
                return read_reply(id - 1, Field::Clock, Value::Double(1.));
            }
            healthy(id, op, route)
        }),
        Progress::Wait
    );
    assert_eq!(writes, [(Field::Device, "wasapi/headset".into())]);
    assert_eq!(output.snapshot().status, OutputStatus::Applying);
    let id = clock_id.unwrap();
    output.observe(&read_reply(id, Field::Clock, Value::Double(0.5)), now);
    assert_eq!(
        drive(&mut output, now, id + 1, true, healthy),
        Progress::Applied
    );
    let state = output.snapshot();
    assert_eq!(state.status, OutputStatus::Ready);
    assert_eq!(state.selected, Some(choice.device));
    assert_eq!(state.actual.unwrap().channels, 2);
    assert_eq!(state.actual.unwrap().sample_rate, 48000);
}

#[test]
fn partial_change_is_rejected_only_after_previous_policy_and_device_are_restored() {
    let mut output = output();
    let now = Instant::now();
    let old = request(&output, 1);
    assert!(output.begin(old, now));
    assert_eq!(
        drive(&mut output, now, 2, false, healthy),
        Progress::Applied
    );
    let mut change = request(&output, 2);
    change.policy.channels = Channels::Surround51;
    change.policy.downmix.normalize = true;
    assert!(output.begin(change, now));
    let mut writes = Vec::new();
    assert_eq!(
        drive(&mut output, now, 30, false, |id, op, route| {
            if let Operation::Set(field) = op {
                writes.push(field);
            }
            if op == Operation::Set(Field::Device) {
                return Event::CommandReply { id, error: -10 };
            }
            healthy(id, op, route)
        }),
        Progress::Wait
    );
    assert_eq!(writes, [Field::Normalize, Field::Channels, Field::Device]);
    assert_eq!(output.snapshot().status, OutputStatus::Restoring);
    let mut restored = Vec::new();
    assert_eq!(
        drive(&mut output, now, 60, false, |id, op, route| {
            if let Operation::Set(field) = op {
                restored.push((field, route.option(field)));
            }
            healthy(id, op, route)
        }),
        Progress::Rejected
    );
    assert!(restored.contains(&(Field::Device, "wasapi/headset".into())));
    assert!(restored.contains(&(Field::Channels, "stereo".into())));
    assert!(restored.contains(&(Field::Normalize, "no".into())));
    assert_eq!(output.snapshot().selected, Some(old.device));
    assert_eq!(output.snapshot().policy, old.policy);
    assert_eq!(output.snapshot().status, OutputStatus::Ready);
}

#[test]
fn lost_device_requires_fresh_explicit_selection_even_if_it_reappears() {
    let mut output = output();
    let now = Instant::now();
    let old = request(&output, 1);
    assert!(output.begin(old, now));
    assert_eq!(
        drive(&mut output, now, 2, false, healthy),
        Progress::Applied
    );
    let replacement = request(&output, 2);
    assert!(output.begin(replacement, now));
    output
        .devices
        .replace([("wasapi/desk", "Same")].into_iter());
    output.changed_list();
    assert_eq!(
        drive(&mut output, now, 20, false, |_, _, _| panic!("stale")),
        Progress::Rejected
    );
    output
        .devices
        .replace([("wasapi/headset", "Same"), ("wasapi/desk", "Same")].into_iter());
    output.changed_list();
    assert_eq!(output.snapshot().status, OutputStatus::Reselect);
    assert!(output.snapshot().selected.is_none());
    assert!(!output.begin(old, now));
    let new = request(&output, 2);
    assert!(output.begin(new, now));
    assert_eq!(
        drive(&mut output, now, 22, false, healthy),
        Progress::Applied
    );
    assert_eq!(output.snapshot().selected, Some(new.device));
}

#[test]
fn wrong_driver_or_layout_or_delayed_clock_cannot_prove_an_output() {
    let now = Instant::now();
    for (field, value) in [
        (Field::Device, Value::Str("wasapi/desk".into())),
        (Field::Driver, Value::Str("null".into())),
        (Field::Driver, Value::Str("coreaudio".into())),
        (Field::Layout, Value::Str("5.1".into())),
        (Field::Rate, Value::Int(0)),
        (Field::Format, Value::Str("spdif-ac3".into())),
        (Field::Clock, Value::Double(f64::NAN)),
    ] {
        let mut output = output();
        assert!(output.begin(request(&output, 1), now));
        assert_eq!(
            drive(&mut output, now, 2, true, |id, op, route| {
                if op == Operation::Read(field) {
                    read_reply(id, field, value.clone())
                } else {
                    healthy(id, op, route)
                }
            }),
            Progress::Wait
        );
        let later = now + Duration::from_secs(4);
        assert_eq!(drive(&mut output, later, 30, true, healthy), Progress::Wait);
        assert_eq!(output.snapshot().status, OutputStatus::Restoring);
        assert_eq!(
            drive(&mut output, later, 40, true, healthy),
            Progress::Rejected
        );
        assert_eq!(output.snapshot().selected.unwrap().index, 0);
    }
}

#[test]
fn missing_write_receipt_retires_instead_of_racing_an_unconfirmed_write() {
    let mut output = output();
    let now = Instant::now();
    assert!(output.begin(request(&output, 1), now));
    assert_eq!(output.advance(2, false, now, |_, _| true), Progress::Sent);
    output.observe(&Event::CommandReply { id: 3, error: 0 }, now);
    output.observe(&Event::AudioReconfig, now);
    assert_eq!(
        output.advance(3, false, now + Duration::from_secs(4), |_, _| panic!()),
        Progress::Retire
    );
    assert!(!output.busy());
}

#[test]
fn restoring_once_can_fail_without_an_infinite_loop_or_a_silent_reroute() {
    let mut output = output();
    let now = Instant::now();
    assert!(output.begin(request(&output, 1), now));
    assert_eq!(output.advance(2, false, now, |_, _| false), Progress::Wait);
    assert_eq!(
        output.advance(3, false, now, |_, _| false),
        Progress::Rejected
    );
    assert_eq!(output.snapshot().status, OutputStatus::Reselect);
    assert!(!output.busy());
    assert!(output.begin(request(&output, 0), now));
    assert_eq!(
        drive(&mut output, now, 4, false, healthy),
        Progress::Applied
    );
}

#[test]
fn pcm_fallback_is_visible_and_a_bitstream_never_implies_a_pcm_layout() {
    let now = Instant::now();
    let mut output = output();
    let mut change = request(&output, 1);
    change.policy.passthrough = Passthrough::Ac3Dts;
    assert!(output.begin(change, now));
    assert_eq!(
        drive(&mut output, now, 2, false, healthy),
        Progress::Applied
    );
    assert_eq!(output.snapshot().status, OutputStatus::PcmFallback);
    change.policy.channels = Channels::Surround71;
    assert!(output.begin(change, now));
    let mut first = true;
    assert_eq!(
        drive(&mut output, now, 30, false, |id, op, route| {
            if first {
                assert_eq!(op, Operation::DisablePassthrough);
                first = false;
            }
            match op {
                Operation::Read(Field::Format) => {
                    read_reply(id, Field::Format, Value::Str("spdif-dts".into()))
                }
                Operation::Read(Field::Layout) => {
                    read_reply(id, Field::Layout, Value::Str("stereo".into()))
                }
                _ => healthy(id, op, route),
            }
        }),
        Progress::Applied
    );
    assert_eq!(output.snapshot().status, OutputStatus::Ready);
    let actual = output.snapshot().actual.unwrap();
    assert_eq!(actual.encoding, Encoding::Dts);
    assert_eq!(actual.channels, 2);
}

#[test]
fn downmix_and_layout_options_match_the_frozen_backend_settings() {
    let mut route = Route::default();
    assert_eq!(route.option(Field::Mix), "");
    for (mode, native) in [
        (Channels::AutoSafe, "auto-safe"),
        (Channels::Mono, "mono"),
        (Channels::Stereo, "stereo"),
        (Channels::Surround51, "5.1"),
        (Channels::Surround71, "7.1"),
    ] {
        route.policy.channels = mode;
        assert_eq!(route.option(Field::Channels), native);
    }
    route.policy.downmix = Downmix {
        center: MixLevel::new(3.),
        surround: MixLevel::new(-3.),
        lfe: true,
        normalize: true,
    };
    assert_eq!(route.option(Field::Normalize), "yes");
    assert_eq!(
        route.option(Field::Mix),
        "center_mix_level=0.9988,surround_mix_level=0.5006,lfe_mix_level=0.7071"
    );
    assert!(route.matches(
        Field::Mix,
        &Value::Str(
            "lfe_mix_level=0.7071,center_mix_level=0.9988,surround_mix_level=0.5006".into()
        )
    ));
    route.policy.passthrough = Passthrough::All;
    assert_eq!(route.option(Field::Spdif), "ac3,eac3,dts,dts-hd,truehd");
}

#[test]
fn missing_driver_prevents_bitstream_enablement_and_wrong_layout_rejects_pcm() {
    let now = Instant::now();
    let mut output = output();
    let mut change = request(&output, 1);
    change.policy.passthrough = Passthrough::All;
    assert!(output.begin(change, now));
    assert_eq!(
        drive(&mut output, now, 2, false, |id, op, route| {
            assert_ne!(op, Operation::Set(Field::Spdif));
            if op == Operation::Read(Field::Driver) {
                return read_reply(id, Field::Driver, Value::Str("null".into()));
            }
            healthy(id, op, route)
        }),
        Progress::Wait
    );
    let mut surround = self::output();
    let mut change = request(&surround, 2);
    change.policy.channels = Channels::Surround51;
    assert!(surround.begin(change, now));
    assert_eq!(
        drive(&mut surround, now, 2, false, |id, op, route| {
            if op == Operation::Read(Field::Layout) {
                return read_reply(id, Field::Layout, Value::Str("6.0".into()));
            }
            healthy(id, op, route)
        }),
        Progress::Wait
    );
    assert_eq!(surround.snapshot().status, OutputStatus::Applying);
}

#[test]
fn reconfiguration_during_a_clock_read_requires_a_new_observation_batch() {
    let now = Instant::now();
    let mut output = output();
    assert!(output.begin(request(&output, 2), now));
    let mut old = 0;
    assert_eq!(
        drive(&mut output, now, 2, true, |id, op, route| {
            if old != 0 {
                assert_eq!(op, Operation::Read(Field::Normalize));
                return read_reply(old, Field::Clock, Value::Double(0.1));
            }
            if op == Operation::Read(Field::Clock) {
                old = id;
                return Event::AudioReconfig;
            }
            healthy(id, op, route)
        }),
        Progress::Wait
    );
    assert_ne!(old, 0);
    output.observe(
        &read_reply(old + 1, Field::Normalize, Value::Str("no".into())),
        now,
    );
    let mut read_driver = false;
    assert_eq!(
        drive(&mut output, now, 100, true, |id, op, route| {
            read_driver |= op == Operation::Read(Field::Driver);
            healthy(id, op, route)
        }),
        Progress::Applied
    );
    assert!(read_driver);
}

#[test]
fn restore_strips_passthrough_on_automatic_and_mutes_missing_named_device() {
    let client = super::super::open(0.into()).unwrap();
    let mut auto = AudioOutput::default();
    auto.restore(
        &client,
        crate::AudioRoute {
            device: None,
            policy: OutputPolicy {
                channels: Channels::Surround51,
                passthrough: Passthrough::All,
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert_eq!(auto.committed.policy.channels, Channels::Surround51);
    assert_eq!(auto.committed.policy.passthrough, Passthrough::Off);
    assert_eq!(client.get_property_string("audio-channels").unwrap(), "5.1");
    assert_eq!(client.get_property_string("audio-spdif").unwrap(), "");

    let client = super::super::open(0.into()).unwrap();
    let mut missing = AudioOutput::default();
    missing
        .restore(
            &client,
            crate::AudioRoute {
                device: Some([0xee; 32]),
                policy: OutputPolicy {
                    channels: Channels::Surround51,
                    passthrough: Passthrough::Ac3Dts,
                    ..Default::default()
                },
            },
        )
        .unwrap();
    assert!(missing.lost);
    assert_eq!(missing.snapshot().status, OutputStatus::Reselect);
    assert_eq!(missing.snapshot().policy.passthrough, Passthrough::Off);
    assert_eq!(client.get_property_string("mute").unwrap(), "yes");
    assert_eq!(client.get_property_string("audio-spdif").unwrap(), "");
}
