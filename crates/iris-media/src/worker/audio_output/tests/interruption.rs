use super::*;

/// Hold the very last audio-pts reply until the backend has read the
/// proposed device and all format fields. None of them are durable yet.
fn pending_clock(output: &mut AudioOutput, now: Instant, serial: u64) -> u64 {
    let mut clock = None;
    assert_eq!(
        drive(output, now, serial, true, |id, op, target| {
            if op == Operation::Read(Field::Clock) {
                clock = Some(id);
                return read_reply(id - 1, Field::Clock, Value::Double(1.));
            }
            healthy(id, op, target)
        }),
        Progress::Wait
    );
    clock.unwrap()
}

#[test]
fn changes_after_a_read_revoke_the_format_and_any_in_flight_clock() {
    let now = Instant::now();
    for field in [
        Field::Driver,
        Field::Device,
        Field::Layout,
        Field::Format,
        Field::Rate,
    ] {
        for after_clock in [false, true] {
            let mut output = output();
            let request = request(&output, 1);
            assert!(output.begin(request, now));
            let clock = pending_clock(&mut output, now, 2);
            let final_reply = read_reply(clock, Field::Clock, Value::Double(1.25));
            let loss = Event::PropertyChange {
                id: 0x100,
                name: field.name().into(),
                value: Value::None,
            };
            if after_clock {
                output.observe(&final_reply, now);
                output.observe(&loss, now);
            } else {
                output.observe(&loss, now);
                output.observe(&final_reply, now);
            }
            let mut reads = Vec::new();
            assert_eq!(
                drive(&mut output, now, clock + 1, true, |id, operation, route| {
                    reads.push(operation);
                    if operation == Operation::Read(field) {
                        read_reply(id, field, Value::None)
                    } else {
                        healthy(id, operation, route)
                    }
                }),
                Progress::Wait,
                "field={field:?} after_clock={after_clock}"
            );
            assert!(reads.contains(&Operation::Read(field)));
            assert!(reads.iter().all(|op| matches!(op, Operation::Read(_))));
            assert_eq!(output.snapshot().status, OutputStatus::Applying);
            assert!(output.snapshot().actual.is_none());
            let later = now + Duration::from_millis(100);
            let next = pending_clock(&mut output, later, clock + 32);
            output.observe(&final_reply, later);
            assert_eq!(
                output.advance(next + 1, true, later, |_, _| panic!()),
                Progress::Wait
            );
            output.observe(&read_reply(next, Field::Clock, Value::Double(1.5)), later);
            assert_eq!(
                drive(&mut output, later, next + 1, true, healthy),
                Progress::Applied
            );
            assert_eq!(output.snapshot().selected, Some(request.device));
        }
    }
}

#[test]
fn removing_a_destination_while_writing_waits_for_its_own_reply_then_restores() {
    let mut output = output();
    let now = Instant::now();
    assert!(output.begin(request(&output, 1), now));
    assert_eq!(drive(&mut output, now, 2, true, healthy), Progress::Applied);
    let before = output.snapshot();
    let second = request(&output, 2);
    assert!(output.begin(second, now));
    assert_eq!(
        output.advance(32, true, now, |op, _| op == Operation::Set(Field::Device)),
        Progress::Sent
    );
    assert!(
        output
            .devices
            .replace([("wasapi/headset", "Same")].into_iter())
    );
    output.changed_list();
    output.observe(&Event::CommandReply { id: 31, error: 0 }, now);
    assert_eq!(
        output.advance(33, true, now, |_, _| panic!()),
        Progress::Wait
    );
    assert!(output.snapshot().menu().is_none());
    output.observe(&Event::CommandReply { id: 32, error: 0 }, now);
    assert_eq!(
        output.advance(33, true, now, |_, _| panic!()),
        Progress::Wait
    );
    assert_eq!(output.snapshot().status, OutputStatus::Restoring);
    let clock = pending_clock(&mut output, now, 33);
    assert_eq!(output.snapshot().status, OutputStatus::Restoring);
    output.observe(&read_reply(clock, Field::Clock, Value::Double(2.)), now);
    assert_eq!(
        drive(&mut output, now, clock + 1, true, healthy),
        Progress::Rejected
    );
    let restored = output.snapshot();
    assert_eq!(restored.status, OutputStatus::Ready);
    assert_eq!(restored.actual, before.actual);
    assert_eq!(restored.selected, Some(restored.devices[1].choice));
    assert_ne!(restored.selected, before.selected);
    assert!(!output.begin(second, now));
    assert!(!output.busy());
}

#[test]
fn normal_clock_ticks_do_not_starve_verification_and_null_revokes_a_live_route() {
    let now = Instant::now();
    let mut output = output();
    let selected = request(&output, 1);
    assert!(output.begin(selected, now));
    let clock = pending_clock(&mut output, now, 2);
    for name in ["time-pos", "audio-pts", "duration"] {
        output.observe(
            &Event::PropertyChange {
                id: 2,
                name: name.into(),
                value: Value::Double(1.5),
            },
            now,
        );
    }
    output.observe(&read_reply(clock, Field::Clock, Value::Double(1.5)), now);
    assert_eq!(
        output.advance(clock + 1, true, now, |_, _| panic!(
            "no repeated property query"
        )),
        Progress::Applied
    );
    assert_eq!(output.snapshot().selected, Some(selected.device));
    for driver in ["null", "pcm"] {
        output.observe(
            &Event::PropertyChange {
                id: 20,
                name: Field::Driver.name().into(),
                value: Value::Str(driver.into()),
            },
            now,
        );
        output.observe(
            &Event::PropertyChange {
                id: 2,
                name: "time-pos".into(),
                value: Value::Double(2.),
            },
            now,
        );
        let lost = output.snapshot();
        assert_eq!(lost.status, OutputStatus::Reselect);
        assert_eq!(lost.actual, None);
        assert_eq!(lost.selected, None);
        assert!(!output.begin_effects(selected.device, AudioEffects::default(), now));
    }
}
