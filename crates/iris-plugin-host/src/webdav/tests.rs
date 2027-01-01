use super::*;

const QUERY: Query = Query {
    display_names: true,
};

fn folder() -> Folder {
    Folder::review(ProfileMode::Normal, "https://fixture.invalid/dav").unwrap()
}

fn row(href: &str, props: &str) -> String {
    format!(
        "<response><href>{href}</href><propstat><prop>{props}</prop><status>HTTP/1.1 200 OK</status></propstat></response>"
    )
}

fn parse(dir: &Folder, rows: &str) -> Result<Vec<Entry>, Error> {
    listing::parse_response(
        dir,
        format!(r#"<multistatus xmlns="DAV:">{rows}</multistatus>"#).as_bytes(),
        true,
    )
}

#[test]
fn review_is_anonymous_and_does_not_grant_another_collection() {
    for mode in [ProfileMode::Safe, ProfileMode::Private] {
        assert!(matches!(
            Folder::review(mode, "https://fixture.invalid/"),
            Err(Error::Denied)
        ));
    }
    for value in [
        "https://name:fixture@fixture.invalid/dav/",
        "https://fixture.invalid/dav/?source=fixture",
        "https://fixture.invalid/dav/#fixture",
        "https://fixture.invalid/dav/../",
        "https://fixture.invalid/dav/%2e%2e/",
        "https://fixture.invalid/dav/%255c/",
        "https://fixture.invalid/dav//",
        "https:/fixture.invalid/other://name",
        "file:///dav",
    ] {
        assert!(
            matches!(
                Folder::review(ProfileMode::Normal, value),
                Err(Error::Address)
            ),
            "{value}"
        );
    }
    let root = folder();
    assert_eq!(root.url().as_str(), "https://fixture.invalid/dav/");
    assert!(root.parent().is_none());
    assert!(!root.same_collection(&folder()));
    let expiry = Instant::now() + Duration::from_secs(1);
    let token = HttpCancel::new();
    let other = NetworkScope::new(root.url().join("other/").unwrap());
    assert!(matches!(
        root.list_with_query(QUERY, &other, &WebDavAuth::Anonymous, false, &token, expiry),
        Err(Error::Denied)
    ));
    token.cancel();
    let scoped = NetworkScope::new(root.url().clone());
    assert!(matches!(
        root.list_with_query(
            QUERY,
            &scoped,
            &WebDavAuth::Anonymous,
            false,
            &token,
            expiry
        ),
        Err(Error::Cancelled)
    ));
}

#[test]
fn only_successful_direct_children_survive_and_no_suffix_selects_a_viewer() {
    let mut rows = String::new();
    for bad in [
        "/dav/",
        "/dav/..",
        "../other",
        "bad%2fsub",
        "%252F",
        "bad%5cname",
        "bad%0Aname",
        "bad%FF",
        "/dav2/book.pdf",
        "/dav/sub/book.pdf",
        "//fixture.invalid/dav/x",
        "https://other.invalid/dav/x",
        "https://fixture.invalid/else/../dav/y",
        "/dav/name?query",
        "unverified/",
    ] {
        rows.push_str(&row(bad, ""));
    }
    rows.push_str(&row("/dav/private", "").replace("200 OK", "403 Forbidden"));
    rows.push_str(&row(
        "/dav/book.PDF",
        "<getetag>&quot;1&quot;</getetag><getcontentlength>42</getcontentlength>",
    ));
    rows.push_str(&row(
        "https://fixture.invalid/dav/opaque",
        "<displayname>video.mp4</displayname>",
    ));
    rows.push_str(&row(
        "weak",
        r#"<getetag>W/"1"</getetag><getcontentlength>-5</getcontentlength>"#,
    ));
    let entries = parse(&folder(), &rows).unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].name, "book.PDF");
    assert!(
        matches!(&entries[0].target, Target::File{size:Some(42),etag:Some(tag),..} if tag == r#""1""#)
    );
    assert_eq!(entries[1].name, "opaque · video.mp4");
    assert!(
        matches!(&entries[1].target, Target::File{url,etag:None,..} if url.path() == "/dav/opaque")
    );
    assert!(matches!(
        &entries[2].target,
        Target::File { size: None, .. }
    ));
}

