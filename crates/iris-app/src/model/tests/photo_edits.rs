use super::*;
use crate::{
    HostAnnotationCompletion, PendingHostAnnotation,
    PhotoHistoryAction::{Redo, Undo},
};
use crate::{PhotoColorFilter as Color, PhotoFilter, PhotoRatingFilter as Rating};
use iris_core::{catalog::LocalDirectory, library::entry_from_path, store::AnnotationSnapshot};

mod capture_sort;

type App = AppModel<MockAppSession>;

fn album(dir: &TempAppDir) -> App {
    let (mut app, _, _, video) = build_test_app_model(dir);
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.join(name));
    let current = MediaUri::Local(a.clone());
    std::fs::write(&a, b"unchanged").unwrap();
    app.playback.session_mut().kind = Some(Kind::Photo);
    app.playback.session_mut().local_path = Some(a.clone());
    app.playback.session_mut().loaded = true;
    app.catalog.set_local_directory(
        LocalDirectory {
            folder: Some(dir.path.clone()),
            entries: [a.clone(), b, c, video]
                .into_iter()
                .map(|path| entry_from_path(path).unwrap())
                .collect(),
            subfolders: vec![],
        },
        &app.plugins,
        Some(&current),
        Some(&a),
    );
    app
}

fn run(job: PendingHostAnnotation) -> (u64, Result<AnnotationSnapshot, ErrorCode>) {
    let job_id = job.job_id;
    let res = job
        .host_job
        .run(&job.target, &job.uri, job.edit.as_ref(), &job.cancel)
        .0;
    (job_id, res)
}

fn save(app: &mut App, edit: AnnotationEdit) -> HostAnnotationCompletion {
    let job = app.begin_host_annotation(Some(edit)).unwrap().unwrap();
    let (job_id, result) = run(job);
    let snapshot = result.unwrap();
    app.finish_host_annotation(job_id, true, Ok(snapshot))
}

fn rate(app: &mut App, rating: u8) -> HostAnnotationCompletion {
    save(app, AnnotationEdit::Rating { rating })
}

fn label(app: &mut App, color: Option<ColorLabel>) -> HostAnnotationCompletion {
    save(app, AnnotationEdit::Color { color })
}

fn reject(app: &mut App, rejected: bool) -> HostAnnotationCompletion {
    save(app, AnnotationEdit::Rejected { rejected })
}

fn replay(app: &mut App, action: crate::PhotoHistoryAction) {
    let job = app.begin_photo_history(action).unwrap().unwrap();
    let (job_id, result) = run(job);
    let snapshot = result.unwrap();
    let done = app.finish_host_annotation(job_id, true, Ok(snapshot));
    assert!(done.shared.is_some());
    assert!(done.advance.is_none());
}

fn destination(action: Option<StepAction>) -> Option<MediaUri> {
    action.map(|step| match step {
        StepAction::OpenMediaUri { uri, .. } => uri,
        other => panic!("expected a photo, got {other:?}"),
    })
}

#[test]
fn failed_selection_is_a_navigation_anchor_but_cannot_edit_the_previous_picture() {
    let dir = TempAppDir::new("photo-unreadable");
    let mut app = album(&dir);
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.join(name));
    let first = app.begin_local_open(Some(b.clone()));
    let failed = app.begin_local_open(Some(b.clone()));
    assert!(!app.playback.accept_prepared_load(first));
    assert!(app.playback.accept_prepared_load(failed));
    app.playback.on_media_open_failed(Instant::now());
    app.playback
        .remember_failed_photo(MediaUri::Local(b.clone()));

    assert_eq!(
        app.playback().photo_selection_uri(),
        Some(MediaUri::from(b.as_path()))
    );
    assert_eq!(app.selected_photo_index(), Some(1));
    assert_eq!(app.playback.view().current(), Some(a.as_path()));
    assert_eq!(
        destination(app.photo_step_target(-1)),
        Some(MediaUri::from(a.as_path()))
    );
    assert_eq!(
        destination(app.photo_step_target(1)),
        Some(MediaUri::from(c.as_path()))
    );
    assert!(app.photo_compare_target().is_none());
    assert!(app.toggle_current_favorite().is_none());
    assert!(!app.playback.can_rotate_or_flip());
    assert!(!app.playback.rotate_media(90, "Rotate").reset_image_view);
    assert_eq!(app.playback.flip_display_axis(true).flip_pan_axis, None);
    assert!(
        app.begin_host_annotation(Some(AnnotationEdit::Rating { rating: 5 }))
            .is_err()
    );
    assert!(!app.can_access_photo_annotations());

    app.begin_local_open(Some(c));
    assert_eq!(app.selected_photo_index(), Some(2));
    app.cancel_in_flight_media_loads();
    assert_eq!(app.selected_photo_index(), Some(1));
    app.playback.commit_media_open_generation();
    assert!(app.playback.failed_photo().is_none());
    assert_eq!(
        app.playback().photo_selection_uri(),
        Some(MediaUri::from(a.as_path()))
    );
    assert!(app.can_access_photo_annotations());
}

#[test]
fn mixed_media_navigation_uses_the_failed_selection_and_pending_load_before_the_displayed_photo() {
    let dir = TempAppDir::new("photo-unreadable-navigation");
    let mut app = album(&dir);
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.join(name));
    for (path, kind) in [
        (a.clone(), Kind::Photo),
        (b.clone(), Kind::Photo),
        (c.clone(), Kind::Photo),
        (dir.join("d.mp4"), Kind::Video),
    ] {
        assert!(app.push_queue_item(QueueItem::new(MediaUri::Local(path), "item", kind)));
    }
    app.playback
        .remember_failed_photo(MediaUri::Local(b.clone()));
    assert!(app.photo_queue_active());
    assert_eq!(app.playback.view().current(), Some(a.as_path()));
    assert!(app.can_step_media(1));
    assert_eq!(
        destination(Some(app.step_media(1, false, Instant::now()))),
        Some(MediaUri::Local(c.clone()))
    );
    app.begin_local_open(Some(c));
    assert_eq!(
        destination(Some(app.step_media(-1, false, Instant::now()))),
        Some(MediaUri::Local(b))
    );
}

