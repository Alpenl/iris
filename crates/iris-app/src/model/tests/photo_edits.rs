use super::*;
use crate::{
    HostAnnotationCompletion, PendingHostAnnotation,
    PhotoHistoryAction::{Redo, Undo},
};
use iris_core::{catalog::LocalDirectory, library::entry_from_path, store::AnnotationSnapshot};

type App = AppModel<MockAppSession>;

fn album(dir: &TempAppDir) -> App {
    let (mut app, _, _, video) = build_test_app_model(dir, Rc::default());
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.join(name));
    let current = MediaUri::Local(a.clone());
    std::fs::write(&a, b"unchanged").unwrap();
    app.playback.session_mut().kind = Some(Kind::Photo);
    app.playback.session_mut().local_path = Some(a.clone());
    app.playback.session_mut().state.loaded = true;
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

fn run(job: PendingHostAnnotation) -> Result<AnnotationSnapshot, ErrorCode> {
    let (target, uri, edit, cancel, job) = job;
    job.run(&target, &uri, edit.as_ref(), &cancel).0
}

fn save(app: &mut App, edit: AnnotationEdit) -> HostAnnotationCompletion {
    let job = app.begin_host_annotation(Some(edit)).unwrap().unwrap();
    let snapshot = run(job).unwrap();
    app.finish_host_annotation(true, Ok(snapshot))
}

fn rate(app: &mut App, rating: u8) -> HostAnnotationCompletion {
    save(app, AnnotationEdit::Rating { rating })
}

fn label(app: &mut App, color: Option<ColorLabel>) -> HostAnnotationCompletion {
    save(app, AnnotationEdit::Color { color })
}

fn replay(app: &mut App, action: crate::PhotoHistoryAction) {
    let job = app.begin_photo_history(action).unwrap().unwrap();
    let snapshot = run(job).unwrap();
    let done = app.finish_host_annotation(true, Ok(snapshot));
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
    job.3.cancel();
    assert!(app.finish_host_annotation(true, run(job)).advance.is_none());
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
    let snapshot = run(job).unwrap();
    assert!(
        app.finish_host_annotation(true, Ok(snapshot))
            .advance
            .is_none()
    );
    let job = app
        .begin_host_annotation(Some(AnnotationEdit::Rating { rating: 3 }))
        .unwrap()
        .unwrap();
    std::fs::write(dir.join("store/annotations.json"), b"bad input").unwrap();
    let error = run(job);
    assert!(error.is_err());
    let failed = app.finish_host_annotation(true, error);
    assert!(failed.advance.is_none() && failed.shared.is_none());
    assert_eq!(
        std::fs::read(dir.join("store/annotations.json")).unwrap(),
        b"bad input"
    );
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
    let already_published = run(job).unwrap();
    app.set_privacy_mode(true);
    assert!(!app.accept_shared_photo_annotations(peer));
    assert!(app.begin_photo_history(Undo).unwrap().is_none());
    app.set_privacy_mode(false);
    let done = app.finish_host_annotation(true, Ok(already_published));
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
    let result = run(pending);
    assert!(matches!(result, Err(ErrorCode::StaleHandle)));
    let done = app.finish_host_annotation(true, result);
    assert!(done.refresh && done.shared.is_none());
    assert!(!app.can_replay_photo_edit(Undo));
    assert!(app.accept_shared_photo_annotations(newer));
    app.accept_shared_photo_annotations(original);
    let mark = app.catalog.store().annotations(&a).unwrap();
    assert_eq!((mark.rating, mark.color), (5, Some(ColorLabel::Red)));
    let disk = Store::load_from_dir(&dir.join("store"));
    assert_eq!(disk.annotations(&a).unwrap(), mark);
}
