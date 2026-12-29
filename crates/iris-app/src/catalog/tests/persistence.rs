use std::time::Duration;

use iris_core::bookmarks::LocationStore;
use iris_core::media_uri::MediaUri;
use iris_core::portable_import::probe_portable_import_in;
use iris_core::store::Store;

use super::CatalogRig;
use crate::catalog::BookmarkAction;
use crate::plugins::PlayerProgress;

#[test]
fn shuffle_moves_keep_pending_saves_and_never_persist_the_round_order() {
    use iris_core::catalog::{QueueItem, QueueOrder};
    use iris_core::library::Kind;
    use iris_core::store::QueueStore;

    let (_dir, data, _, mut app) = CatalogRig::new_app_model("shuffle-move-sync");
    let path = data.join("queue.json");
    let row = |n| {
        QueueItem::new(
            MediaUri::Local(data.join(format!("{n}.mp4"))),
            format!("Item {n}"),
            Kind::Video,
        )
    };
    let catalog = &mut app.catalog;
    catalog.insert_queue_items(vec![row(0), row(1)], None, false);
    catalog.set_queue_order(QueueOrder::Shuffle);
    let lock = path.with_extension("lock");
    std::fs::create_dir(&lock).unwrap();
    let io = iris_core::store::QueueStoreError::Io;
    assert_eq!(catalog.save_queue(), Err(io));
    assert!(catalog.move_queue_slot(0, 1));
    assert_eq!(catalog.queue_save_error(), Some(io));
    std::fs::remove_dir(lock).unwrap();
    assert!(catalog.save_queue().unwrap());
    let original = std::fs::read(&path).unwrap();
    let revision = catalog.queue().revision();
    assert!(catalog.move_queue_slot(1, 0));
    assert_ne!(catalog.queue().revision(), revision);
    assert!(!catalog.save_queue().unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), original);

    catalog.insert_queue_items(vec![row(2)], None, false);
    assert!(catalog.move_queue_slot(1, 0));
    assert!(catalog.save_queue().unwrap());
    let persisted = QueueStore::load_from(&path);
    assert_eq!(persisted.order(), QueueOrder::Shuffle);
    assert_eq!(persisted.items(), [row(0), row(1), row(2)]);

    catalog.set_queue_order(QueueOrder::Sequential);
    assert!(catalog.save_queue().unwrap());
    assert!(catalog.move_queue_slot(1, 0));
    assert!(catalog.save_queue().unwrap());
    assert_eq!(
        QueueStore::load_from(&path).items(),
        [row(1), row(0), row(2)]
    );
    app.shutdown_plugins();
}

#[test]
fn restored_shuffle_never_hides_cleanup_or_a_late_write_block() {
    use iris_core::store::{QueueStore, QueueStoreError};
    let (_dir, data, locations, app) = CatalogRig::new_app_model("queue-restored");
    let path = data.join("queue.json");
    let original = serde_json::json!({"version":1, "order":"shuffle", "items":[
        {"uri":"a.mp4","title":" A  B ","kind":"video"},
        {"uri":"b.mp4","title":"甲\u{a0}乙","kind":"video"},
        {"uri":format!("{}.mp4","x".repeat(550)),"title":" ","kind":"video"}
    ]});
    std::fs::write(&path, original.to_string()).unwrap();
    let mut catalog = super::open_catalog(&locations, &data);
    assert_eq!(catalog.queue().get(0).unwrap().title, " A  B ");
    assert!(catalog.move_queue_slot(0, 1));
    assert_eq!(catalog.save_queue(), Ok(true));
    let disk = QueueStore::load_from(&path);
    assert_eq!(disk.items()[0].title, "A B");
    assert_eq!(disk.items()[1].title, "甲 乙");
    assert_eq!(disk.items()[2].title.len(), 512);

    let mut catalog = super::open_catalog(&locations, &data);
    assert!(catalog.move_queue_slot(1, 0));
    let items = catalog.queue_items_snapshot();
    let revision = catalog.queue().revision();
    std::fs::write(&path, b"broken sibling data").unwrap();
    assert!(catalog.replace_queue_checked(revision, items).is_err());
    assert!(catalog.is_queue_write_blocked());
    assert_eq!(catalog.save_queue(), Err(QueueStoreError::WriteBlocked));
    assert_eq!(std::fs::read(path).unwrap(), b"broken sibling data");
    app.shutdown_plugins();
}