#[test]
fn photo_history_keeps_the_original_uri_and_only_committed_changes() {
    let dir = TempAppDir::new("photo-history");
    let mut app = album(&dir);
    let a = MediaUri::Local(dir.join("a.jpg"));
    let b = MediaUri::Local(dir.join("b.jpg"));
    assert!(!app.photo_auto_advance());
    assert!(rate(&mut app, 4).advance.is_none());
    rate(&mut app, 4); // a no-op has no history entry
    label(&mut app, Some(ColorLabel::Green));
    app.playback.session_mut().local_path = Some(dir.join("b.jpg"));
    app.rebuild_directory_rows();
    app.set_photo_auto_advance(true);
    replay(&mut app, Undo);
    let mark = app.catalog.store().annotations(&a).unwrap();
    assert_eq!((mark.rating, mark.color), (4, None));
    replay(&mut app, Undo);
    assert!(!app.can_replay_photo_edit(Undo));
    assert!(app.catalog.store().annotations(&a).is_none());
    replay(&mut app, Redo);
    assert!(app.can_replay_photo_edit(Redo));
    let job = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 5 }))
        .unwrap()
        .unwrap();
    assert!(app.begin_photo_history(Redo).unwrap().is_none());
    job.cancel.cancel();
    let (job_id, result) = run(job);
    assert!(
        app.finish_host_annotation(job_id, true, result)
            .advance
            .is_none()
    );
    assert!(app.can_replay_photo_edit(Redo));
    replay(&mut app, Redo);
    let mark = app.catalog.store().annotations(&a).unwrap();
    assert_eq!((mark.rating, mark.color), (4, Some(ColorLabel::Green)));
    assert!(app.catalog.store().annotations(&b).is_none());
    replay(&mut app, Undo);
    label(&mut app, Some(ColorLabel::Blue));
    assert!(!app.can_replay_photo_edit(Redo));
    assert_eq!(std::fs::read(dir.join("a.jpg")).unwrap(), b"unchanged");
}

#[test]
fn photo_auto_advance_requires_success_and_the_same_selection_generation() {
    let dir = TempAppDir::new("photo-auto");
    let mut app = album(&dir);
    app.set_photo_auto_advance(true);
    assert_eq!(
        destination(rate(&mut app, 5).advance),
        Some(MediaUri::Local(dir.join("b.jpg")))
    );
    assert!(label(&mut app, Some(ColorLabel::Red)).advance.is_none());
    assert!(rate(&mut app, 0).advance.is_none());
    let job = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 2 }))
        .unwrap()
        .unwrap();
    app.begin_local_open(Some(dir.join("b.jpg")));
    app.cancel_in_flight_media_loads();
    let (job_id, result) = run(job);
    let snapshot = result.unwrap();
    assert!(
        app.finish_host_annotation(job_id, true, Ok(snapshot))
            .advance
            .is_none()
    );
    let job = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 3 }))
        .unwrap()
        .unwrap();
    std::fs::write(dir.join("store/annotations.json"), b"bad input").unwrap();
    let (job_id, error) = run(job);
    assert!(error.is_err());
    let failed = app.finish_host_annotation(job_id, true, error);
    assert!(failed.advance.is_none() && failed.shared.is_none());
    assert_eq!(
        std::fs::read(dir.join("store/annotations.json")).unwrap(),
        b"bad input"
    );
}

#[test]
fn rating_receipt_after_opening_another_photo_saves_and_undoes_only_the_original() {
    let dir = TempAppDir::new("rating-after-open");
    let mut app = album(&dir);
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| MediaUri::Local(dir.join(name)));
    app.set_photo_auto_advance(true);
    let job = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 4 }))
        .unwrap()
        .unwrap();
    let load = app.begin_local_open(Some(dir.join("c.jpg")));
    assert!(app.playback.accept_prepared_load(load));
    show(&mut app, &dir.join("c.jpg"));
    app.finish_media_open();

    let (id, result) = run(job);
    let receipt = app.finish_host_annotation(id, true, Ok(result.unwrap()));
    assert!(receipt.shared.is_some() && receipt.advance.is_none());
    let disk = Store::load_from_dir(&dir.join("store"));
    assert_eq!(disk.annotations(&a).unwrap().rating, 4);
    assert!(disk.annotations(&b).is_none() && disk.annotations(&c).is_none());
    replay(&mut app, Undo);
    assert!(
        Store::load_from_dir(&dir.join("store"))
            .annotations(&a)
            .is_none()
    );
    assert_eq!(app.playback.session().current_media_uri(), Some(c));

    show(&mut app, &dir.join("a.jpg"));
    assert_eq!(destination(rate(&mut app, 5).advance), Some(b));
}

