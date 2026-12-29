//! Large logical files are represented only by their metadata and explicitly
//! requested synthetic ranges. The listener checks request counts and offsets.
use super::*;
use iris_app::{
    download::{Download, DownloadError, DownloadStep},
    resources::MAX_READ_BYTES,
};
use iris_base::fs_util::new_file::NewFile;

fn selected(size: u64) -> (TcpListener, Session, Selection) {
    let (server, review) = listener();
    let (session, file) = select_at(&server, review, 7, size, "v1");
    (server, session, file)
}

pub(in crate::ui::sources) fn select_at(
    server: &TcpListener,
    review: Review,
    profile: u64,
    size: u64,
    tag: &str,
) -> (Session, Selection) {
    let mut session = review.approve(profile).unwrap();
    let xml = format!(
        r#"<multistatus xmlns="DAV:"><response><href>/dav/opaque</href><propstat>
        <prop><getcontentlength>{size}</getcontentlength><getetag>"{tag}"</getetag></prop>
        <status>HTTP/1.1 200 OK</status></propstat></response></multistatus>"#
    );
    let reply = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    );
    let request = session.request(session.folder.clone()).unwrap();
    let listing = exchange(server, "", &reply, || request.run()).unwrap();
    session.receive(listing).unwrap();
    let file = session.select(0).unwrap();
    (session, file)
}

pub(in crate::ui::sources) fn reply(
    bounds: &str,
    total: u64,
    payload: &str,
    cache: &str,
) -> String {
    format!(
        "HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes {bounds}/{total}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\n\r\n{payload}",
        payload.len()
    )
}

pub(in crate::ui::sources) fn local<T: Send>(
    server: &TcpListener,
    read: impl FnOnce() -> T + Send,
) -> T {
    std::thread::scope(|scope| {
        let result = scope.spawn(read);
        let timeout = Instant::now() + Duration::from_secs(2);
        while !result.is_finished() {
            assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
            assert!(Instant::now() < timeout);
            std::thread::park_timeout(Duration::from_millis(1));
        }
        result.join().unwrap()
    })
}

#[test]
fn eight_gibibytes_fetch_only_the_selected_tail_and_replay_only_within_live_grants() {
    let size = 8_u64 << 30;
    let (server, session, file) = selected(size);
    let grant = |purpose| file.source.grant(purpose, 0..size, file.expires).unwrap();
    let first = grant(ReadPurpose::Preview);
    let second = grant(ReadPurpose::Preview);
    let download = grant(ReadPurpose::Download);
    let start = size - 8;
    let bounds = format!("{start}-{}", size - 1);
    let body = reply(&bounds, size, "abcdefgh", "private,max-age=60");
    assert_eq!(
        exchange(&server, &bounds, &body, || first.read_at(start, 8)).unwrap(),
        b"abcdefgh"
    );
    assert_eq!(
        local(&server, || second.read_at(start + 2, 3)).unwrap(),
        b"cde"
    );
    assert_eq!(
        local(&server, || first.read_at(size - 1, 2)),
        Err(ReadError::InvalidRange)
    );
    // Releasing the producing reader discards its slot, not the other grant.
    first.revoke();
    assert_eq!(
        exchange(&server, &bounds, &body, || second.read_at(start, 8)).unwrap(),
        b"abcdefgh"
    );
    let narrow = file
        .source
        .grant(ReadPurpose::Preview, start..size, file.expires)
        .unwrap();
    assert_eq!(
        exchange(&server, &bounds, &body, || narrow.read_at(start, 8)).unwrap(),
        b"abcdefgh"
    );
    file.source.clear_cache();
    assert_eq!(
        exchange(&server, &bounds, &body, || second.read_at(start, 8)).unwrap(),
        b"abcdefgh"
    );
    // No conversion of a cached preview to a user save. A later no-store
    // range also disables reuse for every other reader on the selection.
    let no_store = reply(&bounds, size, "abcdefgh", "no-store");
    assert_eq!(
        exchange(&server, &bounds, &no_store, || download.read_at(start, 8)).unwrap(),
        b"abcdefgh"
    );
    assert!(!second.cacheable());
    assert_eq!(
        exchange(&server, &bounds, &body, || second.read_at(start, 8)).unwrap(),
        b"abcdefgh"
    );
    assert_eq!(
        exchange(&server, &bounds, &body, || second.read_at(start, 8)).unwrap(),
        b"abcdefgh"
    );
    drop(session);
    assert_eq!(
        local(&server, || second.read_at(start, 8)),
        Err(ReadError::Revoked)
    );
}

