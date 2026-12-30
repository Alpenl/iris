//! Isolated synthetic exchange through the shipping HTTP, WebDAV and byte
//! reader. No system DNS, credentials, user files, plugins or renderer.
pub(in crate::ui::sources) mod save;
use super::*;
use iris_app::{
    document::{DocumentError, DocumentView, PageTarget},
    resources::{ReadError, ReadPurpose},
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
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    let result = std::thread::scope(|scope| {
        let client = scope.spawn(run);
        let mut on_request = Some(on_request);
        for &(name, path, response) in requests {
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
                assert!(headers.contains("\r\nIf-Match: \"v1\"\r\n"));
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
    let xml = r#"<multistatus xmlns="DAV:">
        <response><href>/dav/opaque</href><propstat><prop>
        <getcontentlength>8</getcontentlength><getetag>"v1"</getetag>
        </prop><status>HTTP/1.1 200 OK</status></propstat></response>
        <response><href>/dav/neighbor.PDF</href><propstat><prop>
        <getcontentlength>8</getcontentlength><getetag>W/"v1"</getetag>
        </prop><status>HTTP/1.1 200 OK</status></propstat></response>
        </multistatus>"#;
    let reply = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    );
    let request = session.request(session.folder.clone()).unwrap();
    let listing = exchange(&server, "", &reply, || request.run()).unwrap();
    session.receive(listing).unwrap();
    assert_eq!(session.rows().len(), 2);
    assert!(session.open(1).is_err());
    assert!(session.open(2).is_err());

    let file = session.open(0).unwrap();
    assert_eq!(file.title, "opaque");
    let reader = file
        .source
        .grant(ReadPurpose::Open, 0..file.size, file.expires)
        .unwrap();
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
    let other = session.open(0).unwrap();
    let fresh = other
        .source
        .grant(ReadPurpose::Open, 0..8, other.expires)
        .unwrap();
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
        other.receive(Listing(root.clone(), Vec::new())),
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
    let xml = format!(
        r#"<multistatus xmlns="DAV:">
        <response><href>/dav/model.gltf</href><propstat><prop>
        <getcontentlength>16</getcontentlength><getetag>"v1"</getetag>
        </prop><status>HTTP/1.1 200 OK</status></propstat></response>
        <response><href>/dav/albedo.png</href><propstat><prop>
        <getcontentlength>{}</getcontentlength><getetag>"v1"</getetag>
        </prop><status>HTTP/1.1 200 OK</status></propstat></response>
        <response><href>/dav/secret.png</href><propstat><prop>
        <getcontentlength>10</getcontentlength><getetag>"v1"</getetag>
        </prop><status>HTTP/1.1 200 OK</status></propstat></response>
        </multistatus>"#,
        tex_bytes.len()
    );
    let reply = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    );
    let request = session.request(session.folder.clone()).unwrap();
    let listing = exchange(&server, "", &reply, || request.run()).unwrap();
    session.receive(listing).unwrap();

    // Approve root (0) + albedo (1), explicitly decline secret (None).
    let selection = session
        .open_related(
            0,
            &[(Some(1), tex_digest.clone()), (None, tex_digest.clone())],
            1024,
        )
        .unwrap();
    let mut tex_wire = format!(
        "HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes 0-{}/{}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n",
        tex_bytes.len() - 1,
        tex_bytes.len(),
        tex_bytes.len()
    )
    .into_bytes();
    tex_wire.extend_from_slice(tex_bytes);
    let range = format!("0-{}", tex_bytes.len() - 1);
    let parts = exchange_series(
        &server,
        &[("albedo.png", &range, &tex_wire)],
        || {},
        || selection.read_all(|| Ok(())),
    )
    .unwrap();
    assert_eq!(parts, vec![Some(tex_bytes.to_vec()), None]);

    // Version-swapped texture fails closed with Changed.
    let swapped_selection = session
        .open_related(0, &[(Some(1), tex_digest)], 1024)
        .unwrap();
    let err = exchange_series(
        &server,
        &[(
            "albedo.png",
            &range,
            b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\n\r\n",
        )],
        || {},
        || swapped_selection.read_all(|| Ok(())),
    )
    .err();
    assert_eq!(err, Some(ReadError::Changed));

    // Dual-window RenewingReader independence over short-lived WebDAV grants.
    let win_a = CancelToken::new();
    let win_b = CancelToken::new();
    let f_a = session.open(1).unwrap();
    let f_b = session.open(1).unwrap();
    let short_a = f_a
        .source
        .grant(
            ReadPurpose::Open,
            0..f_a.size,
            Instant::now() + Duration::from_secs(2),
        )
        .unwrap();
    let short_b = f_b
        .source
        .grant(
            ReadPurpose::Open,
            0..f_b.size,
            Instant::now() + Duration::from_secs(2),
        )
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
    let chunk_wire = format!(
        "HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes 0-3/{}\r\nContent-Length: 4\r\nCache-Control: no-store\r\n\r\nTEXT",
        tex_bytes.len()
    );
    let data = exchange_series(
        &server,
        &[("albedo.png", "0-3", chunk_wire.as_bytes())],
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
    assert_eq!(b_calls, 1);
    assert_eq!(reader_b.renewals(), 1);
    assert_eq!(data, b"TEXT");
}

#[test]
fn m0_6c_webdav_authorized_pdf_opens_renders_and_revokes_cleanly() {
    use crate::platform::pdf::{ApprovedPdfHost, PdfEngine, fixture as pdf_fixture, host};
    use iris_app::document::PageText;
    use iris_base::{fs_util::new_file::content_sha256, text::hex_encode};
    use std::{fs, path::PathBuf, sync::Arc};

    let worker_bin = std::env::var_os("IRIS_PDF_WORKER_BIN")
        .map(PathBuf::from)
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            let mut cur = exe.parent()?;
            for _ in 0..5 {
                let candidate = cur.join(host::WORKER_NAME);
                if candidate.is_file() {
                    return Some(candidate);
                }
                cur = cur.parent()?;
            }
            None
        });
    let Some(worker_bin) = worker_bin.filter(|p| p.is_file()) else {
        assert!(
            std::env::var_os("IRIS_REQUIRE_PDF_WORKER").is_none(),
            "IRIS_REQUIRE_PDF_WORKER set but iris-pdf-worker missing"
        );
        return;
    };
    let stage = tempfile::tempdir().unwrap();
    let stage_root = stage.path().canonicalize().unwrap();
    let fake_exe = stage_root.join(if cfg!(windows) { "iris.exe" } else { "iris" });
    let staged_worker = stage_root.join(host::WORKER_NAME);
    fs::write(&fake_exe, b"host").unwrap();
    fs::copy(&worker_bin, &staged_worker).unwrap();
    let digest = hex_encode(&content_sha256(&fs::read(&staged_worker).unwrap()));
    fs::write(
        stage_root.join(host::DIGEST_NAME),
        format!("{digest}  {}\n", host::WORKER_NAME),
    )
    .unwrap();
    let installed = host::verify_sibling(&fake_exe).unwrap();
    let engine = PdfEngine::from(Arc::new(installed) as Arc<dyn ApprovedPdfHost>);

    let pdf_bytes = pdf_fixture::sample(3);
    let pdf_len = pdf_bytes.len();
    let (server, review) = listener();
    let mut session = review.approve(7).unwrap();
    let xml = format!(
        r#"<multistatus xmlns="DAV:">
        <response><href>/dav/report.pdf</href><propstat><prop>
        <getcontentlength>{pdf_len}</getcontentlength><getetag>"v1"</getetag>
        </prop><status>HTTP/1.1 200 OK</status></propstat></response>
        </multistatus>"#
    );
    let list_reply = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    );
    let list_req = session.request(session.folder.clone()).unwrap();
    let listing = exchange(&server, "", &list_reply, || list_req.run()).unwrap();
    session.receive(listing).unwrap();

    let file = session.open(0).unwrap();
    assert_eq!(file.size, pdf_len as u64);
    let grant = file
        .source
        .grant(ReadPurpose::Open, 0..file.size, file.expires)
        .unwrap();

    // DocumentView::open reads up to the first 1024 bytes; engine.render reads the full range.
    let head_len = pdf_len.min(1024);
    let head_range = format!("0-{}", head_len - 1);
    let mut head_wire = format!(
        "HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes {head_range}/{pdf_len}\r\nContent-Length: {head_len}\r\nCache-Control: no-store\r\n\r\n"
    )
    .into_bytes();
    head_wire.extend_from_slice(&pdf_bytes[..head_len]);
    let mut full_wire = format!(
        "HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes 0-{}/{pdf_len}\r\nContent-Length: {pdf_len}\r\nCache-Control: no-store\r\n\r\n",
        pdf_len - 1
    )
    .into_bytes();
    full_wire.extend_from_slice(&pdf_bytes);
    let full_range = format!("0-{}", pdf_len - 1);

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