#[test]
fn annotation_io_failure_blocks_until_disk_refresh_repairs_the_file() {
    let dir = TempAppDir::new("annotation-io-failure");
    let mut app = album(&dir);
    rate(&mut app, 2);
    let path = dir.join("store/annotations.json");
    let valid = std::fs::read(&path).unwrap();

    let job = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 3 }))
        .unwrap()
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let (job_id, error) = run(job);
    assert!(matches!(&error, Err(ErrorCode::IoError)));
    app.finish_host_annotation(job_id, true, error);
    assert!(!app.catalog.store().annotations_available());
    assert!(
        app.begin_host_annotation(Some(AnnotationEdit::Rating { rating: 4 }))
            .is_err()
    );

    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, &valid).unwrap();
    app.refresh_shared_stores();
    assert!(app.catalog.store().annotations_available());

    // A file can become malformed after startup too. The transaction must
    // classify the disk read failure as I/O and fence the in-memory snapshot.
    let job = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 4 }))
        .unwrap()
        .unwrap();
    std::fs::write(&path, b"broken").unwrap();
    let (job_id, error) = run(job);
    assert!(matches!(&error, Err(ErrorCode::IoError)));
    app.finish_host_annotation(job_id, true, error);
    assert!(!app.catalog.store().annotations_available());

    std::fs::write(&path, valid).unwrap();
    app.refresh_shared_stores();
    assert!(app.catalog.store().annotations_available());
}

#[test]
fn photo_auto_advance_cannot_retarget_a_slow_save_to_a_new_selection() {
    for changed in ["search", "category", "sort", "queue", "peer"] {
        let dir = TempAppDir::new("photo-auto-retarget");
        let mut app = album(&dir);
        if changed == "queue" {
            for name in ["a.jpg", "b.jpg", "c.jpg"] {
                let item = QueueItem::new(MediaUri::Local(dir.join(name)), name, Kind::Photo);
                assert!(app.push_queue_item(item));
            }
            app.set_queue_order(QueueOrder::Sequential);
        }
        filter(&mut app, Rating::Unrated, Color::Any);
        app.set_photo_auto_advance(true);
        assert_eq!(
            destination(app.photo_step_target(1)),
            Some(MediaUri::Local(dir.join("b.jpg")))
        );
        let job = app
            .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 4 }))
            .unwrap()
            .unwrap();
        match changed {
            "search" => app.set_search_query("c.jpg".into()),
            "category" => app.set_filter(iris_core::catalog::MediaFilter::Photo),
            "sort" => {
                app.cycle_sort();
            }
            "queue" => assert!(app.move_queue_item(2, 1)),
            "peer" => {
                let mut peer = album(&dir);
                show(&mut peer, &dir.join("b.jpg"));
                assert!(app.accept_shared_photo_annotations(rate(&mut peer, 3).shared.unwrap()));
            }
            _ => unreachable!(),
        }
        let (job_id, result) = run(job);
        let done = app.finish_host_annotation(job_id, true, result);
        assert!(done.advance.is_none(), "{changed}");
        assert!(done.shared.is_some() && app.can_replay_photo_edit(Undo));
        let a = MediaUri::Local(dir.join("a.jpg"));
        assert_eq!(app.catalog.store().annotations(&a).unwrap().rating, 4);
    }
}

#[test]
fn photo_history_does_not_reappear_after_an_in_flight_privacy_transition() {
    let dir = TempAppDir::new("photo-private-history");
    let mut app = album(&dir);
    let peer = rate(&mut app, 1).shared.unwrap();
    app.set_photo_auto_advance(true);
    let job = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 4 }))
        .unwrap()
        .unwrap();
    let (job_id, result) = run(job);
    let already_published = result.unwrap();
    app.set_privacy_mode(true);
    assert!(!app.accept_shared_photo_annotations(peer));
    assert!(app.begin_photo_history(Undo).unwrap().is_none());
    app.set_privacy_mode(false);
    let done = app.finish_host_annotation(job_id, true, Ok(already_published));
    assert!(done.shared.is_none() && done.advance.is_none());
    assert!(!app.photo_auto_advance());
    assert!(!app.can_replay_photo_edit(Undo));
    assert!(!app.can_replay_photo_edit(Redo));
    assert_eq!(
        app.catalog
            .store()
            .annotations(&MediaUri::Local(dir.join("a.jpg")))
            .unwrap()
            .rating,
        1
    );
}

#[test]
fn photo_history_keeps_both_sides_of_a_conflicting_rating_and_rejects_busy_edits() {
    let dir = TempAppDir::new("photo-mixed-conflict");
    let mut app = album(&dir);
    let a = MediaUri::Local(dir.join("a.jpg"));
    label(&mut app, Some(ColorLabel::Red));
    let job = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 4 }))
        .unwrap()
        .unwrap();
    assert!(
        app.begin_host_annotation(Some(AnnotationEdit::Color {
            color: Some(ColorLabel::Green)
        }))
        .is_err()
    );
    assert!(app.begin_photo_history(Undo).unwrap().is_none());
    let (job_id, result) = run(job);
    assert!(
        app.finish_host_annotation(job_id, true, result)
            .shared
            .is_some()
    );
    let mark = app.catalog.store().annotations(&a).unwrap();
    assert_eq!((mark.rating, mark.color), (4, Some(ColorLabel::Red)));
    label(&mut app, Some(ColorLabel::Blue));
    replay(&mut app, Undo);

    let mut peer = album(&dir);
    let newer = rate(&mut peer, 2).shared.unwrap();
    let job = app.begin_photo_history(Undo).unwrap().unwrap();
    let (job_id, conflict) = run(job);
    assert!(matches!(conflict, Err(ErrorCode::StaleHandle)));
    assert!(app.finish_host_annotation(job_id, true, conflict).refresh);
    assert!(app.accept_shared_photo_annotations(newer));
    assert!(app.can_replay_photo_edit(Undo) && app.can_replay_photo_edit(Redo));
    replay(&mut app, Undo);
    let mark = app.catalog.store().annotations(&a).unwrap();
    assert_eq!((mark.rating, mark.color), (2, None));
    assert!(!app.can_replay_photo_edit(Undo));
    replay(&mut app, Redo);
    replay(&mut app, Redo);
    let mark = app.catalog.store().annotations(&a).unwrap();
    assert_eq!((mark.rating, mark.color), (2, Some(ColorLabel::Blue)));
    assert!(!app.can_replay_photo_edit(Redo));
}