#[test]
fn private_shuffle_does_not_acknowledge_a_failed_public_save_or_leak_into_an_import() {
    use iris_core::catalog::{QueueItem, QueueOrder};
    use iris_core::library::Kind;
    use iris_core::portable_import::PortableProfileFile;
    use iris_core::store::{QueueStore, QueueStoreError};
    let (_dir, data, _, mut app) = CatalogRig::new_app_model("queue-private-retry");
    let path = data.join("queue.json");
    let lock = path.with_extension("lock");
    let row = |n| {
        QueueItem::new(
            MediaUri::Local(data.join(format!("{n}.mp4"))),
            format!("Item {n}"),
            Kind::Video,
        )
    };
    let catalog = &mut app.catalog;
    catalog.set_queue_order(QueueOrder::Shuffle);
    catalog.insert_queue_items(vec![row(1), row(2)], None, false);
    std::fs::create_dir(&lock).unwrap();
    assert_eq!(catalog.save_queue(), Err(QueueStoreError::Io));
    assert!(catalog.sync_queue_privacy(true));
    catalog
        .replace_queue_checked(catalog.queue().revision(), vec![row(3), row(4)])
        .unwrap();
    assert!(catalog.move_queue_slot(0, 1));
    assert_eq!(catalog.save_queue(), Ok(false));
    assert!(catalog.sync_queue_privacy(false));
    assert_eq!(catalog.queue_save_error(), Some(QueueStoreError::Io));
    std::fs::remove_dir(&lock).unwrap();
    assert!(catalog.move_queue_slot(0, 1));
    assert_eq!(catalog.save_queue(), Ok(true));
    assert_eq!(QueueStore::load_from(&path).items(), [row(1), row(2)]);

    for private in [false, true] {
        if private {
            assert!(catalog.sync_queue_privacy(true));
        }
        let new = if private {
            vec![row(5), row(6)]
        } else {
            vec![row(7), row(8)]
        };
        let mut disk = QueueStore::load_from(&path);
        let mut imported = disk.to_play_queue();
        imported.clear();
        imported.extend(new.clone());
        disk.sync_from_queue(&imported).unwrap();
        let original = std::fs::read(&path).unwrap();
        assert!(
            catalog
                .reload_imported_stores(&data, &[PortableProfileFile::Queue], private)
                .2
        );
        if private {
            assert_ne!(catalog.queue().items(), new);
            assert!(catalog.move_queue_slot(1, 0));
            assert!(catalog.sync_queue_privacy(false));
        }
        assert_eq!(catalog.queue().items(), new);
        assert!(catalog.move_queue_slot(1, 0));
        assert_eq!(catalog.save_queue(), Ok(false));
        assert_eq!(std::fs::read(&path).unwrap(), original);
        catalog.push_queue_item(row(9));
        assert_eq!(catalog.save_queue(), Ok(true));
        assert_eq!(QueueStore::load_from(&path).items().last(), Some(&row(9)));
    }
    app.shutdown_plugins();
}

