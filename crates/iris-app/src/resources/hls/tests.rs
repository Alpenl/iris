//! Synthetic local fixtures, with no original recording or external input.
//! ffmpeg -nostdin -v error -f lavfi -i testsrc2=s=128x96:r=5:d=4
//! -f lavfi -i anullsrc=r=48000:cl=mono:d=4 -vcodec libx264 -pix_fmt yuv420p
//! -threads 1 -g 10 -sc_threshold 0 -c:a aac -f hls -hls_list_size 0
//! -hls_time 2 -hls_playlist_type vod -hls_segment_filename 'test-%d.ts' test.m3u8
//! Replace each playlist leaf with lowercase SHA-256 of that file plus .ts.
//! The fixture files themselves retain the generator's short names.
use super::*;
use crate::resources::{HttpDestination, HttpSelection, ReadSource, ResourceId};
use iris_core::ProfileMode;
use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener},
};

const MANIFEST: &[u8] = include_bytes!("fixtures/test.m3u8");
const ONE: &[u8] = include_bytes!("fixtures/test-0.ts");
const TWO: &[u8] = include_bytes!("fixtures/test-1.ts");
const ROOT: &str = "list.M3U8";
const ID: ResourceId = ResourceId {
    profile: 8,
    account: 0,
    source: 12,
    object: 1,
    revision: 1,
    representation: 0,
};

