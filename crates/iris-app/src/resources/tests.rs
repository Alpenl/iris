use super::*;
use iris_core::ProfileMode;
use std::{
    io::{BufRead, BufReader, ErrorKind, Write},
    net::{Ipv4Addr, TcpListener},
    time::Duration,
};

const ID: ResourceId = ResourceId {
    profile: 1,
    account: 2,
    source: 3,
    object: 4,
    revision: 5,
    representation: 6,
};

fn expires() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

fn selected() -> ReadSource {
    ReadSource::from_bytes(ID, Arc::from(&b"%PDF-"[..]))
}

#[test]
fn disconnect_revokes_every_view_without_transferring_ownership() {
    let session = CancelToken::new();
    let document = CancelToken::new();
    let first = selected();
    first.revoke_with(&session).unwrap();
    first.revoke_with(&document).unwrap();
    let second = selected();
    second.revoke_with(&session).unwrap();
    let a = first.grant(ReadPurpose::Open, 0..5, expires()).unwrap();
    let b = second.grant(ReadPurpose::Open, 0..5, expires()).unwrap();
    document.cancel();
    assert_eq!(a.read_at(0, 5), Err(ReadError::Revoked));
    assert_eq!(b.read_at(0, 5).unwrap(), b"%PDF-");
    session.cancel();
    assert_eq!(b.read_at(0, 5), Err(ReadError::Revoked));
    assert_eq!(selected().revoke_with(&session), Err(ReadError::Revoked));
}

#[test]
fn no_suffix_or_media_type_is_required_and_relogin_invalidates_old_readers() {
    let source = selected();
    let first = source.grant(ReadPurpose::Preview, 1..4, expires()).unwrap();
    let second = source.grant(ReadPurpose::Open, 0..5, expires()).unwrap();
    assert_eq!(first.read_at(1, 3).unwrap(), b"PDF");
    assert_eq!(first.read_at(0, 3), Err(ReadError::InvalidRange));
    assert_eq!(first.read_at(1, 4), Err(ReadError::InvalidRange));
    first.revoke();
    assert_eq!(first.read_at(1, 3), Err(ReadError::Revoked));
    assert_eq!(second.read_at(0, 5).unwrap(), b"%PDF-");
    source.revoke_all();
    assert_eq!(second.read_at(0, 5), Err(ReadError::Revoked));
    assert!(matches!(
        source.grant(ReadPurpose::Open, 0..5, expires()),
        Err(ReadError::Revoked)
    ));
    let replacement = selected()
        .grant(ReadPurpose::Open, 0..5, expires())
        .unwrap();
    assert_eq!(second.identity(), replacement.identity());
    assert!(!second.same_authority(&replacement));
}

#[test]
fn shared_transfer_cannot_widen_rights_or_outlive_the_last_reader() {
    let source = selected();
    let a = source
        .grant(ReadPurpose::Download, 0..4, expires())
        .unwrap();
    let b = source
        .grant(ReadPurpose::Download, 1..5, expires())
        .unwrap();
    let preview = source.grant(ReadPurpose::Preview, 1..4, expires()).unwrap();
    let other = selected()
        .grant(ReadPurpose::Download, 1..4, expires())
        .unwrap();
    assert!(a.shared_read(&b, 0..4).is_err());
    assert!(a.shared_read(&a, 1..4).is_err());
    assert!(a.shared_read(&preview, 1..4).is_err());
    assert!(a.shared_read(&other, 1..4).is_err());
    let combined = a.shared_read(&b, 1..4).unwrap();
    a.revoke();
    assert_eq!(combined.read_at(1, 3).unwrap(), b"PDF");
    b.revoke();
    assert_eq!(combined.check(), Err(ReadError::Revoked));
}

