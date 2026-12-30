//! Synthetic ZIP32 generated with Python zipfile. One stored 1x1 RGBA PNG,
//! one deflated text and one member the remote test must never request.
use super::*;
use iris_app::resources::{ReadHandle, ReadSource};
use std::fs;

const SAMPLE: &[u8] = &[
    0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x00, 0xfb, 0x57,
    0xa9, 0x53, 0x46, 0x00, 0x00, 0x00, 0x46, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x70, 0x61,
    0x67, 0x65, 0x73, 0x2f, 0x30, 0x31, 0x2e, 0x70, 0x6e, 0x67, 0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a,
    0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00,
    0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49,
    0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x10, 0x54, 0x32, 0xfe, 0x0f, 0x00, 0x02, 0x14, 0x01, 0x66,
    0x04, 0xe0, 0xde, 0x7f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x21, 0x00, 0xd5, 0x37,
    0x7d, 0xab, 0x0d, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x6e, 0x6f,
    0x74, 0x65, 0x2e, 0x74, 0x78, 0x74, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0xe7, 0x2a, 0xcf, 0x2f, 0xca,
    0x49, 0x01, 0x00, 0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21,
    0x00, 0xbe, 0x7e, 0xd9, 0xb7, 0x0a, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x00, 0x00,
    0x00, 0x75, 0x6e, 0x74, 0x6f, 0x75, 0x63, 0x68, 0x65, 0x64, 0x2e, 0x62, 0x69, 0x6e, 0x6e, 0x65,
    0x76, 0x65, 0x72, 0x20, 0x72, 0x65, 0x61, 0x64, 0x50, 0x4b, 0x01, 0x02, 0x14, 0x03, 0x14, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x00, 0xfb, 0x57, 0xa9, 0x53, 0x46, 0x00, 0x00, 0x00,
    0x46, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x80, 0x01, 0x00, 0x00, 0x00, 0x00, 0x70, 0x61, 0x67, 0x65, 0x73, 0x2f, 0x30, 0x31, 0x2e, 0x70,
    0x6e, 0x67, 0x50, 0x4b, 0x01, 0x02, 0x14, 0x03, 0x14, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
    0x21, 0x00, 0xd5, 0x37, 0x7d, 0xab, 0x0d, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x08, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x01, 0x70, 0x00, 0x00, 0x00,
    0x6e, 0x6f, 0x74, 0x65, 0x2e, 0x74, 0x78, 0x74, 0x50, 0x4b, 0x01, 0x02, 0x14, 0x03, 0x14, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x00, 0xbe, 0x7e, 0xd9, 0xb7, 0x0a, 0x00, 0x00, 0x00,
    0x0a, 0x00, 0x00, 0x00, 0x0d, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x80, 0x01, 0xa3, 0x00, 0x00, 0x00, 0x75, 0x6e, 0x74, 0x6f, 0x75, 0x63, 0x68, 0x65, 0x64, 0x2e,
    0x62, 0x69, 0x6e, 0x50, 0x4b, 0x05, 0x06, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x03, 0x00, 0xab,
    0x00, 0x00, 0x00, 0xd8, 0x00, 0x00, 0x00, 0x00, 0x00,
];

fn grant(file: &ReadSource) -> ReadHandle {
    file.grant(
        ReadPurpose::Open,
        0..file.size(),
        Instant::now() + Duration::from_secs(10),
    )
    .unwrap()
}

fn check_pixel(preview: Option<worker::Preview>) {
    let Some(worker::Preview::Image(image)) = preview else {
        panic!("missing image")
    };
    assert_eq!(image.dimensions(), (1, 1));
    assert_eq!(image.as_raw(), &[0x33, 0x22, 0x11, 255]);
}

