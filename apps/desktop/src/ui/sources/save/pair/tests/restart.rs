//! Persist two *independent* single-file receipts in one transaction. Reopen
//! a fresh profile session and reapprove the DAV selection before any GET.
use super::*;
use crate::ui::sources::{
    save::{
        recovery::{load, persistent, run},
        worker::Outcome,
    },
    session::{Review as SourceReview, Session, tests::exchange},
};
use iris_data::db::Collection;
use std::{io::ErrorKind, net::TcpListener};

fn slots(client: &ProfileClient, paths: &[PathBuf; 2]) -> [Option<Slot>; 2] {
    paths
        .each_ref()
        .map(|path| Some(load(client.clone(), path)))
}

fn reselect(server: &TcpListener, client: &ProfileClient, version: &str) -> (Session, Selection) {
    let url = format!("http://{}/dav", server.local_addr().unwrap());
    select_at(
        server,
        SourceReview::new(&url).unwrap(),
        client.profile_id(),
        TOTAL,
        version,
    )
}

fn staged(path: &Path) -> PathBuf {
    assert!(!path.exists());
    let mut files = fs::read_dir(path.parent().unwrap()).unwrap();
    let stage = files.next().unwrap().unwrap().path();
    assert!(files.next().is_none());
    assert_eq!(stage.extension().unwrap(), "part");
    stage
}

fn payload() -> Vec<u8> {
    [
        vec![b'a'; MAX_READ_BYTES],
        vec![b'b'; MAX_READ_BYTES],
        b"tail".to_vec(),
    ]
    .concat()
}

fn assert_retained(client: &ProfileClient, paths: &[PathBuf; 2]) {
    let expected = payload();
    for (path, count) in paths.iter().zip([M, 2 * M]) {
        assert_eq!(
            load(client.clone(), path).saved().unwrap().confirmed(),
            count
        );
        assert_eq!(fs::read(staged(path)).unwrap(), expected[..count as usize]);
    }
}

fn retain_pair(client: &ProfileClient, paths: &[PathBuf; 2]) -> TcpListener {
    let (server, review) = listener();
    let (session, file) = select_at(&server, review, client.profile_id(), TOTAL, "v1");
    let slots = slots(client, paths);
    let mut jobs = pair(TOTAL);
    jobs.0.request(PairAction::Pause(0));
    let first = format!("0-{}", M - 1);
    let next = format!("{M}-{}", 2 * M - 1);
    let a = reply(&first, TOTAL, &"a".repeat(MAX_READ_BYTES), "no-cache");
    let b = reply(&next, TOTAL, &"b".repeat(MAX_READ_BYTES), "no-cache");
    let history = exchange_series(
        &server,
        &[
            ("opaque", &first, a.as_bytes()),
            ("opaque", &next, b.as_bytes()),
        ],
        || {},
        || {
            drive_checked(file, paths, jobs, Start::New, slots, |round, jobs| {
                if round == 1 {
                    assert!(!jobs.can_keep());
                    jobs.request(PairAction::Pause(1));
                }
                if round == 3 {
                    assert_eq!(jobs.progress.map(|p| p.confirmed), [M, 2 * M]);
                    assert_eq!(jobs.progress.map(|p| p.status), [Status::Paused(None); 2]);
                    let mut actions = Vec::new();
                    jobs.controls(&mut |a| actions.push(a));
                    assert!(actions.contains(&Action::Pair(PairAction::Keep)));
                    jobs.request(PairAction::Keep);
                    assert!(jobs.keeping());
                    jobs.controls(&mut |_| panic!("already confirming retention"));
                }
            })
        },
    );
    assert_eq!(history.len(), 5);
    assert_eq!(history[4].map(|p| p.status), [Status::Retained; 2]);
    drop(session);
    assert_retained(client, paths);
    let rows = block_on(
        client
            .submit(|db| db.list(Collection::Queue, "download/"))
            .unwrap()
            .recv(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].0, rows[1].0);
    assert_eq!(rows[0].1.revision, rows[1].1.revision);
    for (key, row) in rows {
        let value = std::str::from_utf8(&row.value).unwrap();
        for secret in [
            "http:",
            "/dav",
            "127.0.0.1",
            "opaque",
            "chosen.bin",
            "\\\"v1\\\"",
            "If-Match",
        ] {
            assert!(!value.contains(secret) && !key.contains(secret));
        }
    }
    server
}

fn resume(file: Selection, paths: &[PathBuf; 2], slots: [Option<Slot>; 2]) -> Vec<[Progress; 2]> {
    let offsets = slots.each_ref().map(|slot| {
        slot.as_ref()
            .and_then(Slot::saved)
            .map_or(0, |s| s.confirmed())
    });
    let jobs = controller(TOTAL, offsets);
    assert_eq!(jobs.0.progress.map(|p| p.confirmed), offsets);
    drive_checked(file, paths, jobs, Start::Restore, slots, |_, _| {})
}

#[test]
fn unequal_prefixes_survive_restart_and_download_only_the_missing_ranges() {
    verify_reselection(false);
}

#[test]
fn choosing_the_longer_prefix_first_still_shares_the_matching_tail() {
    verify_reselection(true);
}

