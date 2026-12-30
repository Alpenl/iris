//! Exercise the same action checks as the source dialog, without opening
//! a native picker or constructing a window.
use super::*;

fn prompt(path: &Path, slot: Option<Slot>, restore_matches: bool) -> Save {
    let (target, name) = target::capture(path).unwrap();
    Save {
        token: CancelToken::new(),
        name,
        stage: Stage::Ready {
            target,
            discard: false,
        },
        slot,
        restore_matches,
        confirmed: 0,
        commands: None,
        _watch: None,
    }
}

fn actions(save: &Save) -> Vec<Action> {
    let mut result = Vec::new();
    save.controls(&mut |action| result.push(action));
    result
}

#[test]
fn discarding_requires_a_distinct_confirmation_and_default_focus_stays_on_cancel() {
    let profile = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let path = output.path().join("selected.bin");
    let writer = persistent(profile.path(), None);
    let client = writer.client();
    let server = retain(client.clone(), &path);

    for matches in [false, true] {
        let mut save = prompt(&path, Some(load(client.clone(), &path)), matches);
        let initial = actions(&save);
        assert!(initial.first() == Some(&Action::CancelSave));
        assert!(initial.contains(&Action::ReviewDiscard));
        assert!(!initial.contains(&Action::Pair(PairAction::Add)));
        assert!(!initial.contains(&Action::DiscardSave));
        assert_eq!(initial.contains(&Action::RestoreSave), matches);
        assert_eq!(
            initial.contains(&Action::Pair(PairAction::AddRestore)),
            matches
        );
        assert!(save.take_target(Start::New).is_none());
        assert!(save.take_target(Start::Discard).is_none());
        if !matches {
            assert!(save.take_target(Start::Restore).is_none());
        }
        save.review_discard();
        assert!(actions(&save) == [Action::CancelSave, Action::DiscardSave]);
        assert!(
            save.description(TOTAL, false)
                .contains(&MAX_READ_BYTES.to_string())
        );
        assert!(save.description(TOTAL, false).contains("无法撤销"));
        assert!(save.target().unwrap().ends_with("selected.bin"));
        assert!(save.take_target(Start::Restore).is_none());
        assert!(save.take_target(Start::New).is_none());
        drop(save);
        assert!(load(client.clone(), &path).saved().is_some());
    }

    let mut save = prompt(&path, Some(load(client.clone(), &path)), true);
    save.review_discard();
    let target = save.take_target(Start::Discard).unwrap();
    assert!(save.take_target(Start::Discard).is_none());
    let slot = save.slot.take().unwrap();
    let (_session, file) = reselect(&server, client.profile_id(), "v1");
    assert_eq!(
        local(&server, || run_at(file, target, slot, Start::Discard)),
        Ok(Outcome::Discarded)
    );
    assert!(!path.exists());
    writer.shutdown().unwrap();
}

#[test]
fn temporary_and_read_only_profiles_cannot_retain_or_reopen_external_prefixes() {
    let profile = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let path = output.path().join("selected.bin");
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        assert!(block_on(ProfileWorker::start(profile.path().to_owned(), mode)).is_err());
    }
    let deny = |client: ProfileClient| {
        assert!(!client.persistent());
        let slot = block_on(Slot::load(
            client,
            &NewFile::selected(&path).unwrap(),
            CancelToken::new(),
            Instant::now() + Duration::from_secs(30),
        ));
        assert!(matches!(slot, Err(DownloadError::CheckpointUnavailable)));
    };
    let transient = block_on(ProfileWorker::start(
        profile.path().to_owned(),
        ProfileMode::Normal,
    ))
    .unwrap();
    deny(transient.client());
    let mut save = prompt(&path, None, false);
    assert!(
        actions(&save)
            == [
                Action::CancelSave,
                Action::ConfirmSave,
                Action::Pair(PairAction::Add)
            ]
    );
    assert!(save.description(TOTAL, false).contains("本次会话"));
    save.review_discard();
    assert!(save.take_target(Start::Discard).is_none());
    assert!(save.take_target(Start::Restore).is_none());
    assert!(save.take_target(Start::New).is_some());
    let id = transient.client().profile_id();
    transient.shutdown().unwrap();

    let (inspect, ()) = block_on(ProfileWorker::start_with(
        Location::Reopen {
            parent: profile.path().to_owned(),
            portable: false,
            expected: Some(id),
            inspect: true,
        },
        ProfileMode::Normal,
        |_, _| ((), None),
    ))
    .unwrap();
    deny(inspect.client());
    inspect.shutdown().unwrap();
    assert_eq!(output.path().read_dir().unwrap().count(), 0);
}