#[test]
fn two_windows_share_marks_but_conflicts_never_overwrite_or_copy_history() {
    let dir = TempAppDir::new("photo-two-windows");
    let mut app = album(&dir);
    let mut peer = album(&dir);
    let original = rate(&mut app, 3).shared.unwrap();
    let other = TempAppDir::new("photo-other-profile");
    assert!(!album(&other).accept_shared_photo_annotations(original.clone()));
    assert!(peer.accept_shared_photo_annotations(original.clone()));
    assert!(!peer.can_replay_photo_edit(Undo));
    let color = label(&mut peer, Some(ColorLabel::Red)).shared.unwrap();
    assert!(app.accept_shared_photo_annotations(color));
    let a = MediaUri::Local(dir.join("a.jpg"));
    let pending = app.begin_photo_history(Undo).unwrap().unwrap();
    let newer = rate(&mut peer, 5).shared.unwrap();
    let (job_id, result) = run(pending);
    assert!(matches!(result, Err(ErrorCode::StaleHandle)));
    let done = app.finish_host_annotation(job_id, true, result);
    assert!(done.refresh && done.shared.is_none());
    assert!(!app.can_replay_photo_edit(Undo));
    assert!(app.accept_shared_photo_annotations(newer));
    app.accept_shared_photo_annotations(original);
    let mark = app.catalog.store().annotations(&a).unwrap();
    assert_eq!((mark.rating, mark.color), (5, Some(ColorLabel::Red)));
    let disk = Store::load_from_dir(&dir.join("store"));
    assert_eq!(disk.annotations(&a).unwrap(), mark);
}

#[test]
fn photo_history_remembers_a_peer_rating_round_trip_without_losing_fresh_edits() {
    let dir = TempAppDir::new("photo-peer-round-trip");
    let mut app = album(&dir);
    let a = MediaUri::Local(dir.join("a.jpg"));
    let b = MediaUri::Local(dir.join("b.jpg"));
    show(&mut app, &dir.join("b.jpg"));
    rate(&mut app, 2);
    show(&mut app, &dir.join("a.jpg"));
    rate(&mut app, 3);
    label(&mut app, Some(ColorLabel::Red));
    let mut peer = album(&dir);
    for rating in [5, 3] {
        assert!(app.accept_shared_photo_annotations(rate(&mut peer, rating).shared.unwrap()));
    }
    replay(&mut app, Undo); // independent color
    rate(&mut app, 4);
    replay(&mut app, Undo); // new rating based on the peer's 3
    assert!(app.begin_photo_history(Undo).is_err());
    let disk = Store::load_from_dir(&dir.join("store"));
    let mark = disk.annotations(&a).unwrap();
    assert_eq!((mark.rating, mark.color), (3, None));
    assert_eq!(disk.annotations(&b).unwrap().rating, 2);
    replay(&mut app, Redo);
    assert_eq!(app.catalog.store().annotations(&a).unwrap().rating, 4);
    replay(&mut app, Undo);
    replay(&mut app, Undo);
    assert!(app.catalog.store().annotations(&b).is_none());
}

#[test]
fn photo_redo_rejects_a_color_round_trip_seen_through_a_read_or_disk_refresh() {
    for host_read in [false, true] {
        let dir = TempAppDir::new("photo-peer-color");
        let mut app = album(&dir);
        label(&mut app, Some(ColorLabel::Green));
        replay(&mut app, Undo);
        let mut peer = album(&dir);
        label(&mut peer, Some(ColorLabel::Blue));
        if host_read {
            let (job_id, snapshot) = run(app.begin_host_annotation(None).unwrap().unwrap());
            assert!(
                app.finish_host_annotation(job_id, false, snapshot)
                    .outcome
                    .domain
                    .annotations_changed
            );
        } else {
            app.refresh_shared_stores();
        }
        assert!(app.accept_shared_photo_annotations(label(&mut peer, None).shared.unwrap()));
        assert!(app.begin_photo_history(Redo).is_err());
        assert!(!app.can_replay_photo_edit(Redo));
        let a = MediaUri::Local(dir.join("a.jpg"));
        assert!(
            Store::load_from_dir(&dir.join("store"))
                .annotations(&a)
                .is_none()
        );
    }
}

#[test]
fn photo_history_cancels_a_queued_undo_even_if_the_peer_temporarily_set_its_target() {
    for intermediate in [5, 0] {
        let dir = TempAppDir::new("photo-queued-undo");
        let mut app = album(&dir);
        rate(&mut app, 3);
        let job = app.begin_photo_history(Undo).unwrap().unwrap();
        let mut peer = album(&dir);
        for rating in [intermediate, 3] {
            assert!(app.accept_shared_photo_annotations(rate(&mut peer, rating).shared.unwrap()));
        }
        assert!(job.cancel.is_cancelled());
        let (job_id, result) = run(job);
        assert!(matches!(result, Err(ErrorCode::Cancelled)));
        let done = app.finish_host_annotation(job_id, true, result);
        assert!(done.refresh && done.shared.is_none() && done.advance.is_none());
        assert!(!app.can_replay_photo_edit(Undo));
        let a = MediaUri::Local(dir.join("a.jpg"));
        let disk = Store::load_from_dir(&dir.join("store"));
        assert_eq!(disk.annotations(&a).unwrap().rating, 3);
    }
}

