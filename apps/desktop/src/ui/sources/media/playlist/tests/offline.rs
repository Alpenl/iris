//! WebDAV grants, native picker authority, real local ZIP and software-decoded
//! video with the selected WebVTT. The loopback source is gone before replay.
use super::*;
use crate::ui::sources::session::tests::{exchange_versions, multistatus_xml, seed_propfind};
use iris_app::{
    Action, SubtitleAction, SubtitleSlot,
    download::HlsDownload,
    resources::{
        ResourceId,
        archive::Archive,
        hls::offline::{End, Intent},
    },
};
use iris_base::fs_util::{
    new_file::{NewFile, content_sha256},
    selected_file::SelectedFile,
};
use std::sync::Arc;

const CAPTION: &[u8] = b"WEBVTT\n\n00:00:00.100 --> 00:00:03.800\nVerified off line\n";

fn retain(bytes: &[u8]) -> (String, Vec<u8>) {
    retained_version(bytes, "\"v1\"")
}

fn retained_version(bytes: &[u8], tag: &str) -> (String, Vec<u8>) {
    let range = format!("0-{}", bytes.len() - 1);
    let mut wire = format!(
        "HTTP/1.1 206 Partial Content\r\nETag: {tag}\r\nContent-Range: bytes {range}/{}\r\nContent-Length: {}\r\nCache-Control: private, max-age=60\r\n\r\n",
        bytes.len(), bytes.len()
    ).into_bytes();
    wire.extend_from_slice(bytes);
    (range, wire)
}

#[test]
fn recording_follows_the_reviewed_url_on_a_reordered_versioned_refresh() {
    let (server, review) = listener();
    let mut session = review.approve(7).unwrap();
    let first = format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:9\n#EXTINF:2,\n{FIRST_NAME}\n"
    );
    let last = format!("{first}#EXTINF:2,\n{SECOND_NAME}\n#EXT-X-ENDLIST\n");
    let (v1, v2) = ("\"v1\"", "\"v2\"");
    seed_propfind(
        &server,
        &mut session,
        &[
            (ROOT, first.len() as u64, v1),
            (FIRST_NAME, FIRST.len() as u64, v1),
        ],
    );
    let (file, grant) = open_full_grant(&mut session, 0);
    let (range, wire) = response(first.as_bytes());
    let plan = exchange_series(
        &server,
        &[(ROOT, &range, &wire)],
        || {},
        || Plan::open(grant),
    )
    .unwrap();
    let review = Playlist::review(&session, 0, plan, 1).unwrap();
    let (plan, selection) = local(&server, || {
        review.for_download(&mut session, 0, &file.source, None)
    })
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record.zip");
    let target = NewFile::selected(&path).unwrap();
    let (r0, w0) = retain(first.as_bytes());
    let (r1, w1) = retain(FIRST);
    let save = exchange_series(
        &server,
        &[(ROOT, &r0, &w0), (FIRST_NAME, &r1, &w1)],
        || {},
        || HlsDownload::start(&plan, selection, Intent::Record { seconds: 30 }, target),
    )
    .unwrap();
    assert_eq!(save.interval(), Some(Duration::from_secs(2)));
    let xml = multistatus_xml([
        (SECOND_NAME, SECOND.len() as u64, v1),
        (FIRST_NAME, FIRST.len() as u64, v1),
        (ROOT, last.len() as u64, v2),
    ]);
    let reply = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    );
    let (r2, w2) = retained_version(last.as_bytes(), v2);
    let (r3, w3) = retain(SECOND);
    let saved = exchange_versions(
        &server,
        &[
            ("", "", "", reply.as_bytes()),
            (ROOT, &r2, v2, &w2),
            (SECOND_NAME, &r3, v1, &w3),
        ],
        || {},
        || advance_recording(&mut session, save).and_then(|save| save.finish(|_| panic!())),
    )
    .unwrap();
    assert_eq!(saved.end, End::EndList);
    assert_eq!(saved.segments, 2);
    assert_eq!(saved.duration, Duration::from_secs(4));
    drop(session);
    assert_eq!(fs::metadata(path).unwrap().len(), saved.bytes);
}