fn hex_ascii(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn bookmarks_persistence_and_background_webdav_migration_sync() {
    let mut rig = CatalogRig::new("catalog-bookmarks");
    let movies_dir = rig.dir.0.join("Movies");
    std::fs::create_dir_all(&movies_dir).unwrap();

    assert!(rig.catalog.pin_current_location().is_err());

    rig.show_directory(movies_dir.clone(), Vec::new(), None, None);
    let bm1 = rig.catalog.pin_current_location().expect("pin local dir");
    assert_eq!(bm1.id, "bm-1");
    assert_eq!(bm1.name, "Movies");
    assert_eq!(bm1.uri, MediaUri::Local(movies_dir.clone()));

    let bm2 = rig
        .catalog
        .pin_bookmark(
            "Live Stream".into(),
            MediaUri::HttpUrl("https://live.example.com/ch1.m3u8".into()),
            None,
        )
        .unwrap();
    assert_eq!(bm2.id, "bm-2");

    let bm3 = rig
        .catalog
        .pin_bookmark(
            "NAS Anime".into(),
            MediaUri::Plugin {
                plugin_id: "iris.webdav".into(),
                source_id: "dav-slot".into(),
                entry_id: "/Anime".into(),
            },
            Some("/Anime".into()),
        )
        .unwrap();
    assert_eq!(bm3.id, "bm-3");

    rig.catalog.remove_bookmark(&bm2).unwrap();
    let bm2_reused = rig
        .catalog
        .pin_bookmark(
            "Backup Stream".into(),
            MediaUri::HttpUrl("https://live.example.com/ch2.m3u8".into()),
            None,
        )
        .unwrap();
    assert_eq!(bm2_reused.id, "bm-2");

    let disk_locations = LocationStore::load_from(&rig.locations_file());
    assert_eq!(disk_locations.bookmarks.len(), 3);

    assert_eq!(
        rig.catalog.prepare_open_bookmark(&mut rig.plugins, &bm1).0,
        BookmarkAction::OpenLocal(movies_dir)
    );
    assert_eq!(
        rig.catalog.prepare_open_bookmark(&mut rig.plugins, &bm3).0,
        BookmarkAction::BrowsePlugin {
            plugin_id: "iris.webdav".into(),
            source_id: "dav-slot".into(),
            folder_id: Some("/Anime".into()),
        }
    );
    let make_plugin_view = |folder: &str| {
        crate::ActiveSource::Plugin(Box::new(crate::PluginSourceView {
            plugin_id: "iris.webdav".into(),
            plugin_name: "WebDAV".into(),
            source_id: "dav-slot".into(),
            source_name: "NAS".into(),
            supports_search: false,
            auth_command_id: None,
            folder_id: Some(folder.into()),
            parent_id: None,
            title: folder.into(),
            breadcrumbs: Vec::new(),
            next_page: None,
            authenticated: true,
            auth_hint: None,
            loading: false,
            error: None,
            has_loaded: true,
            stale_listing: false,
            remote_search_query: None,
        }))
    };
    rig.catalog.active_source = make_plugin_view("/Anime");
    assert_eq!(rig.catalog.current_location_bookmark(), Some(&bm3));
    rig.catalog.active_source = make_plugin_view("/Movies");
    assert_eq!(rig.catalog.current_location_bookmark(), None);
    assert_eq!(
        rig.catalog
            .prepare_open_bookmark(&mut rig.plugins, &bm2_reused)
            .0,
        BookmarkAction::OpenDirectStream {
            url: "https://live.example.com/ch2.m3u8".into(),
            title: Some("Backup Stream".into()),
        }
    );
}

#[test]
fn store_flush_intent_receipt_continuation_write_failure_retry_privacy_and_shutdown() {
    let mut rig = CatalogRig::new("catalog-persistence");
    let ep1 = rig.dir.0.join("ep1.mkv");
    let ep2 = rig.dir.0.join("ep2.mkv");
    std::fs::write(&ep1, b"1").unwrap();
    std::fs::write(&ep2, b"2").unwrap();

    let prog1 = Some(PlayerProgress::Local {
        path: ep1.clone(),
        pos: 42.0,
        dur: 120.0,
        eof: false,
    });

    // 1. `flush_progress` records progress and emits an async `StoreFlushIntent` immediately.
    let intent_1 = rig
        .catalog
        .flush_progress(prog1, true, false, false)
        .expect("event-driven flush intent emitted");
    assert!(rig.catalog.is_store_flush_in_flight());

    // 2. Concurrent mutation during `intent_1` marks `mutated_during_store_flush` and chains `intent_2` on receipt!
    assert!(rig.catalog.record_progress(
        Some(PlayerProgress::Local {
            path: ep2.clone(),
            pos: 30.0,
            dur: 100.0,
            eof: false,
        }),
        true,
        false,
        false,
    ));
    assert!(rig.catalog.mutated_during_store_flush());
    assert!(
        rig.catalog.begin_store_flush().is_none(),
        "must not spawn overlapping background flush while intent_1 is in flight"
    );

    let receipt_1 = intent_1.run();
    assert!(receipt_1.succeeded());
    let intent_2 = rig
        .catalog
        .complete_store_flush(receipt_1)
        .expect("concurrent mutation must chain follow-up StoreFlushIntent");
    assert!(rig.catalog.is_store_flush_in_flight());
    let receipt_2 = intent_2.run();
    assert!(receipt_2.succeeded());
    assert!(rig.catalog.complete_store_flush(receipt_2).is_none());
    assert!(!rig.catalog.is_store_flush_in_flight());
    assert!(!rig.catalog.store().is_dirty());

    let reloaded = Store::load_from_dir(&rig.data_dir());
    assert!((reloaded.resume_path(&ep1) - 42.0).abs() < 0.01);
    assert!((reloaded.resume_path(&ep2) - 30.0).abs() < 0.01);

    // 3. Stale receipt superseded by `save_progress_sync` + newer async flush leaves newer flush intact!
    assert!(rig.catalog.record_progress(
        Some(PlayerProgress::Local {
            path: ep1.clone(),
            pos: 55.0,
            dur: 120.0,
            eof: false,
        }),
        true,
        false,
        false,
    ));
    let stale_intent = rig.catalog.begin_store_flush().unwrap();
    rig.catalog.save_progress_sync(
        Some(PlayerProgress::Local {
            path: ep1.clone(),
            pos: 60.0,
            dur: 120.0,
            eof: false,
        }),
        true,
        false,
        false,
    );
    assert!(!rig.catalog.is_store_flush_in_flight());

    assert!(rig.catalog.record_progress(
        Some(PlayerProgress::Local {
            path: ep1.clone(),
            pos: 75.0,
            dur: 120.0,
            eof: false,
        }),
        true,
        false,
        false,
    ));
    let active_intent = rig.catalog.begin_store_flush().unwrap();
    assert!(
        rig.catalog
            .complete_store_flush(stale_intent.run())
            .is_none()
    );
    assert!(
        rig.catalog.is_store_flush_in_flight(),
        "stale receipt must leave active flush intact"
    );
    assert!(
        rig.catalog
            .complete_store_flush(active_intent.run())
            .is_none()
    );
    assert!(!rig.catalog.is_store_flush_in_flight());
    assert!(!rig.catalog.store().is_dirty());

    // 4. Cross-platform disk write failure (`records.lock` blocked as a directory) retains dirty bits
    //    without spin-retrying, then succeeds cleanly on `flush_on_shutdown` once unblocked!
    let lock_path = rig.data_dir().join("records.lock");
    let _ = std::fs::remove_file(&lock_path);
    std::fs::create_dir(&lock_path).expect("inject cross-platform lock open failure");

    assert!(rig.catalog.record_progress(
        Some(PlayerProgress::Local {
            path: ep1.clone(),
            pos: 95.0,
            dur: 120.0,
            eof: false,
        }),
        true,
        false,
        false,
    ));
    let fail_intent = rig.catalog.begin_store_flush().unwrap();
    let fail_receipt = fail_intent.run();
    assert!(!fail_receipt.succeeded());
    assert!(
        rig.catalog.complete_store_flush(fail_receipt).is_none(),
        "failed flush must not spin-loop immediately"
    );
    assert!(
        rig.catalog.store().is_dirty(),
        "failed flush must retain dirty bits for subsequent retry/shutdown"
    );

    let fav_ep2 = MediaUri::Local(ep2.clone());
    assert!(
        rig.catalog
            .toggle_favorite(&fav_ep2, &rig.plugins, None, None)
    );
    rig.catalog.save_progress_sync(None, true, false, false);
    assert!(
        rig.catalog.store().is_dirty(),
        "sync save failure must also retain dirty bits"
    );

    std::fs::remove_dir(&lock_path).unwrap();

    // 5. Private-identity & tokenized query-URL suppression + synchronous shutdown flush!
    let secret_http =
        MediaUri::HttpUrl("https://cdn.example.com/stream.m3u8?token=topsecret999".into());
    let private_plugin = MediaUri::Plugin {
        plugin_id: "demo.priv".into(),
        source_id: "s".into(),
        entry_id: "secret-ep".into(),
    };
    let public_http = MediaUri::HttpUrl("https://cdn.example.com/public_talk.mp4".into());
    let untitled_plugin = MediaUri::Plugin {
        plugin_id: "demo.pub".into(),
        source_id: "s".into(),
        entry_id: "clip-1".into(),
    };

    rig.catalog.record_media_opened(
        Some(secret_http.clone()),
        secret_http.may_share_identity(),
        Some("Secret Token Stream"),
    );
    rig.catalog
        .record_media_opened(Some(private_plugin.clone()), false, Some("Private Stream"));
    rig.catalog
        .record_media_opened(Some(public_http.clone()), true, Some("Public Talk"));
    rig.catalog
        .record_media_opened(Some(untitled_plugin.clone()), true, None);
    assert!(!rig.catalog.record_progress(
        Some(PlayerProgress::Uri {
            uri: secret_http.clone(),
            pos: 50.0,
            dur: 200.0,
            eof: false,
        }),
        true,
        false,
        false,
    ));

    rig.catalog.flush_on_shutdown(
        Some(PlayerProgress::Uri {
            uri: public_http.clone(),
            pos: 88.0,
            dur: 200.0,
            eof: false,
        }),
        true,
        false,
        false,
    );
    assert!(!rig.catalog.store().is_dirty());

    let records_raw = std::fs::read_to_string(rig.data_dir().join("records.tsv")).unwrap();
    let recent_raw = std::fs::read_to_string(rig.data_dir().join("recent.tsv")).unwrap();
    let secret_hex = hex_ascii("topsecret999");
    let private_hex = hex_ascii("secret-ep");
    assert!(!records_raw.contains(&secret_hex));
    assert!(!recent_raw.contains(&secret_hex));
    assert!(!recent_raw.contains(&private_hex));
    assert!(recent_raw.contains(&hex_ascii("https://cdn.example.com/public_talk.mp4")));
    assert!(recent_raw.contains(&hex_ascii("Public Talk")));

    let final_store = Store::load_from_dir(&rig.data_dir());
    assert!(final_store.is_favorite(&fav_ep2));
    assert!((final_store.resume_path(&ep1) - 95.0).abs() < 0.01);
    assert!((final_store.resume(&public_http) - 88.0).abs() < 0.01);
    assert!(final_store.recent().contains(&public_http));
    assert_eq!(final_store.recent_title(&public_http), Some("Public Talk"));
    assert_eq!(final_store.recent_title(&untitled_plugin), None);
    assert!(!final_store.recent().contains(&secret_http));
    assert!(!final_store.recent().contains(&private_plugin));

    // Direct remote resume supports both Video and Audio (and skips Photo/live).
    let remote_audio = MediaUri::HttpUrl("https://cdn.example.com/podcast.mp3".into());
    assert!(rig.catalog.record_progress(
        Some(PlayerProgress::Uri {
            uri: remote_audio.clone(),
            pos: 73.0,
            dur: 300.0,
            eof: false,
        }),
        true,
        false,
        false,
    ));
    assert!(
        (rig.catalog.resume_for_remote(
            true,
            false,
            iris_core::library::Kind::Audio,
            &remote_audio
        ) - 73.0)
            .abs()
            < 0.01
    );
    assert_eq!(
        rig.catalog
            .resume_for_remote(true, true, iris_core::library::Kind::Audio, &remote_audio),
        0.0
    );
    assert_eq!(
        rig.catalog
            .resume_for_remote(true, false, iris_core::library::Kind::Photo, &remote_audio),
        0.0
    );
}

#[test]
fn flush_on_shutdown_waits_for_a_briefly_held_records_lock() {
    let mut rig = CatalogRig::new("catalog-shutdown-brief-lock");
    let clip = rig.dir.0.join("ep1.mp4");
    let lock = iris_core::fs_util::lock_file(&rig.data_dir().join("records.lock")).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        drop(lock);
    });

    rig.catalog.flush_on_shutdown(
        Some(PlayerProgress::Local {
            path: clip.clone(),
            pos: 95.0,
            dur: 120.0,
            eof: false,
        }),
        true,
        false,
        false,
    );
    release.join().unwrap();

    assert!(!rig.catalog.store().is_dirty());
    assert_eq!(
        Store::load_from_dir(&rig.data_dir()).resume_path(&clip),
        95.0
    );
}

