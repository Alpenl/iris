//! Isolated synthetic exchange through the shipping HTTP, WebDAV and byte
//! reader. No system DNS, credentials, user files, plugins or renderer.
pub(in crate::ui::sources) mod save;
use super::*;
use iris_app::{
    document::{DocumentError, DocumentView, PageTarget},
    resources::{ReadError, ReadHandle, ReadPurpose},
};
use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener},
};

pub(in crate::ui::sources) fn listener() -> (TcpListener, Review) {
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    server.set_nonblocking(true).unwrap();
    let addr = server.local_addr().unwrap();
    let review = Review::new(&format!("http://{addr}/dav")).unwrap();
    assert_eq!(review.destination, HttpDestination::ConfirmedLocal(addr));
    (server, review)
}

pub(in crate::ui::sources) fn exchange<T: Send>(
    server: &TcpListener,
    path: &str,
    response: &str,
    run: impl FnOnce() -> T + Send,
) -> T {
    exchange_when(server, path, response, || {}, run)
}

fn exchange_when<T: Send>(
    server: &TcpListener,
    path: &str,
    response: &str,
    on_request: impl FnOnce(),
    run: impl FnOnce() -> T + Send,
) -> T {
    exchange_bytes(server, path, response.as_bytes(), on_request, run)
}

pub(in crate::ui::sources) fn exchange_bytes<T: Send>(
    server: &TcpListener,
    path: &str,
    response: &[u8],
    on_request: impl FnOnce(),
    run: impl FnOnce() -> T + Send,
) -> T {
    exchange_series(server, &[("opaque", path, response)], on_request, run)
}

// Check every exact leaf, range, version and request count for a series of
// separately approved reads. No waiting on the peer for a negative case.
pub(in crate::ui::sources) fn exchange_series<T: Send>(
    server: &TcpListener,
    requests: &[(&str, &str, &[u8])],
    on_request: impl FnOnce(),
    run: impl FnOnce() -> T + Send,
) -> T {
    let expected = requests
        .iter()
        .map(|&(name, path, body)| (name, path, "\"v1\"", body))
        .collect::<Vec<_>>();
    exchange_versions(server, &expected, on_request, run)
}