fn listener() -> TcpListener {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn source(addr: SocketAddr, path: &str, size: usize, id: ResourceId) -> ReadSource {
    ReadSource::from_http(
        id,
        HttpSelection {
            mode: ProfileMode::Normal,
            destination: HttpDestination::ConfirmedLocal(addr),
            url: &format!("http://{addr}/vod/{path}"),
            size: size as u64,
            etag: "\"approved\"",
            authorization: None,
        },
    )
    .unwrap()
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

fn name(bytes: &[u8]) -> String {
    format!("{}.ts", hex_encode(&content_sha256(bytes)))
}

enum Reply<'a> {
    Exact,
    Whole,
    Withdraw(&'a dyn Fn()),
}

// Serve exactly the expected requests through the real ReadHandle transport.
// Fail on an extra request, a retry, a reused credential, or a different path.
fn serve<T: Send>(
    listener: &TcpListener,
    expected: &[(&str, &[u8], Reply<'_>)],
    work: impl FnOnce() -> T + Send,
) -> T {
    std::thread::scope(|scope| {
        let task = scope.spawn(work);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = 0;
        while !task.is_finished() {
            let mut socket = match listener.accept() {
                Ok((socket, _)) => socket,
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline);
                    std::thread::park_timeout(Duration::from_millis(1));
                    continue;
                }
                Err(err) => panic!("loopback: {err}"),
            };
            let (leaf, bytes, reply) = &expected[seen];
            seen += 1;
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert!(request.len() < 4096 && reader.read_line(&mut request).unwrap() > 0);
            }
            drop(reader);
            let size = bytes.len();
            let last = size - 1;
            assert!(request.starts_with(&format!("GET /vod/{leaf} HTTP/1.1\r\n")));
            assert!(request.contains("\r\nIf-Match: \"approved\"\r\n"));
            assert!(request.contains(&format!("\r\nRange: bytes=0-{last}\r\n")));
            assert!(!request.to_ascii_lowercase().contains("authorization:"));
            let status = match reply {
                Reply::Exact => {
                    format!("206 Partial Content\r\nContent-Range: bytes 0-{last}/{size}")
                }
                Reply::Whole => "200 OK".to_owned(),
                Reply::Withdraw(withdraw) => {
                    withdraw();
                    // Closing the server first would hide an uncancelled socket.
                    let eof = socket.read(&mut [0; 1]);
                    assert!(
                        matches!(eof, Ok(0))
                            || eof.is_err_and(|e| matches!(
                                e.kind(),
                                ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                            ))
                    );
                    continue;
                }
            };
            let mut response = format!("HTTP/1.1 {status}\r\nETag: \"approved\"\r\nCache-Control: no-store\r\nContent-Length: {size}\r\n\r\n").into_bytes();
            response.extend_from_slice(bytes);
            socket.write_all(&response).unwrap();
        }
        let result = task.join().unwrap();
        assert_eq!(seen, expected.len());
        result
    })
}

fn open(listener: &TcpListener, root: &ReadSource) -> Plan {
    serve(listener, &[(ROOT, MANIFEST, Reply::Exact)], || {
        Plan::open(grant(root))
    })
    .unwrap()
}

fn selections(listener: &TcpListener, second_size: usize) -> [ReadSource; 3] {
    let addr = listener.local_addr().unwrap();
    [
        source(addr, ROOT, MANIFEST.len(), ID).no_store(),
        source(addr, &name(ONE), ONE.len(), ResourceId { object: 2, ..ID }).no_store(),
        source(
            addr,
            &name(TWO),
            second_size,
            ResourceId { object: 3, ..ID },
        )
        .no_store(),
    ]
}

#[test]
fn only_reviewed_segments_reach_the_viewer_once_and_authorization_outlives_delivery() {
    let listener = listener();
    let [root, first, second] = selections(&listener, TWO.len());
    let plan = open(&listener, &root);
    assert!(plan.authorized_by(&root));
    let [reopened, _, _] = selections(&listener, TWO.len());
    assert!(!plan.authorized_by(&reopened));
    assert_eq!(plan.duration(), Duration::from_secs(4));
    assert_eq!(plan.names(), [name(ONE), name(TWO)]);
    let vod = plan.approve(vec![grant(&first), grant(&second)]).unwrap();
    assert_eq!(vod.total_bytes(), (ONE.len() + TWO.len()) as u64);
    let bytes = serve(
        &listener,
        &[
            (&name(ONE), ONE, Reply::Exact),
            (&name(TWO), TWO, Reply::Exact),
        ],
        || vod.read(),
    )
    .unwrap();
    assert_eq!(bytes, [ONE, TWO].concat());
    assert_eq!(vod.read(), Err(ReadError::Denied));
    assert!(vod.is_active());
    root.revoke_all();
    assert_eq!(vod.check(), Err(ReadError::Revoked));
    assert!(!vod.is_active());
    assert_eq!(grant(&first).check(), Ok(()));
}

#[test]
fn a_lost_destination_withdraws_remaining_segments_without_touching_sibling_grants() {
    let listener = listener();
    let [root, first, second] = selections(&listener, TWO.len());
    let sibling = grant(&first);
    let vod = open(&listener, &root)
        .approve(vec![grant(&first), grant(&second)])
        .unwrap();
    let result = serve(&listener, &[(&name(ONE), ONE, Reply::Exact)], || {
        let permit = std::cell::Cell::new(true);
        let mut reported = Vec::new();
        let result = vod.read_checked(
            || permit.get(),
            |bytes| {
                reported.push(bytes);
                permit.set(false);
            },
        );
        (result, reported)
    });
    assert_eq!(result, (Err(ReadError::Revoked), vec![ONE.len() as u64]));
    assert_eq!(vod.check(), Err(ReadError::Revoked));
    assert_eq!(sibling.check(), Ok(()));
    assert_eq!(grant(&second).check(), Ok(()));
}

#[test]
fn same_validator_with_replaced_bytes_or_one_missing_final_pes_loses_the_entire_result() {
    let mut replaced = TWO.to_vec();
    replaced[500] ^= 1;
    for body in [replaced.as_slice(), &TWO[..TWO.len() - transport::PACKET]] {
        let listener = listener();
        let [root, first, second] = selections(&listener, body.len());
        let vod = open(&listener, &root)
            .approve(vec![grant(&first), grant(&second)])
            .unwrap();
        let result = serve(
            &listener,
            &[
                (&name(ONE), ONE, Reply::Exact),
                (&name(TWO), body, Reply::Exact),
            ],
            || vod.read(),
        );
        assert_eq!(result, Err(ReadError::Changed));
        assert!(!vod.is_active());
    }
}

#[test]
fn whole_responses_do_not_trigger_fallback_or_fetch_the_next_segment() {
    let listener = listener();
    let [root, first, second] = selections(&listener, TWO.len());
    let vod = open(&listener, &root)
        .approve(vec![grant(&first), grant(&second)])
        .unwrap();
    let result = serve(&listener, &[(&name(ONE), ONE, Reply::Whole)], || vod.read());
    assert_eq!(result, Err(ReadError::InvalidResponse));
    assert!(!vod.is_active());
}

#[test]
fn withdrawing_a_future_segment_while_another_waits_interrupts_only_this_open() {
    for only_grant in [false, true] {
        let listener = listener();
        let [root, first, second] = selections(&listener, TWO.len());
        let sibling = grant(&first);
        let reader = grant(&second);
        let token = reader.cancellation();
        let withdraw = || {
            if only_grant {
                token.cancel();
            } else {
                second.revoke_all();
            }
        };
        let vod = open(&listener, &root)
            .approve(vec![grant(&first), reader])
            .unwrap();
        let result = serve(
            &listener,
            &[(&name(ONE), ONE, Reply::Withdraw(&withdraw))],
            || vod.read(),
        );
        assert_eq!(result, Err(ReadError::Revoked));
        assert_eq!(sibling.check(), Ok(()));
        assert_eq!(grant(&root).check(), Ok(()));
        if only_grant {
            assert_eq!(grant(&second).check(), Ok(()));
        }
    }
}

#[test]
fn no_manifest_request_for_wrong_purpose_range_mode_or_unapproved_origin() {
    let listener = listener();
    let addr = listener.local_addr().unwrap();
    let root = source(addr, ROOT, MANIFEST.len(), ID).no_store();
    let expiry = Instant::now() + Duration::from_secs(10);
    for handle in [
        grant(&source(addr, ROOT, MANIFEST.len(), ID)),
        grant(&source(addr, "movie.txt", MANIFEST.len(), ID).no_store()),
        grant(&source(addr, "movie.m3u8?test", MANIFEST.len(), ID).no_store()),
        grant(&ReadSource::from_bytes(ID, MANIFEST.into()).no_store()),
        root.grant(ReadPurpose::Open, 1..root.size(), expiry)
            .unwrap(),
        root.grant(ReadPurpose::Preview, 0..root.size(), expiry)
            .unwrap(),
        root.grant(ReadPurpose::Download, 0..root.size(), expiry)
            .unwrap(),
    ] {
        assert_eq!(Plan::open(handle).err(), Some(ReadError::Denied));
    }
    let oversized = source(addr, ROOT, MAX_MANIFEST_BYTES + 1, ID).no_store();
    assert_eq!(
        Plan::open(grant(&oversized)).err(),
        Some(ReadError::LimitExceeded)
    );
    let url = format!("https://{addr}/vod/list.m3u8");
    for mode in [ProfileMode::Normal, ProfileMode::Private, ProfileMode::Safe] {
        let selected = ReadSource::from_http(
            ID,
            HttpSelection {
                mode,
                url: &url,
                destination: HttpDestination::ConfirmedLocal(addr),
                size: MANIFEST.len() as u64,
                etag: "\"approved\"",
                authorization: Some("test-only"),
            },
        );
        if mode == ProfileMode::Normal {
            assert_eq!(
                target(&grant(&selected.unwrap().no_store())).err(),
                Some(ReadError::Denied)
            );
        } else {
            assert_eq!(selected.err(), Some(ReadError::Denied));
        }
    }
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn every_grant_is_bound_to_the_reviewed_leaf_origin_and_owner_before_fetch() {
    let network = listener();
    let addr = network.local_addr().unwrap();
    let other = listener();
    let [root, first, second] = selections(&network, TWO.len());
    let id = *second.identity();
    let leaf = name(TWO);
    let mut wrong = Vec::new();
    for invalid in [
        ResourceId { profile: 33, ..id },
        ResourceId { source: 33, ..id },
        ResourceId { object: 0, ..id },
        ResourceId { revision: 0, ..id },
        ResourceId { account: 33, ..id },
        ResourceId {
            representation: 33,
            ..id
        },
        ResourceId {
            object: ID.object,
            ..id
        },
        ResourceId {
            object: first.identity().object,
            ..id
        },
    ] {
        wrong.push(grant(&source(addr, &leaf, TWO.len(), invalid).no_store()));
    }
    wrong.extend([
        grant(&source(addr, &format!("deeper/{leaf}"), TWO.len(), id).no_store()),
        grant(&source(addr, &format!("{leaf}?other"), TWO.len(), id).no_store()),
        grant(&source(addr, &leaf, TWO.len(), id)),
        grant(&source(other.local_addr().unwrap(), &leaf, TWO.len(), id).no_store()),
        second
            .grant(
                ReadPurpose::Open,
                1..second.size(),
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap(),
        second
            .grant(
                ReadPurpose::Download,
                0..second.size(),
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap(),
    ]);
    for reader in wrong {
        assert_eq!(
            open(&network, &root)
                .approve(vec![grant(&first), reader])
                .err(),
            Some(ReadError::Denied)
        );
    }
    for group in [vec![grant(&first)], vec![grant(&second), grant(&first)]] {
        assert_eq!(
            open(&network, &root).approve(group).err(),
            Some(ReadError::Denied)
        );
    }
    for (len, err) in [
        (1, ReadError::InvalidResponse),
        (MAX_SEGMENT_BYTES + 1, ReadError::LimitExceeded),
    ] {
        let invalid = source(addr, &leaf, len, id).no_store();
        assert_eq!(
            open(&network, &root)
                .approve(vec![grant(&first), grant(&invalid)])
                .err(),
            Some(err)
        );
    }
    assert_eq!(network.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    assert_eq!(other.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn aggregate_cost_is_checked_before_any_segment_and_deadlines_cannot_expand() {
    let listener = listener();
    let addr = listener.local_addr().unwrap();
    let extra = name(b"last");
    let manifest = std::str::from_utf8(MANIFEST).unwrap().replace(
        "#EXT-X-ENDLIST",
        &format!("#EXTINF:2,\n{extra}\n#EXT-X-ENDLIST"),
    );
    let root = source(addr, ROOT, manifest.len(), ID).no_store();
    let plan = serve(
        &listener,
        &[(ROOT, manifest.as_bytes(), Reply::Exact)],
        || Plan::open(grant(&root)),
    )
    .unwrap();
    let group = plan
        .names()
        .iter()
        .enumerate()
        .map(|(i, leaf)| {
            let size = MAX_SEGMENT_BYTES / transport::PACKET * transport::PACKET;
            grant(
                &source(
                    addr,
                    leaf,
                    size,
                    ResourceId {
                        object: i as u64 + 2,
                        ..ID
                    },
                )
                .no_store(),
            )
        })
        .collect();
    assert_eq!(plan.approve(group).err(), Some(ReadError::LimitExceeded));

    let [root, first, second] = selections(&listener, TWO.len());
    let plan = open(&listener, &root);
    let expiry = Instant::now() + Duration::from_secs(5);
    let second = second
        .grant(ReadPurpose::Open, 0..second.size(), expiry)
        .unwrap();
    let vod = plan.approve(vec![grant(&first), second]).unwrap();
    assert_eq!(vod.segments[0].scope.expires(), expiry);
    vod.cancel();
    assert_eq!(vod.read(), Err(ReadError::Revoked));
    assert_eq!(grant(&first).check(), Ok(()));
}