#[test]
fn supplied_remote_titles_can_match_translated_labels_without_exposing_private_uris() {
    let mut rig = CatalogRig::new("remote-titles");
    for (index, title) in ["插件媒体", "Plugin Media"].into_iter().enumerate() {
        for uri in [
            MediaUri::HttpUrl(format!("https://cdn.example.com/{index}.mp4")),
            MediaUri::Plugin {
                plugin_id: "demo.pub".into(),
                source_id: "s".into(),
                entry_id: format!("clip-{index}"),
            },
        ] {
            rig.catalog
                .record_media_opened(Some(uri.clone()), true, Some(title));
            assert_eq!(
                Store::load_from_dir(&rig.data_dir()).recent_title(&uri),
                Some(title)
            );
        }
    }
    let private = MediaUri::HttpUrl("https://cdn.example.com/a.mp4?token=secret".into());
    rig.catalog
        .record_media_opened(Some(private.clone()), true, Some("Plugin Media"));
    assert!(
        !Store::load_from_dir(&rig.data_dir())
            .recent()
            .contains(&private)
    );
}

#[test]
fn privacy_mode_suppresses_recent_and_progress_writes_without_wiping_existing_records() {
    let mut rig = CatalogRig::new("catalog-privacy-mode");
    let existing = rig.dir.0.join("existing.mkv");
    let secret_clip = rig.dir.0.join("secret_clip.mkv");
    let secret_folder = rig.dir.0.join("SecretFolder");
    std::fs::write(&existing, b"existing").unwrap();
    std::fs::write(&secret_clip, b"secret").unwrap();
    std::fs::create_dir_all(&secret_folder).unwrap();

    let existing_uri = MediaUri::Local(existing.clone());
    let secret_uri = MediaUri::Local(secret_clip.clone());
    let folder_uri = MediaUri::Local(secret_folder.clone());

    // Pre-populate disk history while privacy_mode == false.
    rig.catalog
        .record_media_opened(Some(existing_uri.clone()), true, None);
    rig.catalog.save_progress_sync(
        Some(PlayerProgress::Local {
            path: existing.clone(),
            pos: 36.0,
            dur: 120.0,
            eof: false,
        }),
        true,
        false,
        false,
    );

    // Enable privacy_mode == true: opening files, folders, and flushing progress must NOT write.
    rig.show_directory(secret_folder.clone(), Vec::new(), None, None);
    rig.catalog.bind_media_privacy(true);
    rig.catalog
        .record_media_opened(Some(secret_uri.clone()), true, None);
    rig.catalog.bind_media_privacy(true);
    rig.catalog.record_media_opened(None, true, None);

    let secret_prog = Some(PlayerProgress::Local {
        path: secret_clip.clone(),
        pos: 72.0,
        dur: 180.0,
        eof: false,
    });
    assert!(
        !rig.catalog
            .record_progress(secret_prog.clone(), true, false, true)
    );
    assert!(
        rig.catalog
            .flush_progress(secret_prog.clone(), true, false, true)
            .is_none()
    );
    rig.catalog
        .save_progress_sync(secret_prog.clone(), true, false, true);
    rig.catalog
        .flush_on_shutdown(secret_prog, true, false, true);

    // Disk records from before privacy mode remain intact; no secret file/folder/progress leaked.
    let reloaded = Store::load_from_dir(&rig.data_dir());
    assert_eq!(reloaded.recent(), std::slice::from_ref(&existing_uri));
    assert!(!reloaded.recent().contains(&secret_uri));
    assert!(!reloaded.recent().contains(&folder_uri));
    assert!((reloaded.resume_path(&existing) - 36.0).abs() < 0.01);
    assert_eq!(reloaded.resume_path(&secret_clip), 0.0);
}

