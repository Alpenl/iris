//! Match two real WebDAV selections, not just two handles made from bytes.
//! An identical address and validator never replace a window's authority.
use super::*;
use crate::ui::sources::{Review, session::tests::exchange_series};

fn second_window(server: &TcpListener, size: u64) -> (Session, ReadSource, ReadHandle) {
    let url = format!("http://{}/dav", server.local_addr().unwrap());
    let (mut session, _) = select_at(server, Review::new(&url).unwrap(), 7, size, "v1");
    let file = session.open(0).unwrap();
    let grant = file
        .source
        .grant(ReadPurpose::Open, 0..size, file.expires)
        .unwrap();
    (session, file.source, grant)
}

#[test]
fn a_blocked_window_can_disconnect_without_stalling_or_retiring_the_other_stage() {
    let (scope, root) = scratch();
    let count = || fs::read_dir(scope.temporary_root()).unwrap().count();
    let initial = count();
    let bytes = pcm();
    let size = bytes.len() as u64;
    let (server, left, first, a) = selected(size);
    let (right, second, b) = second_window(&server, size);
    assert_ne!(left.id(), right.id());
    assert!(!a.same_authority(&b));
    assert!(!a.cacheable() && !b.cacheable());
    let (_watch_left, stopped_left) = withdrawal(&first).unwrap();
    let (_watch_right, stopped_right) = withdrawal(&second).unwrap();
    let (range, wire) = response(&bytes);
    let mut live = None;
    // The outer socket stays open and entirely silent. The second window
    // must finish a distinct GET before the first is allowed to cancel.
    let stopped = exchange_bytes(
        &server,
        &range,
        &[],
        || {
            live = Some(
                exchange_bytes(&server, &range, &wire, || {}, || prepare(root.clone(), b)).unwrap(),
            );
            drop(left);
            stopped_left.try_recv().unwrap();
        },
        || prepare(root.clone(), a),
    );
    assert_eq!(stopped.err(), Some(Failure::Read(ReadError::Revoked)));
    let live = live.unwrap();
    assert_eq!(count(), initial + 1);
    live.check().unwrap();
    assert_eq!(fs::read(&live.path).unwrap(), bytes);
    assert!(matches!(
        stopped_right.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    ));
    drop(right);
    stopped_right.try_recv().unwrap();
    assert_eq!(live.check(), Err(Failure::Read(ReadError::Revoked)));
    drop(live);
    assert_eq!(count(), initial);
    scope.finish().unwrap();
}

#[test]
fn a_changed_last_range_discards_only_its_private_stage_and_never_borrows_a_live_prefix() {
    let (scope, root) = scratch();
    let count = || fs::read_dir(scope.temporary_root()).unwrap().count();
    let initial = count();
    let bytes = large_pcm();
    let size = bytes.len() as u64;
    let first = format!("0-{}", MAX_READ_BYTES - 1);
    let tail = format!("{MAX_READ_BYTES}-{}", size - 1);
    let reply = |range: &str, tag: &str, body: &[u8]| {
        let mut response = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {range}/{size}\r\n\
             ETag: \"{tag}\"\r\nContent-Length: {}\r\nCache-Control: private, max-age=60\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response
    };
    let start = reply(&first, "v1", &bytes[..MAX_READ_BYTES]);
    let end = reply(&tail, "v1", &bytes[MAX_READ_BYTES..]);
    let (server, left, _, a) = selected(size);
    let (right, source, b) = second_window(&server, size);
    let play = |grant, last: &[u8]| {
        exchange_series(
            &server,
            &[("opaque", &first, &start), ("opaque", &tail, last)],
            || {},
            || prepare(root.clone(), grant),
        )
    };
    let live = play(a, &end).unwrap();
    assert_eq!(count(), initial + 1);
    let (_watch, stopped) = withdrawal(&source).unwrap();
    let changed = reply(&tail, "v2", &bytes[MAX_READ_BYTES..]);
    assert_eq!(
        play(b, &changed).err(),
        Some(Failure::Read(ReadError::Changed))
    );
    stopped.try_recv().unwrap();
    assert_eq!(count(), initial + 1);
    assert!(
        source
            .grant(ReadPurpose::Open, 0..size, right.expires)
            .is_err()
    );
    live.check().unwrap();
    assert_eq!(fs::read(&live.path).unwrap(), bytes);
    drop(right);
    live.check().unwrap();
    drop(left);
    assert_eq!(live.check(), Err(Failure::Read(ReadError::Revoked)));
    drop(live);
    assert_eq!(count(), initial);
    scope.finish().unwrap();
}
