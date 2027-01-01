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

fn r206(range: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 206 OK\r\nETag: \"v1\"\r\nContent-Range: bytes {range}/5\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn r401(challenges: &str) -> Vec<u8> {
    format!("HTTP/1.1 401 Unauthorized\r\n{challenges}Content-Length: 0\r\n\r\n").into_bytes()
}

#[test]
fn only_explicitly_bound_destinations_are_accepted_before_io() {
    let url = "http://127.0.0.1:9100/dav/untitled";
    let local = HttpDestination::ConfirmedLocal("127.0.0.1:9100".parse().unwrap());
    let (other, diff_ip) = (
        HttpDestination::ConfirmedLocal("127.0.0.1:9101".parse().unwrap()),
        HttpDestination::ConfirmedLocal("127.0.0.2:9100".parse().unwrap()),
    );
    let (basic, digest, auto) = (
        HttpAuth::basic("alice", "s3cr3t").unwrap(),
        HttpAuth::digest("alice", "s3cr3t").unwrap(),
        HttpAuth::auto("alice", "s3cr3t").unwrap(),
    );
    let pub_http = "http://fixture.invalid/dav/untitled";
    let pub_https = "https://fixture.invalid/dav/untitled";
    for denied in [
        http(url, HttpDestination::Public),
        http(url, other),
        http(url, diff_ip),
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
            auth: basic.clone(),
            ..http(pub_http, HttpDestination::Public)
        },
        HttpSelection {
            auth: digest.clone(),
            ..http(pub_http, HttpDestination::Public)
        },
        HttpSelection {
            auth: auto.clone(),
            ..http(pub_http, HttpDestination::Public)
        },
    ] {
        assert!(matches!(
            ReadSource::from_http(ID, denied),
            Err(ReadError::Denied)
        ));
    }
    for allowed in [
        http(url, local),
        HttpSelection {
            auth: basic.clone(),
            ..http(pub_https, HttpDestination::Public)
        },
        HttpSelection {
            auth: digest.clone(),
            ..http(pub_https, HttpDestination::Public)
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

fn bind_http() -> (TcpListener, std::net::SocketAddr, String) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr, format!("http://{addr}/dav/untitled"))
}

fn local_source(addr: std::net::SocketAddr, url: &str, auth: HttpAuth) -> ReadSource {
    ReadSource::from_http(
        ID,
        HttpSelection {
            auth,
            ..http(url, HttpDestination::ConfirmedLocal(addr))
        },
    )
    .unwrap()
}

fn serve_one_http(
    listener: &TcpListener,
    end: Instant,
    done: &impl Fn() -> bool,
    respond: impl FnOnce(&str) -> Option<Vec<u8>>,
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
    if let Some(reply) = respond(&request) {
        socket.write_all(&reply).unwrap();
    }
}

type HttpResponder = Box<dyn FnOnce(&str) -> Vec<u8>>;

fn run_http_read(
    listener: &TcpListener,
    reader: &ReadHandle,
    offset: u64,
    len: usize,
    steps: impl FnOnce(&dyn Fn(HttpResponder)),
) -> Result<Vec<u8>, ReadError> {
    std::thread::scope(|scope| {
        let task = scope.spawn(|| reader.read_at(offset, len));
        let serve = |f: HttpResponder| {
            serve_one_http(listener, expires(), &|| task.is_finished(), |req| {
                Some(f(req))
            });
        };
        steps(&serve);
        task.join().unwrap()
    })
}

