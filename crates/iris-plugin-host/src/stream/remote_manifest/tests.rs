use super::super::tests::{factory, resource, server};
use super::*;
use crate::ledger::Resource;
fn response(text: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    )
    .into_bytes()
}
fn render(converted: &Converted) -> Result<manifest::Manifest, ErrorCode> {
    manifest::compile_with_init_keys(
        converted.format,
        &converted.bytes,
        Some(&converted.init_keys),
        &|id, _| Ok(format!("http://127.0.0.1:50123/token/{id}")),
    )
}
#[test]
fn remote_hls_resolves_audio_groups_keys_relative_signed_urls_and_emits_only_local_references() {
    let (factory, grant, ledger) = factory();
    let master = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"main\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,AUTOSELECT=YES,URI=\"a1.m3u8\"\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"main\",NAME=\"Chinese\",LANGUAGE=\"zh\",DEFAULT=NO,AUTOSELECT=YES,URI=\"a2.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=8000000,RESOLUTION=3840x2160,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"main\"\nv.m3u8\n";
    let media = |segment: &str| {
        format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-KEY:METHOD=AES-128,URI=\"key?id=x&sig=y\",IV=0x00000000000000000000000000000001\n#EXTINF:2,\n{segment}\n#EXT-X-ENDLIST\n"
        )
    };
    let (url, rx, thread) = server(vec![
        response(master),
        response(&media("a1.ts")),
        response(&media("a2.ts")),
        response(&media("video.ts")),
    ]);
    let converted = convert(&factory, &resource(&grant, &url), &HttpCancel::default()).unwrap();
    assert!(!converted.live);
    let input: VirtualHls =
        iris_core::bounded_json::decode_exact(&converted.bytes, manifest::INPUT_LIMIT).unwrap();
    assert_eq!(input.tracks.len(), 3);
    assert_eq!(input.resources.len(), 4);
    let audio: Vec<_> = input
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio)
        .collect();
    assert_eq!(audio[0].group, audio[1].group);
    assert!(audio[0].default);
    assert!(!audio[1].default);
    assert_eq!(input.variants[0].audio, audio[0].group);
    let output = render(&converted).unwrap();
    assert_eq!(output.documents.len(), 4);
    for doc in output.documents {
        let text = std::str::from_utf8(&doc.bytes).unwrap();
        assert!(!text.contains("sig=y"));
        assert!(!text.contains("video.ts"));
        assert!(text.contains("http://127.0.0.1:50123/token/"));
    }
    let requests: Vec<_> = (0..4).map(|_| rx.recv().unwrap()).collect();
    assert!(requests[1].starts_with("GET /a1.m3u8 "));
    assert!(requests[3].starts_with("GET /v.m3u8 "));
    thread.join().unwrap();
    drop(converted);
    drop(factory);
    drop(grant);
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}
#[test]
fn remote_parsers_reject_private_origin_escape_xml_and_unknown_semantics() {
    let bodies = [
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nhttp://127.0.0.1:9/internal\n#EXT-X-ENDLIST\n",
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-CONTENT-STEERING:SERVER-URI=\"file:///secret\"\n#EXTINF:1,\nsegment.ts\n",
        "<!DOCTYPE MPD [<!ENTITY external SYSTEM 'file:///secret'>]><MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\">&external;</MPD>",
        "<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\" mediaPresentationDuration=\"PT1S\"><Period/></MPD>",
    ];
    for body in bodies {
        let (factory, grant, _) = factory();
        let (url, rx, thread) = server(vec![response(body)]);
        assert!(
            convert(&factory, &resource(&grant, &url), &HttpCancel::default()).is_err(),
            "{body}"
        );
        rx.recv().unwrap();
        thread.join().unwrap();
    }
}