#[test]
fn pause_and_resume_fetches_only_the_tail_and_cleanup_cannot_remove_a_completed_save() {
    let size = MAX_READ_BYTES as u64 + 4;
    let (server, session, file) = selected(size);
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("selected.bin");
    let grant = || {
        file.source
            .grant(ReadPurpose::Download, 0..size, file.expires)
            .unwrap()
    };
    let mut download = Download::start(
        ProfileMode::Normal,
        grant(),
        NewFile::selected(&path).unwrap(),
        None,
    )
    .unwrap();
    let bounds = format!("0-{}", MAX_READ_BYTES - 1);
    let first = "a".repeat(MAX_READ_BYTES);
    let body = reply(&bounds, size, &first, "max-age=30");
    assert_eq!(
        exchange(&server, &bounds, &body, || download.advance()),
        Ok(DownloadStep::More {
            confirmed: MAX_READ_BYTES as u64,
            total: size
        })
    );
    assert!(download.can_pause());
    let paused = download.pause().unwrap();
    assert_eq!(paused.confirmed(), MAX_READ_BYTES as u64);
    assert!(!path.exists());
    file.source.clear_cache();
    let mut resumed = local(&server, || paused.resume(ProfileMode::Normal, grant())).unwrap();
    let bounds = format!("{MAX_READ_BYTES}-{}", size - 1);
    let tail = reply(&bounds, size, "end!", "max-age=30");
    assert!(
        matches!(exchange(&server,&bounds,&tail,||resumed.advance()),Ok(DownloadStep::Saved{bytes,..}) if bytes==size)
    );
    file.source.clear_cache();
    drop(session);
    assert!(NewFile::selected(&path).is_err());
    assert_eq!(root.path().read_dir().unwrap().count(), 1);
    let saved = std::fs::read(&path).unwrap();
    assert_eq!(&saved[..MAX_READ_BYTES], first.as_bytes());
    assert_eq!(&saved[MAX_READ_BYTES..], b"end!");
}

#[test]
fn no_store_is_not_a_checkpoint_and_a_changed_tail_cannot_complete_the_file() {
    let size = MAX_READ_BYTES as u64 + 2;
    let payload = "x".repeat(MAX_READ_BYTES);
    for cache in ["no-store", "private,max-age=2"] {
        let (server, _session, file) = selected(size);
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("save.bin");
        let grant = || {
            file.source
                .grant(ReadPurpose::Download, 0..size, file.expires)
                .unwrap()
        };
        let mut download = Download::start(
            ProfileMode::Normal,
            grant(),
            NewFile::selected(&path).unwrap(),
            None,
        )
        .unwrap();
        let bounds = format!("0-{}", MAX_READ_BYTES - 1);
        let body = reply(&bounds, size, &payload, cache);
        assert!(matches!(
            exchange(&server, &bounds, &body, || download.advance()),
            Ok(DownloadStep::More { .. })
        ));
        if cache == "no-store" {
            assert!(!download.can_pause());
            assert!(matches!(download.pause(), Err(DownloadError::NotResumable)));
        } else {
            let paused = download.pause().unwrap();
            let mut resumed = paused.resume(ProfileMode::Normal, grant()).unwrap();
            let bounds = format!("{MAX_READ_BYTES}-{}", size - 1);
            assert_eq!(
                exchange(
                    &server,
                    &bounds,
                    "HTTP/1.1 412 Changed\r\nContent-Length: 0\r\n\r\n",
                    || resumed.advance()
                ),
                Err(DownloadError::Read(ReadError::Changed))
            );
        }
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
    }
}

#[test]
fn rejected_tail_responses_never_deliver_an_old_prefix_or_follow_a_redirect() {
    let size = MAX_READ_BYTES as u64 + 3;
    let first = format!("0-{}", MAX_READ_BYTES - 1);
    let tail = format!("{MAX_READ_BYTES}-{}", size - 1);
    let prefix = reply(
        &first,
        size,
        &"p".repeat(MAX_READ_BYTES),
        "private, max-age=60",
    );
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    other.set_nonblocking(true).unwrap();
    let other_address = other.local_addr().unwrap();
    let no_store = reply(&tail, size, "end", "no-store");
    let vary = reply(&tail, size, "end", "private\r\nVary: Accept-Encoding");
    for (response, expected) in [
        (
            format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{other_address}/new\r\nContent-Length: 0\r\n\r\n"
            ),
            ReadError::InvalidResponse,
        ),
        (
            "HTTP/1.1 307 Moved\r\nLocation: /dav/other\r\nContent-Length: 0\r\n\r\n".into(),
            ReadError::InvalidResponse,
        ),
        (
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".into(),
            ReadError::Denied,
        ),
        (
            "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".into(),
            ReadError::Denied,
        ),
        (
            "HTTP/1.1 412 Changed\r\nContent-Length: 0\r\n\r\n".into(),
            ReadError::Changed,
        ),
        (
            "HTTP/1.1 416 Range\r\nContent-Length: 0\r\n\r\n".into(),
            ReadError::Changed,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nend".into(),
            ReadError::InvalidResponse,
        ),
        (
            reply("0-2", size, "end", "private"),
            ReadError::InvalidResponse,
        ),
        (
            reply(&tail, size, "end", "private").replace("\"v1\"", "\"v2\""),
            ReadError::Changed,
        ),
        (no_store.clone(), ReadError::Denied),
        (vary.clone(), ReadError::Denied),
    ] {
        let (server, _session, file) = selected(size);
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("chosen.bin");
        let grant = || {
            file.source
                .grant(ReadPurpose::Download, 0..size, file.expires)
                .unwrap()
        };
        let sibling = grant();
        let mut task = Download::start(
            ProfileMode::Normal,
            grant(),
            NewFile::selected(&path).unwrap(),
            None,
        )
        .unwrap();
        assert!(matches!(
            exchange(&server, &first, &prefix, || task.advance()),
            Ok(DownloadStep::More { .. })
        ));
        let paused = task.pause().unwrap();
        let mut resumed = paused.resume(ProfileMode::Normal, grant()).unwrap();
        let result = exchange(&server, &tail, &response, || resumed.advance());
        if response == no_store || response == vary {
            assert_eq!(result, Err(DownloadError::NotResumable));
            assert!(!sibling.cacheable());
        } else {
            assert_eq!(result, Err(DownloadError::Read(expected)));
            assert_eq!(sibling.check(), Err(ReadError::Revoked));
        }
        assert_eq!(resumed.advance(), Err(DownloadError::Closed));
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
        assert_eq!(other.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }
}

