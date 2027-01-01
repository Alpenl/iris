use super::*;

fn episodes() -> Vec<Row> {
    (0..398)
        .map(|slot| Row {
            id: 10_000 + 3 * slot as u64,
            slot,
            photo: slot % 2 == 0,
            video: false,
        })
        .collect()
}

fn directory() -> Rows {
    let mut list = Rows::default();
    assert_eq!(list.replace(episodes(), Some(0), false, 0.), Some(0.));
    list
}

#[test]
fn photo_marks_project_existing_occurrences_without_changing_playback_or_losing_a_hidden_selection()
{
    let mut rows = directory();
    assert!(rows.select(14));
    let chosen = rows.selected().unwrap();
    let neighbor = rows.at(16).unwrap();
    let video = rows.at(15).unwrap();
    let other = rows.at(32).unwrap();
    let matching = HashSet::from([other.id, video.id, chosen.id, neighbor.id]);
    rows.filter_marked(&matching, 14. * 80.);
    assert_eq!(rows.selected(), Some(chosen));
    assert_eq!(rows.photo_count, 3);
    assert_eq!(rows.at(1), Some(neighbor));
    assert_eq!(rows.at(2), Some(other));
    assert_eq!(rows.target(), Some(0));
    let mut show = vec![32, 6, 14, 15, 16, 24];
    rows.retain_visible_photos(&mut show);
    assert_eq!(show, [32, 14, 16]);

    // Reject, undo, redo. A projection change must not turn the closest
    // remaining row into the user's explicit choice.
    rows.filter_marked(&HashSet::from([neighbor.id]), 0.);
    assert_eq!(rows.selected(), Some(neighbor));
    rows.filter_marked(&HashSet::new(), 0.);
    assert_eq!(rows.len(), 0);
    assert!(!rows.has_photos);
    assert!(rows.selected().is_none());
    assert_eq!(rows.navigate("down", 200.), None);
    assert!(!Pick::Enter.accepts(&Mount::default(), &rows, 0, chosen));
    assert_eq!(rows.strip_range(800.), 0..0);
    rows.filter_marked(&matching, 0.);
    assert_eq!(rows.selected(), Some(chosen));
    rows.filter_marked(&HashSet::from([neighbor.id]), 0.);
    assert!(rows.select(0));
    rows.filter_to(Filter::All, 0.);
    assert_eq!(rows.len(), 398);
    assert_eq!(rows.selected(), Some(neighbor));
    assert_eq!(rows.target(), Some(0));
}

#[test]
fn offscreen_nodes_cannot_select_or_open_but_an_immediate_end_enter_is_valid() {
    let mount = Mount::default();
    let mut rows = directory();
    let first = rows.at(0).unwrap();
    let last = rows.at(397).unwrap();
    let first_node = mount.option_node(0);
    let hidden = mount.option_node(397);
    mount.stage(0..12);
    assert!(Pick::Select(first_node).accepts(&mount, &rows, 0, first));
    assert!(!Pick::Select(first_node).opens());
    assert!(Pick::Click(first_node).opens());
    assert!(!Pick::Click(hidden).accepts(&mount, &rows, 397, last));
    assert!(!Pick::Enter.accepts(&mount, &rows, 397, last));
    assert_eq!(rows.navigate("end", 400.), Some(397));
    assert!(Pick::Enter.accepts(&mount, &rows, 397, last));
    assert!(Pick::Enter.opens());
    let last_node = mount.option_node(397);
    mount.stage(386..398);
    assert_ne!(last_node, hidden);
    assert!(!Pick::Click(hidden).accepts(&mount, &rows, 397, last));
    assert!(!Pick::Click(first_node).accepts(&mount, &rows, 0, first));
    assert!(!Pick::Select(first_node).accepts(&mount, &rows, 0, first));
    assert!(!Pick::Enter.accepts(&mount, &rows, 0, first));
    assert!(!Pick::Click(last_node).accepts(&mount, &rows, 397, first));
    assert!(Pick::Select(last_node).accepts(&mount, &rows, 397, last));
    assert_eq!(rows.target(), Some(0));
}