#[test]
fn remote_hls_rounds_submillisecond_extinf_and_accepts_ntsc_durations() {
    let hls = "#EXTM3U\n#EXT-X-VERSION:8\n#EXT-X-TARGETDURATION:7\n#EXTINF:1.000000,\nsegment.ts\n#EXT-X-ENDLIST\n";
    for (raw_dur, expected_ms) in [
        ("1.000000", Some(1000)),
        ("0.999999", Some(1000)),
        ("6.006006", Some(6006)),
        ("0.000000", None),
    ] {
        let body = hls.replace("1.000000", raw_dur);
        let (factory, grant, _) = factory();
        let (url, rx, thread) = server(vec![response(&body)]);
        let result = convert(&factory, &resource(&grant, &url), &HttpCancel::default());
        match expected_ms {
            Some(ms) => {
                let converted = result.unwrap_or_else(|e| panic!("{raw_dur}: {e:?}"));
                let input: VirtualHls =
                    iris_core::bounded_json::decode_exact(&converted.bytes, manifest::INPUT_LIMIT)
                        .unwrap();
                assert_eq!(input.tracks[0].segments[0].duration_ms.0, ms);
                assert!(render(&converted).is_ok());
            }
            None => assert!(result.is_err(), "{raw_dur} should be rejected"),
        }
        rx.recv().unwrap();
        thread.join().unwrap();
    }
}

#[test]
fn remote_hls_target_duration_rounds_to_the_nearest_second() {
    for ended in [false, true] {
        for (duration, accepted) in [
            (3999, true),
            (4000, true),
            (4040, true),
            (4499, true),
            (4500, false),
            (4501, false),
            (5000, false),
        ] {
            let body = format!(
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXTINF:{}.{:03},\nsegment.ts\n{}",
                duration / 1000,
                duration % 1000,
                if ended { "#EXT-X-ENDLIST\n" } else { "" },
            );
            let (factory, grant, _) = factory();
            let (url, rx, thread) = server(vec![response(&body)]);
            let result = convert(&factory, &resource(&grant, &url), &HttpCancel::default());
            if accepted {
                let converted = result.unwrap_or_else(|e| panic!("{body}: {e:?}"));
                assert_eq!(converted.live, !ended);
                let input: VirtualHls =
                    iris_core::bounded_json::decode_exact(&converted.bytes, manifest::INPUT_LIMIT)
                        .unwrap();
                assert_eq!(input.tracks[0].segments[0].duration_ms.0, duration);
                assert!(render(&converted).is_ok());
            } else {
                assert!(matches!(result, Err(ErrorCode::InvalidArgument)), "{body}");
            }
            rx.recv().unwrap();
            thread.join().unwrap();
        }
    }
}

