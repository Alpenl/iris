use super::*;

fn slides() -> Sequence {
    Sequence::new([0, 1, 4, 8, 9], Span::All, 4, false).unwrap()
}

const FIVE: Duration = Duration::from_secs(5);

#[test]
fn span_is_in_the_visible_order_and_endpoints_must_be_granted_photos() {
    let span = Span::All.mark(7);
    assert_eq!(
        span.anchor(0),
        None,
        "an unfinished mark must not start a wider show"
    );
    assert_eq!(span.mark(7), Span::All);
    let selected = span.mark(2);
    assert_eq!(selected, Span::Range(2, 7));
    assert_eq!(selected.mark(3), Span::All);
    let mut show = Sequence::new([0, 7, 2, 5, 8], selected, 8, false).unwrap();
    assert_eq!(show.slot(), 2);
    assert_eq!(show.position(), (2, 3));
    assert!(show.choose(7));
    assert!(!show.choose(0));
    assert_eq!(show.slot(), 7);
    for expected in [2, 5, 7, 2] {
        show.step(true);
        assert_eq!(show.slot(), expected);
    }
    show.step(false);
    assert_eq!(show.slot(), 7);
    for order in [vec![], vec![2], vec![2, 5], vec![5, 7]] {
        assert!(Sequence::new(order, selected, 2, false).is_none());
    }
    assert!(Sequence::new([1, 7], Span::All, 2, false).is_none());
    assert!(Sequence::new([2, 7], span, 2, false).is_none());
}

#[test]
fn one_second_into_a_show_a_manual_step_waits_for_the_new_frame_then_five_more_seconds() {
    let start = Instant::now();
    let mut show = slides();
    assert_eq!(show.settle(true, start, FIVE), Outcome::Timed);
    let stale = show.alarm().unwrap();
    show.step(false);
    assert_eq!(show.slot(), 1);
    assert!(show.alarm().is_none());
    let ready = start + Duration::from_secs(9);
    assert_eq!(show.settle(true, ready, FIVE), Outcome::Timed);
    assert_eq!(show.settle(true, ready + FIVE, FIVE), Outcome::Ignored);
    assert!(!show.owns(&stale));
    let live = show.alarm().unwrap();
    assert_eq!(*live, ready + FIVE);
    show.step(true);
    assert!(!show.owns(&live));
    assert_eq!(show.slot(), 4);
}

#[test]
fn pause_keeps_the_remaining_time_and_same_deadline_has_a_different_owner() {
    let start = Instant::now();
    let mut show = slides();
    show.settle(true, start, FIVE);
    let alarm = show.alarm().unwrap();
    let second = start + Duration::from_secs(1);
    show.toggle(second);
    assert!(show.paused());
    assert!(!show.owns(&alarm));
    show.toggle(second);
    assert!(!show.paused());
    assert_eq!(*show.alarm().unwrap(), *alarm);
    assert!(!show.owns(&alarm));
    show.toggle(second);
    show.toggle(second + FIVE);
    assert_eq!(*show.alarm().unwrap(), start + FIVE * 2);
    show.reset_interval(second + FIVE, Duration::from_secs(3));
    assert_eq!(
        *show.alarm().unwrap(),
        second + FIVE + Duration::from_secs(3)
    );
}

#[test]
fn pause_during_loading_is_preserved_across_selection_and_interval_changes() {
    let now = Instant::now();
    let mut show = slides();
    show.toggle(now);
    show.step(true);
    assert!(show.paused());
    show.reset_interval(now, FIVE);
    assert!(show.alarm().is_none());
    show.settle(true, now, FIVE);
    assert!(show.alarm().is_none());
    show.reset_interval(now, FIVE * 2);
    show.toggle(now + FIVE);
    assert_eq!(*show.alarm().unwrap(), now + FIVE * 3);
}

#[test]
fn damaged_slides_advance_from_the_failed_slot_and_a_full_failed_round_stops() {
    let mut show = Sequence::new([2, 6, 9], Span::All, 2, false).unwrap();
    let now = Instant::now();
    assert_eq!(show.settle(false, now, FIVE), Outcome::Timed);
    assert_eq!(*show.alarm().unwrap(), now + FIVE);
    show.step(true);
    assert_eq!(show.slot(), 6);
    assert_eq!(show.settle(false, now, FIVE), Outcome::Timed);
    show.step(false);
    assert_eq!(show.settle(false, now, FIVE), Outcome::Timed);
    show.step(false);
    assert_eq!(show.settle(true, now, FIVE), Outcome::Timed);
    for expected in [2, 6] {
        show.step(true);
        assert_eq!(show.slot(), expected);
        assert_eq!(show.settle(false, now, FIVE), Outcome::Timed);
    }
    show.step(true);
    assert_eq!(show.slot(), 9);
    assert_eq!(show.settle(false, now, FIVE), Outcome::Exhausted);
    assert!(show.alarm().is_none());
}

#[test]
fn every_shuffle_round_visits_each_occurrence_once_without_rerolling_a_manual_step() {
    let mut show = Sequence::new(0..398, Span::Range(20, 380), 0, true).unwrap();
    assert_eq!(show.slot(), 20);
    assert!(show.shuffled());
    for _ in 0..20 {
        let mut seen = HashSet::new();
        for _ in 20..=380 {
            assert!((20..=380).contains(&show.slot()));
            assert!(seen.insert(show.slot()));
            let prior = show.slot();
            show.step(true);
            assert_ne!(show.slot(), prior);
        }
    }
    let here = show.slot();
    show.step(true);
    show.step(false);
    assert_eq!(show.slot(), here);
}

#[test]
fn starting_shuffle_after_a_manual_pick_keeps_the_chosen_occurrence() {
    let bounds = Span::Range(1, 6);
    let mut show = Sequence::new([1, 4, 6, 8], bounds, 4, true).unwrap();
    assert_eq!(show.slot(), 4);
    for _ in 0..8 {
        show.step(true);
        assert!(matches!(show.slot(), 1 | 4 | 6));
    }
    assert!(Sequence::new([4, 6, 8], bounds, 4, true).is_none());
    assert!(Sequence::new([1, 4, 8], bounds, 4, true).is_none());
}

#[test]
fn replacing_the_whole_show_revokes_even_the_same_slot_at_the_same_time() {
    let now = Instant::now();
    let mut show = slides();
    show.settle(true, now, FIVE);
    let abandoned = show.alarm().unwrap();
    drop(show);
    let mut fresh = slides();
    fresh.settle(true, now, FIVE);
    assert_eq!(fresh.slot(), 4);
    assert_eq!(*abandoned, *fresh.alarm().unwrap());
    assert!(!fresh.owns(&abandoned));
}
