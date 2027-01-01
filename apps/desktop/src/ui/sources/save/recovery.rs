//! Exercise the real profile writer, anonymous PROPFIND, range reader, worker
//! and on-disk stage across two independent profile and source sessions.
use super::*;
use crate::{
    profile::{Location, ProfileWorker},
    ui::sources::session::{
        Review, Selection, Session,
        tests::{
            exchange, listener,
            save::{local, reply, select_at},
        },
    },
};
use futures::executor::block_on;
use iris_app::{
    download::Download,
    resources::{MAX_READ_BYTES, ReadPurpose},
};
use iris_data::{ProfileMode, db::Collection};
use std::{
    net::TcpListener,
    time::{Duration, Instant},
};

mod conflicts;
mod decisions;
mod readers;

const TOTAL: u64 = MAX_READ_BYTES as u64 + 4;

pub(super) fn persistent(parent: &Path, expected: Option<u64>) -> ProfileWorker {
    let location = if expected.is_some() {
        Location::Reopen {
            parent: parent.to_owned(),
            portable: false,
            expected,
            inspect: false,
        }
    } else {
        Location::Create {
            parent: parent.to_owned(),
            portable: false,
        }
    };
    let (writer, ()) = block_on(ProfileWorker::start_with(
        location,
        ProfileMode::Normal,
        |_, _| ((), None),
    ))
    .unwrap();
    assert!(writer.client().persistent());
    writer
}

pub(super) fn load(client: ProfileClient, path: &Path) -> Slot {
    block_on(Slot::load(
        client,
        &NewFile::selected(path).unwrap(),
        CancelToken::new(),
        Instant::now() + Duration::from_secs(120),
    ))
    .unwrap()
}

fn reselect(server: &TcpListener, profile: u64, revision: &str) -> (Session, Selection) {
    let url = format!("http://{}/dav", server.local_addr().unwrap());
    select_at(server, Review::new(&url).unwrap(), profile, TOTAL, revision)
}

fn retain(client: ProfileClient, path: &Path) -> TcpListener {
    let (server, review) = listener();
    let (session, file) = select_at(&server, review, client.profile_id(), TOTAL, "v1");
    let target = NewFile::selected(path).unwrap();
    let slot = load(client.clone(), path);
    assert!(slot.saved().is_none());
    let bounds = format!("0-{}", MAX_READ_BYTES - 1);
    let body = reply(&bounds, TOTAL, &"a".repeat(MAX_READ_BYTES), "no-cache");
    let result = exchange(&server, &bounds, &body, move || {
        block_on(async {
            let (send, control) = async_channel::bounded(1);
            let (events, receive) = async_channel::bounded(1);
            let job = async move {
                worker::save(file, target, Start::New, Some(slot), control, &events).await
            };
            let actions = async {
                assert!(matches!(
                    receive.recv().await,
                    Ok(Update::More {
                        can_pause: true,
                        ..
                    })
                ));
                send.send(Command::Pause).await.unwrap();
                assert!(matches!(
                    receive.recv().await,
                    Ok(Update::Paused {
                        can_retain: true,
                        ..
                    })
                ));
                send.send(Command::Keep).await.unwrap();
            };
            futures::join!(job, actions).0
        })
    });
    assert_eq!(result, Ok(Outcome::Retained));
    drop(session);
    assert!(!path.exists());
    let rows = block_on(
        client
            .submit(|db| db.list(Collection::Queue, "download/"))
            .unwrap()
            .recv(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(rows.len(), 1);
    let bytes = std::str::from_utf8(&rows[0].1.value).unwrap();
    for secret in [
        "http:",
        "/dav",
        "127.0.0.1",
        "opaque",
        "selected.bin",
        "\\\"v1\\\"",
        "If-Match",
    ] {
        assert!(!bytes.contains(secret));
        assert!(!rows[0].0.contains(secret));
    }
    server
}

pub(super) fn retained_fixture() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    std::path::PathBuf,
    ProfileWorker,
    TcpListener,
) {
    let profile = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let path = output.path().join("selected.bin");
    let worker = persistent(profile.path(), None);
    let server = retain(worker.client(), &path);
    (profile, output, path, worker, server)
}

pub(super) fn run(
    file: Selection,
    path: &Path,
    slot: Slot,
    start: Start,
) -> Result<Outcome, DownloadError> {
    run_at(file, NewFile::selected(path).unwrap(), slot, start)
}

fn run_at(
    file: Selection,
    target: NewFile,
    slot: Slot,
    start: Start,
) -> Result<Outcome, DownloadError> {
    let (_send, control) = async_channel::bounded(1);
    let (events, receive) = async_channel::bounded(1);
    drop(receive); // The requested final step must not wait on a hidden prompt.
    block_on(worker::save(
        file,
        target,
        start,
        Some(slot),
        control,
        &events,
    ))
}

#[test]
fn reapprove_reselect_and_rehash_before_only_the_tail_can_be_requested() {
    let (profile, output, path, first, server) = retained_fixture();
    let client = first.client();
    let stored = load(client.clone(), &path);
    assert_eq!(stored.saved().unwrap().confirmed(), MAX_READ_BYTES as u64);
    first.shutdown().unwrap();

    let second = persistent(profile.path(), Some(client.profile_id()));
    let next = second.client();
    assert_eq!(client.profile_id(), next.profile_id());
    assert_ne!(client.session_id(), next.session_id());
    assert!(
        load(next.clone(), &output.path().join("other.bin"))
            .saved()
            .is_none()
    );
    let other_profile = tempfile::tempdir().unwrap();
    let other = persistent(other_profile.path(), None);
    assert!(load(other.client(), &path).saved().is_none());
    other.shutdown().unwrap();

    for (profile, revision) in [
        (0, "v1"),
        (next.profile_id() ^ 1, "v1"),
        (next.profile_id(), "v2"),
    ] {
        let (_session, selected) = reselect(&server, profile, revision);
        assert!(!Download::matches_checkpoint(
            &selected.source,
            &NewFile::selected(&path).unwrap(),
            stored.saved().unwrap()
        ));
        let reader = selected
            .source
            .grant(ReadPurpose::Download, 0..TOTAL, selected.expires)
            .unwrap();
        assert!(
            local(&server, || Download::reopen(
                ProfileMode::Normal,
                reader,
                NewFile::selected(&path).unwrap(),
                stored.saved().unwrap()
            ))
            .is_err()
        );
    }
    let (session, file) = reselect(&server, next.profile_id(), "v1");
    assert!(Download::matches_checkpoint(
        &file.source,
        &NewFile::selected(&path).unwrap(),
        stored.saved().unwrap()
    ));
    let grant = |purpose| file.source.grant(purpose, 0..TOTAL, file.expires).unwrap();
    for (mode, purpose) in [
        (ProfileMode::Private, ReadPurpose::Download),
        (ProfileMode::Safe, ReadPurpose::Download),
        (ProfileMode::Normal, ReadPurpose::Preview),
    ] {
        let result = local(&server, || {
            Download::reopen(
                mode,
                grant(purpose),
                NewFile::selected(&path).unwrap(),
                stored.saved().unwrap(),
            )
        });
        assert_eq!(result.err(), Some(DownloadError::Read(ReadError::Denied)));
    }
    // A stale writer may verify, but cannot claim, damage, or download.
    assert_eq!(
        local(&server, || run(file, &path, stored, Start::Restore)),
        Err(DownloadError::CheckpointUnavailable)
    );
    drop(session);
    let (_session, file) = reselect(&server, next.profile_id(), "v1");
    let owner = load(next.clone(), &path);
    let mut competing = load(next, &path);
    let bounds = format!("{MAX_READ_BYTES}-{}", TOTAL - 1);
    let tail = reply(&bounds, TOTAL, "end!", "no-cache");
    assert_eq!(
        exchange(&server, &bounds, &tail, || run(
            file,
            &path,
            owner,
            Start::Restore
        )),
        Ok(Outcome::Saved)
    );
    assert_eq!(
        block_on(competing.replace(None)),
        Err(DownloadError::CheckpointUnavailable)
    );
    second.shutdown().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes.len() as u64, TOTAL);
    assert!(bytes[..MAX_READ_BYTES].iter().all(|&b| b == b'a'));
    assert_eq!(&bytes[MAX_READ_BYTES..], b"end!");
    assert_eq!(output.path().read_dir().unwrap().count(), 1);
}

