//! A picker or its old writer must never replace a later decision, even
//! when the later checkpoint represents exactly the same bytes.
use super::*;
use std::fs;

fn retained(output: &Path) {
    let mut entries = fs::read_dir(output).unwrap();
    let only = entries.next().unwrap().unwrap().path();
    assert_eq!(only.extension().unwrap(), "part");
    assert_eq!(fs::read(only).unwrap(), vec![b'a'; MAX_READ_BYTES]);
    assert!(entries.next().is_none());
}

#[test]
fn a_newly_retained_prefix_and_a_reopened_profile_reject_old_save_and_discard_decisions() {
    let profile = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let path = output.path().join("selected.bin");
    let first = persistent(profile.path(), None);
    let client = first.client();
    let id = client.profile_id();
    let new = load(client.clone(), &path);
    let server = retain(client.clone(), &path);
    let (_session, selected) = reselect(&server, id, "v1");
    assert_eq!(
        local(&server, || run(selected, &path, new, Start::New)),
        Err(DownloadError::CheckpointUnavailable)
    );
    retained(output.path());

    let stale = load(client, &path);
    first.shutdown().unwrap();
    let second = persistent(profile.path(), Some(id));
    let current = load(second.client(), &path);
    let (_session, selected) = reselect(&server, id, "v1");
    assert_eq!(
        local(&server, || run(selected, &path, stale, Start::Discard)),
        Err(DownloadError::CheckpointUnavailable)
    );
    retained(output.path());
    block_on(current.check()).unwrap();
    let (_session, selected) = reselect(&server, id, "v1");
    assert_eq!(
        local(&server, || run(selected, &path, current, Start::Discard)),
        Ok(Outcome::Discarded)
    );
    assert_eq!(output.path().read_dir().unwrap().count(), 0);
    second.shutdown().unwrap();
}

#[test]
fn retaining_the_same_prefix_in_another_window_requires_a_fresh_discard_decision() {
    let profile = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let path = output.path().join("selected.bin");
    let writer = persistent(profile.path(), None);
    let client = writer.client();
    let server = retain(client.clone(), &path);
    let old = load(client.clone(), &path);
    let mut active = load(client.clone(), &path);
    let (_session, file) = reselect(&server, client.profile_id(), "v1");

    // Exercise a real claim and a pause before the next byte, without
    // changing the digest, file identity, server version or profile.
    local(&server, || {
        let grant = file
            .source
            .grant(ReadPurpose::Download, 0..TOTAL, file.expires)
            .unwrap();
        let ready = Download::reopen(
            ProfileMode::Normal,
            grant,
            NewFile::selected(&path).unwrap(),
            active.saved().unwrap(),
        )
        .unwrap();
        ready.check().unwrap();
        block_on(active.replace(None)).unwrap();
        let mut paused = ready.claim().unwrap().pause().unwrap();
        let receipt = paused.checkpoint().unwrap();
        block_on(active.replace(Some(receipt))).unwrap();
        paused.leave_checkpoint();
    });
    assert_eq!(
        old.saved().unwrap().confirmed(),
        active.saved().unwrap().confirmed()
    );
    let (_session, selected) = reselect(&server, client.profile_id(), "v1");
    assert_eq!(
        local(&server, || run(selected, &path, old, Start::Discard)),
        Err(DownloadError::CheckpointUnavailable)
    );
    retained(output.path());
    block_on(active.check()).unwrap();
    writer.shutdown().unwrap();
}

#[test]
fn changed_version_expired_source_and_occupied_target_preserve_the_original_receipt() {
    let profile = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let path = output.path().join("selected.bin");
    let writer = persistent(profile.path(), None);
    let client = writer.client();
    let server = retain(client.clone(), &path);
    let original = load(client.clone(), &path);
    let (_session, selected) = reselect(&server, client.profile_id(), "v2");
    assert_eq!(
        local(&server, || run(
            selected,
            &path,
            load(client.clone(), &path),
            Start::Restore
        )),
        Err(DownloadError::Read(ReadError::Changed))
    );
    let (_session, mut selected) = reselect(&server, client.profile_id(), "v1");
    selected.expires = Instant::now();
    assert_eq!(
        local(&server, || run(
            selected,
            &path,
            load(client.clone(), &path),
            Start::Discard
        )),
        Err(DownloadError::Read(ReadError::Expired))
    );
    retained(output.path());
    for start in [Start::Restore, Start::Discard] {
        let target = NewFile::selected(&path).unwrap();
        let slot = load(client.clone(), &path);
        let (_session, selected) = reselect(&server, client.profile_id(), "v1");
        fs::write(&path, b"existing").unwrap();
        assert!(local(&server, || run_at(selected, target, slot, start)).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"existing");
        block_on(original.check()).unwrap();
        fs::remove_file(&path).unwrap();
        retained(output.path());
    }
    writer.shutdown().unwrap();
}