#[test]
fn leaving_privacy_mode_reopens_history_writes_before_the_next_media_open() {
    let mut rig = CatalogRig::new("catalog-privacy-toggle-gate");

    assert!(!rig.catalog.store().playback_progress_suppressed());
    assert!(rig.catalog.sync_queue_privacy(true));
    assert!(rig.catalog.store().playback_progress_suppressed());
    assert!(rig.catalog.sync_queue_privacy(false));
    assert!(!rig.catalog.store().playback_progress_suppressed());
}

#[test]
fn bookmark_edits_merge_across_windows_and_reject_reused_ids() {
    use super::CatalogController;

    for reverse in [false, true] {
        let rig = CatalogRig::new("catalog-bookmark-peers");
        let path = rig.locations_file();
        let window = || super::open_catalog(&path, &rig.data_dir());
        let mut a = window();
        let mut b = window();
        let pin = |catalog: &mut CatalogController, name: &str| {
            catalog
                .pin_bookmark(name.into(), MediaUri::from(rig.dir.0.join(name)), None)
                .unwrap()
        };

        let (one, two) = if reverse {
            let second = pin(&mut b, "B");
            (pin(&mut a, "A"), second)
        } else {
            (pin(&mut a, "A"), pin(&mut b, "B"))
        };
        assert_ne!(one.id, two.id);
        let disk = LocationStore::load_from(&path);
        assert_eq!(disk.bookmarks.len(), 2);
        assert!(disk.bookmarks.contains(&one) && disk.bookmarks.contains(&two));

        a.reload_locations();
        b.reload_locations();
        let mut stale = window();
        let displayed = stale.bookmarks()[0].clone();
        a.remove_bookmark(&one).unwrap();
        b.remove_bookmark(&two).unwrap();
        assert!(LocationStore::load_from(&path).bookmarks.is_empty());

        let replacement = pin(&mut b, "C");
        assert_eq!(replacement.id, displayed.id);
        assert!(stale.remove_bookmark(&displayed).is_err());
        assert_eq!(stale.bookmarks(), std::slice::from_ref(&replacement));
        // The conflict refreshed this window. A pending click from before
        // that refresh must still be rejected, even with an up-to-date cache.
        assert!(stale.remove_bookmark(&displayed).is_err());
        assert_eq!(stale.locations.bookmarks, [replacement]);
        assert_eq!(LocationStore::load_from(&path), stale.locations);
    }
}

