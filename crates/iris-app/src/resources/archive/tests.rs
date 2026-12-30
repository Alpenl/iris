use super::*;
use crate::resources::{ReadSource, ResourceId};
use iris_base::rt::CancelToken;
use std::{
    io::Write,
    sync::Arc,
    time::{Duration, Instant},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const ID: ResourceId = ResourceId {
    profile: 11,
    account: 12,
    source: 13,
    object: 14,
    revision: 15,
    representation: 16,
};

fn archive_bytes() -> Vec<u8> {
    archive_with_prefix(MAX_READ_BYTES + 7)
}

fn archive_with_prefix(prefix: usize) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .add_directory("pages/", SimpleFileOptions::default())
        .unwrap();
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.start_file("pages/01.bin", stored).unwrap();
    writer.write_all(&vec![11; prefix]).unwrap();
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer.start_file("pages/02.png", deflated).unwrap();
    writer.write_all(b"selected page").unwrap();
    writer.start_file("unknown.type", stored).unwrap();
    writer.finish().unwrap().into_inner()
}

fn grant(source: &ReadSource) -> ReadHandle {
    source
        .grant(
            ReadPurpose::Open,
            0..source.size(),
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap()
}

fn open(bytes: Vec<u8>) -> Result<Archive> {
    Archive::open(grant(&ReadSource::from_bytes(ID, Arc::from(bytes))))
}

#[test]
fn only_the_requested_member_is_decoded_and_never_truncated() {
    let mut data = archive_bytes();
    // A damaged, unrelated body cannot prevent browsing or another selection.
    let start = data.windows(8).position(|bytes| bytes == [11; 8]).unwrap();
    data[start] ^= 1;
    let archive = open(data).unwrap();
    let entries = archive.entries().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[1].name, "pages/02.png");
    assert_eq!(entries[1].size, 13);
    assert_eq!(archive.read(1, 12), Err(ReadError::LimitExceeded));
    assert_eq!(archive.read(1, 13).unwrap(), b"selected page");
    assert_eq!(archive.read(0, MAX_ENTRY_BYTES), Err(INVALID));
    assert_eq!(archive.read(2, 1).unwrap(), b"");
    assert_eq!(
        archive.read(3, MAX_ENTRY_BYTES),
        Err(ReadError::InvalidRange)
    );
}

#[test]
fn partial_or_wrong_purpose_grants_cannot_mount_and_revocation_is_scoped() {
    let source = ReadSource::from_bytes(ID, Arc::from(archive_bytes()));
    let deadline = Instant::now() + Duration::from_secs(10);
    for (purpose, start) in [
        (ReadPurpose::Preview, 1),
        (ReadPurpose::Download, 0),
        (ReadPurpose::Component, 0),
    ] {
        let handle = source
            .grant(purpose, start..source.size(), deadline)
            .unwrap();
        assert_eq!(Archive::open(handle).err(), Some(ReadError::Denied));
    }
    let owner = CancelToken::new();
    source.revoke_with(&owner).unwrap();
    let first = Archive::open(grant(&source)).unwrap();
    let second = Archive::open(
        source
            .grant(ReadPurpose::Preview, 0..source.size(), deadline)
            .unwrap(),
    )
    .unwrap();
    first.cancel();
    assert!(!first.is_active());
    assert_eq!(first.entries().err(), Some(ReadError::Revoked));
    assert_eq!(second.read(1, 13).unwrap(), b"selected page");
    owner.cancel();
    assert_eq!(second.read(1, 13), Err(ReadError::Revoked));
    assert_eq!(second.check(), Err(ReadError::Revoked));
}

