//! Real WebDAV selection, strict HTTP byte range, staged private file and
//! a software-output player with silent PCM. No outside service or account.
use super::*;
use crate::{
    startup::Scope,
    ui::sources::session::tests::{
        exchange_bytes, listener,
        save::{local, select_at},
    },
};
use input::Scratch;
use iris_app::{
    Player,
    resources::{MAX_READ_BYTES, ReadHandle, ResourceId},
};
use std::{fs, net::TcpListener, sync::mpsc, time::Duration};

mod readers;

pub(super) fn scratch() -> (Scope, Scratch) {
    let scope = Scope::acquire(Mode::Normal).unwrap();
    let root = SourceRoot::capture(&scope)
        .for_window(Mode::Normal)
        .unwrap();
    (scope, root)
}

fn selected(size: u64) -> (TcpListener, Session, ReadSource, ReadHandle) {
    let (server, review) = listener();
    let (mut session, _) = select_at(&server, review, 7, size, "v1");
    let file = session.open(0).unwrap();
    let grant = file
        .source
        .grant(ReadPurpose::Open, 0..size, file.expires)
        .unwrap();
    assert!(!grant.cacheable());
    (server, session, file.source, grant)
}

fn pcm() -> Vec<u8> {
    let mut pcm = b"RIFF".to_vec();
    pcm.extend_from_slice(&32_036u32.to_le_bytes());
    pcm.extend_from_slice(
        b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data",
    );
    pcm.extend_from_slice(&32_000u32.to_le_bytes());
    pcm.resize(32_044, 0);
    pcm
}

pub(super) fn response(bytes: &[u8]) -> (String, Vec<u8>) {
    let size = bytes.len();
    let range = format!("0-{}", size - 1);
    let mut wire = format!("HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes {range}/{size}\r\nContent-Length: {size}\r\nCache-Control: no-store\r\n\r\n").into_bytes();
    wire.extend_from_slice(bytes);
    (range, wire)
}

#[test]
fn webdav_pcm_advances_the_real_player_and_revocation_stops_delivery_before_cleanup() {
    let (scope, root) = scratch();
    let bytes = pcm();
    let (server, session, source, grant) = selected(bytes.len() as u64);
    let (range, wire) = response(&bytes);
    let input = exchange_bytes(&server, &range, &wire, || {}, || prepare(root, grant)).unwrap();
    let path = input.path.clone();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(path.starts_with(scope.temporary_root().canonicalize().unwrap()));
    assert!(
        !path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("opaque")
    );
    assert!(
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".part")
    );
    let (_withdrawal, cancel) = withdrawal(&source).unwrap();
    input.check().unwrap();
    let mut player = Player::default();
    let request = player.open(path.clone()).unwrap();
    let id = request.id();
    let (notify, events) = mpsc::sync_channel(1);
    let wake = move || {
        let _ = notify.try_send(());
    };
    // Exercise the platform AO explicitly on provisioned machines. Never
    // retry a real-device failure against the timed sink.
    let input_path = request.path().to_owned();
    let media = if std::env::var_os("IRIS_TEST_SYSTEM_AUDIO").is_some() {
        iris_media::Playback::start(id, input_path, 0, wake)
    } else {
        iris_media::Playback::start_with_test_clock(id, input_path, wake)
    }
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while player.state().position < Duration::from_millis(50) {
        events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if let Some(update) = media.take() {
            let update = update.unwrap();
            input.grant.check().unwrap();
            assert!(player.observe(update.id, update.state));
        }
    }
    assert_eq!(player.state().duration, Some(Duration::from_secs(2)));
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
fn no_oversize_request_or_persistent_input_on_withdrawal_redirect_or_malformed_media() {
    let (scope, root) = scratch();
    let initial = || fs::read_dir(scope.temporary_root()).unwrap().count();
    let before = initial();
    let (server, _session, _, grant) = selected(MAX_BYTES + 1);
    assert_eq!(
        local(&server, || prepare(root.clone(), grant)).err(),
        Some(Failure::Read(ReadError::LimitExceeded))
    );
    assert_eq!(initial(), before);
    let (server, _session, source, grant) = selected(1024);
    let result = exchange_bytes(
        &server,
        "0-1023",
        b"",
        || source.revoke_all(),
        || prepare(root.clone(), grant),
    );
    assert!(result.is_err());
    assert_eq!(initial(), before);
    let (server, _session, _, grant) = selected(16);
    let (other, _) = listener();
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{}/other\r\nContent-Length: 0\r\n\r\n",
        other.local_addr().unwrap()
    );
    let result = exchange_bytes(
        &server,
        "0-15",
        redirect.as_bytes(),
        || {},
        || prepare(root.clone(), grant),
    );
    assert!(result.is_err());
    assert_eq!(
        other.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(initial(), before);
    let payload = b"RIFF\x26\0\0\0WAVE#EXTM3U\nfile:///another.wav\n";
    let (server, _session, _, grant) = selected(payload.len() as u64);
    let (range, wire) = response(payload);
    let result = exchange_bytes(&server, &range, &wire, || {}, || prepare(root, grant));
    assert_eq!(result.err(), Some(Failure::Format));
    assert_eq!(initial(), before);
    scope.finish().unwrap();
}

