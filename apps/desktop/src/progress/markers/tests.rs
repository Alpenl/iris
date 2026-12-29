use super::*;
use crate::{profile::ProfileWorker, progress::History};
use futures::executor::block_on;
use iris_app::State;
use iris_data::{ProfileMode, library::AuthorizedFile};
use tempfile::TempDir;

#[test]
fn real_profile_marker_cas_survives_restart_and_never_overwrites_a_different_cut() {
    let parent = TempDir::new().unwrap();
    let directory = TempDir::new().unwrap();
    let path = directory.path().canonicalize().unwrap().join("markers.mkv");
    std::fs::write(&path, b"sample index entry").unwrap();
    block_on(async {
        let mut previous = None;
        let mut retired = None;
        for pass in 0..=1 {
            let worker = ProfileWorker::start(parent.path().into(), ProfileMode::Normal)
                .await
                .unwrap();
            let client = worker.client();
            let location = path.clone();
            let media = client
                .submit(move |db| {
                    let dir = location.parent().unwrap();
                    let mut index = LibraryIndex::open(db).unwrap();
                    if pass == 0 {
                        let file = AuthorizedFile {
                            path: location.clone(),
                            captured: None,
                        };
                        let scan = index.revision().scan(dir, [Ok(file)]).unwrap();
                        index.publish(db, scan).unwrap();
                    }
                    index.local_files(dir).next().unwrap().0
                })
                .unwrap()
                .recv()
                .await
                .unwrap();
            let mut history = History::new(client.clone());
            let mut player = Player::default();
            let open = player.open(path.clone()).unwrap();
            let target = history
                .target(ProfileMode::Normal, media, open.id())
                .unwrap();
            let tracking = if pass == 0 {
                None
            } else {
                Some(
                    history
                        .begin(&player, target, &open, None, |_| None)
                        .unwrap()
                        .await
                        .unwrap(),
                )
            };
            let tracker = Access {
                client: &client,
                tracking: tracking.as_ref(),
            };
            let state = State {
                duration: Some(Duration::from_secs(60)),
                position: Duration::from_millis(7810),
                can_step_frames: true,
                ..State::default()
            };
            assert!(player.observe(target.load, state));
            let row = tracker
                .load_markers(&player, target)
                .unwrap()
                .await
                .unwrap();
            let parsed = row.decode(target, &player).unwrap();
            assert_eq!(parsed.items().len(), pass * 2);
            if pass == 0 {
                for format in [Format::Markdown, Format::Ffmetadata] {
                    assert_eq!(
                        row.render(format, &player, None, &[]),
                        Err(RenderError::Unavailable)
                    );
                    assert_eq!(
                        row.render(format, &player, Some("gone"), &[Duration::ZERO]),
                        Err(RenderError::Unavailable)
                    );
                    assert!(row.render(format, &player, None, &[Duration::ZERO]).is_ok());
                }
                let (_, write) = tracker.add_marker(&player, target, &row).unwrap();
                let written = write.await.unwrap();
                assert_eq!(
                    written.decode(target, &player).unwrap().items()[0].position_ms,
                    7810
                );
                let (held, lost) = tracker.add_marker(&player, target, &row).unwrap();
                assert!(matches!(lost.await, Err(DbError::Conflict)));
                assert!(player.observe(
                    target.load,
                    State {
                        position: Duration::from_secs(40),
                        ..state
                    }
                ));
                let retried = tracker
                    .retry_marker(&player, target, &written, &held)
                    .unwrap()
                    .await
                    .unwrap();
                let marks = retried.decode(target, &player).unwrap();
                let [peer, local] = marks.items() else {
                    panic!("lost retained draft")
                };
                assert_ne!(peer.id, local.id);
                assert_eq!((peer.position_ms, local.position_ms), (7810, 7810));
                assert!(matches!(
                    tracker
                        .retry_marker(&player, target, &written, &held)
                        .unwrap()
                        .await,
                    Err(DbError::Conflict)
                ));
                let history_rows = client
                    .submit(|db| db.list(Collection::Progress, "").unwrap().len())
                    .unwrap()
                    .recv()
                    .await
                    .unwrap();
                assert_eq!(history_rows, 0, "explicit markers do not turn resume on");
                previous = Some(written);
                retired = Some(held);
            } else {
                assert_eq!(parsed.items()[0].position_ms, 7810);
                assert!(previous.as_ref().unwrap().decode(target, &player).is_none());
                assert!(
                    tracker
                        .retry_marker(&player, target, &row, retired.as_ref().unwrap())
                        .is_none()
                );
                check_marker_exports(&tracker, &player, target, &row).await;
                let changed = path.clone();
                std::fs::write(&changed, b"different cut, same name").unwrap();
                client
                    .submit(move |db| {
                        let mut index = LibraryIndex::open(db).unwrap();
                        let file = AuthorizedFile {
                            path: changed.clone(),
                            captured: None,
                        };
                        let scan = index
                            .revision()
                            .scan(changed.parent().unwrap(), [Ok(file)])
                            .unwrap();
                        index.publish(db, scan).unwrap();
                    })
                    .unwrap()
                    .recv()
                    .await
                    .unwrap();
                assert!(matches!(
                    tracker.add_marker(&player, target, &row).unwrap().1.await,
                    Err(DbError::Stale)
                ));
            }
            for mode in [ProfileMode::Safe, ProfileMode::Private] {
                let denied = Target { mode, ..target };
                assert!(tracker.load_markers(&player, denied).is_none());
                assert!(
                    tracker
                        .finish_markers(
                            &player,
                            denied,
                            &row,
                            iris_base::rt::CancelToken::new(),
                            None
                        )
                        .is_none()
                );
            }
            player.close();
            assert!(
                tracker
                    .finish_markers(
                        &player,
                        target,
                        &row,
                        iris_base::rt::CancelToken::new(),
                        None
                    )
                    .is_none()
            );
            assert!(tracker.add_marker(&player, target, &row).is_none());
            drop(history);
            worker.shutdown().unwrap();
        }
    });
}