#[test]
fn returning_to_the_same_occurrence_never_revives_a_retired_action() {
    let rows = directory();
    let mount = Mount::default();
    let row = rows.at(2).unwrap();
    let node = mount.option_node(2);
    mount.stage(0..8);
    let old = Pick::Select(node);
    assert!(old.accepts(&mount, &rows, 2, row));
    for first in [1, 2, 0] {
        mount.stage(first..first + 8);
        assert_eq!(mount.option_node(2), node);
        assert!(old.accepts(&mount, &rows, 2, row));
    }
    mount.stage(390..398);
    assert!(!old.accepts(&mount, &rows, 2, row));
    let fresh = mount.option_node(2);
    mount.stage(0..8);
    assert!(!old.accepts(&mount, &rows, 2, row));
    assert!(!Pick::Click(node).accepts(&mount, &rows, 2, row));
    assert!(Pick::Select(fresh).accepts(&mount, &rows, 2, row));
    let filtered = Mount::default();
    assert_ne!(filtered.option_node(2), fresh);
    filtered.stage(0..8);
    assert!(!Pick::Click(fresh).accepts(&filtered, &rows, 2, row));
}

#[test]
fn a_frame_only_delivers_its_final_layout_and_retired_rows_are_not_actionable() {
    let list = Mount::default();
    assert!(!list.contains(0));
    assert!(list.stage(0..12));
    let queued = list.clone();
    assert!(queued.pending());
    for first in 1..=386 {
        assert!(!list.stage(first..first + 12));
    }
    assert!(!queued.contains(0));
    assert!(queued.contains(397));
    assert!(!queued.contains(398));
    assert_eq!(queued.layout(), 386..398);
    assert!(!queued.pending());
    assert!(list.contains(397));
    assert!(list.stage(0..0));
    assert!(!list.contains(397));
    let strip = Mount::default();
    assert!(!queued.same(&strip));
    assert!(strip.stage(173..184));
    assert_eq!(queued.layout(), 0..0);
    assert_eq!(strip.layout(), 173..184);
}

#[test]
fn strip_wheel_tracks_small_steps_on_the_dominant_axis_and_resets_on_reversal() {
    let mut wheel = Wheel::default();
    assert_eq!(wheel.step(1., -16.), 0);
    assert_eq!(wheel.step(-2., -20.), 1);
    assert_eq!(wheel.step(-35., 7.), 0);
    assert_eq!(wheel.step(36., 2.), -1);
    assert_eq!(wheel.step(-10., 0.), 0);
    assert_eq!(wheel.step(f32::NAN, -100.), 0);
    assert_eq!(wheel.step(-26., 0.), 0);
    assert_eq!(wheel.step(0., -10.), 0);
    assert_eq!(wheel.step(0., -26.), 1);
    assert_eq!(wheel.step(-f32::MAX, 0.), 11);
    assert_eq!(wheel.step(0., -36.), 1);
}

#[test]
fn compacting_keeps_the_same_item_and_inset_instead_of_jumping_down_the_list() {
    let mut list = directory();
    let y = 131. * 80. + 13.;
    assert_eq!((y / 40_f32).floor() as usize, 262);
    let top = list.toggle_density(y);
    assert_eq!(top, 131. * 40. + 13.);
    assert_eq!(list.toggle_density(top), y);
    assert_eq!(list.toggle_density(79.), 39.);
    assert_eq!(list.toggle_density(f32::NAN), 0.);
}

#[test]
fn mixed_filter_restores_both_viewports_and_does_not_commit_a_browse() {
    let mut list = directory();
    list.select(131);
    let y = 131. * 80. + 11.;
    assert_eq!(list.filter_to(Filter::Photos, y), 66. * 80. + 11.);
    assert_eq!(list.len(), 199);
    assert_eq!(list.selected().unwrap().slot, 132);
    let photos_y = 90. * 80. + 3.;
    assert_eq!(list.filter_to(Filter::All, photos_y), y);
    assert_eq!(list.selected().unwrap().slot, 131);
    assert_eq!(list.filter_to(Filter::Photos, y), photos_y);
    list.select(37);
    assert_eq!(list.filter_to(Filter::All, photos_y), y);
    assert_eq!(list.selected().unwrap().slot, 74);
    assert_eq!(list.target(), Some(0));
    assert!(!list.follow(Some(3)));
    assert_eq!(list.selected().unwrap().slot, 74);
    assert_eq!(list.target(), Some(3));
}

