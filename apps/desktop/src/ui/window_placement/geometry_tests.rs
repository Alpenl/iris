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
fn a_repeated_display_key_cannot_claim_the_first_screen() {
    for key in [[0; 16], [3; 16]] {
        let first = Screen::new(Some(key), MAIN.work);
        let other = Screen::new(Some(key), MAIN.work);
        for mode in [Mode::Fullscreen, Mode::Maximized] {
            let previous = saved(DESK, other, mode);
            let (index, restored) = restore(Some(previous), &[first, other], DEFAULT, MIN).unwrap();
            assert_eq!(index, 0);
            assert_eq!(restored.mode, Mode::Windowed);
            assert_eq!(restored.normal, DESK);
        }
    }
}

#[test]
fn a_nil_uuid_does_not_override_the_old_position_when_a_display_is_removed() {
    let main = Screen::new(Some([0; 16]), MAIN.work);
    let side = Screen::new(Some([0; 16]), SIDE.work);
    assert!(main.uuid.is_none() && side.uuid.is_none());
    let previous = saved(SIDE_NORMAL, side, Mode::Fullscreen);
    assert_eq!(
        restore(Some(previous), &[main, side], DEFAULT, MIN),
        Some((1, previous))
    );
    let (index, restored) = restore(Some(previous), &[main], DEFAULT, MIN).unwrap();
    assert_eq!(index, 0);
    assert_eq!(restored.mode, Mode::Windowed);
    assert_eq!(
        restored.normal,
        MAIN.work.centered((SIDE_NORMAL.w, SIDE_NORMAL.h))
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
fn closing_the_column_gives_back_exactly_what_opening_it_added() {
    let work = Rect::new(0., 0., 2000., 1000.);
    let start = Rect::new(500., 100., 800., 500.);
    let mut growth = Growth::default();
    let wide = growth.add(start, 1200., work);
    assert_eq!(wide, Rect::new(500., 100., 1200., 500.));
    assert_eq!(growth.without(wide), start);
    // Wherever the window was moved meanwhile, and only once.
    let moved = Rect::new(240., 150., 1200., 500.);
    assert_eq!(growth.take(moved), Some(Rect::new(240., 150., 800., 500.)));
    assert_eq!(growth.take(moved), None);
}

#[test]
fn a_window_grows_away_from_the_screen_edge_and_a_width_chosen_since_is_kept() {
    let work = Rect::new(0., 0., 1440., 900.);
    let start = Rect::new(600., 100., 800., 500.);
    let mut growth = Growth::default();
    let wide = growth.add(start, 1200., work);
    assert_eq!(wide, Rect::new(240., 100., 1200., 500.));
    let chosen = Rect::new(240., 100., 1000., 500.);
    assert_eq!(growth.without(chosen), chosen);
    assert_eq!(growth.take(chosen), None);
    // Iris fitting the window to another file is not such a choice.
    let wide = growth.add(start, 1200., work);
    let fitted = Rect::new(240., 100., 1300., 500.);
    growth.follow(wide, fitted, Some(&Width::new()));
    assert_eq!(growth.take(fitted).unwrap().w, 900.);
    // A screen without that much room gives what it has.
    let full = growth.add(start, 1700., work);
    assert_eq!(full, Rect::new(0., 100., 1440., 500.));
    assert_eq!(growth.take(full), Some(start));
}

#[test]
fn only_the_final_column_request_changes_the_normal_frame() {
    let mut growth = Growth::default();
    let column = Width::new();
    // Open then close before the queued resize is dispatched.
    assert_eq!(growth.column(DESK, MAIN.work, None), DESK);
    assert!(!growth.expanded());
    let expanded = growth.column(DESK, MAIN.work, Some(&column));
    assert_eq!(expanded.w, DESK.w + 400.);
    // A close then reopen before dispatch leaves the existing room alone.
    assert_eq!(growth.column(expanded, MAIN.work, Some(&column)), expanded);
    assert_eq!(growth.without(expanded), DESK);
    assert_eq!(growth.column(expanded, MAIN.work, None), DESK);
    assert!(!growth.expanded());
    // The user's own size still wins if it changed since opening.
    let mut chosen = growth.column(DESK, MAIN.work, Some(&column));
    chosen.w -= 120.;
    assert_eq!(growth.column(chosen, MAIN.work, None), chosen);
}

#[test]
fn a_scale_that_takes_over_a_queued_close_never_returns_the_width_twice() {
    let mut growth = Growth::default();
    let expanded = growth.column(DESK, MAIN.work, Some(&Width::new()));
    // The requested movie width happens to match the expanded frame.
    growth.follow(expanded, expanded, None);
    assert_eq!(growth.column(expanded, MAIN.work, None), expanded);
}

#[test]
fn fitting_an_expanded_column_on_a_smaller_screen_preserves_the_picture() {
    let wide = Rect::new(0., 0., 2200., 1000.);
    let mut growth = Growth::default();
    let expanded = growth.add(Rect::new(200., 80., 900., 620.), 1860., wide);
    let fitted = Rect::new(0., 32., 824., 580.);
    let mut column = Width::new();
    column.set(960., column.seat([expanded.w, expanded.h]));
    growth.follow(expanded, fitted, Some(&column));
    // At 824 points the column has yielded all but 344 to the picture.
    let back = growth.without(fitted);
    assert!(back.valid());
    assert_eq!(back.w, 480.);
    assert_eq!(growth.take(fitted), Some(back));
}
