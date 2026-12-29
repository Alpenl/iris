use super::*;
use Action::{Consent, Deliver, Sample};

fn open() -> Rehearsal {
    Rehearsal::open(Mode::Normal, true, || Some("memory".into())).unwrap()
}

fn configure(selected: [bool; 2]) -> Rehearsal {
    let mut trial = open();
    assert_eq!(
        trial.actions(),
        [Consent(Usage, true), Consent(Errors, true), Sample]
    );
    assert_eq!(
        trial.actions().map(Action::toggled),
        [Some(false), Some(false), None]
    );
    for (channel, enabled) in CHANNELS.into_iter().zip(selected) {
        if enabled {
            trial.perform(Consent(channel, true)).unwrap();
        }
    }
    trial
}

#[test]
fn selector_does_not_authorize_an_ordinary_launch_or_restricted_window() {
    for mode in [Mode::Normal, Mode::Private, Mode::Safe, Mode::Probe] {
        for fixture in [false, true] {
            if mode != Mode::Normal || !fixture {
                assert!(Rehearsal::open(mode, fixture, || panic!("read selector")).is_none());
            }
        }
    }
    for value in [None, Some(""), Some("1"), Some("Memory"), Some("memory ")] {
        assert!(Rehearsal::open(Mode::Normal, true, || value.map(Into::into)).is_none());
    }
}

#[test]
fn only_reviewed_synthetic_batches_can_reach_the_memory_receiver_once() {
    for selected in [[false, false], [false, true], [true, false], [true, true]] {
        let mut trial = configure(selected);
        assert_eq!(
            trial.actions().map(Action::toggled),
            [Some(selected[0]), Some(selected[1]), None]
        );
        assert_eq!(
            trial.actions().map(|a| a.label().0),
            [
                "feedback-usage",
                "feedback-automatic-errors",
                "feedback-sample"
            ]
        );
        assert!(trial.perform(Deliver).is_none());
        trial.perform(Sample).unwrap();
        let pending = trial
            .pending
            .each_ref()
            .map(|r| r.as_ref().map(|r| r.body.clone()));
        assert_eq!(pending.each_ref().map(Option::is_some), selected);
        assert_eq!(trial.received, [None, None]);
        assert!(
            trial
                .session
                .preview_local(|_| panic!("local count"))
                .is_none()
        );
        let shown = trial.document();
        for (channel, value) in CHANNELS.into_iter().zip(&pending) {
            if let Some(text) = value {
                assert!(receive(channel, text.as_bytes()));
                assert_eq!(shown.matches(text).count(), 1);
            }
        }
        assert!(!shown.contains("fixture") && !shown.contains("guest@"));
        if selected.contains(&true) {
            assert_eq!(trial.actions()[2].label().0, "feedback-deliver");
            assert!(trial.perform(Sample).is_none());
            trial.perform(Deliver).unwrap();
            assert_eq!(trial.received, pending);
        }
        assert!(trial.pending.iter().all(Option::is_none));
        assert!(trial.perform(Deliver).is_none());
        assert!(
            CHANNELS
                .into_iter()
                .all(|c| trial.session.preview(c, |_| panic!()).is_none())
        );
    }
}

#[test]
fn switching_off_destroys_only_that_review_and_cannot_backfill_on_reopening() {
    for (index, disabled) in CHANNELS.into_iter().enumerate() {
        let mut trial = configure([true; 2]);
        trial.perform(Sample).unwrap();
        let stale = trial.session.preview(disabled, |_| {}).unwrap();
        let removed = trial.pending[index].as_ref().unwrap().body.clone();
        let other = trial.pending[1 - index].as_ref().unwrap().body.clone();
        trial.perform(Consent(disabled, false)).unwrap();
        assert!(!trial.document().contains(&removed));
        assert!(trial.document().contains(&other));
        assert!(trial.pending[index].is_none());
        assert!(trial.session.preview(disabled, |_| panic!()).is_none());
        assert!(trial.perform(Consent(disabled, false)).is_none());
        trial.perform(Consent(disabled, true)).unwrap();
        assert!(!trial.document().contains(&removed));
        trial.perform(Deliver).unwrap();
        assert_eq!(trial.received[index], None);
        assert_eq!(trial.received[1 - index], Some(other));
        trial.perform(Sample).unwrap();
        assert_eq!(trial.received, [None, None]);
        assert!(
            trial
                .session
                .publish(stale, |_| panic!("backfilled"))
                .is_none()
        );
        trial.perform(Deliver).unwrap();
        trial.perform(Consent(disabled, false)).unwrap();
        assert!(!trial.document().contains(&removed));
    }
}

#[test]
fn two_pages_and_a_reopened_page_never_borrow_authority_or_pending_bytes() {
    let mut first = configure([true; 2]);
    let mut peer = open();
    first.perform(Sample).unwrap();
    let before = first.document();
    peer.perform(Sample).unwrap();
    assert_eq!(peer.document(), open().document());
    assert_eq!(first.document(), before);
    peer.perform(Consent(Errors, true)).unwrap();
    peer.perform(Sample).unwrap();
    let old = first.session.preview(Errors, |_| {}).unwrap();
    let still_live = first.session.preview(Usage, |_| {}).unwrap();
    assert!(peer.session.publish(old, |_| panic!("peer")).is_none());
    drop(first);
    let mut resumed = configure([true; 2]);
    assert_eq!(resumed.document(), open().document());
    resumed.perform(Sample).unwrap();
    assert!(
        resumed
            .session
            .publish(still_live, |_| panic!("closed"))
            .is_none()
    );
    peer.perform(Deliver).unwrap();
    assert_eq!(peer.received.each_ref().map(Option::is_some), [false, true]);
    assert_eq!(resumed.document(), before);
    resumed.perform(Deliver).unwrap();
}

#[test]
fn substituted_preview_or_foreign_ticket_cannot_claim_a_receipt() {
    let mut trial = configure([true, false]);
    trial.perform(Sample).unwrap();
    trial.pending[0].as_mut().unwrap().body.push(' ');
    assert!(trial.perform(Deliver).is_none());
    assert_eq!(trial.received, [None, None]);
    assert!(trial.session.preview(Usage, |_| panic!()).is_none());
    trial.perform(Sample).unwrap();
    let mut peer = configure([true, false]);
    peer.perform(Sample).unwrap();
    trial.pending[0] = peer.pending[0].take();
    assert!(trial.perform(Deliver).is_none());
    assert_eq!(trial.received, [None, None]);
}