#[test]
fn live_refresh_keeps_root_and_attachments_but_revokes_evicted_segments() {
    use crate::stream::{reader::MemoryReader, session::StreamSession};
    use iris_api::v2::{Generation, Id};
    use std::{sync::Arc, time::Duration};
    let (factory, grant, ledger) = factory();
    let playlist = |sequence, first, second| {
        format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{sequence}\n#EXTINF:1,\n{first}.ts\n#EXTINF:1,\n{second}.ts\n"
        )
    };
    let (url, rx, thread) = server(vec![
        response(&playlist(1, "a", "b")),
        response(&playlist(2, "b", "c")),
        response("#EXTM3U\n#EXT-X-UNKNOWN:bad\n"),
    ]);
    let source = resource(&grant, &url);
    let mut document = convert(&factory, &source, &HttpCancel::default()).unwrap();
    document.refresh_after = Duration::ZERO;
    let session = StreamSession::new(
        Id(71),
        Generation::default(),
        "127.0.0.1:45123".parse().unwrap(),
        factory,
        None,
    )
    .unwrap();
    session
        .commit(
            session
                .prepare_manifest(Id(0), document.format, &document.bytes)
                .unwrap(),
        )
        .unwrap();
    let root = session.root_url().unwrap();
    let path = |url: &str| url::Url::parse(url).unwrap().path().to_owned();
    let read = || {
        let access = session.open(&path(&root), &HttpCancel::default()).unwrap();
        let bytes = access.reader.read_at(0, 65536, &access.cancel).unwrap();
        String::from_utf8(bytes.blob.bytes.clone())
            .unwrap()
            .lines()
            .filter(|l| l.starts_with("http:"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let old = read();
    let old_access = session
        .open(&path(&old[0]), &HttpCancel::default())
        .unwrap();
    let subtitle = session
        .add_attachment(
            "sub_en",
            "vtt",
            Arc::new(MemoryReader::new(b"WEBVTT\n".to_vec(), "stream-tests", &ledger).unwrap()),
        )
        .unwrap();
    live::attach(&session, source.clone(), &document).unwrap();
    let updated = read();
    assert_eq!(root, session.root_url().unwrap());
    assert_eq!(old[1], updated[0]);
    assert_ne!(old[0], updated[1]);
    assert!(old_access.cancel.is_cancelled());
    assert!(
        session
            .open(&path(&old[0]), &HttpCancel::default())
            .is_err()
    );
    assert!(
        session
            .open(&path(&subtitle), &HttpCancel::default())
            .is_ok()
    );
    let revision = session.revision();
    live::attach(&session, source, &document).unwrap();
    assert!(session.open(&path(&root), &HttpCancel::default()).is_err());
    assert_eq!(session.revision(), revision);
    assert!(
        session
            .open(&path(&updated[0]), &HttpCancel::default())
            .is_ok()
    );
    for _ in 0..3 {
        rx.recv().unwrap();
    }
    thread.join().unwrap();
    drop(old_access);
    drop(document);
    drop(session);
    drop(grant);
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::PlaybackSession), 0);
}

