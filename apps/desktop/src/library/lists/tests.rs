use super::*;
use iris_app::{
    Player,
    playlist::PlaybackMode,
    resume::{ContentId, ContentRevision, ProfileId},
};
use iris_data::{Profile, ProfileMode};

#[test]
fn a_reordered_duplicate_is_not_a_stale_selection_or_a_new_checkpoint() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let media = MediaKey {
        profile: ProfileId(db.profile_id()),
        content: ContentId(19),
        revision: ContentRevision(1),
    };
    let mut first = PlaylistStore::create(
        &mut db,
        "片单".into(),
        vec![Track::from(media), Track::from(media)],
    )
    .unwrap();
    let selected = first.list().select(1).unwrap();
    let other = first.list().select(0).unwrap();
    let position = PlaylistCheckpoint {
        selected,
        order: PlaybackMode::Next,
        looping: false,
    };
    let stale = first.revision();
    first.save_checkpoint(&mut db, Some(position)).unwrap();
    let token = CancelToken::new();
    assert!(matches!(
        execute(
            &mut db,
            Job::Save(
                PlaylistCheckpoint {
                    selected: other,
                    ..position
                },
                stale
            ),
            &token
        ),
        Err(DbError::Conflict)
    ));
    let Page::List(current) =
        execute(&mut db, Job::Move(selected, Some(other.row)), &token).unwrap()
    else {
        panic!("the result must keep the named selection")
    };
    assert_eq!(current.list().select(0).unwrap().row, selected.row);
    assert!(matches!(
        execute(&mut db, Job::Open(selected.version), &token),
        Err(DbError::Conflict)
    ));
    assert!(matches!(
        execute(&mut db, Job::Move(other, None), &token),
        Err(DbError::Conflict)
    ));
    let version = current.list().version();
    drop(db);
    drop(profile);
    let restored = Profile::reopen(&root, ProfileMode::Normal, false).unwrap();
    let mut reopened = Database::open_current(&restored).unwrap();
    let Page::List(list) = execute(&mut reopened, Job::Open(version), &token).unwrap() else {
        panic!()
    };
    let saved = list.checkpoint().unwrap();
    assert_eq!(saved.selected.row, selected.row);
    assert_eq!(list.list().rows().len(), 2);
    let mut player = Player::default();
    let request = player.resume_playlist(list.list(), saved).unwrap();
    assert_eq!(request.media(), media);
    assert_eq!(player.queue_target(), Some(0));
    assert!(
        player.playlist_checkpoint().is_none(),
        "unconfirmed loads cannot advance the position"
    );
    token.cancel();
    assert!(execute(&mut reopened, Job::Move(saved.selected, None), &token).is_err());
    let current = PlaylistStore::open(&reopened, version.id).unwrap().unwrap();
    assert_eq!(current.list().version(), version);
    assert_eq!(current.checkpoint(), Some(saved));
}

#[test]
fn a_granted_insert_returns_to_the_next_duplicate_without_changing_the_named_list() {
    use crate::{library, profile::ProfileWorker};
    use futures::executor::block_on;
    use iris_app::{QueueAction, QueueStep, State, playlist::PlaylistGrant};
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let first = root.join("first");
    let second = root.join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let file = first.join("one.mp4");
    let extra = second.join("two.mp4");
    fs::write(&file, b"clip-one").unwrap();
    fs::write(&extra, b"clip-two").unwrap();

    block_on(async {
        let worker = ProfileWorker::start(root, ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let token = CancelToken::new();
        let (_, keys) = library::prepare(&client, first, token.clone())
            .await
            .unwrap()
            .publish(&client)
            .await
            .unwrap();
        let main = keys[1].unwrap();
        let (_, keys) = library::prepare(&client, second, token.clone())
            .await
            .unwrap()
            .publish(&client)
            .await
            .unwrap();
        let insert = keys[1].unwrap();
        let submit = |job, source| run(client.clone(), job, source, token.clone());
        let create = || Job::Create("片单".into(), Track::from(main));
        assert!(matches!(submit(create(), None).await, Err(DbError::Stale)));
        assert!(matches!(
            submit(create(), Some((insert, extra.clone()))).await,
            Err(DbError::Stale)
        ));
        let Page::List(list) = submit(create(), Some((main, file.clone()))).await.unwrap() else {
            panic!()
        };
        let old = list.list().version();
        let Page::List(current) = submit(
            Job::Append(old, Track::from(main)),
            Some((main, file.clone())),
        )
        .await
        .unwrap() else {
            panic!()
        };
        assert!(matches!(
            submit(Job::Open(old), None).await,
            Err(DbError::Conflict)
        ));
        let list = current.list();
        let start = list.select(0).unwrap();
        assert_ne!(start.row, list.select(1).unwrap().row);
        let mut player = Player::default();
        let request = player.play_playlist(list, start).unwrap();
        let (index, verified) = library::resolve_entry(&client, file.clone(), token.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(verified, main);
        let load = player
            .resolve_playlist(request, index.view(), PlaylistGrant::Local(file.clone()))
            .unwrap()
            .id();
        assert!(player.observe(load, State::default()));
        let saved = player.playlist_checkpoint().unwrap();
        assert_eq!(saved.selected, start);
        assert!(player.play_next(load, main.profile, &[insert]).is_ok());
        let Some(QueueAction::Resolve(request)) = player.step_queue(QueueStep::Next) else {
            panic!()
        };
        assert_eq!(request.media(), insert);
        let inserted = player
            .resolve_playlist(request, index.view(), PlaylistGrant::Local(extra.clone()))
            .unwrap()
            .id();
        assert!(player.observe(inserted, State::default()));
        assert_eq!(player.playlist_checkpoint(), Some(saved));
        assert!(player.play_next(load, main.profile, &[insert]).is_err());
        let Some(QueueAction::Resolve(next)) = player.step_queue(QueueStep::Next) else {
            panic!()
        };
        assert_eq!(next.media(), main);
        let resumed = player
            .resolve_playlist(next, index.view(), PlaylistGrant::Local(file))
            .unwrap()
            .id();
        assert!(player.observe(resumed, State::default()));
        assert_eq!(
            player.playlist_checkpoint().unwrap().selected,
            list.select(1).unwrap()
        );
        fs::write(&extra, b"new-take").unwrap();
        assert!(matches!(
            submit(
                Job::Append(list.version(), Track::from(insert)),
                Some((insert, extra))
            )
            .await,
            Err(DbError::Stale)
        ));
        let Page::List(reopened) = submit(Job::Open(list.version()), None).await.unwrap() else {
            panic!()
        };
        assert_eq!(reopened.list().rows().len(), 2);
        assert!(
            reopened
                .list()
                .rows()
                .iter()
                .all(|row| row.track.media == main)
        );
        worker.shutdown().unwrap();
    });
}