#[test]
fn offline_saved_rendition_decodes_and_displays_the_selected_caption_after_disconnect() {
    let (scope, root) = scratch();
    let (server, review) = listener();
    let mut session = review.approve(7).unwrap();
    let leaf = format!(
        "{}.vtt",
        iris_base::text::hex_encode(&content_sha256(CAPTION))
    );
    seed_propfind(
        &server,
        &mut session,
        &[
            (ROOT, MANIFEST.len() as u64, "\"v1\""),
            (FIRST_NAME, FIRST.len() as u64, "\"v1\""),
            (&leaf, CAPTION.len() as u64, "\"v1\""),
            (SECOND_NAME, SECOND.len() as u64, "\"v1\""),
            ("ignored.vtt", 12, "\"v1\""),
        ],
    );
    let (file, grant) = open_full_grant(&mut session, 0);
    let (range, wire) = response(MANIFEST);
    let plan = exchange_series(
        &server,
        &[(ROOT, &range, &wire)],
        || {},
        || Plan::open(grant),
    )
    .unwrap();
    let review = Playlist::review(&session, 0, plan, 1).unwrap();
    let (plan, selection) = local(&server, || {
        review.for_download(&mut session, 0, &file.source, Some(2))
    })
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("new.zip");
    let destination = NewFile::selected(&path).unwrap();
    let (r0, w0) = retain(MANIFEST);
    let (r1, w1) = retain(FIRST);
    let (r2, w2) = retain(SECOND);
    let (r3, w3) = retain(CAPTION);
    let result = exchange_series(
        &server,
        &[
            (ROOT, &r0, &w0),
            (FIRST_NAME, &r1, &w1),
            (SECOND_NAME, &r2, &w2),
            (&leaf, &r3, &w3),
        ],
        || {},
        || {
            HlsDownload::start(&plan, selection, Intent::Vod, destination)
                .and_then(|d| d.finish(|v| iris_media::SubtitleTrack::parse("vtt", v).is_some()))
        },
    )
    .unwrap();
    assert_eq!(result.end, End::Vod);
    drop(session);
    drop(server);
    assert!(file.source.is_revoked());

    let local = ReadSource::from_file(
        ResourceId {
            profile: 7,
            source: 200,
            object: 201,
            account: 0,
            revision: 1,
            representation: 1,
        },
        SelectedFile::new(fs::File::open(&path).unwrap()).unwrap(),
    )
    .unwrap()
    .no_store();
    let grant = local
        .grant(
            ReadPurpose::Open,
            0..local.size(),
            Instant::now() + Duration::from_secs(30),
        )
        .unwrap();
    let archive = Arc::new(Archive::open(grant).unwrap());
    let mut replay = super::super::super::input::prepare_offline(root, archive).unwrap();
    assert_eq!(replay.summary, result);
    let stage = replay.input.path.clone();
    assert_eq!(fs::read(&stage).unwrap(), [FIRST, SECOND].concat());
    let mut player = Player::default();
    let request = player.open(stage.clone()).unwrap();
    let id = request.id();
    let (wake, events) = mpsc::sync_channel(1);
    let media = iris_media::Playback::start_with_test_clock(id, stage.clone(), move || {
        let _ = wake.try_send(());
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let (mut picture, mut text) = (false, false);
    while !(picture && text) {
        events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if let Some(update) = media.take() {
            let update = update.unwrap();
            replay.input.check().unwrap();
            assert!(player.observe(id, update.state));
            picture |= update.frame.is_some();
            text |= update.subtitles.primary.as_deref() == Some("Verified off line");
            if let Some(track) = replay.subtitle.take() {
                assert!(player.submit(
                    Action::Subtitle(SubtitleAction::Attach(SubtitleSlot::Primary)),
                    |command| media.send_subtitle(command, track).is_ok()
                ));
            }
        }
    }
    local.revoke_all();
    assert!(replay.input.check().is_err());
    media.cancel();
    media.shutdown().unwrap();
    drop(replay);
    scope.finish().unwrap();
    assert!(!stage.exists());
    assert_eq!(fs::metadata(path).unwrap().len(), result.bytes);
}

#[test]
fn offline_refresh_invalidates_reviewed_rows_before_download_grants() {
    let (scope, root) = scratch();
    let (server, mut session, source, playlist) = reviewed(&root);
    list(
        &server,
        &mut session,
        MANIFEST.len(),
        Some((SECOND.len(), "\"v1\"")),
    );
    assert_eq!(
        local(&server, || playlist.for_download(
            &mut session,
            0,
            &source,
            None
        ))
        .err(),
        Some(ReadError::Changed)
    );
    scope.finish().unwrap();
}
