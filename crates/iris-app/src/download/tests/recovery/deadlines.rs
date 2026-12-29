//! One real exact GET with two independent deadlines. A server-side EOF
//! must never make a blocked client appear to have noticed expiration.
use super::*;

fn short(source: &ReadSource, path: &Path) -> (Download, Instant) {
    let end = Instant::now() + Duration::from_millis(600);
    let reader = source
        .grant(ReadPurpose::Download, 0..source.size(), end)
        .unwrap();
    let task = Download::start(
        ProfileMode::Normal,
        reader,
        NewFile::selected(path).unwrap(),
        None,
    )
    .unwrap();
    (task, end)
}

fn wait_until(end: Instant) {
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        std::thread::park_timeout(left);
    }
}

#[test]
fn withdrawing_the_long_reader_closes_a_silent_get_at_the_remaining_deadline() {
    for body_started in [false, true] {
        let server = listener();
        let dir = tempdir().unwrap();
        let source = selected(&server, ID, 6);
        let a = dir.path().join("short");
        let b = dir.path().join("long");
        let mut long = start(&source, &b);
        let cancel = long.cancellation();
        let (mut first, end) = short(&source, &a);
        let response = partial("0-5", 6, b"abcdef");
        let (early, late) = exchange_when(
            &server,
            "0-5",
            |reader, writer| {
                if body_started {
                    writer.write_all(&response[..response.len() - 3]).unwrap();
                }
                assert!(Instant::now() < end);
                assert!(cancel.cancel());
                // The existing 2s socket limit is much shorter than the original
                // 10s grant. Keep this peer open until the client disconnects.
                match reader.read(&mut [0]) {
                    Ok(0) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                        ) => {}
                    outcome => panic!("last grant expired without client disconnect: {outcome:?}"),
                }
                assert!(Instant::now() >= end);
            },
            || {
                if body_started {
                    first.advance_together(&mut long)
                } else {
                    let (late, early) = long.advance_together(&mut first);
                    (early, late)
                }
            },
        );
        assert_eq!(early, Err(DownloadError::Read(ReadError::Expired)));
        assert_eq!(late, Err(DownloadError::Read(ReadError::Revoked)));
        assert!(!a.exists() && !b.exists());
        // No unsolicited retry and no partial range committed. An explicit
        // fresh grant from the unchanged authority may retry the whole block.
        let paused = first.pause().unwrap();
        assert_eq!(paused.confirmed(), 0);
        let mut retry = paused.resume(ProfileMode::Normal, grant(&source)).unwrap();
        assert!(matches!(
            exchange(&server, "0-5", &response, || retry.advance()),
            Ok(DownloadStep::Saved { bytes: 6, .. })
        ));
        assert_eq!(
            read_regular_file_bounded(&a, 6).unwrap().unwrap(),
            b"abcdef"
        );
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }
}

#[test]
fn early_expiry_or_withdrawal_does_not_restart_the_live_readers_get() {
    for withdraw in [false, true] {
        let server = listener();
        let dir = tempdir().unwrap();
        let source = selected(&server, ID, 6);
        let a = dir.path().join("short");
        let b = dir.path().join("long");
        let mut long = start(&source, &b);
        let (mut first, end) = short(&source, &a);
        let cancel = first.cancellation();
        let response = partial("0-5", 6, b"abcdef");
        let split = if withdraw { response.len() - 3 } else { 0 };
        let (late, early) = exchange_when(
            &server,
            "0-5",
            |_, writer| {
                writer.write_all(&response[..split]).unwrap();
                assert!(Instant::now() < end);
                if withdraw {
                    assert!(cancel.cancel());
                }
                wait_until(end + Duration::from_millis(100));
                writer.write_all(&response[split..]).unwrap();
            },
            || long.advance_together(&mut first),
        );
        let reason = if withdraw {
            ReadError::Revoked
        } else {
            ReadError::Expired
        };
        assert_eq!(early, Err(DownloadError::Read(reason)));
        assert!(
            matches!(late, Ok(DownloadStep::Saved { bytes: 6, .. })),
            "{late:?}"
        );
        drop(first);
        assert!(!a.exists());
        assert_eq!(
            read_regular_file_bounded(&b, 6).unwrap().unwrap(),
            b"abcdef"
        );
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }
}