#[test]
fn reorder_duplicates_and_remove_anchor_across_a_single_source_refresh() {
    let mut list = directory();
    // Two positions may reference the same media. Only row identity matters.
    list.select(130);
    let previous = list.selected().unwrap().id;
    let mut next = episodes();
    next.swap(130, 394);
    next.insert(
        0,
        Row {
            id: 9,
            slot: 1010,
            photo: true,
            video: false,
        },
    );
    let offset = list.replace(next.clone(), None, true, 130. * 80. + 5.);
    assert_eq!(offset, Some(395. * 80. + 5.));
    assert_eq!(list.selected().unwrap().id, previous);
    assert!(!list.moved);
    next.remove(395);
    assert_eq!(list.replace(next, None, true, offset.unwrap()), offset);
    assert!(list.moved);
    assert_eq!(list.selected().unwrap().slot, 395);
    let mut invalid = episodes();
    invalid[3].id = invalid[5].id;
    assert_eq!(list.replace(invalid, None, true, 0.), None);
    assert_eq!(list.selected().unwrap().slot, 395);
    assert_eq!(list.replace(episodes(), Some(7), false, 0.), Some(7. * 80.));
    assert_eq!(list.selected().unwrap().slot, 7);
    assert!(!list.moved);
}

#[test]
fn pictures_and_videos_get_cover_rows_and_only_mixed_lists_offer_a_filter() {
    let mut list = directory();
    assert!(list.covers() && list.filterable());
    let y = 40. * 80. + 6.;
    let media = list.filter_to(Filter::Media, y);
    assert!(!list.covers() && list.filterable());
    assert_eq!((list.height(), media), (40., 20. * 40. + 6.));
    assert_eq!(list.filter_to(Filter::All, media), y);
    assert!(list.covers());

    let videos = episodes().into_iter().filter(|row| !row.photo).collect();
    list.replace(videos, None, false, 0.).unwrap();
    assert!(!list.covers() && !list.filterable());
    let mut clips: Vec<_> = episodes().into_iter().filter(|row| !row.photo).collect();
    clips[0].video = true;
    list.replace(clips, None, false, 0.).unwrap();
    assert!(list.covers() && !list.filterable() && !list.has_photos);
    let photos = episodes().into_iter().filter(|row| row.photo).collect();
    list.replace(photos, None, false, 0.).unwrap();
    assert!(list.covers() && !list.filterable());
}

#[test]
fn empty_filter_and_out_of_range_callbacks_do_not_open_another_item() {
    let mut list = directory();
    list.replace(vec![episodes()[2]], Some(2), false, 0.)
        .unwrap();
    assert_eq!(list.filter_to(Filter::Media, 0.), 0.);
    assert_eq!(list.len(), 0);
    assert_eq!(list.selected(), None);
    assert_eq!(list.at(0), None);
    assert!(!list.select(usize::MAX));
    assert_eq!(list.navigate("end", 200.), None);
    assert_eq!(list.filter_to(Filter::All, 0.), 0.);
    assert_eq!(list.selected().unwrap().slot, 2);
    assert!(!list.follow(Some(400)));
    assert_eq!(list.target(), None);
    assert_eq!(list.replace(Vec::new(), None, true, 100.), Some(0.));
    assert_eq!(list.selected(), None);
}

#[test]
fn keyboard_pages_beyond_the_virtual_window_and_does_not_wrap() {
    let mut list = directory();
    assert_eq!(list.navigate("up", 350.), Some(0));
    assert_eq!(list.navigate("pagedown", 350.), Some(3));
    assert_eq!(list.navigate("down", 350.), Some(4));
    assert_eq!(list.navigate("pageup", 12.), Some(3));
    assert_eq!(list.navigate("end", 350.), Some(397));
    assert_eq!(list.navigate("pagedown", f32::INFINITY), Some(397));
    assert_eq!(list.navigate("home", 350.), Some(0));
    assert_eq!(list.navigate("tab", 350.), None);
    assert_eq!(list.navigate("space", 350.), None);
    assert!(list.follow(Some(7)));
    assert_eq!(list.selected().unwrap().slot, 7);
    assert_eq!(list.filter_to(Filter::Media, 0.), 0.);
    assert_eq!(list.navigate("end", 400.), Some(198));
    assert_eq!(list.selected().unwrap().slot, 397);
}