fn verify_reselection(reverse: bool) {
    let profile = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let mut paths = paths(output.path());
    let first = persistent(profile.path(), None);
    let client = first.client();
    let server = retain_pair(&client, &paths);
    let stale = slots(&client, &paths);
    first.shutdown().unwrap();

    let next = persistent(profile.path(), Some(client.profile_id()));
    let current = next.client();
    assert_ne!(client.session_id(), current.session_id());
    assert_retained(&current, &paths);
    let (_session, file) = reselect(&server, &current, "v1");
    let refused = local(&server, || resume(file, &paths, stale));
    assert_eq!(
        refused[0].map(|p| p.status),
        [Status::Finished(Err(DownloadError::CheckpointUnavailable)); 2]
    );
    assert_retained(&current, &paths);

    let (_session, file) = reselect(&server, &current, "v1");
    let middle = format!("{M}-{}", 2 * M - 1);
    let tail = format!("{}-{}", 2 * M, TOTAL - 1);
    let b = reply(&middle, TOTAL, &"b".repeat(MAX_READ_BYTES), "no-cache");
    let c = reply(&tail, TOTAL, "tail", "no-cache");
    if reverse {
        paths.swap(0, 1);
    }
    let receipts = slots(&current, &paths);
    assert_eq!(
        receipts
            .each_ref()
            .map(|slot| slot.as_ref().unwrap().saved().unwrap().confirmed()),
        if reverse { [2 * M, M] } else { [M, 2 * M] }
    );
    let history = exchange_series(
        &server,
        &[
            ("opaque", &middle, b.as_bytes()),
            ("opaque", &tail, c.as_bytes()),
        ],
        || {},
        || resume(file, &paths, receipts),
    );
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].map(|p| p.confirmed), [2 * M; 2]);
    assert_eq!(history[1].map(|p| p.status), [Status::Finished(Ok(())); 2]);
    let expected = payload();
    assert_outputs(&paths, [Some(&expected), Some(&expected)]);
    next.shutdown().unwrap();
}

#[test]
fn wrong_second_picker_changed_version_and_withdrawal_do_not_claim_either_stage() {
    let profile = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let paths = paths(output.path());
    let first = persistent(profile.path(), None);
    let server = retain_pair(&first.client(), &paths);
    let id = first.client().profile_id();
    first.shutdown().unwrap();
    let next = persistent(profile.path(), Some(id));
    let current = next.client();
    let original = slots(&current, &paths);
    let wrong = [paths[0].clone(), paths[1].with_file_name("wrong.bin")];
    let (_session, file) = reselect(&server, &current, "v1");
    let denied = local(&server, || resume(file, &wrong, slots(&current, &wrong)));
    assert_eq!(
        denied[0].map(|p| p.status),
        [Status::Finished(Err(DownloadError::CheckpointUnavailable)); 2]
    );
    assert!(!wrong[1].exists());
    for (revision, error) in [("v2", ReadError::Changed), ("v1", ReadError::Revoked)] {
        let (_session, file) = reselect(&server, &current, revision);
        if error == ReadError::Revoked {
            file.source.revoke_all();
        }
        let denied = local(&server, || resume(file, &paths, slots(&current, &paths)));
        assert_eq!(
            denied[0].map(|p| p.status),
            [Status::Finished(Err(DownloadError::Read(error))); 2]
        );
    }
    let right = staged(&paths[1]);
    let valid = fs::read(&right).unwrap();
    let mut damaged = valid.clone();
    damaged[0] ^= 1;
    fs::write(&right, &damaged).unwrap();
    let (_session, file) = reselect(&server, &current, "v1");
    let denied = local(&server, || resume(file, &paths, slots(&current, &paths)));
    assert_eq!(
        denied[0].map(|p| p.status),
        [Status::Finished(Err(DownloadError::Output(ErrorKind::InvalidData))); 2]
    );
    assert_eq!(fs::read(&right).unwrap(), damaged);
    fs::write(right, valid).unwrap();
    for slot in original.into_iter().flatten() {
        block_on(slot.check()).unwrap();
    }
    assert_retained(&current, &paths);

    // The original single-file route can take only the selected right receipt.
    let (_session, file) = reselect(&server, &current, "v1");
    let tail = format!("{}-{}", 2 * M, TOTAL - 1);
    let c = reply(&tail, TOTAL, "tail", "no-cache");
    let slot = load(current.clone(), &paths[1]);
    assert_eq!(
        exchange(&server, &tail, &c, || run(
            file,
            &paths[1],
            slot,
            Start::Restore
        )),
        Ok(Outcome::Saved)
    );
    assert_eq!(fs::read(&paths[1]).unwrap(), payload());
    assert_eq!(
        fs::read(staged(&paths[0])).unwrap(),
        vec![b'a'; MAX_READ_BYTES]
    );
    assert_eq!(load(current, &paths[0]).saved().unwrap().confirmed(), M);
    next.shutdown().unwrap();
}

#[test]
fn a_cancelled_second_owner_rolls_back_both_receipt_revisions() {
    let profile = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let paths = paths(output.path());
    let writer = persistent(profile.path(), None);
    let client = writer.client();
    let server = retain_pair(&client, &paths);
    let owners = [CancelToken::new(), CancelToken::new()];
    owners[1].cancel();
    let [mut left, mut right] = paths.each_ref().map(|path| load(client.clone(), path));
    assert_eq!(
        local(&server, || block_on(Slot::replace_checked(
            [&mut left, &mut right],
            [None, None],
            owners
        ))),
        Err(DownloadError::CheckpointUnavailable)
    );
    for slot in [left, right] {
        block_on(slot.check()).unwrap();
        assert!(slot.saved().is_some());
    }
    assert_retained(&client, &paths);
    writer.shutdown().unwrap();
}
