use super::*;
use Progress::{Applied, Rejected, Send, Wait};
use Request::{Read, Set};

fn video(surface: bool) -> Observed {
    let mut c = Observed {
        loaded: true,
        has_frame: true,
        decoder: Settings::new(surface),
        ..Observed::default()
    };
    c.state.can_step_frames = true;
    c.state.paused = true;
    for (k, v) in [("vid", "3"), (HWDEC, "no"), (ACTIVE, "no"), (FIELDS, "no")] {
        c.property(k, Value::Str(v.into()));
    }
    c.decoder.publish(&mut c.state, None);
    c
}

fn reply(id: u64, name: &str, value: &str) -> Event {
    Event::GetPropertyReply {
        id,
        error: 0,
        name: name.into(),
        value: Value::Str(value.into()),
    }
}

fn cmd_ok(id: u64) -> Event {
    Event::CommandReply { id, error: 0 }
}

#[test]
fn auto_requires_an_acknowledged_policy_and_independent_decoder_readback() {
    for (surface, policy, active) in [
        (false, "auto-copy", "no"),
        (false, "auto-copy", "vaapi-copy"),
        (true, "videotoolbox", "videotoolbox"),
    ] {
        let (mut c, now) = (video(surface), Instant::now());
        let mut change = Change::new(Action::Hwdec(Hwdec::AutoSafe), &c, now).unwrap();
        assert_eq!(change.poll(&mut c, now), Send(Set("hwdec", policy)));
        c.property(HWDEC, Value::Str(policy.into()));
        c.decoder.publish(&mut c.state, Some(change.action));
        assert_eq!(c.state.hwdec, Some(Hwdec::Off));
        assert_eq!(c.state.hwdec_active, None);
        change.observe(3, &cmd_ok(2));
        assert_eq!(change.poll(&mut c, now), Wait);
        change.observe(3, &cmd_ok(3));
        assert_eq!(change.poll(&mut c, now), Send(Read("hwdec")));
        change.observe(4, &reply(4, "hwdec", policy));
        assert_eq!(change.poll(&mut c, now), Send(Read("hwdec-current")));
        change.observe(5, &reply(4, "hwdec-current", active));
        assert_eq!(change.poll(&mut c, now), Wait);
        change.observe(5, &reply(5, "hwdec-current", active));
        if active != "no" {
            assert_eq!(change.poll(&mut c, now), Wait);
        }
        c.property(ACTIVE, Value::Str(active.into()));
        assert_eq!(change.poll(&mut c, now), Applied);
        c.decoder.publish(&mut c.state, None);
        assert_eq!(c.state.hwdec, Some(Hwdec::AutoSafe));
        assert_eq!(c.state.hwdec_active, Some(active != "no"));
        assert!(c.state.paused);
    }
}

#[test]
fn paused_restart_uses_the_fresh_decoder_read_when_the_observer_stays_unavailable() {
    let (mut c, now) = (video(false), Instant::now());
    let mut change = Change::new(Action::Hwdec(Hwdec::AutoSafe), &c, now).unwrap();
    assert_eq!(change.poll(&mut c, now), Send(Set(HWDEC, "auto-copy")));
    change.observe(3, &Event::VideoReconfig);
    change.observe(3, &cmd_ok(3));
    change.observe(3, &Event::Seek);
    c.property(HWDEC, Value::Str("auto-copy".into()));
    c.property(ACTIVE, Value::None);
    assert_eq!(change.poll(&mut c, now), Wait);
    change.observe(3, &Event::PlaybackRestart);
    assert_eq!(change.poll(&mut c, now), Send(Read(HWDEC)));
    change.observe(4, &reply(4, HWDEC, "auto-copy"));
    assert_eq!(change.poll(&mut c, now), Send(Read(ACTIVE)));
    change.observe(5, &reply(5, ACTIVE, "videotoolbox-copy"));
    let lost = Event::PropertyChange {
        id: 0x151,
        name: ACTIVE.into(),
        value: Value::None,
    };
    change.observe(5, &lost);
    assert_eq!(change.poll(&mut c, now), Send(Read(HWDEC)));
    c.decoder.publish(&mut c.state, Some(change.action));
    assert_eq!(c.state.hwdec_active, None);
    change.observe(6, &reply(6, HWDEC, "auto-copy"));
    assert_eq!(change.poll(&mut c, now), Send(Read(ACTIVE)));
    change.observe(7, &reply(5, ACTIVE, "videotoolbox-copy"));
    assert_eq!(change.poll(&mut c, now), Wait);
    change.observe(7, &reply(7, ACTIVE, "no"));
    assert_eq!(change.poll(&mut c, now), Applied);
    c.decoder.publish(&mut c.state, None);
    assert_eq!(c.state.hwdec, Some(Hwdec::AutoSafe));
    assert_eq!(c.state.hwdec_active, Some(false));
}