#[test]
fn stale_controls_cannot_rebind_after_refilter_or_remount() {
    let mut ticket = Mount::default();
    let id1 = ticket.id();
    let old = ticket.clone();
    assert!(ticket.same(&old) && old.id() == id1);
    drop(old);
    ticket = Mount::default();
    let id2 = ticket.id();
    ticket = Mount::default();
    let id3 = ticket.id();
    assert!(id1 < id2 && id2 < id3);
}

#[test]
fn automatic_follow_can_cross_a_filtered_out_item_but_not_a_manual_selection() {
    let mut rows = directory();
    rows.filter_to(Filter::Photos, 0.);
    assert!(!rows.follow(Some(1)));
    assert_eq!(rows.selected().unwrap().slot, 0);
    assert!(rows.follow(Some(2)));
    assert_eq!(rows.selected().unwrap().slot, 2);
    rows.select(11);
    assert!(!rows.follow(Some(3)));
    assert!(!rows.follow(Some(4)));
    assert_eq!(rows.selected().unwrap().slot, 22);
}

#[test]
fn filmstrip_is_centered_on_a_stable_occurrence_and_never_materializes_the_directory() {
    let mut rows = directory();
    assert!(rows.has_photos);
    assert_eq!(rows.strip_range(1920.), 0..11);
    rows.select(199);
    assert_eq!(rows.strip_range(1920.), 194..205);
    assert_eq!(rows.strip_range(430.), 197..201);
    assert!(rows.strip_range(90.).is_empty());
    assert!(rows.strip_range(f32::INFINITY).is_empty());
    rows.navigate("end", 100.);
    assert_eq!(rows.strip_range(800.), 389..398);
    rows.filter_to(Filter::Media, 0.);
    assert!(!rows.has_photos);
    rows.filter_to(Filter::Photos, 0.);
    assert_eq!(rows.strip_range(800.), 190..199);
    assert_eq!(rows.selected().unwrap().slot, 396);
}

#[test]
fn scrollbar_grab_and_cancel_preserve_fractional_offsets_without_moving_selection() {
    let viewport = 310.;
    let content = 398. * 80.;
    assert!(Thumb::new(viewport, viewport, 0.).is_none());
    assert!(Thumb::new(12., content, 0.).is_none());
    assert!(Thumb::new(viewport, f32::INFINITY, 0.).is_none());
    let original = 83. * 80. + 0.75;
    let thumb = Thumb::new(viewport, content, original).unwrap();
    assert_eq!(thumb.size, 20.);
    let origin = 128.;
    let point = origin + thumb.start + 18.;
    let drag = thumb.grab(origin, point);
    assert!((drag.top(point) - original).abs() < 0.002);
    assert_eq!(drag.top(origin), 0.);
    assert_eq!(drag.top(origin + viewport), content - viewport);
    assert_eq!(drag.original, original);
    assert_eq!(drag.top(f32::NAN), original);
    let grab_track = thumb.grab(origin, origin + viewport / 2.);
    assert!((grab_track.top(origin + viewport / 2.) - (content - viewport) / 2.).abs() < 0.002);
}

#[test]
fn keyboard_selection_stays_in_the_visible_document() {
    assert_eq!(destination(0, 0, 40., 30., "end"), None);
    assert_eq!(destination(1, 398, 120., 30., "pagedown"), Some(4));
    assert_eq!(destination(4, 398, 120., 30., "pageup"), Some(1));
    assert_eq!(destination(1, 398, 120., 30., "end"), Some(397));
    assert_eq!(destination(397, 398, 120., 30., "down"), Some(397));
    assert_eq!(destination(397, 398, 120., 30., "home"), Some(0));
    assert_eq!(destination(0, 398, 120., 30., "enter"), None);
}