#[test]
fn pin_and_remove_report_write_failure_and_keep_the_last_committed_bookmarks() {
    let mut rig = CatalogRig::new("catalog-bookmarks-save-failure");
    let uri = MediaUri::Local(rig.dir.0.join("Movies"));
    let bm = rig
        .catalog
        .pin_bookmark("Movies".into(), uri.clone(), None)
        .unwrap();
    std::fs::write(rig.locations_file(), "broken").unwrap();
    assert!(rig.catalog.pin_bookmark("New".into(), uri, None).is_err());
    assert!(rig.catalog.remove_bookmark(&bm).is_err());
    assert_eq!(rig.catalog.locations.bookmarks, [bm]);
    assert_eq!(
        std::fs::read_to_string(rig.locations_file()).unwrap(),
        "broken"
    );
}

#[test]
fn portable_import_retires_only_replaced_progress_and_fences_old_receipts() {
    let mut rig = CatalogRig::new("portable-import-progress");
    let target = rig.data_dir();
    let source = rig.dir.0.join("standard");
    std::fs::create_dir(&source).unwrap();
    let movie = rig.dir.0.join("movie.mp4");
    let progress = |pos| {
        Some(PlayerProgress::Local {
            path: movie.clone(),
            pos,
            dur: 120.,
            eof: false,
        })
    };
    let import = |catalog: &mut super::CatalogController| {
        let candidate = probe_portable_import_in(&source, &target).unwrap();
        let report = catalog.copy_portable_profile(&candidate, &[], |_| {})?;
        catalog.reload_imported_stores(&target, &report.copied_files, false);
        Ok::<_, iris_core::portable_import::PortableImportError>(())
    };

    let first = rig
        .catalog
        .flush_progress(progress(20.), true, false, false)
        .unwrap();
    let records = source.join("records.tsv");
    std::fs::write(&records, b"broken").unwrap();
    assert!(import(&mut rig.catalog).is_err());
    std::fs::remove_file(&records).unwrap();
    std::fs::write(source.join("recent.tsv"), b"").unwrap();
    import(&mut rig.catalog).unwrap();
    assert!(rig.catalog.is_store_flush_in_flight());
    assert_eq!(rig.catalog.store().resume_path(&movie), 20.);
    let delayed = first.run();
    assert!(delayed.succeeded());

    // Replacing records invalidates the first receipt, even if it arrives
    // after a new progress save has already started.
    std::fs::write(&records, b"").unwrap();
    import(&mut rig.catalog).unwrap();
    let second = rig
        .catalog
        .flush_progress(progress(40.), true, false, false)
        .unwrap();
    assert!(rig.catalog.complete_store_flush(delayed).is_none());
    assert!(rig.catalog.is_store_flush_in_flight());
    assert!(rig.catalog.store().is_dirty());

    // This time the old worker has not started yet. A missing record would
    // otherwise still match its original first-play baseline.
    import(&mut rig.catalog).unwrap();
    let cancelled = second.run();
    assert!(!cancelled.succeeded());
    assert!(rig.catalog.complete_store_flush(cancelled).is_none());
    assert!(
        std::fs::read(target.join("records.tsv"))
            .unwrap()
            .is_empty()
    );
    let third = rig
        .catalog
        .flush_progress(progress(60.), true, false, false)
        .unwrap();
    assert!(rig.catalog.complete_store_flush(third.run()).is_none());
    assert_eq!(Store::load_from_dir(&target).resume_path(&movie), 60.);
}

