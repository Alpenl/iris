//! Exercise photo preparation failures and renderer handoff with a real offscreen mpv session.

use super::*;
use crate::{MediaOpenCommit, MediaOpenIntent};
use iris_core::player::prepare;

fn play_photo_cut_in(app: &mut AppModel<Session>, source: &MediaUri, rows: &[&MediaUri]) {
    let now = Instant::now();
    let show = |app: &mut AppModel<Session>, uri: &MediaUri| {
        let generation = app.begin_local_uri_open(uri.clone(), MediaOpenIntent::Select);
        let mut item = prepare(uri.as_local_path().unwrap(), None).unwrap();
        assert!(item.select_native_photo((16, 10)));
        assert!(matches!(
            app.commit_prepared_local_open(generation, Ok(item), now),
            MediaOpenCommit::Opened {
                media_open_confirmed: true,
                ..
            }
        ));
    };
    show(app, source);
    for &uri in rows {
        assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Photo", Kind::Photo)));
    }
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if &uri == rows[0]));
    show(app, rows[0]);
}

fn failed_cut_in_click(dir: &TempAppDir) -> (AppModel<Session>, [MediaUri; 4]) {
    let mut app = build_headless_app(dir);
    let [source, a, b, c] = ["source.png", "a.png", "b.jpg", "c.png"].map(|name| {
        let path = dir.join(name);
        std::fs::write(&path, if name == "b.jpg" { b"bad" } else { PNG_16X10 }).unwrap();
        MediaUri::Local(path)
    });
    play_photo_cut_in(&mut app, &source, &[&a, &b, &c]);
    let click = app.begin_local_uri_open(b.clone(), MediaOpenIntent::ManualQueue);
    let bad = prepare(b.as_local_path().unwrap(), None);
    assert!(matches!(
        app.commit_prepared_local_open(click, bad, Instant::now()),
        MediaOpenCommit::Failed { .. }
    ));
    assert_eq!(app.playback.failed_photo_uri(), Some(&b));
    assert!(!app.has_media_load_pending());
    assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
    assert_eq!(app.catalog.queue().cursor(), Some(&a));
    (app, [source, a, b, c])
}

#[test]
fn failed_photo_return_keeps_next_on_the_playing_cut_in() {
    let dir = TempAppDir::new("failed-photo-return");
    let mut app = build_headless_app(&dir);
    // The interrupted album has no neighbor. Only the queue can reach B.
    let album = dir.join("album");
    std::fs::create_dir(&album).unwrap();
    let [source, a, b] =
        [album.join("only.png"), dir.join("a.png"), dir.join("b.png")].map(|path| {
            std::fs::write(&path, PNG_16X10).unwrap();
            MediaUri::Local(path)
        });
    play_photo_cut_in(&mut app, &source, &[&a, &b]);
    let file = dir.join("store").join("queue.json");
    let before = std::fs::read(&file).unwrap();
    let path = source.as_local_path().unwrap();
    std::fs::write(path, b"bad").unwrap();
    let StepAction::OpenCatalogItem(item) = app.step_media(-1, true, Instant::now()) else {
        panic!("Previous should return to the original album");
    };
    assert_eq!(item.uri, source);
    let job = app.begin_local_uri_open(item.uri.clone(), MediaOpenIntent::Select);
    app.catalog.prepare_native_source(item.uri);
    assert!(matches!(
        app.commit_prepared_local_open(job, prepare(path, None), Instant::now()),
        MediaOpenCommit::Failed { .. }
    ));
    assert_eq!(app.playback.failed_photo_uri(), Some(&source));
    assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
    assert_eq!(app.catalog.queue().cursor(), Some(&a));
    assert!(app.catalog.queue_played().is_empty());
    assert_eq!(std::fs::read(&file).unwrap(), before);

    assert!(app.can_step_media(1));
    let next = app.step_media(1, true, Instant::now());
    assert!(
        matches!(&next, StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::Select, .. } if uri == &b),
        "{next:?}"
    );
    assert_eq!(app.catalog.queue_played().len(), 1);
    assert_eq!(app.catalog.queue_played()[0].item.uri, a);
    assert_eq!(app.catalog.queue().cursor(), Some(&b));
    let saved = iris_core::store::QueueStore::load_from(&file);
    assert_eq!(saved.items().len(), 1);
    assert_eq!(saved.items()[0].uri, b);
    app.playback.shutdown();
}

