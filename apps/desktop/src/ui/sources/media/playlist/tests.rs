//! Only a synthetic directory and loopback peers. The first request must
//! finish before a second decision. The player sees only verified TS bytes.
use super::super::{
    Job, Prepared, Scratch,
    tests::{response, scratch},
    withdrawal,
};
use super::*;
use crate::ui::sources::session::tests::{exchange, exchange_series, listener, save::local};
use iris_app::Player;
use std::{
    fs,
    net::TcpListener,
    sync::mpsc,
    time::{Duration, Instant},
};

macro_rules! fixture {
    ($file:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/iris-app/src/resources/hls/fixtures/",
            $file
        ))
    };
}

const MANIFEST: &[u8] = fixture!("test.m3u8");
const FIRST: &[u8] = fixture!("test-0.ts");
const SECOND: &[u8] = fixture!("test-1.ts");
const FIRST_NAME: &str = "8db8787395a30df576cb23c518a9e41bca2df8c774a3a594ebc77e8b2ed7c263.ts";
const SECOND_NAME: &str = "17a0badebcb8681b28c1b573cfed936a2a8efaad97bae3475f530983bb00a77a.ts";
const ROOT: &str = "test.M3U8";

fn list(
    server: &TcpListener,
    session: &mut Session,
    manifest_size: usize,
    last: Option<(usize, &str)>,
) {
    let entry = |name: &str, size: usize, tag: &str| {
        format!(
            r#"<response><href>/dav/{name}</href><propstat><prop>
        <displayname>movie.mp4</displayname>
        <getcontentlength>{size}</getcontentlength><getetag>{tag}</getetag>
        </prop><status>HTTP/1.1 200 OK</status></propstat></response>"#
        )
    };
    // Reverse the listing and include an unrelated object. The requests
    // below must follow the manifest, never the server's listing order.
    let xml = format!(
        r#"<multistatus xmlns="DAV:">{}{}{}{}</multistatus>"#,
        entry(ROOT, manifest_size, "\"v1\""),
        entry("unrelated.ts", 188, "\"v1\""),
        last.map(|(size, tag)| entry(SECOND_NAME, size, tag))
            .unwrap_or_default(),
        entry(FIRST_NAME, FIRST.len(), "\"v1\"")
    );
    let reply = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Length: {}\r\n\r\n{xml}",
        xml.len()
    );
    let request = session.request(session.folder().clone()).unwrap();
    let listing = exchange(server, "", &reply, || request.run()).unwrap();
    session.receive(listing).unwrap();
}

fn manifest_only(
    root: &Scratch,
    last: Option<(usize, &str)>,
) -> (TcpListener, Session, ReadSource, Plan) {
    let (server, review) = listener();
    let mut session = review.approve(7).unwrap();
    list(&server, &mut session, MANIFEST.len(), last);
    let (source, result) = read_manifest(root, &server, &mut session, MANIFEST);
    let Prepared::Manifest(plan) = result.unwrap() else {
        panic!("manifest reached playback")
    };
    (server, session, source, plan)
}

fn read_manifest(
    root: &Scratch,
    server: &TcpListener,
    session: &mut Session,
    body: &[u8],
) -> (ReadSource, Result<Prepared, Failure>) {
    assert_eq!(session.rows()[0].name, "test.M3U8 · movie.mp4");
    assert!(manifest(session, 0) && offered(session, 0));
    let file = session.open(0).unwrap();
    let grant = file
        .source
        .grant(ReadPurpose::Open, 0..file.size, file.expires)
        .unwrap();
    let (range, wire) = response(body);
    let result = exchange_series(
        server,
        &[(ROOT, &range, &wire)],
        || {},
        || Job::Manifest(grant).run(root.clone()),
    );
    (file.source, result)
}