#[test]
fn split_property_groups_cannot_import_denied_or_conflicting_revisions() {
    let dir = folder();
    let long_name = "界".repeat(255);
    let rows = format!(
        r#"<response><href>/dav/{long_name}</href>
        <propstat><prop><getcontentlength>16</getcontentlength></prop><status>HTTP/1.1 200 OK</status></propstat>
        <propstat><prop><getetag>"v2"</getetag></prop><status>HTTP/1.1 200 OK</status></propstat>
        <propstat><prop><getetag>"denied"</getetag></prop><status>HTTP/1.1 403 Forbidden</status></propstat>
        </response>"#
    );
    let entries = parse(&dir, &rows).unwrap();
    assert_eq!(entries[0].name, long_name);
    assert!(
        matches!(&entries[0].target,Target::File {size:Some(16),etag:Some(tag),..} if tag == r#""v2""#)
    );
    assert!(matches!(
        parse(&dir, &rows.replace("403 Forbidden", "200 OK")),
        Err(Error::Response)
    ));
}

#[test]
fn explicit_directory_membership_stops_at_the_reviewed_root() {
    let root = folder();
    let rows = row(
        "/dav/manual%20one/",
        "<resourcetype><collection/></resourcetype>",
    );
    let items = parse(&root, &rows).unwrap();
    let Target::Folder(dir) = &items[0].target else {
        panic!()
    };
    assert_eq!(dir.url().path(), "/dav/manual%20one/");
    assert_eq!(dir.names(), ["dav", "manual one"]);
    assert!(root.same_collection(dir));
    let parent = dir.parent().unwrap();
    assert_eq!(parent.url(), root.url());
    assert!(parent.parent().is_none());
    assert_eq!(parse(dir, &row("/dav/book.PDF", "")).unwrap().len(), 0);
    let root = Folder::review(ProfileMode::Normal, "https://fixture.invalid").unwrap();
    assert!(root.names().is_empty());
    let entries = parse(
        &root,
        &row("/dav/", "<resourcetype><collection/></resourcetype>"),
    )
    .unwrap();
    let Target::Folder(dir) = &entries[0].target else {
        panic!()
    };
    assert_eq!(dir.parent().unwrap().url(), root.url());
}

#[test]
fn malformed_or_over_budget_responses_are_not_partial_successes() {
    let dir = folder();
    let duplicate = row("/dav/book", "") + &row("%62ook", "");
    let multiple = row("book", "<getetag>a</getetag><getetag>b</getetag>");
    let conflicting = row("book", "").replace("200 OK", "403 Denied") + &row("book", "");
    for value in [duplicate, multiple, conflicting] {
        assert!(matches!(parse(&dir, &value), Err(Error::Response)));
    }
    for xml in [
        r#"<!DOCTYPE root [<!ENTITY a "text">]><multistatus xmlns="DAV:">&a;</multistatus>"#,
        "<multistatus/>",
    ] {
        assert!(matches!(
            listing::parse_response(&dir, xml.as_bytes(), true),
            Err(Error::Response)
        ));
    }
    let rows = (0..=10_000)
        .map(|i| row(&i.to_string(), ""))
        .collect::<String>();
    assert!(matches!(parse(&dir, &rows), Err(Error::Limit)));
    let overflow = row("first", "") + &row(&"x".repeat(1025), "");
    assert!(matches!(parse(&dir, &overflow), Err(Error::Limit)));
}

#[test]
fn webdav_rejects_rfc3986_scheme_prefixed_relative_hrefs_while_preserving_encoded_colons() {
    let dir = folder();
    let xml = [
        row("javascript:alert(1)", ""),
        row("file:secret.mp4", ""),
        row("https:evil.example/video.mp4", ""),
        row("urn:uuid:1234", ""),
        row("/dav/clip%3A01.mp4", ""),
        row("clip%3A02.mp4", ""),
    ]
    .concat();
    let items = parse(&dir, &xml).unwrap();
    let names: Vec<&str> = items.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["clip:01.mp4", "clip:02.mp4"]);
}

fn loopback_folder_and_scope(addr: std::net::SocketAddr) -> (Folder, NetworkScope) {
    let url = format!("http://{addr}/dav/");
    let dir = Folder::review(ProfileMode::Normal, &url).unwrap();
    let scope = NetworkScope::new(dir.url().clone());
    (dir, scope)
}