#[test]
fn live_refresh_concurrent_opens_wait_for_fresh_snapshot_and_respect_cancel() {
    use crate::stream::session::StreamSession;
    use iris_api::v2::{Generation, Id};
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{Arc, Condvar, Mutex, mpsc},
        time::{Duration, Instant},
    };

    let master = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"Main\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=1000000,AUDIO=\"aud\"\nvideo.m3u8\n";
    let playlist = |seq: u64, seg: &str| {
        format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{seq}\n#EXTINF:1,\n{seg}.ts\n"
        )
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/master.m3u8", listener.local_addr().unwrap());
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let release_server = Arc::clone(&release);
    let (refresh_started_tx, refresh_started_rx) = mpsc::channel();
    let (master_hits_tx, master_hits_rx) = mpsc::channel();

    let server_thread = std::thread::spawn(move || {
        let mut master_count = 0usize;
        // 3 requests for initial convert (master, audio, video) + 3 for single refresh.
        for _ in 0..6 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut b).unwrap();
                req.push(b[0]);
            }
            let head = String::from_utf8(req).unwrap();
            let line = head.lines().next().unwrap_or("");
            let body = if line.starts_with("GET /master.m3u8 ") {
                master_count += 1;
                master_hits_tx.send(master_count).unwrap();
                if master_count == 2 {
                    refresh_started_tx.send(()).unwrap();
                    let (lock, cv) = &*release_server;
                    let mut ready = lock.lock().unwrap();
                    while !*ready {
                        ready = cv.wait(ready).unwrap();
                    }
                }
                master.to_owned()
            } else if line.starts_with("GET /audio.m3u8 ") {
                if master_count == 1 {
                    playlist(1, "a_old")
                } else {
                    playlist(2, "a_new")
                }
            } else if line.starts_with("GET /video.m3u8 ") {
                if master_count == 1 {
                    playlist(1, "v_old")
                } else {
                    playlist(2, "v_new")
                }
            } else {
                panic!("unexpected path: {line}");
            };
            socket.write_all(&response(&body)).unwrap();
        }
    });

    let (factory, grant, ledger) = factory();
    let source = resource(&grant, &url);
    let mut document = convert(&factory, &source, &HttpCancel::default()).unwrap();
    document.refresh_after = Duration::ZERO;
    let session = StreamSession::new(
        Id(72),
        Generation::default(),
        "127.0.0.1:45124".parse().unwrap(),
        factory,
        None,
    )
    .unwrap();
    session
        .commit(
            session
                .prepare_manifest(Id(0), document.format, &document.bytes)
                .unwrap(),
        )
        .unwrap();
    let root_path = url::Url::parse(&session.root_url().unwrap())
        .unwrap()
        .path()
        .to_owned();
    let master_text = {
        let access = session.open(&root_path, &HttpCancel::default()).unwrap();
        String::from_utf8(
            access
                .reader
                .read_at(0, 65536, &access.cancel)
                .unwrap()
                .blob
                .bytes
                .clone(),
        )
        .unwrap()
    };
    let audio_url = master_text
        .lines()
        .find_map(|l| l.split("URI=\"").nth(1)?.split('"').next())
        .unwrap()
        .to_owned();
    let video_url = master_text
        .lines()
        .find(|l| l.starts_with("http:"))
        .unwrap()
        .to_owned();
    let audio_path = url::Url::parse(&audio_url).unwrap().path().to_owned();
    let video_path = url::Url::parse(&video_url).unwrap().path().to_owned();

    live::attach(&session, source, &document).unwrap();

    // Thread A triggers the refresh on the video playlist and blocks at the gated server.
    let sess_a = Arc::clone(&session);
    let vp = video_path.clone();
    let handle_a = std::thread::spawn(move || {
        let access = sess_a.open(&vp, &HttpCancel::default()).unwrap();
        String::from_utf8(
            access
                .reader
                .read_at(0, 65536, &access.cancel)
                .unwrap()
                .blob
                .bytes
                .clone(),
        )
        .unwrap()
    });
    refresh_started_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap();

    // Thread B concurrently opens the audio playlist: it must WAIT for refresh (not skip it!).
    let sess_b = Arc::clone(&session);
    let ap = audio_path.clone();
    let handle_b = std::thread::spawn(move || {
        let access = sess_b.open(&ap, &HttpCancel::default()).unwrap();
        String::from_utf8(
            access
                .reader
                .read_at(0, 65536, &access.cancel)
                .unwrap()
                .blob
                .bytes
                .clone(),
        )
        .unwrap()
    });

    // Thread C also waits concurrently, then gets cancelled — it must wake immediately!
    let sess_c = Arc::clone(&session);
    let cancel_c = HttpCancel::default();
    let cancel_c_worker = cancel_c.clone();
    let ap_c = audio_path.clone();
    let handle_c = std::thread::spawn(move || sess_c.open(&ap_c, &cancel_c_worker).err());
    std::thread::sleep(Duration::from_millis(40));
    let cancel_start = Instant::now();
    cancel_c.cancel();
    assert_eq!(handle_c.join().unwrap(), Some(ErrorCode::Cancelled));
    assert!(
        cancel_start.elapsed() < Duration::from_millis(500),
        "cancelled waiter took {:?}",
        cancel_start.elapsed()
    );

    // Release the single in-flight refresh; both video and audio openers must see sequence 2.
    {
        let (lock, cv) = &*release;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    let video_body = handle_a.join().unwrap();
    let audio_body = handle_b.join().unwrap();
    assert!(
        video_body.contains("#EXT-X-MEDIA-SEQUENCE:2\n"),
        "{video_body}"
    );
    assert!(
        audio_body.contains("#EXT-X-MEDIA-SEQUENCE:2\n"),
        "{audio_body}"
    );
    assert_eq!(master_hits_rx.recv().unwrap(), 1);
    assert_eq!(master_hits_rx.recv().unwrap(), 2);
    assert!(master_hits_rx.try_recv().is_err());

    server_thread.join().unwrap();
    drop((document, session, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::PlaybackSession), 0);
}