fn approved(root: &Scratch) -> (TcpListener, Session, ReadSource, Job) {
    let (server, mut session, source, plan) = manifest_only(root, Some((SECOND.len(), "\"v1\"")));
    let review = local(&server, || Playlist::review(&session, 0, plan, 1)).unwrap();
    assert_eq!(
        review.entries().collect::<Vec<_>>(),
        [
            (FIRST_NAME, FIRST.len() as u64),
            (SECOND_NAME, SECOND.len() as u64)
        ]
    );
    assert!(review.summary(false).contains("4.000"));
    assert!(review.summary(true).contains("4.000 s"));
    let vod = local(&server, || review.approve(&mut session, 0, &source)).unwrap();
    (server, session, source, Job::Segments(Box::new(vod)))
}

#[test]
fn manifest_alone_never_reads_siblings_or_stages_and_refresh_invalidates_approval() {
    let (scope, root) = scratch();
    let count = || fs::read_dir(scope.temporary_root()).unwrap().count();
    let before = count();
    for last in [
        None,
        Some((SECOND.len(), "W/\"v1\"")),
        Some((MAX_SEGMENT_BYTES + 1, "\"v1\"")),
    ] {
        let (server, session, _source, plan) = manifest_only(&root, last);
        assert_eq!(
            local(&server, || Playlist::review(&session, 0, plan, 1)).err(),
            Some(Failure::Hls)
        );
    }
    let (server, mut session, source, plan) = manifest_only(&root, Some((SECOND.len(), "\"v1\"")));
    let review = Playlist::review(&session, 0, plan, 1).unwrap();
    list(
        &server,
        &mut session,
        MANIFEST.len(),
        Some((SECOND.len(), "\"v2\"")),
    );
    assert_eq!(
        local(&server, || review.approve(&mut session, 0, &source)).err(),
        Some(Failure::Read(ReadError::Changed))
    );
    list(&server, &mut session, MAX_MANIFEST_BYTES + 1, None);
    assert!(!offered(&session, 0));
    let (server, mut session, source, plan) = manifest_only(&root, Some((SECOND.len(), "\"v1\"")));
    let review = Playlist::review(&session, 0, plan, 1).unwrap();
    let different_grantor = session.open(0).unwrap().source;
    assert_eq!(source.identity(), different_grantor.identity());
    assert_eq!(
        local(&server, || review.approve(
            &mut session,
            0,
            &different_grantor
        ))
        .err(),
        Some(Failure::Read(ReadError::Changed))
    );
    let (server, mut session, source, plan) = manifest_only(&root, Some((SECOND.len(), "\"v1\"")));
    let review = Playlist::review(&session, 0, plan, 1).unwrap();
    source.revoke_all();
    assert_eq!(
        local(&server, || review.approve(&mut session, 0, &source)).err(),
        Some(Failure::Read(ReadError::Revoked))
    );
    assert_eq!(count(), before);
    scope.finish().unwrap();
}

#[test]
fn foreign_urls_live_playlists_and_segment_redirects_are_never_followed() {
    let (scope, root) = scratch();
    let (foreign, _) = listener();
    let addr = foreign.local_addr().unwrap();
    let count = || fs::read_dir(scope.temporary_root()).unwrap().count();
    let before = count();
    let text = std::str::from_utf8(MANIFEST).unwrap();
    for bad in [
        text.replace(FIRST_NAME, &format!("http://{addr}/other.ts")),
        text.replace("#EXT-X-ENDLIST", ""),
        text.replace(FIRST_NAME, &format!("../{FIRST_NAME}")),
        text.replace(
            "#EXTINF:2.000000,",
            &format!("#EXT-X-KEY:METHOD=AES-128,URI=\"http://{addr}/key\"\n#EXTINF:2.000000,"),
        ),
    ] {
        let (server, review) = listener();
        let mut session = review.approve(7).unwrap();
        list(
            &server,
            &mut session,
            bad.len(),
            Some((SECOND.len(), "\"v1\"")),
        );
        let (_, result) = read_manifest(&root, &server, &mut session, bad.as_bytes());
        assert_eq!(result.err(), Some(Failure::Hls));
        assert_eq!(count(), before);
    }
    let (server, _session, _source, job) = approved(&root);
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{addr}/other.ts\r\nContent-Length: 0\r\n\r\n"
    );
    let range = format!("0-{}", FIRST.len() - 1);
    let result = exchange_series(
        &server,
        &[(FIRST_NAME, &range, redirect.as_bytes())],
        || {},
        || job.run(root),
    );
    assert!(result.is_err());
    assert_eq!(
        foreign.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(count(), before);
    scope.finish().unwrap();
}

