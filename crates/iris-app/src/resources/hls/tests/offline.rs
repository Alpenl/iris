use super::*;
use crate::{
    download::{DownloadError, HlsDownload},
    resources::{
        archive::Archive,
        hls::offline::{self as package, End, Intent, Selection},
    },
};
use iris_base::fs_util::{self, new_file::NewFile};
use std::path::Path;

const VTT: &[u8] = b"WEBVTT\n\n00:00:00.100 --> 00:00:02.000\nSynthetic text\n";

fn download(source: &ReadSource, expires: Instant) -> ReadHandle {
    source
        .grant(ReadPurpose::Download, 0..source.size(), expires)
        .unwrap()
}

fn selections_for_save(net: &TcpListener) -> [ReadSource; 4] {
    let addr = net.local_addr().unwrap();
    [
        source(addr, ROOT, MANIFEST.len(), ID),
        source(addr, &name(ONE), ONE.len(), ResourceId { object: 2, ..ID }),
        source(addr, &name(TWO), TWO.len(), ResourceId { object: 3, ..ID }),
        source(
            addr,
            &format!("{}.vtt", hex_encode(&content_sha256(VTT))),
            VTT.len(),
            ResourceId { object: 4, ..ID },
        ),
    ]
}

fn approved(files: &[ReadSource; 4]) -> Selection {
    let end = exp(30);
    Selection {
        root: download(&files[0], end),
        segments: vec![download(&files[1], end), download(&files[2], end)],
        subtitle: Some(download(&files[3], end)),
    }
}

fn reviewed(net: &TcpListener) -> Plan {
    open(
        net,
        &no_store(net.local_addr().unwrap(), ROOT, MANIFEST.len(), ID),
    )
}

fn archive(bytes: Vec<u8>) -> Archive {
    let source = ReadSource::from_bytes(ID, bytes.into()).no_store();
    Archive::open(grant(&source)).unwrap()
}

fn saved_bytes(path: &Path, expected: u64) -> Vec<u8> {
    let bytes = fs_util::read_regular_file_bounded(path, expected.try_into().unwrap())
        .unwrap()
        .expect("expected a published file");
    assert_eq!(bytes.len() as u64, expected);
    bytes
}

#[test]
fn a_review_is_not_save_authority_and_no_store_or_vary_stops_before_next_object() {
    let net = listener();
    let files = selections_for_save(&net);
    let review = reviewed(&net);
    let dir = tempfile::tempdir().unwrap();
    let start = |selected| {
        HlsDownload::start(
            &review,
            selected,
            Intent::Vod,
            NewFile::selected(&dir.path().join("book.zip")).unwrap(),
        )
        .err()
    };
    let mut read_only = approved(&files);
    read_only.root = grant(&files[0]);
    assert_eq!(
        serve(&net, &[], || start(read_only)),
        Some(DownloadError::Read(ReadError::Denied))
    );
    let withdraw = || files[3].revoke_all();
    assert!(
        serve(
            &net,
            &[(ROOT, MANIFEST, Reply::Withdraw(&withdraw))],
            || { start(approved(&files)) }
        )
        .is_some()
    );
    for reply in [Reply::Exact, Reply::Variant] {
        let current = selections_for_save(&net);
        let response = [(ROOT, MANIFEST, Reply::Retain), (&name(ONE), ONE, reply)];
        assert_eq!(
            serve(&net, &response, || start(approved(&current))),
            Some(DownloadError::Read(ReadError::Denied))
        );
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }
}

fn vod(net: &TcpListener, files: &[ReadSource; 4], target: NewFile) -> HlsDownload {
    let review = reviewed(net);
    serve(
        net,
        &[
            (ROOT, MANIFEST, Reply::Retain),
            (&name(ONE), ONE, Reply::Retain),
            (&name(TWO), TWO, Reply::Retain),
        ],
        || HlsDownload::start(&review, approved(files), Intent::Vod, target),
    )
    .unwrap()
}

fn vtt() -> String {
    format!("{}.vtt", hex_encode(&content_sha256(VTT)))
}

