//! Run the ordinary per-photo path against a temporary, indexed library. No
//! plugin contribution, ambient profile or native window is involved.
use super::{Book, CancelToken, ColorLabel, Command, DbError, Edit, Photo, State, Target};
use crate::library;
use crate::profile::ProfileWorker;
use futures::executor::block_on;
use iris_app::Player;
use iris_data::ProfileMode;
use std::fs;

const IMAGE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../crates/iris-media/tests/clockwise.jpg"
));

#[test]
fn ordinary_marks_never_dispatch_directory_or_destructive_actions() {
    use Command::*;
    let rates = [
        ClearPhotoRating,
        RatePhoto1,
        RatePhoto2,
        RatePhoto3,
        RatePhoto4,
        RatePhoto5,
    ];
    for (stars, cmd) in rates.into_iter().enumerate() {
        assert_eq!(Edit::command(cmd), Some(Edit::Rate(stars as u8)));
    }
    assert_eq!(Edit::command(PhotoReject), Some(Edit::Reject));
    assert_eq!(Edit::command(PhotoUndo), Some(Edit::Undo));
    assert_eq!(Edit::command(PhotoRedo), Some(Edit::Redo));
    assert_eq!(
        (Edit::command(PhotoCompare), Edit::command(PhotoTrash)),
        (None, None)
    );
}

#[test]
fn native_marks_rebase_fields_detect_peer_edits_and_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = root.join("chosen");
    fs::create_dir(&dir).unwrap();
    let (path, other) = (dir.join("a.jpg"), dir.join("b.jpg"));
    fs::write(&path, IMAGE).unwrap();
    fs::write(&other, IMAGE).unwrap();

    let worker = block_on(ProfileWorker::start(root.clone(), ProfileMode::Normal)).unwrap();
    let client = worker.client();
    let prepared = block_on(library::prepare(&client, dir.clone(), CancelToken::new())).unwrap();
    let (_, keys) = block_on(prepared.publish(&client)).unwrap();
    let (media, sibling) = (keys[1].unwrap(), keys[2].unwrap());
    assert_ne!(media, sibling);
    let image = iris_media::thumbnail::reference(&path, &CancelToken::new()).unwrap();
    let photo = Photo::decoded(&path, image.revision).unwrap();
    let mut player = Player::default();
    let load = player.open(path.clone()).unwrap().id();
    let target = Target {
        mode: ProfileMode::Normal,
        session: client.session_id(),
        media,
        load,
    };
    let (book, peer) = (
        Book::new(target, photo.clone()),
        Book::new(target, photo.clone()),
    );
    let apply = |b: &Book, seen, edit| {
        block_on(
            b.clone()
                .run(client.clone(), CancelToken::new(), seen, edit),
        )
    };

    let initial = apply(&book, None, Edit::Read).unwrap();
    let label = Some(ColorLabel::Blue);
    apply(&peer, Some(initial), Edit::Color(label)).unwrap();
    let rated = apply(&book, Some(initial), Edit::Rate(4)).unwrap();
    assert_eq!((rated.value().rating(), rated.value().color()), (4, label));
    let cleared = apply(&book, Some(rated), Edit::Rate(0)).unwrap();
    assert_eq!(
        (cleared.value().rating(), cleared.value().color()),
        (0, label)
    );
    let rejected = apply(&book, None, Edit::Reject).unwrap();
    assert!(rejected.value().rejected());
    let kept = apply(&book, Some(rejected), Edit::Undo).unwrap();
    assert!(!kept.value().rejected());
    let redone = apply(&book, Some(kept), Edit::Redo).unwrap();
    assert!(redone.value().rejected());

    // A window that observed zero stars cannot publish after someone
    // else has rated the photo and changed their mind.
    apply(&peer, None, Edit::Rate(1)).unwrap();
    apply(&peer, None, Edit::Rate(0)).unwrap();
    assert!(matches!(
        apply(&book, Some(redone), Edit::Rate(5)),
        Err(DbError::Conflict)
    ));
    let undone = apply(&book, None, Edit::Undo).unwrap();
    assert!(!undone.value().rejected());
    assert!(matches!(
        apply(&book, None, Edit::Undo),
        Err(DbError::Conflict)
    ));
    let saved = apply(&book, None, Edit::Rate(3)).unwrap();
    assert_eq!(
        (saved.value().color(), saved.value().rejected()),
        (label, false)
    );

    let next = Target {
        load: player.open(path.clone()).unwrap().id(),
        ..target
    };
    assert!(!book.matches(next, &photo));
    assert!(matches!(
        apply(&Book::new(next, photo.clone()), None, Edit::Undo),
        Err(DbError::Invalid)
    ));
    for stale in [
        Target {
            media: sibling,
            ..target
        },
        Target {
            session: target.session.wrapping_add(1),
            ..target
        },
        Target {
            mode: ProfileMode::Private,
            ..target
        },
        Target {
            mode: ProfileMode::Safe,
            ..target
        },
    ] {
        assert!(matches!(
            apply(&Book::new(stale, photo.clone()), None, Edit::Rate(2)),
            Err(DbError::Stale)
        ));
    }
    let mut state = State::default();
    let stop = CancelToken::new();
    state.pending = Some(stop.clone());
    assert!(state.owns(&stop) && !state.owns(&CancelToken::new()));
    drop(state);
    assert!(stop.is_cancelled());
    let cancelled = block_on(
        book.clone()
            .run(client.clone(), stop, Some(saved), Edit::Reject),
    );
    assert!(matches!(cancelled, Err(DbError::Stale)));
    assert_eq!(
        (
            fs::read(&path).unwrap().as_slice(),
            dir.read_dir().unwrap().count()
        ),
        (IMAGE, 2)
    );
    fs::rename(&path, root.join("previous.jpg")).unwrap();
    fs::write(&path, IMAGE).unwrap();
    assert!(matches!(
        apply(&book, None, Edit::Reject),
        Err(DbError::Stale)
    ));
    worker.shutdown().unwrap();

    let reopened = block_on(ProfileWorker::start(root, ProfileMode::Normal)).unwrap();
    let req = reopened
        .client()
        .submit(move |db| {
            (
                db.photo_marks(media).unwrap().value(),
                db.photo_marks(sibling).unwrap().value(),
            )
        })
        .unwrap();
    assert_eq!(
        block_on(req.recv()).unwrap(),
        (saved.value(), Default::default())
    );
    reopened.shutdown().unwrap();
    assert_eq!(
        (
            fs::read(path).unwrap().as_slice(),
            fs::read(other).unwrap().as_slice()
        ),
        (IMAGE, IMAGE)
    );
}