#[test]
fn the_local_picker_grants_only_a_pinned_descriptor_and_never_extracts() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("comic.cbz");
    fs::write(&path, SAMPLE).unwrap();
    let owner = CancelToken::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let file = worker::local(&path, 42, &owner, deadline).unwrap();
    assert_eq!(file.title, "comic.cbz");
    assert_eq!(file.size, SAMPLE.len() as u64);
    file.source.revoke_with(&owner).unwrap();
    let directory = worker::list(grant(&file.source)).unwrap();
    assert_eq!(directory.rows.len(), 3);
    assert_eq!(directory.rows[0].name, "pages/01.png");
    assert_eq!(directory.rows[1].packed, 13);
    assert_eq!(directory.rows[1].size, 11);
    assert_eq!(directory.rows[2].name, "untouched.bin");
    check_pixel(worker::preview(&directory.archive, 0).unwrap());
    let note = worker::preview(&directory.archive, 1).unwrap().unwrap();
    assert!(matches!(note, worker::Preview::Text(t) if t == "hello\nworld"));
    assert_eq!(
        worker::preview(&directory.archive, 3).err(),
        Some(ReadError::Denied)
    );
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    assert_eq!(fs::read(&path).unwrap(), SAMPLE);
    owner.cancel();
    assert!(!directory.archive.is_active());
    assert_eq!(
        worker::preview(&directory.archive, 0).err(),
        Some(ReadError::Revoked)
    );
    assert_eq!(
        worker::local(&path, 42, &owner, deadline).err(),
        Some(ReadError::Revoked)
    );
}

#[test]
fn changed_descriptor_and_another_grant_purpose_cannot_supply_a_preview() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("bundle.zip");
    fs::write(&path, SAMPLE).unwrap();
    let owner = CancelToken::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    assert!(worker::local(root.path(), 7, &owner, deadline).is_err());
    let file = worker::local(&path, 7, &owner, deadline).unwrap();
    for purpose in [
        ReadPurpose::Download,
        ReadPurpose::Preview,
        ReadPurpose::Component,
    ] {
        let reader = file.source.grant(purpose, 0..file.size, deadline).unwrap();
        assert_eq!(worker::list(reader).err(), Some(ReadError::Denied));
    }
    let directory = worker::list(grant(&file.source)).unwrap();
    fs::write(&path, b"edited").unwrap();
    assert!(worker::preview(&directory.archive, 0).is_err());
    assert!(!directory.archive.is_active());
}

#[cfg(unix)]
#[test]
fn picker_does_not_follow_a_last_component_alias() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("item"), SAMPLE).unwrap();
    let alias = root.path().join("alias.cbz");
    std::os::unix::fs::symlink("item", &alias).unwrap();
    assert!(
        worker::local(
            &alias,
            7,
            &CancelToken::new(),
            Instant::now() + Duration::from_secs(1)
        )
        .is_err()
    );
}