/// Real HTTP framing, one explicitly authorized ephemeral loopback address. No
/// proxy, DNS, redirects, file inputs or ambient credentials participate.
fn exchange(reply: &[u8], revoke: bool) -> (Result<Vec<u8>, ReadError>, ReadHandle) {
    let (listener, addr, url) = bind_http();
    let source = local_source(addr, &url, HttpAuth::Anonymous);
    let reader = source.grant(ReadPurpose::Open, 1..4, expires()).unwrap();
    let sibling = source.grant(ReadPurpose::Open, 0..5, expires()).unwrap();
    assert_eq!(reader.read_at(0, 5), Err(ReadError::InvalidRange));
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    let result = std::thread::scope(|scope| {
        let task = scope.spawn(|| reader.read_at(1, 3));
        serve_one_http(&listener, expires(), &|| task.is_finished(), |request| {
            assert!(request.starts_with("GET /dav/untitled HTTP/1.1\r\n"));
            assert!(request.contains("\r\nRange: bytes=1-3\r\n"));
            assert!(request.contains("\r\nIf-Match: \"v1\"\r\n"));
            if revoke {
                reader.revoke();
                None
            } else {
                Some(reply.to_vec())
            }
        });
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

fn header_value<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

#[test]
fn http_basic_auth_range_read_and_bad_credentials_fail_closed() {
    let (listener, addr, url) = bind_http();
    let source = local_source(addr, &url, HttpAuth::basic("alice", "s3cr3t").unwrap());
    let reader = source.grant(ReadPurpose::Open, 1..4, expires()).unwrap();
    let ok = run_http_read(&listener, &reader, 1, 3, |serve| {
        serve(Box::new(|req| {
            assert!(req.starts_with("GET /dav/untitled HTTP/1.1\r\n"));
            assert_eq!(
                header_value(req, "Authorization"),
                Some("Basic YWxpY2U6czNjcjN0")
            );
            r206("1-3", "PDF")
        }));
    });
    assert_eq!(ok.unwrap(), b"PDF");
    assert!(!source.is_revoked());
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);

    let bad_source = local_source(addr, &url, HttpAuth::basic("alice", "wrong").unwrap());
    let bad_reader = bad_source
        .grant(ReadPurpose::Open, 1..4, expires())
        .unwrap();
    let sibling = bad_source
        .grant(ReadPurpose::Open, 0..5, expires())
        .unwrap();
    let err = run_http_read(&listener, &bad_reader, 1, 3, |serve| {
        serve(Box::new(|req| {
            assert!(header_value(req, "Authorization").is_some_and(|v| v.starts_with("Basic ")));
            r401("WWW-Authenticate: Basic realm=\"NAS\"\r\n")
        }));
    });
    assert_eq!(
        (err, bad_source.is_revoked(), sibling.check()),
        (Err(ReadError::Denied), true, Err(ReadError::Revoked))
    );
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn http_digest_sha256_caches_nc_refreshes_stale_nonce_and_supports_md5_fallback() {
    let (listener, addr, url) = bind_http();
    let source = local_source(addr, &url, HttpAuth::auto("alice", "s3cr3t").unwrap());
    let reader = source.grant(ReadPurpose::Open, 0..5, expires()).unwrap();

    let first = run_http_read(&listener, &reader, 0, 2, |serve| {
        serve(Box::new(|req1| {
            assert!(header_value(req1, "Authorization").is_none());
            r401(
                "WWW-Authenticate: Basic realm=\"NAS\"\r\n\
                 WWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=MD5, nonce=\"n1\"\r\n\
                 WWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=SHA-256, nonce=\"n1\", opaque=\"op1\"\r\n",
            )
        }));
        serve(Box::new(|req2| {
            let auth2 = header_value(req2, "Authorization").expect("digest retry auth");
            assert!(auth2.starts_with("Digest "), "got {auth2}");
            for needle in [
                r#"username="alice""#,
                r#"realm="NAS""#,
                r#"nonce="n1""#,
                r#"uri="/dav/untitled""#,
                "algorithm=SHA-256",
                "nc=00000001",
                r#"opaque="op1""#,
            ] {
                assert!(auth2.contains(needle));
            }
            r206("0-1", "%P")
        }));
    });
    assert_eq!(first.unwrap(), b"%P");

    let second = run_http_read(&listener, &reader, 2, 2, |serve| {
        serve(Box::new(|req3| {
            let auth3 = header_value(req3, "Authorization").expect("cached digest auth");
            assert!(
                auth3.contains(r#"nonce="n1""#)
                    && auth3.contains("algorithm=SHA-256")
                    && auth3.contains("nc=00000002")
            );
            r206("2-3", "DF")
        }));
    });
    assert_eq!(second.unwrap(), b"DF");

    let third = run_http_read(&listener, &reader, 4, 1, |serve| {
        serve(Box::new(|req4| {
            assert!(
                header_value(req4, "Authorization")
                    .unwrap()
                    .contains("nc=00000003")
            );
            r401(
                "WWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=SHA-256, nonce=\"n2\", stale=true\r\n",
            )
        }));
        serve(Box::new(|req5| {
            let auth5 = header_value(req5, "Authorization").expect("refreshed digest auth");
            assert!(auth5.contains(r#"nonce="n2""#) && auth5.contains("nc=00000001"));
            r206("4-4", "-")
        }));
    });
    assert_eq!(third.unwrap(), b"-");
    assert!(!source.is_revoked());

    let md5_source = local_source(addr, &url, HttpAuth::digest("alice", "s3cr3t").unwrap());
    let md5_reader = md5_source
        .grant(ReadPurpose::Open, 1..4, expires())
        .unwrap();
    let md5_ok = run_http_read(&listener, &md5_reader, 1, 3, |serve| {
        serve(Box::new(|req1| {
            assert!(header_value(req1, "Authorization").is_none());
            r401(
                "WWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=MD5, nonce=\"m1\"\r\n",
            )
        }));
        serve(Box::new(|req2| {
            let auth2 = header_value(req2, "Authorization").unwrap();
            assert!(auth2.contains("algorithm=MD5") && auth2.contains(r#"nonce="m1""#));
            r206("1-3", "PDF")
        }));
    });
    assert_eq!(md5_ok.unwrap(), b"PDF");

    let fail_source = local_source(addr, &url, HttpAuth::digest("alice", "wrong").unwrap());
    let fail_reader = fail_source
        .grant(ReadPurpose::Open, 1..4, expires())
        .unwrap();
    let fail_res = run_http_read(&listener, &fail_reader, 1, 3, |serve| {
        for _ in 0..2 {
            serve(Box::new(|_| {
                r401(
                    "WWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=SHA-256, nonce=\"bad\"\r\n",
                )
            }));
        }
    });
    assert_eq!(
        (fail_res, fail_source.is_revoked()),
        (Err(ReadError::Denied), true)
    );
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn digest_401_without_challenge_clears_cached_session() {
    let (listener, addr, url) = bind_http();
    let source = local_source(addr, &url, HttpAuth::digest("alice", "s3cr3t").unwrap());
    let reader = source.grant(ReadPurpose::Open, 0..5, expires()).unwrap();
    let ok = run_http_read(&listener, &reader, 0, 2, |serve| {
        serve(Box::new(|_| {
            r401(
                "WWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=SHA-256, nonce=\"n1\"\r\n",
            )
        }));
        serve(Box::new(|_| r206("0-1", "%P")));
    });
    assert_eq!(ok.unwrap(), b"%P");
    let has_session = || match &source.0.data {
        Data::Http(remote) => remote.has_auth_session(),
        _ => unreachable!(),
    };
    assert!(has_session());
    let err = run_http_read(&listener, &reader, 2, 2, |serve| {
        serve(Box::new(|req| {
            assert!(
                header_value(req, "Authorization")
                    .unwrap()
                    .contains(r#"nonce="n1""#)
            );
            r401("")
        }));
    });
    assert_eq!(err, Err(ReadError::Denied));
    assert!(!has_session());
}

#[test]
fn authenticated_http_redirect_never_forwards_credentials() {
    let (listener, addr, url) = bind_http();
    let (other, other_addr, _) = bind_http();
    let source = local_source(addr, &url, HttpAuth::basic("alice", "s3cr3t").unwrap());
    let reader = source.grant(ReadPurpose::Open, 1..4, expires()).unwrap();
    let reply = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{other_addr}/steal\r\nContent-Length: 0\r\n\r\n"
    );
    let result = run_http_read(&listener, &reader, 1, 3, move |serve| {
        serve(Box::new(move |req| {
            assert_eq!(
                header_value(req, "Authorization"),
                Some("Basic YWxpY2U6czNjcjN0")
            );
            reply.as_bytes().to_vec()
        }));
    });
    assert!(matches!(
        result,
        Err(ReadError::InvalidResponse | ReadError::Denied)
    ));
    assert!(source.is_revoked());
    assert_eq!(other.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}
