use super::*;
const MIN: Size = (430., 280.);
const DESK: Rect = Rect::new(240., 136., 960., 630.);
const WORK: Rect = Rect::new(0., 32., 1440., 838.);
fn resize(mode: Scale, source: Size, dpi: f32, work: Rect) -> Option<Rect> {
    target(mode, source, dpi, work, DESK, MIN, (0., 92.))
}

#[test]
fn source_pixels_not_texture_or_logical_points_control_the_viewport() {
    let large = Rect::new(-2500., -2500., 7500., 7500.);
    for dpi in [1., 1.25, 1.5, 2.] {
        for (mode, ratio) in [
            (Scale::Half, 0.5),
            (Scale::Actual, 1.),
            (Scale::OneAndHalf, 1.5),
            (Scale::Double, 2.),
        ] {
            let rect = resize(mode, (1920., 1080.), dpi, large).unwrap();
            assert!((rect.w * dpi - 1920. * ratio).abs() < 0.01);
            assert!(((rect.h - 92.) * dpi - 1080. * ratio).abs() < 0.01);
            assert_eq!(rect.center(), DESK.center());
        }
    }
}

#[test]
fn fit_accounts_for_title_dock_and_sidebar_and_preserves_video_aspect() {
    let result = target(
        Scale::Fit,
        (7680., 4320.),
        2.,
        WORK,
        DESK,
        MIN,
        (320., 122.),
    )
    .unwrap();
    assert_eq!(result, Rect::new(0., 75., 1440., 752.));
    let portrait = resize(Scale::Double, (1080., 1920.), 1., WORK).unwrap();
    assert_eq!(portrait.h, 838.);
    assert_eq!(portrait.y, 32.);
    assert_eq!(portrait.w, 430.);
    assert!(resize(Scale::Half, (32., 18.), 2., WORK).unwrap().w >= MIN.0);
    let adapted = resize(Scale::Current, (1920., 1080.), 1., WORK).unwrap();
    assert!((adapted.w / (adapted.h - 92.) - 16. / 9.).abs() < 0.001);
}

#[test]
fn corrupt_dimensions_and_unusable_work_area_disable_scaling() {
    for bad in [0., -1., f32::NAN, f32::INFINITY, f32::MAX] {
        assert_eq!(resize(Scale::Actual, (1280., 720.), bad, WORK), None);
        assert_eq!(resize(Scale::Actual, (bad, 720.), 1., WORK), None);
    }
    assert_eq!(
        resize(Scale::Fit, (1280., 720.), 1., Rect::new(0., 0., 200., 80.)),
        None
    );
}

#[test]
fn cycle_skips_duplicate_default_and_restores_custom_after_fullscreen() {
    let mut cycle = Cycle::default();
    assert_eq!(
        cycle.next(Mode::Windowed, DESK, DESK, WORK, MIN),
        Next::Fullscreen
    );
    let custom = Rect::new(20., 114., 760., 420.);
    assert_eq!(
        cycle.next(Mode::Windowed, custom, DESK, WORK, MIN),
        Next::Fullscreen
    );
    assert_eq!(
        cycle.next(Mode::Fullscreen, WORK, DESK, WORK, MIN),
        Next::Windowed(DESK)
    );
    assert_eq!(
        cycle.next(Mode::Windowed, DESK, DESK, WORK, MIN),
        Next::Windowed(custom)
    );
    assert_eq!(
        cycle.next(Mode::Maximized, WORK, DESK, WORK, MIN),
        Next::Fullscreen
    );
}

#[test]
fn a_saved_custom_size_is_revalidated_after_losing_the_left_display() {
    let mut cycle = Cycle::default();
    let left = Rect::new(-1920., -160., 1920., 1040.);
    let custom = Rect::new(-1800., 25., 1200., 710.);
    let default = left.centered((DESK.w, DESK.h));
    assert_eq!(
        cycle.next(Mode::Windowed, custom, default, left, MIN),
        Next::Fullscreen
    );
    assert_eq!(
        cycle.next(Mode::Fullscreen, left, DESK, WORK, MIN),
        Next::Windowed(DESK)
    );
    assert_eq!(
        cycle.next(Mode::Windowed, DESK, DESK, WORK, MIN),
        Next::Windowed(Rect::new(120., 96., 1200., 710.))
    );
    // A smaller work area can reduce both sizes to the same visible frame.
    // Do not cycle back to a duplicate or an off-screen rectangle.
    let small = Rect::new(20., 64., 400., 240.);
    assert_eq!(
        cycle.next(Mode::Windowed, small, small, small, MIN),
        Next::Fullscreen
    );
}

#[test]
fn transient_pin_never_becomes_the_permanent_user_preference() {
    assert!(!Pin::Never.wanted(true));
    assert!(Pin::Always.wanted(false));
    assert!(!Pin::WhilePlaying.wanted(false));
    assert!(Pin::WhilePlaying.wanted(true));
    assert_eq!(Pin::WhilePlaying.toggle(), Pin::Always);
    assert_eq!(Pin::Always.toggle(), Pin::Never);
    assert_eq!(Pin::Never.toggle(), Pin::Always);
}
