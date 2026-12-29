use super::*;
use iris_core::library::{ContentId, ContentRevision, ProfileId};

fn key() -> MediaKey {
    MediaKey {
        profile: ProfileId(1),
        content: ContentId(2),
        revision: ContentRevision(3),
    }
}

#[test]
fn invalid_marker_edits_never_replace_or_hide_an_existing_target() {
    let mut markers = Markers::new(key(), &"ab".repeat(32), Duration::from_secs(2)).unwrap();
    let row = TimeMarker {
        id: "x".into(),
        position_ms: 1,
        label: "原文".into(),
        color: Some(ColorLabel::Gray),
    };
    assert!(markers.insert(row.clone()));
    for (id, label, ms) in [
        ("x", "duplicate", 2),
        ("y", "too late", 2001),
        ("bad/id", "x", 1),
        ("y", "\u{202e}", 1),
        ("y", "\u{feff}", 1),
        ("y", &"文".repeat(86), 1),
    ] {
        assert!(!markers.insert(TimeMarker {
            id: id.into(),
            position_ms: ms,
            label: label.into(),
            color: None
        }));
    }
    assert_eq!(markers.items(), [row]);
}

#[test]
fn duplicate_times_keep_distinct_ids_in_selection_and_both_exports() {
    let digest = "ab".repeat(32);
    let mut markers = Markers::new(key(), &digest, Duration::from_secs(10)).unwrap();
    for (id, label) in [("second", "分段\\#;\n=x"), ("first", "[转](evil)")] {
        assert!(markers.insert(TimeMarker {
            id: id.into(),
            position_ms: 3005,
            label: label.into(),
            color: None
        }));
    }
    assert_eq!(markers.neighbor("first", true).unwrap().id, "second");
    assert_eq!(markers.neighbor("second", false).unwrap().id, "first");
    assert_eq!(
        markers.seek(key(), "first"),
        Some(Action::Seek(Duration::from_millis(3005)))
    );
    assert_eq!(
        markers.seek(
            MediaKey {
                revision: ContentRevision(99),
                ..key()
            },
            "first"
        ),
        None
    );
    let chapters = [(1050, "片头")];
    let text = markers.markdown("Title", &chapters);
    assert_eq!(text.matches(&format!("#t=3005&media={digest}")).count(), 2);
    assert!(!text.contains("[转](evil)"));
    let metadata = markers.ffmetadata(&chapters);
    assert!(metadata.starts_with(&format!(";FFMETADATA1\nmedia={digest}\n")));
    assert_eq!(metadata.matches("\nSTART=3005\n").count(), 2);
    assert!(metadata.contains("START=1050\nEND=3005\n"));
    assert!(metadata.contains("分段\\\\\\#\\;\\\n\\=x"));
    assert!(markers.remove("first"));
    assert_eq!(markers.seek(key(), "first"), None);
    assert!(markers.seek(key(), "second").is_some());
}
