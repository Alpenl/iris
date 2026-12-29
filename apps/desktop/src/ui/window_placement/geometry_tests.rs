use super::*;

const MAIN: Screen = Screen {
    uuid: Some([1; 16]),
    work: Rect::new(0., 32., 1440., 838.),
};
const SIDE: Screen = Screen {
    uuid: Some([2; 16]),
    work: Rect::new(-1920., -160., 1920., 1040.),
};
const MIN: Size = (430., 280.);
const DEFAULT: Size = (960., 630.);
const DESK: Rect = Rect::new(240., 136., 960., 630.);
const SIDE_NORMAL: Rect = Rect::new(-1800., -60., 1024., 768.);

fn saved(normal: Rect, screen: Screen, mode: Mode) -> Saved {
    Saved {
        normal,
        display: screen.uuid,
        mode,
    }
}

#[test]
fn disabled_restore_uses_visible_workspace_and_default_size() {
    assert_eq!(
        restore(None, &[MAIN, SIDE], DEFAULT, MIN),
        Some((0, saved(DESK, MAIN, Mode::Windowed)))
    );
    assert_eq!(restore(None, &[], DEFAULT, MIN), None);
}

#[test]
fn secondary_negative_desktop_and_local_coordinates_use_stable_identity() {
    let previous = saved(SIDE_NORMAL, SIDE, Mode::Maximized);
    assert_eq!(
        restore(Some(previous), &[MAIN, SIDE], DEFAULT, MIN),
        Some((1, previous))
    );
    // AppKit displays both use local (0,0) coordinates in GPUI.
    let mac = Screen {
        work: MAIN.work,
        ..SIDE
    };
    let previous = saved(DESK, mac, Mode::Fullscreen);
    assert_eq!(
        restore(Some(previous), &[MAIN, mac], DEFAULT, MIN),
        Some((1, previous))
    );
    let no_id = Saved {
        display: None,
        ..previous
    };
    let no_id = Saved {
        normal: SIDE_NORMAL,
        ..no_id
    };
    assert_eq!(
        restore(Some(no_id), &[MAIN, SIDE], DEFAULT, MIN).unwrap().0,
        1
    );
}

#[test]
fn unplugging_fullscreen_monitor_recenters_a_reachable_normal_window() {
    let previous = saved(SIDE_NORMAL, SIDE, Mode::Fullscreen);
    assert_eq!(
        restore(Some(previous), &[MAIN], DEFAULT, MIN),
        Some((
            0,
            saved(Rect::new(208., 67., 1024., 768.), MAIN, Mode::Windowed)
        ))
    );
    let stale = saved(Rect::new(10000., -4362., 960., 630.), MAIN, Mode::Windowed);
    assert_eq!(
        restore(Some(stale), &[MAIN], DEFAULT, MIN)
            .unwrap()
            .1
            .normal,
        DESK
    );
}

#[test]
fn a_sliver_on_the_primary_screen_does_not_identify_an_unplugged_fullscreen_display() {
    // A backend without stable IDs saved a window on the left display.
    // Only its rightmost 20 points still intersect the desktop after unplug.
    for mode in [Mode::Fullscreen, Mode::Maximized] {
        let saved_frame = Saved {
            normal: Rect::new(-940., 100., 960., 630.),
            display: None,
            mode,
        };
        assert_eq!(
            restore(Some(saved_frame), &[MAIN, SIDE], DEFAULT, MIN),
            Some((1, saved(Rect::new(-960., 100., 960., 630.), SIDE, mode)))
        );
        assert_eq!(
            restore(Some(saved_frame), &[MAIN], DEFAULT, MIN),
            Some((0, saved(DESK, MAIN, Mode::Windowed)))
        );
    }
}

#[test]
fn equal_local_bounds_are_not_evidence_of_a_specific_fullscreen_display() {
    let other = Screen {
        work: MAIN.work,
        ..SIDE
    };
    let anonymous = Saved {
        normal: DESK,
        display: None,
        mode: Mode::Fullscreen,
    };
    assert_eq!(
        restore(Some(anonymous), &[MAIN, other], DEFAULT, MIN),
        Some((0, saved(DESK, MAIN, Mode::Windowed)))
    );
    assert_eq!(
        restore(Some(anonymous), &[MAIN], DEFAULT, MIN),
        Some((0, saved(DESK, MAIN, Mode::Fullscreen)))
    );
}

#[test]
fn partially_visible_is_clamped_and_small_work_area_wins_over_minimum() {
    let raw = Rect::new(1210., -20., 720., 600.);
    assert_eq!(
        raw.constrain(MAIN.work, MIN),
        Rect::new(720., 32., 720., 600.)
    );
    let tiny = Rect::new(-130., 44., 300., 185.);
    assert_eq!(DESK.constrain(tiny, MIN), tiny);
    let moved = Screen {
        work: Rect::new(1440., 50., 1120., 950.),
        ..SIDE
    };
    let previous = saved(SIDE_NORMAL, SIDE, Mode::Windowed);
    let rect = restore(Some(previous), &[MAIN, moved], DEFAULT, MIN)
        .unwrap()
        .1
        .normal;
    assert_eq!(rect, Rect::new(1488., 141., 1024., 768.));
}

#[test]
fn invalid_bounds_or_absent_screen_do_not_reach_native_geometry() {
    for value in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN, f32::MAX] {
        let invalid = Rect::new(value, 0., 1024., 500.);
        assert!(!invalid.valid());
        let bad = Screen {
            work: invalid,
            ..MAIN
        };
        assert_eq!(restore(None, &[bad], DEFAULT, MIN), None);
        assert_eq!(restore(None, &[bad, SIDE], DEFAULT, MIN).unwrap().0, 1);
    }
    assert!(!Rect::new(0., 0., 0., 200.).valid());
}

#[test]
fn temporary_fullscreen_or_zoom_never_replaces_normal_restore_frame() {
    let mut bounds = Some(saved(DESK, MAIN, Mode::Windowed));
    record(&mut bounds, saved(SIDE.work, SIDE, Mode::Fullscreen));
    assert_eq!(bounds, Some(saved(DESK, MAIN, Mode::Fullscreen)));
    record(&mut bounds, saved(MAIN.work, MAIN, Mode::Maximized));
    assert_eq!(bounds, Some(saved(DESK, MAIN, Mode::Maximized)));
    record(&mut bounds, saved(SIDE_NORMAL, SIDE, Mode::Windowed));
    assert_eq!(bounds, Some(saved(SIDE_NORMAL, SIDE, Mode::Windowed)));
}
