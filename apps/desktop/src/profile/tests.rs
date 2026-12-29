use super::*;
use futures::executor::block_on;
use iris_data::db::{Change, Collection};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tempfile::TempDir;

fn open(dir: &TempDir) -> ProfileWorker {
    block_on(ProfileWorker::start(
        dir.path().to_owned(),
        ProfileMode::Normal,
    ))
    .unwrap()
}

#[test]
fn restricted_windows_never_create_profile_files() {
    let dir = TempDir::new().unwrap();
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        let result = block_on(ProfileWorker::start(dir.path().to_owned(), mode));
        assert!(matches!(result, Err(SubmitError::Disabled)));
    }
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn clients_share_one_managed_sqlite_writer_and_shutdown_releases_its_lock() {
    let dir = TempDir::new().unwrap();
    let worker = open(&dir);
    let again = block_on(ProfileWorker::start(
        dir.path().to_owned(),
        ProfileMode::Normal,
    ));
    assert!(matches!(again, Err(SubmitError::Busy)));
    let first = worker.client();
    let second = worker.client();
    let session = first.session_id();
    let profile = first.profile_id();
    let pending = first
        .submit(move |db| {
            assert_eq!(
                thread::current().name(),
                Some(ThreadRole::ProfileWriter.base_name())
            );
            assert_eq!(profile, db.profile_id());
            let revision = db.commit(
                session,
                &[Change {
                    collection: Collection::Queue,
                    key: "now",
                    expected: None,
                    value: b"track",
                }],
            );
            (thread::current().id(), revision)
        })
        .unwrap();
    let read = second
        .submit(|db| (thread::current().id(), db.get(Collection::Queue, "now")))
        .unwrap();
    worker.shutdown().unwrap();
    let (background, revision) = block_on(pending.recv()).unwrap();
    assert_ne!(background, thread::current().id());
    assert_eq!(revision, Ok(1));
    let (reader, value) = block_on(read.recv()).unwrap();
    assert_eq!(reader, background);
    assert_eq!(value.unwrap().unwrap().value, b"track");
    assert!(matches!(first.submit(|_| ()), Err(SubmitError::Closed)));

    let reopened = open(&dir);
    let current = reopened.client();
    assert_eq!(current.profile_id(), profile);
    assert_ne!(current.session_id(), session);
    let late = current
        .submit(move |db| {
            db.commit(
                session,
                &[Change {
                    collection: Collection::Queue,
                    key: "now",
                    expected: Some(1),
                    value: b"late",
                }],
            )
        })
        .unwrap();
    assert_eq!(block_on(late.recv()).unwrap(), Err(DbError::Stale));
    reopened.shutdown().unwrap();
}

fn block_writer(client: &ProfileClient) -> (Pending<()>, mpsc::Sender<()>) {
    let (started, waiting) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let pending = client
        .submit(move |_| {
            started.send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(5)).unwrap();
        })
        .unwrap();
    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    (pending, release)
}

#[test]
fn bounded_admission_and_dropped_receivers_skip_unstarted_work() {
    let dir = TempDir::new().unwrap();
    let worker = open(&dir);
    let client = worker.client();
    let (inflight, release) = block_writer(&client);
    let changed = Arc::new(AtomicBool::new(false));
    let queued: Vec<_> = (0..CAPACITY)
        .map(|_| {
            let changed = changed.clone();
            client
                .submit(move |_| changed.store(true, Ordering::Release))
                .unwrap()
        })
        .collect();
    assert!(matches!(client.submit(|_| ()), Err(SubmitError::Busy)));
    drop(queued);
    release.send(()).unwrap();
    block_on(inflight.recv()).unwrap();
    worker.shutdown().unwrap();
    assert!(!changed.load(Ordering::Acquire));
}

#[test]
fn cancellation_closes_admission_and_discards_only_unstarted_work() {
    let dir = TempDir::new().unwrap();
    let worker = open(&dir);
    let client = worker.client();
    let (inflight, release) = block_writer(&client);
    let waiting = client.submit(|_| true).unwrap();
    worker.service.cancel();
    assert!(matches!(client.submit(|_| ()), Err(SubmitError::Closed)));
    release.send(()).unwrap();
    worker.shutdown().unwrap();
    block_on(inflight.recv()).unwrap();
    assert_eq!(block_on(waiting.recv()), Err(SubmitError::Closed));
}