// This is the same isolated source listener used by the browser. Every
// requested range is independently fixed by the fixture layout above.
fn ranges<T: Send>(
    server: &std::net::TcpListener,
    ranges: &[(usize, usize)],
    run: impl FnOnce() -> T + Send,
) -> T {
    use std::io::{BufRead, BufReader, ErrorKind, Write};
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    let result = std::thread::scope(|scope| {
        let client = scope.spawn(run);
        let until = Instant::now() + Duration::from_secs(5);
        for &(start, end) in ranges {
            let mut socket = loop {
                match server.accept() {
                    Ok((socket, peer)) => {
                        assert!(peer.ip().is_loopback());
                        break socket;
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        assert!(!client.is_finished() && Instant::now() < until);
                        std::thread::park_timeout(Duration::from_millis(1));
                    }
                    Err(error) => panic!("loopback failed: {error}"),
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
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(headers.len() < 4096 && reader.read_line(&mut headers).unwrap() > 0);
            }
            assert!(headers.starts_with("GET /dav/opaque HTTP/1.1\r\n"));
            assert!(headers.contains(&format!("\r\nRange: bytes={start}-{end}\r\n")));
            assert!(headers.contains("\r\nIf-Match: \"v1\"\r\n"));
            assert!(!headers.to_lowercase().contains("authorization:"));
            assert!(!headers.to_lowercase().contains("cookie:"));
            let bytes = &SAMPLE[start..=end];
            write!(socket, "HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes {start}-{end}/409\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n", bytes.len()).unwrap();
            socket.write_all(bytes).unwrap();
        }
        client.join().unwrap()
    });
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    result
}

#[test]
fn webdav_index_never_fetches_pages_and_one_authorized_preview_leaves_siblings_unread() {
    use session::tests::{
        listener,
        save::{local, select_at},
    };
    let (server, review) = listener();
    let (mut session, _) = select_at(&server, review, 7, SAMPLE.len() as u64, "v1");
    let file = session.open(0).unwrap();
    let reader = grant(&file.source);
    let directory = ranges(&server, &[(387, 408), (216, 386)], || worker::list(reader)).unwrap();
    assert_eq!(directory.rows[0].name, "pages/01.png");
    assert_eq!(directory.rows[2].name, "untouched.bin");
    let image = ranges(&server, &[(0, 29), (30, 41), (42, 111)], || {
        worker::preview(&directory.archive, 0)
    })
    .unwrap();
    check_pixel(image);
    drop(session);
    assert!(!directory.archive.is_active());
    assert_eq!(
        local(&server, || worker::preview(&directory.archive, 1)).err(),
        Some(ReadError::Revoked)
    );
}

#[test]
fn a_remote_whole_body_response_is_refused_with_no_second_request() {
    use session::tests::{exchange, listener, save::select_at};
    let (server, review) = listener();
    let (mut session, _) = select_at(&server, review, 7, SAMPLE.len() as u64, "v1");
    let file = session.open(0).unwrap();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: 409\r\nETag: \"v1\"\r\n\r\n{}",
        "x".repeat(409)
    );
    let reader = grant(&file.source);
    let result = exchange(&server, "387-408", &response, || worker::list(reader));
    assert!(result.is_err());

    // Oversized / range-refused whole-archive 200 response (e.g. 512 MiB CBZ)
    // is rejected immediately from status/headers with zero body read and no retry.
    let (server2, review2) = listener();
    let huge_size: u64 = 512 * 1024 * 1024;
    let (mut session2, _) = select_at(&server2, review2, 7, huge_size, "v1");
    let huge_file = session2.open(0).unwrap();
    let tail_range = format!("{}-{}", huge_size - 22, huge_size - 1);
    let huge_200 =
        format!("HTTP/1.1 200 OK\r\nContent-Length: {huge_size}\r\nETag: \"v1\"\r\n\r\n");
    let result2 = exchange(&server2, &tail_range, &huge_200, || {
        worker::list(grant(&huge_file.source))
    });
    assert_eq!(result2.err(), Some(ReadError::InvalidResponse));

    // Archives exceeding ZIP32 limit (> u32::MAX) are rejected before any network I/O.
    let (server3, review3) = listener();
    let over_u32: u64 = u64::from(u32::MAX) + 1;
    let (mut session3, _) = select_at(&server3, review3, 7, over_u32, "v1");
    let over_file = session3.open(0).unwrap();
    assert_eq!(
        worker::list(grant(&over_file.source)).err(),
        Some(ReadError::LimitExceeded)
    );
}

fn fail_image(
    server: &std::net::TcpListener,
    directory: &worker::Directory,
    status: &str,
) -> ReadError {
    use session::tests::exchange_series;
    let block = |start: usize, end: usize| {
        let bytes = &SAMPLE[start..=end];
        let mut data = format!("HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes {start}-{end}/409\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n", bytes.len()).into_bytes();
        data.extend_from_slice(bytes);
        data
    };
    let response = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
    exchange_series(
        server,
        &[
            ("opaque", "0-29", &block(0, 29)),
            ("opaque", "30-41", &block(30, 41)),
            ("opaque", "42-111", response.as_bytes()),
        ],
        || {},
        || worker::preview(&directory.archive, 0),
    )
    .err()
    .unwrap()
}