#[test]
fn private_photo_hides_imported_markers_until_the_identity_can_be_shared() {
    use iris_core::portable_import::probe_portable_import_in;

    let dir = TempAppDir::new("private-photo-peer");
    let source = TempAppDir::new("private-photo-source");
    let mut importer = album(&dir);
    let mut peer = album(&dir);
    peer.set_privacy_mode(true);
    let photo = MediaUri::Local(dir.join("a.jpg"));
    let marks = serde_json::json!({
        (photo.to_uri_string()): {
            "markers": {"seed": {"id": "seed", "position_ms": "0", "label": "keep"}}
        }
    });
    std::fs::write(source.join("annotations.json"), marks.to_string()).unwrap();
    let candidate = probe_portable_import_in(&source.path, &dir.join("store")).unwrap();
    importer
        .import_portable_profile_from(&candidate, Instant::now(), |_| {})
        .unwrap();
    peer.adopt_imported_annotations(&importer);
    drop(importer);

    assert!(peer.visible_annotation_uri().is_none());
    peer.playback.session_mut().private_identity = true;
    peer.set_privacy_mode(false);
    assert!(peer.visible_annotation_uri().is_none());
    peer.playback.session_mut().private_identity = false;
    let uri = peer.visible_annotation_uri().unwrap();
    let saved = peer.catalog.store().annotations(&uri).unwrap();
    assert_eq!(saved.markers["seed"].label, "keep");
}

#[test]
fn plugin_annotation_selections_hide_private_photos_and_preserve_video_access() {
    let dir = TempAppDir::new("private-photo-selection");
    let (mut app, _, _, video) = build_test_app_model(&dir);
    let selection = |app: &App| {
        PluginController::annotation_selection_uri(app.playback.session(), app.settings())
    };
    app.set_privacy_mode(true);
    assert_eq!(selection(&app), Some(MediaUri::Local(video)));
    assert_eq!(selection(&app), app.visible_annotation_uri());

    let photo = dir.join("a.jpg");
    app.playback.session_mut().kind = Some(Kind::Photo);
    app.playback.session_mut().local_path = Some(photo.clone());
    assert!(selection(&app).is_none());
    app.set_privacy_mode(false);
    assert_eq!(selection(&app), Some(MediaUri::Local(photo)));
    app.playback.session_mut().private_identity = true;
    assert!(selection(&app).is_none());
}

#[test]
fn portable_import_fences_late_peer_ratings_when_disk_refresh_is_busy() {
    use iris_core::portable_import::probe_portable_import_in;

    let dir = TempAppDir::new("portable-peer-rating");
    let source = TempAppDir::new("portable-source-rating");
    let target = dir.join("store");
    let mut importer = album(&dir);
    let mut peer = album(&dir);
    let photo = MediaUri::Local(dir.join("a.jpg"));
    peer.set_photo_auto_advance(true);
    let job = peer
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 4 }))
        .unwrap()
        .unwrap();
    let (job_id, result) = run(job);
    let late = result.unwrap();

    let marks = serde_json::json!({(photo.to_uri_string()): {"rating": 5}});
    std::fs::write(source.join("annotations.json"), marks.to_string()).unwrap();
    let candidate = probe_portable_import_in(&source.path, &target).unwrap();
    importer
        .import_portable_profile_from(&candidate, Instant::now(), |_| {})
        .unwrap();

    // A read-only transaction in a third window can take this lock as
    // soon as the import commits. Its receipt never goes to this peer.
    let busy = iris_base::fs_util::lock_file(&target.join("annotations.lock")).unwrap();
    peer.adopt_imported_annotations(&importer);
    peer.refresh_shared_stores();
    drop(busy);
    let done = peer.finish_host_annotation(job_id, true, Ok(late));
    assert!(done.refresh && done.shared.is_none() && done.advance.is_none());
    assert_eq!(peer.catalog.store().annotations(&photo).unwrap().rating, 5);
}

#[test]
fn photo_history_does_not_republish_a_late_save_after_a_peer_restores_the_old_rating() {
    let dir = TempAppDir::new("photo-late-save");
    let mut app = album(&dir);
    rate(&mut app, 3);
    app.set_photo_auto_advance(true);
    let job = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 4 }))
        .unwrap()
        .unwrap();
    let (job_id, res) = run(job);
    let result = res.unwrap();
    let mut peer = album(&dir);
    // Same value as the cached 3, but newer than the queued receipt for 4.
    assert!(!app.accept_shared_photo_annotations(rate(&mut peer, 3).shared.unwrap()));
    let done = app.finish_host_annotation(job_id, true, Ok(result));
    assert!(done.refresh && done.shared.is_none() && done.advance.is_none());
    assert!(!app.can_replay_photo_edit(Undo));
    let a = MediaUri::Local(dir.join("a.jpg"));
    assert_eq!(app.catalog.store().annotations(&a).unwrap().rating, 3);
}

#[test]
fn photo_history_accepts_its_own_publication_before_the_receipt_across_repeated_edits() {
    let dir = TempAppDir::new("photo-own-receipts");
    let mut app = album(&dir);
    let a = MediaUri::Local(dir.join("a.jpg"));
    let old = rate(&mut app, 1).shared.unwrap();
    rate(&mut app, 2);
    let save = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 4 }))
        .unwrap()
        .unwrap();
    let (job_id, res) = run(save);
    let result = res.unwrap();
    let mut peer = album(&dir);
    assert!(
        app.accept_shared_photo_annotations(
            label(&mut peer, Some(ColorLabel::Red)).shared.unwrap()
        )
    );
    assert!(
        app.finish_host_annotation(job_id, true, Ok(result))
            .shared
            .is_some()
    );
    assert!(!app.accept_shared_photo_annotations(old));
    for (action, expected) in [
        (Undo, 2),
        (Undo, 1),
        (Undo, 0),
        (Redo, 1),
        (Redo, 2),
        (Redo, 4),
    ] {
        let job = app.begin_photo_history(action).unwrap().unwrap();
        let (job_id, res) = run(job);
        let result = res.unwrap();
        app.refresh_shared_stores();
        assert!(
            app.finish_host_annotation(job_id, true, Ok(result))
                .shared
                .is_some()
        );
        let mark = app.catalog.store().annotations(&a).unwrap();
        assert_eq!((mark.rating, mark.color), (expected, Some(ColorLabel::Red)));
    }
}