#[test]
fn a_temporarily_missing_decoder_waits_for_reconfiguration_without_replaying_the_write() {
    let now = Instant::now();
    for resume in [
        Event::VideoReconfig,
        Event::PlaybackRestart,
        Event::PropertyChange {
            id: 0x151,
            name: ACTIVE.into(),
            value: Value::Str("no".into()),
        },
    ] {
        let mut current = video(false);
        let mut change = Change::new(Action::Hwdec(Hwdec::AutoSafe), &current, now).unwrap();
        assert_eq!(
            change.poll(&mut current, now),
            Send(Set(HWDEC, "auto-copy"))
        );
        current.property(HWDEC, Value::Str("auto-copy".into()));
        change.observe(3, &cmd_ok(3));
        assert_eq!(change.poll(&mut current, now), Send(Read(HWDEC)));
        change.observe(4, &reply(4, HWDEC, "auto-copy"));
        assert_eq!(change.poll(&mut current, now), Send(Read(ACTIVE)));
        change.observe(
            5,
            &Event::GetPropertyReply {
                id: 5,
                error: iris_mpv::PROPERTY_UNAVAILABLE,
                name: String::new(),
                value: Value::None,
            },
        );
        assert_eq!(change.poll(&mut current, now), Wait);
        change.observe(5, &reply(5, ACTIVE, "no"));
        assert_eq!(change.poll(&mut current, now), Wait);
        change.observe(5, &resume);
        assert_eq!(change.poll(&mut current, now), Send(Read(HWDEC)));
        change.observe(6, &reply(6, HWDEC, "auto-copy"));
        assert_eq!(change.poll(&mut current, now), Send(Read(ACTIVE)));
        change.observe(7, &reply(7, ACTIVE, "no"));
        assert_eq!(change.poll(&mut current, now), Applied);
    }
}

#[test]
fn decoder_read_errors_cannot_confirm_a_change_or_extend_the_deadline() {
    let now = Instant::now();
    for (error, expected) in [(iris_mpv::PROPERTY_UNAVAILABLE, Wait), (-1, Rejected)] {
        let mut current = video(true);
        let mut change = Change::new(Action::Hwdec(Hwdec::Off), &current, now).unwrap();
        assert_eq!(change.poll(&mut current, now), Send(Set(HWDEC, "no")));
        change.observe(1, &cmd_ok(1));
        assert_eq!(change.poll(&mut current, now), Send(Read(HWDEC)));
        change.observe(2, &reply(2, HWDEC, "no"));
        assert_eq!(change.poll(&mut current, now), Send(Read(ACTIVE)));
        change.observe(
            3,
            &Event::GetPropertyReply {
                id: 3,
                error,
                name: String::new(),
                value: Value::None,
            },
        );
        assert_eq!(change.poll(&mut current, now), expected);
        assert_eq!(
            change.poll(&mut current, now + Duration::from_secs(3)),
            Rejected
        );
    }
}

#[test]
fn active_hardware_unavailable_and_late_reads_cannot_confirm_software_only() {
    let now = Instant::now();
    for name in ["videotoolbox", "unknown", "no"] {
        let mut c = video(true);
        let mut change = Change::new(Action::Hwdec(Hwdec::Off), &c, now).unwrap();
        assert_eq!(change.poll(&mut c, now), Send(Set(HWDEC, "no")));
        change.observe(4, &cmd_ok(4));
        assert_eq!(change.poll(&mut c, now), Send(Read(HWDEC)));
        change.observe(5, &reply(5, HWDEC, "no"));
        assert_eq!(change.poll(&mut c, now), Send(Read(ACTIVE)));
        c.property(ACTIVE, Value::Str(name.into()));
        change.observe(6, &reply(6, ACTIVE, name));
        if name != "no" {
            assert_ne!(change.poll(&mut c, now), Applied);
        }
        assert_eq!(change.poll(&mut c, now + Duration::from_secs(3)), Rejected);
    }
}

