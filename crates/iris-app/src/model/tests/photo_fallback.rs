//! Exercise the renderer handoff with a real offscreen mpv session.

use super::*;
use crate::{LocalOpenIntent, MediaOpenCommit};
use iris_core::player::{Session, prepare};

fn check_photo_fallback(private: bool) {
    // A 16 × 10 RGB PNG. Both presenters receive the same real file.
    const PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 16, 0, 0, 0, 10, 8,
        2, 0, 0, 0, 50, 220, 73, 203, 0, 0, 0, 20, 73, 68, 65, 84, 120, 156, 99, 152, 146, 168, 74,
        18, 98, 24, 213, 48, 52, 53, 0, 0, 254, 98, 176, 65, 217, 35, 84, 0, 0, 0, 0, 0, 73, 69,
        78, 68, 174, 66, 96, 130,
    ];
    let dir = TempAppDir::new("photo-fallback");
    let path = dir.join("image.png");
    std::fs::write(&path, PNG).unwrap();
    let uri = MediaUri::from(path.clone());
    let (parts, _, store_dir, _) = build_test_app_model(&dir, Rc::default());
    let (player, _rx) =
        PlaybackOrchestrator::open_window(Session::new_headless(true).unwrap(), Instant::now())
            .unwrap();
    let mut app = AppModel::from_parts(player, parts.catalog, parts.plugins, parts.workbench);
    app.apply_startup_session_settings();
    if private {
        app.set_privacy_mode(true);
    }
    let generation = app.begin_local_open(Some(path.clone()));
    let mut native = prepare(&path, None).unwrap();
    assert!(native.select_native_photo((16, 10)));
    let opened = app.commit_prepared_local_open(
        generation,
        Ok(native),
        LocalOpenIntent::Select,
        Instant::now(),
    );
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
        app.clear_recent().unwrap();
    }
    assert!(!app.settings().privacy_mode);
    assert!(app.catalog.store().recent().is_empty());
    assert!(Store::load_from_dir(&store_dir).recent().is_empty());

    // A late completion from a superseded preparation cannot change the presenter.
    let stale = app.begin_local_open(Some(path.clone()));
    app.cancel_in_flight_media_loads();
    let generation = app.begin_local_open(Some(path.clone()));
    assert!(matches!(
        app.commit_prepared_local_open(
            stale,
            prepare(&path, None),
            LocalOpenIntent::PhotoFallback,
            Instant::now()
        ),
        MediaOpenCommit::StaleGeneration
    ));
    assert!(app.playback.session().is_native_photo());
    let result = app.commit_prepared_local_open(
        generation,
        prepare(&path, None),
        LocalOpenIntent::PhotoFallback,
        Instant::now(),
    );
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