#[test]
fn live_hls_hints_do_not_escape_the_rewritten_playlist() {
    for (body, resource_count) in [
        (
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-ALLOW-CACHE:NO\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:12\n\n#EXTINF:3.968,\nfirst.ts?sig=x\n#EXTINF:3.989,\nsecond.ts?sig=y\n",
            2,
        ),
        (
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-START:TIME-OFFSET=0\n#EXT-X-MEDIA-SEQUENCE:12\n#EXT-X-TARGETDURATION:1\n#EXT-X-MAP:URI=\"init.m4s\"\n#EXT-BILI-AUX:a705d0|K|3aa86|ce029485\n#EXTINF:1.00,3aa86|ce029485\nfirst.m4s\n#EXT-BILI-AUX:a70990|N|23299|e1475274\n#EXTINF:1.00,23299|e1475274\nsecond.m4s\n",
            3,
        ),
    ] {
        let (factory, grant, _) = factory();
        let (url, rx, thread) = server(vec![response(body)]);
        let converted = convert(&factory, &resource(&grant, &url), &HttpCancel::default()).unwrap();
        assert!(converted.live);
        let output = render(&converted).unwrap();
        let text = std::str::from_utf8(&output.documents[0].bytes).unwrap();
        assert_eq!(
            text.matches("http://127.0.0.1:50123/token/").count(),
            resource_count
        );
        assert!(text.contains("#EXT-X-MEDIA-SEQUENCE:12\n"));
        assert_eq!(text.matches("#EXTINF:").count(), 2);
        for removed in [
            "ALLOW-CACHE",
            "START:",
            "AUX:",
            "ce029485",
            "sig=",
            "ENDLIST",
        ] {
            assert!(!text.contains(removed));
        }
        rx.recv().unwrap();
        thread.join().unwrap();
    }
}

#[test]
fn live_hls_hints_cannot_introduce_references_or_unknown_extensions() {
    for hint in [
        "#EXT-X-ALLOW-CACHE:URI=secret",
        "#EXT-X-ALLOW-CACHE:YES\n#EXT-X-ALLOW-CACHE:NO",
        "#EXT-X-START:TIME-OFFSET=NaN",
        "#EXT-X-START:TIME-OFFSET=0,URI=\"http://example.invalid\"",
        "#EXT-BILI-AUX:abc|K|123|http://example.invalid",
        "#EXT-BILI-UNKNOWN:abc|K|123|ef",
        "#EXT-X-PART:URI=\"unbound.m4s\"",
    ] {
        let text = format!("#EXTM3U\n{hint}\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nseg.ts\n");
        assert!(
            hls_parse::parse_media(&text, TrackKind::Video, |_, _, _| Ok("seg".into())).is_err(),
            "{hint}"
        );
    }
}