fn accept_propfind(
    listener: &std::net::TcpListener,
    end: Instant,
    done: &impl Fn() -> bool,
) -> (std::net::TcpStream, String) {
    use std::io::{BufRead, BufReader, ErrorKind, Read};

    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                assert!(
                    !done() && Instant::now() < end,
                    "timed out waiting for PROPFIND"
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
    let mut reader = BufReader::new(&socket);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert!(head.len() < 8192 && reader.read_line(&mut head).unwrap() > 0);
    }
    let content_len = head
        .lines()
        .skip(1)
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    if content_len > 0 {
        let mut body = vec![0u8; content_len];
        reader.read_exact(&mut body).unwrap();
    }
    drop(reader);
    (socket, head)
}

fn req_header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn sha256_hex(input: &[u8]) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(input);
    iris_base::text::hex_encode(ctx.finish().as_ref())
}

fn digest_param<'a>(header: &'a str, key: &str) -> Option<&'a str> {
    let rest = header.strip_prefix("Digest ")?;
    for part in rest.split(',') {
        let trimmed = part.trim();
        let (k, v) = trimmed.split_once('=')?;
        if k.trim().eq_ignore_ascii_case(key) {
            return Some(v.trim().trim_matches('"'));
        }
    }
    None
}

#[test]
fn webdav_plaintext_public_auth_denied_and_anonymous_401_requires_auth() {
    use std::io::Write;
    use std::net::{Ipv4Addr, TcpListener};

    let public_http = Folder::review(ProfileMode::Normal, "http://fixture.invalid/dav").unwrap();
    let public_scope = NetworkScope::new(public_http.url().clone());
    let cancel = HttpCancel::new();
    let expiry = Instant::now() + Duration::from_secs(5);
    for auth in [
        WebDavAuth::basic("alice", "s3cr3t").unwrap(),
        WebDavAuth::digest("alice", "s3cr3t").unwrap(),
        WebDavAuth::auto("alice", "s3cr3t").unwrap(),
    ] {
        assert_eq!(
            public_http
                .list_with_query(QUERY, &public_scope, &auth, false, &cancel, expiry)
                .err(),
            Some(Error::Denied)
        );
    }

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let (dir, scope) = loopback_folder_and_scope(addr);
    let res = std::thread::scope(|s| {
        let task = s.spawn(|| {
            dir.list_with_query(
                QUERY,
                &scope,
                &WebDavAuth::Anonymous,
                false,
                &cancel,
                expiry,
            )
        });
        let (mut sock, head) = accept_propfind(&listener, expiry, &|| task.is_finished());
        assert!(head.starts_with("PROPFIND /dav/ HTTP/1.1\r\n"));
        assert!(req_header(&head, "Authorization").is_none());
        sock.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"NAS\"\r\nContent-Length: 0\r\n\r\n",
        )
        .unwrap();
        drop(sock);
        task.join().unwrap()
    });
    assert_eq!(res.err(), Some(Error::AuthRequired));
}