fn show(app: &mut App, file: &Path) {
    app.playback.session_mut().local_path = Some(file.to_path_buf());
    app.rebuild_directory_rows();
}

fn filter(app: &mut App, rating: Rating, color: Color) {
    assert!(app.set_photo_filter(PhotoFilter {
        rating,
        color,
        ..Default::default()
    }));
}

#[test]
fn photo_rejection_filters_the_folder_and_queue_without_removing_or_rerating_files() {
    for queued in [false, true] {
        let dir = TempAppDir::new("photo-rejection-filter");
        let mut app = album(&dir);
        let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.join(name));
        let uri = MediaUri::Local(a.clone());
        for path in [&b, &a] {
            show(&mut app, path);
            rate(&mut app, 4);
            label(&mut app, Some(ColorLabel::Blue));
        }
        if queued {
            for path in [a.clone(), c, b.clone()] {
                assert!(app.push_queue_item(QueueItem::new(
                    MediaUri::Local(path),
                    "item",
                    Kind::Photo
                )));
            }
        }
        let queue = app.catalog().queue_items_snapshot();
        assert_eq!(app.is_queue_active_for_current(), queued);
        let selected = PhotoFilter {
            rating: Rating::AtLeast(4),
            color: Color::Label(ColorLabel::Blue),
            hide_rejected: true,
        };
        assert!(app.set_photo_filter(selected));
        app.set_photo_auto_advance(true);
        assert_eq!(app.matching_photo_count(), 2);
        assert!(reject(&mut app, true).advance.is_none());
        let mark = app.catalog.store().annotations(&uri).unwrap();
        assert!(mark.rejected);
        assert_eq!((mark.rating, mark.color), (4, Some(ColorLabel::Blue)));
        assert_eq!(app.matching_photo_count(), 1);
        assert_eq!(
            destination(app.photo_step_target(1)),
            Some(MediaUri::Local(b.clone()))
        );
        assert!(app.set_photo_filter(PhotoFilter {
            hide_rejected: false,
            ..selected
        }));
        assert_eq!(app.matching_photo_count(), 2);
        assert!(app.set_photo_filter(selected));
        show(&mut app, &b);
        replay(&mut app, Undo);
        assert_eq!(app.matching_photo_count(), 2);
        assert!(!app.catalog.store().annotations(&uri).unwrap().rejected);
        replay(&mut app, Redo);
        assert_eq!(app.matching_photo_count(), 1);
        assert!(app.catalog.store().annotations(&uri).unwrap().rejected);
        assert_eq!(app.catalog().queue_items_snapshot(), queue);
        let disk = Store::load_from_dir(&dir.join("store"));
        assert_eq!(
            disk.annotations(&uri),
            app.catalog.store().annotations(&uri)
        );
        assert_eq!(std::fs::read(a).unwrap(), b"unchanged");
    }
}

#[test]
fn photo_rejection_shares_a_standalone_flag_and_blocks_observed_and_unseen_conflicts() {
    let dir = TempAppDir::new("photo-rejection-peer");
    let mut app = album(&dir);
    let mut peer = album(&dir);
    let uri = MediaUri::Local(dir.join("a.jpg"));
    assert!(app.set_photo_filter(PhotoFilter {
        hide_rejected: true,
        ..Default::default()
    }));
    let delayed = peer
        .begin_host_annotation(Some(AnnotationEdit::Rejected { rejected: true }))
        .unwrap()
        .unwrap();
    let original = reject(&mut app, true).shared.unwrap();
    let (job_id, result) = run(delayed);
    assert!(matches!(result, Err(ErrorCode::StaleHandle)));
    assert!(peer.finish_host_annotation(job_id, true, result).refresh);
    assert!(peer.accept_shared_photo_annotations(original));
    assert!(!peer.can_replay_photo_edit(Undo));
    assert!(
        Store::load_from_dir(&dir.join("store"))
            .annotations(&uri)
            .unwrap()
            .rejected
    );
    let independent = label(&mut app, Some(ColorLabel::Green)).shared.unwrap();
    assert!(peer.accept_shared_photo_annotations(independent));
    for (rejected, count) in [(false, 3), (true, 2)] {
        assert!(app.accept_shared_photo_annotations(reject(&mut peer, rejected).shared.unwrap()));
        assert_eq!(app.matching_photo_count(), count);
    }
    replay(&mut app, Undo); // Color is still our edit. The rejection now belongs to the peer.
    assert!(app.begin_photo_history(Undo).is_err());
    let mark = app.catalog.store().annotations(&uri).unwrap();
    assert!(mark.rejected && mark.color.is_none());
    reject(&mut app, false);
    assert!(
        Store::load_from_dir(&dir.join("store"))
            .annotations(&uri)
            .is_none()
    );
    assert_eq!(app.matching_photo_count(), 3);
}

