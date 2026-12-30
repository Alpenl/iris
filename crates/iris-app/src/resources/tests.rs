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
        auth: HttpAuth::Anonymous,
    }
}

#[test]
fn only_explicitly_bound_destinations_are_accepted_before_io() {
    let url = "http://127.0.0.1:9100/dav/untitled";
    let local = HttpDestination::ConfirmedLocal("127.0.0.1:9100".parse().unwrap());
    let other = HttpDestination::ConfirmedLocal("127.0.0.1:9101".parse().unwrap());
    let different_ip = HttpDestination::ConfirmedLocal("127.0.0.2:9100".parse().unwrap());
    let basic = HttpAuth::basic("alice", "s3cr3t").unwrap();
    let digest = HttpAuth::digest("alice", "s3cr3t").unwrap();
    let auto = HttpAuth::auto("alice", "s3cr3t").unwrap();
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
        // Plaintext public HTTP with credentials is strictly refused before I/O.
        HttpSelection {
            auth: basic.clone(),
            ..http(
                "http://fixture.invalid/dav/untitled",
                HttpDestination::Public,
            )
        },
        HttpSelection {
            auth: digest.clone(),
            ..http(
                "http://fixture.invalid/dav/untitled",
                HttpDestination::Public,
            )
        },
        HttpSelection {
            auth: auto.clone(),
            ..http(
                "http://fixture.invalid/dav/untitled",
                HttpDestination::Public,
            )
        },
    ] {
        assert!(matches!(
            ReadSource::from_http(ID, denied),
            Err(ReadError::Denied)
        ));
    }
    assert!(ReadSource::from_http(ID, http(url, local)).is_ok());
    // Authenticated HTTPS on public hosts and explicitly confirmed local HTTP are accepted.
    for allowed in [
        HttpSelection {
            auth: basic.clone(),
            ..http(
                "https://fixture.invalid/dav/untitled",
                HttpDestination::Public,
            )
        },
        HttpSelection {
            auth: digest.clone(),
            ..http(
                "https://fixture.invalid/dav/untitled",
                HttpDestination::Public,
            )
        },
        HttpSelection {
            auth: basic,
            ..http(url, local)
        },
        HttpSelection {
            auth: digest,
            ..http(url, local)
        },
        HttpSelection {
            auth: auto,
            ..http(url, local)
        },
    ] {
        assert!(ReadSource::from_http(ID, allowed).is_ok());
    }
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
                auth: HttpAuth::basic("alice", "s3cr3t").unwrap(),
                ..http(url, scope)
            },
        ),
        (
            normal,
            HttpSelection {
                auth: HttpAuth::digest("alice", "s3cr3t").unwrap(),
                ..http(url, scope)
            },
        ),
        (
            normal,
            HttpSelection {
                auth: HttpAuth::auto("alice", "s3cr3t").unwrap(),
                ..http(url, scope)
            },
        ),
        (
            normal,
            HttpSelection {
                auth: HttpAuth::basic("alice", "s3cr3t").unwrap(),
                ..http(
                    "http://127.0.0.1:9100/object",
                    HttpDestination::ConfirmedLocal("127.0.0.1:9100".parse().unwrap()),
                )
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

fn serve_one_http(
    listener: &TcpListener,
    end: Instant,
    done: &impl Fn() -> bool,
    respond: impl FnOnce(&str) -> Vec<u8>,
) {
    let mut socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                assert!(
                    !done() && Instant::now() < end,
                    "timed out waiting for HTTP request"
                );
                std::thread::park_timeout(Duration::from_millis(1));
            }
            Err(e) => panic!("loopback accept failed: {e}"),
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
        assert!(request.len() < 8192 && input.read_line(&mut request).unwrap() > 0);
    }
    drop(input);
    let reply = respond(&request);
    socket.write_all(&reply).unwrap();
}

fn header_value<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