#[test]
fn a_recycled_option_must_be_rendered_again_before_any_activation() {
    let mount = Mount::default();
    mount.stage(0..3);
    let node = mount.option_node(1);
    assert!(mount.accepts_node(1, node));
    mount.stage(12..20);
    assert!(!mount.accepts_node(1, node));
    mount.stage(0..3);
    assert!(!mount.accepts_node(1, node));
    assert!(mount.0.nodes.borrow().is_empty());
    let replacement = mount.option_node(1);
    assert!(!mount.accepts_node(1, node));
    assert!(mount.accepts_node(1, replacement));
    assert!(!mount.accepts_node(2, replacement));
}

#[test]
fn text_search_filters_all_media_and_photos_and_composes_with_marks() {
    let mut rows = directory();
    let p0 = rows.at(0).unwrap(); // photo slot 0
    let m1 = rows.at(1).unwrap(); // media slot 1
    let p2 = rows.at(2).unwrap(); // photo slot 2
    let m3 = rows.at(3).unwrap(); // media slot 3
    let query = HashSet::from([p0.id, m1.id, p2.id]);

    // Filter::All must respect filter_query.
    rows.filter_query(Some(&query), 0.);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows.at(0), Some(p0));
    assert_eq!(rows.at(1), Some(m1));
    assert_eq!(rows.at(2), Some(p2));
    assert_eq!(rows.target_row(), Some(0));

    // Switching to Media preserves the text query and shows only matching media.
    rows.filter_to(Filter::Media, 0.);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows.at(0), Some(m1));
    assert_eq!(rows.target_row(), None);

    // Switching to Photos preserves the text query and shows only matching photos.
    rows.filter_to(Filter::Photos, 0.);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.at(0), Some(p0));
    assert_eq!(rows.at(1), Some(p2));
    assert_eq!(rows.target_row(), Some(0));

    // Combining photo marks with text search intersects both filters.
    let marks = HashSet::from([p2.id, m3.id]);
    rows.filter_marked(&marks, 0.);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows.at(0), Some(p2));

    // Clearing the text query keeps the photo marks filter active.
    rows.filter_query(None, 0.);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows.at(0), Some(p2));

    // Replacing rows resets both query and mark filters.
    rows.filter_to(Filter::All, 0.);
    rows.filter_query(Some(&query), 0.);
    assert_eq!(rows.len(), 3);
    rows.replace(episodes(), Some(2), false, 0.).unwrap();
    assert_eq!(rows.len(), 398);
    assert_eq!(rows.target_row(), Some(2));
}

#[test]
fn unicode_case_insensitive_search_active_filter_and_sparse_photo_retention() {
    let mut b = String::new();
    assert_eq!(lowercase_query("  Été_2026  "), "été_2026");
    for (name, raw_query, expected) in [
        ("Vacances_ÉTÉ_2026.JPG", "  Été_2026  ", true),
        ("Vacances_Hiver_2026.JPG", "  Été_2026  ", false),
        ("ωμέγα_raw.dng", "ΩΜΈΓΑ", true),
        ("МОСКВА_01.PNG", "москва", true),
        ("İstanbul_01.JPG", "i", true),
        ("İstanbul_01.JPG", "İstanbul_01.JPG", true),
        ("İstanbul_01.JPG", "İSTANBUL_01.JPG", true),
        ("Ⱥ_raw.dng", "ⱥ_RAW.DNG", true),
        ("IMG_0420.JPG", "İstanbul", false),
        ("Temp_300K.JPG", "300k", true),
        ("IMG_0420.JPG", "", true),
        ("ab", "abcd", false),
    ] {
        assert_eq!(
            contains_case_insensitive(name, &lowercase_query(raw_query), &mut b),
            expected
        );
    }

    let mut rows = directory();
    let r0 = rows.revision();
    assert!(!rows.has_active_filter());
    rows.filter_query_by(0., |row| row.slot < 10);
    let r1 = rows.revision();
    assert!(rows.has_active_filter() && rows.len() == 10 && r1 > r0);
    rows.filter_query_by(0., |row| (10..20).contains(&row.slot));
    assert!(rows.len() == 10 && rows.revision() > r1);
    rows.filter_query_by(0., |row| row.slot < 10);
    let mut dense_order = vec![12, 8, 4, 2, 0, 99];
    rows.retain_visible_photos(&mut dense_order);
    assert_eq!(dense_order, vec![8, 4, 2, 0]);
    rows.clear_query(0.);
    assert!(!rows.has_active_filter() && rows.len() == 398);

    // Sparse synthetic slots exercise the HashSet fallback in retain_visible_photos.
    let mk_row = |i, slot, photo, video| Row {
        id: i as u64 + 1,
        slot,
        photo,
        video,
    };
    let sparse: Vec<Row> = (0..6)
        .map(|i| mk_row(i, 100_000 + i * 10_000, i % 2 == 0, false))
        .collect();
    let mut sparse_rows = Rows::default();
    sparse_rows.replace(sparse, None, false, 0.).unwrap();
    let mut sparse_order = vec![140_000, 110_000, 100_000, 999_999];
    sparse_rows.retain_visible_photos(&mut sparse_order);
    assert_eq!(sparse_order, vec![140_000, 100_000]);
}

