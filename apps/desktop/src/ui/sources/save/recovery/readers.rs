//! Two explicitly chosen outputs. A validated response may serve at most
//! one of them when no-store or Vary is discovered during the GET.
use super::*;
use crate::ui::sources::session::tests::{exchange_bytes, exchange_series};
use iris_app::download::DownloadStep;
use std::fs;

const SIZE: u64 = 3;
const RANGE: &str = "0-2";

fn start(file: &Selection, target: &Path) -> Download {
    let deadline = file.expires.min(Instant::now() + Duration::from_secs(5));
    let grant = file
        .source
        .grant(ReadPurpose::Download, 0..SIZE, deadline)
        .unwrap();
    Download::start(
        ProfileMode::Normal,
        grant,
        NewFile::selected(target).unwrap(),
        None,
    )
    .unwrap()
}

#[test]
fn first_non_reusable_response_belongs_to_one_live_save_even_when_the_second_get_is_denied() {
    for policy in ["no-store", "private, max-age=60\r\nVary: Accept-Language"] {
        let (server, review) = listener();
        let (_session, file) = select_at(&server, review, 7, SIZE, "v1");
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("one"), dir.path().join("two"));
        let (mut a, mut b) = (start(&file, &first), start(&file, &second));
        let body = reply(RANGE, SIZE, "abc", policy);
        let denied = b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n";
        let (left, right) = exchange_series(
            &server,
            &[
                ("opaque", RANGE, body.as_bytes()),
                ("opaque", RANGE, denied),
            ],
            || {},
            || a.advance_together(&mut b),
        );
        assert!(
            matches!(left, Ok(DownloadStep::Saved { bytes: SIZE, .. })),
            "{left:?}"
        );
        assert_eq!(right, Err(DownloadError::Read(ReadError::Denied)));
        file.source.clear_cache();
        assert_eq!(fs::read(first).unwrap(), b"abc");
        assert!(!second.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

#[test]
fn cancelled_peer_never_forces_a_live_save_to_repeat_the_non_reusable_get() {
    for cancel_left in [true, false] {
        let (server, review) = listener();
        let (_session, file) = select_at(&server, review, 7, SIZE, "v1");
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("one"), dir.path().join("two"));
        let (mut a, mut b) = (start(&file, &first), start(&file, &second));
        let owner = if cancel_left {
            a.cancellation()
        } else {
            b.cancellation()
        };
        let body = reply(RANGE, SIZE, "abc", "no-store");
        let (left, right) = exchange_bytes(
            &server,
            RANGE,
            body.as_bytes(),
            || {
                owner.cancel();
            },
            || a.advance_together(&mut b),
        );
        let (stopped, saved, path) = if cancel_left {
            (left, right, second)
        } else {
            (right, left, first)
        };
        assert_eq!(stopped, Err(DownloadError::Read(ReadError::Revoked)));
        assert!(
            matches!(saved, Ok(DownloadStep::Saved { bytes: SIZE, .. })),
            "{saved:?}"
        );
        assert_eq!(fs::read(path).unwrap(), b"abc");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

#[test]
fn a_conflicting_target_does_not_consume_the_only_response_or_replace_the_new_file() {
    let (server, review) = listener();
    let (_session, file) = select_at(&server, review, 7, SIZE, "v1");
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = (dir.path().join("one"), dir.path().join("two"));
    let (mut a, mut b) = (start(&file, &first), start(&file, &second));
    let body = reply(RANGE, SIZE, "abc", "no-store");
    let (left, right) = exchange_bytes(
        &server,
        RANGE,
        body.as_bytes(),
        || fs::write(&first, b"unrelated").unwrap(),
        || a.advance_together(&mut b),
    );
    assert_eq!(
        left,
        Err(DownloadError::Output(std::io::ErrorKind::AlreadyExists))
    );
    assert!(
        matches!(right, Ok(DownloadStep::Saved { bytes: SIZE, .. })),
        "{right:?}"
    );
    assert_eq!(fs::read(first).unwrap(), b"unrelated");
    assert_eq!(fs::read(second).unwrap(), b"abc");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn an_uncacheable_outage_is_not_a_reason_to_issue_two_automatic_retries() {
    let (server, review) = listener();
    let (_session, file) = select_at(&server, review, 7, SIZE, "v1");
    let dir = tempfile::tempdir().unwrap();
    let mut a = start(&file, &dir.path().join("one"));
    let mut b = start(&file, &dir.path().join("two"));
    let offline =
        "HTTP/1.1 503 Unavailable\r\nCache-Control: no-store\r\nContent-Length: 0\r\n\r\n";
    let failed = Err(DownloadError::WaitingForNetwork);
    assert_eq!(
        exchange(&server, RANGE, offline, || a.advance_together(&mut b)),
        (failed, failed)
    );
    assert_eq!(a.advance(), Err(DownloadError::Closed));
    assert_eq!(b.advance(), Err(DownloadError::Closed));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn matching_range_and_identity_require_the_same_approval_before_sharing() {
    for (same_grant, policy, expected_gets) in [
        (true, "private, max-age=60", 1),
        (false, "private, max-age=60", 2),
        (true, "no-store", 2),
        (true, "private\r\nVary: Accept-Encoding", 2),
    ] {
        let (server, review) = listener();
        let (mut session, file) = select_at(&server, review, 7, SIZE, "v1");
        let separate = session.select(0).unwrap();
        assert_eq!(file.source.identity(), separate.source.identity());
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("one"), dir.path().join("two"));
        let mut a = start(&file, &first);
        let mut b = start(if same_grant { &file } else { &separate }, &second);
        let body = reply(RANGE, SIZE, "abc", policy);
        let requests = vec![("opaque", RANGE, body.as_bytes()); expected_gets];
        let (left, right) =
            exchange_series(&server, &requests, || {}, || a.advance_together(&mut b));
        assert!(
            matches!(left, Ok(DownloadStep::Saved { bytes: SIZE, .. })),
            "{left:?}"
        );
        assert_eq!(left, right);
        file.source.clear_cache();
        drop(session);
        assert_eq!(fs::read(first).unwrap(), b"abc");
        assert_eq!(fs::read(second).unwrap(), b"abc");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