#[test]
fn failed_playback_retries_only_the_current_selection_and_retires_a_changed_version() {
    let (scope, root) = scratch();
    let count = || fs::read_dir(scope.temporary_root()).unwrap().count();
    let initial = count();
    let bytes = pcm();
    let (server, mut session, _, first) = selected(bytes.len() as u64);
    let selection = session.selection_key(0);
    let mut row = Some(0);
    let (range, wire) = response(&bytes);
    let play = |grant, data: &[u8]| {
        exchange_bytes(
            &server,
            &range,
            data,
            || {},
            || prepare(root.clone(), grant),
        )
    };
    let retry = |session: &mut Session| {
        let file = session.open(0).unwrap();
        file.source
            .grant(ReadPurpose::Open, 0..file.size, file.expires)
            .unwrap()
    };
    let failed = play(
        first,
        b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n",
    );
    assert_eq!(failed.err(), Some(Failure::Read(ReadError::Transport)));
    assert_eq!(count(), initial);
    assert!(selection.current(Some(&session), row));
    let input = play(retry(&mut session), &wire).unwrap();
    assert_eq!(fs::read(&input.path).unwrap(), bytes);
    drop(input);
    assert_eq!(count(), initial);
    let changed = play(
        retry(&mut session),
        b"HTTP/1.1 412 Changed\r\nContent-Length: 0\r\n\r\n",
    );
    assert_eq!(changed.err(), Some(Failure::Read(ReadError::Changed)));
    assert_eq!(count(), initial);
    assert!(selection.invalidate(&mut session, &mut row));
    assert_eq!(row, None);
    assert!(!offered(&session, 0));
    local(&server, || {
        assert!(session.open(0).is_err());
        assert!(session.select(0).is_err());
    });
    scope.finish().unwrap();
}

#[test]
fn a_download_preview_partial_grant_or_cacheable_reader_is_never_a_playback_input() {
    let (scope, root) = scratch();
    let bytes = pcm();
    let size = bytes.len() as u64;
    let source = ReadSource::from_bytes(
        ResourceId {
            profile: 7,
            account: 0,
            source: 1,
            object: 2,
            revision: 3,
            representation: 0,
        },
        bytes.into(),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let cacheable = source.grant(ReadPurpose::Open, 0..size, deadline).unwrap();
    assert_eq!(
        prepare(root.clone(), cacheable).err(),
        Some(Failure::Read(ReadError::Denied))
    );
    let source = source.no_store();
    for (purpose, start) in [
        (ReadPurpose::Preview, 0),
        (ReadPurpose::Download, 0),
        (ReadPurpose::Open, 1),
    ] {
        let grant = source.grant(purpose, start..size, deadline).unwrap();
        assert_eq!(
            prepare(root.clone(), grant).err(),
            Some(Failure::Read(ReadError::Denied))
        );
    }
    let grant = source.grant(ReadPurpose::Open, 0..size, deadline).unwrap();
    let input = prepare(root, grant).unwrap();
    let path = input.path.clone();
    fs::rename(&path, scope.temporary_root().join("moved")).unwrap();
    fs::write(&path, b"foreign").unwrap();
    assert!(input.check().is_err());
    drop(input);
    assert_eq!(fs::read(&path).unwrap(), b"foreign");
    scope.finish().unwrap();
}

fn large_pcm() -> Vec<u8> {
    let mut bytes = pcm();
    let data_size = MAX_READ_BYTES as u32;
    bytes[4..8].copy_from_slice(&(data_size + 36).to_le_bytes());
    bytes[40..44].copy_from_slice(&data_size.to_le_bytes());
    bytes.resize(MAX_READ_BYTES + 44, 0);
    bytes[MAX_READ_BYTES..].fill(0x5a);
    bytes
}

#[test]
fn bounded_reads_cover_the_last_short_chunk_without_promoting_it_to_an_offline_copy() {
    let (scope, root) = scratch();
    let bytes = large_pcm();
    let size = bytes.len() as u64;
    let source = ReadSource::from_bytes(
        ResourceId {
            profile: 7,
            account: 0,
            source: 1,
            object: 2,
            revision: 3,
            representation: 0,
        },
        bytes.clone().into(),
    )
    .no_store();
    let deadline = Instant::now() + Duration::from_secs(5);
    let grant = source.grant(ReadPurpose::Open, 0..size, deadline).unwrap();
    assert_eq!(grant.read_at(0, bytes.len()), Err(ReadError::LimitExceeded));
    let input = prepare(root, grant).unwrap();
    let path = input.path.clone();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(!scope.temporary_root().join(".source-playback").exists());
    source.revoke_all();
    assert_eq!(input.check(), Err(Failure::Read(ReadError::Revoked)));
    drop(input);
    assert!(!path.exists());
    scope.finish().unwrap();
}
