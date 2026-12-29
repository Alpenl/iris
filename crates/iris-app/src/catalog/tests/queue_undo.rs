use std::path::Path;
use std::time::Instant;

use iris_api::SourceEntryKind;
use iris_api::v2::source::{SourceEntry, SourcePage};
use iris_core::catalog::{QueueItem, QueueOrder};
use iris_core::library;
use iris_core::media_uri::MediaUri;
use iris_core::store::QueueStore;

use super::{CatalogRig, cloud_root_with_replies, open_catalog, page_json_with_req_echo};
use crate::test_support::{FakePlayer, source_entry, source_page, wait_until};

#[test]
fn undo_clear_restores_the_live_shuffle_occurrence_and_expires_by_revision() {
    let (_dir, data, _, mut app) = CatalogRig::new_app_model("undo-shuffled");
    for name in ["one", "two", "three"] {
        let uri = MediaUri::Local(data.join(name));
        app.push_queue_item(QueueItem::new(uri, name, library::Kind::Video));
    }
    app.catalog
        .queue
        .set_order_with_seed(QueueOrder::Shuffle, 37);
    let current = app.catalog.queue.items()[1].uri.clone();
    app.playback.session_mut().uri = Some(current.clone());
    app.catalog.queue.select(Some(current.clone()));
    app.queue_pause_after_each = true;
    let before = app.catalog.queue.clone();
    let cut_ins = app.catalog.cut_ins.clone();
    let old = app
        .clear_queue_with_undo(before.revision())
        .unwrap()
        .unwrap();
    assert!(!app.queue_pause_after_each);
    assert_eq!(app.catalog.queue.current_position(&current), None);
    assert!(app.undo_queue_edit(old).unwrap());
    assert!(app.queue_pause_after_each);
    assert_eq!(app.catalog.queue, before);
    assert_ne!(app.catalog.queue.revision(), before.revision());
    assert_eq!(app.catalog.cut_ins, cut_ins);
    let newer = app
        .clear_queue_with_undo(app.catalog.queue.revision())
        .unwrap()
        .unwrap();
    assert!(!app.catalog.dismiss_queue_undo(old));
    assert_eq!(app.catalog.pending_queue_undo().unwrap().revision, newer);
    assert!(app.catalog.dismiss_queue_undo(newer));
    assert!(!app.undo_queue_edit(newer).unwrap());
    assert!(app.catalog.queue.is_empty());
}

#[test]
fn undo_clear_preserves_new_queue_aliases_order_and_privacy() {
    let (_dir, data, locations, mut app) = CatalogRig::new_app_model("undo-clear");
    let item = |name: &str, title: &str| {
        QueueItem::new(
            MediaUri::Local(data.join(name)),
            title,
            library::Kind::Video,
        )
    };
    app.push_queue_item(item("one", "first"));
    app.push_queue_item(item("two", "old"));
    let token = app
        .clear_queue_with_undo(app.catalog.queue.revision())
        .unwrap()
        .unwrap();
    app.push_queue_item(item("three", "third"));
    app.push_queue_item(item("two", "new"));
    let selected = app.catalog.queue.items()[0].uri.clone();
    app.catalog.queue.select(Some(selected.clone()));
    assert!(!app.undo_queue_edit(token.wrapping_add(1)).unwrap());
    assert!(app.undo_queue_edit(token).unwrap());
    assert_eq!(app.catalog.queue.cursor(), Some(&selected));
    assert_eq!(
        app.catalog
            .queue
            .items()
            .iter()
            .map(|q| q.title.as_str())
            .collect::<Vec<_>>(),
        ["first", "third", "new"]
    );
    assert_eq!(
        open_catalog(&locations, &data).queue.items(),
        app.catalog.queue.items()
    );
    assert!(!app.undo_queue_edit(token).unwrap());
    let private = app
        .clear_queue_with_undo(app.catalog.queue.revision())
        .unwrap()
        .unwrap();
    app.set_privacy_mode(true);
    assert!(!app.undo_queue_edit(private).unwrap());
    assert!(app.catalog.queue.is_empty());
}