#[test]
fn cancellation_and_changed_digest_stop_before_the_next_request_and_remove_the_stage() {
    let (scope, root) = scratch();
    let count = || fs::read_dir(scope.temporary_root()).unwrap().count();
    let before = count();
    let (server, mut session, source, job) = approved(&root);
    let unrelated = session.open(1).unwrap();
    let reader = unrelated
        .source
        .grant(ReadPurpose::Open, 0..unrelated.size, unrelated.expires)
        .unwrap();
    let range = format!("0-{}", FIRST.len() - 1);
    let result = exchange_series(
        &server,
        &[(FIRST_NAME, &range, &[])],
        || source.revoke_all(),
        || job.run(root.clone()),
    );
    assert!(result.is_err());
    reader.check().unwrap();
    assert_eq!(count(), before);

    let (server, _session, _source, job) = approved(&root);
    let mut damaged = FIRST.to_vec();
    *damaged.last_mut().unwrap() ^= 1;
    let (range, wire) = response(&damaged);
    let result = exchange_series(
        &server,
        &[(FIRST_NAME, &range, &wire)],
        || {},
        || job.run(root),
    );
    assert_eq!(result.err(), Some(Failure::Read(ReadError::Changed)));
    assert_eq!(count(), before);
    scope.finish().unwrap();
}