#[test]
fn throttling_waits_for_a_human_retry_and_lost_authority_discards_the_prefix() {
    let size = MAX_READ_BYTES as u64 + 3;
    let first = format!("0-{}", MAX_READ_BYTES - 1);
    let tail = format!("{MAX_READ_BYTES}-{}", size - 1);
    let prefix = reply(&first, size, &"p".repeat(MAX_READ_BYTES), "private");
    for revoke in [true, false] {
        let (server, session, file) = selected(size);
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("chosen.bin");
        let grant = || {
            file.source
                .grant(ReadPurpose::Download, 0..size, file.expires)
                .unwrap()
        };
        let mut task = Download::start(
            ProfileMode::Normal,
            grant(),
            NewFile::selected(&path).unwrap(),
            None,
        )
        .unwrap();
        assert!(matches!(
            exchange(&server, &first, &prefix, || task.advance()),
            Ok(DownloadStep::More { .. })
        ));
        let wait = "HTTP/1.1 429 Slow\r\nRetry-After: 60\r\nContent-Length: 0\r\n\r\n";
        assert_eq!(
            exchange(&server, &tail, wait, || task.advance()),
            Err(DownloadError::WaitingForNetwork)
        );
        let paused = task.pause().unwrap();
        assert_eq!(paused.confirmed(), MAX_READ_BYTES as u64);
        let reader = grant();
        if revoke {
            drop(session);
            assert_eq!(
                local(&server, || paused.resume(ProfileMode::Normal, reader)).err(),
                Some(DownloadError::Read(ReadError::Revoked))
            );
            assert_eq!(root.path().read_dir().unwrap().count(), 0);
        } else {
            let mut resumed =
                local(&server, || paused.resume(ProfileMode::Normal, reader)).unwrap();
            let body = reply(&tail, size, "end", "private");
            assert!(matches!(
                exchange(&server, &tail, &body, || resumed.advance()),
                Ok(DownloadStep::Saved { .. })
            ));
            assert_eq!(&std::fs::read(&path).unwrap()[MAX_READ_BYTES..], b"end");
        }
    }
}

#[test]
fn shared_in_flight_read_survives_one_withdrawal_and_stops_on_the_last() {
    for both in [false, true] {
        let (server, _session, file) = selected(3);
        let output = tempfile::tempdir().unwrap();
        let path = |leaf| output.path().join(leaf);
        let start = |leaf| {
            Download::start(
                ProfileMode::Normal,
                file.source
                    .grant(ReadPurpose::Download, 0..3, file.expires)
                    .unwrap(),
                NewFile::selected(&path(leaf)).unwrap(),
                None,
            )
            .unwrap()
        };
        let (mut a, mut b) = (start("one"), start("two"));
        let (cancel_a, cancel_b) = (a.cancellation(), b.cancellation());
        let body = if both {
            String::new()
        } else {
            reply("0-2", 3, "abc", "private")
        };
        let (left, right) = exchange_when(
            &server,
            "0-2",
            &body,
            || {
                cancel_a.cancel();
                if both {
                    cancel_b.cancel();
                }
            },
            || a.advance_together(&mut b),
        );
        assert_eq!(left, Err(DownloadError::Read(ReadError::Revoked)));
        assert!(!path("one").exists());
        if both {
            assert_eq!(right, Err(DownloadError::Read(ReadError::Revoked)));
            assert_eq!(output.path().read_dir().unwrap().count(), 0);
        } else {
            assert!(matches!(right, Ok(DownloadStep::Saved { bytes: 3, .. })));
            file.source.clear_cache();
            assert_eq!(std::fs::read(path("two")).unwrap(), b"abc");
        }
    }
}
