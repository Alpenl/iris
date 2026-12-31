use super::{Control::*, *};

#[test]
fn keyboard_and_queued_activation_respect_the_latest_availability() {
    let mut sample = Sample::new(Appearance::default());
    assert_eq!(sample.key(Busy, "tab", false), Some(Key::Focus(Position)));
    assert_eq!(sample.key(Position, "tab", true), Some(Key::Focus(Busy)));
    assert!(!sample.activate(Submit));
    sample.activate(Granted);
    assert_eq!(sample.state(Submit).reason(), Some("需模拟账号"));
    sample.activate(Account);
    assert_eq!(sample.key(Busy, "tab", false), Some(Key::Focus(Submit)));
    for key in ["enter", "space"] {
        assert_eq!(sample.key(Submit, key, false), None);
    }
    assert!(sample.activate(Submit));
    sample.activate(Busy);
    assert!(!sample.activate(Submit));
    assert_eq!(sample.state(Submit).reason(), Some("处理中"));
    sample.activate(Busy);
    sample.activate(Granted);
    assert!(!sample.activate(Submit));
    assert_eq!(sample.submissions, 1);
}

#[test]
fn region_cycle_is_reversible_and_sliders_clamp_without_wraparound() {
    let mut sample = Sample::new(Appearance::default());
    let order = [Setting(AppearanceSetting::Theme), Width, Position];
    for i in 0..order.len() {
        assert_eq!(
            sample.key(order[i], "f6", false),
            Some(Key::Focus(order[(i + 1) % 3]))
        );
        assert_eq!(
            sample.key(order[i], "f6", true),
            Some(Key::Focus(order[(i + 2) % 3]))
        );
    }
    assert_eq!(sample.key(Position, "escape", false), Some(Key::Close));
    sample.set_seconds(f64::NAN);
    assert_eq!(sample.seconds, 75);
    sample.set_seconds(f64::MAX);
    assert_eq!(
        sample.key(Position, "right", false),
        Some(Key::Position(LENGTH))
    );
    sample.set_seconds(-42.);
    assert_eq!(sample.key(Position, "left", false), Some(Key::Position(0)));
    assert_eq!(
        sample.key(Position, "end", false),
        Some(Key::Position(LENGTH))
    );
    assert_eq!(sample.key(Width, "left", false), None);
    assert_eq!(sample.key(Reset, "tab", true), Some(Key::Focus(Mute)));
}

#[test]
fn the_matrix_preserves_local_state_identity_and_exactly_one_action_per_submission() {
    let mut sample = Sample::new(Appearance::new(Some("Menlo")));
    let ids = Control::all()
        .iter()
        .map(|control| control.id())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(ids.len(), Control::all().len());
    sample.activate(Granted);
    sample.activate(Account);
    sample.activate(Mute);
    let mut count = 0;
    for _ in 0..6 {
        for _ in 0..4 {
            for _ in 0..2 {
                for width in [824, 1280, 430] {
                    assert_eq!(sample.width(), width);
                    for floating in [false, true] {
                        assert_eq!(sample.floating, floating);
                        assert!(sample.activate(Submit));
                        count += 1;
                        assert_eq!(sample.submissions, count);
                        assert!(sample.muted && sample.account && sample.granted);
                        sample.activate(Floating);
                    }
                    sample.activate(Width);
                }
                sample.activate(Setting(AppearanceSetting::Language));
            }
            sample.activate(Setting(AppearanceSetting::Size));
        }
        sample.activate(Setting(AppearanceSetting::Theme));
    }
    assert_eq!(count, 288);
    assert!(sample.activate(Reset));
    assert_eq!(sample.submissions, 0);
    assert!(!sample.muted && !sample.account && !sample.granted);
    assert_eq!(sample.appearance, Appearance::new(Some("Menlo")));
}