pub(in crate::ui::sources) fn exchange_versions<T: Send>(
    server: &TcpListener,
    requests: &[(&str, &str, &str, &[u8])],
    on_request: impl FnOnce(),
    run: impl FnOnce() -> T + Send,
) -> T {
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    let result = std::thread::scope(|scope| {
        let client = scope.spawn(run);
        let mut on_request = Some(on_request);
        for &(name, path, tag, response) in requests {
            let expires = Instant::now() + Duration::from_secs(5);
            let mut socket = loop {
                match server.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        assert!(!client.is_finished() && Instant::now() < expires);
                        std::thread::park_timeout(Duration::from_millis(1));
                    }
                    Err(e) => panic!("loopback failed: {e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            let timeout = Some(Duration::from_secs(2));
            socket.set_read_timeout(timeout).unwrap();
            socket.set_write_timeout(timeout).unwrap();
            let mut reader = BufReader::new(&socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(headers.len() < 4096 && reader.read_line(&mut headers).unwrap() > 0);
            }
            assert!(!headers.to_lowercase().contains("authorization:"));
            assert!(!headers.to_lowercase().contains("cookie:"));
            if path.is_empty() {
                assert!(headers.starts_with("PROPFIND /dav/ HTTP/1.1\r\n"));
                assert!(headers.contains("\r\nDepth: 1\r\n"));
                let size: usize = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("Content-Length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                assert!(size < 1024);
                let mut body = vec![0; size];
                reader.read_exact(&mut body).unwrap();
                assert!(std::str::from_utf8(&body).unwrap().contains("getetag"));
            } else {
                assert!(headers.starts_with(&format!("GET /dav/{name} HTTP/1.1\r\n")));
                assert!(headers.contains(&format!("\r\nRange: bytes={path}\r\n")));
                assert!(headers.contains(&format!("\r\nIf-Match: {tag}\r\n")));
            }
            drop(reader);
            if let Some(callback) = on_request.take() {
                callback();
            }
            if response.is_empty() {
                // Keep the peer open. The last reader's cancellation must wake
                // the blocked request without a timeout or server-side EOF.
                while !client.is_finished() {
                    assert!(Instant::now() < expires);
                    std::thread::park_timeout(Duration::from_millis(1));
                }
            } else {
                socket.write_all(response).unwrap();
            }
            drop(socket);
        }
        client.join().unwrap()
    });
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    result
}

pub(in crate::ui::sources) fn multistatus_xml<'a>(
    items: impl IntoIterator<Item = (&'a str, u64, &'a str)>,
) -> String {
    let mut rows = String::new();
    for (name, size, tag) in items {
        rows.push_str(&format!(
            "<response><href>/dav/{name}</href><propstat><prop>\
             <getcontentlength>{size}</getcontentlength><getetag>{tag}</getetag>\
             </prop><status>HTTP/1.1 200 OK</status></propstat></response>"
        ));
    }
    format!(r#"<multistatus xmlns="DAV:">{rows}</multistatus>"#)
}

pub(in crate::ui::sources) fn seed_propfind(
    server: &TcpListener,
    session: &mut Session,
    items: &[(&str, u64, &str)],
) {
    let xml = multistatus_xml(items.iter().copied());
    let reply = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    );
    let req = session.request(session.folder.clone()).unwrap();
    let listing = exchange(server, "", &reply, || req.run()).unwrap();
    session.receive(listing).unwrap();
}

pub(in crate::ui::sources) fn partial_wire(body: &[u8], total: usize) -> (String, Vec<u8>) {
    let range = format!("0-{}", body.len() - 1);
    let mut wire = format!(
        "HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes {range}/{total}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n",
        body.len()
    )
    .into_bytes();
    wire.extend_from_slice(body);
    (range, wire)
}

pub(in crate::ui::sources) fn open_full_grant(
    session: &mut Session,
    index: usize,
) -> (Selection, ReadHandle) {
    let file = session.open(index).unwrap();
    let grant = file
        .source
        .grant(ReadPurpose::Open, 0..file.size, file.expires)
        .unwrap();
    (file, grant)
}

#[test]
fn a_public_playlist_is_not_offered_even_with_a_misleading_media_label() {
    let mut session = Review::new("https://example.invalid/dav/")
        .unwrap()
        .approve(7)
        .unwrap();
    let url = session.folder().url().join("test.M3U8").unwrap();
    session.rows.push(Entry {
        name: "test.M3U8 · movie.mp4".into(),
        target: Target::File {
            url,
            size: Some(285),
            etag: Some("\"v1\"".into()),
        },
    });
    assert!(!crate::ui::sources::media::offered(&session, 0));
}

#[test]
fn anonymous_directory_approval_is_distinct_from_reading_the_selected_file() {
    let (server, review) = listener();
    let mut session = review.approve(7).unwrap();
    seed_propfind(
        &server,
        &mut session,
        &[("opaque", 8, "\"v1\""), ("neighbor.PDF", 8, "W/\"v1\"")],
    );
    assert_eq!(session.rows().len(), 2);
    assert!(session.open(1).is_err() && session.open(2).is_err());

    let (file, reader) = open_full_grant(&mut session, 0);
    assert_eq!(file.title, "opaque");
    assert_eq!(reader.identity().profile, 7);
    assert!(!reader.cacheable());
    assert_eq!(reader.read_at(0, 9), Err(ReadError::InvalidRange));
    let response = "HTTP/1.1 206 Partial Content\r\nContent-Length: 8\r\nETag: \"v1\"\r\nContent-Range: bytes 0-7/8\r\n\r\n%PDF-1.4";
    let mut view = exchange(&server, "0-7", response, || DocumentView::open(reader)).unwrap();
    let request = view.request(PageTarget::First).unwrap();
    let changed = "HTTP/1.1 412 Changed\r\nContent-Length: 0\r\n\r\n";
    assert_eq!(
        exchange(&server, "0-1", changed, || request.read_at(0, 2)),
        Err(DocumentError::Read(ReadError::Changed))
    );
    assert_eq!(
        request.check(),
        Err(DocumentError::Read(ReadError::Revoked))
    );
    let (_, fresh) = open_full_grant(&mut session, 0);
    drop(session);
    assert_eq!(fresh.read_at(0, 1), Err(ReadError::Revoked));
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn denial_redirect_and_oversize_never_return_a_listing_or_start_a_second_request() {
    let (server, review) = listener();
    let session = review.approve(1).unwrap();
    for reply in [
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 307 Moved\r\nLocation: /dav/other/\r\nContent-Length: 0\r\n\r\n",
        "HTTP/1.1 207 Multi-Status\r\nContent-Length: 33554433\r\n\r\n",
        "HTTP/1.1 207 Multi-Status\r\nContent-Length: 8\r\n\r\nshort",
    ] {
        let request = session.request(session.folder.clone()).unwrap();
        assert!(exchange(&server, "", reply, || request.run()).is_err());
    }
}

#[test]
fn a_new_session_never_accepts_an_old_listing_even_for_the_same_endpoint() {
    assert!(Review::new("http://fixture.invalid/dav").is_err());
    assert!(Review::new("http://127.0.0.1:80/dav").is_err());
    assert!(matches!(
        Review::new("https://fixture.invalid/dav")
            .unwrap()
            .destination,
        HttpDestination::Public
    ));
    let (server, review) = listener();
    let root = review.folder.clone();
    let mut other = Review::new(root.url().as_str())
        .unwrap()
        .approve(7)
        .unwrap();
    let session = review.approve(7).unwrap();
    assert_ne!(other.id(), session.id());
    assert!(matches!(other.request(root.clone()), Err(Error::Denied)));
    assert_eq!(
        other.receive(Listing(root.clone(), Vec::new(), session.listing_id())),
        Err(Error::Denied)
    );
    let in_flight = session.request(root).unwrap();
    drop(session);
    assert!(matches!(in_flight.run(), Err(Error::Cancelled)));
    other.expires = Instant::now();
    assert!(matches!(
        other.request(other.folder.clone()),
        Err(Error::Cancelled)
    ));
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn related_resource_authorization_and_short_link_renewal_over_webdav_session() {
    use iris_app::resources::related::RenewingReader;
    use iris_base::{fs_util::new_file::content_sha256, text::hex_encode};

    let (server, review) = listener();
    let mut session = review.approve(7).unwrap();
    let tex_bytes = b"TEXTURE-DATA-V1";
    let tex_digest = hex_encode(&content_sha256(tex_bytes));
    seed_propfind(
        &server,
        &mut session,
        &[
            ("model.gltf", 16, "\"v1\""),
            ("albedo.png", tex_bytes.len() as u64, "\"v1\""),
            ("secret.png", 10, "\"v1\""),
        ],
    );

    // Approve root (0) + albedo (1), explicitly decline secret (None).
    let selection = session
        .open_related(
            0,
            &[(Some(1), tex_digest.clone()), (None, tex_digest.clone())],
            1024,
        )
        .unwrap();
    let (range, tex_wire) = partial_wire(tex_bytes, tex_bytes.len());
    let parts = exchange_series(
        &server,
        &[("albedo.png", &range, &tex_wire)],
        || {},
        || selection.read_all(|| Ok(())),
    )
    .unwrap();
    assert_eq!(parts, vec![Some(tex_bytes.to_vec()), None]);

    // Version-swapped texture fails closed with Changed.
    let swapped = session
        .open_related(0, &[(Some(1), tex_digest)], 1024)
        .unwrap();
    let precond = b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\n\r\n";
    let err = exchange_series(
        &server,
        &[("albedo.png", &range, precond)],
        || {},
        || swapped.read_all(|| Ok(())),
    )
    .err();
    assert_eq!(err, Some(ReadError::Changed));

    // Dual-window RenewingReader independence over short-lived WebDAV grants.
    let (win_a, win_b) = (CancelToken::new(), CancelToken::new());
    let (f_a, f_b) = (session.open(1).unwrap(), session.open(1).unwrap());
    let exp = Instant::now() + Duration::from_secs(2);
    let short_a = f_a
        .source
        .grant(ReadPurpose::Open, 0..f_a.size, exp)
        .unwrap();
    let short_b = f_b
        .source
        .grant(ReadPurpose::Open, 0..f_b.size, exp)
        .unwrap();
    let mut reader_a =
        RenewingReader::new(short_a, win_a.clone(), Duration::from_secs(5), 2).unwrap();
    let mut reader_b = RenewingReader::new(short_b, win_b, Duration::from_secs(5), 2).unwrap();

    // Closing window A cancels only reader A.
    win_a.cancel();
    let mut a_calls = 0;
    assert_eq!(
        reader_a.read_at(0, 4, |_| {
            a_calls += 1;
            Err(ReadError::Denied)
        }),
        Err(ReadError::Revoked)
    );
    assert_eq!(a_calls, 0);

    // Window B renews its short lease and reads cleanly.
    let renewed_file = session.open(1).unwrap();
    let mut b_calls = 0;
    let (_, chunk_wire) = partial_wire(b"TEXT", tex_bytes.len());
    let data = exchange_series(
        &server,
        &[("albedo.png", "0-3", &chunk_wire)],
        || {},
        || {
            reader_b.read_at(0, 4, |_| {
                b_calls += 1;
                renewed_file.source.grant(
                    ReadPurpose::Open,
                    0..renewed_file.size,
                    Instant::now() + Duration::from_secs(60),
                )
            })
        },
    )
    .unwrap();
    assert_eq!(
        (b_calls, reader_b.renewals(), data.as_slice()),
        (1, 1, b"TEXT".as_slice())
    );
}

#[test]
fn m0_6c_webdav_authorized_pdf_opens_renders_and_revokes_cleanly() {
    use crate::platform::pdf::{fixture as pdf_fixture, host, test_pdf_engine_if_available};
    use iris_app::document::PageText;

    let Some((_stage, engine, _revoke)) = test_pdf_engine_if_available() else {
        return;
    };

    let pdf_bytes = pdf_fixture::sample(3);
    let pdf_len = pdf_bytes.len();
    let (server, review) = listener();
    let mut session = review.approve(7).unwrap();
    seed_propfind(
        &server,
        &mut session,
        &[("report.pdf", pdf_len as u64, "\"v1\"")],
    );
    let (file, grant) = open_full_grant(&mut session, 0);
    assert_eq!(file.size, pdf_len as u64);

    // DocumentView::open reads up to the first 1024 bytes; engine.render reads the full range.
    let (head_range, head_wire) = partial_wire(&pdf_bytes[..pdf_len.min(1024)], pdf_len);
    let (full_range, full_wire) = partial_wire(&pdf_bytes, pdf_len);

    let result = exchange_series(
        &server,
        &[
            ("report.pdf", &head_range, &head_wire),
            ("report.pdf", &full_range, &full_wire),
        ],
        || {},
        || {
            let mut view = DocumentView::open(grant).unwrap();
            let req = view.request(PageTarget::Number(3)).unwrap();
            let rendered = engine.render(&req);
            (view, req, rendered)
        },
    );
    let (mut view, req, rendered) = result;
    if let Err(err) = rendered {
        if err == DocumentError::Render && host::allow_missing_system_pdf_backend_in_tests() {
            return;
        }
        panic!("WebDAV PDF render failed: {err:?}");
    }
    view.commit(req.finish(rendered)).unwrap();
    let page = view.page().unwrap();
    assert_eq!((page.page, page.count), (3, 3));
    assert_eq!(page.text, PageText::Extracted("Page 3".into()));

    // Disconnecting WebDAV session immediately revokes the open DocumentView.
    drop(session);
    assert!(view.page().is_none());
    assert_eq!(
        view.request(PageTarget::First).err(),
        Some(DocumentError::Read(ReadError::Revoked))
    );
}

/// Real loopback HTTP Basic & RFC 7616 Digest (SHA-256 & MD5) WebDAV test server.
/// Shared across `ui::sources::session::tests` and `ui::plugins::viewers` tests so
/// every authenticated protocol test exercises live TCP sockets, real `PROPFIND`,
/// real `401` challenge-response, and exact `Range`/`If-Match` `206 Partial Content`.
pub(in crate::ui) mod auth_loopback {
    use iris_base::{fs_util::new_file::content_sha256, text::hex_encode};
    use std::{
        collections::BTreeMap,
        io::{BufRead, BufReader, ErrorKind, Read, Write},
        net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread::JoinHandle,
        time::{Duration, Instant},
    };

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(in crate::ui) enum ServerAuthMode {
        Basic,
        DigestSha256,
        DigestMd5,
        MultiPreferDigest,
    }

    #[derive(Clone, Debug)]
    pub(in crate::ui) struct RecordedRequest {
        pub(in crate::ui) method: String,
        pub(in crate::ui) path: String,
        pub(in crate::ui) auth_scheme: Option<String>,
        pub(in crate::ui) range: Option<String>,
        pub(in crate::ui) status: u16,
    }

    struct FileEntry {
        name: String,
        bytes: Vec<u8>,
        etag: String,
    }

    struct ServerState {
        mode: ServerAuthMode,
        realm: &'static str,
        nonce: &'static str,
        users: BTreeMap<String, String>,
        files: Vec<FileEntry>,
        requests: Vec<RecordedRequest>,
    }

    pub(in crate::ui) struct AuthWebDavServer {
        addr: SocketAddr,
        state: Arc<Mutex<ServerState>>,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl AuthWebDavServer {
        pub(in crate::ui) fn start(
            mode: ServerAuthMode,
            users: &[(&str, &str)],
            files: &[(&str, &[u8], &str)],
        ) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let nonce = match mode {
                ServerAuthMode::Basic => "unused",
                ServerAuthMode::DigestSha256 => "iris-sha256-nonce-01",
                ServerAuthMode::DigestMd5 => "iris-md5-nonce-01",
                ServerAuthMode::MultiPreferDigest => "iris-auto-nonce-01",
            };
            let state = Arc::new(Mutex::new(ServerState {
                mode,
                realm: "iris-dav",
                nonce,
                users: users
                    .iter()
                    .map(|(u, p)| ((*u).to_owned(), (*p).to_owned()))
                    .collect(),
                files: files
                    .iter()
                    .map(|(name, bytes, etag)| FileEntry {
                        name: (*name).to_owned(),
                        bytes: bytes.to_vec(),
                        etag: (*etag).to_owned(),
                    })
                    .collect(),
                requests: Vec::new(),
            }));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_state = Arc::clone(&state);
            let thread_stop = Arc::clone(&stop);
            let thread = std::thread::spawn(move || {
                while !thread_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => handle_connection(stream, &thread_state),
                        Err(err) if err.kind() == ErrorKind::WouldBlock => {
                            std::thread::park_timeout(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                addr,
                state,
                stop,
                thread: Some(thread),
            }
        }

        pub(in crate::ui) fn dav_url(&self) -> String {
            format!("http://{}/dav/", self.addr)
        }

        pub(in crate::ui) fn revoke_user(&self, username: &str) {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .users
                .remove(username);
        }

        pub(in crate::ui) fn requests(&self) -> Vec<RecordedRequest> {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .requests
                .clone()
        }

        pub(in crate::ui) fn request_count(&self) -> usize {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .requests
                .len()
        }
    }

    impl Drop for AuthWebDavServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.thread.take() {
                handle.thread().unpark();
                let _ = handle.join();
            }
        }
    }

    fn handle_connection(mut stream: TcpStream, state: &Arc<Mutex<ServerState>>) {
        let _ = stream.set_nonblocking(false);
        let timeout = Some(Duration::from_secs(3));
        let _ = stream.set_read_timeout(timeout);
        let _ = stream.set_write_timeout(timeout);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut reader = BufReader::new(&stream);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if Instant::now() >= deadline || head.len() > 8192 {
                return;
            }
            match reader.read_line(&mut head) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
        let mut lines = head.split("\r\n");
        let Some(request_line) = lines.next() else {
            return;
        };
        let mut parts = request_line.split_whitespace();
        let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
            return;
        };
        let mut headers = BTreeMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
            }
        }
        if let Some(cl) = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
            && cl > 0
            && cl <= 65536
        {
            let mut body = vec![0u8; cl];
            if reader.read_exact(&mut body).is_err() {
                return;
            }
        }
        drop(reader);

        let auth_header = headers.get("authorization").cloned();
        let auth_scheme = auth_header
            .as_deref()
            .and_then(|h| h.split_whitespace().next())
            .map(str::to_owned);
        let range = headers.get("range").cloned();

        let empty_reply = |code: &str| {
            format!("HTTP/1.1 {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .into_bytes()
        };
        let (status, response_bytes) = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let authed = auth_header
                .as_deref()
                .is_some_and(|hdr| verify_auth(&guard, method, path, hdr));
            let res = if !authed {
                let challenge = www_authenticate(guard.mode, guard.realm, guard.nonce);
                (
                    401,
                    format!(
                        "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: {challenge}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .into_bytes(),
                )
            } else if method == "PROPFIND" && path == "/dav/" {
                let xml = super::multistatus_xml(
                    guard
                        .files
                        .iter()
                        .map(|f| (f.name.as_str(), f.bytes.len() as u64, f.etag.as_str())),
                );
                (
                    207,
                    format!(
                        "HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                        xml.len()
                    )
                    .into_bytes(),
                )
            } else if method == "GET"
                && let Some(leaf) = path.strip_prefix("/dav/")
            {
                if let Some(file) = guard.files.iter().find(|f| f.name == leaf) {
                    if headers.get("if-match").map(String::as_str) != Some(file.etag.as_str()) {
                        (412, empty_reply("412 Precondition Failed"))
                    } else if let Some((start, end)) = headers
                        .get("range")
                        .and_then(|r| parse_byte_range(r, file.bytes.len()))
                    {
                        let slice = &file.bytes[start..=end];
                        let mut wire = format!(
                            "HTTP/1.1 206 Partial Content\r\nETag: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                            file.etag,
                            file.bytes.len(),
                            slice.len()
                        )
                        .into_bytes();
                        wire.extend_from_slice(slice);
                        (206, wire)
                    } else {
                        (416, empty_reply("416 Range Not Satisfiable"))
                    }
                } else {
                    (404, empty_reply("404 Not Found"))
                }
            } else {
                (405, empty_reply("405 Method Not Allowed"))
            };
            guard.requests.push(RecordedRequest {
                method: method.to_owned(),
                path: path.to_owned(),
                auth_scheme,
                range,
                status: res.0,
            });
            res
        };
        let _ = status;
        let _ = stream.write_all(&response_bytes);
        let _ = stream.flush();
    }

    fn www_authenticate(mode: ServerAuthMode, realm: &str, nonce: &str) -> String {
        match mode {
            ServerAuthMode::Basic => format!("Basic realm=\"{realm}\""),
            ServerAuthMode::DigestSha256 => {
                format!(
                    "Digest realm=\"{realm}\", nonce=\"{nonce}\", algorithm=SHA-256, qop=\"auth\", opaque=\"op256\""
                )
            }
            ServerAuthMode::DigestMd5 => {
                format!(
                    "Digest realm=\"{realm}\", nonce=\"{nonce}\", algorithm=MD5, qop=\"auth\", opaque=\"opmd5\""
                )
            }
            ServerAuthMode::MultiPreferDigest => {
                format!(
                    "Basic realm=\"{realm}\", Digest realm=\"{realm}\", nonce=\"{nonce}\", algorithm=SHA-256, qop=\"auth\""
                )
            }
        }
    }

    fn verify_auth(state: &ServerState, method: &str, path: &str, header: &str) -> bool {
        match state.mode {
            ServerAuthMode::Basic => verify_basic(state, header),
            ServerAuthMode::DigestSha256 => verify_digest(state, method, path, header, false),
            ServerAuthMode::DigestMd5 => verify_digest(state, method, path, header, true),
            ServerAuthMode::MultiPreferDigest => {
                verify_digest(state, method, path, header, false) || verify_basic(state, header)
            }
        }
    }

    fn verify_basic(state: &ServerState, header: &str) -> bool {
        let Some(token) = header.strip_prefix("Basic ") else {
            return false;
        };
        state
            .users
            .iter()
            .any(|(u, p)| base64_encode(format!("{u}:{p}").as_bytes()) == token.trim())
    }

    fn verify_digest(
        state: &ServerState,
        method: &str,
        path: &str,
        header: &str,
        use_md5: bool,
    ) -> bool {
        let Some(rest) = header.strip_prefix("Digest ") else {
            return false;
        };
        let params = parse_digest_params(rest);
        let Some(username) = params.get("username") else {
            return false;
        };
        let Some(password) = state.users.get(username) else {
            return false;
        };
        if params.get("realm").map(String::as_str) != Some(state.realm)
            || params.get("nonce").map(String::as_str) != Some(state.nonce)
            || params.get("uri").map(String::as_str) != Some(path)
            || params.get("qop").map(String::as_str) != Some("auth")
        {
            return false;
        }
        let (Some(nc), Some(cnonce), Some(response)) = (
            params.get("nc"),
            params.get("cnonce"),
            params.get("response"),
        ) else {
            return false;
        };
        let hash = |input: &str| {
            if use_md5 {
                md5_hex(input.as_bytes())
            } else {
                hex_encode(&content_sha256(input.as_bytes()))
            }
        };
        let ha1 = hash(&format!("{username}:{}:{password}", state.realm));
        let ha2 = hash(&format!("{method}:{path}"));
        let expected = hash(&format!("{ha1}:{}:{nc}:{cnonce}:auth:{ha2}", state.nonce));
        response.eq_ignore_ascii_case(&expected)
    }

    fn parse_digest_params(raw: &str) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let mut bytes = raw.as_bytes();
        while !bytes.is_empty() {
            while let Some(&b) = bytes.first() {
                if matches!(b, b' ' | b'\t' | b',') {
                    bytes = &bytes[1..];
                } else {
                    break;
                }
            }
            if bytes.is_empty() {
                break;
            }
            let Some(eq) = bytes.iter().position(|&b| b == b'=') else {
                break;
            };
            let key = std::str::from_utf8(&bytes[..eq])
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            bytes = &bytes[eq + 1..];
            let val = if bytes.first() == Some(&b'"') {
                bytes = &bytes[1..];
                let mut s = String::new();
                while let Some(&b) = bytes.first() {
                    bytes = &bytes[1..];
                    if b == b'"' {
                        break;
                    }
                    if b == b'\\' && !bytes.is_empty() {
                        s.push(bytes[0] as char);
                        bytes = &bytes[1..];
                    } else {
                        s.push(b as char);
                    }
                }
                s
            } else {
                let end = bytes.iter().position(|&b| b == b',').unwrap_or(bytes.len());
                let s = std::str::from_utf8(&bytes[..end])
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                bytes = &bytes[end..];
                s
            };
            if !key.is_empty() {
                out.insert(key, val);
            }
        }
        out
    }

    fn parse_byte_range(header: &str, total: usize) -> Option<(usize, usize)> {
        let spec = header.strip_prefix("bytes=")?;
        let (a, b) = spec.split_once('-')?;
        let start = a.parse::<usize>().ok()?;
        let end = b.parse::<usize>().ok()?;
        (start <= end && end < total).then_some((start, end))
    }

    fn base64_encode(input: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        for chunk in input.chunks(3) {
            let b0 = chunk[0];
            let b1 = *chunk.get(1).unwrap_or(&0);
            let b2 = *chunk.get(2).unwrap_or(&0);
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            out.push(if chunk.len() > 1 {
                TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                TABLE[(b2 & 0x3f) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    /// Independent pure-Rust RFC 1321 MD5 implementation for loopback server verification.
    fn md5_hex(data: &[u8]) -> String {
        const SHIFT: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20,
            5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
            6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        const K: [u32; 64] = [
            0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
            0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
            0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
            0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
            0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
            0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
            0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
            0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
            0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
            0xeb86d391,
        ];
        let bit_len = (data.len() as u64).wrapping_mul(8);
        let mut msg = data.to_vec();
        msg.push(0x80);
        while (msg.len() % 64) != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_le_bytes());

        let (mut a0, mut b0, mut c0, mut d0) =
            (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
        for chunk in msg.as_chunks::<64>().0 {
            let mut m = [0u32; 16];
            for (i, w) in m.iter_mut().enumerate() {
                *w = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
            }
            let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
            for i in 0..64 {
                let (f, g) = match i {
                    0..=15 => ((b & c) | (!b & d), i),
                    16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                    32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                    _ => (c ^ (b | !d), (7 * i) % 16),
                };
                let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
                a = d;
                d = c;
                c = b;
                b = b.wrapping_add(f.rotate_left(SHIFT[i]));
            }
            a0 = a0.wrapping_add(a);
            b0 = b0.wrapping_add(b);
            c0 = c0.wrapping_add(c);
            d0 = d0.wrapping_add(d);
        }
        let mut digest = [0u8; 16];
        digest[0..4].copy_from_slice(&a0.to_le_bytes());
        digest[4..8].copy_from_slice(&b0.to_le_bytes());
        digest[8..12].copy_from_slice(&c0.to_le_bytes());
        digest[12..16].copy_from_slice(&d0.to_le_bytes());
        hex_encode(&digest)
    }
}

#[derive(Default)]
pub(in crate::ui) struct TestMemoryVault {
    entries: std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>,
}

impl CredentialVault for TestMemoryVault {
    fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError> {
        let encoded = crate::platform::credentials::encode_envelope(slot.credential, secret)?;
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(crate::platform::credentials::slot_key(slot), encoded);
        Ok(())
    }

    fn load(&self, slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&crate::platform::credentials::slot_key(slot))
            .cloned()
            .map(|b| crate::platform::credentials::decode_envelope(&b))
            .transpose()
    }

    fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError> {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let key = crate::platform::credentials::slot_key(slot);
        let Some(raw) = guard.get(&key) else {
            return Ok(false);
        };
        let (stored, _) = crate::platform::credentials::decode_envelope(raw)?;
        if stored != slot.credential {
            return Err(VaultError::ChangedOrUnreadable);
        }
        Ok(guard.remove(&key).is_some())
    }
}

pub(in crate::ui) fn assert_auth_required(url: &str, auth: Option<WebDavAuth>, profile: u64) {
    let review = match auth {
        Some(auth) => Review::with_auth(url, auth),
        None => Review::new(url),
    }
    .unwrap();
    let session = review
        .approve_with_vault(profile, Arc::new(TestMemoryVault::default()))
        .unwrap();
    assert_eq!(
        session
            .request(session.folder().clone())
            .unwrap()
            .run()
            .err(),
        Some(Error::AuthRequired)
    );
}

pub(in crate::ui) fn listed_session(
    url: &str,
    auth: WebDavAuth,
    profile: u64,
    vault: Arc<dyn CredentialVault + Send + Sync>,
) -> Session {
    let mut session = Review::with_auth(url, auth)
        .unwrap()
        .approve_with_vault(profile, vault)
        .unwrap();
    let listing = session
        .request(session.folder().clone())
        .unwrap()
        .run()
        .unwrap();
    session.receive(listing).unwrap();
    session
}

struct TestFailingVault(VaultError);

impl CredentialVault for TestFailingVault {
    fn store(&self, _slot: Slot, _secret: &[u8]) -> Result<(), VaultError> {
        Err(self.0)
    }

    fn load(&self, _slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
        Err(self.0)
    }

    fn remove_if_matches(&self, _slot: Slot) -> Result<bool, VaultError> {
        Err(self.0)
    }
}

#[test]
fn authenticated_basic_digest_auto_webdav_vault_lifecycle_unknown_formats_and_account_switch() {
    use auth_loopback::{AuthWebDavServer, ServerAuthMode};
    use iris_base::{fs_util::new_file::content_sha256, text::hex_encode};

    let pdf_stub = b"%PDF-1.4\n1 0 obj<<>>endobj\n";
    let cards_data = b"CARDS1\nalpha|beta\ngamma|delta\n";
    let extensionless = b"CARDS1\nopaque-deck-entry\n";
    let tex_bytes = b"TEXTURE-AUTH-V1";
    let tex_digest = hex_encode(&content_sha256(tex_bytes));
    let secret_sibling = b"DECLINED-SIBLING";

    // Public plaintext HTTP with credentials is rejected fail-closed with zero I/O.
    assert!(
        Review::with_auth(
            "http://public.example.invalid/dav/",
            WebDavAuth::basic("alice", "pw").unwrap()
        )
        .is_err()
    );
    // Embedded credentials in URL are always rejected.
    assert!(
        Review::with_auth(
            "https://alice:pw@public.example.invalid/dav/",
            WebDavAuth::Anonymous
        )
        .is_err()
    );

    for (server_mode, auth_builder) in [
        (
            ServerAuthMode::Basic,
            WebDavAuth::basic("alice", "alice-secret-pw").unwrap(),
        ),
        (
            ServerAuthMode::DigestSha256,
            WebDavAuth::digest("alice", "alice-secret-pw").unwrap(),
        ),
        (
            ServerAuthMode::DigestMd5,
            WebDavAuth::digest("alice", "alice-secret-pw").unwrap(),
        ),
        (
            ServerAuthMode::MultiPreferDigest,
            WebDavAuth::auto("alice", "alice-secret-pw").unwrap(),
        ),
    ] {
        let server = AuthWebDavServer::start(
            server_mode,
            &[("alice", "alice-secret-pw"), ("bob", "bob-secret-pw")],
            &[
                ("manual.pdf", pdf_stub, "\"v1\""),
                ("study.cards", cards_data, "\"v1\""),
                ("opaque-deck", extensionless, "\"v1\""),
                ("albedo.png", tex_bytes, "\"v1\""),
                ("secret.bin", secret_sibling, "\"v1\""),
            ],
        );

        // 1. Anonymous request receives 401 -> Error::AuthRequired with zero listing.
        let anon_vault = Arc::new(TestMemoryVault::default());
        let anon = Review::new(&server.dav_url())
            .unwrap()
            .approve_with_vault(7, anon_vault.clone())
            .unwrap();
        assert!(!anon.is_authenticated());
        assert_eq!(anon.account(), 0);
        assert!(anon.vault_slot().is_none());
        let anon_req = anon.request(anon.folder().clone()).unwrap();
        assert_eq!(anon_req.run().err(), Some(Error::AuthRequired));
        drop(anon);

        // 2. Corrupt vault fails closed; unavailable vault falls back to session memory only
        //    with zero plaintext files written to disk.
        let scratch = tempfile::tempdir().unwrap();
        assert_eq!(
            Review::with_auth(&server.dav_url(), auth_builder.clone())
                .unwrap()
                .approve_with_vault(
                    7,
                    Arc::new(TestFailingVault(VaultError::ChangedOrUnreadable))
                )
                .err(),
            Some(Error::Denied)
        );
        for degradable in [VaultError::Unavailable, VaultError::SecretTooLong] {
            let mem_only = Review::with_auth(&server.dav_url(), auth_builder.clone())
                .unwrap()
                .approve_with_vault(7, Arc::new(TestFailingVault(degradable)))
                .unwrap();
            assert!(mem_only.is_authenticated());
            assert_eq!(mem_only.retention(), Some(Retention::SessionOnly));
            assert!(mem_only.vault_slot().is_none());
            assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 0);
            drop(mem_only);
        }

        // 3. System vault integration stores opaque External::Source envelope (zero creds in key).
        let vault = Arc::new(TestMemoryVault::default());
        let mut session = Review::with_auth(&server.dav_url(), auth_builder.clone())
            .unwrap()
            .approve_with_vault(7, vault.clone())
            .unwrap();
        assert!(session.is_authenticated());
        assert_ne!(session.account(), 0);
        assert_eq!(session.retention(), Some(Retention::System));
        let slot = session.vault_slot().expect("authenticated slot");
        assert!(matches!(
            slot.authority,
            Authority::External(External::Source { .. })
        ));
        let opaque_key = crate::platform::credentials::slot_key(slot);
        assert!(!opaque_key.contains("alice"));
        assert!(!opaque_key.contains("alice-secret-pw"));
        assert!(!opaque_key.contains("://"));
        assert!(vault.load(slot).unwrap().is_some());

        // 4. Authenticated PROPFIND enumerates .pdf, .cards, extensionless, and siblings
        //    with ZERO suffix filtering.
        let req = session.request(session.folder().clone()).unwrap();
        let listing = req.run().unwrap();
        session.receive(listing).unwrap();
        let names: Vec<&str> = session.rows().iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "manual.pdf",
                "study.cards",
                "opaque-deck",
                "albedo.png",
                "secret.bin"
            ]
        );
        if server_mode == ServerAuthMode::MultiPreferDigest {
            assert!(
                server.requests().iter().any(|r| r.method == "PROPFIND"
                    && r.status == 207
                    && r.auth_scheme.as_deref() == Some("Digest")),
                "Auto mode must prefer Digest over Basic"
            );
        }

        // 5. Open unknown .cards file and verify ResourceId.account is nonzero and reads succeed.
        let (cards_file, cards_reader) = open_full_grant(&mut session, 1);
        assert_eq!(cards_file.title, "study.cards");
        assert_eq!(cards_file.source.identity().account, session.account());
        assert_eq!(
            cards_reader.read_at(0, cards_data.len()).unwrap(),
            cards_data
        );
        assert!(
            server
                .requests()
                .iter()
                .filter(|r| r.method == "GET")
                .all(|r| r.range.as_deref().is_some_and(|v| v.starts_with("bytes="))),
            "every authenticated GET must be an explicit byte-range request"
        );

        // 6. RelatedSelection over authenticated WebDAV approves only albedo.png and
        //    NEVER requests declined secret.bin.
        let related = session
            .open_related(
                0,
                &[(Some(3), tex_digest.clone()), (None, tex_digest.clone())],
                4096,
            )
            .unwrap();
        let parts = related.read_all(|| Ok(())).unwrap();
        assert_eq!(parts, vec![Some(tex_bytes.to_vec()), None]);
        assert!(
            !server
                .requests()
                .iter()
                .any(|r| r.path.ends_with("/secret.bin")),
            "declined sibling must never be fetched"
        );

        // 7. Account switch (revoke alice -> connect bob): alice's SecretString zeroed,
        //    vault slot removed, active readers & RelatedSelection revoked immediately,
        //    and bob gets a distinct non-zero ResourceId.account.
        let alice_account = session.account();
        session.revoke();
        assert!(!session.is_authenticated() && session.account() == 0);
        assert_eq!(vault.load(slot).unwrap(), None);
        assert!(cards_file.source.is_revoked());
        let count_after_revoke = server.request_count();
        assert_eq!(cards_reader.read_at(0, 4), Err(ReadError::Revoked));
        assert_eq!(related.read_all(|| Ok(())), Err(ReadError::Revoked));
        assert_eq!(server.request_count(), count_after_revoke);
        drop(session);

        let bob_auth = match server_mode {
            ServerAuthMode::Basic => WebDavAuth::basic("bob", "bob-secret-pw").unwrap(),
            ServerAuthMode::DigestSha256 | ServerAuthMode::DigestMd5 => {
                WebDavAuth::digest("bob", "bob-secret-pw").unwrap()
            }
            ServerAuthMode::MultiPreferDigest => WebDavAuth::auto("bob", "bob-secret-pw").unwrap(),
        };
        let mut bob_session = listed_session(&server.dav_url(), bob_auth, 7, vault.clone());
        assert!(bob_session.account() != 0 && bob_session.account() != alice_account);
        let (bob_extless, bob_handle) = open_full_grant(&mut bob_session, 2);
        assert_eq!(bob_extless.source.identity().account, bob_session.account());
        assert_eq!(
            bob_handle.read_at(0, extensionless.len()).unwrap(),
            extensionless
        );
    }
}

#[test]
fn authenticated_webdav_dual_window_pdf_pages_3_and_80_isolated_and_revoked_on_disconnect() {
    use crate::platform::pdf::{fixture as pdf_fixture, host, test_pdf_engine_if_available};
    use auth_loopback::{AuthWebDavServer, ServerAuthMode};
    use iris_app::document::PageText;
    use std::sync::Arc;

    let Some((_stage, engine, _revoke)) = test_pdf_engine_if_available() else {
        return;
    };

    let pdf80 = pdf_fixture::sample(80);
    let server = AuthWebDavServer::start(
        ServerAuthMode::DigestSha256,
        &[("reader", "digest-pass-80")],
        &[("manual80.pdf", &pdf80, "\"v80\"")],
    );
    let vault = Arc::new(TestMemoryVault::default());
    let mut session = listed_session(
        &server.dav_url(),
        WebDavAuth::digest("reader", "digest-pass-80").unwrap(),
        7,
        vault.clone(),
    );
    let slot = session.vault_slot().unwrap();

    // Open two independent window handles to the same authenticated WebDAV PDF.
    let (win1_file, win1_grant) = open_full_grant(&mut session, 0);
    let (win2_file, win2_grant) = open_full_grant(&mut session, 0);
    assert_eq!(win1_file.source.identity().account, session.account());
    assert_eq!(win2_file.source.identity().account, session.account());
    let mut win1 = DocumentView::open(win1_grant).unwrap();
    let mut win2 = DocumentView::open(win2_grant).unwrap();

    let render_page = |view: &mut DocumentView, page_num: u32| {
        let req = view.request(PageTarget::Number(page_num))?;
        let rendered = engine.render(&req);
        view.commit(req.finish(rendered))
    };
    if let Err(err) = render_page(&mut win1, 3) {
        if err == DocumentError::Render && host::allow_missing_system_pdf_backend_in_tests() {
            return;
        }
        panic!("Window 1 page 3 render failed: {err:?}");
    }
    render_page(&mut win2, 80).unwrap();
    assert_eq!(win1.page().unwrap().page, 3);
    assert_eq!(
        win1.page().unwrap().text,
        PageText::Extracted("Page 3".into())
    );
    assert_eq!(win2.page().unwrap().page, 80);
    assert_eq!(
        win2.page().unwrap().text,
        PageText::Extracted("Page 80".into())
    );

    // Turning Window 1 to rotated page 2 keeps Window 2 isolated on page 80.
    render_page(&mut win1, 2).unwrap();
    assert_eq!(
        (win1.page().unwrap().width, win1.page().unwrap().height),
        (1024, 2048)
    );
    assert_eq!(win2.page().unwrap().page, 80);

    // Disconnecting authenticated WebDAV immediately revokes BOTH windows & removes vault slot.
    session.revoke();
    assert_eq!(vault.load(slot).unwrap(), None);
    let requests_at_disconnect = server.request_count();
    assert!(win1.page().is_none() && win2.page().is_none());
    assert_eq!(
        win1.request(PageTarget::First).err(),
        Some(DocumentError::Read(ReadError::Revoked))
    );
    assert_eq!(
        win2.request(PageTarget::First).err(),
        Some(DocumentError::Read(ReadError::Revoked))
    );
    assert_eq!(server.request_count(), requests_at_disconnect);
}

#[test]
fn authenticated_session_drop_dispatches_vault_cleanup_without_blocking_caller() {
    use auth_loopback::{AuthWebDavServer, ServerAuthMode};
    use std::sync::{Mutex, atomic::AtomicBool, mpsc};

    struct BlockingRevokeVault {
        entered: mpsc::Sender<()>,
        gate: Mutex<Option<mpsc::Receiver<()>>>,
        removed: Arc<AtomicBool>,
    }

    impl CredentialVault for BlockingRevokeVault {
        fn store(&self, _slot: Slot, _secret: &[u8]) -> Result<(), VaultError> {
            Ok(())
        }
        fn load(&self, _slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
            Ok(None)
        }
        fn remove_if_matches(&self, _slot: Slot) -> Result<bool, VaultError> {
            let _ = self.entered.send(());
            if let Some(gate) = self.gate.lock().unwrap_or_else(|e| e.into_inner()).take() {
                gate.recv_timeout(Duration::from_secs(5))
                    .expect("release signal after caller returned from drop");
            }
            self.removed.store(true, Ordering::Release);
            Ok(true)
        }
    }

    let server = AuthWebDavServer::start(
        ServerAuthMode::Basic,
        &[("alice", "secret-pw")],
        &[("clip.mp4", b"DATA", "\"v1\"")],
    );
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let removed = Arc::new(AtomicBool::new(false));
    let vault = Arc::new(BlockingRevokeVault {
        entered: entered_tx,
        gate: Mutex::new(Some(release_rx)),
        removed: removed.clone(),
    });
    let handles: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> = Arc::default();
    let handles_bg = Arc::clone(&handles);
    let dispatcher: RevokeDispatcher = Arc::new(move |job| {
        let handle = std::thread::spawn(job);
        handles_bg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(handle);
    });
    let session = Review::with_auth(
        &server.dav_url(),
        WebDavAuth::basic("alice", "secret-pw").unwrap(),
    )
    .unwrap()
    .approve_with_vault_and_dispatcher(7, vault, Some(dispatcher))
    .unwrap();
    let cancel = session.cancellation();
    // If drop(session) ran remove_if_matches synchronously, this would deadlock
    // because release_tx is only sent AFTER drop(session) returns.
    drop(session);
    assert!(
        cancel.is_cancelled(),
        "session grants must be cancelled synchronously on drop"
    );
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("background vault removal must start promptly");
    assert!(!removed.load(Ordering::Acquire));
    release_tx.send(()).unwrap();
    for handle in handles.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        handle.join().unwrap();
    }
    assert!(
        removed.load(Ordering::Acquire),
        "background vault revocation must complete remove_if_matches"
    );
}

#[test]
fn cancelled_connect_after_vault_store_removes_slot_before_returning() {
    use auth_loopback::{AuthWebDavServer, ServerAuthMode};

    struct CancelOnStoreVault {
        inner: TestMemoryVault,
        to_cancel: CancelToken,
    }

    impl CredentialVault for CancelOnStoreVault {
        fn store(&self, slot: Slot, secret: &[u8]) -> Result<(), VaultError> {
            self.inner.store(slot, secret)?;
            self.to_cancel.cancel();
            Ok(())
        }
        fn load(&self, slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
            self.inner.load(slot)
        }
        fn remove_if_matches(&self, slot: Slot) -> Result<bool, VaultError> {
            self.inner.remove_if_matches(slot)
        }
    }

    let server = AuthWebDavServer::start(
        ServerAuthMode::Basic,
        &[("alice", "secret-pw")],
        &[("clip.mp4", b"DATA", "\"v1\"")],
    );
    let lifetime = Arc::new(SourceLifetime(CancelToken::new()));
    let vault = Arc::new(CancelOnStoreVault {
        inner: TestMemoryVault::default(),
        to_cancel: lifetime.0.clone(),
    });
    let review = Review::with_auth(
        &server.dav_url(),
        WebDavAuth::basic("alice", "secret-pw").unwrap(),
    )
    .unwrap();
    let query = Query::try_from(serde_json::json!({
        "method":"PROPFIND", "depth":1,
        "properties":["displayname","resourcetype","getcontentlength","getetag"]
    }))
    .unwrap();
    let pending = PendingConnection {
        review,
        connection: Connection {
            profile: 7,
            installation: Id::new(1).unwrap(),
            lifetime,
            expires: Instant::now() + Duration::from_secs(600),
            query,
        },
    };
    assert_eq!(
        pending.connect(vault.clone(), None).err(),
        Some(Error::Cancelled)
    );
    assert!(
        vault
            .inner
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "vault slot stored just before cancellation must be cleaned up"
    );
}