#[test]
fn selected_vod_and_caption_survive_cache_cleanup_disconnect_and_offline_verification() {
    let net = listener();
    let files = selections_for_save(&net);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("user-selected.zip");
    let download = vod(&net, &files, NewFile::selected(&path).unwrap());
    assert!(download.interval().is_none());
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    let summary = serve(&net, &[(&vtt(), VTT, Reply::Retain)], || {
        download.finish(|text| text.as_bytes() == VTT)
    })
    .unwrap();
    assert_eq!(
        (summary.segments, summary.end, summary.duration),
        (2, End::Vod, Duration::from_secs(4))
    );
    assert!(summary.subtitles);
    for file in files {
        file.clear_cache();
        file.revoke_all();
    }
    drop(net);
    let saved = saved_bytes(&path, summary.bytes);
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    for needle in ["127.0.0.1", "/vod/", "approved", "list.M3U8"] {
        assert!(
            !saved
                .windows(needle.len())
                .any(|part| part == needle.as_bytes())
        );
    }
    let replay = package::verify(&archive(saved.clone())).unwrap();
    assert_eq!(replay.summary, summary);
    assert_eq!(replay.media, [ONE, TWO].concat());
    assert_eq!(replay.subtitle.unwrap().as_bytes(), VTT);
    for body in [VTT, ONE, TWO, b"#EXTM3U", b"Iris HLS 1"] {
        let mut bad = saved.clone();
        let offset = bad.windows(body.len()).position(|b| b == body).unwrap();
        bad[offset] ^= 1;
        assert!(package::verify(&archive(bad)).is_err());
    }
}

#[test]
fn changed_destination_revocation_and_rejected_caption_never_publish_a_prefix() {
    let net = listener();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("user-selected.zip");
    let files = selections_for_save(&net);
    for reply in [Reply::Exact, Reply::Variant, Reply::Retain] {
        let download = vod(
            &net,
            &selections_for_save(&net),
            NewFile::selected(&path).unwrap(),
        );
        assert!(serve(&net, &[(&vtt(), VTT, reply)], || download.finish(|_| false)).is_err());
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }
    let download = vod(&net, &files, NewFile::selected(&path).unwrap());
    let replacement = || {
        fs_util::atomic_write(&path, b"occupied").unwrap();
        true
    };
    assert!(
        serve(&net, &[(&vtt(), VTT, Reply::Retain)], || download
            .finish(|_| replacement()))
        .is_err()
    );
    assert_eq!(saved_bytes(&path, 8), b"occupied");
    let other = dir.path().join("other.zip");
    let download = vod(&net, &files, NewFile::selected(&other).unwrap());
    let withdraw = || files[1].revoke_all();
    assert!(
        serve(&net, &[(&vtt(), VTT, Reply::Withdraw(&withdraw))], || {
            download.finish(|_| true)
        })
        .is_err()
    );
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    assert!(!other.exists());
}

fn live_manifest(sequence: u64, parts: &[&[u8]]) -> String {
    let mut text = format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:{sequence}\n");
    for part in parts {
        text.push_str(&format!("#EXTINF:2,\n{}\n", name(part)));
    }
    text
}

fn live_root(net: &TcpListener, text: &str, revision: u64) -> ReadSource {
    tagged(
        net.local_addr().unwrap(),
        ROOT,
        text.len(),
        ResourceId { revision, ..ID },
        if revision == 1 {
            "\"approved\""
        } else {
            "\"next\""
        },
    )
}

fn live_segments(net: &TcpListener, parts: &[&[u8]], expires: Instant) -> Vec<ReadHandle> {
    parts
        .iter()
        .map(|part| {
            let item = source(
                net.local_addr().unwrap(),
                &name(part),
                part.len(),
                ResourceId {
                    object: if *part == ONE { 2 } else { 3 },
                    ..ID
                },
            );
            download(&item, expires)
        })
        .collect()
}

fn live_first(net: &TcpListener, target: NewFile, end: Instant, seconds: u64) -> HlsDownload {
    let text = live_manifest(9, &[ONE]);
    let view = live_root(net, &text, 1).no_store();
    let reviewed = serve(net, &[(ROOT, text.as_bytes(), Reply::Exact)], || {
        Plan::open(grant(&view))
    })
    .unwrap();
    let selection = Selection {
        root: download(&live_root(net, &text, 1), end),
        segments: live_segments(net, &[ONE], end),
        subtitle: None,
    };
    serve(
        net,
        &[
            (ROOT, text.as_bytes(), Reply::Retain),
            (&name(ONE), ONE, Reply::Retain),
        ],
        || HlsDownload::start(&reviewed, selection, Intent::Record { seconds }, target),
    )
    .unwrap()
}

