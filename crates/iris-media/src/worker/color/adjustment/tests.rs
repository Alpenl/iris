use super::*;

fn video() -> Observed {
    let mut current = Observed {
        loaded: true,
        has_frame: true,
        image: Some(false),
        cover: Some(false),
        ..Observed::default()
    };
    current.color.subscription = Some(7);
    current.adjustments.enabled = true;
    current.adjustments.observed = [Some(0); 4];
    current.state.can_step_frames = true;
    current.state.video_adjustments = current.observed_adjustments();
    current
}

fn target() -> VideoAdjustments {
    VideoAdjustments {
        revision: 7,
        brightness: 25,
        gamma: -12,
        ..VideoAdjustments::default()
    }
}

fn send(change: &mut Change, current: &Observed, now: Instant, request: Request) {
    assert_eq!(change.poll(current, now), Progress::Send(request));
    change.sent(request, true);
}

fn read(id: u64, i: usize, x: i8) -> Event {
    Event::GetPropertyReply {
        id,
        error: 0,
        name: NAMES[i].to_owned(),
        value: Value::Double(f64::from(x)),
    }
}

fn commit(change: &mut Change, current: &mut Observed, now: Instant, id: u64, i: usize, x: i8) {
    send(change, current, now, Request::Write(i, x));
    current.adjustments.observe(&Event::PropertyChange {
        id: FIRST + i as u64,
        name: NAMES[i].to_owned(),
        value: Value::Double(f64::from(x)),
    });
    change.observe(
        id,
        &Event::CommandReply {
            id: id - 1,
            error: 0,
        },
    );
    assert_eq!(change.poll(current, now), Progress::Wait);
    change.observe(id, &Event::CommandReply { id, error: 0 });
    send(change, current, now, Request::Read(i));
    change.observe(id + 1, &read(id, i, x));
    assert_eq!(change.poll(current, now), Progress::Wait);
    change.observe(id + 1, &read(id + 1, i, x));
}

#[test]
fn software_unavailable_values_and_expired_track_cannot_authorize_edits() {
    let mut v = video();
    let now = Instant::now();
    v.adjustments.enabled = false;
    assert!(v.observed_adjustments().is_none());
    assert!(Change::new(target(), &v, now).is_none());
    v.adjustments.enabled = true;
    for x in [f64::NAN, f64::INFINITY, 5.2, -101., 101.] {
        v.adjustments.observe(&Event::PropertyChange {
            id: FIRST,
            name: "brightness".into(),
            value: Value::Double(x),
        });
        assert!(v.observed_adjustments().is_none());
    }
    let mut v = video();
    let mut change = Change::new(target(), &v, now).unwrap();
    commit(&mut change, &mut v, now, 3, 0, 25);
    v.color.subscription = Some(8);
    assert_eq!(change.poll(&v, now), Progress::Reject);
    assert!(Change::new(target(), &v, now).is_none());
}

#[test]
fn replies_only_authorize_a_new_surface_after_all_fields_are_observed() {
    let mut v = video();
    let now = Instant::now();
    let mut change = Change::new(target(), &v, now).unwrap();
    commit(&mut change, &mut v, now, 2, 0, 25);
    assert!(!change.redraw());
    commit(&mut change, &mut v, now, 4, 3, -12);
    v.adjustments.observed[3] = None;
    assert_eq!(change.poll(&v, now), Progress::Wait);
    assert!(!change.redraw());
    v.adjustments.observed[3] = Some(-12);
    assert_eq!(change.poll(&v, now), Progress::Wait);
    assert!(change.redraw());
    assert!(change.presented(now));
    assert!(!change.presented(now + TIMEOUT));
    assert!(!change.restoring());
    assert_ne!(v.state.video_adjustments, Some(target()));
}

#[test]
fn a_partial_rejection_restores_the_earlier_values_and_still_rejects_the_edit() {
    let mut v = video();
    let now = Instant::now();
    let mut change = Change::new(target(), &v, now).unwrap();
    commit(&mut change, &mut v, now, 2, 0, 25);
    send(&mut change, &v, now, Request::Write(3, -12));
    change.observe(4, &Event::CommandReply { id: 4, error: -1 });
    commit(&mut change, &mut v, now, 5, 0, 0);
    commit(&mut change, &mut v, now, 7, 3, 0);
    assert_eq!(change.poll(&v, now), Progress::Wait);
    assert!(change.presented(now) && change.restoring());
    assert_eq!(v.observed_adjustments(), v.state.video_adjustments);
    assert_eq!(change.action(), Action::VideoAdjust(target()));
}

#[test]
fn a_timed_out_write_or_failed_restore_cannot_report_a_new_picture() {
    let v = video();
    let now = Instant::now();
    let mut change = Change::new(target(), &v, now).unwrap();
    send(&mut change, &v, now, Request::Write(0, 25));
    let later = now + TIMEOUT;
    send(&mut change, &v, later, Request::Write(0, 0));
    change.observe(4, &Event::CommandReply { id: 3, error: 0 });
    assert_eq!(change.poll(&v, later), Progress::Wait);
    change.observe(4, &Event::CommandReply { id: 4, error: 0 });
    send(&mut change, &v, later, Request::Read(0));
    change.observe(5, &read(5, 0, 25));
    assert_eq!(change.poll(&v, later), Progress::Unconfirmed);
    assert!(!change.presented(later));
}

#[test]
fn ending_a_movie_after_a_partial_write_restores_it_before_replay() {
    let mut v = video();
    let now = Instant::now();
    let mut change = Change::new(target(), &v, now).unwrap();
    commit(&mut change, &mut v, now, 2, 0, 25);
    v.state.ended = true;
    commit(&mut change, &mut v, now, 4, 0, 0);
    assert_eq!(change.poll(&v, now), Progress::Reject);
    v.state.ended = false;
    assert_eq!(v.observed_adjustments(), v.state.video_adjustments);
}

#[test]
fn hidden_output_never_completes_an_edit_and_a_bad_undo_still_restores_other_fields() {
    let mut v = video();
    let now = Instant::now();
    v.adjustments.set_visible(false);
    assert!(Change::new(target(), &v, now).is_none());
    v.adjustments.set_visible(true);
    let mut change = Change::new(target(), &v, now).unwrap();
    commit(&mut change, &mut v, now, 2, 0, 25);
    commit(&mut change, &mut v, now, 4, 3, -12);
    v.adjustments.set_visible(false);
    let undo = Request::Write(0, 0);
    assert_eq!(change.poll(&v, now), Progress::Send(undo));
    change.sent(undo, false);
    commit(&mut change, &mut v, now, 6, 3, 0);
    assert_eq!(change.poll(&v, now), Progress::Unconfirmed);
    assert!(!change.presented(now));
    assert_eq!(v.adjustments.observed[3], Some(0));
}