#[test]
fn cleartext_fmp4_init_map_stays_unencrypted_and_accepts_implicit_iv_while_encrypted_init_requires_iv()
 {
    // 1. Standard CMAF/fMP4 HLS: cleartext #EXT-X-MAP declared BEFORE #EXT-X-KEY:METHOD=AES-128
    //    (with implicit sequence IV) must serialize #EXT-X-MAP BEFORE #EXT-X-KEY!
    let cleartext_init_playlist = concat!(
        "#EXTM3U\n",
        "#EXT-X-VERSION:7\n",
        "#EXT-X-TARGETDURATION:4\n",
        "#EXT-X-MEDIA-SEQUENCE:5\n",
        "#EXT-X-MAP:URI=\"init.mp4\"\n",
        "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n",
        "#EXTINF:4.0,\n",
        "seg5.m4s\n",
        "#EXTINF:4.0,\n",
        "seg6.m4s\n",
        "#EXT-X-ENDLIST\n",
    );
    let (factory_a, grant_a, ledger_a) = factory();
    let (url_a, rx_a, th_a) = server(vec![response(cleartext_init_playlist)]);
    let converted_a = convert(
        &factory_a,
        &resource(&grant_a, &url_a),
        &HttpCancel::default(),
    )
    .unwrap();
    let rendered_a = render(&converted_a).unwrap();
    let out_a = std::str::from_utf8(&rendered_a.documents[0].bytes).unwrap();
    let map_pos_a = out_a.find("#EXT-X-MAP:URI=").expect("missing EXT-X-MAP");
    let key_pos_a = out_a
        .find("#EXT-X-KEY:METHOD=AES-128")
        .expect("missing EXT-X-KEY");
    assert!(
        map_pos_a < key_pos_a,
        "cleartext #EXT-X-MAP must be serialized BEFORE #EXT-X-KEY so mpv/FFmpeg never AES-decrypts cleartext ftyp/moov:\n{out_a}"
    );
    assert!(
        out_a.contains("IV=0x00000000000000000000000000000005"),
        "implicit sequence IV must be accepted and synthesized for segments after cleartext #EXT-X-MAP:\n{out_a}"
    );
    assert!(
        out_a.contains("IV=0x00000000000000000000000000000006"),
        "second segment implicit sequence IV must advance to 6:\n{out_a}"
    );
    rx_a.recv().unwrap();
    th_a.join().unwrap();
    drop((rendered_a, converted_a, factory_a, grant_a));
    assert_eq!(ledger_a.used(None, Resource::HostBytes), 0);

    // 2. Encrypted #EXT-X-MAP declared AFTER #EXT-X-KEY with explicit IV must serialize #EXT-X-KEY BEFORE #EXT-X-MAP.
    let encrypted_init_playlist = concat!(
        "#EXTM3U\n",
        "#EXT-X-VERSION:7\n",
        "#EXT-X-TARGETDURATION:4\n",
        "#EXT-X-MEDIA-SEQUENCE:1\n",
        "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x0123456789abcdef0123456789abcdef\n",
        "#EXT-X-MAP:URI=\"enc-init.mp4\"\n",
        "#EXTINF:4.0,\n",
        "seg1.m4s\n",
        "#EXT-X-ENDLIST\n",
    );
    let (factory_b, grant_b, ledger_b) = factory();
    let (url_b, rx_b, th_b) = server(vec![response(encrypted_init_playlist)]);
    let converted_b = convert(
        &factory_b,
        &resource(&grant_b, &url_b),
        &HttpCancel::default(),
    )
    .unwrap();
    let rendered_b = render(&converted_b).unwrap();
    let out_b = std::str::from_utf8(&rendered_b.documents[0].bytes).unwrap();
    let key_pos_b = out_b
        .find("#EXT-X-KEY:METHOD=AES-128")
        .expect("missing EXT-X-KEY");
    let map_pos_b = out_b.find("#EXT-X-MAP:URI=").expect("missing EXT-X-MAP");
    assert!(
        key_pos_b < map_pos_b,
        "encrypted #EXT-X-MAP must be serialized AFTER its active #EXT-X-KEY:\n{out_b}"
    );
    rx_b.recv().unwrap();
    th_b.join().unwrap();
    drop((rendered_b, converted_b, factory_b, grant_b));
    assert_eq!(ledger_b.used(None, Resource::HostBytes), 0);

    // 3. Encrypted #EXT-X-MAP without explicit IV remains rejected per RFC 8216 §4.3.2.5.
    let missing_iv_encrypted_init = concat!(
        "#EXTM3U\n",
        "#EXT-X-VERSION:7\n",
        "#EXT-X-TARGETDURATION:4\n",
        "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n",
        "#EXT-X-MAP:URI=\"enc-init.mp4\"\n",
        "#EXTINF:4.0,\n",
        "seg1.m4s\n",
    );
    assert!(
        hls_parse::parse_media(missing_iv_encrypted_init, TrackKind::Video, |_, _, _| {
            Ok("id".into())
        })
        .is_err(),
        "encrypted #EXT-X-MAP without explicit IV must be rejected per RFC 8216 §4.3.2.5"
    );
}
