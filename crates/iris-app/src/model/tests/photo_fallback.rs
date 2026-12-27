//! Exercise the renderer handoff with a real offscreen mpv session.

use super::*;
use crate::{LocalOpenIntent, MediaOpenCommit};
use iris_core::player::prepare;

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
    let stale = app.begin_local_uri_open(uri.clone(), LocalOpenIntent::PhotoFallback);
    app.cancel_in_flight_media_loads();
    let generation = app.begin_local_uri_open(uri.clone(), LocalOpenIntent::PhotoFallback);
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