#[test]
fn manual_pause_and_rate_limit_wait_for_separate_resumes_and_only_fetch_the_missing_tail() {
    let output = tempfile::tempdir().unwrap();
    let path = output.path().join("selected.bin");
    let (server, review) = listener();
    let (session, file) = select_at(&server, review, 0, TOTAL, "v1");
    assert!(pause_after_next(Some(&session), 0, 0));
    assert!(!pause_after_next(Some(&session), 0, MAX_READ_BYTES as u64));
    let target = NewFile::selected(&path).unwrap();
    let (send, control) = async_channel::bounded(1);
    let (notify, receive) = async_channel::bounded(1);
    let mut job = Box::pin(worker::save(
        file,
        target,
        Start::New,
        None,
        control,
        &notify,
    ));
    let mut next = || match block_on(futures::future::select(
        job.as_mut(),
        Box::pin(receive.recv()),
    )) {
        futures::future::Either::Left((outcome, _)) => panic!("unexpected completion {outcome:?}"),
        futures::future::Either::Right((event, _)) => event.unwrap(),
    };

    let prefix = format!("0-{}", MAX_READ_BYTES - 1);
    let body = reply(&prefix, TOTAL, &"a".repeat(MAX_READ_BYTES), "no-cache");
    assert!(matches!(
        exchange(&server, &prefix, &body, &mut next),
        Update::More { can_pause: true, confirmed } if confirmed == MAX_READ_BYTES as u64
    ));
    send.try_send(Command::Pause).unwrap();
    assert!(matches!(
        local(&server, &mut next),
        Update::Paused { reason: None, can_retain: false, confirmed } if confirmed == MAX_READ_BYTES as u64
    ));
    assert!(!path.exists());

    send.try_send(Command::Resume).unwrap();
    let tail = format!("{MAX_READ_BYTES}-{}", TOTAL - 1);
    let busy = "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n";
    assert!(matches!(
        exchange(&server, &tail, busy, next),
        Update::Paused {
            reason: Some(DownloadError::WaitingForNetwork),
            can_retain: false,
            confirmed
        } if confirmed == MAX_READ_BYTES as u64
    ));
    assert!(!path.exists());
    send.try_send(Command::Resume).unwrap();
    let end = reply(&tail, TOTAL, "end!", "no-cache");
    assert_eq!(
        exchange(&server, &tail, &end, || block_on(job)),
        Ok(Outcome::Saved)
    );
    drop(session);
    let actual = std::fs::read(path).unwrap();
    assert_eq!(actual.len() as u64, TOTAL);
    assert!(actual[..MAX_READ_BYTES].iter().all(|&byte| byte == b'a'));
    assert_eq!(&actual[MAX_READ_BYTES..], b"end!");
    assert_eq!(output.path().read_dir().unwrap().count(), 1);
}

#[test]
fn a_pause_requested_before_no_store_and_a_withdrawn_paused_source_do_not_request_the_tail() {
    let profile = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let path = output.path().join("selected.bin");
    let writer = persistent(profile.path(), None);
    let client = writer.client();
    for cache in ["no-store", "no-cache"] {
        let (server, review) = listener();
        let (session, file) = select_at(&server, review, client.profile_id(), TOTAL, "v1");
        let slot = load(client.clone(), &path);
        let target = NewFile::selected(&path).unwrap();
        let bounds = format!("0-{}", MAX_READ_BYTES - 1);
        let body = reply(&bounds, TOTAL, &"a".repeat(MAX_READ_BYTES), cache);
        let result = exchange(&server, &bounds, &body, move || {
            block_on(async {
                let (send, control) = async_channel::bounded(1);
                let (notify, receive) = async_channel::bounded(1);
                let job = async move {
                    worker::save(file, target, Start::New, Some(slot), control, &notify).await
                };
                let actions = async {
                    assert!(matches!(
                        receive.recv().await,
                        Ok(Update::More {confirmed, can_pause})
                            if confirmed == MAX_READ_BYTES as u64 && can_pause == (cache == "no-cache")
                    ));
                    send.send(Command::Pause).await.unwrap();
                    if cache == "no-cache" {
                        assert!(matches!(
                            receive.recv().await,
                            Ok(Update::Paused {
                                can_retain: true,
                                ..
                            })
                        ));
                        drop(session);
                        assert!(send.is_closed());
                    } else {
                        assert!(receive.recv().await.is_err());
                    }
                };
                futures::join!(job, actions).0
            })
        });
        if cache == "no-store" {
            assert_eq!(result, Err(DownloadError::NotResumable));
        } else {
            assert_eq!(result, Err(DownloadError::Read(ReadError::Revoked)));
        }
        assert_eq!(output.path().read_dir().unwrap().count(), 0);
        assert!(load(client.clone(), &path).saved().is_none());
    }
    writer.shutdown().unwrap();
}