#[test]
fn recording_never_fetches_beyond_the_limit_or_across_a_gap_and_keeps_the_exact_stop_reason() {
    let net = listener();
    let dir = tempfile::tempdir().unwrap();
    let expires = exp(45);
    for (seconds, sequence, end) in [
        (2, 9, End::Limit),
        (3, 9, End::Limit),
        (4, 9, End::Limit),
        (
            10,
            12,
            End::Gap {
                first: 10,
                last: 11,
            },
        ),
    ] {
        let path = dir.path().join(format!("result-{seconds}.zip"));
        let mut download_task =
            live_first(&net, NewFile::selected(&path).unwrap(), expires, seconds);
        if seconds > 2 {
            assert_eq!(download_task.interval(), Some(Duration::from_secs(2)));
            let text = live_manifest(sequence, &[ONE, TWO]);
            let root = download(&live_root(&net, &text, 2), expires);
            let leaf = name(TWO);
            let mut requests = vec![(ROOT, text.as_bytes(), Reply::Refresh)];
            if seconds == 4 {
                requests.push((&leaf, TWO, Reply::Retain));
            }
            download_task = serve(&net, &requests, || {
                download_task.advance(root, |_| {
                    assert_eq!(
                        sequence, 9,
                        "no authorization for a later window after a gap"
                    );
                    Ok(live_segments(&net, &[ONE, TWO], expires))
                })
            })
            .unwrap();
        }
        assert_eq!(download_task.interval(), None);
        let summary = serve(&net, &[], || download_task.finish(|_| false)).unwrap();
        assert_eq!(summary.end, end);
        let replay = package::verify(&archive(saved_bytes(&path, summary.bytes))).unwrap();
        assert_eq!(replay.summary, summary);
        assert_eq!(
            replay.media,
            if seconds == 4 {
                [ONE, TWO].concat()
            } else {
                ONE.to_vec()
            }
        );
    }
}

#[test]
fn manifest_revalidation_wrong_purpose_and_expiry_stop_before_a_new_segment() {
    let net = listener();
    let review = reviewed(&net);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blocked.zip");
    let start = |files| {
        HlsDownload::start(
            &review,
            files,
            Intent::Vod,
            NewFile::selected(&path).unwrap(),
        )
        .err()
    };
    let files = selections_for_save(&net);
    let mut changed = MANIFEST.to_vec();
    let position = changed
        .windows(10)
        .position(|p| p == b"2.000000,\n")
        .unwrap();
    changed[position] = b'1';
    assert_eq!(
        serve(&net, &[(ROOT, &changed, Reply::Retain)], || start(
            approved(&files)
        )),
        Some(DownloadError::Read(ReadError::Changed))
    );
    assert_eq!(
        serve(&net, &[(ROOT, MANIFEST, Reply::Exact)], || start(approved(
            &files
        ))),
        Some(DownloadError::Read(ReadError::Denied))
    );
    let files = selections_for_save(&net);
    let mut denied = approved(&files);
    denied.subtitle = Some(grant(&files[3]));
    assert_eq!(
        serve(&net, &[], || start(denied)),
        Some(DownloadError::Read(ReadError::Denied))
    );
    let mut denied = approved(&files);
    denied.segments[0] = grant(&files[1]);
    assert_eq!(
        serve(&net, &[], || start(denied)),
        Some(DownloadError::Read(ReadError::Denied))
    );
    let mut expired = approved(&files);
    let then = Instant::now() - Duration::from_secs(3);
    expired.segments[1]
        .narrow_expiry(then + Duration::from_secs(1), then)
        .unwrap();
    assert_eq!(
        serve(&net, &[], || start(expired)),
        Some(DownloadError::Read(ReadError::Expired))
    );
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[test]
fn live_does_not_extend_grants_or_accept_retimed_overlaps_and_marks_an_idle_stream() {
    let net = listener();
    let dir = tempfile::tempdir().unwrap();
    let expires = exp(30);
    let path = dir.path().join("live.zip");
    let start = || live_first(&net, NewFile::selected(&path).unwrap(), expires, 20);
    let text = live_manifest(9, &[ONE]);
    let recording = start();
    let root = download(&live_root(&net, &text, 1), expires + Duration::from_secs(1));
    assert!(serve(&net, &[], || recording.advance(root, |_| panic!())).is_err());
    let recording = start();
    let new = text.replace("#EXTINF:2,", "#EXTINF:1,");
    let stale = source(
        net.local_addr().unwrap(),
        ROOT,
        new.len(),
        ResourceId { revision: 2, ..ID },
    );
    assert_eq!(
        serve(&net, &[], || recording
            .advance(download(&stale, expires), |_| panic!()))
        .err(),
        Some(DownloadError::Read(ReadError::Changed))
    );
    let recording = start();
    let root = download(&live_root(&net, &new, 2), expires);
    assert_eq!(
        serve(&net, &[(ROOT, new.as_bytes(), Reply::Refresh)], || {
            recording.advance(root, |_| panic!())
        })
        .err(),
        Some(DownloadError::Read(ReadError::Changed))
    );
    let mut recording = start();
    for i in 0..3 {
        let root = download(&live_root(&net, &text, 1), expires);
        recording = serve(&net, &[(ROOT, text.as_bytes(), Reply::Retain)], || {
            recording.advance(root, |_| Ok(live_segments(&net, &[ONE], expires)))
        })
        .unwrap();
        assert_eq!(recording.interval().is_none(), i == 2);
    }
    let summary = recording.finish(|_| false).unwrap();
    assert_eq!(summary.end, End::Stalled);
    let result = package::verify(&archive(saved_bytes(&path, summary.bytes))).unwrap();
    assert_eq!(result.summary, summary);
    assert_eq!(result.media, ONE);
}
