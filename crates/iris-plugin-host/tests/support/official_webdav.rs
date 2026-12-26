use super::*;
use iris_api::v2::Id;
use iris_plugin_host::{BrowseTarget, PluginStatus};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

pub(super) struct Server {
    pub(super) origin: String,
    stop: Arc<AtomicBool>,
    release_listing: mpsc::Sender<()>,
    seen: Arc<Mutex<Vec<String>>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    pub(super) fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (quit, requests) = (stop.clone(), seen.clone());
        let (release_listing, gate) = mpsc::channel();
        let join = std::thread::spawn(move || {
            while !quit.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => serve(stream, &requests, &gate),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("fixture listener: {e}"),
                }
            }
        });
        Self {
            origin,
            stop,
            seen,
            release_listing,
            join: Some(join),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.release_listing.send(());
        self.stop.store(true, Ordering::Release);
        let joined = self.join.take().unwrap().join();
        if !std::thread::panicking() {
            joined.unwrap();
        }
    }
}

fn serve(mut stream: TcpStream, seen: &Mutex<Vec<String>>, gate: &mpsc::Receiver<()>) {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut request = Vec::new();
    let mut scratch = [0; 4096];
    let end = loop {
        let len = stream.read(&mut scratch).unwrap();
        if len == 0 {
            return;
        }
        request.extend_from_slice(&scratch[..len]);
        assert!(request.len() < 64 * 1024);
        if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let header = String::from_utf8(request[..end].to_vec()).unwrap();
    let lower = header.to_ascii_lowercase();
    let length = lower
        .lines()
        .find_map(|line| {
            line.strip_prefix("content-length:")
                .map(|v| v.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    while request.len() < end + length {
        let n = stream.read(&mut scratch).unwrap();
        if n == 0 {
            return;
        }
        request.extend_from_slice(&scratch[..n]);
    }
    let request_line = header.lines().next().unwrap();
    seen.lock().unwrap().push(request_line.into());
    if request_line.contains(" /phone/") {
        assert!(!lower.lines().any(|line| line.starts_with("authorization:")));
        // #372: browsing can succeed even when a small HTTP server rejects
        // HEAD and sends duplicate representation headers on every GET.
        let (status, mime, body): (&str, &str, &[u8]) = if header.starts_with("PROPFIND ") {
            ("207 Multi-Status", "application/xml", br#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/phone/clip.mp4</d:href><d:prop/></d:response><d:response><d:href>/phone/film.mkv</d:href><d:prop/></d:response><d:response><d:href>/phone/photo.jpg</d:href><d:prop/></d:response></d:multistatus>"#)
        } else if header.starts_with("HEAD ") {
            ("405 Method Not Allowed", "text/plain", b"")
        } else if header.starts_with("GET /phone/photo.jpg ") {
            (
                "200 OK",
                "image/jpeg",
                b"\xff\xd8\xff\xe0fixture-photo\xff\xd9",
            )
        } else if header.starts_with("GET /phone/film.mkv ") {
            ("200 OK", "video/x-matroska", b"fixture-mkv")
        } else {
            assert!(header.starts_with("GET /phone/clip.mp4 "));
            ("200 OK", "video/mp4", b"fixture-mp4")
        };
        let duplicate = if status == "200 OK" {
            format!("Content-Type: {mime}\r\nContent-Length: {}\r\n", body.len())
        } else {
            String::new()
        };
        write!(stream, "HTTP/1.1 {status}\r\n{duplicate}Content-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
        let _ = stream.write_all(body);
        return;
    }
    assert!(
        lower.contains(
            "authorization: basic dXNlcjpwYXNzd29yZA=="
                .to_ascii_lowercase()
                .as_str()
        ),
        "host must forward the explicitly authorized credentials"
    );
    if header.starts_with("PROPFIND /dav/pending") {
        // Let the other window cancel after the server has received the
        // authenticated request. Its connection may be closed by then.
        gate.recv_timeout(Duration::from_secs(60)).unwrap();
        let _ = stream.write_all(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    }
    let mut listing = String::new();
    let (status, mime, body): (&str, &str, &[u8]) = if header.starts_with("PROPFIND /dav/large")
        || header.starts_with("PROPFIND /dav/overflow")
    {
        use std::fmt::Write as _;
        let (dir, count) = if header.starts_with("PROPFIND /dav/large") {
            ("large", 10_000)
        } else {
            ("overflow", 10_001)
        };
        listing.push_str(r#"<d:multistatus xmlns:d="DAV:">"#);
        for i in 0..count {
            write!(
                listing,
                "<d:response><d:href>/dav/{dir}/{i:05}.mp4</d:href><d:prop/></d:response>"
            )
            .unwrap();
        }
        listing.push_str("</d:multistatus>");
        ("207 Multi-Status", "application/xml", listing.as_bytes())
    } else if header.starts_with("PROPFIND /dav/long/") {
        let stem = "剧".repeat(180);
        listing = format!(
            r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/dav/long/{stem}.mp4</d:href><d:prop/></d:response><d:response><d:href>/dav/long/{stem}.jpg</d:href><d:prop/></d:response></d:multistatus>"#
        );
        ("207 Multi-Status", "application/xml", listing.as_bytes())
    } else if header.starts_with("GET /dav/long/") && header.contains(".jpg ") {
        (
            "200 OK",
            "image/jpeg",
            b"\xff\xd8\xff\xe0fixture-photo\xff\xd9",
        )
    } else if header.starts_with("PROPFIND /dav/expired") {
        ("401 Unauthorized", "text/plain", b"")
    } else if header.starts_with("PROPFIND /dav/") {
        (
            "207 Multi-Status",
            "application/xml",
            br#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/dav/movie.mp4</d:href><d:prop><d:getcontentlength>21</d:getcontentlength></d:prop></d:response><d:response><d:href>/dav/movie.en.srt</d:href><d:prop/></d:response></d:multistatus>"#,
        )
    } else if header.contains("/movie.en.srt ") {
        (
            "200 OK",
            "application/x-subrip",
            b"1\n00:00:00,000 --> 00:00:01,000\nfixture\n",
        )
    } else {
        ("200 OK", "video/mp4", b"fixture-video-content")
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();
    if !header.starts_with("HEAD ") {
        let _ = stream.write_all(body);
    }
}

fn check_errors(notices: &[Notice]) {
    for notice in notices {
        match notice {
            Notice::Error { code, message, .. } => {
                panic!("official WebDAV: {code:?} {message:?}");
            }
            Notice::SourceError { error, .. } => {
                panic!("official WebDAV source error: {error:?}");
            }
            _ => {}
        }
    }
}

fn target() -> BrowseTarget {
    BrowseTarget {
        source: "fixture-nas".into(),
        folder: None,
        query: None,
        filters: BTreeMap::new(),
    }
}

fn await_page(session: &mut WindowSession, request: Id) -> iris_api::v2::source::SourcePage {
    let mut result = None;
    wait(|| {
        let notices = session.poll().notices;
        check_errors(&notices);
        for notice in notices {
            if let Notice::Page {
                request: r, page, ..
            } = notice
            {
                assert_eq!(r, request);
                result = Some(page.page.clone());
            }
        }
        result.is_some()
    });
    result.unwrap()
}

fn fetch_loopback_body(url: &str, max_bytes: usize) -> Vec<u8> {
    let parsed = url::Url::parse(url).unwrap();
    let authority = format!(
        "{}:{}",
        parsed.host_str().unwrap(),
        parsed.port_or_known_default().unwrap()
    );
    let mut socket = TcpStream::connect(&authority).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        socket,
        "GET {} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n",
        parsed.path()
    )
    .unwrap();
    let mut raw = Vec::new();
    socket
        .take((max_bytes + 8192) as u64)
        .read_to_end(&mut raw)
        .unwrap();
    assert!(raw.starts_with(b"HTTP/1.1 200 "));
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    raw[split..].iter().copied().take(max_bytes).collect()
}

#[test]
#[ignore = "build official packages with scripts/test-plugin-v2-official.py"]
fn official_webdav_wasm_requires_host_consent_and_preserves_sources_across_reopen() {
    let server = Server::new();
    let fixture = Fixture::load("IRIS_V2_WEBDAV_PACKAGE");
    let mut one = fixture.open_window();
    let two = fixture.open_window();
    let three = fixture.open_window();
    let four = fixture.open_window();
    assert!(
        one.is_connected() && two.is_connected() && three.is_connected() && four.is_connected()
    );
    let mut fifth = fixture.open_window();
    assert!(!fifth.is_connected());
    assert!(matches!(
        fifth.poll().notices.as_slice(),
        [Notice::Error {
            code: ErrorCode::QuotaExceeded,
            ..
        }]
    ));
    drop((two, three, four, fifth));

    configure_source(&server, &mut one);
    assert_eq!(fixture.host.control_stores_used(), 1);
    let (_, request) = one.browse("iris.webdav", target()).unwrap();
    let page = await_page(&mut one, request);
    assert_eq!(
        page.folder_id, None,
        "the sidebar requests the implicit root"
    );
    assert_eq!(page.entries[0].id, "/movie.mp4");
    let mut explicit_root = target();
    explicit_root.folder = Some("/".into());
    let (_, request) = one.browse("iris.webdav", explicit_root).unwrap();
    let page = await_page(&mut one, request);
    assert_eq!(page.folder_id.as_deref(), Some("/"));
    assert_eq!(page.entries[0].id, "/movie.mp4");
    let playback = resolve_movie(&mut one);
    assert!(playback.url.starts_with("http://127.0.0.1:"));
    let bytes = fetch_loopback_body(&playback.url, 4096);
    assert_eq!(bytes, b"fixture-video-content");
    assert_eq!(playback.attachments.len(), 1);
    // The second window shares the control store, but cancelling its
    // directory request must leave the first window's relay usable.
    let mut browser = open_configured_window(&fixture);
    let (_, request) = browser.browse("iris.webdav", target()).unwrap();
    await_page(&mut browser, request);
    let other = resolve_movie(&mut browser);
    assert_ne!(playback.url, other.url);
    assert_eq!(fetch_loopback_body(&other.url, 4096), bytes);
    other.stream.advance_seek().unwrap();
    assert_eq!(fixture.host.control_stores_used(), 1);
    let pending = BrowseTarget {
        folder: Some("/pending".into()),
        ..target()
    };
    let (view, _) = browser.browse("iris.webdav", pending).unwrap();
    wait(|| {
        server
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.starts_with("PROPFIND /dav/pending"))
    });
    browser.close_view("iris.webdav", view).unwrap();
    // Replace the view while the previous listing is still in flight. Its late
    // 503 must not reach the replacement or prevent the guest admitting it.
    let (_, request) = browser.browse("iris.webdav", target()).unwrap();
    server.release_listing.send(()).unwrap();
    assert_eq!(
        await_page(&mut browser, request).entries[0].id,
        "/movie.mp4"
    );
    // The standard run checks both relays once. For a soak run keep the
    // same two streams open past standby expiry, without reactivating either.
    let duration = std::env::var_os("IRIS_V2_WEBDAV_SOAK_SECONDS")
        .map_or(Duration::ZERO, |seconds| {
            Duration::from_secs(seconds.to_str().unwrap().parse().unwrap())
        });
    let started = Instant::now();
    let mut rounds = 0;
    loop {
        assert_eq!(
            fetch_loopback_body(&other.stream.root_url().unwrap(), 4096),
            bytes
        );
        assert_eq!(fetch_loopback_body(&playback.url, 4096), bytes);
        assert_eq!(fixture.host.control_stores_used(), 1);
        rounds += 1;
        if started.elapsed() >= duration {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    eprintln!(
        "WebDAV dual relay: {rounds} reads per window in {:?}",
        started.elapsed()
    );
    drop(browser);
    wait(|| other.stream.is_cancelled());
    drop(other);
    assert!(!playback.stream.is_cancelled());
    assert_eq!(fetch_loopback_body(&playback.url, 4096), bytes);
    check_errors(&one.poll().notices);
    one.clear_active_stream();
    drop(playback);
    // Native seek does not replace the ControlStore scope. Reopening a window
    // reloads persisted state and separately persisted host Origin consent.
    drop(one);
    wait(|| fixture.host.control_stores_used() == 0);
    let mut reopened = open_configured_window(&fixture);
    let (_, request) = reopened.browse("iris.webdav", target()).unwrap();
    assert_eq!(
        await_page(&mut reopened, request).entries[0].id,
        "/movie.mp4"
    );
    // Disable from a different window while both relays are admitted.
    let first = resolve_movie(&mut reopened);
    let mut sibling = open_configured_window(&fixture);
    let (_, request) = sibling.browse("iris.webdav", target()).unwrap();
    await_page(&mut sibling, request);
    let second = resolve_movie(&mut sibling);
    assert!(!first.stream.is_cancelled() && !second.stream.is_cancelled());
    check_errors(
        &sibling
            .set_enabled_with_snapshot("iris.webdav", false, PlaybackSnapshot::default())
            .notices,
    );
    wait(|| {
        check_errors(&reopened.poll().notices);
        check_errors(&sibling.poll().notices);
        first.stream.is_cancelled() && second.stream.is_cancelled()
    });
    drop((first, second, sibling, reopened));
    fixture.shutdown();
}

#[test]
#[ignore = "build official packages with scripts/test-plugin-v2-official.py"]
fn official_webdav_browsable_utf8_names_survive_stream_preparation() {
    let server = Server::new();
    let fixture = Fixture::load("IRIS_V2_WEBDAV_PACKAGE");
    let mut window = fixture.open_window();
    configure_source(&server, &mut window);
    let folder = "/long";
    let (_, request) = window
        .browse(
            "iris.webdav",
            BrowseTarget {
                folder: Some(folder.into()),
                ..target()
            },
        )
        .unwrap();
    let page = await_page(&mut window, request);
    assert_eq!(page.entries.len(), 2);
    for entry in &page.entries {
        assert!(entry.name.len() > 512);
        let playback = resolve_entry(&mut window, folder, &entry.id);
        assert_eq!(playback.title, entry.name);
        let expected: &[u8] = if entry.id.ends_with(".jpg") {
            assert!(playback.photo.is_some());
            b"\xff\xd8\xff\xe0fixture-photo\xff\xd9"
        } else {
            assert!(entry.id.ends_with(".mp4"));
            b"fixture-video-content"
        };
        assert_eq!(fetch_loopback_body(&playback.url, 4096), expected);
        window.clear_active_stream();
    }
    drop(window);
    fixture.shutdown();
}

fn resolve_movie(window: &mut WindowSession) -> Arc<iris_core::player::ScopedPlayback> {
    resolve_entry(window, "/", "/movie.mp4")
}

fn resolve_entry(
    window: &mut WindowSession,
    folder: &str,
    entry: &str,
) -> Arc<iris_core::player::ScopedPlayback> {
    let request = window
        .resolve(
            "iris.webdav",
            "fixture-nas",
            Some(folder.into()),
            entry,
            None,
            false,
        )
        .unwrap();
    let mut playback = None;
    wait(|| {
        let notices = window.poll().notices;
        check_errors(&notices);
        for notice in notices {
            if let Notice::Playback {
                generation,
                ticket,
                playback: p,
                playlist,
                ..
            } = notice
            {
                assert_eq!(ticket.id, request);
                assert!(playlist.iter().any(|item| item.entry_id == entry));
                playback = Some(
                    window
                        .admit_playback("iris.webdav", generation, p, Ok::<_, ()>)
                        .unwrap()
                        .unwrap(),
                );
            }
        }
        playback.is_some()
    });
    playback.unwrap()
}

fn open_configured_window(fixture: &Fixture) -> WindowSession {
    let mut reopened = fixture.open_window();
    wait(|| {
        check_errors(&reopened.poll().notices);
        reopened
            .list()
            .iter()
            .any(|p| p.id == "iris.webdav" && p.enabled)
    });
    reopened.activate_plugin("iris.webdav").unwrap();
    wait(|| {
        let ready = reopened.is_ready("iris.webdav");
        check_errors(&reopened.poll().notices);
        ready
            && reopened
                .list()
                .iter()
                .any(|p| p.id == "iris.webdav" && p.status == PluginStatus::Ready)
            && !reopened.media_sources().is_empty()
    });
    reopened
}

fn configure_source(server: &Server, one: &mut WindowSession) {
    configure_endpoint(server, one, "dav", "basic");
}

fn configure_endpoint(server: &Server, one: &mut WindowSession, path: &str, auth: &str) {
    let id = webdav_config::open_add_dialog(one);
    let mut values = BTreeMap::from([
        ("name".into(), "Fixture NAS".into()),
        ("endpoint".into(), format!("{}/{path}/", server.origin)),
        ("auth".into(), auth.into()),
    ]);
    if auth == "basic" {
        values.insert("username".into(), "user".into());
        values.insert("password".into(), "password".into());
    }
    check_errors(
        &one.send_to(
            "iris.webdav",
            HostEvent::ModalSubmit {
                id,
                values,
                action: None,
            },
        )
        .notices,
    );
    let mut review = None;
    wait(|| {
        let notices = one.poll().notices;
        check_errors(&notices);
        for notice in notices {
            if let Notice::Origin(r) = notice {
                review = Some(r);
            }
        }
        review.is_some()
    });
    assert!(server.seen.lock().unwrap().is_empty());
    let review = review.take().unwrap();
    assert!(review.private && review.plaintext);
    one.confirm_origin(review.id, true, true).unwrap();
    drop(review);
    wait(|| {
        check_errors(&one.poll().notices);
        one.media_sources().len() == 1
    });
}

#[test]
#[ignore = "build official packages with scripts/test-plugin-v2-official.py"]
fn official_webdav_anonymous_http_streams_each_browsed_media_type() {
    let server = Server::new();
    let fixture = Fixture::load("IRIS_V2_WEBDAV_PACKAGE");
    let mut window = fixture.open_window();
    configure_endpoint(&server, &mut window, "phone", "anonymous");
    let (_, request) = window.browse("iris.webdav", target()).unwrap();
    let page = await_page(&mut window, request);
    assert_eq!(page.entries.len(), 3);
    for (name, expected) in [
        ("clip.mp4", b"fixture-mp4".as_slice()),
        ("film.mkv", b"fixture-mkv"),
        ("photo.jpg", b"\xff\xd8\xff\xe0fixture-photo\xff\xd9"),
    ] {
        let entry = page
            .entries
            .iter()
            .find(|entry| entry.name == name)
            .unwrap();
        let playback = resolve_entry(&mut window, "/", &entry.id);
        assert_eq!(playback.photo.is_some(), name.ends_with(".jpg"));
        assert_eq!(fetch_loopback_body(&playback.url, 4096), expected);
        window.clear_active_stream();
    }
    drop(window);
    fixture.shutdown();
}

#[test]
#[ignore = "build official packages with scripts/test-plugin-v2-official.py"]
fn official_webdav_wasm_pages_large_directory_and_rejects_overflow() {
    let server = Server::new();
    let fixture = Fixture::load("IRIS_V2_WEBDAV_PACKAGE");
    let mut one = fixture.open_window();
    configure_source(&server, &mut one);
    let folder = |path: &str| BrowseTarget {
        folder: Some(path.to_owned()),
        ..target()
    };
    let start = Instant::now();
    let (view, request) = one.browse("iris.webdav", folder("/large")).unwrap();
    let mut page = await_page(&mut one, request);
    let first = start.elapsed();
    let mut pages = 0;
    let mut entries = 0;
    loop {
        pages += 1;
        assert!(!page.entries.is_empty());
        for entry in &page.entries {
            assert_eq!(entry.id, format!("/large/{entries:05}.mp4"));
            entries += 1;
        }
        let Some(cursor) = page.next_page else { break };
        let next = one.next_page("iris.webdav", view, &cursor).unwrap();
        page = await_page(&mut one, next);
    }
    assert_eq!(entries, 10_000);
    assert!(pages > 1);
    assert_eq!(
        server
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.starts_with("PROPFIND /dav/large"))
            .count(),
        1
    );
    eprintln!(
        "WebDAV {entries} entries in {pages} pages, first {first:?}, total {:?}",
        start.elapsed()
    );

    // The same credentials worked for the previous page. A subsequent
    // challenge must not be hidden by a stale listing or an automatic retry.
    let (_, expired) = one.browse("iris.webdav", folder("/expired")).unwrap();
    wait(|| {
        for notice in one.poll().notices {
            match notice {
                Notice::Page { .. } => panic!("expired credentials returned a listing"),
                Notice::SourceError { request, error, .. } => {
                    assert_eq!(request, expired);
                    assert_eq!(error.kind, iris_api::SourceErrorKind::Auth);
                    assert_eq!(error.focus_field.as_deref(), Some("password"));
                    return true;
                }
                other => check_errors(&[other]),
            }
        }
        false
    });
    let (_, rejected) = one.browse("iris.webdav", folder("/overflow")).unwrap();
    wait(|| {
        for notice in one.poll().notices {
            match notice {
                Notice::Page { .. } => panic!("over-capacity listing must not silently truncate"),
                Notice::SourceError { request, error, .. } => {
                    assert_eq!(request, rejected);
                    assert_eq!(error.focus_field.as_deref(), Some("base_path"));
                    return true;
                }
                other => check_errors(&[other]),
            }
        }
        false
    });
    let (_, request) = one.browse("iris.webdav", target()).unwrap();
    assert_eq!(await_page(&mut one, request).entries[0].id, "/movie.mp4");
    assert_eq!(
        server
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.starts_with("PROPFIND /dav/expired"))
            .count(),
        1
    );
    drop(one);
    fixture.shutdown();
}
