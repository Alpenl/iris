//! Synthetic DAV requests through the production command queue and both
//! real stages. Profiles use temporary roots. No UI, credentials or external service.
mod restart;
use super::*;
use crate::ui::sources::session::tests::{
    exchange_bytes, exchange_series, listener,
    save::{local, reply, select_at},
};
use futures::executor::block_on;
use iris_app::resources::{MAX_READ_BYTES, ReadError};
use std::{fs, path::PathBuf};

const M: u64 = MAX_READ_BYTES as u64;
const TOTAL: u64 = 2 * M + 4;

fn paths(root: &Path) -> [PathBuf; 2] {
    ["left", "right"].map(|folder| {
        let dir = root.join(folder);
        fs::create_dir(&dir).unwrap();
        dir.join("chosen.bin")
    })
}

fn assert_outputs(paths: &[PathBuf; 2], expected: [Option<&[u8]>; 2]) {
    for (path, body) in paths.iter().zip(expected) {
        assert_eq!(
            fs::read_dir(path.parent().unwrap()).unwrap().count(),
            usize::from(body.is_some())
        );
        match body {
            Some(bytes) => assert_eq!(fs::read(path).unwrap(), bytes),
            None => assert!(!path.exists()),
        }
    }
}

fn pair(size: u64) -> (Running, async_channel::Receiver<[Op; 2]>) {
    controller(size, [0; 2])
}

fn controller(size: u64, confirmed: [u64; 2]) -> (Running, async_channel::Receiver<[Op; 2]>) {
    let (commands, control) = async_channel::bounded(1);
    (
        Running::new("second".into(), size, confirmed, commands),
        control,
    )
}

fn drive(
    file: Selection,
    paths: &[PathBuf; 2],
    jobs: (Running, async_channel::Receiver<[Op; 2]>),
    after: impl FnMut(usize, &mut Running),
) -> Vec<[Progress; 2]> {
    drive_checked(file, paths, jobs, Start::New, [None, None], after)
}

fn drive_checked(
    file: Selection,
    paths: &[PathBuf; 2],
    (mut jobs, commands): (Running, async_channel::Receiver<[Op; 2]>),
    start: Start,
    slots: [Option<Slot>; 2],
    mut after: impl FnMut(usize, &mut Running),
) -> Vec<[Progress; 2]> {
    let targets = paths
        .each_ref()
        .map(|path| target::capture(path).unwrap().0);
    let owners = jobs.owners.clone();
    let (notify, events) = async_channel::bounded(1);
    let total = file.size;
    block_on(async {
        let task = async move {
            if let Err(error) =
                worker::run(file, targets, start, slots, owners, commands, &notify).await
            {
                notify.send(Err(error)).await.unwrap();
            }
        };
        let user = async {
            let mut history = vec![];
            while !jobs.finished() {
                jobs.receive(events.recv().await.unwrap());
                assert!(
                    jobs.description(total, false)
                        .contains(&format!("/ {total} 字节"))
                );
                after(history.len(), &mut jobs);
                history.push(jobs.progress);
                assert!(history.len() <= 12);
                assert!(
                    jobs.in_flight.is_some() || jobs.finished(),
                    "unexpected idle pair"
                );
            }
            history
        };
        futures::join!(task, user).1
    })
}

#[test]
fn a_paused_first_writer_yields_then_catches_up_and_shares_only_the_matching_tail() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let (server, review) = listener();
    let (_session, file) = select_at(&server, review, 7, TOTAL, "v1");
    let mut pair = pair(TOTAL);
    pair.0.request(PairAction::Pause(0));
    let start = format!("0-{}", M - 1);
    let middle = format!("{M}-{}", 2 * M - 1);
    let end = format!("{}-{}", 2 * M, TOTAL - 1);
    let a = reply(&start, TOTAL, &"a".repeat(MAX_READ_BYTES), "no-cache");
    let b = reply(&middle, TOTAL, &"b".repeat(MAX_READ_BYTES), "no-cache");
    let c = reply(&end, TOTAL, "tail", "no-cache");
    let history = exchange_series(
        &server,
        &[
            ("opaque", &start, a.as_bytes()),
            ("opaque", &middle, b.as_bytes()),
            ("opaque", &middle, b.as_bytes()),
            ("opaque", &end, c.as_bytes()),
        ],
        || {},
        || {
            drive(file, &paths, pair, |round, jobs| {
                if round == 1 {
                    assert_eq!(jobs.progress[0].status, Status::Paused(None));
                    assert_eq!(jobs.progress[1].status, Status::Writing(true));
                    let mut controls = vec![];
                    jobs.controls(&mut |a| controls.push(a));
                    assert!(controls.contains(&Action::Pair(PairAction::Resume(0))));
                    assert!(controls.contains(&Action::Pair(PairAction::Pause(1))));
                    jobs.request(PairAction::Resume(0));
                }
            })
        },
    );
    assert_eq!(
        history
            .iter()
            .map(|p| p.map(|s| s.confirmed))
            .collect::<Vec<_>>(),
        [
            [M, M],
            [M, M],
            [M, 2 * M],
            [M, 2 * M],
            [2 * M, 2 * M],
            [TOTAL, TOTAL]
        ]
    );
    let body = [
        vec![b'a'; MAX_READ_BYTES],
        vec![b'b'; MAX_READ_BYTES],
        b"tail".to_vec(),
    ]
    .concat();
    assert_outputs(&paths, [Some(&body), Some(&body)]);
}