#[test]
fn photo_rejection_requires_an_available_local_photo_and_cancels_on_privacy_change() {
    let dir = TempAppDir::new("photo-rejection-privacy");
    let mut app = album(&dir);
    let edit = || Some(AnnotationEdit::Rejected { rejected: true });
    app.playback.session_mut().kind = Some(Kind::Video);
    assert!(app.begin_host_annotation(edit()).is_err());
    app.playback.session_mut().kind = Some(Kind::Photo);
    app.playback.session_mut().private_identity = true;
    assert!(app.begin_host_annotation(edit()).is_err());
    app.playback.session_mut().private_identity = false;
    rate(&mut app, 2);
    let path = dir.join("store/annotations.json");
    let before = std::fs::read(&path).unwrap();
    let hide = PhotoFilter {
        hide_rejected: true,
        ..Default::default()
    };
    assert!(app.set_photo_filter(hide));
    let pending = app.begin_host_annotation(edit()).unwrap().unwrap();
    app.set_privacy_mode(true);
    assert!(pending.cancel.is_cancelled());
    assert!(!app.catalog.photo_filter().active());
    assert!(!app.set_photo_filter(hide));
    assert!(app.begin_host_annotation(edit()).is_err());
    let (job_id, result) = run(pending);
    assert!(matches!(result, Err(ErrorCode::Cancelled)));
    assert!(
        app.finish_host_annotation(job_id, true, result)
            .shared
            .is_none()
    );
    app.set_privacy_mode(false);
    assert!(!app.can_replay_photo_edit(Undo));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    std::fs::write(&path, b"invalid").unwrap();
    app.refresh_shared_stores();
    assert!(app.begin_host_annotation(edit()).is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"invalid");
}

#[test]
fn photo_filters_intersect_search_and_keep_the_current_sort_anchor() {
    let dir = TempAppDir::new("photo-filter");
    let mut app = album(&dir);
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.join(name));
    let red = Color::Label(ColorLabel::Red);
    rate(&mut app, 3);
    label(&mut app, Some(ColorLabel::Red));
    show(&mut app, &c);
    rate(&mut app, 5);
    label(&mut app, Some(ColorLabel::Red));
    show(&mut app, &b);
    filter(&mut app, Rating::Unrated, Color::Any);
    assert_eq!(app.catalog.photo_uris(), &[MediaUri::Local(b.clone())]);
    assert_eq!(app.selected_photo_index(), Some(0));
    assert!(!app.can_step_photo(1));
    filter(&mut app, Rating::Exact(3), red);
    assert_eq!(app.catalog.photo_uris(), &[MediaUri::Local(a.clone())]);
    assert!(app.can_step_photo(1));
    assert_eq!(app.selected_photo_index(), None);
    filter(&mut app, Rating::AtLeast(3), red);
    assert_eq!(
        app.catalog.photo_uris(),
        &[MediaUri::Local(a.clone()), MediaUri::Local(c.clone())]
    );
    assert_eq!(
        destination(app.photo_step_target(-1)),
        Some(MediaUri::Local(a.clone()))
    );
    assert_eq!(
        destination(app.photo_step_target(1)),
        Some(MediaUri::Local(c.clone()))
    );
    app.begin_local_open(Some(c.clone()));
    assert_eq!(app.selected_photo_index(), Some(1));
    assert_eq!(
        destination(app.photo_step_target(1)),
        Some(MediaUri::Local(a.clone()))
    );
    assert!(!app.set_photo_filter(PhotoFilter {
        rating: Rating::Unrated,
        ..Default::default()
    }));
    app.cancel_in_flight_media_loads();
    app.cycle_sort();
    assert_eq!(
        destination(app.photo_step_target(1)),
        Some(MediaUri::Local(a.clone()))
    );
    app.set_search_query("c.jpg".into());
    assert_eq!(app.catalog.photo_uris(), &[MediaUri::Local(c.clone())]);
    assert_eq!(app.matching_photo_count(), 1);
    filter(&mut app, Rating::AtLeast(3), Color::Unlabelled);
    assert_eq!(app.matching_photo_count(), 0);
    assert!(app.photo_step_target(1).is_none());
    assert_eq!(app.catalog.row_count(), 0);
    app.set_photo_filter(PhotoFilter::default());
    assert_eq!(app.catalog.photo_uris(), &[MediaUri::Local(c)]);
    app.set_search_query(String::new());
    assert_eq!(app.catalog.playable_count(), 4);
}

#[test]
fn photo_filter_reacts_to_save_history_peer_edits_and_privacy() {
    let dir = TempAppDir::new("photo-filter-edits");
    let mut app = album(&dir);
    let mut peer = album(&dir);
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.join(name));
    show(&mut app, &b);
    filter(&mut app, Rating::Unrated, Color::Any);
    app.set_photo_auto_advance(true);
    let saved = rate(&mut app, 4);
    assert_eq!(destination(saved.advance), Some(MediaUri::Local(c.clone())));
    assert_eq!(
        app.catalog.photo_uris(),
        &[MediaUri::Local(a), MediaUri::Local(c.clone())]
    );
    assert!(app.selected_photo_index().is_none());
    replay(&mut app, Undo);
    assert_eq!(app.selected_photo_index(), Some(1));
    assert_eq!(app.matching_photo_count(), 3);
    replay(&mut app, Redo);
    assert_eq!(app.matching_photo_count(), 2);
    let reviewed = rate(&mut peer, 1).shared.unwrap();
    assert!(app.accept_shared_photo_annotations(reviewed));
    assert_eq!(app.catalog.photo_uris(), &[MediaUri::Local(c.clone())]);
    assert_eq!(
        destination(app.photo_step_target(1)),
        Some(MediaUri::Local(c))
    );
    app.set_privacy_mode(true);
    assert!(!app.catalog.photo_filter().active());
    assert_eq!(app.catalog.playable_count(), 4);
    assert_eq!(app.matching_photo_count(), 0);
    assert!(!app.set_photo_filter(PhotoFilter {
        rating: Rating::Unrated,
        ..Default::default()
    }));
    app.set_privacy_mode(false);
    assert!(!app.catalog.photo_filter().active());
    app.playback.session_mut().private_identity = true;
    assert!(!app.set_photo_filter(PhotoFilter {
        color: Color::Unlabelled,
        ..Default::default()
    }));
}

