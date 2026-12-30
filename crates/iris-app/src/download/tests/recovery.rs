//! Use the actual save, HTTP grant and checkpoint code against an anonymous
//! loopback fixture. Each exchange authorizes exactly one explicit range.
use super::*;
use crate::resources::{HttpDestination, HttpSelection, ReadSource, ResourceId};
use iris_base::fs_util::read_regular_file_bounded;
use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener},
    path::Path,
    time::{Duration, Instant},
};
use tempfile::tempdir;

mod deadlines;

const ID: ResourceId = ResourceId {
    profile: 9,
    account: 0,
    source: 10,
    object: 11,
    revision: 12,
    representation: 0,
};

fn listener() -> TcpListener {
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    server.set_nonblocking(true).unwrap();
    server
}

fn selected(server: &TcpListener, id: ResourceId, size: u64) -> ReadSource {
    let addr = server.local_addr().unwrap();
    ReadSource::from_http(
        id,
        HttpSelection {
            mode: ProfileMode::Normal,
            url: &format!("http://{addr}/file"),
            destination: HttpDestination::ConfirmedLocal(addr),
            size,
            etag: "\"v1\"",
            auth: crate::resources::HttpAuth::Anonymous,
        },
    )
    .unwrap()
}

fn grant(source: &ReadSource) -> ReadHandle {
    source
        .grant(
            ReadPurpose::Download,
            0..source.size(),
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap()
}

fn start(source: &ReadSource, path: &Path) -> Download {
    Download::start(
        ProfileMode::Normal,
        grant(source),
        NewFile::selected(path).unwrap(),
        None,
    )
    .unwrap()
}

fn idle(server: &TcpListener) {
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

fn exchange<T: Send>(
    server: &TcpListener,
    range: &str,
    reply: &[u8],
    work: impl FnOnce() -> T + Send,
) -> T {
    exchange_when(
        server,
        range,
        |_, writer| writer.write_all(reply).unwrap(),
        work,
    )
}

fn exchange_when<T: Send>(
    server: &TcpListener,
    range: &str,
    serve: impl FnOnce(&mut dyn Read, &mut dyn Write),
    work: impl FnOnce() -> T + Send,
) -> T {
    let result = std::thread::scope(|scope| {
        let task = scope.spawn(work);
        let deadline = Instant::now() + Duration::from_secs(10);
        let socket = loop {
            match server.accept() {
                Ok((socket, _)) => break socket,
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    assert!(!task.is_finished() && Instant::now() < deadline);
                    std::thread::park_timeout(Duration::from_millis(1));
                }
                Err(err) => panic!("loopback failed: {err}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = String::new();
        let mut reader = BufReader::new(&socket);
        while !request.ends_with("\r\n\r\n") {
            assert!(request.len() < 4096 && reader.read_line(&mut request).unwrap() > 0);
        }
        drop(reader);
        assert!(request.starts_with("GET /file HTTP/1.1\r\n"));
        assert!(request.contains(&format!("\r\nRange: bytes={range}\r\n")));
        assert!(request.contains("\r\nIf-Match: \"v1\"\r\n"));
        assert!(!request.to_ascii_lowercase().contains("authorization:"));
        serve(&mut &socket, &mut &socket);
        drop(socket);
        task.join().unwrap()
    });
    idle(server);
    result
}

fn retained(source: &ReadSource, path: &Path) -> FileCheckpoint {
    let binding = grant(source).resume_binding().unwrap();
    let mut stage = NewFile::selected(path)
        .unwrap()
        .stage(source.size(), None)
        .unwrap();
    stage.append(b"abc").unwrap();
    let receipt = stage.checkpoint(binding, || true).unwrap();
    stage.leave_checkpoint();
    receipt
}

fn reopen(
    source: &ReadSource,
    path: &Path,
    receipt: &FileCheckpoint,
) -> Result<ReopenedDownload, DownloadError> {
    Download::reopen(
        ProfileMode::Normal,
        grant(source),
        NewFile::selected(path).unwrap(),
        receipt,
    )
}

#[test]
fn a_destination_taken_after_the_probe_blocks_retiring_the_receipt() {
    let server = listener();
    let dir = tempdir().unwrap();
    let path = dir.path().join("selected");
    let source = selected(&server, ID, 6);
    let receipt = retained(&source, &path);
    let probe = reopen(&source, &path, &receipt).unwrap();
    assert_eq!(probe.check(), Ok(()));
    let mut other = NewFile::selected(&path).unwrap().stage(5, None).unwrap();
    other.append(b"other").unwrap();
    other.publish(|| true).unwrap();
    assert_eq!(
        probe.check(),
        Err(DownloadError::Output(ErrorKind::AlreadyExists))
    );
    drop(probe);
    assert_eq!(
        read_regular_file_bounded(&path, 5).unwrap().unwrap(),
        b"other"
    );
    assert_eq!(dir.path().read_dir().unwrap().count(), 2);
    idle(&server);
}

#[test]
fn a_failed_shared_validator_reports_the_server_error_to_both_readers() {
    let server = listener();
    let dir = tempdir().unwrap();
    let source = selected(&server, ID, 6);
    let mut left = start(&source, &dir.path().join("left"));
    let mut right = start(&source, &dir.path().join("right"));
    let reply = b"HTTP/1.1 412 Changed\r\nContent-Length: 0\r\n\r\n";
    let result = exchange(&server, "0-5", reply, || left.advance_together(&mut right));
    let changed = Err(DownloadError::Read(ReadError::Changed));
    assert_eq!(result, (changed, changed));
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

fn partial(range: &str, total: u64, data: &[u8]) -> Vec<u8> {
    let mut bytes=format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {range}/{total}\r\nContent-Length: {}\r\nETag: \"v1\"\r\nCache-Control: private, max-age=10\r\n\r\n",
        data.len()
    ).into_bytes();
    bytes.extend_from_slice(data);
    bytes
}

#[test]
fn outage_reapproval_and_another_pause_use_only_the_unconfirmed_ranges_and_original_digest() {
    // Independent SHA-256 of one MiB of 'a', one MiB of 'b', then "end".
    const DIGEST: [u8; 32] = [
        181, 29, 207, 170, 8, 133, 107, 213, 0, 60, 214, 35, 147, 252, 149, 127, 244, 159, 204,
        214, 13, 250, 22, 31, 241, 66, 157, 236, 52, 101, 206, 78,
    ];
    const TOTAL: u64 = 2_097_155;
    for tail in [b"end", b"bad"] {
        let server = listener();
        let dir = tempdir().unwrap();
        let path = dir.path().join("chosen");
        let source = selected(&server, ID, TOTAL);
        let mut download = Download::start(
            ProfileMode::Normal,
            grant(&source),
            NewFile::selected(&path).unwrap(),
            Some(DIGEST),
        )
        .unwrap();
        let first = partial("0-1048575", TOTAL, &vec![b'a'; 1_048_576]);
        assert_eq!(
            exchange(&server, "0-1048575", &first, || download.advance()),
            Ok(DownloadStep::More {
                confirmed: 1_048_576,
                total: TOTAL
            })
        );
        let unavailable = b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n";
        assert_eq!(
            exchange(&server, "1048576-2097151", unavailable, || download
                .advance()),
            Err(DownloadError::WaitingForNetwork)
        );
        let mut paused = download.pause().unwrap();
        assert_eq!(paused.confirmed(), 1_048_576);
        let receipt = paused.checkpoint().unwrap();
        paused.leave_checkpoint();
        source.revoke_all();
        assert!(!path.exists());

        // Session-local identifiers rotate on reapproval. The profile,
        // anonymous HTTP representation, strong validator and size must match.
        let next = selected(
            &server,
            ResourceId {
                source: 20,
                object: 30,
                revision: 40,
                ..ID
            },
            TOTAL,
        );
        assert!(Download::matches_checkpoint(
            &next,
            &NewFile::selected(&path).unwrap(),
            &receipt
        ));
        let probe = reopen(&next, &path, &receipt).unwrap();
        probe.check().unwrap();
        let mut download = probe.claim().unwrap();
        let second = partial("1048576-2097151", TOTAL, &vec![b'b'; 1_048_576]);
        assert_eq!(
            exchange(&server, "1048576-2097151", &second, || download.advance()),
            Ok(DownloadStep::More {
                confirmed: 2_097_152,
                total: TOTAL
            })
        );
        let paused = download.pause().unwrap();
        next.clear_cache();
        let mut download = paused.resume(ProfileMode::Normal, grant(&next)).unwrap();
        let final_part = partial("2097152-2097154", TOTAL, tail);
        let saved = exchange(&server, "2097152-2097154", &final_part, || {
            download.advance()
        });
        next.clear_cache();
        next.revoke_all();
        if tail == b"end" {
            assert_eq!(
                saved,
                Ok(DownloadStep::Saved {
                    bytes: TOTAL,
                    sha256: DIGEST
                })
            );
            let bytes = read_regular_file_bounded(&path, TOTAL as usize)
                .unwrap()
                .unwrap();
            assert_eq!(bytes.len(), TOTAL as usize);
            assert!(bytes[..1_048_576].iter().all(|&x| x == b'a'));
            assert!(bytes[1_048_576..2_097_152].iter().all(|&x| x == b'b'));
            assert_eq!(&bytes[2_097_152..], b"end");
        } else {
            assert_eq!(saved, Err(DownloadError::Output(ErrorKind::InvalidData)));
            assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        }
        assert_eq!(download.advance(), Err(DownloadError::Closed));
    }
}

#[test]
fn a_claimed_checkpoint_never_stitches_a_whole_file_or_wrong_representation() {
    let exact = String::from_utf8(partial("3-5", 6, b"def")).unwrap();
    for (reply, expected) in [
        (
            "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: 6\r\n\r\nabcdef".into(),
            DownloadError::Read(ReadError::InvalidResponse),
        ),
        (
            "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: 3\r\n\r\ndef".into(),
            DownloadError::Read(ReadError::InvalidResponse),
        ),
        (
            exact.replace("3-5/6", "0-2/6"),
            DownloadError::Read(ReadError::InvalidResponse),
        ),
        (
            exact.replace("\"v1\"", "\"v2\""),
            DownloadError::Read(ReadError::Changed),
        ),
        (
            "HTTP/1.1 412 Changed\r\nContent-Length: 0\r\n\r\n".into(),
            DownloadError::Read(ReadError::Changed),
        ),
        (
            "HTTP/1.1 416 Range\r\nContent-Length: 0\r\n\r\n".into(),
            DownloadError::Read(ReadError::Changed),
        ),
        (
            exact.replace("private, max-age=10", "no-store"),
            DownloadError::NotResumable,
        ),
        (
            exact.replace("private, max-age=10", "private\r\nVary: Accept-Encoding"),
            DownloadError::NotResumable,
        ),
    ] {
        let server = listener();
        let dir = tempdir().unwrap();
        let path = dir.path().join("selected");
        let source = selected(&server, ID, 6);
        let receipt = retained(&source, &path);
        let mut download = reopen(&source, &path, &receipt).unwrap().claim().unwrap();
        assert_eq!(
            exchange(&server, "3-5", reply.as_bytes(), || download.advance()),
            Err(expected)
        );
        assert_eq!(download.advance(), Err(DownloadError::Closed));
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }
}

#[test]
fn reapproval_cannot_cross_owner_destination_representation_size_or_expiry() {
    let server = listener();
    let other = listener();
    let dir = tempdir().unwrap();
    let path = dir.path().join("chosen");
    let source = selected(&server, ID, 6);
    let receipt = retained(&source, &path);
    let target = || NewFile::selected(&path).unwrap();
    for wrong in [
        selected(
            &server,
            ResourceId {
                profile: ID.profile + 1,
                ..ID
            },
            6,
        ),
        selected(&server, ResourceId { account: 1, ..ID }, 6),
        selected(
            &server,
            ResourceId {
                representation: 1,
                ..ID
            },
            6,
        ),
        selected(&server, ID, 7),
        selected(&other, ID, 6),
        selected(&server, ID, 6).no_store(),
    ] {
        assert!(!Download::matches_checkpoint(&wrong, &target(), &receipt));
        assert!(matches!(
            reopen(&wrong, &path, &receipt),
            Err(DownloadError::Read(ReadError::Changed) | DownloadError::NotResumable)
        ));
    }

    let expires = Instant::now() + Duration::from_millis(50);
    let stale = source.grant(ReadPurpose::Download, 0..6, expires).unwrap();
    while let Some(delay) = expires.checked_duration_since(Instant::now()) {
        std::thread::park_timeout(delay);
    }
    let result = Download::reopen(ProfileMode::Normal, stale, target(), &receipt);
    assert_eq!(result.err(), Some(DownloadError::Read(ReadError::Expired)));
    let probe = reopen(&source, &path, &receipt).unwrap();
    source.revoke_all();
    assert_eq!(probe.check(), Err(DownloadError::Read(ReadError::Revoked)));
    drop(probe);

    // Failed probes leave the retained stage available to its owner.
    let fresh = selected(&server, ID, 6);
    let probe = reopen(&fresh, &path, &receipt).unwrap();
    probe.check().unwrap();
    let mut claimed = probe.claim().unwrap();
    claimed.cancellation().cancel();
    assert_eq!(
        claimed.advance(),
        Err(DownloadError::Read(ReadError::Revoked))
    );
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    idle(&server);
    idle(&other);
}

#[test]
fn space_and_save_rights_are_checked_before_creating_output_or_sending_requests() {
    let server = listener();
    let dir = tempdir().unwrap();
    let path = dir.path().join("selected");
    let target = || NewFile::selected(&path).unwrap();
    let oversized = selected(&server, ID, u64::MAX);
    let start = Download::start(ProfileMode::Normal, grant(&oversized), target(), None);
    assert_eq!(start.err(), Some(DownloadError::WaitingForSpace));
    assert_eq!(
        DownloadError::from(io::Error::from(ErrorKind::QuotaExceeded)),
        DownloadError::WaitingForSpace
    );
    let source = selected(&server, ID, 6);
    for purpose in [
        ReadPurpose::Open,
        ReadPurpose::Preview,
        ReadPurpose::Component,
    ] {
        let reader = source
            .grant(purpose, 0..6, Instant::now() + Duration::from_secs(10))
            .unwrap();
        assert_eq!(
            Download::start(ProfileMode::Normal, reader, target(), None).err(),
            Some(DownloadError::Read(ReadError::Denied))
        );
    }
    // A single-file chooser has no write right for any neighbour.
    let wrong = target()
        .sibling("second".as_ref())
        .map_err(DownloadError::from);
    assert_eq!(
        wrong.err(),
        Some(DownloadError::Output(ErrorKind::PermissionDenied))
    );
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    idle(&server);
}

#[test]
fn a_conflict_during_claim_prevents_the_next_get_and_preserves_an_unrelated_file() {
    let server = listener();
    let dir = tempdir().unwrap();
    let path = dir.path().join("chosen");
    let source = selected(&server, ID, 6);
    let receipt = retained(&source, &path);
    let probe = reopen(&source, &path, &receipt).unwrap();
    probe.check().unwrap();
    let mut other = NewFile::selected(&path).unwrap().stage(5, None).unwrap();
    other.append(b"other").unwrap();
    other.publish(|| true).unwrap();
    assert_eq!(
        probe.claim().err(),
        Some(DownloadError::Output(ErrorKind::AlreadyExists))
    );
    assert_eq!(
        read_regular_file_bounded(&path, 5).unwrap().unwrap(),
        b"other"
    );
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    idle(&server);
}

#[test]
fn changed_reuse_policy_and_protocol_denial_are_distinct_for_shared_resume() {
    let exact = String::from_utf8(partial("3-5", 6, b"def")).unwrap();
    for (reply, expected) in [
        (
            exact.replace("private, max-age=10", "no-store"),
            DownloadError::NotResumable,
        ),
        (
            exact.replace("private, max-age=10", "private\r\nVary: Accept-Language"),
            DownloadError::NotResumable,
        ),
        (
            "HTTP/1.1 403 Forbidden\r\nCache-Control: no-store\r\nContent-Length: 0\r\n\r\n".into(),
            DownloadError::Read(ReadError::Denied),
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nabcdef".into(),
            DownloadError::Read(ReadError::InvalidResponse),
        ),
    ] {
        let server = listener();
        let dir = tempdir().unwrap();
        let source = selected(&server, ID, 6);
        let resumed = |leaf: &str| {
            let path = dir.path().join(leaf);
            let receipt = retained(&source, &path);
            reopen(&source, &path, &receipt).unwrap().claim().unwrap()
        };
        let mut left = resumed("left");
        let mut right = resumed("right");
        let result = exchange(&server, "3-5", reply.as_bytes(), || {
            left.advance_together(&mut right)
        });
        assert_eq!(result, (Err(expected), Err(expected)));
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        assert_eq!(left.advance(), Err(DownloadError::Closed));
        assert_eq!(right.advance(), Err(DownloadError::Closed));
    }
}