#[test]
fn no_store_uses_distinct_requests_and_alternates_the_two_writers() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let (server, review) = listener();
    let (_session, file) = select_at(&server, review, 7, TOTAL, "v1");
    let start = format!("0-{}", M - 1);
    let middle = format!("{M}-{}", 2 * M - 1);
    let end = format!("{}-{}", 2 * M, TOTAL - 1);
    let a = reply(&start, TOTAL, &"a".repeat(MAX_READ_BYTES), "no-store");
    let b = reply(&middle, TOTAL, &"b".repeat(MAX_READ_BYTES), "no-store");
    let c = reply(&end, TOTAL, "tail", "no-store");
    let history = exchange_series(
        &server,
        &[
            ("opaque", &start, a.as_bytes()),
            ("opaque", &start, a.as_bytes()),
            ("opaque", &middle, b.as_bytes()),
            ("opaque", &middle, b.as_bytes()),
            ("opaque", &end, c.as_bytes()),
            ("opaque", &end, c.as_bytes()),
        ],
        || {},
        || {
            drive(file, &paths, pair(TOTAL), |_, jobs| {
                assert!(
                    !jobs
                        .progress
                        .iter()
                        .any(|p| p.status == Status::Writing(true))
                );
            })
        },
    );
    assert_eq!(
        history
            .iter()
            .map(|p| p.map(|s| s.confirmed))
            .collect::<Vec<_>>(),
        [
            [M, M],
            [M, 2 * M],
            [2 * M, 2 * M],
            [2 * M, TOTAL],
            [TOTAL, TOTAL]
        ]
    );
    let body = [
        vec![b'a'; MAX_READ_BYTES],
        vec![b'b'; MAX_READ_BYTES],
        b"tail".to_vec(),
    ]
    .concat();
    assert_outputs(&paths, [Some(&body), Some(&body)]);
}

#[test]
fn one_or_both_cancel_during_the_same_request_with_no_extra_approval_or_output() {
    for stop in [[true, false], [false, true], [true, true]] {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let (server, review) = listener();
        let (_session, file) = select_at(&server, review, 7, 3, "v1");
        let pair = pair(3);
        let owners = pair.0.owners.clone();
        let wire = reply("0-2", 3, "abc", "no-cache");
        let response = if stop == [true, true] {
            &[][..]
        } else {
            wire.as_bytes()
        };
        let history = exchange_bytes(
            &server,
            "0-2",
            response,
            || {
                for (cancel, token) in stop.into_iter().zip(owners) {
                    if cancel {
                        token.cancel();
                    }
                }
            },
            || drive(file, &paths, pair, |_, _| {}),
        );
        assert_eq!(history.len(), 1);
        assert_eq!(
            history[0].map(|p| p.status),
            stop.map(|cancel| {
                if cancel {
                    Status::Finished(Err(DownloadError::Read(ReadError::Revoked)))
                } else {
                    Status::Finished(Ok(()))
                }
            })
        );
        assert_outputs(&paths, stop.map(|cancel| (!cancel).then_some(&b"abc"[..])));
    }
}

#[test]
fn two_paused_outputs_wait_for_independent_commands_no_retry_after_version_change() {
    for changed in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let size = M + 4;
        let (server, review) = listener();
        let (_session, file) = select_at(&server, review, 7, size, "v1");
        let mut pair = pair(size);
        pair.0.request(PairAction::Pause(0));
        pair.0.request(PairAction::Pause(1));
        let first = format!("0-{}", M - 1);
        let last = format!("{M}-{}", size - 1);
        let a = reply(&first, size, &"x".repeat(MAX_READ_BYTES), "no-cache");
        let b = if changed {
            "HTTP/1.1 412 Changed\r\nContent-Length: 0\r\n\r\n".to_owned()
        } else {
            reply(&last, size, "tail", "no-cache")
        };
        let history = exchange_series(
            &server,
            &[
                ("opaque", &first, a.as_bytes()),
                ("opaque", &last, b.as_bytes()),
            ],
            || {},
            || {
                drive(file, &paths, pair, |round, jobs| {
                    if round == 1 {
                        assert_eq!(jobs.progress.map(|p| p.status), [Status::Paused(None); 2]);
                        assert!(jobs.in_flight.is_none());
                        jobs.request(PairAction::Cancel(0));
                        jobs.request(PairAction::Resume(1));
                    }
                })
            },
        );
        let last = history.last().unwrap();
        assert_eq!(
            last[0].status,
            Status::Finished(Err(DownloadError::Read(ReadError::Revoked)))
        );
        if changed {
            assert_eq!(
                last[1].status,
                Status::Finished(Err(DownloadError::Read(ReadError::Changed)))
            );
            assert_outputs(&paths, [None, None]);
        } else {
            assert_eq!(last[1].status, Status::Finished(Ok(())));
            let bytes = [vec![b'x'; MAX_READ_BYTES], b"tail".to_vec()].concat();
            assert_outputs(&paths, [None, Some(&bytes)]);
        }
    }
}

#[test]
fn the_same_directory_cannot_authorize_two_stages_even_with_different_leaf_spellings() {
    let root = tempfile::tempdir().unwrap();
    for name in ["a", "A", "other"] {
        let (server, review) = listener();
        let (_session, file) = select_at(&server, review, 7, 3, "v1");
        let paths = [root.path().join("a"), root.path().join(name)];
        let history = local(&server, || drive(file, &paths, pair(3), |_, _| {}));
        assert_eq!(
            history[0].map(|p| p.status),
            [Status::Finished(Err(DownloadError::Output(
                std::io::ErrorKind::AlreadyExists
            ))); 2]
        );
        assert_outputs(&paths, [None, None]);
    }
}