#[test]
fn failed_open_releases_the_profile_before_reporting_the_error() {
    let dir = TempDir::new().unwrap();
    let path = {
        let profile = Profile::open(dir.path(), ProfileMode::Normal).unwrap();
        profile.root().unwrap().join("library.sqlite3")
    };
    std::fs::write(&path, b"broken").unwrap();
    let result = block_on(ProfileWorker::start(
        dir.path().to_owned(),
        ProfileMode::Normal,
    ));
    assert!(matches!(
        result,
        Err(SubmitError::Storage(DbError::Corrupt))
    ));
    let profile = Profile::open(dir.path(), ProfileMode::Normal).unwrap();
    assert_eq!(profile.root().unwrap().join("library.sqlite3"), path);
    assert_eq!(std::fs::read(path).unwrap(), b"broken");
}

#[cfg(panic = "unwind")]
#[test]
fn failed_worker_releases_all_waiters_even_if_clients_remain() {
    let dir = TempDir::new().unwrap();
    let worker = open(&dir);
    let client = worker.client();
    let (inflight, release) = block_writer(&client);
    let failed = client
        .submit::<()>(|_| panic!("synthetic job failure"))
        .unwrap();
    let waiting = client.submit(|_| true).unwrap();
    release.send(()).unwrap();
    assert_eq!(worker.shutdown(), Err(SubmitError::Worker));
    block_on(inflight.recv()).unwrap();
    assert_eq!(block_on(failed.recv()), Err(SubmitError::Closed));
    assert_eq!(block_on(waiting.recv()), Err(SubmitError::Closed));
    assert!(matches!(client.submit(|_| ()), Err(SubmitError::Closed)));
    open(&dir).shutdown().unwrap();
}

#[test]
fn final_save_waits_without_blocking_and_cancelling_waits_does_not_submit() {
    use futures::FutureExt;
    let dir = TempDir::new().unwrap();
    let worker = open(&dir);
    let client = worker.client();
    let (inflight, release) = block_writer(&client);
    let accepted: Vec<_> = (0..CAPACITY)
        .map(|_| client.submit(|_| ()).unwrap())
        .collect();
    let cancelled = Arc::new(AtomicBool::new(false));
    let signal = cancelled.clone();
    let mut discarded =
        Box::pin(client.submit_wait(move |_| signal.store(true, Ordering::Release)));
    assert!(discarded.as_mut().now_or_never().is_none());
    drop(discarded);
    let mut final_save = Box::pin(client.submit_wait(|db| db.session_id()));
    assert!(final_save.as_mut().now_or_never().is_none());
    release.send(()).unwrap();
    let reply = block_on(final_save).unwrap();
    worker.shutdown().unwrap();
    block_on(inflight.recv()).unwrap();
    for pending in accepted {
        block_on(pending.recv()).unwrap();
    }
    assert_eq!(block_on(reply.recv()).unwrap(), client.session_id());
    assert!(!cancelled.load(Ordering::Acquire));
    assert!(matches!(
        block_on(client.submit_wait(|_| ())),
        Err(SubmitError::Closed)
    ));
}