#[test]
fn photo_gallery_and_export_share_local_order_and_freeze_the_selected_paths() {
    let dir = TempAppDir::new("photo-selection");
    let mut app = album(&dir);
    let [a, b, c] = ["a.jpg", "b.jpg", "other/a.jpg"].map(|name| dir.join(name));
    app.set_search_query("B.JPG".into());
    let snapshot = app.filtered_local_photos();
    assert_eq!(snapshot, std::slice::from_ref(&b));
    app.set_search_query(String::new());
    rate(&mut app, 4);
    for (uri, kind) in [
        (MediaUri::Local(c.clone()), Kind::Photo),
        (
            MediaUri::HttpUrl("https://example.invalid/remote.jpg".into()),
            Kind::Photo,
        ),
        (MediaUri::Local(a.clone()), Kind::Photo),
        (MediaUri::Local(dir.join("movie.mp4")), Kind::Video),
        (MediaUri::Local(b.clone()), Kind::Photo),
    ] {
        assert!(app.push_queue_item(QueueItem::new(uri, "same title", kind)));
    }
    app.set_queue_order(QueueOrder::Shuffle);
    let before = app.catalog().queue_items_snapshot();
    assert_eq!(app.filtered_local_photos(), [c.clone(), a, b.clone()]);
    assert_eq!(app.matching_photo_count(), 3);
    filter(&mut app, Rating::Unrated, Color::Any);
    assert_eq!(app.filtered_local_photos(), [c.clone(), b.clone()]);
    let album = app.filtered_photos();
    assert!(app.move_queue_item(4, 0));
    assert_eq!(app.matching_photo_count(), 2);
    assert_eq!(app.filtered_local_photos(), [b.clone(), c.clone()]);
    assert_eq!(album[0], MediaUri::Local(c));
    assert_eq!(app.filtered_photos()[0], MediaUri::Local(b.clone()));
    assert!(app.move_queue_item(0, 4));
    filter(&mut app, Rating::AtLeast(5), Color::Any);
    assert!(app.filtered_local_photos().is_empty());
    assert_eq!(before, app.catalog().queue_items_snapshot());
    assert_eq!(snapshot, [b]);
}

#[test]
fn photo_filter_steps_the_queue_without_consuming_it_or_falling_through_to_the_folder() {
    let dir = TempAppDir::new("photo-filter-queue");
    let mut app = album(&dir);
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.join(name));
    rate(&mut app, 1);
    for (path, kind) in [
        (a.clone(), Kind::Photo),
        (dir.join("movie.mp4"), Kind::Video),
        (b.clone(), Kind::Photo),
        (c.clone(), Kind::Photo),
    ] {
        assert!(app.push_queue_item(QueueItem::new(MediaUri::Local(path), "item", kind)));
    }
    show(&mut app, &b);
    filter(&mut app, Rating::Unrated, Color::Any);
    assert_eq!(app.matching_photo_count(), 2);
    assert_eq!(app.selected_photo_index(), None);
    let before = app.catalog().queue_items_snapshot();
    for order in [
        QueueOrder::Sequential,
        QueueOrder::RepeatAll,
        QueueOrder::Shuffle,
    ] {
        app.set_queue_order(order);
        assert_eq!(
            destination(app.photo_step_target(1)),
            Some(MediaUri::Local(c.clone()))
        );
        assert_eq!(
            destination(app.photo_step_target(-1)),
            Some(MediaUri::Local(c.clone()))
        );
    }
    app.set_photo_auto_advance(true);
    assert_eq!(
        destination(rate(&mut app, 3).advance),
        Some(MediaUri::Local(c.clone()))
    );
    show(&mut app, &c);
    assert!(!app.can_step_photo(1));
    assert!(rate(&mut app, 2).advance.is_none());
    assert_eq!(app.matching_photo_count(), 0);
    assert_eq!(app.catalog().queue_items_snapshot(), before);
    filter(&mut app, Rating::Exact(1), Color::Any);
    assert_eq!(
        destination(app.photo_step_target(1)),
        Some(MediaUri::Local(a))
    );
}

#[test]
fn photo_filter_ignores_reads_older_than_a_shared_store_refresh() {
    let dir = TempAppDir::new("photo-refresh-revision");
    let mut app = album(&dir);
    let mut peer = album(&dir);
    filter(&mut app, Rating::Unrated, Color::Any);
    let (job_id, res) = run(app.begin_host_annotation(None).unwrap().unwrap());
    let stale = res.unwrap();
    let newer = rate(&mut peer, 4).shared.unwrap();
    assert!(app.accept_shared_photo_annotations(newer));
    assert_eq!(app.matching_photo_count(), 2);
    app.refresh_shared_stores();
    let completed = app.finish_host_annotation(job_id, false, Ok(stale));
    assert!(!completed.outcome.domain.annotations_changed);
    assert_eq!(app.matching_photo_count(), 2);
    let a = MediaUri::Local(dir.join("a.jpg"));
    assert_eq!(app.catalog.store().annotations(&a).unwrap().rating, 4);
}

#[test]
fn photo_filter_rejects_invalid_values_and_never_calls_unreadable_data_unrated() {
    let dir = TempAppDir::new("photo-filter-corrupt");
    let mut app = album(&dir);
    filter(&mut app, Rating::Exact(3), Color::Any);
    for invalid in [Rating::Exact(6), Rating::AtLeast(0)] {
        assert!(!app.set_photo_filter(PhotoFilter {
            rating: invalid,
            ..Default::default()
        }));
        assert_eq!(app.catalog.photo_filter().rating, Rating::Exact(3));
    }
    let path = dir.join("store/annotations.json");
    std::fs::write(&path, b"corrupt").unwrap();
    app.refresh_shared_stores();
    assert!(!app.can_cull_photos());
    assert!(!app.catalog.photo_filter().active());
    assert!(!app.set_photo_filter(PhotoFilter {
        rating: Rating::Unrated,
        ..Default::default()
    }));
    assert_eq!(std::fs::read(path).unwrap(), b"corrupt");
}