#[test]
fn disabled_reuse_is_monotone_for_all_live_handles() {
    let source = selected();
    let a = source
        .grant(ReadPurpose::Download, 0..5, expires())
        .unwrap();
    let b = source
        .grant(ReadPurpose::Download, 0..5, expires())
        .unwrap();
    let transfer = a.shared_read(&b, 0..5).unwrap();
    let _source = source.no_store();
    assert!(!a.cacheable() && !b.cacheable());
    assert_eq!(transfer.read_at(0, 5), Err(ReadError::Denied));
    assert!(a.shared_read(&b, 0..5).is_err());
    assert_eq!(a.read_at(0, 5).unwrap(), b"%PDF-");
}

fn http(url: &str, destination: HttpDestination) -> HttpSelection<'_> {
    HttpSelection {
        mode: ProfileMode::Normal,
        url,
        destination,
        size: 5,
        etag: "\"v1\"",
        authorization: None,
    }
}

#[test]
fn only_explicitly_bound_destinations_are_accepted_before_io() {
    let url = "http://127.0.0.1:9100/dav/untitled";
    let local = HttpDestination::ConfirmedLocal("127.0.0.1:9100".parse().unwrap());
    let other = HttpDestination::ConfirmedLocal("127.0.0.1:9101".parse().unwrap());
    let different_ip = HttpDestination::ConfirmedLocal("127.0.0.2:9100".parse().unwrap());
    for denied in [
        http(url, HttpDestination::Public),
        http(url, other),
        http(url, different_ip),
        http(
            "https://user:password@fixture.invalid/",
            HttpDestination::Public,
        ),
        http("file:///dav/untitled", HttpDestination::Public),
        HttpSelection {
            mode: ProfileMode::Private,
            ..http(url, local)
        },
        HttpSelection {
            mode: ProfileMode::Safe,
            ..http(url, local)
        },
        HttpSelection {
            etag: "W/\"weak\"",
            ..http(url, local)
        },
        HttpSelection {
            authorization: Some("Bearer synthetic"),
            ..http(url, local)
        },
    ] {
        assert!(matches!(
            ReadSource::from_http(ID, denied),
            Err(ReadError::Denied)
        ));
    }
    assert!(ReadSource::from_http(ID, http(url, local)).is_ok());
}

/// Real HTTP framing, one explicitly authorized ephemeral loopback address. No
/// proxy, DNS, redirects, file inputs or ambient credentials participate.
fn exchange(reply: &[u8], revoke: bool) -> (Result<Vec<u8>, ReadError>, ReadHandle) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/dav/untitled");
    let source =
        ReadSource::from_http(ID, http(&url, HttpDestination::ConfirmedLocal(addr))).unwrap();
    let reader = source.grant(ReadPurpose::Open, 1..4, expires()).unwrap();
    let sibling = source.grant(ReadPurpose::Open, 0..5, expires()).unwrap();
    assert_eq!(reader.read_at(0, 5), Err(ReadError::InvalidRange));
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    let result = std::thread::scope(|scope| {
        let task = scope.spawn(|| reader.read_at(1, 3));
        let end = expires();
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    assert!(!task.is_finished() && Instant::now() < end);
                    std::thread::park_timeout(Duration::from_millis(1));
                }
                Err(e) => panic!("loopback failed: {e}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut input = BufReader::new(&socket);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert!(request.len() < 4096 && input.read_line(&mut request).unwrap() > 0);
        }
        drop(input);
        assert!(request.starts_with("GET /dav/untitled HTTP/1.1\r\n"));
        assert!(request.contains("\r\nRange: bytes=1-3\r\n"));
        assert!(request.contains("\r\nIf-Match: \"v1\"\r\n"));
        if revoke {
            reader.revoke();
        } else {
            socket.write_all(reply).unwrap();
        }
        drop(socket);
        task.join().unwrap()
    });
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    (result, sibling)
}