#[test]
fn a_changed_local_object_revokes_the_original_descriptor_and_every_reader() {
    let mut file = tempfile::tempfile().unwrap();
    let bytes = archive_bytes();
    file.write_all(&bytes).unwrap();
    let selected =
        iris_base::fs_util::selected_file::SelectedFile::new(file.try_clone().unwrap()).unwrap();
    let source = ReadSource::from_file(ID, selected).unwrap();
    assert_eq!(source.identity(), &ID);
    assert_eq!(source.size(), bytes.len() as u64);
    let sibling = grant(&source);
    let archive = Archive::open(grant(&source)).unwrap();
    assert_eq!(
        archive.read(0, MAX_ENTRY_BYTES).unwrap(),
        vec![11; MAX_READ_BYTES + 7]
    );
    file.set_len(0).unwrap();
    assert_eq!(archive.entries().err(), Some(ReadError::Changed));
    assert_eq!(archive.read(1, 13), Err(ReadError::Revoked));
    assert_eq!(sibling.check(), Err(ReadError::Revoked));
}

#[derive(Clone, Copy)]
enum Reply {
    Exact,
    Whole,
    Cancel,
    Split,
    ChangedTail,
    WholeTail,
    CancelTail,
}

// Real loopback HTTP with a synthetic archive. Calculate expected
// requests from the independent writer, not from the reader's catalog.
fn http_case(reply: Reply) {
    use crate::resources::{HttpDestination, HttpSelection};
    use iris_core::ProfileMode;
    use std::{
        io::{BufRead, BufReader, ErrorKind},
        net::{Ipv4Addr, TcpListener},
    };
    let split = matches!(
        reply,
        Reply::Split | Reply::ChangedTail | Reply::WholeTail | Reply::CancelTail
    );
    let bytes = if split {
        archive_bytes()
    } else {
        archive_with_prefix(8)
    };
    let trailer = bytes.len() - 22;
    let central =
        u32::from_le_bytes(bytes[trailer + 16..trailer + 20].try_into().unwrap()) as usize;
    let selected = if split {
        b"pages/01.bin"
    } else {
        b"pages/02.png"
    };
    let name = bytes
        .windows(selected.len())
        .position(|raw| raw == selected)
        .unwrap();
    let header = name - 30;
    let data = name
        + selected.len()
        + u16::from_le_bytes(bytes[name - 2..name].try_into().unwrap()) as usize;
    let packed = u32::from_le_bytes(bytes[header + 18..header + 22].try_into().unwrap()) as usize;
    let mut allowed = vec![
        trailer..bytes.len(),
        central..trailer,
        header..name,
        name..data,
    ];
    if split {
        // The seven bytes stop immediately before an unapproved sibling.
        // No short decoder read may induce a fresh HTTP request.
        assert_eq!(packed, MAX_READ_BYTES + 7);
        allowed.extend([
            data..data + MAX_READ_BYTES,
            data + MAX_READ_BYTES..data + packed,
        ]);
        assert_eq!(&bytes[data + packed..data + packed + 4], b"PK\x03\x04");
    } else {
        allowed.push(data..data + packed);
    }

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/book.cbz");
    let source = ReadSource::from_http(
        ID,
        HttpSelection {
            mode: ProfileMode::Normal,
            url: &url,
            destination: HttpDestination::ConfirmedLocal(addr),
            size: bytes.len() as u64,
            etag: "\"selected\"",
            auth: crate::resources::HttpAuth::Anonymous,
        },
    )
    .unwrap()
    .no_store();
    let handle = grant(&source);
    let sibling = grant(&source);
    let cancel = handle.cancellation();
    let mut seen = 0;
    let result = std::thread::scope(|scope| {
        let task = scope.spawn(move || {
            let archive = Archive::open(handle)?;
            if split {
                archive.read(0, MAX_READ_BYTES + 7)
            } else {
                archive.read(1, 13)
            }
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !task.is_finished() {
            let mut socket = match listener.accept() {
                Ok((socket, _)) => socket,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline);
                    std::thread::park_timeout(Duration::from_millis(1));
                    continue;
                }
                Err(error) => panic!("loopback failed: {error}"),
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
            let range = allowed[seen].clone();
            seen += 1;
            assert!(request.starts_with("GET /book.cbz HTTP/1.1\r\n"));
            assert!(request.contains("\r\nIf-Match: \"selected\"\r\n"));
            assert!(request.contains(&format!(
                "\r\nRange: bytes={}-{}\r\n",
                range.start,
                range.end - 1
            )));
            if matches!(reply, Reply::Cancel | Reply::CancelTail) && seen == allowed.len() {
                cancel.cancel();
                continue;
            }
            if matches!(reply, Reply::ChangedTail) && seen == allowed.len() {
                socket
                    .write_all(b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\n\r\n")
                    .unwrap();
                continue;
            }
            if matches!(reply, Reply::WholeTail) && seen == allowed.len() {
                // Send just the headers. The reply must be refused before
                // accepting a full body or delivering the earlier prefix.
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nETag: \"selected\"\r\nContent-Length: {}\r\n\r\n",
                    bytes.len()
                )
                .unwrap();
                continue;
            }
            if matches!(reply, Reply::Whole) {
                assert_eq!(seen, 1);
                let mut whole = format!(
                    "HTTP/1.1 200 OK\r\nETag: \"selected\"\r\nContent-Length: {}\r\n\r\n",
                    bytes.len()
                )
                .into_bytes();
                whole.extend_from_slice(&bytes);
                socket.write_all(&whole).unwrap();
                continue;
            }
            let mut response=format!(
                "HTTP/1.1 206 Partial Content\r\nETag: \"selected\"\r\nCache-Control: no-store\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\n\r\n",
                range.start,range.end-1,bytes.len(),range.len()
            ).into_bytes();
            response.extend_from_slice(&bytes[range]);
            socket.write_all(&response).unwrap();
        }
        task.join().unwrap()
    });
    match reply {
        Reply::Split => {
            assert_eq!(seen, 6);
            assert_eq!(result.unwrap(), vec![11; MAX_READ_BYTES + 7]);
            assert_eq!(sibling.check(), Ok(()));
        }
        Reply::ChangedTail | Reply::WholeTail => {
            assert_eq!(seen, 6);
            assert_eq!(
                result,
                Err(if matches!(reply, Reply::ChangedTail) {
                    ReadError::Changed
                } else {
                    INVALID
                })
            );
            assert_eq!(sibling.check(), Err(ReadError::Revoked));
        }
        Reply::CancelTail => {
            assert_eq!(seen, 6);
            assert_eq!(result, Err(ReadError::Revoked));
            assert_eq!(sibling.check(), Ok(()));
        }
        Reply::Whole => {
            assert_eq!(seen, 1);
            assert_eq!(result, Err(INVALID));
            assert_eq!(sibling.check(), Err(ReadError::Revoked));
        }
        Reply::Cancel => {
            assert_eq!(seen, 5);
            assert_eq!(result, Err(ReadError::Revoked));
            assert_eq!(sibling.check(), Ok(()));
        }
        Reply::Exact => {
            assert_eq!(seen, 5);
            assert_eq!(result.unwrap(), b"selected page");
            assert_eq!(sibling.check(), Ok(()));
        }
    }
}

#[test]
fn a_split_member_never_reads_its_neighbor_or_delivers_a_prefix_after_tail_failure() {
    for reply in [
        Reply::Split,
        Reply::ChangedTail,
        Reply::WholeTail,
        Reply::CancelTail,
    ] {
        http_case(reply);
    }
}

#[test]
fn remote_small_archive_fetches_only_the_directory_and_selected_page() {
    http_case(Reply::Exact);
}

#[test]
fn a_full_response_to_a_range_never_triggers_a_retry_or_staging() {
    http_case(Reply::Whole);
}

#[test]
fn cancellation_during_an_http_member_read_does_not_revoke_siblings() {
    http_case(Reply::Cancel);
}
