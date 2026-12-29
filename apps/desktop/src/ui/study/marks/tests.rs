//! Run the ordinary per-photo path against a temporary, indexed library. No
//! plugin contribution, ambient profile or native window is involved.
use super::{
    Book, CancelToken, ColorLabel, Command, DbError, Edit, MarkSnapshot, Photo, State, Target,
};
use crate::{
    library,
    profile::{ProfileClient, ProfileWorker},
};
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
    for (stars, cmd) in [
        ClearPhotoRating,
        RatePhoto1,
        RatePhoto2,
        RatePhoto3,
        RatePhoto4,
        RatePhoto5,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(Edit::command(cmd), Some(Edit::Rate(stars as u8)));
    }
    assert_eq!(Edit::command(PhotoReject), Some(Edit::Reject));
    assert_eq!(Edit::command(PhotoUndo), Some(Edit::Undo));
    assert_eq!(Edit::command(PhotoRedo), Some(Edit::Redo));
    assert_eq!(Edit::command(PhotoCompare), None);
    assert_eq!(Edit::command(PhotoTrash), None);
}

async fn change(
    book: &Book,
    client: &ProfileClient,
    seen: Option<MarkSnapshot>,
    edit: Edit,
) -> Result<MarkSnapshot, DbError> {
    book.clone()
        .run(client.clone(), CancelToken::new(), seen, edit)
        .await
}

#[test]
fn native_marks_rebase_fields_detect_peer_edits_and_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = root.join("chosen");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("a.jpg");
    let other = dir.join("b.jpg");
    fs::write(&path, IMAGE).unwrap();
    fs::write(&other, IMAGE).unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.clone(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let prepared = library::prepare(&client, dir.clone(), CancelToken::new())
            .await
            .unwrap();
        let (_, keys) = prepared.publish(&client).await.unwrap();
        let media = keys[1].unwrap();
        let sibling = keys[2].unwrap();
        assert_ne!(media, sibling);
        let image = iris_media::thumbnail::reference(&path, &CancelToken::new()).unwrap();
        let photo = Photo::decoded(&path, image.revision).unwrap();
        let mut player = Player::default();
        let target = Target {
            mode: ProfileMode::Normal,
            session: client.session_id(),
            media,
            load: player.open(path.clone()).unwrap().id(),
        };
        let book = Book::new(target, photo.clone());
        let peer = Book::new(target, photo.clone());
        let initial = change(&book, &client, None, Edit::Read).await.unwrap();
        let label = Some(ColorLabel::Blue);
        change(&peer, &client, Some(initial), Edit::Color(label))
            .await
            .unwrap();
        let rated = change(&book, &client, Some(initial), Edit::Rate(4))
            .await
            .unwrap();
        assert_eq!(rated.value().rating(), 4);
        assert_eq!(rated.value().color(), label);
        let cleared = change(&book, &client, Some(rated), Edit::Rate(0))
            .await
            .unwrap();
        assert_eq!(cleared.value().rating(), 0);
        assert_eq!(cleared.value().color(), label);
        let rejected = change(&book, &client, None, Edit::Reject).await.unwrap();
        assert!(rejected.value().rejected());
        let kept = change(&book, &client, Some(rejected), Edit::Undo)
            .await
            .unwrap();
        assert!(!kept.value().rejected());
        let redone = change(&book, &client, Some(kept), Edit::Redo)
            .await
            .unwrap();
        assert!(redone.value().rejected());

        // A window that observed zero stars cannot publish after someone
        // else has rated the photo and changed their mind.
        change(&peer, &client, None, Edit::Rate(1)).await.unwrap();
        change(&peer, &client, None, Edit::Rate(0)).await.unwrap();
        assert!(matches!(
            change(&book, &client, Some(redone), Edit::Rate(5)).await,
            Err(DbError::Conflict)
        ));
        let undone = change(&book, &client, None, Edit::Undo).await.unwrap();
        assert!(!undone.value().rejected());
        assert!(matches!(
            change(&book, &client, None, Edit::Undo).await,
            Err(DbError::Conflict)
        ));
        let saved = change(&book, &client, None, Edit::Rate(3)).await.unwrap();
        assert_eq!(saved.value().color(), label);
        assert!(!saved.value().rejected());

        let next = Target {
            load: player.open(path.clone()).unwrap().id(),
            ..target
        };
        assert!(!book.matches(next, &photo));
        assert!(matches!(
            change(&Book::new(next, photo.clone()), &client, None, Edit::Undo).await,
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
                change(
                    &Book::new(stale, photo.clone()),
                    &client,
                    None,
                    Edit::Rate(2)
                )
                .await,
                Err(DbError::Stale)
            ));
        }
        let mut state = State::default();
        let stop = CancelToken::new();
        state.pending = Some(stop.clone());
        assert!(state.owns(&stop));
        assert!(!state.owns(&CancelToken::new()));
        drop(state);
        assert!(stop.is_cancelled());
        assert!(matches!(
            book.clone()
                .run(client.clone(), stop, Some(saved), Edit::Reject)
                .await,
            Err(DbError::Stale)
        ));
        assert_eq!(fs::read(&path).unwrap(), IMAGE);
        assert_eq!(dir.read_dir().unwrap().count(), 2);
        fs::rename(&path, root.join("previous.jpg")).unwrap();
        fs::write(&path, IMAGE).unwrap();
        assert!(matches!(
            change(&book, &client, None, Edit::Reject).await,
            Err(DbError::Stale)
        ));
        worker.shutdown().unwrap();
        let reopened = ProfileWorker::start(root, ProfileMode::Normal)
            .await
            .unwrap();
        let (a, b) = reopened
            .client()
            .submit(move |db| {
                (
                    db.photo_marks(media).unwrap().value(),
                    db.photo_marks(sibling).unwrap().value(),
                )
            })
            .unwrap()
            .recv()
            .await
            .unwrap();
        assert_eq!(a, saved.value());
        assert_eq!(b, Default::default());
        reopened.shutdown().unwrap();
    });
    assert_eq!(fs::read(path).unwrap(), IMAGE);
    assert_eq!(fs::read(other).unwrap(), IMAGE);
}
