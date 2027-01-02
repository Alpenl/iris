use super::*;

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
            let req = request(&output, 1);
            assert!(output.begin(req, now));
            let clock = pending_clock(&mut output, now, 2);
            let final_reply = read_reply(clock, Field::Clock, Value::Double(1.25));
            let loss = prop_ev(0x100, field.name(), Value::None);
            if after_clock {
                output.observe(&final_reply, now);
                output.observe(&loss, now);
            } else {
                output.observe(&loss, now);
                output.observe(&final_reply, now);
            }
            let mut reads = Vec::new();
            assert_eq!(
                drive(&mut output, now, clock + 1, true, |id, op, route| {
                    reads.push(op);
                    if op == Operation::Read(field) {
                        read_reply(id, field, Value::None)
                    } else {
                        healthy(id, op, route)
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
            assert_eq!(output.snapshot().selected, Some(req.device));
        }
    }
}

#[test]
fn removing_a_destination_while_writing_waits_for_its_own_reply_then_restores() {
    let (mut output, now) = (output(), Instant::now());
    assert!(output.begin(request(&output, 1), now));
    assert_eq!(drive(&mut output, now, 2, true, healthy), Progress::Applied);
    let (before, second) = (output.snapshot(), request(&output, 2));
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
    assert_eq!(
        (restored.status, restored.actual),
        (OutputStatus::Ready, before.actual)
    );
    assert_eq!(restored.selected, Some(restored.devices[1].choice));
    assert_ne!(restored.selected, before.selected);
    assert!(!output.begin(second, now) && !output.busy());
}

#[test]
fn normal_clock_ticks_do_not_starve_verification_and_null_revokes_a_live_route() {
    let (now, mut output) = (Instant::now(), output());
    let selected = request(&output, 1);
    assert!(output.begin(selected, now));
    let clock = pending_clock(&mut output, now, 2);
    for name in ["time-pos", "audio-pts", "duration"] {
        output.observe(&prop_ev(2, name, Value::Double(1.5)), now);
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
            &prop_ev(20, Field::Driver.name(), Value::Str(driver.into())),
            now,
        );
        output.observe(&prop_ev(2, "time-pos", Value::Double(2.)), now);
        let lost = output.snapshot();
        assert_eq!(
            (lost.status, lost.actual, lost.selected),
            (OutputStatus::Reselect, None, None)
        );
        assert!(!output.begin_effects(selected.device, AudioEffects::default(), now));
    }
}

#[test]
fn ir050_route_rollback_tolerates_unrelated_hotplug_and_degrades_on_committed_loss() {
    let (mut out, now) = (output(), Instant::now());
    assert!(out.begin(request(&out, 1), now));
    assert_eq!(drive(&mut out, now, 2, true, healthy), Progress::Applied);
    let second = request(&out, 2);
    assert!(out.begin(second, now));
    assert_eq!(
        out.advance(20, true, now, |op, _| op == Operation::Set(Field::Device)),
        Progress::Sent
    );
    out.observe(&Event::CommandReply { id: 20, error: -1 }, now);
    assert_eq!(out.advance(21, true, now, |_, _| panic!()), Progress::Wait);
    assert_eq!(out.snapshot().status, OutputStatus::Restoring);
    // Unrelated USB device appears while restoring wasapi/headset: rollback must succeed to Ready.
    out.devices
        .replace([("wasapi/headset", "Headset"), ("wasapi/usb", "USB")].into_iter());
    out.changed_list();
    assert_eq!(drive(&mut out, now, 22, true, healthy), Progress::Rejected);
    assert_eq!(
        out.snapshot().status,
        OutputStatus::Ready,
        "IR-050: unrelated hotplug aborted route rollback into Reselect"
    );

    // Now test committed device vanishing mid-rollback: must still finish safe policy writes
    // and degrade gracefully to Reselect (Progress::Rejected, not Retire).
    let (mut out, now) = (output(), Instant::now());
    assert!(out.begin(request(&out, 1), now));
    assert_eq!(drive(&mut out, now, 2, true, healthy), Progress::Applied);
    let second = request(&out, 2);
    assert!(out.begin(second, now));
    assert_eq!(
        out.advance(20, true, now, |op, _| op == Operation::Set(Field::Device)),
        Progress::Sent
    );
    out.observe(&Event::CommandReply { id: 20, error: -1 }, now);
    assert_eq!(out.advance(21, true, now, |_, _| panic!()), Progress::Wait);
    assert_eq!(out.snapshot().status, OutputStatus::Restoring);
    out.devices.replace([("wasapi/other", "Other")].into_iter());
    out.changed_list();
    let mut writes = 0usize;
    let outcome = drive(&mut out, now, 22, true, |id, op, route| {
        if matches!(op, Operation::DisablePassthrough | Operation::Set(_)) {
            writes += 1;
        }
        healthy(id, op, route)
    });
    assert!(
        writes > 0,
        "rollback must finish safe policy writes before degrading"
    );
    assert_eq!(outcome, Progress::Rejected);
    assert_eq!(out.snapshot().status, OutputStatus::Reselect);
}