#[test]
fn a_new_video_track_does_not_inherit_the_previous_decoder() {
    let mut c = video(true);
    for (k, v) in [
        (HWDEC, "videotoolbox"),
        (ACTIVE, "videotoolbox"),
        ("vid", "3"),
    ] {
        c.property(k, Value::Str(v.into()));
    }
    c.decoder.publish(&mut c.state, None);
    assert_eq!(c.state.hwdec_active, Some(true));
    c.property("vid", Value::Str("4".into()));
    c.decoder.publish(&mut c.state, None);
    assert_eq!(c.state.hwdec, Some(Hwdec::AutoSafe));
    assert_eq!(c.state.hwdec_active, None);
    c.property(ACTIVE, Value::Str("no".into()));
    c.decoder.publish(&mut c.state, None);
    assert_eq!(c.state.hwdec_active, Some(false));
    c.property("vid", Value::None);
    c.property("vid", Value::Str("3".into()));
    c.decoder.publish(&mut c.state, None);
    assert_eq!(c.state.hwdec_active, None);
}

#[test]
fn missing_or_unknown_decoder_values_do_not_invent_hardware() {
    let mut c = video(false);
    for value in [
        Value::None,
        Value::Str("auto".into()),
        Value::Str("mystery-copy".into()),
    ] {
        c.property(ACTIVE, value);
        c.decoder.publish(&mut c.state, None);
        assert_eq!(c.state.hwdec_active, None);
    }
    c.property(FIELDS, Value::None);
    let (now, auto) = (Instant::now(), Action::Hwdec(Hwdec::AutoSafe));
    assert!(Change::new(Action::Deinterlace(DeinterlaceMode::Auto), &c, now).is_none());
    assert!(Change::new(auto, &c, now).is_some());
    c.seeking = true;
    assert!(Change::new(auto, &c, now).is_none());
    c.seeking = false;
    c.cover = Some(true);
    assert!(Change::new(auto, &c, now).is_none());
    c.state.can_step_frames = false;
    c.decoder.publish(&mut c.state, None);
    assert_eq!(c.state.hwdec, None);
}

#[test]
fn native_denial_mismatch_track_change_and_timeout_cannot_confirm_a_request() {
    let now = Instant::now();
    for case in 0..6 {
        let mut c = video(false);
        let mut change = Change::new(Action::Deinterlace(DeinterlaceMode::Auto), &c, now).unwrap();
        assert_eq!(change.poll(&mut c, now), Send(Set("deinterlace", "auto")));
        let err = if case == 0 { -1 } else { 0 };
        change.observe(7, &Event::CommandReply { id: 7, error: err });
        if case != 0 {
            assert_eq!(change.poll(&mut c, now), Send(Read("deinterlace")));
            c.property(FIELDS, Value::Str("auto".into()));
            let ev = match case {
                1 => reply(8, "deinterlace", "yes"),
                2 => reply(8, "hwdec", "auto"),
                3 => Event::PropertyChange {
                    id: 14,
                    name: "vid".into(),
                    value: Value::Str("4".into()),
                },
                4 => Event::StartFile(8),
                _ => reply(8, "deinterlace", "auto"),
            };
            change.observe(8, &ev);
        }
        let when = now
            + if case == 5 {
                Duration::from_secs(3)
            } else {
                Duration::ZERO
            };
        assert_eq!(change.poll(&mut c, when), Rejected);
    }
}

#[test]
fn reconfiguration_revokes_old_reads_without_replaying_the_write() {
    let (mut c, now) = (video(false), Instant::now());
    let mut change = Change::new(Action::Deinterlace(DeinterlaceMode::Yes), &c, now).unwrap();
    assert_eq!(change.poll(&mut c, now), Send(Set("deinterlace", "yes")));
    change.observe(4, &cmd_ok(4));
    assert_eq!(change.poll(&mut c, now), Send(Read("deinterlace")));
    c.property(FIELDS, Value::Str("yes".into()));
    change.observe(5, &Event::Seek);
    change.observe(5, &reply(5, "deinterlace", "yes"));
    assert_eq!(change.poll(&mut c, now), Wait);
    change.observe(5, &Event::PlaybackRestart);
    assert_eq!(change.poll(&mut c, now), Send(Read("deinterlace")));
    change.observe(6, &reply(6, "deinterlace", "yes"));
    change.observe(6, &Event::VideoReconfig);
    assert_eq!(change.poll(&mut c, now), Send(Read("deinterlace")));
    change.observe(7, &reply(7, "deinterlace", "yes"));
    assert_eq!(change.poll(&mut c, now), Applied);
}