#[test]
fn explicit_local_discard_uses_no_get_and_cancelled_or_expired_windows_cannot_claim() {
    let (_profile, output, path, worker, server) = retained_fixture();
    let client = worker.client();
    let token = CancelToken::new();
    let later = Instant::now() + Duration::from_secs(30);
    let mut slot = block_on(Slot::load(
        client.clone(),
        &NewFile::selected(&path).unwrap(),
        token.clone(),
        later,
    ))
    .unwrap();
    token.cancel();
    assert_eq!(
        block_on(slot.replace(None)),
        Err(DownloadError::CheckpointUnavailable)
    );
    assert!(
        block_on(Slot::load(
            client.clone(),
            &NewFile::selected(&path).unwrap(),
            CancelToken::new(),
            Instant::now()
        ))
        .is_err()
    );
    let (_session, file) = reselect(&server, client.profile_id(), "v2");
    assert_eq!(
        local(&server, || run(
            file,
            &path,
            load(client.clone(), &path),
            Start::Discard
        )),
        Ok(Outcome::Discarded)
    );
    assert!(load(client, &path).saved().is_none());
    assert_eq!(output.path().read_dir().unwrap().count(), 0);
    worker.shutdown().unwrap();
}

#[test]
fn an_impossible_initial_space_request_waits_without_a_get_or_temporary_file() {
    let (server, review) = listener();
    let (_session, file) = select_at(&server, review, 7, u64::MAX, "v1");
    let output = tempfile::tempdir().unwrap();
    let target = NewFile::selected(&output.path().join("selected.bin")).unwrap();
    let result = local(&server, || {
        block_on(async {
            let (send, control) = async_channel::bounded(1);
            let (events, receive) = async_channel::bounded(1);
            let work =
                async move { worker::save(file, target, Start::New, None, control, &events).await };
            let actions = async {
                for retry in [true, false] {
                    assert!(matches!(
                        receive.recv().await,
                        Ok(Update::Paused {
                            confirmed: 0,
                            reason: Some(DownloadError::WaitingForSpace),
                            can_retain: false
                        })
                    ));
                    if retry {
                        send.send(Command::Resume).await.unwrap();
                    } else {
                        send.close();
                    }
                }
            };
            futures::join!(work, actions).0
        })
    });
    assert_eq!(result, Err(DownloadError::Read(ReadError::Revoked)));
    assert_eq!(output.path().read_dir().unwrap().count(), 0);
}