#[test]
fn http_basic_auth_range_read_and_bad_credentials_fail_closed() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/dav/untitled");

    // 1. Valid Basic credentials succeed in 1 request.
    let source = ReadSource::from_http(
        ID,
        HttpSelection {
            auth: HttpAuth::basic("alice", "s3cr3t").unwrap(),
            ..http(&url, HttpDestination::ConfirmedLocal(addr))
        },
    )
    .unwrap();
    let reader = source.grant(ReadPurpose::Open, 1..4, expires()).unwrap();
    let ok = std::thread::scope(|scope| {
        let task = scope.spawn(|| reader.read_at(1, 3));
        serve_one_http(&listener, expires(), &|| task.is_finished(), |req| {
            assert!(req.starts_with("GET /dav/untitled HTTP/1.1\r\n"));
            assert_eq!(
                header_value(req, "Authorization"),
                Some("Basic YWxpY2U6czNjcjN0")
            );
            b"HTTP/1.1 206 OK\r\nETag: \"v1\"\r\nContent-Range: bytes 1-3/5\r\nContent-Length: 3\r\n\r\nPDF".to_vec()
        });
        task.join().unwrap()
    });
    assert_eq!(ok.unwrap(), b"PDF");
    assert!(!source.is_revoked());
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);

    // 2. Rejected Basic credentials fail closed without retrying identical Basic header.
    let bad_source = ReadSource::from_http(
        ID,
        HttpSelection {
            auth: HttpAuth::basic("alice", "wrong").unwrap(),
            ..http(&url, HttpDestination::ConfirmedLocal(addr))
        },
    )
    .unwrap();
    let bad_reader = bad_source
        .grant(ReadPurpose::Open, 1..4, expires())
        .unwrap();
    let sibling = bad_source
        .grant(ReadPurpose::Open, 0..5, expires())
        .unwrap();
    let err = std::thread::scope(|scope| {
        let task = scope.spawn(|| bad_reader.read_at(1, 3));
        serve_one_http(&listener, expires(), &|| task.is_finished(), |req| {
            assert!(header_value(req, "Authorization").is_some_and(|v| v.starts_with("Basic ")));
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"NAS\"\r\nContent-Length: 0\r\n\r\n".to_vec()
        });
        task.join().unwrap()
    });
    assert_eq!(err, Err(ReadError::Denied));
    assert!(bad_source.is_revoked());
    assert_eq!(sibling.check(), Err(ReadError::Revoked));
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn http_digest_sha256_caches_nc_refreshes_stale_nonce_and_supports_md5_fallback() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/dav/untitled");

    // Part A: Auto prefers Digest SHA-256 over Basic/MD5, caches nonce across reads,
    // increments nc, and refreshes on stale=true.
    let source = ReadSource::from_http(
        ID,
        HttpSelection {
            auth: HttpAuth::auto("alice", "s3cr3t").unwrap(),
            ..http(&url, HttpDestination::ConfirmedLocal(addr))
        },
    )
    .unwrap();
    let reader = source.grant(ReadPurpose::Open, 0..5, expires()).unwrap();

    // Read 1: initial unauthenticated -> 401 multi-challenge -> retry with SHA-256 nc=00000001.
    let first = std::thread::scope(|scope| {
        let task = scope.spawn(|| reader.read_at(0, 2));
        serve_one_http(&listener, expires(), &|| task.is_finished(), |req1| {
            assert!(header_value(req1, "Authorization").is_none());
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"NAS\"\r\nWWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=MD5, nonce=\"n1\"\r\nWWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=SHA-256, nonce=\"n1\", opaque=\"op1\"\r\nContent-Length: 0\r\n\r\n".to_vec()
        });
        serve_one_http(&listener, expires(), &|| task.is_finished(), |req2| {
            let auth2 = header_value(req2, "Authorization").expect("digest retry auth");
            assert!(auth2.starts_with("Digest "), "got {auth2}");
            assert!(auth2.contains(r#"username="alice""#));
            assert!(auth2.contains(r#"realm="NAS""#));
            assert!(auth2.contains(r#"nonce="n1""#));
            assert!(auth2.contains(r#"uri="/dav/untitled""#));
            assert!(auth2.contains("algorithm=SHA-256"));
            assert!(auth2.contains("nc=00000001"));
            assert!(auth2.contains(r#"opaque="op1""#));
            b"HTTP/1.1 206 OK\r\nETag: \"v1\"\r\nContent-Range: bytes 0-1/5\r\nContent-Length: 2\r\n\r\n%P".to_vec()
        });
        task.join().unwrap()
    });
    assert_eq!(first.unwrap(), b"%P");

    // Read 2: reuses cached Digest challenge in 1 RTT with nc=00000002.
    let second = std::thread::scope(|scope| {
        let task = scope.spawn(|| reader.read_at(2, 2));
        serve_one_http(&listener, expires(), &|| task.is_finished(), |req3| {
            let auth3 = header_value(req3, "Authorization").expect("cached digest auth");
            assert!(auth3.contains(r#"nonce="n1""#));
            assert!(auth3.contains("algorithm=SHA-256"));
            assert!(auth3.contains("nc=00000002"));
            b"HTTP/1.1 206 OK\r\nETag: \"v1\"\r\nContent-Range: bytes 2-3/5\r\nContent-Length: 2\r\n\r\nDF".to_vec()
        });
        task.join().unwrap()
    });
    assert_eq!(second.unwrap(), b"DF");

    // Read 3: server rotates nonce with stale=true -> single refresh retry with new nonce n2.
    let third = std::thread::scope(|scope| {
        let task = scope.spawn(|| reader.read_at(4, 1));
        serve_one_http(&listener, expires(), &|| task.is_finished(), |req4| {
            let auth4 = header_value(req4, "Authorization").expect("cached digest auth");
            assert!(auth4.contains("nc=00000003"));
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=SHA-256, nonce=\"n2\", stale=true\r\nContent-Length: 0\r\n\r\n".to_vec()
        });
        serve_one_http(&listener, expires(), &|| task.is_finished(), |req5| {
            let auth5 = header_value(req5, "Authorization").expect("refreshed digest auth");
            assert!(auth5.contains(r#"nonce="n2""#));
            assert!(auth5.contains("nc=00000001"));
            b"HTTP/1.1 206 OK\r\nETag: \"v1\"\r\nContent-Range: bytes 4-4/5\r\nContent-Length: 1\r\n\r\n-".to_vec()
        });
        task.join().unwrap()
    });
    assert_eq!(third.unwrap(), b"-");
    assert!(!source.is_revoked());

    // Part B: MD5-only Digest server interop + bad credentials fail-closed without retry loop.
    let md5_source = ReadSource::from_http(
        ID,
        HttpSelection {
            auth: HttpAuth::digest("alice", "s3cr3t").unwrap(),
            ..http(&url, HttpDestination::ConfirmedLocal(addr))
        },
    )
    .unwrap();
    let md5_reader = md5_source
        .grant(ReadPurpose::Open, 1..4, expires())
        .unwrap();
    let md5_ok = std::thread::scope(|scope| {
        let task = scope.spawn(|| md5_reader.read_at(1, 3));
        serve_one_http(&listener, expires(), &|| task.is_finished(), |req1| {
            assert!(header_value(req1, "Authorization").is_none());
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=MD5, nonce=\"m1\"\r\nContent-Length: 0\r\n\r\n".to_vec()
        });
        serve_one_http(&listener, expires(), &|| task.is_finished(), |req2| {
            let auth2 = header_value(req2, "Authorization").expect("md5 digest retry");
            assert!(auth2.contains("algorithm=MD5"));
            assert!(auth2.contains(r#"nonce="m1""#));
            b"HTTP/1.1 206 OK\r\nETag: \"v1\"\r\nContent-Range: bytes 1-3/5\r\nContent-Length: 3\r\n\r\nPDF".to_vec()
        });
        task.join().unwrap()
    });
    assert_eq!(md5_ok.unwrap(), b"PDF");

    // Repeated 401 on Digest revokes ReadSource after single retry.
    let fail_source = ReadSource::from_http(
        ID,
        HttpSelection {
            auth: HttpAuth::digest("alice", "wrong").unwrap(),
            ..http(&url, HttpDestination::ConfirmedLocal(addr))
        },
    )
    .unwrap();
    let fail_reader = fail_source
        .grant(ReadPurpose::Open, 1..4, expires())
        .unwrap();
    let fail_res = std::thread::scope(|scope| {
        let task = scope.spawn(|| fail_reader.read_at(1, 3));
        for _ in 0..2 {
            serve_one_http(&listener, expires(), &|| task.is_finished(), |_| {
                b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=SHA-256, nonce=\"bad\"\r\nContent-Length: 0\r\n\r\n".to_vec()
            });
        }
        task.join().unwrap()
    });
    assert_eq!(fail_res, Err(ReadError::Denied));
    assert!(fail_source.is_revoked());
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn authenticated_http_redirect_never_forwards_credentials() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    other.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/dav/untitled");
    let source = ReadSource::from_http(
        ID,
        HttpSelection {
            auth: HttpAuth::basic("alice", "s3cr3t").unwrap(),
            ..http(&url, HttpDestination::ConfirmedLocal(addr))
        },
    )
    .unwrap();
    let reader = source.grant(ReadPurpose::Open, 1..4, expires()).unwrap();
    let reply = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{}/steal\r\nContent-Length: 0\r\n\r\n",
        other.local_addr().unwrap()
    );
    let result = std::thread::scope(|scope| {
        let task = scope.spawn(|| reader.read_at(1, 3));
        serve_one_http(&listener, expires(), &|| task.is_finished(), |req| {
            assert_eq!(
                header_value(req, "Authorization"),
                Some("Basic YWxpY2U6czNjcjN0")
            );
            reply.as_bytes().to_vec()
        });
        task.join().unwrap()
    });
    assert!(matches!(
        result,
        Err(ReadError::InvalidResponse | ReadError::Denied)
    ));
    assert!(source.is_revoked());
    assert_eq!(other.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}