// A real source visit whose first two playable rows share the native queue
// item's stable URI but have a different title, folder and variant list.
fn with_folder_visit(test: impl FnOnce(&mut crate::AppModel<FakePlayer>, u64, &Path)) {
    let alias = |id: &str| SourceEntry {
        playback_id: Some("vid1".into()),
        ..source_entry(id, id, SourceEntryKind::Video)
    };
    let folder = page_json_with_req_echo(&SourcePage {
        folder_id: Some("disc".into()),
        entries: vec![
            source_entry("folder", "Folder", SourceEntryKind::Folder),
            alias("first"),
            alias("second"),
            source_entry("track", "Track", SourceEntryKind::Audio),
        ],
        ..source_page("drive", "Disc")
    });
    let mut rig = cloud_root_with_replies("queue-undo-provider", &[(b"\":\"disc\"", &folder)]);
    let visit = rig
        .plugins
        .catalog_visits
        .open_visit(crate::NewCatalogVisit {
            plugin_id: "demo.cloud".into(),
            provider_installation_id: rig.plugins.plugin_identity("demo.cloud").unwrap().0.into(),
            source_id: "drive".into(),
            folder_id: Some("disc".into()),
            ..Default::default()
        });
    let _ = rig.plugins.browse_visit(visit, None, Instant::now());
    wait_until("completed folder visit", || {
        let _ = rig.poll(Instant::now());
        rig.plugins
            .catalog_visits
            .visit(visit)
            .unwrap()
            .is_exhausted()
    });
    let (_dir, _, _, mut app) = CatalogRig::new_app_model("queue-undo-model");
    std::mem::swap(&mut rig.plugins, &mut app.plugins);
    std::mem::swap(&mut rig.catalog, &mut app.catalog);
    test(&mut app, visit, &rig.data_dir().join("queue.json"));
    app.shutdown_plugins();
}

#[test]
fn folder_replacement_restores_the_playing_alias_grant_and_restart_queue() {
    with_folder_visit(|app, visit, path| {
        assert_eq!(app.extend_queue_from_catalog(), 1);
        let current = app.catalog.queue.items()[0].uri.clone();
        let old_grant = app.catalog.queue_metadata[&current].clone();
        app.playback.session_mut().uri = Some(current.clone());
        app.catalog.queue.select(Some(current.clone()));
        let before = app.catalog.queue.clone();
        let saved = std::fs::read(path).unwrap();
        let (out, token) = app.replace_queue_from_visit(visit, before.revision());
        let token = token.unwrap();
        assert!(out.domain.workbench_region_changed);
        let undo = app.catalog.pending_queue_undo().unwrap();
        assert_eq!(undo.revision, token);
        assert_eq!(undo.replacement_count, Some(2));
        assert_eq!(app.catalog.queue.len(), 2);
        assert_eq!(app.catalog.queue.current_position(&current), None);
        let (row, folder) = app
            .catalog
            .queue_visit_metadata(&app.plugins, &current)
            .unwrap();
        assert_eq!(row.title, "first");
        assert_eq!(folder, Some("disc"));
        assert_eq!(
            QueueStore::load_from(path).items(),
            app.catalog.queue.items()
        );
        assert!(!std::fs::read_to_string(path).unwrap().contains("disc"));

        assert!(app.plugins.catalog_visits.close_visit(visit));
        assert!(app.undo_queue_edit(token).unwrap());
        assert_eq!(app.catalog.queue, before);
        assert_eq!(app.catalog.queue_metadata[&current], old_grant);
        assert_eq!(
            app.queue_visit_metadata(&current).unwrap().variants[0].id,
            "1080p"
        );
        assert_eq!(std::fs::read(path).unwrap(), saved);
        assert!(!app.undo_queue_edit(token).unwrap());
    });
}