#[test]
fn portable_import_retires_peer_edits_before_workers_and_store_sync_can_replay_them() {
    use super::CatalogController;

    let mut rig = CatalogRig::new("portable-import-peers");
    let target = rig.data_dir();
    let source = rig.dir.0.join("standard");
    std::fs::create_dir(&source).unwrap();
    let mut peer = super::open_catalog(&rig.locations_file(), &target);
    let movie = rig.dir.0.join("movie.mp4");
    let flush = |peer: &mut CatalogController, path: &std::path::Path, pos| {
        assert!(peer.store.remember_path(path, pos, 120., false));
        peer.begin_store_flush().unwrap()
    };
    let mut import = |peer: &mut CatalogController| {
        let candidate = probe_portable_import_in(&source, &target).unwrap();
        rig.catalog.copy_portable_profile(&candidate, &[], |files| {
            peer.retire_imported_edits(files);
        })
    };

    let first = flush(&mut peer, &movie, 20.);
    std::fs::write(source.join("records.tsv"), b"broken").unwrap();
    assert!(import(&mut peer).is_err());
    assert!(peer.is_store_flush_in_flight());

    // A recent-only import must discard the pending push but preserve progress.
    std::fs::remove_file(source.join("records.tsv")).unwrap();
    std::fs::write(source.join("recent.tsv"), b"").unwrap();
    import(&mut peer).unwrap();
    assert!(peer.is_store_flush_in_flight());
    let delayed = first.run();
    assert!(delayed.succeeded());
    assert!(peer.complete_store_flush(delayed).is_none());
    let lock = iris_base::fs_util::lock_file(&target.join("records.lock")).unwrap();
    peer.store.push_recent_path(&movie);
    drop(lock);
    assert!(!peer.store().recent().is_empty());
    import(&mut peer).unwrap();
    peer.refresh_shared_stores();
    assert!(peer.store().recent().is_empty());
    assert_eq!(peer.store().resume_path(&movie), 20.);

    // A first play with no disk baseline would otherwise match the imported
    // empty file, both in the waiting worker and in the later peer refresh.
    let other = rig.dir.0.join("other.mp4");
    let pending = flush(&mut peer, &other, 40.);
    std::fs::write(source.join("records.tsv"), b"").unwrap();
    import(&mut peer).unwrap();
    assert!(!peer.is_store_flush_in_flight());
    let cancelled = pending.run();
    assert!(!cancelled.succeeded());
    peer.refresh_shared_stores();
    assert!(peer.store().records().is_empty());
    assert!(
        std::fs::read(target.join("records.tsv"))
            .unwrap()
            .is_empty()
    );
    let next = flush(&mut peer, &movie, 60.);
    assert!(peer.complete_store_flush(cancelled).is_none());
    assert!(peer.is_store_flush_in_flight());
    assert!(peer.complete_store_flush(next.run()).is_none());
    assert_eq!(Store::load_from_dir(&target).resume_path(&movie), 60.);
}

#[test]
fn store_flush_state_keeps_in_flight_fenced_when_clean_blocked_or_wouldblock() {
    let mut rig = CatalogRig::new("store-flush-fencing");
    let ep1 = rig.dir.0.join("ep1.mkv");
    let ep2 = rig.dir.0.join("ep2.mkv");
    std::fs::write(&ep1, b"1").unwrap();
    std::fs::write(&ep2, b"2").unwrap();

    let prog1 = Some(PlayerProgress::Local {
        path: ep1.clone(),
        pos: 40.0,
        dur: 120.0,
        eof: false,
    });
    let intent1 = rig
        .catalog
        .flush_progress(prog1, true, false, false)
        .expect("flush #1 starts");
    assert!(rig.catalog.is_store_flush_in_flight());
    assert!(rig.catalog.store().is_dirty());

    // Case A: Synchronous save while flush #1 is in flight commits on disk, aborts flush #1,
    // and receipt #1 is still forwarded safely to `Store::finish_progress_flush` so subsequent
    // async flushes NEVER deadlock `prepare_progress_flush`.
    rig.catalog.save_progress_sync(None, true, false, false);
    assert!(!rig.catalog.is_store_flush_in_flight());
    assert!(!rig.catalog.store().is_dirty());
    let receipt1 = intent1.run();
    assert!(!receipt1.succeeded());
    assert!(rig.catalog.complete_store_flush(receipt1).is_none());
    assert!(!rig.catalog.is_store_flush_in_flight());

    // Case B: While flush #2 is in flight, mutate progress (`dirty == true`), contend
    // `records.lock`, and call `save_progress_sync` -> `Store::save()` fails with WouldBlock,
    // yet `is_store_flush_in_flight()` MUST stay true so no overlapping flush #3 launches!
    let prog2 = Some(PlayerProgress::Local {
        path: ep1.clone(),
        pos: 60.0,
        dur: 120.0,
        eof: false,
    });
    let intent2 = rig
        .catalog
        .flush_progress(prog2, true, false, false)
        .expect("flush #2 starts");
    assert!(rig.catalog.is_store_flush_in_flight());

    let prog3 = Some(PlayerProgress::Local {
        path: ep2.clone(),
        pos: 75.0,
        dur: 180.0,
        eof: false,
    });
    let lock = iris_base::fs_util::lock_file(&rig.data_dir().join("records.lock")).unwrap();
    rig.catalog
        .save_progress_sync(prog3.clone(), true, false, false);
    assert!(
        rig.catalog.is_store_flush_in_flight(),
        "WouldBlock save must keep flush #2 slot occupied"
    );
    assert!(
        rig.catalog
            .flush_progress(prog3.clone(), true, false, false)
            .is_none(),
        "overlapping flush must be blocked until receipt #2 settles"
    );
    // Run aborted flush #2, then release lock and settle receipt #2 -> slot clears without
    // tight-looping on failure, and the next persistence event launches flush #3 without deadlock!
    let receipt2 = intent2.run();
    assert!(!receipt2.succeeded());
    drop(lock);
    assert!(rig.catalog.complete_store_flush(receipt2).is_none());
    assert!(!rig.catalog.is_store_flush_in_flight());
    let cont = rig
        .catalog
        .flush_progress(prog3, true, false, false)
        .expect("next flush schedules flush #3 cleanly without deadlock");
    let receipt3 = cont.run();
    assert!(receipt3.succeeded());
    assert!(rig.catalog.complete_store_flush(receipt3).is_none());
    assert!(!rig.catalog.is_store_flush_in_flight());
    let disk = Store::load_from_dir(&rig.data_dir());
    assert!((disk.resume_path(&ep2) - 75.0).abs() < 0.01);

    // Case C: Calling `reconcile_plugin_store_edits` while flush #4 is in flight and store is
    // still dirty (or write-blocked) MUST NOT prematurely clear the in-flight slot.
    let prog4 = Some(PlayerProgress::Local {
        path: ep2.clone(),
        pos: 90.0,
        dur: 180.0,
        eof: false,
    });
    let intent4 = rig
        .catalog
        .flush_progress(prog4, true, false, false)
        .expect("flush #4 starts");
    rig.catalog.reconcile_plugin_store_edits();
    assert!(
        rig.catalog.is_store_flush_in_flight(),
        "reconcile_plugin_store_edits must keep in-flight slot while store is dirty"
    );
    let receipt4 = intent4.run();
    assert!(receipt4.succeeded());
    assert!(rig.catalog.complete_store_flush(receipt4).is_none());
    assert!(!rig.catalog.is_store_flush_in_flight());
}

