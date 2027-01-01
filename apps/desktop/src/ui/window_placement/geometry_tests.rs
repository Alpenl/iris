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

#[test]
fn closing_panels_gives_back_exactly_what_opening_them_added() {
    let work = Rect::new(0., 0., 2000., 1000.);
    let start = Rect::new(500., 100., 800., 500.);
    let mut growth = Growth::default();
    let files = growth.add(0, false, start, 1100., work);
    assert_eq!(files, Rect::new(200., 100., 1100., 500.));
    let both = growth.add(1, true, files, 1500., work);
    assert_eq!(both, Rect::new(200., 100., 1500., 500.));
    assert_eq!(growth.without(both), start);
    // In any order, and wherever the window was moved meanwhile.
    let moved = Rect::new(240., 150., 1500., 500.);
    let notes = growth.take(0, moved).unwrap();
    assert_eq!(notes, Rect::new(540., 150., 1200., 500.));
    assert_eq!(
        growth.take(1, notes),
        Some(Rect::new(540., 150., 800., 500.))
    );
    assert_eq!(growth.take(1, start), None);
}

#[test]
fn the_picture_gets_its_width_back_once_the_screen_has_room() {
    let work = Rect::new(0., 0., 1470., 900.);
    let start = Rect::new(255., 100., 960., 600.);
    let mut growth = Growth::default();
    let files = growth.add(0, false, start, 1260., work);
    assert_eq!(files, Rect::new(0., 100., 1260., 600.));
    assert_eq!(growth.short(0), None);
    let both = growth.add(1, true, files, 1660., work);
    assert_eq!(both, Rect::new(0., 100., 1470., 600.));
    assert_eq!(growth.short(1), Some(190.));
    let left = growth.take(0, both).unwrap();
    let notes = growth.add(1, true, left, left.w + 190., work);
    assert_eq!(notes, Rect::new(110., 100., 1360., 600.));
    assert_eq!(growth.short(1), None);
    assert_eq!(growth.take(1, notes), Some(start));
}

#[test]
fn a_window_grows_away_from_the_screen_edge_and_a_width_chosen_since_is_kept() {
    let work = Rect::new(0., 0., 1440., 900.);
    let start = Rect::new(600., 100., 800., 500.);
    let mut growth = Growth::default();
    let wide = growth.add(1, true, start, 1200., work);
    assert_eq!(wide, Rect::new(240., 100., 1200., 500.));
    let chosen = Rect::new(240., 100., 1000., 500.);
    assert_eq!(growth.without(chosen), chosen);
    assert_eq!(growth.take(1, chosen), None);
    // Iris fitting the window to another file is not such a choice.
    let wide = growth.add(1, true, start, 1200., work);
    let fitted = Rect::new(240., 100., 1300., 500.);
    growth.follow(wide, fitted);
    assert_eq!(growth.take(1, fitted).unwrap().w, 900.);
}
