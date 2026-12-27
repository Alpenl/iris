use super::*;
use crate::instance::Blob;
use crate::ledger::Resource;
use crate::stream::reader::Reader;
use iris_api::v2::{ErrorCode, stream::ByteIdentity};
use iris_base::net::http_client::HttpCancel;
fn partial(start: usize, total: usize, data: &[u8], etag: &str) -> Vec<u8> {
    let mut bytes = format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{total}\r\nETag: \"{etag}\"\r\nConnection: close\r\n\r\n",data.len(),start,start+data.len()-1).into_bytes();
    bytes.extend_from_slice(data);
    bytes
}
#[test]
fn remote_ranges_pin_representation_and_use_the_same_network_policy() {
    let (factory, grant, ledger) = factory();
    let (url, requests, thread) = server(vec![
        b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nETag: \"a\"\r\n\r\n".to_vec(),
        partial(2, 8, b"cdef", "a"),
        partial(6, 8, b"gh", "b"),
    ]);
    let resource = resource(&grant, &url);
    let reader = factory.reader(&resource, None).unwrap();
    let cancel = HttpCancel::default();
    assert_eq!(reader.size(&cancel).unwrap(), Some(8));
    assert!(requests.recv().unwrap().starts_with("HEAD "));
    let read = reader.read_at(2, 4, &cancel).unwrap();
    assert_eq!(read.blob.bytes, b"cdef");
    assert!(!read.eof);
    drop(read);
    let sent = requests.recv().unwrap();
    assert!(sent.contains("Range: bytes=2-5\r\n"));
    assert!(sent.contains("If-Range: \"a\"\r\n"));
    assert!(matches!(
        reader.read_at(6, 2, &cancel),
        Err(ErrorCode::StaleHandle)
    ));
    requests.recv().unwrap();
    thread.join().unwrap();
    grant.revoke();
    assert!(matches!(
        reader.read_at(0, 1, &cancel),
        Err(ErrorCode::Denied)
    ));
    drop(reader);
    drop(factory);
    drop(grant);
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}
#[test]
fn fallback_verifies_plaintext_before_splicing_and_does_not_trust_etags_across_cdns() {
    let (factory, grant, ledger) = factory();
    let correct: Vec<u8> = (0..65536).map(|n| (n % 251) as u8).collect();
    let wrong = vec![7; 65536];
    let (first, first_requests, first_thread) = server(vec![partial(0, 65536, &wrong, "same")]);
    let (second, second_requests, second_thread) =
        server(vec![partial(0, 65536, &correct, "different")]);
    let primary = resource(&grant, &first);
    let fallback = resource(&grant, &second);
    assert!(
        factory
            .direct(&primary, std::slice::from_ref(&fallback), None)
            .is_err()
    );
    let hash = ring::digest::digest(&ring::digest::SHA256, &correct);
    let hashes = Arc::new(Blob::new(&ledger, "stream-tests", hash.as_ref().to_vec()).unwrap());
    let identity = ByteIdentity {
        size: iris_api::v2::WireU64(65536),
        chunk_bytes: 65536,
        hashes: Id(1),
    };
    let reader = factory
        .direct(&primary, &[fallback], Some((&identity, hashes)))
        .unwrap();
    let result = reader.read_at(17, 100, &HttpCancel::default()).unwrap();
    assert_eq!(result.blob.bytes, &correct[17..117]);
    assert!(!result.eof);
    assert!(
        first_requests
            .recv()
            .unwrap()
            .contains("Range: bytes=0-65535")
    );
    assert!(
        second_requests
            .recv()
            .unwrap()
            .contains("Range: bytes=0-65535")
    );
    first_thread.join().unwrap();
    second_thread.join().unwrap();
    drop(result);
    drop(reader);
    drop(factory);
    drop(grant);
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}
#[test]
fn wrong_range_compressed_body_and_private_redirects_fail_closed() {
    for response in [partial(1,8,b"bc","a"),b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-1/8\r\nContent-Encoding: gzip\r\nContent-Length: 2\r\n\r\nab".to_vec(),b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/secret\r\nContent-Length: 0\r\n\r\n".to_vec()] {
        let (factory,grant,_) = factory(); let (url,rx,thread) = server(vec![response]);
        let reader = factory.reader(&resource(&grant,&url),None).unwrap();
        assert!(reader.read_at(0,2,&HttpCancel::default()).is_err()); rx.recv().unwrap();thread.join().unwrap();
    }
}

