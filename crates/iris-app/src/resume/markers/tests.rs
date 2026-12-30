use super::super::ColorLabel;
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
    let metadata = markers.ffmetadata(&chapters).unwrap();
    assert!(metadata.starts_with(&format!(";FFMETADATA1\nmedia={digest}\n")));
    assert_eq!(metadata.matches("\nSTART=3005\n").count(), 2);
    assert!(metadata.contains("START=1050\nEND=3005\n"));
    assert!(metadata.contains("分段\\\\\\#\\;\\\n\\=x"));
    assert!(markers.remove("first"));
    assert_eq!(markers.seek(key(), "first"), None);
    assert!(markers.seek(key(), "second").is_some());
}

#[test]
fn markdown_preserves_marker_whitespace_without_creating_extra_links_or_headings() {
    let digest = "bc".repeat(32);
    let mut markers = Markers::new(key(), &digest, Duration::from_secs(8)).unwrap();
    let label = "  文 A  B\t&#9;\n# 标题\n![图](#t=7) <b> \\ ";
    assert!(markers.insert(TimeMarker {
        id: "m".into(),
        position_ms: 3005,
        label: label.into(),
        color: Some(ColorLabel::Blue),
    }));
    let text = markers.markdown("  Title  ", &[]);
    let target = format!("#t=3005&media={digest}");
    let escaped =
        r"&#32;&#32;文 A&#32;&#32;B&#9;\&\#9\;&#10;\# 标题&#10;\!\[图\]\(\#t\=7\) \<b\> \\&#32;";
    assert_eq!(
        text,
        format!("# Title\n\n## Markers\n- [00:03.005]({target}) [blue] {escaped}\n")
    );
    assert_eq!(text.matches("#t=").count(), 1);
    let link = text.split_once("](").unwrap().1.split_once(')').unwrap().0;
    let verified = TimeLink::parse(link).unwrap();
    assert_eq!(
        verified.seek(&digest, Duration::from_secs(8)),
        Some(Action::Seek(Duration::from_millis(3005)))
    );
    assert!(
        verified
            .seek(&"ab".repeat(32), Duration::from_secs(8))
            .is_none()
    );
    assert_eq!(markers.items()[0].label, label);
    assert_eq!(markdown_text("\u{3000}", "Marker"), "\u{3000}");
    assert_eq!(markdown_text("", "Marker"), "Marker");
}

#[test]
fn ffmetadata_preserves_tabs_and_whitespace_only_labels_as_literal_title_values() {
    let digest = "cb".repeat(32);
    let mut markers = Markers::new(key(), &digest, Duration::from_secs(8)).unwrap();
    for (id, label) in [("a", "  甲\t乙\\#;=\n[CHAPTER]\nSTART=1  "), ("b", "\t \n")] {
        assert!(markers.insert(TimeMarker {
            id: id.into(),
            position_ms: 3005,
            label: label.into(),
            color: None,
        }));
    }
    let chapter = "\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=3005\nEND=3005\n";
    let first = "  甲\t乙\\\\\\#\\;\\=\\\n[CHAPTER]\\\nSTART\\=1  ";
    let second = "\t \\\n";
    assert_eq!(
        markers.ffmetadata(&[]).unwrap(),
        format!(";FFMETADATA1\nmedia={digest}\n{chapter}title={first}\n{chapter}title={second}\n")
    );
}

#[test]
fn ffmetadata_does_not_append_a_continuation_to_a_final_escaped_backslash() {
    let mut markers = Markers::new(key(), &"fa".repeat(32), Duration::from_secs(5)).unwrap();
    for (id, label) in [("a", "甲\\"), ("b", "乙\\\\")] {
        assert!(markers.insert(TimeMarker {
            id: id.into(),
            position_ms: 100,
            label: label.into(),
            color: None,
        }));
    }
    let before = markers.items().to_vec();
    assert!(markers.ffmetadata(&[]).is_none());
    assert_eq!(markers.items(), before);
    let document = markers.markdown("导出", &[]);
    assert_eq!(document.matches("#t=100&media=").count(), 2);
    assert!(document.contains("甲\\\\\n"));
    assert!(document.ends_with("乙\\\\\\\\\n"));

    assert!(markers.remove("a"));
    let output = markers
        .ffmetadata(&[(0, "甲\\ "), (5001, "out of range")])
        .unwrap();
    assert!(output.contains("title=甲\\\\ \n\n[CHAPTER]\n"));
    assert!(output.ends_with("title=乙\\\\\\\\"));
    assert_eq!(output.matches("[CHAPTER]").count(), 2);
    // A later chapter (including a tie) makes the same marker nonfinal.
    assert!(markers.ffmetadata(&[(100, "")]).is_none());
    assert!(markers.ffmetadata(&[(101, "")]).is_none());
}

#[test]
fn ffmetadata_checks_the_actual_encoded_title_after_filtering_and_sorting() {
    let markers = Markers::new(key(), &"09".repeat(32), Duration::from_secs(3)).unwrap();
    for suffix in ["\\", "\\\\", "\\\u{202e}"] {
        let unsafe_title = format!("早{suffix}");
        assert!(
            markers
                .ffmetadata(&[(2000, "末"), (1000, &unsafe_title)])
                .is_none()
        );
    }
    let output = markers
        .ffmetadata(&[(3000, "末\\"), (1000, "换行\\\n"), (2000, "制表\\\t")])
        .unwrap();
    assert_eq!(output.matches("[CHAPTER]").count(), 3);
    assert!(output.contains("title=换行\\\\\\\n\n\n[CHAPTER]\n"));
    assert!(output.contains("title=制表\\\\\t\n\n[CHAPTER]\n"));
    assert!(output.ends_with("title=末\\\\"));
}