#[test]
fn http_range_is_bound_to_the_selected_revision_and_cache_policy() {
    let (bytes, sibling) = exchange(
        b"HTTP/1.1 206 OK\r\nETag: \"v1\"\r\nContent-Range: bytes 1-3/5\r\nContent-Length: 3\r\nCache-Control: no-store\r\n\r\nPDF",
        false,
    );
    assert_eq!(bytes.unwrap(), b"PDF");
    assert!(!sibling.cacheable());
    assert_eq!(sibling.check(), Ok(()));
    let (stale, sibling) = exchange(b"HTTP/1.1 412 Changed\r\nContent-Length: 0\r\n\r\n", false);
    assert_eq!(stale, Err(ReadError::Changed));
    assert_eq!(sibling.check(), Err(ReadError::Revoked));
    let (denied, sibling) = exchange(b"HTTP/1.1 403 Denied\r\nContent-Length: 0\r\n\r\n", false);
    assert_eq!(denied, Err(ReadError::Denied));
    assert_eq!(sibling.check(), Err(ReadError::Revoked));
    let (cancelled, sibling) = exchange(b"", true);
    assert_eq!(cancelled, Err(ReadError::Revoked));
    assert_eq!(sibling.check(), Ok(()));
}

#[test]
fn redirects_and_overlong_or_truncated_bodies_never_deliver_a_prefix() {
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    other.set_nonblocking(true).unwrap();
    let cross_origin = format!(
        "HTTP/1.1 302 Moved\r\nLocation: http://{}/other\r\nContent-Length: 0\r\n\r\n",
        other.local_addr().unwrap()
    );
    for reply in [
        &b"HTTP/1.1 307 Moved\r\nLocation: /dav/neighbor\r\nContent-Length: 0\r\n\r\n"[..],
        cross_origin.as_bytes(),
        b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nPDF",
        b"HTTP/1.1 206 OK\r\nETag: \"v1\"\r\nContent-Range: bytes 1-3/5\r\n\r\nPDF-",
        b"HTTP/1.1 206 OK\r\nETag: \"v1\"\r\nContent-Range: bytes 1-3/5\r\nContent-Length: 3\r\n\r\nPD",
    ] {
        let (result, sibling) = exchange(reply, false);
        assert!(result.is_err());
        if matches!(result, Err(ReadError::InvalidResponse | ReadError::Denied)) {
            assert_eq!(sibling.check(), Err(ReadError::Revoked));
        }
    }
    assert_eq!(other.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn restart_needs_an_ordinary_profile_anonymous_endpoint_and_exact_representation() {
    let url = "https://fixture.invalid/object";
    let scope = HttpDestination::Public;
    let normal = ResourceId { account: 0, ..ID };
    let get = |id, selection| {
        let source = ReadSource::from_http(id, selection).unwrap();
        source
            .grant(ReadPurpose::Download, 0..5, expires())
            .unwrap()
            .resume_binding()
    };
    let binding = get(normal, http(url, scope)).unwrap();
    assert_eq!(
        get(
            ResourceId {
                source: 16,
                object: 17,
                revision: 18,
                ..normal
            },
            http(url, scope)
        ),
        Some(binding)
    );
    for (identity, selection) in [
        (ID, http(url, scope)),
        (
            ResourceId {
                profile: 0,
                ..normal
            },
            http(url, scope),
        ),
        (
            normal,
            http("https://fixture.invalid/object?ephemeral=1", scope),
        ),
        (
            normal,
            HttpSelection {
                authorization: Some("Bearer synthetic"),
                ..http(url, scope)
            },
        ),
    ] {
        assert_eq!(get(identity, selection), None);
    }
    for (identity, selection) in [
        (
            ResourceId {
                profile: 2,
                ..normal
            },
            http(url, scope),
        ),
        (
            ResourceId {
                representation: 9,
                ..normal
            },
            http(url, scope),
        ),
        (normal, http("https://fixture.invalid/other", scope)),
        (normal, http("https://fixture.invalid:8443/object", scope)),
        (
            normal,
            HttpSelection {
                etag: "\"v2\"",
                ..http(url, scope)
            },
        ),
    ] {
        assert_ne!(get(identity, selection), Some(binding));
    }
}