/// Three paused-frame writes have the same link but independent selections.
/// Stage the first export before another window's append, then try to publish it.
async fn check_marker_exports(access: &Access<'_>, player: &Player, target: Target, old: &Row) {
    let dir = TempDir::new().unwrap();
    let file = dir.path().canonicalize().unwrap().join("example.md");
    let cancel = iris_base::rt::CancelToken::new();
    let stale = Format::Markdown.stage(&file, "stale", &cancel).unwrap();
    let row = access
        .add_marker(player, target, old)
        .unwrap()
        .1
        .await
        .unwrap();
    assert_eq!(
        access
            .finish_markers(player, target, old, cancel.clone(), Some(stale))
            .unwrap()
            .await,
        Err(DbError::Conflict)
    );
    assert!(!file.exists());
    let markers = row.decode(target, player).unwrap();
    let [first, second, third] = markers.items() else {
        panic!("lost a same-time annotation")
    };
    assert_ne!(first.id, second.id);
    assert_ne!(second.id, third.id);
    assert_eq!(markers.neighbor(&second.id, true), Some(third));
    assert_eq!(markers.neighbor(&first.id, true), Some(second));
    assert_eq!(markers.neighbor(&second.id, false), Some(first));
    for (item, number) in [(first, 1), (second, 2), (third, 3)] {
        assert_eq!(
            markers.seek(target.media, &item.id),
            Some(iris_app::Action::Seek(Duration::from_millis(7810)))
        );
        let single = row
            .render(Format::Markdown, player, Some(&item.id), &[Duration::ZERO])
            .unwrap();
        assert!(single.contains(&format!("Marker {number}\n")));
        assert_eq!(single.matches("#t=7810&media=").count(), 1);
        assert!(!single.contains("## Chapters"));
        let ff = row
            .render(Format::Ffmetadata, player, Some(&item.id), &[])
            .unwrap();
        assert!(ff.contains(&format!("title=Marker {number}\n")));
        assert_eq!(ff.matches("[CHAPTER]").count(), 1);
    }
    assert_eq!(
        row.render(Format::Markdown, player, Some("gone"), &[]),
        Err(RenderError::Unavailable)
    );
    let chapters = [Duration::from_millis(2000)];
    let all = row
        .render(Format::Markdown, player, None, &chapters)
        .unwrap();
    assert_eq!(
        all.matches(&format!("#t=7810&media={}", row.digest))
            .count(),
        3
    );
    assert!(all.contains(&format!("#t=2000&media={}", row.digest)));
    assert!(!all.contains("markers.mkv"));
    let ff = row
        .render(Format::Ffmetadata, player, None, &chapters)
        .unwrap();
    assert!(ff.starts_with(&format!(";FFMETADATA1\nmedia={}\n", row.digest)));
    assert_eq!(ff.matches("\nSTART=7810\n").count(), 3);
    assert!(ff.contains("START=2000\nEND=7810\n"));

    let retired = iris_base::rt::CancelToken::new();
    let stage = Format::Markdown.stage(&file, &all, &retired).unwrap();
    retired.cancel();
    assert_eq!(
        access
            .finish_markers(player, target, &row, retired, Some(stage))
            .unwrap()
            .await,
        Err(DbError::Stale)
    );
    assert!(!file.exists());
    assert!(Format::Ffmetadata.stage(&file, &ff, &cancel).is_err());
    let metadata = file.with_extension("ffmetadata");
    let stage = Format::Ffmetadata.stage(&metadata, &ff, &cancel).unwrap();
    std::fs::write(&metadata, "another writer").unwrap();
    assert_eq!(
        access
            .finish_markers(player, target, &row, cancel.clone(), Some(stage))
            .unwrap()
            .await,
        Err(DbError::Storage)
    );
    assert_eq!(
        std::fs::read_to_string(&metadata).unwrap(),
        "another writer"
    );
    let destination = file.with_file_name("verified.ffmetadata");
    let stage = Format::Ffmetadata
        .stage(&destination, &ff, &cancel)
        .unwrap();
    access
        .finish_markers(player, target, &row, cancel.clone(), Some(stage))
        .unwrap()
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&destination).unwrap(), ff);
    let stage = Format::Markdown.stage(&file, &all, &cancel).unwrap();
    access
        .finish_markers(player, target, &row, cancel.clone(), Some(stage))
        .unwrap()
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), all);
    assert!(Format::Markdown.stage(&file, "overwrite", &cancel).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), all);
    check_saved_label(access, player, target, &row).await;
}