#[test]
fn continuous_stream_exceeds_chunk_limit_on_single_connection_and_tolerates_cdn_etag_on_seek() {
    use crate::stream::{prepare::probe_prefix, relay::BoundRelay};
    let (factory, grant, ledger) = factory();
    let total = (5usize << 20) + 123;
    let body: Vec<u8> = (0..total).map(|n| ((n * 31) % 251) as u8).collect();
    let probe_resp = partial(0, total, &body[..4096], "edge-a");
    let full_resp = partial(0, total, &body, "edge-b");
    // Simulate a multi-edge CDN rejecting If-Range on seek with 200 OK (same
    // length), then serving 206 Partial Content without ETag on retry.
    let seek_offset = 3usize << 20;
    let mismatch_200 = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nETag: \"edge-c\"\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    let mut seek_206 = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{total}\r\nConnection: close\r\n\r\n",
        total - seek_offset,
        seek_offset,
        total - 1
    )
    .into_bytes();
    seek_206.extend_from_slice(&body[seek_offset..]);

    let (url, requests, thread) = server(vec![probe_resp, full_resp, mismatch_200, seek_206]);
    let res = resource(&grant, &url);
    let reader: Arc<dyn Reader> = factory.reader(&res, None).unwrap();
    let prefix = probe_prefix(&reader, 4096, &HttpCancel::default()).unwrap();
    assert_eq!(prefix, &body[..4096]);
    assert!(requests.recv().unwrap().contains("Range: bytes=0-4095\r\n"));

    let bound = BoundRelay::bind().unwrap();
    let sess = session(factory, bound.authority().unwrap());
    sess.commit(sess.prepare_reader(reader).unwrap()).unwrap();
    let relay = bound.start(sess.clone()).unwrap();
    let root = sess.root_url().unwrap();

    // Full >5 MiB GET must use ONE upstream connection (not 3 per-2MiB reconnects).
    let got = request(&root, "GET", "");
    let split = got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
    assert!(got.starts_with(b"HTTP/1.1 200"));
    assert_eq!(&got[split..], body.as_slice());
    let stream_req = requests.recv().unwrap();
    assert!(stream_req.contains(&format!("Range: bytes=0-{}\r\n", total - 1)));
    assert!(!stream_req.contains("If-Range:"));

    // Seek across CDN edges with If-Range -> 200 fallback -> 206 retry.
    let seek = request(&root, "GET", &format!("Range: bytes={seek_offset}-\r\n"));
    let split = seek.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
    assert!(seek.starts_with(b"HTTP/1.1 206"));
    assert_eq!(&seek[split..], &body[seek_offset..]);
    assert!(
        requests
            .recv()
            .unwrap()
            .contains("If-Range: \"edge-b\"\r\n")
    );
    assert!(!requests.recv().unwrap().contains("If-Range:"));

    relay.stop();
    until(|| relay.is_quiescent());
    thread.join().unwrap();
    drop((relay, sess, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn prepare_skips_failing_default_audio_and_promotes_working_fallback_audio() {
    use crate::stream::prepare::Preparation;
    use iris_api::{
        SourceEntryKind,
        v2::stream::{Attachment, StreamSource, StreamSpec},
    };
    let (_, grant, ledger) = factory();
    let video_bytes = vec![
        0x00, 0x00, 0x00, 0x18, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm',
    ];
    let audio_bytes = vec![
        0x00, 0x00, 0x00, 0x18, b'f', b't', b'y', b'p', b'm', b'p', b'4', b'2',
    ];
    let (v_url, v_rx, v_thread) = server(vec![partial(0, video_bytes.len(), &video_bytes, "v1")]);
    let (bad_a_url, bad_a_rx, bad_a_thread) = server(vec![
        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    ]);
    let (ok_a_url, ok_a_rx, ok_a_thread) =
        server(vec![partial(0, audio_bytes.len(), &audio_bytes, "a1")]);
    let spec = StreamSpec {
        source_id: Some("popular".into()),
        entry_id: Some("BV1".into()),
        title: Some("Resilient".into()),
        kind: Some(SourceEntryKind::Video),
        is_live: false,
        source: StreamSource::DirectHttp {
            primary: resource(&grant, &v_url),
            fallback_urls: Vec::new(),
            identity: None,
        },
        variants: Vec::new(),
        active_variant: None,
        audio_tracks: vec![
            Attachment {
                id: "a0".into(),
                label: "Broken".into(),
                lang: None,
                resource: resource(&grant, &bad_a_url),
                default: true,
            },
            Attachment {
                id: "a1".into(),
                label: "Working AAC".into(),
                lang: None,
                resource: resource(&grant, &ok_a_url),
                default: false,
            },
        ],
        subtitles: Vec::new(),
    };
    let playback = Preparation {
        network: grant.clone(),
        ledger: ledger.clone(),
        generation: Generation::default(),
        guest: None,
        io: None,
    }
    .prepare(
        &spec,
        &std::collections::BTreeMap::new(),
        &HttpCancel::default(),
    )
    .unwrap();
    assert_eq!(playback.source_id.as_deref(), Some("popular"));
    assert_eq!(playback.entry_id.as_deref(), Some("BV1"));
    assert_eq!(playback.attachments.len(), 1);
    assert_eq!(playback.attachments[0].id, "a1");
    assert!(playback.attachments[0].default);
    v_rx.recv().unwrap();
    bad_a_rx.recv().unwrap();
    ok_a_rx.recv().unwrap();
    v_thread.join().unwrap();
    bad_a_thread.join().unwrap();
    ok_a_thread.join().unwrap();
    playback.relay.stop();
    until(|| playback.relay.is_quiescent());
    drop((playback, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}

#[test]
fn continuous_stream_joins_short_206_segments_for_full_and_ranged_gets() {
    use crate::stream::relay::BoundRelay;
    let (factory, grant, ledger) = factory();
    let total = 1024;
    let body: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nETag: \"a\"\r\nConnection: close\r\n\r\n"
    );
    let mut replies = vec![head.into_bytes()];
    let cases = [("", 0, total), ("Range: bytes=257-638\r\n", 257, 639)];
    for (_, start, end) in cases {
        for pos in (start..end).step_by(128) {
            replies.push(partial(pos, total, &body[pos..(pos + 128).min(end)], "a"));
        }
    }
    let (url, requests, thread) = server(replies);
    let reader: Arc<dyn Reader> = factory.reader(&resource(&grant, &url), None).unwrap();
    assert_eq!(
        reader.size(&HttpCancel::default()).unwrap(),
        Some(total as u64)
    );
    assert!(requests.recv().unwrap().starts_with("HEAD "));
    let bound = BoundRelay::bind().unwrap();
    let sess = session(factory, bound.authority().unwrap());
    sess.commit(sess.prepare_reader(reader).unwrap()).unwrap();
    let relay = bound.start(sess.clone()).unwrap();
    let root = sess.root_url().unwrap();
    for (extra, start, end) in cases {
        let got = request(&root, "GET", extra);
        let split = got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
        let header = std::str::from_utf8(&got[..split]).unwrap();
        if extra.is_empty() {
            assert!(header.starts_with("HTTP/1.1 200"));
            assert!(!header.contains("Content-Range:"));
        } else {
            assert!(header.starts_with("HTTP/1.1 206"));
            assert!(header.contains("Content-Range: bytes 257-638/1024\r\n"));
        }
        assert!(header.contains(&format!("Content-Length: {}\r\n", end - start)));
        assert_eq!(got.len() - split, end - start);
        assert_eq!(&got[split..], &body[start..end]);
        for pos in (start..end).step_by(128) {
            let sent = requests.recv().unwrap();
            assert!(
                sent.contains(&format!("Range: bytes={pos}-{}\r\n", end - 1)),
                "{sent}"
            );
        }
    }
    relay.stop();
    until(|| relay.is_quiescent());
    thread.join().unwrap();
    drop((relay, sess, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn continuous_stream_joins_short_206_segments_when_head_is_unavailable() {
    use crate::stream::relay::BoundRelay;
    for (extra, total) in [("", "8"), ("Range: bytes=0-99\r\n", "8"), ("", "*")] {
        let (factory, grant, ledger) = factory();
        let mut responses = vec![
            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
        ];
        for (span, bytes) in [("0-3", "abcd"), ("4-7", "efgh")] {
            responses.push(format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes {span}/{total}\r\nConnection: close\r\n\r\n{bytes}"
            ).into_bytes());
        }
        if total == "*" {
            responses.push(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */8\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec());
        }
        let (url, requests, thread) = server(responses);
        let reader = factory.reader(&resource(&grant, &url), None).unwrap();
        let bound = BoundRelay::bind().unwrap();
        let sess = session(factory, bound.authority().unwrap());
        sess.commit(sess.prepare_reader(reader).unwrap()).unwrap();
        let relay = bound.start(sess.clone()).unwrap();
        let got = request(&sess.root_url().unwrap(), "GET", extra);
        let split = got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
        let header = std::str::from_utf8(&got[..split]).unwrap();
        if extra.is_empty() {
            assert!(header.starts_with("HTTP/1.1 200"), "{header}");
        } else {
            assert!(header.starts_with("HTTP/1.1 206"), "{header}");
            assert!(
                header.contains("Content-Range: bytes 0-7/8\r\n"),
                "{header}"
            );
        }
        if total == "*" {
            assert!(
                header.contains("Transfer-Encoding: chunked\r\n"),
                "{header}"
            );
            assert!(!header.contains("Content-Length:"));
            assert_eq!(&got[split..], b"4\r\nabcd\r\n4\r\nefgh\r\n0\r\n\r\n");
        } else {
            assert!(header.contains("Content-Length: 8\r\n"), "{header}");
            assert_eq!(&got[split..], b"abcdefgh");
        }
        assert!(requests.recv().unwrap().starts_with("HEAD "));
        assert!(requests.recv().unwrap().starts_with("GET "));
        assert!(requests.recv().unwrap().contains("Range: bytes=4-"));
        if total == "*" {
            assert!(requests.recv().unwrap().contains("Range: bytes=8-"));
        }
        relay.stop();
        until(|| relay.is_quiescent());
        thread.join().unwrap();
        drop((relay, sess, grant));
        assert_eq!(ledger.used(None, Resource::HostBytes), 0);
        assert_eq!(ledger.used(None, Resource::Http), 0);
    }
}

#[test]
fn continuous_stream_rejects_short_200_and_inconsistent_resumes() {
    let (factory, grant, ledger) = factory();
    let cancel = HttpCancel::default();
    let (url, requests, thread) = server(vec![
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n4\r\nabcd\r\n0\r\n\r\n".to_vec(),
    ]);
    let reader = factory.reader(&resource(&grant, &url), Some(8)).unwrap();
    assert_eq!(
        reader.open_stream(0, None, &cancel).err(),
        Some(ErrorCode::StaleHandle)
    );
    requests.recv().unwrap();
    thread.join().unwrap();
    drop(reader);

    // A broken response promised all 128 bytes. Its replacement must cover
    // exactly the missing suffix and must keep the original total.
    for (replacement, error) in [
        (partial(64, 128, &[2; 32], "a"), ErrorCode::RangeInvalid),
        (partial(64, 129, &[2; 64], "a"), ErrorCode::StaleHandle),
    ] {
        let mut broken = partial(0, 128, &[1; 128], "a");
        broken.truncate(broken.len() - 64);
        let (url, rx, th) = server(vec![broken, replacement]);
        let reader = factory.reader(&resource(&grant, &url), None).unwrap();
        let mut stream = reader.open_stream(0, None, &cancel).unwrap().unwrap();
        assert_eq!(stream.first, [1; 64]);
        assert_eq!(stream.rest.read_chunk(&mut [0; 64]), Err(error));
        rx.recv().unwrap();
        assert!(rx.recv().unwrap().contains("Range: bytes=64-127\r\n"));
        th.join().unwrap();
    }
    drop((factory, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn continuous_stream_transparently_resumes_after_mid_stream_upstream_drop() {
    use crate::stream::{prepare::probe_prefix, relay::BoundRelay};
    let (factory, grant, ledger) = factory();
    let total = 1usize << 20;
    let body: Vec<u8> = (0..total)
        .map(|i| ((i.wrapping_mul(37) ^ (i >> 8) ^ (i >> 16)) & 0xff) as u8)
        .collect();
    let cut = 256 << 10;
    let probe_resp = partial(0, total, &body[..4096], "edge-a");
    // Upstream claims full 1 MiB 206 response, then abruptly closes after 256 KiB.
    let mut truncated = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {total}\r\nContent-Range: bytes 0-{}/{total}\r\nETag: \"edge-a\"\r\nConnection: close\r\n\r\n",
        total - 1
    )
    .into_bytes();
    truncated.extend_from_slice(&body[..cut]);
    // Resumed upstream request serves exact remaining tail starting at `cut`.
    let resumed = partial(cut, total, &body[cut..], "edge-a");

    let (url, requests, thread) = server(vec![probe_resp, truncated, resumed]);
    let res = resource(&grant, &url);
    let reader: Arc<dyn Reader> = factory.reader(&res, None).unwrap();
    let prefix = probe_prefix(&reader, 4096, &HttpCancel::default()).unwrap();
    assert_eq!(prefix, &body[..4096]);
    assert!(requests.recv().unwrap().contains("Range: bytes=0-4095\r\n"));

    let bound = BoundRelay::bind().unwrap();
    let sess = session(factory, bound.authority().unwrap());
    sess.commit(sess.prepare_reader(reader).unwrap()).unwrap();
    let relay = bound.start(sess.clone()).unwrap();
    let root = sess.root_url().unwrap();

    // Client issues ONE single GET and receives ALL 1 MiB seamlessly despite upstream drop.
    let got = request(&root, "GET", "");
    let split = got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
    assert!(got.starts_with(b"HTTP/1.1 200"));
    assert_eq!(&got[split..], body.as_slice());

    let first_req = requests.recv().unwrap();
    assert!(first_req.contains(&format!("Range: bytes=0-{}\r\n", total - 1)));
    let resume_req = requests.recv().unwrap();
    assert!(resume_req.contains(&format!("Range: bytes={cut}-{}\r\n", total - 1)));

    relay.stop();
    until(|| relay.is_quiescent());
    thread.join().unwrap();
    drop((relay, sess, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn read_at_retries_if_range_fallback_on_412_and_same_length_200() {
    let (factory, grant, ledger) = factory();
    let total = 16usize;
    let body = b"0123456789abcdef";
    let (url, requests, thread) = server(vec![
        partial(0, total, &body[..4], "edge-a"),
        b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec(),
        partial(4, total, &body[4..8], "edge-b"),
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nETag: \"edge-c\"\r\nConnection: close\r\n\r\n"
        )
        .into_bytes(),
        partial(8, total, &body[8..12], "edge-c"),
        b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\nETag: \"changed\"\r\nConnection: close\r\n\r\n"
            .to_vec(),
    ]);
    let res = resource(&grant, &url);
    let reader = factory.reader(&res, None).unwrap();
    let cancel = HttpCancel::default();

    assert_eq!(reader.read_at(0, 4, &cancel).unwrap().blob.bytes, b"0123");
    assert!(!requests.recv().unwrap().contains("If-Range:"));

    // 412 fallback retries without If-Range and succeeds with edge-b ETag.
    assert_eq!(reader.read_at(4, 4, &cancel).unwrap().blob.bytes, b"4567");
    assert!(
        requests
            .recv()
            .unwrap()
            .contains("If-Range: \"edge-a\"\r\n")
    );
    assert!(!requests.recv().unwrap().contains("If-Range:"));

    // 200 OK with matching Content-Length retries without If-Range and succeeds with edge-c ETag.
    assert_eq!(reader.read_at(8, 4, &cancel).unwrap().blob.bytes, b"89ab");
    assert!(
        requests
            .recv()
            .unwrap()
            .contains("If-Range: \"edge-b\"\r\n")
    );
    assert!(!requests.recv().unwrap().contains("If-Range:"));

    // 200 OK with different Content-Length must still reject as StaleHandle.
    assert_eq!(
        reader.read_at(12, 4, &cancel).err(),
        Some(ErrorCode::StaleHandle)
    );
    assert!(
        requests
            .recv()
            .unwrap()
            .contains("If-Range: \"edge-c\"\r\n")
    );

    thread.join().unwrap();
    drop((reader, factory, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn verified_reader_ignores_per_edge_etag_changes_after_probe_prefix() {
    use crate::stream::prepare::probe_prefix;
    let (factory, grant, ledger) = factory();
    let total = 131_072usize;
    let body: Vec<u8> = (0..total).map(|n| ((n * 17 + 3) % 251) as u8).collect();
    let mut hash_bytes = Vec::with_capacity(64);
    hash_bytes
        .extend_from_slice(ring::digest::digest(&ring::digest::SHA256, &body[..65536]).as_ref());
    hash_bytes
        .extend_from_slice(ring::digest::digest(&ring::digest::SHA256, &body[65536..]).as_ref());
    let hashes = Arc::new(Blob::new(&ledger, "stream-tests", hash_bytes).unwrap());
    let identity = ByteIdentity {
        size: iris_api::v2::WireU64(total as u64),
        chunk_bytes: 65536,
        hashes: Id(1),
    };
    let mut no_etag_chunk1 = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: 65536\r\nContent-Range: bytes 65536-131071/{total}\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    no_etag_chunk1.extend_from_slice(&body[65536..]);

    let (url, requests, thread) = server(vec![
        partial(0, total, &body[..65536], "edge-a"),
        partial(65536, total, &body[65536..], "edge-b"),
        no_etag_chunk1,
    ]);
    let primary = resource(&grant, &url);
    let reader = factory
        .direct(&primary, &[], Some((&identity, hashes)))
        .unwrap();
    let cancel = HttpCancel::default();

    let prefix = probe_prefix(&reader, 4096, &cancel).unwrap();
    assert_eq!(prefix, &body[..4096]);
    assert!(!requests.recv().unwrap().contains("If-Range:"));

    // Second chunk returns a different ETag ("edge-b") — verified reader never
    // sends If-Range and never fails on edge ETag drift.
    let second = reader.read_at(65536, 128, &cancel).unwrap();
    assert_eq!(second.blob.bytes, &body[65536..65664]);
    assert!(!requests.recv().unwrap().contains("If-Range:"));

    // Third read returns no ETag at all and still succeeds.
    let third = reader.read_at(65536 + 1024, 64, &cancel).unwrap();
    assert_eq!(third.blob.bytes, &body[65536 + 1024..65536 + 1088]);
    assert!(!requests.recv().unwrap().contains("If-Range:"));

    thread.join().unwrap();
    drop((second, third, reader, factory, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn direct_reader_skips_redundant_probe_on_initial_head_and_seek() {
    use crate::stream::relay::BoundRelay;
    let (factory, grant, ledger) = factory();
    let total = 8192usize;
    let body: Vec<u8> = (0..total).map(|n| (n % 251) as u8).collect();
    let (url, requests, thread) = server(vec![
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nETag: \"direct\"\r\nConnection: close\r\n\r\n"
        )
        .into_bytes(),
        partial(4096, total, &body[4096..5120], "direct"),
    ]);
    let res = resource(&grant, &url);
    let reader: Arc<dyn Reader> = factory.reader(&res, None).unwrap();
    let bound = BoundRelay::bind().unwrap();
    let sess = session(factory, bound.authority().unwrap());
    sess.commit(sess.prepare_reader(reader).unwrap()).unwrap();
    let relay = bound.start(sess.clone()).unwrap();
    let root = sess.root_url().unwrap();

    let head = request(&root, "HEAD", "");
    assert!(head.starts_with(b"HTTP/1.1 200"));
    assert!(requests.recv().unwrap().starts_with("HEAD "));

    let seek = request(&root, "GET", "Range: bytes=4096-5119\r\n");
    let split = seek.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
    assert!(seek.starts_with(b"HTTP/1.1 206"));
    assert_eq!(&seek[split..], &body[4096..5120]);
    let seek_req = requests.recv().unwrap();
    assert!(
        seek_req.contains("Range: bytes=4096-5119\r\n"),
        "{seek_req}"
    );
    assert!(requests.try_recv().is_err(), "no extra 0-63 probe request");

    relay.stop();
    until(|| relay.is_quiescent());
    thread.join().unwrap();
    drop((relay, sess, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}

#[test]
fn open_continuous_and_resume_reject_ignored_if_range_etag_mutation() {
    let (factory, grant, ledger) = factory();
    let cancel = HttpCancel::default();

    // 1. Seek via open_stream(offset > 0) must fail closed when server ignores If-Range on 206.
    let (url1, rx1, th1) = server(vec![
        partial(0, 16, b"0123", "v1"),
        partial(4, 16, b"XXXX", "v2"),
    ]);
    let reader1 = factory.reader(&resource(&grant, &url1), None).unwrap();
    assert_eq!(reader1.read_at(0, 4, &cancel).unwrap().blob.bytes, b"0123");
    rx1.recv().unwrap();
    assert_eq!(
        reader1.open_stream(4, Some(4), &cancel).err(),
        Some(ErrorCode::StaleHandle)
    );
    assert!(rx1.recv().unwrap().contains("If-Range: \"v1\"\r\n"));
    th1.join().unwrap();
    drop(reader1);

    // 2. Mid-stream resume_upstream must fail closed when server ignores If-Range on 206.
    let total = 128usize << 10;
    let cut = 64usize << 10;
    let orig = vec![0x11u8; total];
    let mutated = vec![0x22u8; total];
    let mut truncated = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {total}\r\nContent-Range: bytes 0-{}/{total}\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
        total - 1
    )
    .into_bytes();
    truncated.extend_from_slice(&orig[..cut]);
    let (url2, rx2, th2) = server(vec![truncated, partial(cut, total, &mutated[cut..], "v2")]);
    let reader2 = factory.reader(&resource(&grant, &url2), None).unwrap();
    let mut opened = reader2.open_stream(0, None, &cancel).unwrap().unwrap();
    let mut buf = vec![0u8; 32 << 10];
    let mut err = None;
    loop {
        match opened.rest.read_chunk(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                err = Some(e);
                break;
            }
        }
    }
    assert_eq!(err, Some(ErrorCode::StaleHandle));
    rx2.recv().unwrap();
    assert!(rx2.recv().unwrap().contains("If-Range: \"v1\"\r\n"));
    th2.join().unwrap();
    drop((opened, reader2, factory, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn resume_upstream_updates_etag_after_cdn_412_fallback() {
    use crate::stream::relay::BoundRelay;

    let (factory, grant, ledger) = factory();
    let total = 192usize << 10;
    let cut1 = 64usize << 10;
    let cut2 = 128usize << 10;
    let body: Vec<u8> = (0..total).map(|i| ((i * 29 + 7) % 251) as u8).collect();

    let mut seg1 = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {total}\r\nContent-Range: bytes 0-{}/{total}\r\nETag: \"edge-a\"\r\nConnection: close\r\n\r\n",
        total - 1
    )
    .into_bytes();
    seg1.extend_from_slice(&body[..cut1]);

    let precond_412 =
        b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec();

    let mut seg2 = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {cut1}-{}/{total}\r\nETag: \"edge-b\"\r\nConnection: close\r\n\r\n",
        total - cut1,
        total - 1
    )
    .into_bytes();
    seg2.extend_from_slice(&body[cut1..cut2]);

    let seg3 = partial(cut2, total, &body[cut2..], "edge-b");

    let (url, requests, thread) = server(vec![seg1, precond_412, seg2, seg3]);
    let reader: Arc<dyn Reader> = factory
        .reader(&resource(&grant, &url), Some(total as u64))
        .unwrap();
    let bound = BoundRelay::bind().unwrap();
    let sess = session(factory, bound.authority().unwrap());
    sess.commit(sess.prepare_reader(reader).unwrap()).unwrap();
    let relay = bound.start(sess.clone()).unwrap();

    let got = request(&sess.root_url().unwrap(), "GET", "");
    let split = got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
    assert!(got.starts_with(b"HTTP/1.1 200"));
    assert_eq!(&got[split..], body.as_slice());

    assert!(!requests.recv().unwrap().contains("If-Range:"));
    assert!(
        requests
            .recv()
            .unwrap()
            .contains("If-Range: \"edge-a\"\r\n")
    );
    assert!(!requests.recv().unwrap().contains("If-Range:"));
    // Second resume must send updated "edge-b", not stale "edge-a".
    assert!(
        requests
            .recv()
            .unwrap()
            .contains("If-Range: \"edge-b\"\r\n")
    );

    relay.stop();
    until(|| relay.is_quiescent());
    thread.join().unwrap();
    drop((relay, sess, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn etagless_non_range_200_avoids_duplicate_gets_and_cdn_failover_clears_stale_etag() {
    let (factory, grant, ledger) = factory();
    let cancel = HttpCancel::default();

    // 1. ETag-less server ignoring Range with 200 OK:
    //    - offset == 0 succeeds in ONE GET (no duplicate retry),
    //    - offset > 0 fails with IoError (not StaleHandle) in ONE GET.
    let body = b"0123456789abcdef";
    let resp_200 = |payload: &[u8]| -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        )
        .into_bytes();
        out.extend_from_slice(payload);
        out
    };
    let (url1, rx1, th1) = server(vec![resp_200(body), resp_200(body), resp_200(body)]);
    let reader1 = factory.reader(&resource(&grant, &url1), None).unwrap();
    assert_eq!(reader1.read_at(0, 4, &cancel).unwrap().blob.bytes, b"0123");
    let req0 = rx1.recv().unwrap();
    assert!(req0.contains("Range: bytes=0-3\r\n"));
    assert!(!req0.contains("If-Range:"));
    assert_eq!(
        reader1.read_at(4, 4, &cancel).err(),
        Some(ErrorCode::IoError)
    );
    let req1 = rx1.recv().unwrap();
    assert!(req1.contains("Range: bytes=4-7\r\n"));
    assert!(!req1.contains("If-Range:"));
    assert_eq!(
        reader1.open_stream(4, Some(4), &cancel).err(),
        Some(ErrorCode::IoError)
    );
    let req2 = rx1.recv().unwrap();
    assert!(req2.contains("Range: bytes=4-7\r\n"));
    assert!(!req2.contains("If-Range:"));
    th1.join().unwrap();
    drop(reader1);

    // 2. CDN failover in read_at from ETag-bearing Edge A to ETag-less Edge B must clear
    //    the stale ETag so subsequent read_at(offset > 0) does not send If-Range: "edge-a".
    let mut no_etag_4_8 =
        b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 4-7/16\r\nConnection: close\r\n\r\n"
            .to_vec();
    no_etag_4_8.extend_from_slice(&body[4..8]);
    let mut no_etag_8_12 =
        b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 8-11/16\r\nConnection: close\r\n\r\n"
            .to_vec();
    no_etag_8_12.extend_from_slice(&body[8..12]);
    let (url2, rx2, th2) = server(vec![
        partial(0, 16, &body[..4], "edge-a"),
        b"HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec(),
        no_etag_4_8,
        no_etag_8_12,
    ]);
    let reader2 = factory.reader(&resource(&grant, &url2), None).unwrap();
    assert_eq!(reader2.read_at(0, 4, &cancel).unwrap().blob.bytes, b"0123");
    assert!(!rx2.recv().unwrap().contains("If-Range:"));

    assert_eq!(reader2.read_at(4, 4, &cancel).unwrap().blob.bytes, b"4567");
    assert!(rx2.recv().unwrap().contains("If-Range: \"edge-a\"\r\n"));
    assert!(!rx2.recv().unwrap().contains("If-Range:"));

    // Next read_at(8, 4) must send a single request with NO stale If-Range header.
    assert_eq!(reader2.read_at(8, 4, &cancel).unwrap().blob.bytes, b"89ab");
    let third_req = rx2.recv().unwrap();
    assert!(third_req.contains("Range: bytes=8-11\r\n"));
    assert!(
        !third_req.contains("If-Range:"),
        "stale ETag leaked after ETag-less failover: {third_req}"
    );
    th2.join().unwrap();
    drop((reader2, factory, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn prepare_handoff_reuses_probed_streams_without_second_fetch_and_probes_concurrently() {
    use crate::{pool::IoPool, stream::prepare::Preparation};
    use iris_api::{
        SourceEntryKind,
        v2::stream::{Attachment, StreamSource, StreamSpec},
    };
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    let (_, grant, ledger) = factory();
    let mut video_body = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2".to_vec();
    video_body.extend((0..96 * 1024).map(|i| (i % 251) as u8));
    let mut audio_body = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom".to_vec();
    audio_body.extend((0..72 * 1024).map(|i| ((i * 7) % 241) as u8));

    // A 2-party barrier inside the two mock HTTP servers guarantees that primary
    // video probe and default audio probe actually execute concurrently on IoPool
    // (if they ran serially, both servers would deadlock on the barrier).
    let barrier = Arc::new(Barrier::new(2));
    let spawn_single_shot = |payload: Vec<u8>, bar: Arc<Barrier>| {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/media", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let th = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                sock.read_exact(&mut b).unwrap();
                req.push(b[0]);
            }
            // Wait until both video and audio requests have arrived simultaneously.
            bar.wait();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            sock.write_all(header.as_bytes()).unwrap();
            sock.write_all(&payload).unwrap();
        });
        (url, hits, th)
    };

    let (v_url, v_hits, v_th) = spawn_single_shot(video_body.clone(), barrier.clone());
    let (a_url, a_hits, a_th) = spawn_single_shot(audio_body.clone(), barrier);

    let spec = StreamSpec {
        source_id: Some("recommend".into()),
        entry_id: Some("BV1fast".into()),
        title: Some("Handoff".into()),
        kind: Some(SourceEntryKind::Video),
        is_live: false,
        source: StreamSource::DirectHttp {
            primary: resource(&grant, &v_url),
            fallback_urls: Vec::new(),
            identity: None,
        },
        variants: Vec::new(),
        active_variant: None,
        audio_tracks: vec![Attachment {
            id: "a0".into(),
            label: "AAC".into(),
            lang: None,
            resource: resource(&grant, &a_url),
            default: true,
        }],
        subtitles: Vec::new(),
    };

    let io = IoPool::new().unwrap();
    let playback = Preparation {
        network: grant.clone(),
        ledger: ledger.clone(),
        generation: Generation::default(),
        guest: None,
        io: Some(io),
    }
    .prepare(
        &spec,
        &std::collections::BTreeMap::new(),
        &HttpCancel::default(),
    )
    .unwrap();

    // Relay GET on primary video & default audio must reuse the stashed live
    // streams without issuing any second upstream HTTP request.
    let v_got = request(&playback.url, "GET", "");
    let v_split = v_got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
    assert!(v_got.starts_with(b"HTTP/1.1 200"));
    assert_eq!(&v_got[v_split..], video_body.as_slice());

    let a_got = request(&playback.attachments[0].url, "GET", "");
    let a_split = a_got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
    assert!(a_got.starts_with(b"HTTP/1.1 200"));
    assert_eq!(&a_got[a_split..], audio_body.as_slice());

    assert_eq!(v_hits.load(Ordering::SeqCst), 1);
    assert_eq!(a_hits.load(Ordering::SeqCst), 1);

    playback.relay.stop();
    until(|| playback.relay.is_quiescent());
    v_th.join().unwrap();
    a_th.join().unwrap();
    drop((playback, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn probe_and_stash_falls_back_to_bounded_range_and_remembers_strict_origin() {
    use crate::stream::prepare::ADAPTIVE_PROBE_LIMIT;
    let (factory, grant, ledger) = factory();
    let body = b"\x00\x00\x00\x18ftypisom0123456789abcdef";
    let (url, rx, th) = server(vec![
        // 1. Strict CDN rejects open-ended `Range: bytes=0-` with 403.
        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        // 2. Bounded `Range: bytes=0-4095` succeeds with 206.
        partial(0, body.len(), body, "strict-1"),
        // 3. Second reader on the same origin goes straight to bounded `Range: bytes=0-4095`.
        partial(0, body.len(), body, "strict-1"),
    ]);
    let res = resource(&grant, &url);
    let cancel = HttpCancel::default();

    let r1 = factory.reader(&res, None).unwrap();
    let p1 = r1.probe_and_stash(ADAPTIVE_PROBE_LIMIT, &cancel).unwrap();
    assert_eq!(p1.prefix, body);
    assert!(p1.eof);
    assert!(rx.recv().unwrap().contains("Range: bytes=0-\r\n"));
    assert!(rx.recv().unwrap().contains("Range: bytes=0-4095\r\n"));

    let r2 = factory.reader(&res, None).unwrap();
    let p2 = r2.probe_and_stash(ADAPTIVE_PROBE_LIMIT, &cancel).unwrap();
    assert_eq!(p2.prefix, body);
    assert!(p2.eof);
    // Origin was remembered: zero 403 probe on the second stream.
    assert!(rx.recv().unwrap().contains("Range: bytes=0-4095\r\n"));

    th.join().unwrap();
    drop((r1, r2, factory, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn primary_failure_cancels_hanging_non_default_audio_and_subtitle_attachments() {
    use crate::{pool::IoPool, stream::prepare::Preparation};
    use iris_api::{
        SourceEntryKind,
        v2::stream::{Attachment, StreamSource, StreamSpec},
    };
    use std::time::{Duration, Instant};

    let (_, grant, ledger) = factory();
    let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();

    let spawn_hanging = |label: &'static str, tx: std::sync::mpsc::Sender<&'static str>| {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/{label}", listener.local_addr().unwrap());
        let th = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                if sock.read_exact(&mut b).is_err() {
                    return;
                }
                req.push(b[0]);
            }
            let _ = tx.send(label);
            // Stall response headers until the cancelled client closes the socket.
            let mut drain = [0u8; 16];
            let _ = sock.read(&mut drain);
        });
        (url, th)
    };

    let (default_audio_url, a0_th) = spawn_hanging("a0", arrived_tx.clone());
    let (extra_audio_url, a1_th) = spawn_hanging("a1", arrived_tx.clone());
    let (sub_url, sub_th) = spawn_hanging("sub", arrived_tx);

    // Primary waits briefly until all 3 attachments are in-flight, then fails immediately.
    let primary_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let primary_url = format!("http://{}/primary", primary_listener.local_addr().unwrap());
    let primary_th = std::thread::spawn(move || {
        let (mut sock, _) = primary_listener.accept().unwrap();
        let mut req = Vec::new();
        let mut b = [0u8; 1];
        while !req.ends_with(b"\r\n\r\n") {
            sock.read_exact(&mut b).unwrap();
            req.push(b[0]);
        }
        for _ in 0..3 {
            let _ = arrived_rx.recv_timeout(Duration::from_secs(2));
        }
        sock.write_all(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    });

    let spec = StreamSpec {
        source_id: Some("test".into()),
        entry_id: Some("cancel-fast".into()),
        title: Some("Cancel Fast".into()),
        kind: Some(SourceEntryKind::Video),
        is_live: false,
        source: StreamSource::DirectHttp {
            primary: resource(&grant, &primary_url),
            fallback_urls: Vec::new(),
            identity: None,
        },
        variants: Vec::new(),
        active_variant: None,
        audio_tracks: vec![
            Attachment {
                id: "a0".into(),
                label: "Default".into(),
                lang: None,
                resource: resource(&grant, &default_audio_url),
                default: true,
            },
            Attachment {
                id: "a1".into(),
                label: "Commentary".into(),
                lang: None,
                resource: resource(&grant, &extra_audio_url),
                default: false,
            },
        ],
        subtitles: vec![Attachment {
            id: "s0".into(),
            label: "EN".into(),
            lang: Some("en".into()),
            resource: resource(&grant, &sub_url),
            default: false,
        }],
    };

    let io = IoPool::new().unwrap();
    let started = Instant::now();
    let res = Preparation {
        network: grant.clone(),
        ledger: ledger.clone(),
        generation: Generation::default(),
        guest: None,
        io: Some(io),
    }
    .prepare(
        &spec,
        &std::collections::BTreeMap::new(),
        &HttpCancel::default(),
    );
    let elapsed = started.elapsed();

    assert!(res.is_err(), "primary 500 must fail preparation");
    assert!(
        elapsed < Duration::from_secs(3),
        "primary failure should cancel non-default audio and subtitle probes immediately, took {elapsed:?}"
    );

    primary_th.join().unwrap();
    a0_th.join().unwrap();
    a1_th.join().unwrap();
    sub_th.join().unwrap();
    drop(grant);
    // A pool job reports its result before it drops its own references, so the last
    // release can land just after `prepare` returns.
    until(|| ledger.used(None, Resource::HostBytes) == 0 && ledger.used(None, Resource::Http) == 0);
}

#[test]
fn webdav_302_cross_origin_redirect_supports_probe_range_seek_subtitles_and_origin_revocation() {
    use crate::stream::prepare::Preparation;
    use iris_api::{
        SourceEntryKind,
        v2::stream::{Attachment, StreamSource, StreamSpec},
    };

    let (_, grant, ledger) = factory();
    let total = 16usize * 1024;
    let mut video_body = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2".to_vec();
    video_body.extend((video_body.len()..total).map(|i| ((i * 19 + 5) % 251) as u8));
    let sub_body = b"1\r\n00:00:01,000 --> 00:00:03,000\r\nHello from redirected WebDAV!\r\n";

    // Mock CDN server serving both redirected video ranges and redirected subtitle file.
    let cdn_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let cdn_addr = cdn_listener.local_addr().unwrap();
    let cdn_video_url = format!("http://{cdn_addr}/ipfs/movie.mp4");
    let cdn_sub_url = format!("http://{cdn_addr}/ipfs/movie.srt");
    let (cdn_req_tx, cdn_req_rx) = std::sync::mpsc::channel();
    let video_for_cdn = video_body.clone();
    let cdn_th = std::thread::spawn(move || {
        // Expect 3 CDN requests:
        // 1. Initial probe_and_stash GET (Range: bytes=0-)
        // 2. Subtitle attachment GET (no Range)
        // 3. Seek Range GET (Range: bytes=8192-12287)
        for _ in 0..3 {
            let (mut sock, _) = cdn_listener.accept().unwrap();
            let req = headers(&mut sock);
            cdn_req_tx.send(req.clone()).unwrap();
            if req.starts_with("GET /ipfs/movie.srt ") {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    sub_body.len()
                );
                sock.write_all(head.as_bytes()).unwrap();
                sock.write_all(sub_body).unwrap();
            } else if req.contains("Range: bytes=8192-12287\r\n") {
                sock.write_all(&partial(
                    8192,
                    video_for_cdn.len(),
                    &video_for_cdn[8192..12288],
                    "cid-v1",
                ))
                .unwrap();
            } else {
                sock.write_all(&partial(0, video_for_cdn.len(), &video_for_cdn, "cid-v1"))
                    .unwrap();
            }
        }
    });

    // Confirmed WebDAV origin server that always 302-redirects file GETs to the CDN.
    let dav_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dav_addr = dav_listener.local_addr().unwrap();
    let dav_video_url = format!("http://{dav_addr}/dav/movie.mp4");
    let dav_sub_url = format!("http://{dav_addr}/dav/movie.srt");
    let (dav_req_tx, dav_req_rx) = std::sync::mpsc::channel();
    let cdn_video_loc = cdn_video_url.clone();
    let cdn_sub_loc = cdn_sub_url.clone();
    let dav_th = std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut sock, _) = dav_listener.accept().unwrap();
            let req = headers(&mut sock);
            dav_req_tx.send(req.clone()).unwrap();
            let loc = if req.starts_with("GET /dav/movie.srt ") {
                &cdn_sub_loc
            } else {
                &cdn_video_loc
            };
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).unwrap();
        }
    });

    let origin_id = grant
        .confirm_origin(
            &dav_video_url,
            TransportKind::Http,
            &["127.0.0.1".parse().unwrap()],
        )
        .unwrap();
    grant.confirm_insecure_auth(origin_id).unwrap();
    grant.allow_test_redirect_target(&cdn_video_url);

    let auth_headers = vec![
        ("Authorization".into(), "Basic dXNlcjpwYXNz".into()),
        ("Cookie".into(), "webdav_session=secret".into()),
    ];
    let spec = StreamSpec {
        source_id: Some("webdav".into()),
        entry_id: Some("/movie.mp4".into()),
        title: Some("Redirected Movie".into()),
        kind: Some(SourceEntryKind::Video),
        is_live: false,
        source: StreamSource::DirectHttp {
            primary: RemoteResource {
                url: dav_video_url.clone(),
                headers: auth_headers.clone(),
                origin_grant: Some(origin_id),
            },
            fallback_urls: Vec::new(),
            identity: None,
        },
        variants: Vec::new(),
        active_variant: None,
        audio_tracks: Vec::new(),
        subtitles: vec![Attachment {
            id: "sub0".into(),
            label: "movie.srt".into(),
            lang: None,
            resource: RemoteResource {
                url: dav_sub_url,
                headers: auth_headers,
                origin_grant: Some(origin_id),
            },
            default: true,
        }],
    };

    let playback = Preparation {
        network: grant.clone(),
        ledger: ledger.clone(),
        generation: Generation::default(),
        guest: None,
        io: None,
    }
    .prepare(
        &spec,
        &std::collections::BTreeMap::new(),
        &HttpCancel::default(),
    )
    .unwrap();

    // 1. Subtitle attachment fetched through 302 redirect is attached and readable.
    assert_eq!(playback.attachments.len(), 1);
    let sub_got = request(&playback.attachments[0].url, "GET", "");
    let sub_split = sub_got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
    assert!(sub_got.starts_with(b"HTTP/1.1 200"));
    assert_eq!(&sub_got[sub_split..], sub_body);

    // 2. Initial playback GET serves full redirected video from stashed stream.
    let initial = request(&playback.url, "GET", "");
    let split = initial.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
    assert!(initial.starts_with(b"HTTP/1.1 200"));
    assert_eq!(&initial[split..], video_body.as_slice());

    // 3. Subsequent Range seek through relay follows 302 redirect and serves exact slice.
    let seek = request(&playback.url, "GET", "Range: bytes=8192-12287\r\n");
    let seek_split = seek.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
    assert!(seek.starts_with(b"HTTP/1.1 206"));
    assert_eq!(&seek[seek_split..], &video_body[8192..12288]);

    // Verify credentials reached the confirmed WebDAV origin, NEVER the redirected CDN.
    for _ in 0..3 {
        let dav_req = dav_req_rx.recv().unwrap();
        assert!(dav_req.contains("Authorization: Basic dXNlcjpwYXNz\r\n"));
        assert!(dav_req.contains("Cookie: webdav_session=secret\r\n"));
        let cdn_req = cdn_req_rx.recv().unwrap();
        assert!(
            !cdn_req.to_ascii_lowercase().contains("authorization:"),
            "Authorization leaked to CDN: {cdn_req}"
        );
        assert!(
            !cdn_req.to_ascii_lowercase().contains("cookie:"),
            "Cookie leaked to CDN: {cdn_req}"
        );
    }

    // 4. Revoking the confirmed WebDAV origin immediately denies subsequent seeks on the stream.
    grant.revoke_origin(origin_id).unwrap();
    let after_revoke = request(&playback.url, "GET", "Range: bytes=0-63\r\n");
    assert!(
        after_revoke.starts_with(b"HTTP/1.1 403"),
        "expected 403 after origin revocation, got: {:?}",
        String::from_utf8_lossy(&after_revoke)
    );

    playback.relay.stop();
    until(|| playback.relay.is_quiescent());
    dav_th.join().unwrap();
    cdn_th.join().unwrap();
    drop((playback, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn remote_reader_scopes_redirect_origins_per_single_http_request() {
    use crate::network::{TransportKind, normalize_url};

    let (factory, grant, ledger) = factory();
    let (cdn_url, cdn_rx, cdn_th) = server(vec![partial(0, 8, b"abcd", "cdn-1")]);
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nLocation: {cdn_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    let (dav_url, dav_rx, dav_th) = server(vec![redirect]);

    grant.allow_test_redirect_target(&cdn_url);
    let reader = factory.reader(&resource(&grant, &dav_url), None).unwrap();
    let read = reader.read_at(0, 4, &HttpCancel::default()).unwrap();
    assert_eq!(read.blob.bytes, b"abcd");
    drop(read);

    // Redirect authorization from `open_range` must stay scoped to that single HTTP
    // request and never accumulate on `RemoteTarget`'s long-lived `RequestGrant`.
    let parsed_cdn = normalize_url(&cdn_url, TransportKind::Http).unwrap();
    assert_eq!(
        reader.request_grant().check_url(&parsed_cdn),
        Err(ErrorCode::Denied)
    );

    dav_rx.recv().unwrap();
    cdn_rx.recv().unwrap();
    dav_th.join().unwrap();
    cdn_th.join().unwrap();
    drop((reader, factory, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn chunked_200_eof_inside_bounded_range_probe_reports_actual_content_length() {
    use crate::stream::relay::BoundRelay;

    let (factory, grant, ledger) = factory();
    let payload = b"0123456789abcdef0123456789abcd"; // 30 bytes
    assert_eq!(payload.len(), 30);
    let chunked_200 = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        payload.len(),
        std::str::from_utf8(payload).unwrap(),
    )
    .into_bytes();
    // 1) HEAD returns 405 so relay sees size == None.
    // 2) GET with Range: bytes=0-99 gets chunked 200 OK with only 30 bytes before EOF.
    let (url, rx, th) = server(vec![
        b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec(),
        chunked_200,
    ]);

    let reader: Arc<dyn Reader> = factory.reader(&resource(&grant, &url), None).unwrap();
    let bound = BoundRelay::bind().unwrap();
    let sess = session(factory, bound.authority().unwrap());
    sess.commit(sess.prepare_reader(reader).unwrap()).unwrap();
    let relay = bound.start(sess.clone()).unwrap();
    let root = sess.root_url().unwrap();

    let got = request(&root, "GET", "Range: bytes=0-99\r\n");
    let split = got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
    let head = std::str::from_utf8(&got[..split]).unwrap();
    assert!(
        head.starts_with("HTTP/1.1 206 Partial Content\r\n"),
        "{head}"
    );
    assert!(head.contains("Content-Length: 30\r\n"), "{head}");
    assert!(head.contains("Content-Range: bytes 0-29/30\r\n"), "{head}");
    assert_eq!(&got[split..], payload);

    assert!(rx.recv().unwrap().starts_with("HEAD "));
    assert!(rx.recv().unwrap().contains("Range: bytes=0-99\r\n"));
    relay.stop();
    until(|| relay.is_quiescent());
    th.join().unwrap();
    drop((relay, sess, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::Http), 0);
}

#[test]
fn hls_preparation_reuses_only_complete_probes_and_resolves_after_redirects() {
    use crate::stream::prepare::Preparation;
    use iris_api::{
        SourceEntryKind,
        v2::stream::{StreamSource, StreamSpec},
    };
    let body = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\npart.ts\n#EXT-X-ENDLIST\n";
    let redirect = b"HTTP/1.1 302 Found\r\nLocation: /video/live.m3u8\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    for complete in [true, false] {
        let (_, grant, ledger) = factory();
        let mut responses = vec![redirect.to_vec()];
        let bytes = if complete {
            body.as_bytes()
        } else {
            &body.as_bytes()[..32]
        };
        responses.push(partial(0, body.len(), bytes, "playlist"));
        if !complete {
            responses.push(redirect.to_vec());
            responses.push(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .into_bytes(),
            );
        }
        responses.push(
            b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nsegment".to_vec(),
        );
        let (url, rx, worker) = server(responses);
        let spec = StreamSpec {
            source_id: None,
            entry_id: None,
            title: None,
            kind: Some(SourceEntryKind::Video),
            is_live: false,
            source: StreamSource::DirectHttp {
                primary: resource(&grant, &url),
                fallback_urls: vec![],
                identity: None,
            },
            variants: vec![],
            active_variant: None,
            audio_tracks: vec![],
            subtitles: vec![],
        };
        let playback = Preparation {
            network: grant,
            ledger,
            generation: Generation::default(),
            guest: None,
            io: None,
        }
        .prepare(
            &spec,
            &std::collections::BTreeMap::new(),
            &HttpCancel::default(),
        )
        .unwrap();
        let playlist = String::from_utf8(request(&playback.url, "GET", "")).unwrap();
        let part = playlist.lines().find(|l| l.starts_with("http://")).unwrap();
        assert!(request(part, "GET", "").ends_with(b"segment"));
        worker.join().unwrap();
        let requests: Vec<_> = rx.into_iter().collect();
        assert_eq!(requests.len(), if complete { 3 } else { 5 });
        assert!(requests[1].contains("Range: bytes=0-\r\n"));
        assert!(requests.last().unwrap().starts_with("GET /video/part.ts "));
        playback.relay.stop();
    }
}

#[test]
fn webdav_lan_quirky_identical_duplicate_headers_and_head_fallbacks_stream_cleanly() {
    use crate::stream::{
        prepare::{ADAPTIVE_PROBE_LIMIT, PHOTO_PROBE_LIMIT, probe_prefix_eof},
        relay::BoundRelay,
    };

    // 1. Video probe_and_stash & photo probe_prefix_eof succeed when a quirky LAN
    //    WebDAV server emits OWS-padded byte-identical duplicate Content-Length,
    //    Content-Range, ETag, and Content-Encoding: identity headers.
    let (factory_a, grant_a, ledger_a) = factory();
    let payload = b"\x00\x00\x00\x18ftypisom0123456789abcdef";
    let mut quirky_206 = format!(
        "HTTP/1.1 206 Partial Content\r\n\
         Content-Length:  {}\t\r\n\
         Content-Length: {}\r\n\
         Content-Range: bytes 0-{}/{} \r\n\
         Content-Range: bytes 0-{}/{}\r\n\
         ETag: \"dav-v1\" \r\n\
         ETag: \"dav-v1\"\r\n\
         Content-Encoding: identity \r\n\
         Content-Encoding: identity\r\n\
         Connection: close\r\n\r\n",
        payload.len(),
        payload.len(),
        payload.len() - 1,
        payload.len(),
        payload.len() - 1,
        payload.len(),
    )
    .into_bytes();
    quirky_206.extend_from_slice(payload);
    let (url, rx, th) = server(vec![quirky_206.clone(), quirky_206]);
    let res = resource(&grant_a, &url);
    let cancel = HttpCancel::default();

    let video_reader = factory_a.reader(&res, None).unwrap();
    let video_probe = video_reader
        .probe_and_stash(ADAPTIVE_PROBE_LIMIT, &cancel)
        .unwrap();
    assert_eq!(video_probe.prefix, payload);
    assert!(video_probe.eof);

    let photo_reader: Arc<dyn Reader> = factory_a.reader(&res, None).unwrap();
    let photo_probe = probe_prefix_eof(&photo_reader, PHOTO_PROBE_LIMIT, &cancel).unwrap();
    assert_eq!(photo_probe.prefix, payload);
    assert!(photo_probe.eof);

    rx.recv().unwrap();
    rx.recv().unwrap();
    th.join().unwrap();
    drop((video_reader, photo_reader, factory_a, grant_a));
    assert_eq!(ledger_a.used(None, Resource::HostBytes), 0);

    // 2. RemoteReader::size() gracefully falls back to GET when HEAD returns 400
    //    or returns 200 with Transfer-Encoding: chunked + synthetic Content-Length: 0.
    for head_resp in [
        b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 0\r\n\r\n".to_vec(),
    ] {
        let (factory_b, grant_b, ledger_b) = factory();
        let body = b"abcdefgh";
        let mut get_200 = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        get_200.extend_from_slice(body);
        let (url, rx, th) = server(vec![head_resp, get_200]);
        let reader: Arc<dyn Reader> = factory_b.reader(&resource(&grant_b, &url), None).unwrap();
        let bound = BoundRelay::bind().unwrap();
        let sess = session(factory_b, bound.authority().unwrap());
        sess.commit(sess.prepare_reader(reader).unwrap()).unwrap();
        let relay = bound.start(sess.clone()).unwrap();

        let got = request(&sess.root_url().unwrap(), "GET", "");
        let split = got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
        let head = std::str::from_utf8(&got[..split]).unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(head.contains("Content-Length: 8\r\n"), "{head}");
        assert_eq!(&got[split..], body);

        assert!(rx.recv().unwrap().starts_with("HEAD "));
        assert!(rx.recv().unwrap().starts_with("GET "));
        relay.stop();
        until(|| relay.is_quiescent());
        th.join().unwrap();
        drop((relay, sess, grant_b));
        assert_eq!(ledger_b.used(None, Resource::HostBytes), 0);
        assert_eq!(ledger_b.used(None, Resource::Http), 0);
    }

    // 3. Conflicting duplicate ETag / Content-Range / Content-Length or GET TE+CL
    //    MUST remain strictly rejected with InvalidArgument.
    let conflicts = vec![
        b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 0-3/8\r\nETag: \"a\"\r\nETag: \"b\"\r\nConnection: close\r\n\r\nabcd".to_vec(),
        b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 0-3/8\r\nContent-Range: bytes 0-3/9\r\nConnection: close\r\n\r\nabcd".to_vec(),
        b"HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Length: 5\r\nContent-Range: bytes 0-3/8\r\nConnection: close\r\n\r\nabcd".to_vec(),
        b"HTTP/1.1 206 Partial Content\r\nTransfer-Encoding: chunked\r\nContent-Length: 4\r\nContent-Range: bytes 0-3/8\r\nConnection: close\r\n\r\n4\r\nabcd\r\n0\r\n\r\n".to_vec(),
    ];
    let (factory_c, grant_c, ledger_c) = factory();
    let (url, rx, th) = server(conflicts);
    for _ in 0..4 {
        let reader = factory_c.reader(&resource(&grant_c, &url), None).unwrap();
        assert_eq!(
            reader.read_at(0, 4, &HttpCancel::default()).err(),
            Some(ErrorCode::InvalidArgument)
        );
        rx.recv().unwrap();
    }
    th.join().unwrap();
    drop((factory_c, grant_c));
    assert_eq!(ledger_c.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger_c.used(None, Resource::Http), 0);
}

#[test]
fn fetched_bytes_right_sizes_host_bytes_reservation_to_payload() {
    let (factory, grant, ledger) = factory();
    let srt = "1\n00:00:00,000 --> 00:00:02,000\nRight-sized subtitle memory\n".repeat(32);
    let mut resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        srt.len()
    )
    .into_bytes();
    resp.extend_from_slice(srt.as_bytes());
    let (url, rx, th) = server(vec![resp]);
    let res = resource(&grant, &url);
    let baseline = ledger.used(None, Resource::HostBytes);

    // Fetch with a 10 MiB limit (previously retained 20.06 MiB for a ~2 KB payload!).
    let fetched = factory
        .fetch_bytes(&res, &HttpCancel::default(), 10 << 20)
        .unwrap();
    let delta = ledger
        .used(None, Resource::HostBytes)
        .saturating_sub(baseline);
    assert!(
        delta <= (srt.len() as u64) + 1024 && delta < 16_384,
        "FetchedBytes must shrink reservation to actual payload ({} bytes), got {delta}",
        srt.len()
    );
    let raw = fetched.into_bytes();
    assert_eq!(raw, srt.as_bytes());
    assert_eq!(
        ledger.used(None, Resource::HostBytes),
        baseline,
        "into_bytes() must release FetchedBytes reservation immediately without cloning"
    );

    rx.recv().unwrap();
    th.join().unwrap();
    drop((factory, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}

#[test]
fn bounded_range_against_chunked_200_upstream_never_truncates_content_length() {
    use crate::stream::relay::BoundRelay;

    fn chunked_200(chunks: &[&[u8]]) -> Vec<u8> {
        let mut out =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        for chunk in chunks {
            out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            out.extend_from_slice(chunk);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"0\r\n\r\n");
        out
    }

    // Case 1: Small bounded probe `Range: bytes=0-4095` against a 500-byte multi-chunk `200 OK`
    //         without Content-Length discovers exact EOF (500 < 4096) and frames exact `206` (500 bytes).
    {
        let (factory, grant, ledger) = factory();
        let part1 = vec![b'A'; 200];
        let part2 = vec![b'B'; 300];
        let head_405 =
            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec();
        let (url, rx, th) = server(vec![head_405, chunked_200(&[&part1, &part2])]);
        let reader: Arc<dyn Reader> = factory.reader(&resource(&grant, &url), None).unwrap();
        let bound = BoundRelay::bind().unwrap();
        let sess = session(factory, bound.authority().unwrap());
        sess.commit(sess.prepare_reader(reader).unwrap()).unwrap();
        let relay = bound.start(sess.clone()).unwrap();

        let got = request(&sess.root_url().unwrap(), "GET", "Range: bytes=0-4095\r\n");
        let split = got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
        let head = std::str::from_utf8(&got[..split]).unwrap();
        assert!(head.starts_with("HTTP/1.1 206"), "{head}");
        assert!(head.contains("Content-Length: 500\r\n"), "{head}");
        assert!(
            head.contains("Content-Range: bytes 0-499/500\r\n"),
            "{head}"
        );
        assert_eq!(got[split..].len(), 500);
        assert_eq!(&got[split..split + 200], part1.as_slice());
        assert_eq!(&got[split + 200..], part2.as_slice());

        assert!(rx.recv().unwrap().starts_with("HEAD "));
        assert!(rx.recv().unwrap().starts_with("GET "));
        relay.stop();
        until(|| relay.is_quiescent());
        th.join().unwrap();
        drop((relay, sess, grant));
        assert_eq!(ledger.used(None, Resource::HostBytes), 0);
        assert_eq!(ledger.used(None, Resource::Http), 0);
    }

    // Case 2: Large bounded `Range: bytes=0-1048575` (1 MiB) against a 100 KiB chunked `200 OK`
    //         without Content-Length must downgrade to chunked `200 OK` instead of committing
    //         `Content-Length: 1048576` and aborting mid-body at 100 KiB!
    {
        let (factory, grant, ledger) = factory();
        let c1 = vec![0x11u8; 40 << 10];
        let c2 = vec![0x22u8; 40 << 10];
        let c3 = vec![0x33u8; 20 << 10];
        let head_405 =
            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec();
        let (url, rx, th) = server(vec![head_405, chunked_200(&[&c1, &c2, &c3])]);
        let reader: Arc<dyn Reader> = factory.reader(&resource(&grant, &url), None).unwrap();
        let bound = BoundRelay::bind().unwrap();
        let sess = session(factory, bound.authority().unwrap());
        sess.commit(sess.prepare_reader(reader).unwrap()).unwrap();
        let relay = bound.start(sess.clone()).unwrap();

        let got = request(
            &sess.root_url().unwrap(),
            "GET",
            "Range: bytes=0-1048575\r\n",
        );
        let split = got.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
        let head = std::str::from_utf8(&got[..split]).unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains("transfer-encoding: chunked\r\n"),
            "{head}"
        );
        assert!(!head.contains("Content-Length:"), "{head}");
        assert!(got[split..].ends_with(b"0\r\n\r\n"));

        // Decode chunked body and confirm exact 100 KiB payload arrived intact.
        let mut decoded = Vec::new();
        let mut rest = &got[split..];
        loop {
            let crlf = rest.windows(2).position(|w| w == b"\r\n").unwrap();
            let len =
                usize::from_str_radix(std::str::from_utf8(&rest[..crlf]).unwrap(), 16).unwrap();
            rest = &rest[crlf + 2..];
            if len == 0 {
                assert_eq!(rest, b"\r\n");
                break;
            }
            decoded.extend_from_slice(&rest[..len]);
            assert_eq!(&rest[len..len + 2], b"\r\n");
            rest = &rest[len + 2..];
        }
        assert_eq!(decoded.len(), 100 << 10);
        assert_eq!(&decoded[..40 << 10], c1.as_slice());
        assert_eq!(&decoded[40 << 10..80 << 10], c2.as_slice());
        assert_eq!(&decoded[80 << 10..], c3.as_slice());

        assert!(rx.recv().unwrap().starts_with("HEAD "));
        assert!(rx.recv().unwrap().starts_with("GET "));
        relay.stop();
        until(|| relay.is_quiescent());
        th.join().unwrap();
        drop((relay, sess, grant));
        assert_eq!(ledger.used(None, Resource::HostBytes), 0);
        assert_eq!(ledger.used(None, Resource::Http), 0);
    }
}
