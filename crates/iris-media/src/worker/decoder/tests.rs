use super::*;
use Progress::{Applied, Rejected, Send, Wait};
use Request::{Read, Set};

fn video(surface: bool) -> Observed {
    let mut current = Observed {
        loaded: true,
        has_frame: true,
        decoder: Settings::new(surface),
        ..Observed::default()
    };
    current.state.can_step_frames = true;
    current.state.paused = true;
    for (key, value) in [("vid", "3"), (HWDEC, "no"), (ACTIVE, "no"), (FIELDS, "no")] {
        current.property(key, Value::Str(value.into()));
    }
    current.decoder.publish(&mut current.state, None);
    current
}

fn reply(id: u64, name: &str, value: &str) -> Event {
    Event::GetPropertyReply {
        id,
        error: 0,
        name: name.into(),
        value: Value::Str(value.into()),
    }
}

#[test]
fn auto_requires_an_acknowledged_policy_and_independent_decoder_readback() {
    for (surface, policy, active) in [
        (false, "auto-copy", "no"),
        (false, "auto-copy", "vaapi-copy"),
        (true, "videotoolbox", "videotoolbox"),
    ] {
        let mut c = video(surface);
        let now = Instant::now();
        let action = Action::Hwdec(Hwdec::AutoSafe);
        let mut change = Change::new(action, &c, now).unwrap();
        assert_eq!(change.poll(&mut c, now), Send(Set("hwdec", policy)));
        c.property(HWDEC, Value::Str(policy.into()));
        c.decoder.publish(&mut c.state, Some(change.action));
        assert_eq!(c.state.hwdec, Some(Hwdec::Off));
        assert_eq!(c.state.hwdec_active, None);
        change.observe(3, &Event::CommandReply { id: 2, error: 0 });
        assert_eq!(change.poll(&mut c, now), Wait);
        change.observe(3, &Event::CommandReply { id: 3, error: 0 });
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
    let mut c = video(false);
    let now = Instant::now();
    let mut change = Change::new(Action::Hwdec(Hwdec::AutoSafe), &c, now).unwrap();
    assert_eq!(change.poll(&mut c, now), Send(Set(HWDEC, "auto-copy")));
    change.observe(3, &Event::VideoReconfig);
    change.observe(3, &Event::CommandReply { id: 3, error: 0 });
    change.observe(3, &Event::Seek);
    c.property(HWDEC, Value::Str("auto-copy".into()));
    c.property(ACTIVE, Value::None);
    assert_eq!(change.poll(&mut c, now), Wait);
    change.observe(3, &Event::PlaybackRestart);
    assert_eq!(change.poll(&mut c, now), Send(Read(HWDEC)));
    change.observe(4, &reply(4, HWDEC, "auto-copy"));
    assert_eq!(change.poll(&mut c, now), Send(Read(ACTIVE)));
    change.observe(5, &reply(5, ACTIVE, "videotoolbox-copy"));
    // A new invalidation after the read, in the same event batch,
    // prevents that stale hardware result from ever reaching the user.
    change.observe(
        5,
        &Event::PropertyChange {
            id: 0x151,
            name: ACTIVE.into(),
            value: Value::None,
        },
    );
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
fn active_hardware_unavailable_and_late_reads_cannot_confirm_software_only() {
    let now = Instant::now();
    for name in ["videotoolbox", "unknown", "no"] {
        let mut c = video(true);
        let mut change = Change::new(Action::Hwdec(Hwdec::Off), &c, now).unwrap();
        assert_eq!(change.poll(&mut c, now), Send(Set(HWDEC, "no")));
        change.observe(4, &Event::CommandReply { id: 4, error: 0 });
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
    let mut current = video(true);
    current.property(HWDEC, Value::Str("videotoolbox".into()));
    current.property(ACTIVE, Value::Str("videotoolbox".into()));
    current.property("vid", Value::Str("3".into()));
    current.decoder.publish(&mut current.state, None);
    assert_eq!(current.state.hwdec_active, Some(true));
    current.property("vid", Value::Str("4".into()));
    current.decoder.publish(&mut current.state, None);
    assert_eq!(current.state.hwdec, Some(Hwdec::AutoSafe));
    assert_eq!(current.state.hwdec_active, None);
    current.property(ACTIVE, Value::Str("no".into()));
    current.decoder.publish(&mut current.state, None);
    assert_eq!(current.state.hwdec_active, Some(false));
    current.property("vid", Value::None);
    current.property("vid", Value::Str("3".into()));
    current.decoder.publish(&mut current.state, None);
    assert_eq!(current.state.hwdec_active, None);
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
    let now = Instant::now();
    assert!(Change::new(Action::Deinterlace(DeinterlaceMode::Auto), &c, now).is_none());
    let auto = Action::Hwdec(Hwdec::AutoSafe);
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
        change.observe(
            7,
            &Event::CommandReply {
                id: 7,
                error: if case == 0 { -1 } else { 0 },
            },
        );
        if case != 0 {
            assert_eq!(change.poll(&mut c, now), Send(Read("deinterlace")));
            c.property(FIELDS, Value::Str("auto".into()));
            let event = match case {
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
            change.observe(8, &event);
        }
        let when = if case == 5 {
            now + Duration::from_secs(3)
        } else {
            now
        };
        assert_eq!(change.poll(&mut c, when), Rejected);
    }
}

#[test]
fn reconfiguration_revokes_old_reads_without_replaying_the_write() {
    let mut c = video(false);
    let now = Instant::now();
    let mut change = Change::new(Action::Deinterlace(DeinterlaceMode::Yes), &c, now).unwrap();
    assert_eq!(change.poll(&mut c, now), Send(Set("deinterlace", "yes")));
    change.observe(4, &Event::CommandReply { id: 4, error: 0 });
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