#[test]
fn shutdown_callback_retains_the_open_profile_on_its_writer() {
    let dir = TempDir::new().unwrap();
    let (worker, finished) = block_on(ProfileWorker::start_with(
        dir.path().to_owned(),
        ProfileMode::Normal,
        |profile, _| {
            let (send, done) = mpsc::channel();
            let finish: Finish<'_> = Box::new(move |_| {
                profile.root()?;
                send.send((profile.session_id(), thread::current().id()))
                    .unwrap();
                Ok(())
            });
            (done, Some(finish))
        },
    ))
    .unwrap();
    assert!(matches!(
        finished.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    let request = worker
        .client()
        .submit(|db| (db.session_id(), thread::current().id()))
        .unwrap();
    worker.shutdown().unwrap();
    assert_eq!(
        finished.try_recv().unwrap(),
        block_on(request.recv()).unwrap()
    );
}

#[test]
fn reopening_checks_identity_and_never_falls_back_to_a_new_database() {
    let dir = TempDir::new().unwrap();
    let worker = open(&dir);
    let id = worker.client().profile_id();
    let reopen = |id, inspect| {
        block_on(ProfileWorker::start_with(
            Location::Reopen {
                parent: dir.path().to_owned(),
                portable: false,
                expected: Some(id),
                inspect,
            },
            ProfileMode::Normal,
            |_, _| ((), None),
        ))
    };
    assert!(matches!(reopen(id, true), Err(SubmitError::Busy)));
    worker.shutdown().unwrap();
    assert!(matches!(
        reopen(id + 1, false),
        Err(SubmitError::Storage(DbError::Stale))
    ));
    let (reader, ()) = reopen(id, true).unwrap();
    let pending = reader
        .client()
        .submit(|db| {
            db.commit(
                db.session_id(),
                &[Change {
                    collection: Collection::Queue,
                    key: "active",
                    expected: None,
                    value: b"item",
                }],
            )
        })
        .unwrap();
    assert_eq!(block_on(pending.recv()).unwrap(), Err(DbError::ReadOnly));
    reader.shutdown().unwrap();
    let (writer, ()) = reopen(id, false).unwrap();
    let path = writer
        .client()
        .submit(|db| db.profile().root().unwrap().join("library.sqlite3"))
        .unwrap();
    let path = block_on(path.recv()).unwrap();
    writer.shutdown().unwrap();
    std::fs::rename(&path, dir.path().join("saved.sqlite3")).unwrap();
    assert!(reopen(id, false).is_err());
    assert!(!path.exists());
}

#[test]
fn independent_window_edits_and_final_layout_share_one_revision_history() {
    let dir = TempDir::new().unwrap();
    let (worker, base) = block_on(ProfileWorker::start_with(
        dir.path().to_owned(),
        ProfileMode::Normal,
        |_, config| {
            let base = config.unwrap().revision();
            let finish: Finish<'_> = Box::new(move |config| {
                config
                    .unwrap()
                    .commit(base, &[Preference::AlwaysOnTopMode("always".into())])?;
                Ok(())
            });
            (base, Some(finish))
        },
    ))
    .unwrap();
    let first = worker.client();
    let second = worker.client();
    let a = first
        .edit_preferences(base, vec![Preference::SeekStep(7.5)])
        .unwrap();
    let b = second
        .edit_preferences(base, vec![Preference::SimultaneousPlayback(false)])
        .unwrap();
    let stale = second
        .edit_preferences(base, vec![Preference::SeekStep(12.)])
        .unwrap();
    // Even replies not yet polled run before the final layout callback.
    worker.shutdown().unwrap();
    let (_, only_a) = block_on(a.recv()).unwrap().unwrap();
    let (_, both) = block_on(b.recv()).unwrap().unwrap();
    assert_eq!(only_a.seek_step, 7.5);
    assert!(only_a.simultaneous_playback);
    assert_eq!(both.seek_step, 7.5);
    assert!(!both.simultaneous_playback);
    assert_eq!(
        block_on(stale.recv()).unwrap().unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert!(matches!(
        first.edit_preferences(base, vec![Preference::SeekStep(1.)]),
        Err(SubmitError::Closed)
    ));

    let (worker, current) = block_on(ProfileWorker::start_with(
        dir.path().to_owned(),
        ProfileMode::Normal,
        |_, config| (config.unwrap().preferences().clone(), None),
    ))
    .unwrap();
    assert_eq!(current.seek_step, 7.5);
    assert!(!current.simultaneous_playback);
    assert_eq!(current.always_on_top_mode, "always");
    let late = worker
        .client()
        .edit_preferences(base, vec![Preference::ResumePlayback(false)])
        .unwrap();
    assert_eq!(
        block_on(late.recv()).unwrap().unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    worker.shutdown().unwrap();
}