#[test]
fn approved_segments_play_locally_and_release_only_after_the_decoder_has_stopped() {
    let (scope, root) = scratch();
    let (server, session, source, job) = approved(&root);
    let (first, a) = response(FIRST);
    let (last, b) = response(SECOND);
    let result = exchange_series(
        &server,
        &[(FIRST_NAME, &first, &a), (SECOND_NAME, &last, &b)],
        || {},
        || job.run(root),
    )
    .unwrap();
    let Prepared::Input(input) = result else {
        panic!("no private stage")
    };
    let path = input.path.clone();
    assert!(path.starts_with(scope.temporary_root().canonicalize().unwrap()));
    assert_eq!(fs::read(&path).unwrap(), [FIRST, SECOND].concat());
    assert_eq!(path.extension().unwrap(), "part");
    let (_withdrawal, cancel) = withdrawal(&source).unwrap();
    input.check().unwrap();
    let mut player = Player::default();
    let request = player.open(path.clone()).unwrap();
    let id = request.id();
    let (notify, events) = mpsc::sync_channel(1);
    let media = iris_media::Playback::start(id, request.path().to_owned(), 0, move || {
        let _ = notify.try_send(());
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut frame = false;
    while !frame || player.state().position < Duration::from_millis(50) {
        events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if let Some(update) = media.take() {
            let update = update.unwrap();
            input.grant.check().unwrap();
            frame |= update.frame.is_some();
            assert!(player.observe(update.id, update.state));
        }
    }
    assert_eq!(player.queue_target(), None);
    drop(session);
    cancel.try_recv().unwrap();
    assert_eq!(input.check(), Err(Failure::Read(ReadError::Revoked)));
    assert!(player.failed(id));
    assert!(!player.observe(id, player.state()));
    media.cancel();
    assert!(path.exists());
    media.shutdown().unwrap();
    drop(input);
    assert!(!path.exists());
    scope.finish().unwrap();
}

#[test]
fn bounded_live_hls_window_stages_verified_ts_and_stops_on_revocation() {
    use iris_app::resources::hls::LivePlan;

    let (scope, root) = scratch();
    let count = || fs::read_dir(scope.temporary_root()).unwrap().count();
    let before = count();

    let live_manifest = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:7\n#EXTINF:2.000000,\n{FIRST_NAME}\n#EXTINF:2.000000,\n{SECOND_NAME}\n"
    );
    let (server, review) = listener();
    let mut session = review.approve(7).unwrap();
    list(
        &server,
        &mut session,
        live_manifest.len(),
        Some((SECOND.len(), "\"v1\"")),
    );
    let manifest_file = session.open(0).unwrap();
    let manifest_grant = manifest_file
        .source
        .grant(
            ReadPurpose::Open,
            0..manifest_file.size,
            manifest_file.expires,
        )
        .unwrap();
    let (m_range, m_wire) = response(live_manifest.as_bytes());
    let plan = exchange_series(
        &server,
        &[(ROOT, &m_range, &m_wire)],
        || {},
        || LivePlan::open(manifest_grant),
    )
    .unwrap();
    assert_eq!(plan.sequence(), 7);
    assert_eq!(
        plan.names(),
        &[FIRST_NAME.to_owned(), SECOND_NAME.to_owned()]
    );

    // Open the two listed segments from the same directory (indices 3 = FIRST, 2 = SECOND).
    let seg1 = session.open(3).unwrap();
    let seg2 = session.open(2).unwrap();
    let h1 = seg1
        .source
        .grant(ReadPurpose::Open, 0..seg1.size, seg1.expires)
        .unwrap();
    let h2 = seg2
        .source
        .grant(ReadPurpose::Open, 0..seg2.size, seg2.expires)
        .unwrap();
    let live = plan.approve_window(vec![h1, h2]).unwrap();
    let (r1, w1) = response(FIRST);
    let (r2, w2) = response(SECOND);
    let staged = exchange_series(
        &server,
        &[(FIRST_NAME, &r1, &w1), (SECOND_NAME, &r2, &w2)],
        || {},
        || super::super::input::prepare_live(root, Box::new(live)),
    )
    .unwrap();
    let path = staged.path.clone();
    assert_eq!(fs::read(&path).unwrap(), [FIRST, SECOND].concat());
    staged.check().unwrap();
    drop(session);
    assert_eq!(staged.check(), Err(Failure::Read(ReadError::Revoked)));
    drop(staged);
    assert!(!path.exists());
    assert_eq!(count(), before);
    scope.finish().unwrap();
}

#[test]
fn verified_split_audio_video_tracks_enforce_digest_and_shared_revocation() {
    use iris_app::resources::hls::SplitTracks;

    let (server, review) = listener();
    let mut session = review.approve(7).unwrap();
    list(
        &server,
        &mut session,
        MANIFEST.len(),
        Some((SECOND.len(), "\"v1\"")),
    );
    let video = session.open(3).unwrap();
    let audio = session.open(2).unwrap();
    let vh = video
        .source
        .grant(ReadPurpose::Open, 0..video.size, video.expires)
        .unwrap();
    let ah = audio
        .source
        .grant(ReadPurpose::Open, 0..audio.size, audio.expires)
        .unwrap();
    let split = SplitTracks::approve(vh, ah).unwrap();
    let (r1, w1) = response(FIRST);
    let (r2, w2) = response(SECOND);
    let video_digest = FIRST_NAME.strip_suffix(".ts").unwrap();
    let audio_digest = SECOND_NAME.strip_suffix(".ts").unwrap();
    let (v_bytes, a_bytes) = exchange_series(
        &server,
        &[(FIRST_NAME, &r1, &w1), (SECOND_NAME, &r2, &w2)],
        || {},
        || split.read_verified(video_digest, audio_digest, || Ok(())),
    )
    .unwrap();
    assert_eq!(v_bytes, FIRST);
    assert_eq!(a_bytes, SECOND);

    // Revoking the audio track immediately revokes the paired split session too.
    audio.source.revoke_all();
    assert_eq!(split.check(), Err(ReadError::Revoked));
}