#[test]
fn folder_undo_never_replaces_later_edits_or_a_new_playback_selection() {
    with_folder_visit(|app, visit, path| {
        let replace = |app: &mut crate::AppModel<FakePlayer>| {
            app.replace_queue_from_visit(visit, app.catalog.queue.revision())
                .1
                .unwrap()
        };
        let empty = replace(app);
        assert!(app.undo_queue_edit(empty).unwrap());
        assert!(app.catalog.queue.is_empty());
        let old = replace(app);
        assert!(app.move_queue_item(0, 1));
        let reordered = app.catalog.queue.clone();
        assert!(app.catalog.pending_queue_undo().is_none());
        assert!(!app.undo_queue_edit(old).unwrap());
        assert_eq!(app.catalog.queue, reordered);
        assert_eq!(QueueStore::load_from(path).items(), reordered.items());

        let token = replace(app);
        let playing = app.catalog.queue.items()[0].uri.clone();
        app.catalog.queue.select(Some(playing.clone()));
        assert_eq!(app.catalog.queue.revision(), token);
        assert!(!app.undo_queue_edit(token).unwrap());
        assert_eq!(app.catalog.queue.cursor(), Some(&playing));

        let clear = app.clear_queue_with_undo(token).unwrap().unwrap();
        assert!(!app.catalog.dismiss_queue_undo(token));
        let (out, invalid) = app.replace_queue_from_visit(visit, token);
        assert!(invalid.is_none());
        assert!(matches!(
            out.effects.as_slice(),
            [crate::plugins::PluginSideEffect::ShowToast { is_error: true, .. }]
        ));
        assert!(app.undo_queue_edit(clear).unwrap());
        assert_eq!(app.catalog.queue.len(), 2);
        assert_eq!(app.queue_visit_metadata(&playing).unwrap().title, "first");

        let newer = replace(app);
        app.catalog.record_media_opened(None, false, None);
        assert!(!app.undo_queue_edit(newer).unwrap());
    });
}

#[test]
fn clear_undo_rechecks_source_authority_and_keeps_temporary_links_in_memory() {
    with_folder_visit(|app, visit, path| {
        let (_, token) = app.replace_queue_from_visit(visit, app.catalog.queue.revision());
        let uri = app.catalog.queue.items()[0].uri.clone();
        assert!(app.queue_visit_metadata(&uri).is_some());
        let temporary = MediaUri::HttpUrl("https://example.com/song?token=private".into());
        app.push_queue_item(QueueItem::new(
            temporary.clone(),
            "Temporary",
            library::Kind::Audio,
        ));
        let clear = app
            .clear_queue_with_undo(app.catalog.queue.revision())
            .unwrap()
            .unwrap();
        let _ = app.toggle_plugin_enabled("demo.cloud", false, Instant::now());
        wait_until("disabled queue provider", || {
            let _ = app.poll_plugins(Instant::now());
            app.plugins.plugin_identity("demo.cloud").is_none()
        });
        assert!(!app.undo_queue_edit(token.unwrap()).unwrap());
        assert!(app.undo_queue_edit(clear).unwrap());
        assert!(app.catalog.queue.contains(&uri));
        assert!(app.catalog.queue.contains(&temporary));
        assert!(app.catalog.queue_metadata.is_empty());
        assert_eq!(QueueStore::load_from(path).items().len(), 2);
        assert!(!std::fs::read_to_string(path).unwrap().contains("private"));
    });
}

#[test]
fn folder_undo_is_private_and_never_crosses_privacy_boundaries() {
    with_folder_visit(|app, visit, path| {
        let original = QueueItem::new(
            MediaUri::Local(path.with_extension("mp4")),
            "Public",
            library::Kind::Video,
        );
        app.push_queue_item(original.clone());
        let bytes = std::fs::read(path).unwrap();
        app.set_privacy_mode(true);
        let private = app
            .replace_queue_from_visit(visit, app.catalog.queue.revision())
            .1
            .unwrap();
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        assert!(app.undo_queue_edit(private).unwrap());
        assert_eq!(app.catalog.queue.items(), std::slice::from_ref(&original));
        let next = app
            .replace_queue_from_visit(visit, app.catalog.queue.revision())
            .1
            .unwrap();
        app.set_privacy_mode(false);
        assert!(!app.undo_queue_edit(next).unwrap());
        assert_eq!(app.catalog.queue.items(), &[original]);
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    });
}

#[test]
fn failed_queue_edits_keep_live_rows_previous_undo_and_corrupt_bytes() {
    with_folder_visit(|app, visit, path| {
        let token = app
            .replace_queue_from_visit(visit, app.catalog.queue.revision())
            .1
            .unwrap();
        let before = app.catalog.queue.clone();
        let metadata = app.catalog.queue_metadata.clone();
        std::fs::write(path, b"{bad").unwrap();
        assert!(app.undo_queue_edit(token).is_err());
        assert!(app.clear_queue_with_undo(token).is_err());
        assert!(app.replace_queue_from_visit(visit, token).1.is_none());
        assert_eq!(app.catalog.queue.revision(), token);
        assert_eq!(app.catalog.queue, before);
        assert_eq!(app.catalog.queue_metadata, metadata);
        assert_eq!(app.catalog.pending_queue_undo().unwrap().revision, token);
        assert_eq!(std::fs::read(path).unwrap(), b"{bad");
    });
}