#[test]
fn privacy_guard_holds_progress_and_suppression_for_active_private_media() {
    let mut rig = CatalogRig::new("catalog-private-media-guard");
    let clip = rig.dir.0.join("secret.mkv");
    std::fs::write(&clip, b"secret").unwrap();
    let uri = MediaUri::Local(clip.clone());

    assert!(rig.catalog.sync_queue_privacy(true));
    rig.catalog.bind_media_privacy(true);
    rig.catalog
        .record_media_opened(Some(uri.clone()), true, None);
    // Leaving privacy mode while the private media is STILL open keeps progress suppressed.
    assert!(rig.catalog.sync_queue_privacy(false));
    assert!(rig.catalog.store().playback_progress_suppressed());
    let prog = Some(PlayerProgress::Local {
        path: clip.clone(),
        pos: 50.0,
        dur: 120.0,
        eof: false,
    });
    assert!(
        !rig.catalog
            .record_progress(prog.clone(), true, false, false),
        "record_progress must still respect current_media_private after leaving privacy mode"
    );

    // Opening a public media clears `current_media_private` and re-enables recording.
    rig.catalog.bind_media_privacy(false);
    rig.catalog.record_media_opened(Some(uri), true, None);
    assert!(!rig.catalog.store().playback_progress_suppressed());
    assert!(rig.catalog.record_progress(prog, true, false, false));
}

#[test]
fn event_flush_is_noop_when_position_unchanged_or_within_deadband() {
    let mut rig = CatalogRig::new("catalog-paused-noop-flush");
    let clip = rig.dir.0.join("paused.mkv");
    std::fs::write(&clip, b"video").unwrap();
    let initial = Some(PlayerProgress::Local {
        path: clip.clone(),
        pos: 42.0,
        dur: 120.0,
        eof: false,
    });

    let first = rig
        .catalog
        .flush_progress(initial.clone(), true, false, false)
        .expect("initial progress flushes once");
    let receipt = first.run();
    assert!(receipt.succeeded());
    assert!(rig.catalog.complete_store_flush(receipt).is_none());
    assert!(!rig.catalog.store().is_dirty());

    let records_path = rig.data_dir().join("records.tsv");
    let saved = std::fs::read_to_string(&records_path).unwrap();

    // Repeated persistence events (e.g. blur after pause) with identical position or within
    // the 0.25s deadband must not schedule any flush or touch `records.tsv`.
    assert!(
        rig.catalog
            .flush_progress(initial, true, false, false)
            .is_none()
    );
    assert!(
        rig.catalog
            .flush_progress(
                Some(PlayerProgress::Local {
                    path: clip,
                    pos: 42.15,
                    dur: 120.0,
                    eof: false,
                }),
                true,
                false,
                false,
            )
            .is_none()
    );
    assert!(!rig.catalog.store().is_dirty());
    assert_eq!(std::fs::read_to_string(&records_path).unwrap(), saved);
}