fn check_failed_photo_turn(reinsert: bool) {
    let dir = TempAppDir::new("failed-photo-turn");
    let (mut app, [source, a, b, c]) = failed_cut_in_click(&dir);
    if reinsert {
        assert_eq!(app.remove_queue_at(1).unwrap().uri, b);
        assert!(app.push_queue_item(QueueItem::new(b, "Replacement", Kind::Photo)));
    }
    let file = dir.join("store").join("queue.json");
    let before = std::fs::read(&file).unwrap();
    for (delta, target) in [(1, &c), (-1, &a)] {
        assert!(app.can_step_media(delta));
        let turn = app.step_media(delta, true, Instant::now());
        assert!(
            matches!(&turn, StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::ManualQueue, .. } if uri == target),
            "{turn:?}"
        );
        assert!(matches!(app.photo_step_target(delta),
            Some(StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::ManualQueue, .. }) if &uri == target));
    }
    assert!(app.catalog.queue_played().is_empty());
    assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
    assert_eq!(app.catalog.queue().cursor(), Some(&a));
    assert_eq!(std::fs::read(file).unwrap(), before);
    app.clear_local_preview_load();
    assert_eq!(app.playback.photo_selection_uri(), Some(a));
    assert!(app.catalog.preparing_manual_queue().is_none());
    app.playback.shutdown();
}

#[test]
fn failed_manual_photo_turn_does_not_retry_or_consume_the_cut_in() {
    check_failed_photo_turn(false);
}

#[test]
fn failed_manual_photo_turn_keeps_the_removed_occurrence_gap() {
    check_failed_photo_turn(true);
}

#[test]
fn failed_manual_photo_cannot_return_after_a_replacement_is_cancelled() {
    for cancel_first in [true, false] {
        let dir = TempAppDir::new("failed-photo-cancel");
        let (mut app, [source, a, _, c]) = failed_cut_in_click(&dir);
        if cancel_first {
            app.cancel_in_flight_media_loads();
            app.begin_local_uri_open(c, MediaOpenIntent::Select);
        } else {
            app.begin_local_open(c.as_local_path().map(Path::to_owned));
        }
        assert!(app.cancel_in_flight_media_loads());
        assert_eq!(app.playback.photo_selection_uri(), Some(a.clone()));
        assert!(app.playback.failed_photo_uri().is_none());
        assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
        assert_eq!(app.catalog.queue().cursor(), Some(&a));
        app.playback.shutdown();
    }
}

fn check_photo_fallback(private: bool) {
    let dir = TempAppDir::new("photo-fallback");
    let path = dir.join("image.png");
    std::fs::write(&path, PNG_16X10).unwrap();
    let uri = MediaUri::from(path.clone());
    let store_dir = dir.join("store");
    let mut app = build_headless_app(&dir);
    if private {
        app.set_privacy_mode(true);
    }
    let generation = app.begin_local_open(Some(path.clone()));
    let mut native = prepare(&path, None).unwrap();
    assert!(native.select_native_photo((16, 10)));
    let opened = app.commit_prepared_local_open(generation, Ok(native), Instant::now());
    assert!(
        matches!(opened, MediaOpenCommit::Opened { .. }),
        "{opened:?}"
    );
    let session = app.playback.session_mut();
    session.execute(Command::RotateMedia(90)).unwrap();
    session.execute(Command::ToggleHFlip).unwrap();
    assert_eq!(session.native_photo_rotation(), Some(90));
    assert_eq!(app.catalog.store().recent().contains(&uri), !private);
    if private {
        app.set_privacy_mode(false);
    } else {
        app.catalog_mut().clear_recent().unwrap();
    }
    assert!(!app.settings().privacy_mode);
    assert!(app.catalog.store().recent().is_empty());
    assert!(Store::load_from_dir(&store_dir).recent().is_empty());

    // A late completion from a superseded preparation cannot change the presenter.
    let stale = app.begin_local_uri_open(uri.clone(), MediaOpenIntent::PhotoFallback);
    app.cancel_in_flight_media_loads();
    let generation = app.begin_local_uri_open(uri.clone(), MediaOpenIntent::PhotoFallback);
    assert!(matches!(
        app.commit_prepared_local_open(stale, prepare(&path, None), Instant::now()),
        MediaOpenCommit::StaleGeneration
    ));
    assert!(app.playback.session().is_native_photo());
    let result = app.commit_prepared_local_open(generation, prepare(&path, None), Instant::now());
    assert!(
        matches!(result, MediaOpenCommit::PhotoRecovered),
        "{result:?}"
    );
    let session = app.playback.session();
    assert!(!session.is_native_photo());
    assert_eq!(session.current(), Some(path.as_path()));
    assert_eq!(session.display_rotation(), 90);
    assert_eq!(session.display_flips(), (true, false));
    assert!(app.catalog.store().recent().is_empty());
    assert!(Store::load_from_dir(&store_dir).recent().is_empty());
    app.playback.shutdown();
}

#[test]
fn photo_fallback_preserves_cleared_history_and_orientation() {
    check_photo_fallback(false);
}

#[test]
fn photo_fallback_preserves_private_history_and_orientation_after_privacy_exit() {
    check_photo_fallback(true);
}
