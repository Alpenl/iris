//! Exercise the public SDK with the same blob ownership rules as a guest.
use iris_plugin_sdk::{
    api::v2::{
        ErrorCode, Generation, HostCommand, Id, WireU64,
        enhance::{TIMED_TEXT_MAX_BYTES, TIMED_TEXT_MAX_SEGMENTS, TimedTextSegment},
    },
    testing::MockHost,
    ui::playback::set_timed_text,
};

#[test]
fn invalid_track_does_not_allocate_an_orphan_blob() {
    let mut host = MockHost::default();
    let generation = Generation {
        media: Id(3),
        seek: Id(1),
        context: Id(2),
    };
    let row = TimedTextSegment {
        segment_id: "cue".into(),
        start_ms: WireU64(0),
        end_ms: WireU64(1000),
        text: "Test".into(),
        translation: None,
    };
    let rows = std::slice::from_ref(&row);
    for (media, track, revision, input) in [
        (Id(4), "notes", Id(1), rows),
        (Id(3), "notes", Id(0), rows),
        (Id(3), "", Id(1), rows),
        (Id(3), "notes", Id(1), &[][..]),
    ] {
        assert!(matches!(
            set_timed_text(&mut host, media, generation, track, revision, input),
            Err(ErrorCode::InvalidArgument)
        ));
    }
    for too_large in [
        vec![row.clone(); TIMED_TEXT_MAX_SEGMENTS + 1],
        vec![TimedTextSegment {
            text: "x".repeat(TIMED_TEXT_MAX_BYTES),
            ..row.clone()
        }],
    ] {
        assert!(matches!(
            set_timed_text(&mut host, Id(3), generation, "notes", Id(1), &too_large),
            Err(ErrorCode::QuotaExceeded)
        ));
    }
    assert!(host.blobs.is_empty());
    let command = set_timed_text(&mut host, Id(3), generation, "notes", Id(1), rows).unwrap();
    let HostCommand::SetTimedText { segments, .. } = command else {
        panic!("expected text attachment")
    };
    assert_eq!(host.blobs.len(), 1);
    assert_eq!(host.blobs[&segments], serde_json::to_vec(rows).unwrap());
}