#[test]
fn webdav_basic_lists_unknown_extensions_and_rejects_bad_creds_without_retry() {
    use std::io::{ErrorKind, Write};
    use std::net::{Ipv4Addr, TcpListener};

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = HttpCancel::new();
    let expiry = Instant::now() + Duration::from_secs(5);
    let (dir, scope) = loopback_folder_and_scope(addr);

    let xml = format!(
        r#"<multistatus xmlns="DAV:">{}{}{}{}</multistatus>"#,
        row(
            "/dav/manual.pdf",
            r#"<getetag>"p1"</getetag><getcontentlength>100</getcontentlength>"#,
        ),
        row(
            "/dav/deck.cards",
            r#"<getetag>"c1"</getetag><getcontentlength>64</getcontentlength>"#,
        ),
        row(
            "/dav/notes",
            r#"<getetag>"n1"</getetag><getcontentlength>12</getcontentlength>"#,
        ),
        row("/dav/sub/", "<resourcetype><collection/></resourcetype>"),
    );
    let reply = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    );
    let basic = WebDavAuth::basic("alice", "s3cr3t").unwrap();
    let entries = std::thread::scope(|s| {
        let task = s.spawn(|| dir.list_with_query(QUERY, &scope, &basic, true, &cancel, expiry));
        let (mut sock, head) = accept_propfind(&listener, expiry, &|| task.is_finished());
        assert!(head.starts_with("PROPFIND /dav/ HTTP/1.1\r\n"));
        assert_eq!(req_header(&head, "Depth"), Some("1"));
        assert_eq!(
            req_header(&head, "Authorization"),
            Some("Basic YWxpY2U6czNjcjN0")
        );
        sock.write_all(reply.as_bytes()).unwrap();
        drop(sock);
        task.join().unwrap()
    })
    .unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["manual.pdf", "deck.cards", "notes", "sub"]);

    // Bad Basic credentials return AuthRequired in 1 request (no duplicate Basic retry).
    let wrong = WebDavAuth::basic("alice", "wrong").unwrap();
    let err = std::thread::scope(|s| {
        let task = s.spawn(|| dir.list_with_query(QUERY, &scope, &wrong, true, &cancel, expiry));
        let (mut sock, _) = accept_propfind(&listener, expiry, &|| task.is_finished());
        sock.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"NAS\"\r\nContent-Length: 0\r\n\r\n",
        )
        .unwrap();
        drop(sock);
        task.join().unwrap()
    });
    assert_eq!(err.err(), Some(Error::AuthRequired));
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn webdav_digest_sha256_md5_auto_and_bad_credentials() {
    use std::io::{ErrorKind, Write};
    use std::net::{Ipv4Addr, TcpListener};

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = HttpCancel::new();
    let expiry = Instant::now() + Duration::from_secs(5);
    let (dir, scope) = loopback_folder_and_scope(addr);

    let xml = format!(
        r#"<multistatus xmlns="DAV:">{}</multistatus>"#,
        row("/dav/opaque.bin", r#"<getetag>"v1"</getetag>"#),
    );
    let ok_reply = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    );

    // 1. Auto prefers Digest SHA-256 over Basic/MD5 and independently verifies SHA-256 response hash.
    let auto = WebDavAuth::auto("alice", "s3cr3t").unwrap();
    let entries = std::thread::scope(|s| {
        let task = s.spawn(|| dir.list_with_query(QUERY, &scope, &auto, true, &cancel, expiry));
        let (mut s1, h1) = accept_propfind(&listener, expiry, &|| task.is_finished());
        assert!(req_header(&h1, "Authorization").is_none());
        s1.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"NAS\"\r\nWWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=MD5, nonce=\"n-dav\"\r\nWWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=SHA-256, nonce=\"n-dav\", opaque=\"o1\"\r\nContent-Length: 0\r\n\r\n",
        )
        .unwrap();
        drop(s1);

        let (mut s2, h2) = accept_propfind(&listener, expiry, &|| task.is_finished());
        let auth = req_header(&h2, "Authorization").expect("digest retry");
        assert_eq!(digest_param(auth, "username"), Some("alice"));
        assert_eq!(digest_param(auth, "realm"), Some("NAS"));
        assert_eq!(digest_param(auth, "nonce"), Some("n-dav"));
        assert_eq!(digest_param(auth, "uri"), Some("/dav/"));
        assert_eq!(digest_param(auth, "algorithm"), Some("SHA-256"));
        assert_eq!(digest_param(auth, "nc"), Some("00000001"));
        assert_eq!(digest_param(auth, "opaque"), Some("o1"));
        let cnonce = digest_param(auth, "cnonce").expect("cnonce");
        let ha1 = sha256_hex(b"alice:NAS:s3cr3t");
        let ha2 = sha256_hex(b"PROPFIND:/dav/");
        let expected = sha256_hex(format!("{ha1}:n-dav:00000001:{cnonce}:auth:{ha2}").as_bytes());
        assert_eq!(digest_param(auth, "response"), Some(expected.as_str()));

        s2.write_all(ok_reply.as_bytes()).unwrap();
        drop(s2);
        task.join().unwrap()
    })
    .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "opaque.bin");

    // 2. Digest MD5 fallback succeeds when server advertises MD5-only.
    let digest = WebDavAuth::digest("alice", "s3cr3t").unwrap();
    let entries_md5 = std::thread::scope(|s| {
        let task = s.spawn(|| dir.list_with_query(QUERY, &scope, &digest, true, &cancel, expiry));
        let (mut s1, h1) = accept_propfind(&listener, expiry, &|| task.is_finished());
        assert!(req_header(&h1, "Authorization").is_none());
        s1.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=MD5, nonce=\"m-dav\"\r\nContent-Length: 0\r\n\r\n",
        )
        .unwrap();
        drop(s1);

        let (mut s2, h2) = accept_propfind(&listener, expiry, &|| task.is_finished());
        let auth = req_header(&h2, "Authorization").expect("md5 digest retry");
        assert_eq!(digest_param(auth, "algorithm"), Some("MD5"));
        assert_eq!(digest_param(auth, "nonce"), Some("m-dav"));
        assert_eq!(digest_param(auth, "response").map(str::len), Some(32));
        s2.write_all(ok_reply.as_bytes()).unwrap();
        drop(s2);
        task.join().unwrap()
    })
    .unwrap();
    assert_eq!(entries_md5.len(), 1);

    // 3. Repeated 401 stops after single retry and returns AuthRequired.
    let bad = WebDavAuth::digest("alice", "wrong").unwrap();
    let err = std::thread::scope(|s| {
        let task = s.spawn(|| dir.list_with_query(QUERY, &scope, &bad, true, &cancel, expiry));
        for _ in 0..2 {
            let (mut sock, _) = accept_propfind(&listener, expiry, &|| task.is_finished());
            sock.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"NAS\", qop=\"auth\", algorithm=SHA-256, nonce=\"bad\"\r\nContent-Length: 0\r\n\r\n",
            )
            .unwrap();
            drop(sock);
        }
        task.join().unwrap()
    });
    assert_eq!(err.err(), Some(Error::AuthRequired));
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn webdav_redirect_is_denied_and_never_forwards_credentials() {
    use std::io::{ErrorKind, Write};
    use std::net::{Ipv4Addr, TcpListener};

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    other.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = HttpCancel::new();
    let expiry = Instant::now() + Duration::from_secs(5);
    let (dir, scope) = loopback_folder_and_scope(addr);

    let reply = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{}/steal/\r\nContent-Length: 0\r\n\r\n",
        other.local_addr().unwrap()
    );
    let basic = WebDavAuth::basic("alice", "s3cr3t").unwrap();
    let err = std::thread::scope(|s| {
        let task = s.spawn(|| dir.list_with_query(QUERY, &scope, &basic, true, &cancel, expiry));
        let (mut sock, head) = accept_propfind(&listener, expiry, &|| task.is_finished());
        assert_eq!(
            req_header(&head, "Authorization"),
            Some("Basic YWxpY2U6czNjcjN0")
        );
        sock.write_all(reply.as_bytes()).unwrap();
        drop(sock);
        task.join().unwrap()
    });
    assert_eq!(err.err(), Some(Error::Denied));
    assert_eq!(other.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn webdav_cancellation_during_body_read_returns_cancelled_not_response() {
    use std::io::Write;
    use std::net::{Ipv4Addr, TcpListener};

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = HttpCancel::new();
    let expiry = Instant::now() + Duration::from_secs(5);
    let (dir, scope) = loopback_folder_and_scope(addr);

    let err = std::thread::scope(|s| {
        let cancel_client = cancel.clone();
        let task = s.spawn(move || {
            dir.list_with_query(
                QUERY,
                &scope,
                &WebDavAuth::Anonymous,
                false,
                &cancel_client,
                expiry,
            )
        });
        let (mut sock, _) = accept_propfind(&listener, expiry, &|| task.is_finished());
        // Send 207 headers and a partial body, then trigger cancellation before completing body.
        sock.write_all(
            b"HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: 4096\r\n\r\n<d:multistatus>",
        )
        .unwrap();
        sock.flush().unwrap();
        cancel.cancel();
        // Close socket after cancelling so the reader wakes promptly if blocked in read().
        std::thread::sleep(Duration::from_millis(20));
        drop(sock);
        task.join().unwrap()
    });
    assert_eq!(err.err(), Some(Error::Cancelled));
}