/// A valid label consisting only of whitespace must not turn into an ordinal
/// between a writer read, a single-item copy and publication to a new file.
async fn check_saved_label(access: &Access<'_>, player: &Player, target: Target, row: &Row) {
    let mut all = row.decode(target, player).unwrap();
    let id = "spaces";
    let label = "\t \n";
    assert!(target.add_marker(
        player,
        &row.digest,
        &mut all,
        id.into(),
        label.into(),
        Some(iris_app::resume::ColorLabel::Blue),
    ));
    access
        .commit_markers(player, target, row, all)
        .unwrap()
        .await
        .unwrap();
    let saved = access.load_markers(player, target).unwrap().await.unwrap();
    let dir = TempDir::new().unwrap();
    let folder = dir.path().canonicalize().unwrap();
    let token = iris_base::rt::CancelToken::new();
    for format in [Format::Markdown, Format::Ffmetadata] {
        let copy = saved
            .render(format, player, Some(id), &[Duration::ZERO])
            .unwrap();
        let digest = &saved.digest;
        let expected = match format {
            Format::Markdown => format!(
                "# Media Markers\n\n## Markers\n- [00:07.810](#t=7810&media={digest}) [blue] &#9;&#32;&#10;\n"
            ),
            Format::Ffmetadata => format!(
                ";FFMETADATA1\nmedia={digest}\n\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=7810\nEND=7810\ntitle=\t \\\n\n"
            ),
        };
        assert_eq!(copy, expected);
        let path = folder.join(format.file_name());
        let output = format.stage(&path, &copy, &token).unwrap();
        access
            .finish_markers(player, target, &saved, token.clone(), Some(output))
            .unwrap()
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), expected.as_bytes());
    }
    let current = access.load_markers(player, target).unwrap().await.unwrap();
    assert_eq!(current.record, saved.record);
    check_ambiguous_batch(access, player, target, &current).await;
}

async fn check_ambiguous_batch(access: &Access<'_>, player: &Player, target: Target, row: &Row) {
    // Same frame as the existing marks. The ID sorts before them.
    let id = "edge";
    let mut all = row.decode(target, player).unwrap();
    assert!(target.add_marker(
        player,
        &row.digest,
        &mut all,
        id.into(),
        "原文\\".into(),
        None
    ));
    let count = all.items().len();
    access
        .commit_markers(player, target, row, all)
        .unwrap()
        .await
        .unwrap();
    let snapshot = access.load_markers(player, target).unwrap().await.unwrap();
    assert_eq!(
        snapshot.render(Format::Ffmetadata, player, None, &[]),
        Err(RenderError::TitleContinuation)
    );
    let markdown = snapshot
        .render(Format::Markdown, player, None, &[])
        .unwrap();
    assert_eq!(markdown.matches("#t=7810&media=").count(), count);
    assert!(markdown.contains("原文\\\\\n"));
    let single = snapshot
        .render(
            Format::Ffmetadata,
            player,
            Some(id),
            &[Duration::from_secs(9)],
        )
        .unwrap();
    assert_eq!(single.matches("[CHAPTER]").count(), 1);
    assert!(single.ends_with("title=原文\\\\"));
    let directory = TempDir::new().unwrap();
    let output = directory
        .path()
        .canonicalize()
        .unwrap()
        .join("single.ffmetadata");
    let token = iris_base::rt::CancelToken::new();
    let stage = Format::Ffmetadata.stage(&output, &single, &token).unwrap();
    access
        .finish_markers(player, target, &snapshot, token, Some(stage))
        .unwrap()
        .await
        .unwrap();
    assert_eq!(std::fs::read(&output).unwrap(), single.as_bytes());
    let current = access.load_markers(player, target).unwrap().await.unwrap();
    assert_eq!(current.record, snapshot.record);
}