#[test]
fn temporary_directory_and_member_failures_allow_only_a_manual_retry_of_the_same_selection() {
    use session::tests::{exchange, listener, save::select_at};
    let (server, review) = listener();
    let (mut session, _) = select_at(&server, review, 7, SAMPLE.len() as u64, "v1");
    let stage = Stage::Review(session.open(0).unwrap());
    let Stage::Review(file) = &stage else {
        unreachable!()
    };
    let result = exchange(
        &server,
        "387-408",
        "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n",
        || worker::list(grant(&file.source)),
    );
    assert_eq!(result.err(), Some(ReadError::Transport));
    assert!(stage.retry_notice().is_some());
    let directory = ranges(&server, &[(387, 408), (216, 386)], || {
        worker::list(grant(&file.source))
    })
    .unwrap();
    let mut book = Book::new(directory);
    assert_eq!(book.page.visible(), &[0, 1, 2]);
    book.choose(0).unwrap();
    assert_eq!(book.page.prefix, "pages/");
    assert!(book.row().is_none());
    assert_eq!(book.choose(2), Err(ReadError::Denied));
    book.choose(0).unwrap();
    assert_eq!(book.row().unwrap().name, "pages/01.png");
    assert_eq!(
        fail_image(&server, &book.directory, "503 Unavailable"),
        ReadError::Transport
    );
    let stage = Stage::Book(book);
    assert!(stage.retry_notice().is_some());
    let Stage::Book(mut book) = stage else {
        unreachable!()
    };
    assert_eq!(book.selected, Some(0));
    assert!(book.preview.is_none());
    let archive = &book.directory.archive;
    let image = ranges(&server, &[(0, 29), (30, 41), (42, 111)], || {
        worker::preview(archive, 0)
    })
    .unwrap();
    check_pixel(image);
    book.back().unwrap();
    assert_eq!(book.page.visible(), &[0]);
    book.back().unwrap();
    assert_eq!(book.page.visible(), &[0, 1, 2]);
    assert!(book.page.prefix.is_empty());
    assert!(!session.rows().is_empty());
}

#[test]
fn a_changed_member_retires_just_that_listing_and_never_invalidates_its_replacement() {
    use session::tests::{
        exchange, listener,
        save::{local, select_at},
    };
    let (server, review) = listener();
    let (mut session, _) = select_at(&server, review, 7, SAMPLE.len() as u64, "v1");
    let file = session.open(0).unwrap();
    let old = session.selection_key(0);
    let mut selected = Some(0);
    let directory = ranges(&server, &[(387, 408), (216, 386)], || {
        worker::list(grant(&file.source))
    })
    .unwrap();
    let mut book = Book::new(directory);
    book.choose(0).unwrap();
    book.choose(0).unwrap();
    assert_eq!(
        fail_image(&server, &book.directory, "412 Changed"),
        ReadError::Changed
    );
    assert!(!book.directory.archive.is_active());
    assert!(Stage::Book(book).retry_notice().is_none());
    assert!(!old.current(Some(&session), Some(1)));
    assert!(old.invalidate(&mut session, &mut selected));
    assert_eq!(selected, None);
    assert!(!old.current(Some(&session), Some(0)));
    local(&server, || {
        assert!(session.open(0).is_err());
        assert!(session.select(0).is_err());
    });
    // Only the user's explicit refresh replaces the listing. The same
    // address, size and row number are insufficient to accept an old reply.
    let xml = r#"<multistatus xmlns="DAV:"><response><href>/dav/opaque</href><propstat>
        <prop><getcontentlength>409</getcontentlength><getetag>"v2"</getetag></prop>
        <status>HTTP/1.1 200 OK</status></propstat></response></multistatus>"#;
    let reply = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    );
    let request = session.request(session.folder().clone()).unwrap();
    session
        .receive(exchange(&server, "", &reply, || request.run()).unwrap())
        .unwrap();
    selected = Some(0);
    assert!(!old.current(Some(&session), selected));
    assert!(!old.invalidate(&mut session, &mut selected));
    assert_eq!(selected, Some(0));
    assert!(session.selection_key(0).current(Some(&session), selected));
    let fresh = local(&server, || session.open(0)).unwrap();
    assert_eq!(
        fresh.source.identity().object,
        file.source.identity().object
    );
    assert_ne!(
        fresh.source.identity().revision,
        file.source.identity().revision
    );
    assert!(
        file.source
            .grant(ReadPurpose::Open, 0..file.size, file.expires)
            .is_err()
    );
    assert!(grant(&fresh.source).check().is_ok());
}
