use super::*;
const MIN: Size = (430., 280.);
const DESK: Rect = Rect::new(240., 136., 960., 630.);
const WORK: Rect = Rect::new(0., 32., 1440., 838.);
fn resize(mode: Scale, source: Size, dpi: f32, work: Rect) -> Option<Rect> {
    target(
        mode,
        source,
        dpi,
        work,
        DESK,
        MIN,
        Surroundings {
            column: None,
            bars: 92.,
        },
    )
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
    let mut column = Width::new();
    column.set(320., column.seat([WORK.w, WORK.h]));
    let result = target(
        Scale::Fit,
        (7680., 4320.),
        2.,
        WORK,
        DESK,
        MIN,
        Surroundings {
            column: Some(&column),
            bars: 122.,
        },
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
fn physical_sizing_measures_the_column_at_the_destination() {
    let column = Width::new();
    let before = Rect::new(80., 60., 824., 540.);
    let squeezed = column.seat([before.w, before.h]);
    assert_eq!(squeezed.size, 344.);
    let frame = target(
        Scale::Actual,
        (1280., 720.),
        2.,
        WORK,
        before,
        MIN,
        Surroundings {
            column: Some(&column),
            bars: 92.,
        },
    )
    .unwrap();
    let after = column.seat([frame.w, frame.h]);
    assert_eq!(after.form, Form::Beside);
    assert_eq!(
        ((frame.w - after.size) * 2., (frame.h - 92.) * 2.),
        (1280., 720.)
    );
}

#[test]
fn fitting_a_tall_work_area_recomputes_the_height_below_the_movie() {
    let column = Width::new();
    let work = Rect::new(-750., 10., 750., 900.);
    let before = Rect::new(-700., 40., 560., 600.);
    let below = column.seat([before.w, before.h]);
    assert_eq!(below.form, Form::Below);
    let frame = target(
        Scale::Actual,
        (1280., 720.),
        2.,
        work,
        before,
        MIN,
        Surroundings {
            column: Some(&column),
            bars: 92.,
        },
    )
    .unwrap();
    let after = column.seat([frame.w, frame.h]);
    assert_eq!(after.form, Form::Below);
    let picture = (frame.w, frame.h - after.size - 92.);
    let actual = (picture.0 / 640.).min(picture.1 / 360.);
    assert!((actual - 1.).abs() < 0.001, "{picture:?}");
}

#[test]
fn scale_fits_the_room_that_rendering_actually_leaves_on_each_output() {
    let source = (2048., 1152.);
    for wanted in [320., 400., 960.] {
        let mut column = Width::new();
        column.set(wanted, column.seat([2000., 900.]));
        for width in [560., 799., 800., 824., 960., 1440., 2100.] {
            for height in [600., 900., 1500.] {
                let work = Rect::new(-width, 10., width, height);
                for bars in [0., 92., 120.] {
                    let visible = |frame: Rect| {
                        let size = [frame.w, frame.h];
                        let [w, h] = column.seat(size).remaining(size);
                        (w / source.0).min((h - bars) / source.1)
                    };
                    for dpi in [1., 1.25, 1.5, 2.] {
                        for (scale, factor) in [
                            (Scale::Half, 0.5 / dpi),
                            (Scale::Actual, 1. / dpi),
                            (Scale::OneAndHalf, 1.5 / dpi),
                            (Scale::Double, 2. / dpi),
                            (Scale::Fit, visible(work)),
                        ] {
                            let frame = target(
                                scale,
                                source,
                                dpi,
                                work,
                                DESK,
                                MIN,
                                Surroundings {
                                    column: Some(&column),
                                    bars,
                                },
                            )
                            .unwrap();
                            let expected = factor.min(visible(work));
                            assert!(frame.near(frame.constrain(work, MIN), 0.001));
                            assert!(
                                (visible(frame) - expected).abs() < 0.0001,
                                "{frame:?} on {work:?}, column={wanted}, bars={bars}, {scale:?}/{dpi}, expected {expected}, got {}",
                                visible(frame)
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn fitting_a_manual_resize_keeps_the_chosen_side_of_the_breakpoint() {
    let column = Width::new();
    for width in [560., 799., 800., 824.] {
        let before = Rect::new(200., 40., width, 600.);
        let after = target(
            Scale::Current,
            (1920., 1080.),
            1.,
            WORK,
            before,
            MIN,
            Surroundings {
                column: Some(&column),
                bars: 92.,
            },
        )
        .unwrap();
        assert!(after.w <= width + 0.001);
        assert_eq!(
            column.seat([width, before.h]).form,
            column.seat([after.w, after.h]).form
        );
    }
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
