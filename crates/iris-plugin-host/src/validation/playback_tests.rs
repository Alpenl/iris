use super::*;
use crate::RequestTarget;
use iris_api::v2::{
    Capability, Generation, Id,
    source::{MediaDetails, PlaybackStart, PlaylistEntry, ResolvedMedia},
};
use iris_api::{WorkbenchRole, WorkbenchValidationContext, WorkbenchViewDoc};
use serde_json::json;

fn fixture() -> ResolvedMedia {
    serde_json::from_value(json!({
        "stream":{"source":{"mode":"direct_http","primary":{"url":"https://example.org/audio","headers":[]}}},
        "playlist":[
            {"source_id":"feed","entry_id":"a","title":"A"},
            {"source_id":"feed","entry_id":"b","title":"B"},
            {"source_id":"feed","entry_id":"a","title":"A again"}
        ]
    })).unwrap()
}

#[test]
fn index_binds_to_the_resolved_identity_or_ticket_not_the_first_equal_title() {
    let ticket = RequestTarget::Resolve {
        source: "feed".into(),
        entry: "a".into(),
        variant: None,
        next_media: false,
    };
    let private = RequestTarget::Url {
        url: "https://example.org/private".into(),
    };
    let mut media = fixture();
    media.playlist_index = Some(2);
    assert_eq!(playlist_selection(&media, Some(&ticket)), Ok(()));
    assert!(playlist_selection(&media, Some(&private)).is_err());
    media.playlist_index = Some(1);
    assert_eq!(
        playlist_selection(&media, Some(&ticket)),
        Err(ErrorCode::InvalidArgument)
    );
    media.stream.entry_id = Some("b".into());
    assert_eq!(playlist_selection(&media, Some(&ticket)), Ok(()));
    assert!(playlist_selection(&media, Some(&private)).is_err());
    media.stream.source_id = Some("feed".into());
    assert_eq!(playlist_selection(&media, Some(&private)), Ok(()));
    media.playlist[1].details = Some(MediaDetails {
        unavailable_reason: Some("Unavailable".into()),
        ..Default::default()
    });
    assert!(validate_resolved_media(&media).is_err());
    media.playlist_index = Some(3);
    assert!(validate_resolved_media(&media).is_err());
}