#[test]
fn benchmark_50k_gallery_search_projection_and_photo_retention() {
    use std::{ffi::OsStr, path::PathBuf, time::Instant};
    const N: usize = 50_000;
    let paths: Vec<PathBuf> = (0..N)
        .map(|i| {
            let name = if i % 125 == 42 {
                format!("Été_{i:05}_Keynote.WEBP")
            } else if i % 2 == 0 {
                format!("IMG_{i:05}_Sunset.JPG")
            } else {
                format!("Clip_{i:05}_Take.MP4")
            };
            PathBuf::from(format!("/Users/studio/Library/2026/{name}"))
        })
        .collect();
    let source: Vec<Row> = (0..N)
        .map(|i| Row {
            id: i as u64 + 1,
            slot: i,
            photo: i % 2 == 0,
            video: i % 2 == 1,
        })
        .collect();
    let order_tpl: Vec<usize> = (0..N).step_by(2).rev().collect();

    // BEFORE: per-row file_title String + to_lowercase String + HashSet<u64> + HashSet<usize>.
    let mut rows_before = Rows::default();
    rows_before
        .replace(source.clone(), Some(400), false, 0.)
        .unwrap();
    let t0 = Instant::now();
    let needle = "keynote".trim().to_lowercase();
    let matching: HashSet<u64> = source
        .iter()
        .filter(|r| {
            crate::startup::file_title(&paths[r.slot])
                .to_lowercase()
                .contains(&needle)
        })
        .map(|r| r.id)
        .collect();
    rows_before.filter_query(Some(&matching), 0.);
    let vis: HashSet<usize> = (0..rows_before.len())
        .filter_map(|idx| rows_before.at(idx).filter(|r| r.photo).map(|r| r.slot))
        .collect();
    let mut before_order = order_tpl.clone();
    before_order.retain(|slot| vis.contains(slot));
    let before = t0.elapsed();

    // AFTER: borrowed OsStr->str two-endpoint scan + word-level [u64] bitset projection & retention.
    let mut rows_after = Rows::default();
    rows_after.replace(source, Some(400), false, 0.).unwrap();
    let t1 = Instant::now();
    let (q, mut buf) = (lowercase_query("keynote"), String::new());
    rows_after.filter_query_by(0., |r| {
        paths[r.slot]
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|s| contains_case_insensitive(s, &q, &mut buf))
    });
    let mut after_order = order_tpl;
    rows_after.retain_visible_photos(&mut after_order);
    let after = t1.elapsed();

    assert_eq!((rows_before.len(), rows_after.len()), (400, 400));
    assert_eq!(before_order, after_order);
    let speedup = before.as_secs_f64() / after.as_secs_f64().max(1e-9);
    eprintln!(
        "[BENCH gallery 50k search+retain] BEFORE={before:?} AFTER={after:?} SPEEDUP={speedup:.1}x"
    );
}
