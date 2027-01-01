use super::*;

#[test]
fn watched_uses_half_open_bins_and_never_fills_gaps_between_runs() {
    let t = Duration::from_secs;
    let mut watched = Watched::default();
    for (a, b) in [
        (63, 65),
        (64, 69),
        (1023, 1024),
        (60, 60),
        (128, 8),
        (0, 1025),
    ] {
        watched.mark(t(a), t(b), t(1024));
    }
    assert_eq!(watched.ranges(), [63..69, 1023..1024]);
    let mut other = Watched::default();
    other.mark(t(0), Duration::from_nanos(1), Duration::MAX);
    watched.union(other);
    assert_eq!(watched.ranges(), [0..1, 63..69, 1023..1024]);
    assert_eq!(Watched::from_words(watched.words()), watched);
}

#[test]
fn opening_skip_never_rewinds_and_the_rule_must_leave_one_second() {
    let t = Duration::from_secs;
    let cut = FolderSkip {
        intro_seconds: 20,
        outro_seconds: 10,
    };
    let open = |at, saved| cut.opening_target(t(at), t(100), Some(t(saved)));
    assert_eq!(open(0, 12), Some(t(20)));
    assert_eq!(open(0, 80), Some(t(80)));
    assert_eq!(open(0, 96), Some(t(20)));
    assert_eq!(open(90, 80), None);
    assert_eq!(cut.opening_target(t(0), t(30), None), None);
    assert_eq!(cut.outro(t(30)), None);
    assert_eq!(cut.outro(t(31)), Some(t(21)));
    assert_eq!(
        FolderSkip::default().opening_target(t(0), t(100), Some(t(4))),
        None
    );
    assert_eq!(
        FolderSkip::default().opening_target(t(0), t(100), Some(t(100))),
        None
    );
}

#[test]
fn links_require_same_verified_media_and_an_in_range_time() {
    let digest = "01ab".repeat(16);
    let raw = format!("#t=3001&media={digest}");
    let link = TimeLink::parse(&raw).unwrap();
    assert_eq!(link.to_string(), raw);
    assert_eq!(
        link.seek(&digest, Duration::from_secs(4)),
        Some(Action::Seek(Duration::from_millis(3001)))
    );
    assert_eq!(link.seek(&digest, Duration::from_secs(3)), None);
    assert_eq!(link.seek(&"aa".repeat(32), Duration::from_secs(4)), None);
    assert!(!TimeLink::parse("#t=1").unwrap().matches(&digest));
    for bad in [
        "#t=+1",
        "#t=1.2",
        "#t=-1",
        "#t=",
        "#t=18446744073709551616",
        "#t=1&media=bad",
        "#t=1&media=",
        &format!("{raw}&extra=2"),
    ] {
        assert_eq!(TimeLink::parse(bad), None, "{bad}");
    }
}

#[test]
fn photo_points_need_a_digest_and_stay_inside_the_picture() {
    let digest = "01ab".repeat(16);
    for (x, y) in [(0, 0), (2500, 7499), (PointLink::UNIT, PointLink::UNIT)] {
        let raw = format!("#p={x},{y}&media={digest}");
        let link = PointLink::parse(&raw).unwrap();
        assert_eq!((link.x, link.y, link.media.as_str()), (x, y, &*digest));
        assert_eq!(link.to_string(), raw);
    }
    for at in [
        "10001,1", "1,10001", "65536,1", "-1,1", "+1,1", "1.5,1", "1, 1", "1", "1,", ",1", ",",
        "1,2,3",
    ] {
        let bad = format!("#p={at}&media={digest}");
        assert_eq!(PointLink::parse(&bad), None, "{bad}");
    }
    for bad in [
        "#p=1,1".to_owned(),
        "#p=1,1&media=".to_owned(),
        "#p=1,1&media=bad".to_owned(),
        format!("#p=1,1&media={}", digest.to_uppercase()),
        format!("#p=1,1&media={digest}&extra=2"),
        format!("#t=1,1&media={digest}"),
        format!("p=1,1&media={digest}"),
    ] {
        assert_eq!(PointLink::parse(&bad), None, "{bad}");
    }
}

#[test]
fn time_marker_encode_rejects_control_and_line_separator_labels() {
    let digest = "01ab".repeat(16);
    let mk = |label: &str| TimeMarker {
        id: "m1".into(),
        position_ms: 500,
        label: label.into(),
        color: None,
    };
    assert!(TimeMarker::encode(&digest, &[mk("line1\n\tline2")]).is_some());
    for bad in [
        "bad\0nul",
        "bad\rcr",
        "del\x7fx",
        "sep\u{2028}x",
        "sep\u{2029}y",
    ] {
        assert!(TimeMarker::encode(&digest, &[mk(bad)]).is_none(), "{bad:?}");
    }
}

#[test]
fn imported_progress_and_playback_share_the_same_exact_time_and_coverage() {
    use crate::library::{ContentId, ContentRevision, MediaKey, ProfileId};

    let key = MediaKey {
        profile: ProfileId(9),
        content: ContentId(27),
        revision: ContentRevision(4),
    };
    assert_eq!(progress_key(key), "progress/9/27/4");
    let mut record = vec![1, 8, 0, 0, 0, 0, 0, 0, 0, 189, 2, 0, 0];
    record.extend([0, 4, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0]);
    record.extend([0u8; 128]);
    record[25] = 3;
    record[152] = 128;
    let mut words = [0; 16];
    words[0] = 3;
    words[15] = 1 << 63;
    let point = Progress {
        position: Duration::new(8, 701),
        duration: Duration::new(1024, 2),
        watched: Watched::from_words(words),
    };
    assert_eq!(
        decode_progress(&record).as_deref(),
        Some([point].as_slice())
    );
    assert_eq!(encode_progress(&[point]), Some(record));
    let other = Progress {
        position: Duration::ZERO,
        ..point
    };
    let pair = encode_progress(&[point, other]).unwrap();
    assert_eq!(decode_progress(&pair).unwrap(), [point, other]);
    assert!(encode_progress(&[]).is_none());
    assert!(encode_progress(&[point; 65]).is_none());
    assert!(
        encode_progress(&[Progress {
            position: Duration::MAX,
            ..point
        }])
        .is_none()
    );
    assert!(
        encode_progress(&[Progress {
            duration: Duration::ZERO,
            ..other
        }])
        .is_none()
    );
}