#[test]
fn scoped_playback_commands_require_both_declared_features_and_permissions() {
    let grants = |caps: &[Capability]| caps.iter().copied().collect();
    let open = |start| HostCommand::OpenSourceEntry {
        source_id: "feed".into(),
        entry_id: "one".into(),
        variant: None,
        title: None,
        start,
    };
    assert!(!requires_playback_api(&open(None)));
    for seconds in [f64::NAN, f64::INFINITY, -1., 604_801.] {
        assert_eq!(
            command(&open(Some(PlaybackStart::At { seconds }))),
            Err(ErrorCode::InvalidArgument)
        );
    }
    let at_zero = open(Some(PlaybackStart::At { seconds: 0. }));
    assert_eq!(command(&at_zero), Ok(()));
    assert!(requires_playback_api(&at_zero));
    assert!(at_zero.authorized(&grants(&[Capability::MediaSource])));
    assert!(!at_zero.authorized(&grants(&[Capability::ControlPlayback])));
    assert!(serde_json::from_str::<PlaybackStart>(r#"{"kind":"switch","paused":true}"#).is_err());
    let timed = |revision, media| HostCommand::SetTimedText {
        media: Id(media),
        generation: Generation {
            media: Id(1),
            ..Default::default()
        },
        track: "lyrics".into(),
        revision: Id(revision),
        segments: Id(4),
    };
    assert!(command(&timed(0, 1)).is_err());
    assert!(command(&timed(1, 2)).is_err());
    let timed = timed(1, 1);
    assert_eq!(command(&timed), Ok(()));
    assert!(requires_playback_api(&timed));
    assert!(!timed.authorized(&grants(&[
        Capability::UiOverlay,
        Capability::ControlPlayback
    ])));
    for cap in [Capability::MediaSource, Capability::MediaEnhance] {
        assert!(timed.authorized(&grants(&[cap])));
    }

    let queue = |row: PlaylistEntry| HostCommand::QueueAdd {
        items: vec![row],
        play_next: true,
    };
    let mut row = fixture().playlist.remove(0);
    assert!(!requires_playback_api(&queue(row.clone())));
    row.variants.push(iris_api::StreamVariant {
        id: "lossless".into(),
        label: "Lossless".into(),
    });
    let command = queue(row);
    assert!(requires_playback_api(&command));
    assert!(!command.authorized(&grants(&[Capability::ControlPlayback])));
    assert!(!command.authorized(&grants(&[Capability::MediaSource])));
    assert!(command.authorized(&grants(&[
        Capability::MediaSource,
        Capability::ControlPlayback
    ])));
}

#[test]
fn page_and_resolve_extensions_cannot_bypass_validation_or_the_api_floor() {
    let mut page: SourcePage = serde_json::from_value(json!({
        "source_id":"feed", "title":"Test", "entries":[{"id":"row","kind":"audio","name":"Clip"}]
    }))
    .unwrap();
    let provide = |page: &SourcePage| HostCommand::ProvideSourcePage {
        request_id: Id(1),
        page: Box::new(page.clone()),
    };
    assert!(!requires_playback_api(&provide(&page)));
    page.revision = Some("rev1".into());
    assert!(requires_playback_api(&provide(&page)));
    page.revision = None;
    page.entries[0].playback_id = Some("clip".into());
    assert!(requires_playback_api(&provide(&page)));
    for bad in [
        "",
        "..",
        "https://example.org/private",
        "a\\b",
        "a/b",
        "line\nbreak",
    ] {
        page.entries[0].playback_id = Some(bad.into());
        assert!(command(&provide(&page)).is_err(), "{bad:?}");
    }
    page.entries[0].playback_id = None;
    page.entries[0].details = Some(MediaDetails {
        cover_revision: Some("missing".into()),
        ..Default::default()
    });
    assert!(requires_playback_api(&provide(&page)));
    assert!(command(&provide(&page)).is_err());

    let resolved = |media: &ResolvedMedia| HostCommand::ResolveStream {
        request_id: Id(1),
        media: Box::new(media.clone()),
    };
    let mut media = fixture();
    assert!(!requires_playback_api(&resolved(&media)));
    media.default_start = Some(PlaybackStart::Resume);
    assert!(requires_playback_api(&resolved(&media)));
    media.default_start = None;
    media.playlist_index = Some(0);
    assert!(requires_playback_api(&resolved(&media)));
    media.playlist_index = None;
    media.playlist[0].details = Some(MediaDetails {
        creator: Some("line\nbreak".into()),
        ..Default::default()
    });
    assert!(requires_playback_api(&resolved(&media)));
    assert!(command(&resolved(&media)).is_err());
}

#[test]
fn extended_views_check_each_declaration_against_their_own_api_floor() {
    let main = WorkbenchValidationContext::default();
    let aux = WorkbenchValidationContext {
        role: WorkbenchRole::Auxiliary,
        ..Default::default()
    };
    let check = |raw, context: &WorkbenchValidationContext| {
        let doc: WorkbenchViewDoc = serde_json::from_value(raw).unwrap();
        for old in [None, Some("0.0.3"), Some("0.1.2")] {
            let errors = doc.validate_for_api("view.json", context, old).unwrap_err();
            assert_eq!(errors[0].code, "playback_api_version", "{doc:?}");
        }
        doc.validate_for_api("view.json", context, Some(iris_api::PLUGIN_API_VERSION))
            .unwrap()
    };
    for bind in [
        "audio.codec",
        "audio.channels",
        "audio.sample_rate",
        "audio.bit_depth",
        "audio.bitrate",
        "audio.format",
        "media.creator",
        "media.collection",
        "playback.variant",
        "playback.group_progress",
    ] {
        let scope = check(json!({"kind":"text","bind":bind}), &main);
        assert_eq!(scope.bindings.iter().next().unwrap().as_str(), bind);
    }
    for bind in ["item.creator", "item.collection", "item.unavailable_reason"] {
        check(
            json!({"kind":"list","id":"feed","bind":"source.entries","item":{"kind":"text","bind":bind}}),
            &main,
        );
    }
    for action in [
        "play_group",
        "play_from_beginning",
        "resume_entry",
        "queue_next",
        "replace_queue",
        "retry_stream",
        "cancel_group",
        "choose_playback_mode",
        "choose_variant",
    ] {
        let scope = check(json!({"kind":"button","id":"b","action":action}), &main);
        assert_eq!(scope.actions.iter().next().unwrap().as_str(), action);
    }
    for node in ["audio_levels", "audio_spectrum", "timed_text"] {
        let surface = json!({"kind":node,"id":"surface"});
        check(surface.clone(), &main);
        check(surface, &aux);
    }
    check(json!({"kind":"playback_list","id":"queue"}), &main);
    check(json!({"kind":"media_cover","size":24,"id":"cover"}), &main);
    for node in [
        json!({"kind":"text","bind":"audio.levels"}),
        json!({"kind":"media_cover","size":161,"id":"cover"}),
        json!({"kind":"list","bind":"source.entries","id":"rows","item":{"kind":"audio_spectrum","id":"chart"}}),
        json!({"kind":"flow","direction":"row","children":[{"kind":"audio_levels","id":"a"},{"kind":"audio_levels","id":"b"}]}),
    ] {
        let doc: WorkbenchViewDoc = serde_json::from_value(node).unwrap();
        assert!(
            doc.validate_for_api("view.json", &main, Some(iris_api::PLUGIN_API_VERSION))
                .is_err()
        );
    }
}

#[test]
fn resolved_titles_and_playlist_rows_share_a_single_line_byte_limit() {
    for (title, expected) in [
        ("剧".repeat(340) + ".mp4", Ok(())),
        ("剧".repeat(340) + "1.mp4", Err(ErrorCode::QuotaExceeded)),
        ("a\nb".into(), Err(ErrorCode::InvalidArgument)),
        ("a\u{202e}b".into(), Err(ErrorCode::InvalidArgument)),
    ] {
        let mut media = fixture();
        media.stream.title = Some(title.clone());
        assert_eq!(validate_resolved_media(&media), expected);
        media.stream.title = None;
        media.playlist[0].title = title;
        assert_eq!(validate_resolved_media(&media), expected);
    }
}

#[test]
fn siblings_are_bounded_unique_folders_and_include_the_current_season() {
    let mut page: SourcePage = serde_json::from_value(json!({
        "source_id":"feed", "title":"Series","folder_id":"one","entries":[],
        "siblings":[{"id":"one","kind":"folder","name":"First"},{"id":"two","kind":"folder","name":"Second"}]
    })).unwrap();
    let valid = |p: &SourcePage| {
        command(&HostCommand::ProvideSourcePage {
            request_id: Id(1),
            page: Box::new(p.clone()),
        })
        .is_ok()
    };
    assert!(valid(&page));
    page.folder_id = Some("absent".into());
    assert!(!valid(&page));
    page.folder_id = Some("one".into());
    page.siblings[1].id = "one".into();
    assert!(!valid(&page));
    page.siblings[1].id = "two".into();
    page.siblings[1].kind = iris_api::SourceEntryKind::Audio;
    assert!(!valid(&page));
}

#[test]
fn text_delivery_accepts_only_bounded_nonempty_text() {
    let valid = |text: String| {
        command(&HostCommand::DeliverText {
            request_id: Id(5),
            dependency: "example.study".into(),
            text,
        })
        .is_ok()
    };
    assert!(valid("第一行\n第二行".into()));
    assert!(valid("a".repeat(16 * 1024)));
    assert!(!valid("文".repeat(6000)));
    assert!(!valid(" \n".into()));
    assert!(!valid("a\0b".into()));
}
