//! Async generation fencing and cross-source play queue / IPC batch planning tests.

use crate::test_support::command_spec;
use std::path::PathBuf;
use std::time::Instant;

use iris_api::v2::{
    Capability, HostCommand, Id, Reply,
    source::{PlaylistEntry, ResolvedMedia, SourceDescriptor, SourcePage},
    stream::{RemoteResource, StreamSource, StreamSpec},
};
use iris_api::{SourceEntryKind, StatusBadge};
use iris_core::catalog::{
    CatalogItem, LocalDirectory, MediaFilter, PlayQueue, QueueItem, QueueOrder, SidebarMode,
};
use iris_core::library::{self, FolderEntry, Kind, ScanResult, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_core::playlist::PlaylistError;
use iris_core::store::{QueueStoreError, Store};

use super::{CatalogRig, NEXT, SHUFFLE_NEXT, WRAP_NEXT, WRAP_SHUFFLE_NEXT};
use crate::catalog::{
    CatalogItemKey, DirectStreamTarget, OpenMediaBatchAction, PlaylistExportOutcome, StepAction,
    StepOptions, can_step_queue, export_queue_to_m3u8_file, load_playlist_from_path,
    parse_direct_stream_input, plan_open_paths, resolve_queue_paths,
};
use crate::plugins::{PluginContext, ResolveEntryParams, SourceBrowseParams};
use crate::test_support::{
    LoopbackMediaServer, build_routed_wat, source_entry, source_page, wait_until,
};

/// Model the native open completing between navigation gestures.
fn confirmed_queue_step(rig: &mut CatalogRig, cur: &MediaUri, opts: StepOptions) -> StepAction {
    let action = rig.step(Some(cur), opts);
    if let StepAction::OpenMediaUri { uri, intent, .. } = &action {
        rig.catalog.confirm_stream_item(
            &rig.plugins,
            crate::plugins::ConfirmedStreamItem::Queue {
                uri: uri.clone(),
                entry: None,
                replay: intent.replay(),
                interrupted: *intent != crate::MediaOpenIntent::ManualQueue,
            },
        );
        rig.catalog
            .record_media_opened(Some(uri.clone()), false, None);
    } else if let StepAction::OpenCatalogItem(item) = &action {
        rig.catalog.select_playlist_source(item.uri.clone());
        rig.catalog
            .record_media_opened(Some(item.uri.clone()), false, None);
    }
    action
}

#[test]
fn async_generation_fencing_discards_stale_local_refresh_plugin_page_and_favorite_scan() {
    let mut rig = CatalogRig::new("catalog-fencing");
    let folder_a = rig.dir.0.join("FolderA");
    let folder_b = rig.dir.0.join("FolderB");
    std::fs::create_dir_all(&folder_a).unwrap();
    std::fs::create_dir_all(&folder_b).unwrap();
    let file_a1 = folder_a.join("a1.mp4");
    let file_a2 = folder_a.join("a2.mp4");
    let file_b1 = folder_b.join("b1.mp4");
    std::fs::write(&file_a1, b"a1").unwrap();
    std::fs::write(&file_b1, b"b1").unwrap();

    let scan_a = library::scan_local_or_share(&folder_a);
    let scan_b = library::scan_local_or_share(&folder_b);
    rig.show_directory(folder_a.clone(), scan_a.entries.clone(), None, None);

    // 1a. Refresh ticket superseded by switching to `folder_b` must be discarded.
    let stale_switch_ticket = rig.catalog.begin_local_directory_refresh().unwrap();
    std::fs::write(&file_a2, b"a2").unwrap();
    let stale_scan_a = match stale_switch_ticket.run_scan() {
        crate::catalog::LocalRefreshOutcome::Local(scan) => scan,
        crate::catalog::LocalRefreshOutcome::Archive(_) => panic!("expected local scan"),
    };
    rig.show_directory(folder_b.clone(), scan_b.entries, None, None);
    assert!(!rig.catalog.finish_local_directory_refresh(
        &stale_switch_ticket,
        crate::catalog::LocalRefreshOutcome::Local(stale_scan_a.clone()),
        false,
        &rig.plugins,
        None,
        None,
    ));
    assert_eq!(rig.catalog.items().len(), 1);
    assert_eq!(rig.catalog.items()[0].name, "b1.mp4");

    // 1b. Two overlapping refreshes on `folder_a`: older ticket rejected without clobbering newer ticket!
    rig.show_directory(folder_a.clone(), scan_a.entries, None, None);
    let older_ticket = rig.catalog.begin_local_directory_refresh().unwrap();
    let newer_ticket = rig.catalog.begin_local_directory_refresh().unwrap();
    assert_ne!(older_ticket.generation, newer_ticket.generation);
    assert!(!rig.catalog.finish_local_directory_refresh(
        &older_ticket,
        crate::catalog::LocalRefreshOutcome::Local(ScanResult::default()),
        false,
        &rig.plugins,
        None,
        None,
    ));
    assert!(!rig.catalog.finish_local_directory_refresh(
        &newer_ticket,
        crate::catalog::LocalRefreshOutcome::Local(stale_scan_a.clone()),
        true,
        &rig.plugins,
        None,
        None,
    ));
    // A result fenced by media loading still retires its request slot. A later
    // refresh must be able to start without another navigation bump.
    assert!(!rig.catalog.is_local_directory_refresh_in_flight());
    let retry_ticket = rig.catalog.begin_local_directory_refresh().unwrap();
    assert_ne!(retry_ticket.generation, newer_ticket.generation);
    assert!(rig.catalog.finish_local_directory_refresh(
        &retry_ticket,
        crate::catalog::LocalRefreshOutcome::Local(stale_scan_a),
        false,
        &rig.plugins,
        None,
        None,
    ));
    assert_eq!(rig.catalog.items().len(), 2);

    // 2. Late plugin browse page arriving AFTER user returned to `Local` is fenced out.
    let init_sources = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetSources {
            sources: vec![SourceDescriptor {
                id: "slow".into(),
                name: "Slow Cloud".into(),
                ..Default::default()
            }],
        }],
    })
    .unwrap();
    let late_page = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ProvideSourcePage {
            request_id: Id(999_999_991),
            page: Box::new(SourcePage {
                entries: vec![source_entry(
                    "ghost",
                    "GhostEntry.mp4",
                    SourceEntryKind::Video,
                )],
                ..source_page("slow", "Stale Cloud Page")
            }),
        }],
    })
    .unwrap()
    .replace("999999991", "{{SAVED_REQ}}");
    let save_browse_req = format!(
        "{{{{SAVE_REQ}}}}{}",
        serde_json::to_string(&Reply::Ok {
            ok: vec![HostCommand::SetStatuses {
                badges: vec![StatusBadge {
                    id: "late".into(),
                    text: "browse_seen".into(),
                    tooltip: None,
                    accent: false,
                    action_id: None,
                    color: None,
                }],
            }],
        })
        .unwrap()
    );
    let ack_barrier = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetStatuses {
            badges: vec![StatusBadge {
                id: "late".into(),
                text: "late_flushed".into(),
                tooltip: None,
                accent: false,
                action_id: None,
                color: None,
            }],
        }],
    })
    .unwrap();
    let wat = build_routed_wat(
        &[
            (b"w_opened", &init_sources),
            (b"ce_brows", &save_browse_req),
            (b"emit_old", &late_page),
            (b"ack_fifo", &ack_barrier),
        ],
        r#"{"ok":[]}"#,
    );
    rig.install_plugin(
        "demo.slow",
        &[Capability::MediaSource, Capability::UiStatus],
        &[
            command_spec("emit_old", "Emit Stale"),
            command_spec("ack_fifo", "Ack Barrier"),
        ],
        &wat,
    );
    rig.wait_for_source("demo.slow", "slow");

    let (started, _) = rig.catalog.browse_plugin_source(
        &mut rig.plugins,
        SourceBrowseParams {
            plugin_id: "demo.slow",
            source_id: "slow",
            folder_id: None,
            page: None,
            query: None,
        },
        Instant::now(),
    );
    assert!(started);
    wait_until("guest received browse request_id", || {
        let _ = rig.poll(Instant::now());
        rig.plugins
            .window()
            .status_badges()
            .iter()
            .any(|(_, b)| b.text == "browse_seen")
    });
    let _ = rig
        .catalog
        .browse_local_source(&mut rig.plugins, None, None);
    assert!(rig.catalog.active_source().is_local());

    for cmd_id in ["emit_old", "ack_fifo"] {
        let plugins = &mut rig.plugins;
        let player = &mut rig.player;
        let settings = &rig.settings;
        let _ = rig.catalog.with_plugin_parts(|store, active_source| {
            plugins.invoke_command(
                PluginContext {
                    player,
                    store,
                    settings,
                    active_source,
                    ownership: None,
                },
                "demo.slow",
                cmd_id,
                Instant::now(),
            )
        });
    }
    wait_until("late page reply flushed through FIFO actor", || {
        let _ = rig.poll(Instant::now());
        rig.plugins
            .window()
            .status_badges()
            .iter()
            .any(|(_, b)| b.text == "late_flushed")
    });
    assert!(rig.catalog.active_source().is_local());
    assert!(
        !rig.catalog
            .items()
            .iter()
            .any(|i| i.name == "GhostEntry.mp4"),
        "late plugin browse page must never overwrite active local catalog"
    );

    // 3. Favorite background scan fencing when favorites mutate mid-scan.
    let uri_a1 = MediaUri::Local(file_a1.clone());
    let uri_b1 = MediaUri::Local(file_b1.clone());
    assert!(
        rig.catalog
            .toggle_favorite(&uri_a1, &rig.plugins, None, None)
    );
    rig.catalog.set_filter(MediaFilter::FavoritesOnly, None);
    let fav_job_1 = rig
        .catalog
        .begin_favorite_scan()
        .expect("scan #1 scheduled");
    assert!(rig.catalog.is_favorite_scan_in_flight());
    assert!(
        rig.catalog.begin_favorite_scan().is_none(),
        "duplicate scan blocked while in flight"
    );

    assert!(
        rig.catalog
            .toggle_favorite(&uri_b1, &rig.plugins, None, None)
    );
    assert!(!rig.catalog.is_favorite_scan_in_flight());
    let fav_job_2 = rig
        .catalog
        .begin_favorite_scan()
        .expect("scan #2 scheduled with bumped generation");
    assert_ne!(fav_job_1.generation(), fav_job_2.generation());

    assert!(!rig.catalog.finish_favorite_scan(fav_job_1.run(), None));
    assert!(rig.catalog.is_favorite_scan_in_flight());
    assert_eq!(rig.catalog.row_count(), 0);

    assert!(rig.catalog.finish_favorite_scan(fav_job_2.run(), None));
    assert!(!rig.catalog.is_favorite_scan_in_flight());
    assert_eq!(rig.catalog.items().len(), 2);

    // 4. `begin_remote_load` cancels superseded token & shares serialized `remote_work_slot`.
    let (cancel_1, slot_1) = rig.catalog.begin_remote_load();
    assert!(rig.catalog.has_remote_load());
    assert!(!cancel_1.is_cancelled());
    let guard = slot_1.try_lock().expect("first probe acquires slot");
    let (cancel_2, slot_2) = rig.catalog.begin_remote_load();
    assert!(cancel_1.is_cancelled());
    assert!(!cancel_2.is_cancelled());
    assert!(slot_2.try_lock().is_none());
    drop(guard);
    assert!(slot_2.try_lock().is_some());
    assert!(rig.catalog.cancel_remote_load());
    assert!(cancel_2.is_cancelled());
    assert!(!rig.catalog.has_remote_load());
}

#[test]
fn remote_playlist_titles_do_not_reclassify_streams_when_opened() {
    for (file, title, expected) in [
        ("cover.png", "封面", Kind::Photo),
        ("track.MP3?preview=cover.jpg", "Audio URL", Kind::Audio),
        ("clip.mp4", "poster.png", Kind::Video),
    ] {
        let text = format!("#EXTM3U\n#EXTINF:-1,{title}\nhttps://cdn.example.com/{file}\n");
        let parsed =
            iris_core::playlist::parse_local_playlist(text.as_bytes(), std::path::Path::new("."))
                .unwrap();
        let item = parsed.entries.into_iter().next().unwrap();
        assert_eq!(item.kind, expected);
        let MediaUri::HttpUrl(url) = &item.uri else {
            panic!("expected HTTP item")
        };
        let DirectStreamTarget::Remote(request) =
            parse_direct_stream_input(iris_core::locale::UiLocale::En, url, Some(item.title))
        else {
            panic!("expected remote request")
        };
        assert_eq!(request.kind, expected);
        assert_eq!(request.title, title);
        assert_eq!(request.uri, item.uri);
    }
}

#[test]
fn document_batches_respect_the_first_content_path_and_keep_package_review() {
    let paths = |names: &[&str]| plan_open_paths(names.iter().map(PathBuf::from).collect());
    let docs = paths(&[
        "addon.irisplugin",
        "a.Pdf",
        "second.IRISPLUGIN",
        "b.pptx",
        "clip.mp4",
        "clip.srt",
    ]);
    assert_eq!(docs.package_to_review, Some("addon.irisplugin".into()));
    assert_eq!(
        docs.media_action,
        OpenMediaBatchAction::Document("a.Pdf".into())
    );
    assert!(docs.subtitles.is_empty());
    assert_eq!(docs.ignored_paths, 3);

    let media = paths(&["a.srt", "a.mp4", "deck.PPTX", "b.mov"]);
    assert_eq!(
        media.media_action,
        OpenMediaBatchAction::MultiQueue(vec!["a.mp4".into(), "b.mov".into()])
    );
    assert_eq!(media.subtitles, [PathBuf::from("a.srt")]);
    assert_eq!(media.ignored_paths, 1);

    let solo = paths(&["deck.pptx"]);
    assert_eq!(
        solo.media_action,
        OpenMediaBatchAction::Document("deck.pptx".into())
    );
    assert_eq!(solo.ignored_paths, 0);
}

#[test]
fn queue_drop_skips_media_named_folders_while_multi_open_expands_them() {
    let dir = crate::test_support::TempDir::new("queue-drop-folders");
    let folder = dir.0.join("series.mp4");
    std::fs::create_dir(&folder).unwrap();
    let episode = folder.join("episode.mp4");
    let clip = dir.0.join("clip.mp4");
    let offline = dir.0.join("offline.mp4");
    std::fs::write(&episode, b"episode").unwrap();
    std::fs::write(&clip, b"clip").unwrap();
    let queued_folder = crate::catalog::resolve_queue_folder(&folder);
    let paths = vec![folder, offline.clone(), clip.clone()];
    let queued = resolve_queue_paths(paths.clone());
    assert_eq!(
        queued,
        [
            QueueItem::new(MediaUri::Local(offline), "offline.mp4", Kind::Video),
            QueueItem::new(MediaUri::Local(clip.clone()), "clip.mp4", Kind::Video),
        ]
    );
    let playlist = dir.0.join("mix.m3u8");
    std::fs::write(
        &playlist,
        "#EXTINF:-1,Folder\nseries.mp4\noffline.mp4\nclip.mp4\n",
    )
    .unwrap();
    assert_eq!(load_playlist_from_path(&playlist).unwrap(), (queued, 1));

    let opened = iris_core::player::prepare_queue(paths).unwrap();
    assert_eq!(opened.target(), Some(episode.as_path()));
    let entries = opened.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(queued_folder, [QueueItem::from_local_entry(&entries[0])]);
    assert_eq!(entries[1].path, clip);
    assert_eq!(entries[1].size, 4);
    let favorite = crate::catalog::fav_uri_to_catalog_item((MediaUri::Local(clip), None));
    assert_eq!(favorite, CatalogItem::from_local_entry(&entries[1]));
}

#[cfg(unix)]
#[test]
fn playlist_roundtrip_keeps_photo_link_and_target_as_distinct_queue_entries() {
    let dir = crate::test_support::TempDir::new("playlist-photo-link");
    let file = dir.0.join("real.png");
    let alias = dir.0.join("alias.png");
    std::fs::write(&file, b"photo").unwrap();
    std::os::unix::fs::symlink(&file, &alias).unwrap();
    let dropped = resolve_queue_paths(vec![alias, file]);
    let playlist = dir.0.join("photos.m3u8");
    let exported = export_queue_to_m3u8_file(&dropped, &playlist).unwrap();
    assert_eq!(exported.exported, 2);
    let (imported, skipped) = load_playlist_from_path(&playlist).unwrap();
    assert_eq!(skipped, 0);
    let mut queue = PlayQueue::new();
    assert_eq!(queue.extend(imported), 2);
    assert_eq!(queue.items(), dropped);
}

#[cfg(unix)]
#[test]
fn photo_link_keeps_its_prefetch_key_and_queue_position_after_open() {
    use crate::catalog::{NativeOpen, SourceOrigin};

    let mut rig = CatalogRig::new("queue-photo-link");
    let album = rig.dir.0.join("album");
    let real = rig.dir.0.join("real.png");
    std::fs::create_dir(&album).unwrap();
    let [a, b, c] = ["A.png", "B.png", "C.png"].map(|name| album.join(name));
    for path in [&a, &real, &c] {
        std::fs::write(path, b"P1\n1 1\n0\n").unwrap();
    }
    std::os::unix::fs::symlink(&real, &b).unwrap();
    let entries = library::scan_local_or_share(&album).entries;
    rig.show_directory(album, entries, None, None);
    let catalog = &mut rig.catalog;
    assert_eq!(catalog.extend_queue_from_catalog(&rig.plugins), 3);
    assert_eq!(
        resolve_queue_paths(vec![b.clone()]),
        [catalog.queue().items()[1].clone()]
    );

    let [a, b, c] = [a, b, c].map(MediaUri::from);
    let plan = catalog.photo_prefetch_plan(Some(&a), Some(&a), 1, 0, &[]);
    assert_eq!(plan.targets[1].uri, b);
    catalog.prepare_native_queue_item(Some(&b), false);
    let prepared = iris_core::player::prepare(b.as_local_path().unwrap(), None).unwrap();
    let opened = prepared.target_uri().unwrap();
    assert_eq!(opened, plan.targets[1].uri);
    assert!(matches!(
        catalog.reserve_native_item(&opened, None),
        NativeOpen::Queue(None)
    ));
    assert_eq!(catalog.queue_playback(Some(&opened)), (true, Some(1)));
    for (delta, expected) in [(1, c), (-1, a)] {
        assert!(matches!(
            catalog.photo_step_target(&opened, delta),
            Some(StepAction::OpenMediaUri { uri, .. }) if uri == expected
        ));
    }

    catalog.prepare_native_source(b);
    assert!(matches!(
        catalog.reserve_native_item(&opened, None),
        NativeOpen::Source(SourceOrigin::Explicit)
    ));
}

#[test]
fn cross_source_play_queue_ipc_batch_planning_and_step_priority() {
    let server = LoopbackMediaServer::start(b"FAKEVIDEO".to_vec());
    let mut rig = CatalogRig::new("catalog-queue-step");
    let media_dir = rig.dir.0.join("QueueMedia");
    std::fs::create_dir_all(&media_dir).unwrap();
    let local_a = media_dir.join("01_intro.mp4");
    let local_b = media_dir.join("02_main.mkv");
    let sub_a = media_dir.join("01_intro.srt");
    let sub_b = media_dir.join("02_main.ASS");
    let pkg = media_dir.join("addon.IRISPLUGIN");
    std::fs::write(&local_a, b"v1").unwrap();
    std::fs::write(&local_b, b"v2").unwrap();
    std::fs::write(&sub_a, b"1").unwrap();
    std::fs::write(&sub_b, b"2").unwrap();
    std::fs::write(&pkg, b"zip").unwrap();

    let batch = plan_open_paths(vec![
        PathBuf::new(),
        sub_a.clone(),
        pkg.clone(),
        local_a.clone(),
        sub_b.clone(),
        local_b.clone(),
    ]);
    assert_eq!(batch.package_to_review, Some(pkg));
    assert_eq!(
        batch.media_action,
        OpenMediaBatchAction::MultiQueue(vec![local_a.clone(), local_b.clone()])
    );
    assert_eq!(batch.subtitles, vec![sub_a, sub_b]);

    let single_plan = plan_open_paths(vec![local_a.clone()]);
    assert_eq!(
        single_plan.media_action,
        OpenMediaBatchAction::SinglePath(local_a.clone())
    );

    assert!(matches!(
        parse_direct_stream_input(iris_core::locale::UiLocale::ZhHans, "   ", None),
        DirectStreamTarget::Empty
    ));
    let local_str = local_a.to_string_lossy().into_owned();
    assert!(matches!(
        parse_direct_stream_input(iris_core::locale::UiLocale::ZhHans, &local_str, None),
        DirectStreamTarget::LocalPath(p) if p == local_a
    ));
    assert!(matches!(
        parse_direct_stream_input(
            iris_core::locale::UiLocale::ZhHans,
            "ftp://files.example.com/a.mp4",
            None,
        ),
        DirectStreamTarget::InvalidScheme
    ));
    match parse_direct_stream_input(
        iris_core::locale::UiLocale::ZhHans,
        "https://stream.example.com/live/index.m3u8",
        None,
    ) {
        DirectStreamTarget::Remote(req) => {
            assert!(!req.is_live);
            assert_eq!(req.kind, Kind::Video);
            assert_eq!(req.title, "index.m3u8");
        }
        other => panic!("expected Remote request, got {other:?}"),
    }
    for vod_url in [
        "https://cdn.example.com/olive.mp4",
        "https://cdn.example.com/deliver.mp4",
    ] {
        match parse_direct_stream_input(iris_core::locale::UiLocale::ZhHans, vod_url, None) {
            DirectStreamTarget::Remote(req) => assert!(!req.is_live, "{vod_url}"),
            other => panic!("expected Remote request for {vod_url}, got {other:?}"),
        }
    }

    let mut standalone_q = PlayQueue::new();
    let u1 = MediaUri::Local(local_a.clone());
    let u2 = MediaUri::Local(local_b.clone());
    assert!(!can_step_queue(&standalone_q, None, 1));
    standalone_q.push(QueueItem::new(u2.clone(), "Main", Kind::Video));
    assert!(can_step_queue(&standalone_q, None, 1));
    assert!(can_step_queue(&standalone_q, Some(&u1), 1));
    assert!(!can_step_queue(&standalone_q, Some(&u2), 1));

    let resolved = resolve_queue_paths(vec![local_a.clone()]);
    assert_eq!(resolved.len(), 1);
    let (added, auto_open) = rig.catalog.insert_queue_items(resolved, None, true);
    assert_eq!(added, 1);
    assert_eq!(auto_open.as_ref().map(|q| &q.uri), Some(&u1));

    let plugin_uri = MediaUri::Plugin {
        plugin_id: "iris.webdav".into(),
        source_id: "nas".into(),
        entry_id: "/Anime/ep2.mkv".into(),
    };
    let http_uri = MediaUri::HttpUrl("https://cdn.example.com/ep3.mp4".into());
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(plugin_uri.clone(), "EP2", Kind::Video))
    );
    assert!(
        !rig.catalog
            .push_queue_item(QueueItem::new(plugin_uri.clone(), "EP2 dup", Kind::Video)),
        "duplicate URI rejected"
    );
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(http_uri.clone(), "EP3", Kind::Video))
    );
    assert_eq!(rig.catalog.queue().len(), 3);

    // Deletion-gap anchor stepping: removing middle `plugin_uri` steps `plugin_uri + 1 -> http_uri`!
    assert!(rig.catalog.remove_queue_uri(&plugin_uri));
    match rig.step(Some(&plugin_uri), NEXT) {
        StepAction::OpenMediaUri { uri, title, .. } => {
            assert_eq!(uri, http_uri);
            assert_eq!(title.as_deref(), Some("EP3"));
        }
        other => panic!("expected OpenMediaUri(http_uri), got {other:?}"),
    }
    match rig.step(Some(&http_uri), NEXT) {
        StepAction::EndOfQueue => {}
        other => panic!("expected EndOfQueue without wrap, got {other:?}"),
    }

    rig.catalog.clear_queue();
    let scan = library::scan_local_or_share(&media_dir);
    rig.catalog.set_local_directory(
        LocalDirectory {
            folder: Some(media_dir.clone()),
            entries: scan.entries,
            subfolders: vec![FolderEntry {
                name: "Extras".into(),
                path: media_dir.join("Extras"),
            }],
        },
        &rig.plugins,
        Some(&u1),
        Some(local_a.as_path()),
    );
    match rig.step(Some(&u1), NEXT) {
        StepAction::OpenCatalogItem(CatalogItem { uri, .. }) => assert_eq!(uri, u2),
        other => panic!("expected OpenCatalogItem(u2), got {other:?}"),
    }
    match rig.step(Some(&u2), NEXT) {
        StepAction::EndOfList => {}
        other => panic!("expected EndOfList, got {other:?}"),
    }
    assert_eq!(
        rig.catalog.extend_queue_from_catalog(&rig.plugins),
        2,
        "folders skipped when extending queue from catalog"
    );
    assert_eq!(
        rig.catalog.remove_queue_at(0).map(|q| q.uri),
        Some(u1.clone())
    );

    // Non-empty PlayQueue must NOT hijack Prev/Next for unrelated local folders/photos.
    let other_dir = rig.dir.0.join("PhotoTrip");
    std::fs::create_dir_all(&other_dir).unwrap();
    let photo_1 = other_dir.join("01.jpg");
    let photo_2 = other_dir.join("02.jpg");
    std::fs::write(&photo_1, b"jpg1").unwrap();
    std::fs::write(&photo_2, b"jpg2").unwrap();
    let photo_scan = library::scan_local_or_share(&other_dir);
    let p1_uri = MediaUri::Local(photo_1.clone());
    let p2_uri = MediaUri::Local(photo_2.clone());
    rig.show_directory(
        other_dir,
        photo_scan.entries,
        Some(&p1_uri),
        Some(photo_1.as_path()),
    );
    // 插队: a non-empty queue cuts in on an unrelated source item, is consumed as it
    // plays, then playback returns to the source item after the one it cut in on.
    assert_eq!(rig.catalog.queue().len(), 1);
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&p1_uri), 1, false)
    );
    let next = |rig: &mut CatalogRig, cur: &MediaUri| {
        confirmed_queue_step(
            rig,
            cur,
            StepOptions {
                delta: 1,
                wrap: false,
                shuffle: false,
            },
        )
    };
    match next(&mut rig, &p1_uri) {
        StepAction::OpenMediaUri { uri, .. } => assert_eq!(uri, u2),
        other => panic!("expected the queue head to cut in, got {other:?}"),
    }
    assert_eq!(rig.catalog.queue_return_anchor(), Some(&p1_uri));
    let view = crate::sidebar_pages::PlaylistView::new(&rig.catalog, &rig.plugins, Some(&u2));
    assert_eq!(view.current_queue_index(), Some(0));
    assert_eq!(view.queue_len(), 1);
    assert_eq!(
        view.position(),
        Some((1, 2)),
        "header counts the source item cut in on"
    );
    assert_eq!(view.visible_source_len(), 2);
    assert!(!view.number_grid());
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&u2), 1, false)
    );
    match next(&mut rig, &u2) {
        StepAction::OpenCatalogItem(CatalogItem { uri, .. }) => assert_eq!(uri, p2_uri),
        other => panic!("expected hand-back to the source after p1, got {other:?}"),
    }
    assert!(rig.catalog.queue().is_empty(), "played queue item consumed");
    assert_eq!(
        rig.catalog
            .queue_played()
            .iter()
            .map(|q| &q.item.uri)
            .collect::<Vec<_>>(),
        [&u2]
    );
    assert_eq!(rig.catalog.queue_return_anchor(), None);
    // With the queue empty the source steps on as before.
    match next(&mut rig, &p1_uri) {
        StepAction::OpenCatalogItem(CatalogItem { uri, .. }) => assert_eq!(uri, p2_uri),
        other => panic!("expected local photo step to p2, got {other:?}"),
    }
    // Restore original media_dir listing before continuing plugin playlist test.
    let scan_restore = library::scan_local_or_share(&media_dir);
    rig.show_directory(
        media_dir.clone(),
        scan_restore.entries,
        Some(&u1),
        Some(local_a.as_path()),
    );

    // Plugin playlist takes precedence over local catalog when queue is empty!
    rig.catalog.clear_queue();
    let init_feed = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetSources {
            sources: vec![SourceDescriptor {
                id: "feed".into(),
                name: "Feed".into(),
                ..Default::default()
            }],
        }],
    })
    .unwrap();
    let req_origin = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::RequestOrigin {
            request_id: Id(1),
            origin: server.url.clone(),
        }],
    })
    .unwrap();
    let make_resolve = |entry_id: &str, playlist: Vec<PlaylistEntry>| {
        serde_json::to_string(&Reply::Ok {
            ok: vec![HostCommand::ResolveStream {
                request_id: Id(999_999_991),
                media: Box::new(ResolvedMedia {
                    details: None,
                    playlist_index: None,
                    default_start: None,
                    stream: StreamSpec {
                        source_id: Some("feed".into()),
                        entry_id: Some(entry_id.into()),
                        title: Some(format!("Playlist {entry_id}")),
                        kind: Some(SourceEntryKind::Video),
                        is_live: false,
                        source: StreamSource::DirectHttp {
                            primary: RemoteResource {
                                url: format!("{}/{entry_id}.mp4", server.url),
                                headers: Vec::new(),
                                origin_grant: Some(Id(999_999_992)),
                            },
                            fallback_urls: Vec::new(),
                            identity: None,
                        },
                        variants: Vec::new(),
                        active_variant: None,
                        audio_tracks: Vec::new(),
                        subtitles: Vec::new(),
                    },
                    playlist,
                    start_position_secs: None,
                    chapters: Vec::new(),
                    heat: Vec::new(),
                    skip: Vec::new(),
                }),
            }],
        })
        .unwrap()
        .replace("999999991", "{{REQ}}")
        .replace("999999992", "{{GRANT}}")
    };
    let two_ep_playlist = vec![
        PlaylistEntry {
            details: None,
            variants: Vec::new(),
            source_id: "feed".into(),
            entry_id: "ep1".into(),
            title: "EP1".into(),
            kind: None,
            duration: None,
            subtitle: None,
        },
        PlaylistEntry {
            details: None,
            variants: Vec::new(),
            source_id: "feed".into(),
            entry_id: "ep2".into(),
            title: "EP2".into(),
            kind: None,
            duration: None,
            subtitle: None,
        },
    ];
    let solo_playlist = vec![PlaylistEntry {
        details: None,
        variants: Vec::new(),
        source_id: "feed".into(),
        entry_id: "ep9".into(),
        title: "Solo".into(),
        kind: None,
        duration: None,
        subtitle: None,
    }];
    let resolve_ep1 = make_resolve("ep1", two_ep_playlist.clone());
    let resolve_ep2 = make_resolve("ep2", two_ep_playlist);
    let resolve_solo = make_resolve("ep9", solo_playlist);
    let resolve_wat = build_routed_wat(
        &[
            (b"w_opened", &init_feed),
            (b"auth_org", &req_origin),
            (b"id\":\"ep1", &resolve_ep1),
            (b"id\":\"ep2", &resolve_ep2),
            (b"id\":\"ep9", &resolve_solo),
        ],
        r#"{"ok":[]}"#,
    );
    rig.install_plugin(
        "demo.playlist",
        &[
            Capability::MediaSource,
            Capability::NetHttp,
            Capability::UiModal,
        ],
        &[command_spec("auth_org", "Auth")],
        &resolve_wat,
    );
    rig.wait_for_source("demo.playlist", "feed");

    let plugins = &mut rig.plugins;
    let player = &mut rig.player;
    let settings = &rig.settings;
    let _ = rig.catalog.with_plugin_parts(|store, active_source| {
        plugins.invoke_command(
            PluginContext {
                player,
                store,
                settings,
                active_source,
                ownership: None,
            },
            "demo.playlist",
            "auth_org",
            Instant::now(),
        )
    });
    wait_until("origin sheet", || {
        let _ = rig.poll(Instant::now());
        rig.plugins.origin_summary().is_some()
    });
    let origin_id = rig.plugins.origin_summary().unwrap().id;
    assert!(rig.plugins.toggle_insecure_auth(origin_id));
    let _ = rig.plugins.approve_host_consent();
    wait_until("origin granted acked", || {
        let _ = rig.poll(Instant::now());
        !rig.plugins.has_host_consent()
            && rig
                .plugins
                .window()
                .active_modal()
                .is_some_and(|(p, m)| p == "demo.playlist" && m.id == "origin_ack")
    });
    let plugins = &mut rig.plugins;
    let player = &mut rig.player;
    let settings = &rig.settings;
    let _ = rig.catalog.with_plugin_parts(|store, active_source| {
        plugins.cancel_active_modal(
            PluginContext {
                player,
                store,
                settings,
                active_source,
                ownership: None,
            },
            Instant::now(),
        )
    });

    let plugins = &mut rig.plugins;
    let player = &mut rig.player;
    let settings = &rig.settings;
    let _ = rig.catalog.with_plugin_parts(|store, active_source| {
        plugins.resolve_entry(
            PluginContext {
                player,
                store,
                settings,
                active_source,
                ownership: None,
            },
            ResolveEntryParams {
                plugin_id: "demo.playlist",
                source_id: "feed",
                entry_id: "ep2",
                title: Some("EP2".into()),
                variant: None,
            },
            Instant::now(),
        )
    });
    let confirm_load =
        |rig: &mut CatalogRig| {
            let out = rig.poll(Instant::now());
            if out.effects.iter().any(|effect| {
                matches!(effect, crate::plugins::PluginSideEffect::MediaOpenSucceeded)
            }) {
                let mut report = crate::playback::PlaybackEventReport::default();
                report.changes.loaded = true;
                rig.player.loaded = true;
                let item = rig
                    .plugins
                    .confirm_new_stream_item(&mut rig.player, &mut report)
                    .expect("source selection must be confirmed");
                rig.catalog.confirm_stream_item(&rig.plugins, item);
            }
        };
    wait_until("playlist committed after load", || {
        confirm_load(&mut rig);
        rig.plugins.playlist().len() == 2
    });
    let ep2_uri = MediaUri::Plugin {
        plugin_id: "demo.playlist".into(),
        source_id: "feed".into(),
        entry_id: "ep2".into(),
    };
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&ep2_uri), -1, false)
    );
    assert!(matches!(
        rig.step(
            Some(&ep2_uri),
            StepOptions {
                delta: -1,
                wrap: false,
                shuffle: false
            }
        ),
        StepAction::PluginPlaylist(_)
    ));

    // Single-item plugin playlist (`len == 1`) maps to `StepAction::ReplayCurrent` on RepeatAll
    // and Shuffle without re-resolving or falling through to the unrelated local folder.
    let plugins = &mut rig.plugins;
    let player = &mut rig.player;
    let settings = &rig.settings;
    let _ = rig.catalog.with_plugin_parts(|store, active_source| {
        plugins.resolve_entry(
            PluginContext {
                player,
                store,
                settings,
                active_source,
                ownership: None,
            },
            ResolveEntryParams {
                plugin_id: "demo.playlist",
                source_id: "feed",
                entry_id: "ep9",
                title: Some("Solo".into()),
                variant: None,
            },
            Instant::now(),
        )
    });
    wait_until("single-item playlist committed after load", || {
        confirm_load(&mut rig);
        rig.plugins.playlist().len() == 1 && !rig.plugins.has_pending_resolve()
    });
    let solo_uri = MediaUri::Plugin {
        plugin_id: "demo.playlist".into(),
        source_id: "feed".into(),
        entry_id: "ep9".into(),
    };
    assert!(!rig.plugins.can_step_playlist(Some(&solo_uri), 1, false));
    // Unrelated browser rows do not enable Next on a one-item source.
    assert!(
        !rig.catalog
            .can_step_media(&rig.plugins, Some(&solo_uri), 1, false)
    );
    for shuffle in [false, true] {
        assert!(matches!(
            rig.step(
                Some(&solo_uri),
                StepOptions {
                    delta: 1,
                    wrap: true,
                    shuffle,
                }
            ),
            StepAction::ReplayCurrent
        ));
        assert!(!rig.plugins.has_pending_resolve());
    }
    match rig.step(Some(&solo_uri), NEXT) {
        StepAction::PluginPlaylist(out) => {
            assert!(
                !out.effects
                    .contains(&crate::PluginSideEffect::MediaResolveStarted)
            );
            assert!(!rig.plugins.has_pending_resolve());
        }
        other => panic!("expected end-of-playlist outcome for solo plugin playlist, got {other:?}"),
    }
}

#[test]
fn catalog_queue_step_honors_repeat_all_shuffle_reorder_and_insert_next() {
    let mut rig = CatalogRig::new("catalog-queue-order");
    let uri = |n: usize| MediaUri::Local(PathBuf::from(format!("/ord/{n}.mp4")));
    let item = |n: usize| QueueItem::new(uri(n), format!("Clip {n}"), Kind::Video);

    for n in 1..=4 {
        assert!(rig.catalog.push_queue_item(item(n)));
    }
    assert_eq!(rig.catalog.queue_order(), QueueOrder::Sequential);

    // Move Clip 4 to index 0 -> [4, 1, 2, 3].
    assert!(rig.catalog.move_queue_item(3, 0));
    assert_eq!(rig.catalog.queue().get(0).map(|q| &q.uri), Some(&uri(4)));

    // RepeatAll wraps automatically on EOF (`wrap == false`).
    assert_eq!(rig.catalog.cycle_queue_order(), QueueOrder::RepeatAll);
    match rig.step(Some(&uri(3)), NEXT) {
        StepAction::OpenMediaUri { uri: got, .. } => assert_eq!(got, uri(4)),
        other => panic!("expected RepeatAll wrap to Clip 4, got {other:?}"),
    }

    // Play Next inserts Clip 9 right after Clip 1.
    rig.catalog.insert_queue_next(Some(&uri(1)), item(9));
    match rig.step(Some(&uri(1)), NEXT) {
        StepAction::OpenMediaUri { uri: got, .. } => assert_eq!(got, uri(9)),
        other => panic!("expected insert_queue_next Clip 9, got {other:?}"),
    }

    // Shuffle visits every item once and retraces cleanly in reverse.
    assert_eq!(rig.catalog.cycle_queue_order(), QueueOrder::Shuffle);
    let base_before: Vec<_> = rig
        .catalog
        .queue()
        .items()
        .iter()
        .map(|q| q.uri.clone())
        .collect();
    let first = match rig.step(None, SHUFFLE_NEXT) {
        StepAction::OpenMediaUri { uri: got, .. } => got,
        other => panic!("expected first shuffle item, got {other:?}"),
    };
    let mut visited = vec![first.clone()];
    let mut cur = first;
    while let StepAction::OpenMediaUri { uri: nxt, .. } = rig.step(Some(&cur), SHUFFLE_NEXT) {
        visited.push(nxt.clone());
        cur = nxt;
    }
    assert_eq!(visited.len(), rig.catalog.queue().len());
    // Stepping backwards returns to the second-to-last visited item.
    match rig.step(
        Some(&cur),
        StepOptions {
            delta: -1,
            wrap: false,
            shuffle: true,
        },
    ) {
        StepAction::OpenMediaUri { uri: got, .. } => {
            assert_eq!(got, visited[visited.len() - 2]);
        }
        other => panic!("expected reverse shuffle history step, got {other:?}"),
    }
    // Switching back to Sequential keeps original base order intact.
    assert_eq!(rig.catalog.cycle_queue_order(), QueueOrder::Sequential);
    let base_after: Vec<_> = rig
        .catalog
        .queue()
        .items()
        .iter()
        .map(|q| q.uri.clone())
        .collect();
    assert_eq!(base_before, base_after);
}

#[test]
fn queue_import_reports_unsaved_changes_and_recovers_after_removal() {
    let (_dir, data_dir, _, mut app) = CatalogRig::new_app_model("catalog-queue-quota");
    let path = data_dir.join("queue.json");
    let entry = |n| {
        QueueItem::new(
            MediaUri::Local(PathBuf::from(format!("/media/clip-{n}.mp4"))),
            format!("clip-{n}"),
            Kind::Video,
        )
    };
    let (added, _) = app.insert_queue_items((0..2001).map(entry).collect(), None, false);
    assert_eq!(added, 2001);
    assert_eq!(app.catalog.queue_save_error(), None);
    let original = std::fs::read(&path).unwrap();
    let limit = iris_core::store::MAX_QUEUE_ITEMS;
    app.insert_queue_items((2001..=limit).map(entry).collect(), None, false);
    assert_eq!(app.catalog.queue().len(), limit + 1);
    assert_eq!(
        app.catalog.queue_save_error(),
        Some(QueueStoreError::QuotaExceeded)
    );
    assert_eq!(
        app.catalog.save_queue(),
        Err(QueueStoreError::QuotaExceeded)
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(!app.catalog.is_queue_write_blocked());
    assert!(app.catalog.sync_queue_privacy(true));
    assert_eq!(app.catalog.queue_save_error(), None);
    assert!(app.catalog.sync_queue_privacy(false));
    assert_eq!(
        app.catalog.queue_save_error(),
        Some(QueueStoreError::QuotaExceeded)
    );
    app.catalog.remove_queue_at(limit);
    assert_eq!(app.catalog.save_queue(), Ok(true));
    assert_eq!(app.catalog.save_queue(), Ok(false));
    assert_eq!(app.catalog.queue_save_error(), None);
    assert_eq!(
        iris_core::store::QueueStore::load_from(&path).items().len(),
        limit
    );
    app.shutdown_plugins();
}

#[test]
fn persistent_queue_survives_restart_preserves_corrupt_files_and_imports_m3u8() {
    let (dir, data_dir, locations_file, mut app) =
        CatalogRig::new_app_model("catalog-queue-persist");
    let media_dir = dir.0.join("Library");
    std::fs::create_dir_all(&media_dir).unwrap();
    let clip_a = media_dir.join("01.mp4");
    let track_b = media_dir.join("02.flac");
    std::fs::write(&clip_a, b"v").unwrap();
    std::fs::write(&track_b, b"a").unwrap();

    // 1. Import a local .m3u8 containing BOM, #EXTINF, adversarial schemes, and valid entries.
    let m3u_path = media_dir.join("playlist.m3u8");
    std::fs::write(
        &m3u_path,
        concat!(
            "\u{feff}#EXTM3U\n",
            "#EXTINF:100,Opening Clip\n",
            "01.mp4\n",
            "edl://evil.mp4\n",
            "file:///etc/passwd\n",
            "#EXTINF:200,Theme Track\n",
            "02.flac\n",
            "https://cdn.example.com/public.mp4\n",
        ),
    )
    .unwrap();
    let (loaded_items, skipped) = load_playlist_from_path(&m3u_path).unwrap();
    assert_eq!(skipped, 2);
    assert_eq!(loaded_items.len(), 3);

    let (added, auto_open) = app.insert_queue_items(loaded_items, None, true);
    assert_eq!(added, 3);
    assert!(auto_open.is_some());

    // Add a tokenized HTTP URL (session-only) and switch queue order, then flush on shutdown.
    let secret_uri =
        MediaUri::HttpUrl("https://cdn.example.com/private.m3u8?token=do_not_persist".into());
    assert!(app.catalog.push_queue_item(QueueItem::new(
        secret_uri.clone(),
        "Private",
        Kind::Video
    )));
    app.catalog.set_queue_order(QueueOrder::RepeatAll);
    app.catalog.flush_on_shutdown(None, true, false, false);

    let queue_file = data_dir.join("queue.json");
    let disk_raw = std::fs::read_to_string(&queue_file).unwrap();
    assert!(!disk_raw.contains("do_not_persist"));

    // Reload a fresh CatalogController against the same data_dir and verify queue restoration!
    let mut restarted = super::open_catalog(&locations_file, &data_dir);
    assert!(!restarted.is_queue_write_blocked());
    assert_eq!(restarted.queue_order(), QueueOrder::RepeatAll);
    assert_eq!(restarted.queue().len(), 3);
    assert!(!restarted.queue().contains(&secret_uri));
    assert_eq!(
        restarted.queue().get(0).map(|q| q.title.as_str()),
        Some("Opening Clip")
    );

    // Export restored queue to .m3u8 and verify roundtrip + HLS manifest rejection.
    let exported_path = media_dir.join("out.m3u8");
    let export_out =
        export_queue_to_m3u8_file(&restarted.queue_items_snapshot(), &exported_path).unwrap();
    assert_eq!(
        export_out,
        PlaylistExportOutcome {
            exported: 3,
            skipped: 0,
        }
    );
    let (reimported, re_skipped) = load_playlist_from_path(&exported_path).unwrap();
    assert_eq!(re_skipped, 0);
    assert_eq!(reimported.len(), 3);

    let hls_path = media_dir.join("hls.m3u8");
    std::fs::write(
        &hls_path,
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000\nlow.m3u8\n",
    )
    .unwrap();
    assert_eq!(
        load_playlist_from_path(&hls_path),
        Err(PlaylistError::HlsManifestNotSupported)
    );

    // Clearing the persisted queue and saving writes an empty queue.
    restarted.clear_queue();
    assert_eq!(restarted.save_queue(), Ok(true));
    let cleared = super::open_catalog(&locations_file, &data_dir);
    assert!(cleared.queue().is_empty());

    // 2. Fail-Closed corrupt queue.json blocks all future writes and preserves raw bytes untouched.
    let corrupt_payload = r#"{"version":1,"order":"sequential","items":[],"unknown_key":42}"#;
    std::fs::write(&queue_file, corrupt_payload).unwrap();
    let mut blocked = super::open_catalog(&locations_file, &data_dir);
    assert!(blocked.is_queue_write_blocked());
    assert_eq!(
        blocked.queue_save_error(),
        Some(QueueStoreError::WriteBlocked)
    );
    assert!(blocked.queue().is_empty());
    blocked.push_queue_item(QueueItem::new(
        MediaUri::Local(clip_a),
        "Should Not Overwrite",
        Kind::Video,
    ));
    assert_eq!(blocked.save_queue(), Err(QueueStoreError::WriteBlocked));
    blocked.flush_on_shutdown(None, true, false, false);
    assert_eq!(
        std::fs::read_to_string(&queue_file).unwrap(),
        corrupt_payload
    );
    app.shutdown_plugins();
}

#[test]
fn restart_keeps_the_manual_list_but_only_current_arrangements_interrupt_the_source() {
    for order in [
        QueueOrder::Sequential,
        QueueOrder::RepeatAll,
        QueueOrder::Shuffle,
    ] {
        let mut rig = CatalogRig::new("queue-activity");
        let folder = rig.dir.0.join("series");
        std::fs::create_dir_all(&folder).unwrap();
        let [anchor, next] = ["first.mp4", "second.mp4"].map(|name| {
            let path = folder.join(name);
            std::fs::write(&path, b"fixture").unwrap();
            MediaUri::Local(path)
        });
        let row = |uri| QueueItem::new(uri, "Same title", Kind::Video);
        let other = MediaUri::Local(rig.dir.0.join("first.mp4"));
        let saved = [row(anchor.clone()), row(other.clone())];
        rig.catalog.insert_queue_items(saved.to_vec(), None, false);
        rig.catalog.set_queue_order(order);
        assert_eq!(rig.catalog.save_queue(), Ok(true));
        let file = rig.data_dir().join("queue.json");
        let bytes = std::fs::read(&file).unwrap();
        rig.catalog = super::open_catalog(&rig.locations_file(), &rig.data_dir());
        let entries = library::scan_local_or_share(&folder).entries;
        rig.show_directory(folder, entries, Some(&anchor), anchor.as_local_path());

        // The very same URI can continue the saved queue or start the directory.
        assert!(matches!(rig.step(Some(&anchor), WRAP_NEXT),
            StepAction::OpenMediaUri { uri, .. } if uri == other));
        rig.catalog.select_playlist_source(anchor.clone());
        rig.catalog.set_search_query("first", Some(&anchor));
        assert!(
            !rig.catalog
                .can_step_media(&rig.plugins, Some(&anchor), 1, false)
        );
        assert!(matches!(
            rig.step(Some(&anchor), NEXT),
            StepAction::EndOfList
        ));
        rig.catalog.clear_search_query(Some(&anchor));
        assert!(matches!(rig.step(Some(&anchor), NEXT),
            StepAction::OpenCatalogItem(item) if item.uri == next));
        assert!(!rig.catalog.push_queue_item(row(other.clone())));
        assert_eq!(rig.catalog.save_queue(), Ok(false));
        assert_eq!(std::fs::read(&file).unwrap(), bytes);

        // The saved rows can be interleaved with insertions, including in a
        // shuffle round. Move one insertion past both saved rows.
        let [a, b] = ["a", "b"].map(|id| MediaUri::HttpUrl(format!("https://example.org/{id}")));
        let added = rig.catalog.insert_queue_items(
            vec![row(a.clone()), row(other.clone()), row(b.clone())],
            Some(&other),
            false,
        );
        assert_eq!(added, (2, None));
        let slot = rig.catalog.queue().slot_of(1).unwrap();
        assert!(rig.catalog.move_queue_slot(slot, 3));
        let previous = StepOptions { delta: -1, ..NEXT };
        for (cur, opts, expected) in [(&anchor, NEXT, &b), (&b, NEXT, &a), (&a, previous, &b)] {
            assert!(matches!(confirmed_queue_step(&mut rig, cur, opts),
                StepAction::OpenMediaUri { uri, .. } if &uri == expected));
        }
        assert!(matches!(confirmed_queue_step(&mut rig, &b, previous),
            StepAction::OpenCatalogItem(item) if item.uri == anchor));
        assert!(rig.catalog.queue_return_anchor().is_none());
        assert_eq!(rig.catalog.queue().cursor(), None);
        for (cur, expected) in [(&anchor, &b), (&b, &a)] {
            assert!(matches!(confirmed_queue_step(&mut rig, cur, NEXT),
                StepAction::OpenMediaUri { uri, .. } if &uri == expected));
        }
        assert!(matches!(rig.step(Some(&a), NEXT),
            StepAction::OpenCatalogItem(item) if item.uri == next));
        assert_eq!(rig.catalog.queue().items(), saved);
        assert_eq!(rig.catalog.queue_order(), order);
        assert_eq!(rig.catalog.save_queue(), Ok(false));
        assert_eq!(std::fs::read(&file).unwrap(), bytes);

        // An explicit Play Next can reassign a saved occurrence, even if
        // moving it to the head happens not to change its base position.
        rig.catalog
            .insert_queue_next(Some(&anchor), row(other.clone()));
        assert!(matches!(confirmed_queue_step(&mut rig, &anchor, NEXT),
            StepAction::OpenMediaUri { uri, .. } if uri == other));
        assert!(matches!(rig.step(Some(&other), NEXT),
            StepAction::OpenCatalogItem(item) if item.uri == next));
        assert_eq!(rig.catalog.queue().items(), &saved[..1]);
    }
}

#[test]
fn private_arrangements_do_not_reauthorize_saved_public_rows() {
    let mut rig = CatalogRig::new("private-queue-scope");
    let item = |name: &str| {
        QueueItem::new(
            MediaUri::HttpUrl(format!("https://example.org/{name}")),
            "Same",
            Kind::Audio,
        )
    };
    let [old, public, private, anchor] = ["old", "new", "secret", "source"].map(item);
    rig.catalog.push_queue_item(old.clone());
    assert_eq!(rig.catalog.save_queue(), Ok(true));
    rig.catalog = super::open_catalog(&rig.locations_file(), &rig.data_dir());
    rig.catalog.push_queue_item(public.clone());
    assert_eq!(rig.catalog.save_queue(), Ok(true));
    let file = rig.data_dir().join("queue.json");
    let saved = std::fs::read(&file).unwrap();
    assert!(rig.catalog.sync_queue_privacy(true));
    rig.catalog
        .insert_queue_next(Some(&anchor.uri), old.clone());
    rig.catalog
        .insert_queue_next(Some(&anchor.uri), private.clone());
    assert!(matches!(confirmed_queue_step(&mut rig, &anchor.uri, NEXT),
        StepAction::OpenMediaUri { uri, .. } if uri == private.uri));
    assert!(rig.catalog.sync_queue_privacy(false));
    assert!(rig.catalog.queue_return_anchor().is_none());
    assert!(matches!(confirmed_queue_step(&mut rig, &anchor.uri, NEXT),
        StepAction::OpenMediaUri { uri, .. } if uri == public.uri));
    assert!(matches!(
        rig.step(Some(&public.uri), NEXT),
        StepAction::EndOfList
    ));
    assert_eq!(rig.catalog.queue().items(), &[old]);
    assert_eq!(std::fs::read(&file).unwrap(), saved);
}

#[test]
fn ordinary_open_follows_the_manual_queue_regardless_of_when_the_current_row_was_added() {
    use iris_core::player::SessionEvent;

    for queue_first in [true, false] {
        let (_dir, data, locations, mut app) = CatalogRig::new_app_model("queue-current");
        let now = Instant::now();
        let [current, next] = ["a.mp4", "b.mp4"].map(|id| MediaUri::Local(data.join(id)));
        app.playback.session_mut().uri = Some(current.clone());
        if !queue_first {
            app.finish_media_open();
        }
        for uri in [&current, &next] {
            assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Same", Kind::Video)));
        }
        let saved = app.catalog.queue_items_snapshot();
        if queue_first {
            app.finish_media_open();
        }
        assert!(app.is_queue_active_for_current());
        assert!(matches!(app.step_media(1, false, now),
            StepAction::OpenMediaUri { uri, .. } if uri == next));
        if !queue_first {
            // Joining the queue during playback also changes the activity.
            // Choosing the source again must not reinsert the current item.
            app.catalog.prepare_native_source(current.clone());
            app.finish_media_open();
            assert!(matches!(app.step_media(1, false, now), StepAction::Noop));
            assert_eq!(app.catalog.queue().items(), saved);
            app.catalog.prepare_native_queue_item(Some(&current), true);
        }
        // A plain reopen and a restart both resume the matching list.
        for restart in [false, true] {
            if restart {
                app.catalog = super::open_catalog(&locations, &data);
            }
            app.finish_media_open();
            assert!(matches!(app.step_media(1, false, now),
                StepAction::OpenMediaUri { uri, .. } if uri == next));
            assert!(app.catalog.queue_return_anchor().is_none());
            assert_eq!(app.catalog.queue().items(), saved);
        }

        // Failed source selection must not turn a plain retry into a source click.
        app.catalog.prepare_native_source(current.clone());
        app.playback.session_mut().loaded = false;
        app.finish_media_open();
        app.process_session_updates(vec![SessionEvent::Error(-13)], false, now);
        app.playback.session_mut().simulate_loaded();
        app.finish_media_open();
        assert!(matches!(app.step_media(1, false, now),
            StepAction::OpenMediaUri { uri, .. } if uri == next));

        // A confirmed click on that same URI overrides the saved list.
        app.catalog.prepare_native_source(current.clone());
        app.finish_media_open();
        assert!(!app.is_queue_active_for_current());
        assert!(matches!(app.step_media(1, false, now), StepAction::Noop));
        assert_eq!(app.catalog.queue().items(), saved);

        // Selecting the manual row again wins even with an identical target.
        let generation = app.begin_local_uri_open(current, crate::MediaOpenIntent::ManualQueue);
        assert!(
            app.playback
                .accept_prepared_local_load(generation)
                .is_some()
        );
        app.finish_media_open();
        assert_eq!(app.playlist_view().current_queue_index(), Some(0));
        assert!(matches!(app.step_media(1, false, now),
            StepAction::OpenMediaUri { uri, .. } if uri == next));
        assert_eq!(app.catalog.queue().items(), saved);
        app.shutdown_plugins();
    }
}

fn admit_local(
    app: &mut crate::AppModel<crate::test_support::FakePlayer>,
    generation: u64,
    uri: &MediaUri,
    intent: crate::MediaOpenIntent,
) {
    assert_eq!(
        app.playback.accept_prepared_local_load(generation),
        Some(intent)
    );
    let player = app.playback.session_mut();
    player.uri = Some(uri.clone());
    player.local_path = uri.as_local_path().map(ToOwned::to_owned);
    player.loaded = false;
    app.finish_media_open();
}

fn load_local(app: &mut crate::AppModel<crate::test_support::FakePlayer>, uri: &MediaUri) {
    let generation = app.begin_local_uri_open(uri.clone(), crate::MediaOpenIntent::Select);
    admit_local(app, generation, uri, crate::MediaOpenIntent::Select);
    app.playback.session_mut().simulate_loaded();
    app.process_session_updates(
        vec![iris_core::player::SessionEvent::Loaded],
        false,
        Instant::now(),
    );
}

#[test]
fn sparse_cut_ins_follow_display_slots_and_wrap_forward_past_saved_rows() {
    for order in [
        QueueOrder::Sequential,
        QueueOrder::RepeatAll,
        QueueOrder::Shuffle,
    ] {
        let mut rig = CatalogRig::new("sparse-cut-ins");
        let row = |uri: &MediaUri| QueueItem::new(uri.clone(), "Same", Kind::Video);
        let saved: Vec<_> = (0..24)
            .map(|n| row(&MediaUri::Local(rig.dir.0.join(format!("{n}.mp4")))))
            .collect();
        rig.catalog.insert_queue_items(saved.clone(), None, false);
        assert_eq!(rig.catalog.save_queue(), Ok(true));
        rig.catalog = super::open_catalog(&rig.locations_file(), &rig.data_dir());
        rig.catalog.set_queue_order(order);
        let [source, a, b, c] =
            ["source", "a", "b", "c"].map(|id| MediaUri::Local(rig.dir.0.join(id)));
        assert!(rig.catalog.push_queue_item(row(&a)));
        assert!(matches!(confirmed_queue_step(&mut rig, &source, NEXT),
            StepAction::OpenMediaUri { uri, .. } if uri == a));

        // Keep A playing at the tail. The visible slots are B ... C ... A,
        // regardless of their base indices or this round's permutation.
        for (uri, slot) in [(&b, 5), (&c, 15)] {
            assert!(rig.catalog.push_queue_item(row(uri)));
            let tail = rig.catalog.queue().len() - 1;
            assert!(rig.catalog.move_queue_slot(tail, slot));
        }
        let prev = StepOptions { delta: -1, ..NEXT };
        for (from, opts, to) in [(&a, prev, &c), (&c, NEXT, &a), (&a, NEXT, &b)] {
            assert!(
                rig.catalog
                    .can_step_media(&rig.plugins, Some(from), opts.delta, false)
            );
            assert!(matches!(confirmed_queue_step(&mut rig, from, opts),
                StepAction::OpenMediaUri { uri, .. } if &uri == to));
        }
        assert!(!rig.catalog.can_step_media(&rig.plugins, Some(&b), 1, false));
        assert!(matches!(rig.step(Some(&b), NEXT), StepAction::EndOfList));
        assert_eq!(rig.catalog.queue().items(), saved);
    }
}

#[test]
fn saved_queue_row_opened_during_a_cut_in_stays_manual() {
    use crate::catalog::{PhotoFilter, PhotoRatingFilter};

    for (browse_photo, private) in [(true, false), (false, false), (false, true)] {
        let (_dir, data, locations, mut app) = CatalogRig::new_app_model("queue-saved-open");
        let now = Instant::now();
        let [source, scheduled, saved] =
            ["source.mp4", "a.jpg", "b.jpg"].map(|name| MediaUri::Local(data.join(name)));
        let row = |uri: &MediaUri| QueueItem::new(uri.clone(), "Same", Kind::Photo);
        assert!(app.push_queue_item(row(&saved)));
        app.catalog = super::open_catalog(&locations, &data);
        if private {
            app.set_privacy_mode(true);
        }
        load_local(&mut app, &source);
        assert!(app.push_queue_item(row(&scheduled)));
        let file = data.join("queue.json");
        let before = std::fs::read(&file).unwrap();
        assert!(matches!(app.step_media(1, true, now),
            StepAction::OpenMediaUri { uri, .. } if uri == scheduled));
        load_local(&mut app, &scheduled);
        assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
        if browse_photo {
            app.catalog.set_photo_filter(
                PhotoFilter {
                    rating: PhotoRatingFilter::Unrated,
                    ..Default::default()
                },
                Some(&scheduled),
            );
            assert!(matches!(app.catalog.photo_step_target(&scheduled, 1),
                Some(StepAction::OpenMediaUri { uri, .. }) if uri == saved));
        }

        // An ordinary open and a photo-only turn may both reach the saved row.
        // Neither assigned it to the interrupted activity.
        load_local(&mut app, &saved);
        assert!(app.can_step_media(1));
        let next = app.step_media(1, true, now);
        assert_eq!(app.catalog.queue().items(), [row(&saved), row(&scheduled)]);
        assert!(app.catalog.queue_played().is_empty());
        assert!(app.catalog.queue_return_anchor().is_none());
        assert!(matches!(next, StepAction::OpenMediaUri { uri, .. } if uri == scheduled));
        assert_eq!(std::fs::read(&file).unwrap(), before);
        if private {
            app.set_privacy_mode(false);
        }
        let restarted = super::open_catalog(&locations, &data);
        let mut expected = vec![row(&saved)];
        if !private {
            expected.push(row(&scheduled));
        }
        assert_eq!(restarted.queue().items(), expected);
        app.shutdown_plugins();
    }
}

fn reinsert_saved_row_during_open(admitted: bool) {
    let (_dir, data, locations, mut app) = CatalogRig::new_app_model("queue-reinsert-manual");
    let now = Instant::now();
    let [source, scheduled, saved] =
        ["source.mp4", "a.mp4", "b.mp4"].map(|name| MediaUri::Local(data.join(name)));
    let a = QueueItem::new(scheduled.clone(), "Scheduled", Kind::Video);
    let old = QueueItem::new(saved.clone(), "Original", Kind::Video);
    let new = QueueItem::new(saved.clone(), "Replacement", Kind::Video);
    assert!(app.push_queue_item(old.clone()));
    app.catalog = super::open_catalog(&locations, &data);
    load_local(&mut app, &source);
    assert!(app.push_queue_item(a.clone()));
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == scheduled));
    load_local(&mut app, &scheduled);

    let generation = app.begin_local_uri_open(saved.clone(), crate::MediaOpenIntent::ManualQueue);
    if admitted {
        admit_local(
            &mut app,
            generation,
            &saved,
            crate::MediaOpenIntent::ManualQueue,
        );
    }
    assert_eq!(app.remove_queue_at(0), Some(old));
    assert!(app.push_queue_item(new.clone()));
    let before = std::fs::read(data.join("queue.json")).unwrap();
    if !admitted {
        admit_local(
            &mut app,
            generation,
            &saved,
            crate::MediaOpenIntent::ManualQueue,
        );
    }
    app.playback.session_mut().simulate_loaded();
    app.process_session_updates(vec![iris_core::player::SessionEvent::Loaded], false, now);
    let selected = app.playlist_view().current_queue_index();
    assert!(app.can_step_media(1));
    let next = app.step_media(1, true, now);
    // The original row left a gap immediately before A. Its completion
    // cannot highlight the replacement, consume it, or put it in history.
    assert_eq!(app.catalog.queue().items(), [a.clone(), new.clone()]);
    assert_eq!(selected, None);
    assert!(app.catalog.queue_played().is_empty());
    assert!(matches!(next, StepAction::OpenMediaUri { uri, .. } if uri == scheduled));
    assert_eq!(std::fs::read(data.join("queue.json")).unwrap(), before);
    assert_eq!(
        super::open_catalog(&locations, &data).queue().items(),
        [a, new]
    );
    app.shutdown_plugins();
}

#[test]
fn reinserted_saved_row_is_distinct_during_preparation() {
    reinsert_saved_row_during_open(false);
}

#[test]
fn reinserted_saved_row_is_distinct_during_decoder_admission() {
    reinsert_saved_row_during_open(true);
}

#[test]
fn cancelling_a_manual_open_keeps_the_cut_in_and_play_next_can_assign_the_saved_row() {
    let (_dir, data, locations, mut app) = CatalogRig::new_app_model("queue-cancel-manual");
    let now = Instant::now();
    let [source, scheduled, saved] =
        ["source.mp4", "a.mp3", "b.mp3"].map(|name| MediaUri::Local(data.join(name)));
    let row = |uri: &MediaUri| QueueItem::new(uri.clone(), "Same", Kind::Audio);
    assert!(app.push_queue_item(row(&saved)));
    app.catalog = super::open_catalog(&locations, &data);
    load_local(&mut app, &source);
    assert!(app.push_queue_item(row(&scheduled)));
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == scheduled));
    load_local(&mut app, &scheduled);
    let before = std::fs::read(data.join("queue.json")).unwrap();
    let pending = app.begin_local_uri_open(saved.clone(), crate::MediaOpenIntent::ManualQueue);
    assert!(app.can_step_media(1));
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == scheduled));
    assert!(app.cancel_in_flight_media_loads());
    assert_eq!(app.playback.accept_prepared_local_load(pending), None);
    assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
    assert_eq!(app.playlist_view().current_queue_index(), Some(1));
    assert_eq!(std::fs::read(data.join("queue.json")).unwrap(), before);

    // Only now does the saved occurrence belong to this activity.
    app.insert_queue_next(row(&saved));
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == saved));
    load_local(&mut app, &saved);
    assert!(matches!(
        app.step_media(1, true, now),
        StepAction::EndOfList
    ));
    assert_eq!(
        app.catalog
            .queue_played()
            .iter()
            .map(|r| &r.item.uri)
            .collect::<Vec<_>>(),
        [&scheduled, &saved]
    );
    assert!(super::open_catalog(&locations, &data).queue().is_empty());
    app.shutdown_plugins();
}

#[derive(Clone, Copy)]
enum ManualTurn {
    Loaded,
    Failed,
    Cancelled,
}

fn turn_before_manual_click_loads(admitted: bool, outcome: ManualTurn) {
    use crate::MediaOpenIntent;
    use iris_core::player::SessionEvent;

    let (_dir, data, _, mut app) = CatalogRig::new_app_model("queue-click-turn");
    let now = Instant::now();
    let [source, a, b, c, d] = ["source.mp4", "a.mp4", "b.mp4", "c.mp4", "d.mp4"]
        .map(|name| MediaUri::Local(data.join(name)));
    load_local(&mut app, &source);
    for uri in [&a, &b, &c, &d] {
        assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Same", Kind::Video)));
    }
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == a));
    load_local(&mut app, &a);
    let file = data.join("queue.json");
    let before = std::fs::read(&file).unwrap();
    let click = app.begin_local_uri_open(b.clone(), MediaOpenIntent::ManualQueue);
    if admitted {
        admit_local(&mut app, click, &b, MediaOpenIntent::ManualQueue);
    }
    assert!(app.can_step_media(1));
    let StepAction::OpenMediaUri { uri, intent, .. } = app.step_media(1, true, now) else {
        panic!("a turn from B must open C");
    };
    assert_eq!(uri, c);
    app.cancel_in_flight_media_loads();
    let turn = app.begin_local_uri_open(uri.clone(), intent);
    assert_eq!(app.playback.accept_prepared_local_load(click), None);
    if matches!(outcome, ManualTurn::Cancelled) {
        assert!(app.cancel_in_flight_media_loads());
        assert_eq!(app.playback.accept_prepared_local_load(turn), None);
    } else {
        admit_local(&mut app, turn, &uri, intent);
    }
    match outcome {
        ManualTurn::Loaded => {
            app.playback.session_mut().simulate_loaded();
            app.process_session_updates(vec![SessionEvent::Loaded], false, now);
            assert_eq!(app.playlist_view().current_queue_index(), Some(2));
            assert!(matches!(app.step_media(1, true, now),
                StepAction::OpenMediaUri { uri, .. } if uri == d));
            assert!(app.catalog.queue_played().is_empty());
            assert!(app.catalog.queue_return_anchor().is_none());
        }
        ManualTurn::Failed | ManualTurn::Cancelled => {
            if matches!(outcome, ManualTurn::Failed) {
                app.process_session_updates(vec![SessionEvent::Error(-13)], false, now);
            }
            assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
            assert_eq!(app.catalog.queue().cursor(), Some(&a));
        }
    }
    assert_eq!(std::fs::read(file).unwrap(), before);
    app.shutdown_plugins();
}

#[test]
fn pending_manual_turn_does_not_consume_the_successor() {
    for admitted in [false, true] {
        turn_before_manual_click_loads(admitted, ManualTurn::Loaded);
    }
}

#[test]
fn pending_manual_turn_failure_or_cancel_keeps_the_cut_in() {
    for admitted in [false, true] {
        turn_before_manual_click_loads(admitted, ManualTurn::Cancelled);
        turn_before_manual_click_loads(admitted, ManualTurn::Failed);
    }
}

#[test]
fn manual_queue_click_on_the_current_cut_in_waits_for_loaded() {
    use iris_core::player::SessionEvent;

    let (_dir, data, _, mut app) = CatalogRig::new_app_model("queue-click-same-uri");
    let now = Instant::now();
    let [source, cut, tail] =
        ["source.mp4", "a.mp4", "b.mp4"].map(|name| MediaUri::Local(data.join(name)));
    load_local(&mut app, &source);
    for uri in [&cut, &tail] {
        assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Same", Kind::Video)));
    }
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == cut));
    load_local(&mut app, &cut);
    let before = std::fs::read(data.join("queue.json")).unwrap();
    for (target, succeeds) in [(&tail, false), (&cut, false), (&cut, true)] {
        let generation =
            app.begin_local_uri_open(target.clone(), crate::MediaOpenIntent::ManualQueue);
        admit_local(
            &mut app,
            generation,
            target,
            crate::MediaOpenIntent::ManualQueue,
        );
        assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
        if succeeds {
            // Cancelling a newer preparation cannot revoke the admitted click.
            let pending = app.begin_local_uri_open(tail.clone(), crate::MediaOpenIntent::Select);
            assert!(app.cancel_in_flight_media_loads());
            assert_eq!(app.playback.accept_prepared_local_load(pending), None);
            app.playback.session_mut().simulate_loaded();
            app.process_session_updates(vec![SessionEvent::Loaded], false, now);
        } else {
            app.process_session_updates(vec![SessionEvent::Error(-13)], false, now);
            assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
            assert_eq!(app.catalog.queue().cursor(), Some(&cut));
        }
    }
    assert!(app.catalog.queue_return_anchor().is_none());
    assert_eq!(app.playlist_view().current_queue_index(), Some(0));
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == tail));
    assert!(app.catalog.queue_played().is_empty());
    assert_eq!(std::fs::read(data.join("queue.json")).unwrap(), before);
    app.shutdown_plugins();
}

fn fail_manual_click_after_queue_edit(reinsert_cut: bool, delta: isize) {
    use iris_core::player::SessionEvent;

    let (_dir, data, _, mut app) = CatalogRig::new_app_model("queue-click-delete");
    let now = Instant::now();
    let [source, cut, next, tail] =
        ["source.mp4", "a.mp4", "b.mp4", "c.mp4"].map(|name| MediaUri::Local(data.join(name)));
    let row = |uri: &MediaUri| QueueItem::new(uri.clone(), "Original", Kind::Video);
    load_local(&mut app, &source);
    for uri in [&cut, &next, &tail] {
        assert!(app.push_queue_item(row(uri)));
    }
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == cut));
    load_local(&mut app, &cut);
    let target = if reinsert_cut {
        // The playing A still owns the gap before B. Its replacement is between B and C.
        assert_eq!(app.remove_queue_at(0), Some(row(&cut)));
        assert!(app.push_queue_item(QueueItem::new(cut.clone(), "New", Kind::Video)));
        assert!(app.move_queue_slot(2, 1));
        &cut
    } else {
        &tail
    };
    let intent = crate::MediaOpenIntent::ManualQueue;
    let generation = app.begin_local_uri_open(target.clone(), intent);
    admit_local(&mut app, generation, target, intent);
    if !reinsert_cut {
        assert_eq!(app.remove_queue_at(2), Some(row(&tail)));
    }
    app.process_session_updates(vec![SessionEvent::Error(-13)], false, now);
    assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
    if reinsert_cut {
        assert_eq!(app.playlist_view().current_queue_index(), None);
    }
    let turn = app.step_media(delta, true, now);
    if delta > 0 {
        assert!(matches!(turn, StepAction::OpenMediaUri { uri, .. } if uri == next));
        assert_eq!(app.catalog.queue_played().len(), 1);
        assert_eq!(app.catalog.queue_played()[0].item, row(&cut));
        assert_eq!(app.catalog.queue().contains(&cut), reinsert_cut);
    } else {
        assert!(matches!(turn, StepAction::OpenMediaUri { uri, .. } if uri == source));
        assert!(app.catalog.queue_played().is_empty());
        assert!(app.catalog.queue().contains(&cut));
    }
    assert_eq!(app.catalog.queue().contains(&tail), reinsert_cut);
    app.shutdown_plugins();
}

#[test]
fn failed_manual_click_does_not_consume_the_deleted_target() {
    for delta in [1, -1] {
        fail_manual_click_after_queue_edit(false, delta);
    }
}

#[test]
fn failed_manual_click_keeps_the_original_gap_across_reinsertion() {
    for delta in [1, -1] {
        fail_manual_click_after_queue_edit(true, delta);
    }
}

#[test]
fn pending_directory_selection_steps_in_the_directory_before_loaded() {
    let (dir, data, locations, mut app) = CatalogRig::new_app_model("queue-pending-source");
    let now = Instant::now();
    let folder = dir.0.join("series");
    std::fs::create_dir_all(&folder).unwrap();
    let [first, middle, last] = ["a.mp4", "b.mp4", "c.mp4"].map(|name| {
        let path = folder.join(name);
        std::fs::write(&path, b"fixture").unwrap();
        MediaUri::Local(path)
    });
    let manual = MediaUri::Local(dir.0.join("d.mp4"));
    for uri in [&manual, &middle] {
        assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Same", Kind::Video)));
    }
    let file = data.join("queue.json");
    let before = std::fs::read(&file).unwrap();
    app.catalog = super::open_catalog(&locations, &data);
    app.catalog.install_local_directory(LocalDirectory {
        entries: library::scan_local_or_share(&folder).entries,
        folder: Some(folder),
        subfolders: Vec::new(),
    });
    load_local(&mut app, &first);

    for admitted in [false, true] {
        let generation = app.begin_local_uri_open(middle.clone(), crate::MediaOpenIntent::Select);
        app.catalog.prepare_native_source(middle.clone());
        if admitted {
            admit_local(
                &mut app,
                generation,
                &middle,
                crate::MediaOpenIntent::Select,
            );
        }
        assert_eq!(app.catalog.confirmed_source_row(), Some((&first, &first)));
        assert_eq!(app.playlist_view().current_queue_index(), None);
        for (delta, target) in [(-1, &first), (1, &last)] {
            assert!(app.can_step_media(delta));
            let action = app.step_media(delta, true, now);
            assert!(
                matches!(&action, StepAction::OpenCatalogItem(item) if &item.uri == target),
                "admitted={admitted}, delta={delta}: {action:?}"
            );
        }
        assert_eq!(app.catalog.confirmed_source_row(), Some((&first, &first)));
        if !admitted {
            assert!(app.cancel_in_flight_media_loads());
            assert_eq!(app.playback.accept_prepared_local_load(generation), None);
            assert!(matches!(app.step_media(1, true, now),
                StepAction::OpenCatalogItem(item) if item.uri == middle));
        }
    }
    // A newer plain preparation for the same URI follows the saved list.
    // Cancelling it leaves the earlier directory admission eligible for Loaded.
    let superseding = app.begin_local_uri_open(middle.clone(), crate::MediaOpenIntent::Select);
    assert!(matches!(app.step_media(-1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == manual));
    assert!(app.cancel_in_flight_media_loads());
    assert_eq!(app.playback.accept_prepared_local_load(superseding), None);
    assert!(matches!(app.step_media(-1, true, now),
        StepAction::OpenCatalogItem(item) if item.uri == first));
    app.playback.session_mut().simulate_loaded();
    app.process_session_updates(vec![iris_core::player::SessionEvent::Loaded], false, now);
    assert_eq!(app.catalog.confirmed_source_row(), Some((&middle, &middle)));
    app.catalog.prepare_native_queue_item(Some(&middle), true);
    app.finish_media_open();
    assert!(matches!(app.step_media(-1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == manual));
    assert_eq!(std::fs::read(&file).unwrap(), before);
    app.shutdown_plugins();
}

#[test]
fn previous_cut_in_return_pending_turn_honors_a_newer_manual_choice() {
    use crate::MediaOpenIntent;

    for (admitted, replaced) in [(false, false), (true, false), (false, true)] {
        let (dir, data, _, mut app) = CatalogRig::new_app_model("queue-return-turn");
        let now = Instant::now();
        let source = MediaUri::Local(dir.0.join("source.mp4"));
        let [a, b, c] = ["a.mp4", "b.mp4", "c.mp4"].map(|name| MediaUri::Local(data.join(name)));
        std::fs::write(source.as_local_path().unwrap(), b"fixture").unwrap();
        app.catalog.install_local_directory(LocalDirectory {
            entries: library::scan_local_or_share(&dir.0).entries,
            folder: Some(dir.0.clone()),
            subfolders: Vec::new(),
        });
        load_local(&mut app, &source);
        assert!(app.push_queue_item(QueueItem::new(a.clone(), "A", Kind::Video)));
        assert!(matches!(app.step_media(1, true, now),
            StepAction::OpenMediaUri { uri, .. } if uri == a));
        load_local(&mut app, &a);
        for uri in [&source, &b, &c] {
            assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Later", Kind::Video)));
        }
        assert!(matches!(app.step_media(-1, true, now),
            StepAction::OpenCatalogItem(item) if item.uri == source));
        let job = app.begin_local_uri_open(source.clone(), MediaOpenIntent::Select);
        app.catalog.prepare_native_source(source.clone());
        if replaced {
            assert_eq!(app.remove_queue_at(0).unwrap().uri, a);
            let replacement = QueueItem::new(a.clone(), "Replacement", Kind::Video);
            assert_eq!(
                app.insert_queue_items(vec![replacement], Some(&source), false)
                    .0,
                1
            );
        }
        let file = data.join("queue.json");
        let before = std::fs::read(&file).unwrap();
        if admitted {
            admit_local(&mut app, job, &source, MediaOpenIntent::Select);
            app.begin_local_uri_open(b.clone(), MediaOpenIntent::ManualQueue);
            assert!(matches!(app.step_media(1, true, now),
                StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::ManualQueue, .. } if uri == c));
            assert!(app.cancel_in_flight_media_loads());
        }
        assert!(app.can_step_media(1));
        assert!(matches!(app.step_media(1, true, now),
            StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::Select, .. } if uri == a));
        assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
        assert_eq!(app.catalog.queue().cursor(), Some(&a));
        assert!(app.catalog.queue_played().is_empty());
        assert_eq!(std::fs::read(file).unwrap(), before);
        if !admitted {
            // Neither request reached the decoder. Only the original A
            // played; its replacement still needs its own confirmation.
            assert!(app.cancel_in_flight_media_loads());
            app.begin_local_uri_open(a.clone(), MediaOpenIntent::Select);
            assert!(app.cancel_in_flight_media_loads());
            if replaced {
                assert!(matches!(app.step_media_with_mode(1, false, false, now),
                    StepAction::OpenMediaUri { uri, title: Some(title), .. } if uri == a && title == "Replacement"));
                assert!(app.catalog.queue_played().is_empty());
            } else {
                let next = app.step_media(1, true, now);
                assert!(
                    matches!(&next,
                    StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::Select, .. } if uri == &source),
                    "{next:?}"
                );
                assert_eq!(app.catalog.queue_played().len(), 1);
                assert_eq!(app.catalog.queue_played()[0].item.uri, a);
            }
        }
        app.shutdown_plugins();
    }
}

#[test]
fn previous_cut_in_return_distinguishes_the_http_source_from_a_new_queue_row() {
    use crate::MediaOpenIntent;
    use iris_core::player::SessionEvent;

    let (_dir, data, _, mut app) = CatalogRig::new_app_model("queue-previous-http-alias");
    let now = Instant::now();
    let source = MediaUri::HttpUrl("https://example.org/source.mp4".into());
    let a = MediaUri::Local(data.join("a.mp4"));
    let probe = |app: &mut crate::AppModel<crate::test_support::FakePlayer>, intent| {
        let _ = app.prepare_direct_remote_entry();
        app.cancel_in_flight_media_loads();
        app.save_current_progress_sync();
        assert!(app.advance_plugin_media().0);
        let (generation, ..) = app.begin_remote_stream_open(&source, intent);
        generation
    };
    let load_http = |app: &mut crate::AppModel<crate::test_support::FakePlayer>, intent| {
        let generation = probe(app, intent);
        assert!(app.playback.accept_prepared_load(generation));
        app.catalog.cancel_remote_load();
        let player = app.playback.session_mut();
        player.local_path = None;
        player.uri = Some(source.clone());
        player.loaded = false;
        app.finish_native_open(intent.replay());
        if intent == MediaOpenIntent::ReturnSource {
            assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
            assert_eq!(app.catalog.queue().cursor(), Some(&a));
        }
        app.playback.session_mut().simulate_loaded();
        app.process_session_updates(vec![SessionEvent::Loaded], false, now);
    };
    load_http(&mut app, MediaOpenIntent::Select);
    assert!(app.push_queue_item(QueueItem::new(a.clone(), "Cut", Kind::Video)));
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == a));
    load_local(&mut app, &a);
    assert!(app.push_queue_item(QueueItem::new(source.clone(), "Later", Kind::Video)));
    let file = data.join("queue.json");
    let before = std::fs::read(&file).unwrap();
    let StepAction::OpenMediaUri { uri, intent, .. } = app.step_media(-1, true, now) else {
        panic!("Previous should return to the HTTP source");
    };
    assert_eq!(uri, source);
    assert_eq!(intent, MediaOpenIntent::ReturnSource);
    let cancelled = probe(&mut app, intent);
    assert!(app.can_step_media(1));
    assert!(app.cancel_in_flight_media_loads());
    assert!(!app.playback.accept_prepared_load(cancelled));
    assert_eq!(app.catalog.queue().cursor(), Some(&a));
    assert!(matches!(app.step_media(-1, true, now),
        StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::ReturnSource, .. } if uri == source));
    load_http(&mut app, intent);
    assert_eq!(app.catalog.queue_return_anchor(), None);
    assert_eq!(app.playlist_view().current_queue_index(), None);
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == a));
    assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
    assert!(app.catalog.queue_played().is_empty());
    assert_eq!(std::fs::read(file).unwrap(), before);
    app.shutdown_plugins();
}

#[test]
fn previous_cut_in_return_cancelled_before_admission_retries_the_same_source() {
    check_previous_cut_in_return(false);
}

#[test]
fn previous_cut_in_return_decoder_failure_preserves_history() {
    check_previous_cut_in_return(true);
}

fn check_previous_cut_in_return(fail_decoder: bool) {
    use crate::MediaOpenIntent;
    use iris_core::player::SessionEvent;

    let (dir, data, _, mut app) = CatalogRig::new_app_model("queue-previous-return");
    let now = Instant::now();
    let source = MediaUri::Local(dir.0.join("source.mp4"));
    let [a, b] = ["a.mp4", "b.mp4"].map(|name| MediaUri::Local(data.join(name)));
    if fail_decoder {
        std::fs::write(source.as_local_path().unwrap(), b"fixture").unwrap();
        app.catalog.install_local_directory(LocalDirectory {
            entries: library::scan_local_or_share(&dir.0).entries,
            folder: Some(dir.0.clone()),
            subfolders: Vec::new(),
        });
    }
    load_local(&mut app, &source);
    for uri in [&a, &b] {
        assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Cut", Kind::Video)));
    }
    assert!(matches!(app.step_media(1, true, now),
        StepAction::OpenMediaUri { uri, .. } if uri == a));
    load_local(&mut app, &a);
    let file = data.join("queue.json");
    let before = std::fs::read(&file).unwrap();
    let previous = |app: &mut crate::AppModel<crate::test_support::FakePlayer>| {
        assert!(app.can_step_media(-1));
        let action = app.step_media(-1, true, now);
        let intent = match action {
            StepAction::OpenCatalogItem(item) if item.uri == source => MediaOpenIntent::Select,
            StepAction::OpenMediaUri {
                uri,
                intent: MediaOpenIntent::ReturnSource,
                ..
            } if uri == source => MediaOpenIntent::ReturnSource,
            other => panic!("Previous should return to the interrupted source, got {other:?}"),
        };
        assert_eq!(intent == MediaOpenIntent::Select, fail_decoder);
        let job = app.begin_local_uri_open(source.clone(), intent);
        if intent == MediaOpenIntent::Select {
            app.catalog.prepare_native_source(source.clone());
        }
        job
    };
    let job = previous(&mut app);
    if fail_decoder {
        admit_local(&mut app, job, &source, MediaOpenIntent::Select);
        app.process_session_updates(vec![SessionEvent::Error(-13)], false, now);
    } else {
        assert!(app.cancel_in_flight_media_loads());
        assert_eq!(app.playback.accept_prepared_local_load(job), None);
    }
    assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
    assert_eq!(app.catalog.queue().cursor(), Some(&a));
    assert!(app.catalog.queue_played().is_empty());
    assert_eq!(std::fs::read(&file).unwrap(), before);
    if fail_decoder {
        assert!(matches!(app.step_media(1, true, now),
            StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::Select, .. } if uri == b));
        assert_eq!(app.catalog.queue_played()[0].item.uri, a);
    } else {
        let retry = previous(&mut app);
        admit_local(&mut app, retry, &source, MediaOpenIntent::ReturnSource);
        assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
        app.playback.session_mut().simulate_loaded();
        app.process_session_updates(vec![SessionEvent::Loaded], false, now);
        assert_eq!(app.catalog.queue_return_anchor(), None);
        assert_eq!(app.catalog.queue().cursor(), None);
        assert!(matches!(app.step_media(1, true, now),
            StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::Select, .. } if uri == a));
        assert_eq!(std::fs::read(file).unwrap(), before);
    }
    app.shutdown_plugins();
}

#[test]
fn native_source_admission_cannot_steal_an_interruption_until_loaded() {
    use iris_core::player::SessionEvent;

    let (_dir, data, _, mut app) = CatalogRig::new_app_model("queue-selection-load");
    let now = Instant::now();
    let source = MediaUri::Local(data.join("source.mp4"));
    let cut = MediaUri::Local(data.join("cut.mp4"));
    let tail = MediaUri::Local(data.join("tail.mp4"));
    // Queueing before the first source is confirmed is still an explicit edit.
    for uri in [&cut, &tail] {
        assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Same", Kind::Video)));
    }
    app.playback.session_mut().uri = Some(source.clone());
    app.finish_media_open();
    assert!(matches!(app.step_media(1, false, now),
        StepAction::OpenMediaUri { uri, .. } if uri == cut));
    app.playback.session_mut().uri = Some(cut.clone());
    app.finish_media_open();
    let path = data.join("queue.json");
    let bytes = std::fs::read(&path).unwrap();
    for attempt in 0..3 {
        let generation = app.begin_local_uri_open(cut.clone(), crate::MediaOpenIntent::Select);
        app.catalog.prepare_native_source(cut.clone());
        assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
        if attempt == 0 {
            assert!(app.cancel_in_flight_media_loads());
            assert!(
                app.playback
                    .accept_prepared_local_load(generation)
                    .is_none()
            );
            continue;
        }
        assert!(
            app.playback
                .accept_prepared_local_load(generation)
                .is_some()
        );
        app.playback.session_mut().loaded = false;
        app.finish_media_open();
        assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
        if attempt == 1 {
            app.process_session_updates(vec![SessionEvent::Error(-13)], false, now);
            assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
            assert!(app.catalog.is_queue_active(Some(&cut)));
        } else {
            app.playback.session_mut().simulate_loaded();
            app.process_session_updates(vec![SessionEvent::Loaded], false, now);
        }
    }
    assert_eq!(app.catalog.queue_return_anchor(), None);
    assert!(!app.catalog.is_queue_active(Some(&cut)));
    assert!(!app.can_step_media(1));
    assert!(matches!(app.step_media(1, false, now), StepAction::Noop));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    app.catalog.prepare_native_queue_item(Some(&cut), true);
    app.finish_media_open();
    assert!(matches!(app.step_media(1, false, now),
        StepAction::OpenMediaUri { uri, .. } if uri == tail));
    app.shutdown_plugins();
}

#[test]
fn manual_step_availability_matches_openable_directory_and_queue_occurrences() {
    let mut rig = CatalogRig::new("manual-step-availability");
    let folder = rig.dir.0.join("series");
    let [first, second] = ["a.mp4", "b.mp4"].map(|name| MediaUri::Local(folder.join(name)));
    let outside = MediaUri::Local(rig.dir.0.join("outside.mp4"));
    let rows = [&first, &second];
    let mut mismatches = Vec::new();

    for order in [
        None,
        Some(QueueOrder::Sequential),
        Some(QueueOrder::RepeatAll),
        Some(QueueOrder::Shuffle),
    ] {
        for len in 0..=2 {
            rig.catalog = super::open_catalog(&rig.locations_file(), &rig.data_dir());
            let visible = &rows[..len];
            if let Some(order) = order {
                for &uri in visible {
                    assert!(rig.catalog.push_queue_item(QueueItem::new(
                        uri.clone(),
                        "Same",
                        Kind::Video
                    )));
                }
                rig.catalog.set_queue_order(order);
            } else {
                let entries = visible
                    .iter()
                    .map(|uri| library::Entry {
                        name: uri.display_name(),
                        path: uri.as_local_path().unwrap().to_owned(),
                        kind: Kind::Video,
                        size: 1,
                        modified_secs: 0,
                    })
                    .collect();
                rig.show_directory(folder.clone(), entries, None, None);
            }
            let starts = std::iter::once(None)
                .chain(visible.iter().copied().map(Some))
                .chain(order.is_none().then_some(Some(&outside)));
            for current in starts {
                rig.catalog.sync_current_selection(current);
                for shuffle in [false, true] {
                    for delta in [-1, 1] {
                        let can = rig
                            .catalog
                            .can_step_media(&rig.plugins, current, delta, shuffle);
                        let action = rig.step(
                            current,
                            StepOptions {
                                delta,
                                wrap: true,
                                shuffle,
                            },
                        );
                        let context = (order, len, current, shuffle, delta);
                        // A wrapped replay remains valid at EOF but cannot
                        // select a different occurrence from a manual control.
                        let opened = match &action {
                            StepAction::Noop if len == 0 => None,
                            StepAction::ReplayCurrent if len == 1 && current == Some(&first) => {
                                None
                            }
                            StepAction::OpenCatalogItem(item) if order.is_none() => Some(&item.uri),
                            StepAction::OpenMediaUri { uri, .. } if order.is_some() => Some(uri),
                            _ => panic!("{context:?}: {action:?}"),
                        };
                        if let Some(uri) = opened {
                            assert!(visible.contains(&uri), "{context:?}: {uri:?}");
                            assert_ne!(Some(uri), current, "{context:?}");
                            let shuffled = order.map_or(shuffle, |o| o == QueueOrder::Shuffle);
                            if !shuffled && current.is_none_or(|u| u == &outside) {
                                let edge = if delta < 0 { len - 1 } else { 0 };
                                assert_eq!(uri, visible[edge], "{context:?}");
                            }
                        }
                        if can != opened.is_some() {
                            mismatches.push((context, can, opened.cloned()));
                        }
                    }
                }
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "preview and execution disagree: {mismatches:?}"
    );
}

#[test]
fn catalog_step_supports_repeat_all_shuffle_repeat_and_single_item_replay_current() {
    let mut rig = CatalogRig::new("catalog-loop-modes");
    let single_dir = rig.dir.0.join("Single");
    std::fs::create_dir_all(&single_dir).unwrap();
    let solo = single_dir.join("solo.mp4");
    std::fs::write(&solo, b"solo").unwrap();
    let solo_uri = MediaUri::Local(solo.clone());

    // Single-item local folder: `wrap = false` ends list, `wrap = true` replays in place.
    let single_scan = library::scan_local_or_share(&single_dir);
    rig.show_directory(
        single_dir,
        single_scan.entries,
        Some(&solo_uri),
        Some(solo.as_path()),
    );
    assert!(matches!(
        rig.step(Some(&solo_uri), NEXT),
        StepAction::EndOfList
    ));
    assert!(matches!(
        rig.step(Some(&solo_uri), WRAP_NEXT),
        StepAction::ReplayCurrent
    ));
    assert!(matches!(
        rig.step(Some(&solo_uri), WRAP_SHUFFLE_NEXT),
        StepAction::ReplayCurrent
    ));

    // Single-item PlayQueue with RepeatAll/Shuffle also returns `ReplayCurrent`.
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(solo_uri.clone(), "Solo", Kind::Video))
    );
    rig.catalog.set_queue_order(QueueOrder::RepeatAll);
    assert!(matches!(
        rig.step(Some(&solo_uri), WRAP_NEXT),
        StepAction::ReplayCurrent
    ));
    rig.catalog.set_queue_order(QueueOrder::Shuffle);
    assert!(matches!(
        rig.step(Some(&solo_uri), WRAP_SHUFFLE_NEXT),
        StepAction::ReplayCurrent
    ));
    rig.catalog.clear_queue();

    // Multi-item local folder: `shuffle = true, wrap = true` visits every item per round
    // and never repeats the last item immediately across round boundaries.
    let multi_dir = rig.dir.0.join("Multi");
    std::fs::create_dir_all(&multi_dir).unwrap();
    let mut uris = Vec::new();
    for i in 1..=4 {
        let p = multi_dir.join(format!("ep0{i}.mp4"));
        std::fs::write(&p, b"ep").unwrap();
        uris.push(MediaUri::Local(p));
    }
    let multi_scan = library::scan_local_or_share(&multi_dir);
    rig.show_directory(
        multi_dir,
        multi_scan.entries,
        Some(&uris[0]),
        uris[0].as_local_path(),
    );

    let first = match rig.step(None, WRAP_SHUFFLE_NEXT) {
        StepAction::OpenCatalogItem(it) => it.uri,
        other => panic!("expected first shuffled catalog item, got {other:?}"),
    };
    let mut cur = first.clone();
    let mut round1 = vec![cur.clone()];
    for _ in 0..3 {
        match rig.step(Some(&cur), WRAP_SHUFFLE_NEXT) {
            StepAction::OpenCatalogItem(it) => {
                assert_ne!(it.uri, cur, "shuffle must never repeat consecutively");
                cur = it.uri;
                round1.push(cur.clone());
            }
            other => panic!("expected round1 item, got {other:?}"),
        }
    }
    let round1_unique: std::collections::HashSet<_> = round1.iter().cloned().collect();
    assert_eq!(round1_unique.len(), 4);

    // Crossing into round 2 must re-seed and avoid immediately repeating the last item of round 1.
    let mut round2 = Vec::new();
    for _ in 0..4 {
        match rig.step(Some(&cur), WRAP_SHUFFLE_NEXT) {
            StepAction::OpenCatalogItem(it) => {
                assert_ne!(
                    it.uri, cur,
                    "round boundary shuffle must avoid immediate repeat"
                );
                cur = it.uri;
                round2.push(cur.clone());
            }
            other => panic!("expected round2 item, got {other:?}"),
        }
    }
    let round2_unique: std::collections::HashSet<_> = round2.iter().cloned().collect();
    assert_eq!(round2_unique.len(), 4);

    // Empty/filtered catalog (`len == 0`) with an item that was never in a browsed list
    // (e.g. a direct URL): manual Prev/Next returns `Noop`,
    // while EOF replay (`ended == true`) returns `ReplayCurrent`.
    let outside = MediaUri::Local(rig.dir.0.join("outside.mp4"));
    rig.catalog.set_local_directory(
        LocalDirectory::default(),
        &rig.plugins,
        Some(&outside),
        outside.as_local_path(),
    );
    rig.player.state.ended = false;
    assert!(matches!(
        rig.step(Some(&outside), WRAP_NEXT),
        StepAction::Noop
    ));
    rig.player.state.ended = true;
    assert!(matches!(
        rig.step(Some(&outside), WRAP_NEXT),
        StepAction::ReplayCurrent
    ));
}

#[test]
fn filtered_playback_shares_the_directory_until_it_leaves_and_tracks_locale() {
    use iris_core::locale::UiLocale;
    use std::sync::Arc;

    let mut rig = CatalogRig::new("filtered-root");
    let root = rig.dir.0.ancestors().last().unwrap();
    let current = MediaUri::Local(root.join("keep.mp4"));
    let entries = ["keep.mp4", "other.mp4"].map(|name| library::Entry {
        name: name.into(),
        path: root.join(name),
        kind: Kind::Video,
        size: 1,
        modified_secs: 0,
    });
    rig.catalog.set_locale(UiLocale::En);
    rig.show_directory(root.to_owned(), entries.into(), Some(&current), None);
    let c = &mut rig.catalog;
    c.set_search_query("ke", Some(&current));
    let source = &c.cache.source.items;
    assert!(Arc::ptr_eq(&source.all, &c.items().all));
    assert!(Arc::ptr_eq(
        source.by_row.get().unwrap(),
        c.items().by_row.get().unwrap()
    ));
    assert!(Arc::ptr_eq(
        &source.all,
        &c.play_source.as_ref().unwrap().items.all
    ));
    let buffer = source.all.as_ptr();
    c.set_search_query("keep", Some(&current));
    c.set_sort(
        SortBy::Name,
        SortOrder::Desc,
        &rig.plugins,
        Some(&current),
        None,
    );
    assert_eq!(c.cache.source.items.all.as_ptr(), buffer);
    assert!(c.cache.source.items.by_row.get().is_none());
    assert_eq!(c.items().by_row.get().unwrap().first.len(), 1);
    assert_eq!(
        c.play_source_view(Some(&current)).unwrap().0,
        "Local Folder"
    );

    // The capture-time scanner may still hold the full, sorted directory.
    let reader = Arc::clone(&c.items().all);
    rig.show_directory(
        rig.dir.0.join("elsewhere"),
        Vec::new(),
        Some(&current),
        None,
    );
    rig.catalog.set_locale(UiLocale::ZhHans);
    let (name, items, index) = rig.catalog.play_source_view(Some(&current)).unwrap();
    assert_eq!((name, index), ("本地目录", Some(0)));
    assert_eq!(items[0].uri, current);
    assert_eq!(items.all.len(), 1);
    assert_eq!(reader.len(), 2);
}

#[test]
fn catalog_step_follows_play_source_after_browsing_elsewhere() {
    let mut rig = CatalogRig::new("catalog-play-source");
    let mk = |dir: &str, names: &[&str]| {
        let d = rig.dir.0.join(dir);
        std::fs::create_dir_all(&d).unwrap();
        for n in names {
            std::fs::write(d.join(n), b"x").unwrap();
        }
        d
    };
    let a = mk("A", &["a1.mp4", "a2.mp4", "a3.mp4"]);
    let b = mk("B", &["b1.mp4", "b2.mp4"]);
    let open_dir = |rig: &mut CatalogRig, dir: &std::path::Path, cur: &MediaUri| {
        let scan = library::scan_local_or_share(dir);
        rig.show_directory(
            dir.to_path_buf(),
            scan.entries,
            Some(cur),
            cur.as_local_path(),
        );
    };
    let step = |rig: &mut CatalogRig, cur: &MediaUri, wrap: bool| {
        rig.step(
            Some(cur),
            StepOptions {
                delta: 1,
                wrap,
                shuffle: false,
            },
        )
    };
    let a1 = MediaUri::Local(a.join("a1.mp4"));
    let a2 = MediaUri::Local(a.join("a2.mp4"));
    let a3 = MediaUri::Local(a.join("a3.mp4"));

    open_dir(&mut rig, &a, &a1);
    assert!(matches!(step(&mut rig, &a1, false), StepAction::OpenCatalogItem(it) if it.uri == a2));

    // Browsing folder B while a1 plays must not change what plays next.
    open_dir(&mut rig, &b, &a1);
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&a1), 1, false)
    );
    assert!(matches!(step(&mut rig, &a1, false), StepAction::OpenCatalogItem(it) if it.uri == a2));
    assert!(matches!(step(&mut rig, &a3, false), StepAction::EndOfList));
    assert!(matches!(step(&mut rig, &a3, true), StepAction::OpenCatalogItem(it) if it.uri == a1));

    // Starting an item from B makes B the source.
    let b1 = MediaUri::Local(b.join("b1.mp4"));
    let b2 = MediaUri::Local(b.join("b2.mp4"));
    open_dir(&mut rig, &b, &b1);
    open_dir(&mut rig, &a, &b1);
    assert!(matches!(step(&mut rig, &b1, false), StepAction::OpenCatalogItem(it) if it.uri == b2));
}

#[test]
fn default_sidebar_mode_on_open_respects_active_media_and_explicit_user_choice() {
    let mut rig = CatalogRig::new("catalog-default-sidebar-mode");
    assert!(!rig.catalog.is_sidebar_mode_explicit());
    assert_eq!(rig.catalog.sidebar_mode(), SidebarMode::Browse);

    // Without explicit user choice, opening while playing defaults to Playlist and while idle defaults to Browse.
    assert_eq!(
        rig.catalog.apply_default_sidebar_mode_on_open(true),
        SidebarMode::Playlist
    );
    assert_eq!(rig.catalog.sidebar_mode(), SidebarMode::Playlist);
    assert!(!rig.catalog.is_sidebar_mode_explicit());

    assert_eq!(
        rig.catalog.apply_default_sidebar_mode_on_open(false),
        SidebarMode::Browse
    );
    assert_eq!(rig.catalog.sidebar_mode(), SidebarMode::Browse);
    assert!(!rig.catalog.is_sidebar_mode_explicit());

    // Explicit user switch locks out automatic default switching.
    rig.catalog.set_sidebar_mode(SidebarMode::Browse);
    assert!(rig.catalog.is_sidebar_mode_explicit());
    assert_eq!(
        rig.catalog.apply_default_sidebar_mode_on_open(true),
        SidebarMode::Browse
    );
    assert_eq!(rig.catalog.sidebar_mode(), SidebarMode::Browse);

    // Cycling mode also marks it explicit.
    let mut rig2 = CatalogRig::new("catalog-cycle-sidebar-mode");
    assert_eq!(rig2.catalog.cycle_sidebar_mode(), SidebarMode::Playlist);
    assert!(rig2.catalog.is_sidebar_mode_explicit());
    assert_eq!(
        rig2.catalog.apply_default_sidebar_mode_on_open(false),
        SidebarMode::Playlist
    );
    assert_eq!(rig2.catalog.sidebar_mode(), SidebarMode::Playlist);
}

#[test]
fn inserted_queue_previous_steps_through_played_items_and_returns_to_anchor() {
    let mut rig = CatalogRig::new("catalog-queue-cut-in-prev");
    let src_dir = rig.dir.0.join("Series");
    std::fs::create_dir_all(&src_dir).unwrap();
    let s1_path = src_dir.join("01.mp4");
    let s2_path = src_dir.join("02.mp4");
    let s3_path = src_dir.join("03.mp4");
    std::fs::write(&s1_path, b"1").unwrap();
    std::fs::write(&s2_path, b"2").unwrap();
    std::fs::write(&s3_path, b"3").unwrap();
    let s1 = MediaUri::Local(s1_path.clone());
    let s2 = MediaUri::Local(s2_path.clone());

    let scan = library::scan_local_or_share(&src_dir);
    rig.show_directory(src_dir, scan.entries, Some(&s1), Some(s1_path.as_path()));

    let q1 = MediaUri::HttpUrl("https://cdn.example.com/q1.mp4".into());
    let q2 = MediaUri::HttpUrl("https://cdn.example.com/q2.mp4".into());
    let q3 = MediaUri::HttpUrl("https://cdn.example.com/q3.mp4".into());
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(q1.clone(), "Q1", Kind::Video))
    );
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(q2.clone(), "Q2", Kind::Video))
    );
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(q3.clone(), "Q3", Kind::Video))
    );

    let step_dir = |rig: &mut CatalogRig, cur: &MediaUri, delta: isize| {
        confirmed_queue_step(
            rig,
            cur,
            StepOptions {
                delta,
                wrap: false,
                shuffle: false,
            },
        )
    };

    // Cut in: s1 -> q1 -> q2 -> q3.
    match step_dir(&mut rig, &s1, 1) {
        StepAction::OpenMediaUri { uri, .. } => assert_eq!(uri, q1),
        other => panic!("expected q1, got {other:?}"),
    }
    assert_eq!(rig.catalog.queue_return_anchor(), Some(&s1));
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&q1), -1, false)
    );

    match step_dir(&mut rig, &q1, 1) {
        StepAction::OpenMediaUri { uri, .. } => assert_eq!(uri, q2),
        other => panic!("expected q2, got {other:?}"),
    }
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&q2), -1, false)
    );

    match step_dir(&mut rig, &q2, 1) {
        StepAction::OpenMediaUri { uri, .. } => assert_eq!(uri, q3),
        other => panic!("expected q3, got {other:?}"),
    }
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&q3), -1, false)
    );
    assert_eq!(rig.catalog.queue_played().len(), 2);

    // Step Previous cleanly back through played queue items: q3 -> q2 -> q1 -> s1 (anchor).
    match step_dir(&mut rig, &q3, -1) {
        StepAction::OpenMediaUri { uri, .. } => assert_eq!(uri, q2),
        other => panic!("expected q2 on prev from q3, got {other:?}"),
    }
    assert_eq!(
        rig.catalog
            .queue()
            .items()
            .iter()
            .map(|q| &q.uri)
            .collect::<Vec<_>>(),
        vec![&q2, &q3]
    );
    assert_eq!(rig.catalog.queue_return_anchor(), Some(&s1));

    match step_dir(&mut rig, &q2, -1) {
        StepAction::OpenMediaUri { uri, .. } => assert_eq!(uri, q1),
        other => panic!("expected q1 on prev from q2, got {other:?}"),
    }
    assert_eq!(
        rig.catalog
            .queue()
            .items()
            .iter()
            .map(|q| &q.uri)
            .collect::<Vec<_>>(),
        vec![&q1, &q2, &q3]
    );

    match step_dir(&mut rig, &q1, -1) {
        StepAction::OpenCatalogItem(CatalogItem { uri, .. }) => assert_eq!(uri, s1),
        other => panic!("expected return to anchor s1, got {other:?}"),
    }
    assert_eq!(rig.catalog.queue_return_anchor(), None);
    assert_eq!(
        rig.catalog
            .queue()
            .items()
            .iter()
            .map(|q| &q.uri)
            .collect::<Vec<_>>(),
        vec![&q1, &q2, &q3],
        "returning to anchor preserves queued items for re-entry"
    );

    // Drain cut-in through s1 -> q1 -> q2 -> q3 -> s2 (queue_played now holds [q1, q2, q3]),
    // then enqueue q4 and cut in from s2 -> q4 -> Prev must return to s2 (not leak q1..q3!).
    match step_dir(&mut rig, &s1, 1) {
        StepAction::OpenMediaUri { uri, .. } => assert_eq!(uri, q1),
        other => panic!("expected q1 on re-entry, got {other:?}"),
    }
    match step_dir(&mut rig, &q1, 1) {
        StepAction::OpenMediaUri { uri, .. } => assert_eq!(uri, q2),
        other => panic!("expected q2, got {other:?}"),
    }
    match step_dir(&mut rig, &q2, 1) {
        StepAction::OpenMediaUri { uri, .. } => assert_eq!(uri, q3),
        other => panic!("expected q3, got {other:?}"),
    }
    match step_dir(&mut rig, &q3, 1) {
        StepAction::OpenCatalogItem(CatalogItem { uri, .. }) => assert_eq!(uri, s2),
        other => panic!("expected hand-back to s2 after q3, got {other:?}"),
    }
    assert_eq!(rig.catalog.queue_played().len(), 3);
    let q4 = MediaUri::HttpUrl("https://cdn.example.com/q4.mp4".into());
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(q4.clone(), "Q4", Kind::Video))
    );
    match step_dir(&mut rig, &s2, 1) {
        StepAction::OpenMediaUri { uri, .. } => assert_eq!(uri, q4),
        other => panic!("expected q4 cut-in from s2, got {other:?}"),
    }
    match step_dir(&mut rig, &q4, -1) {
        StepAction::OpenCatalogItem(CatalogItem { uri, .. }) => assert_eq!(uri, s2),
        other => panic!("expected prev from q4 to return to new anchor s2, got {other:?}"),
    }
}

#[test]
fn previous_from_a_removed_cut_in_uses_history_or_the_source_instead_of_wrapping() {
    use crate::sidebar_pages::PlaylistView;

    let mut rig = CatalogRig::new("removed-cut-in");
    let dir = rig.dir.0.join("Series");
    std::fs::create_dir_all(&dir).unwrap();
    let anchor = dir.join("01.mp4");
    std::fs::write(&anchor, b"fixture").unwrap();
    let scan = library::scan_local_or_share(&dir);
    let source = MediaUri::Local(anchor.clone());
    rig.show_directory(dir, scan.entries, Some(&source), Some(&anchor));
    let step = |rig: &mut CatalogRig, cur: &MediaUri, delta| {
        assert!(
            rig.catalog
                .can_step_media(&rig.plugins, Some(cur), delta, false)
        );
        match confirmed_queue_step(
            rig,
            cur,
            StepOptions {
                delta,
                wrap: true,
                shuffle: false,
            },
        ) {
            StepAction::OpenMediaUri { uri, .. } => uri,
            StepAction::OpenCatalogItem(item) => item.uri,
            other => panic!("expected media, got {other:?}"),
        }
    };
    for order in [
        QueueOrder::Sequential,
        QueueOrder::RepeatAll,
        QueueOrder::Shuffle,
    ] {
        // Remove the first row with no history, then the current one with history
        // at each of the first, middle, and final positions.
        for removed_slot in [None, Some(0), Some(1), Some(2)] {
            rig.catalog.clear_queue();
            for name in ["A", "B", "C", "D"] {
                let uri = MediaUri::Local(rig.dir.0.join(format!("{name}.mp4")));
                assert!(
                    rig.catalog
                        .push_queue_item(QueueItem::new(uri, name, Kind::Video))
                );
            }
            rig.catalog.set_queue_order(order);
            let first = step(&mut rig, &source, 1);
            let (current, expected) = if let Some(slot) = removed_slot {
                let second = step(&mut rig, &first, 1);
                if slot > 0 {
                    assert!(rig.catalog.move_queue_slot(0, slot));
                }
                (second, first)
            } else {
                (first, source.clone())
            };
            assert!(rig.catalog.remove_queue_uri(&current));
            let next = rig
                .catalog
                .queue()
                .step_with_order(&current, 1, true)
                .unwrap()
                .uri
                .clone();
            let view = PlaylistView::new(&rig.catalog, &rig.plugins, Some(&current));
            assert_eq!(view.position(), Some((1, 1)));
            assert_eq!(step(&mut rig, &current, -1), expected);
            if removed_slot.is_some() {
                assert!(rig.catalog.queue_played().is_empty());
                assert_eq!(rig.catalog.queue_return_anchor(), Some(&source));
                let restored = rig
                    .catalog
                    .queue()
                    .step_with_order(&expected, 1, true)
                    .unwrap()
                    .uri
                    .clone();
                assert_eq!(restored, next);
                assert_eq!(step(&mut rig, &expected, 1), next);
            } else {
                assert_eq!(rig.catalog.queue_return_anchor(), None);
            }
        }
    }
}

#[test]
fn replace_clear_and_non_queued_open_clear_stale_queue_return_and_played() {
    let mut rig = CatalogRig::new("queue-return-reset");
    let media_dir = rig.dir.0.join("series");
    std::fs::create_dir_all(&media_dir).unwrap();
    let e1 = media_dir.join("01.mkv");
    let e2 = media_dir.join("02.mkv");
    let e3 = media_dir.join("03.mkv");
    for p in [&e1, &e2, &e3] {
        std::fs::write(p, b"v").unwrap();
    }
    let s1 = MediaUri::Local(e1.clone());
    let s2 = MediaUri::Local(e2.clone());
    let s3 = MediaUri::Local(e3.clone());
    let scan = library::scan_local_or_share(&media_dir);
    rig.catalog.set_local_directory(
        LocalDirectory {
            folder: Some(media_dir),
            entries: scan.entries,
            subfolders: scan.subfolders,
        },
        &rig.plugins,
        Some(&s1),
        Some(&e1),
    );

    let q1 = MediaUri::HttpUrl("https://cdn.example.com/q1.mp4".into());
    let q2 = MediaUri::HttpUrl("https://cdn.example.com/q2.mp4".into());
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(q1.clone(), "Q1", Kind::Video))
    );
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(q2.clone(), "Q2", Kind::Video))
    );

    // Cut in from s1 -> q1 -> q2 so both `queue_return` and `queue_played` are populated.
    let step_dir = |rig: &mut CatalogRig, cur: &MediaUri, delta: isize| {
        confirmed_queue_step(
            rig,
            cur,
            StepOptions {
                delta,
                wrap: false,
                shuffle: false,
            },
        )
    };
    assert!(matches!(
        step_dir(&mut rig, &s1, 1),
        StepAction::OpenMediaUri { ref uri, .. } if uri == &q1
    ));
    assert!(matches!(
        step_dir(&mut rig, &q1, 1),
        StepAction::OpenMediaUri { ref uri, .. } if uri == &q2
    ));
    assert_eq!(rig.catalog.queue_return_anchor(), Some(&s1));
    assert_eq!(rig.catalog.queue_played().len(), 1);

    // 1. Replacing the queue clears both `queue_return` and `queue_played`.
    let q_new_path = rig.dir.0.join("q_new.mp4");
    std::fs::write(&q_new_path, b"new").unwrap();
    let q_new = MediaUri::Local(q_new_path.clone());
    rig.catalog.replace_queue_from_entries(&[library::Entry {
        path: q_new_path,
        name: "q_new.mp4".into(),
        kind: Kind::Video,
        size: 3,
        modified_secs: 0,
    }]);
    assert_eq!(rig.catalog.queue_return_anchor(), None);
    assert!(rig.catalog.queue_played().is_empty());

    // Cut in again from s2 -> q_new so `queue_return` is set again.
    assert!(matches!(
        step_dir(&mut rig, &s2, 1),
        StepAction::OpenMediaUri { ref uri, .. } if uri == &q_new
    ));
    assert_eq!(rig.catalog.queue_return_anchor(), Some(&s2));

    // 2. Opening a queued item preserves `queue_return`, while opening a non-queued item
    //    (even in privacy mode) clears `queue_return` so a future step won't jump back to `s2`.
    rig.catalog
        .record_media_opened(Some(q_new.clone()), false, None);
    assert_eq!(rig.catalog.queue_return_anchor(), Some(&s2));
    rig.catalog.bind_media_privacy(true);
    rig.catalog
        .record_media_opened(Some(s3.clone()), false, None);
    assert_eq!(rig.catalog.queue_return_anchor(), None);

    // 3. Clearing the queue clears both `queue_return` and `queue_played`.
    //    Re-open s1 in normal (non-private) mode so a public cut-in establishes a return anchor.
    rig.catalog.bind_media_privacy(false);
    rig.catalog
        .record_media_opened(Some(s1.clone()), false, None);
    assert!(matches!(
        step_dir(&mut rig, &s1, 1),
        StepAction::OpenMediaUri { ref uri, .. } if uri == &q_new
    ));
    assert_eq!(rig.catalog.queue_return_anchor(), Some(&s1));
    rig.catalog.clear_queue();
    assert_eq!(rig.catalog.queue_return_anchor(), None);
    assert!(rig.catalog.queue_played().is_empty());
}

#[test]
fn archive_refresh_checks_the_returned_path_and_retires_real_failures() {
    use crate::catalog::LocalRefreshOutcome::Archive;
    use iris_core::archive::{ArchiveDirectory, ArchiveError};

    let mut rig = CatalogRig::new("archive-refresh");
    let directory = |name: &str| ArchiveDirectory {
        archive_path: rig.dir.0.join(name),
        entries: Vec::new(),
        version: None,
    };
    rig.catalog.install_archive_directory(directory("one.zip"));
    let ticket = rig.catalog.begin_local_directory_refresh().unwrap();
    let finish = |catalog: &mut super::CatalogController, ticket: &_, result| {
        catalog.finish_local_directory_refresh(
            ticket,
            Archive(result),
            false,
            &rig.plugins,
            None,
            None,
        )
    };
    assert!(!finish(&mut rig.catalog, &ticket, Ok(directory("two.zip"))));
    assert!(rig.catalog.is_local_directory_refresh_in_flight());
    assert_eq!(
        rig.catalog.archive_dir().unwrap().archive_path(),
        ticket.folder
    );
    assert!(finish(&mut rig.catalog, &ticket, Ok(directory("one.zip"))));
    let retry = rig.catalog.begin_local_directory_refresh().unwrap();
    assert!(!finish(
        &mut rig.catalog,
        &retry,
        Err(ArchiveError::Encrypted)
    ));
    assert!(!rig.catalog.is_local_directory_refresh_in_flight());
    assert_eq!(
        rig.catalog.archive_dir().unwrap().archive_path(),
        ticket.folder
    );
}

#[test]
fn trashed_favorite_stays_out_of_playback_until_restored_even_with_a_late_scan() {
    let mut rig = CatalogRig::new("favorite-trash");
    let dir = rig.dir.0.join("subdir");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("..").join("selected.jpg");
    let alias = dir.join("..").join(".").join("selected.jpg");
    let trash = rig.dir.0.join("moved");
    std::fs::write(&path, b"photo").unwrap();
    let uri = MediaUri::from(path.as_path());
    let catalog = &mut rig.catalog;
    assert!(catalog.toggle_favorite(&uri, &rig.plugins, None, None));
    assert!(
        !catalog
            .store()
            .is_favorite(&MediaUri::from(alias.as_path()))
    );
    catalog.set_filter(MediaFilter::FavoritesOnly, None);

    for in_flight in [true, false] {
        catalog.invalidate_favorite_items();
        let scan = catalog.begin_favorite_scan().unwrap().run();
        if !in_flight {
            assert!(catalog.finish_favorite_scan(scan.clone(), None));
            assert_eq!(catalog.playable_count(), 1);
        }
        std::fs::rename(&path, &trash).unwrap();
        let removed = if in_flight { &alias } else { &path };
        catalog.remove_trashed_local_photo(removed, &rig.plugins, None, None, false);
        assert!(!catalog.finish_favorite_scan(scan, None));
        if in_flight {
            let fresh = catalog.begin_favorite_scan().unwrap().run();
            assert!(catalog.finish_favorite_scan(fresh, None));
        }
        assert!(catalog.store().is_favorite(&uri));
        assert_eq!(catalog.items().len(), 1);
        assert_eq!(catalog.playable_count(), 0);
        assert!(catalog.photo_uris().is_empty());

        std::fs::rename(&trash, &path).unwrap();
        catalog.invalidate_favorite_items();
        let fresh = catalog.begin_favorite_scan().unwrap().run();
        assert!(catalog.finish_favorite_scan(fresh, None));
        assert_eq!(catalog.photo_uris(), std::slice::from_ref(&uri));
    }
}

#[test]
fn trash_skips_every_favorite_spelling_in_the_album_and_captured_source() {
    let mut rig = CatalogRig::new("favorite-trash-alias");
    let save_photo = |folder: &str, name: &str| {
        let dir = rig.dir.0.join(folder);
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("..").join(name);
        std::fs::write(&path, b"photo").unwrap();
        MediaUri::from(path)
    };
    // Parent components preserve the distinct on-disk keys across platforms.
    // The folder names also establish the order of these favorites.
    let before = save_photo("a", "before.jpg");
    let photo = save_photo("b", "photo.jpg");
    let after = save_photo("c", "after.jpg");
    let alias = MediaUri::from(rig.dir.0.join("b").join("..").join(".").join("photo.jpg"));
    assert_eq!(photo, alias);
    assert_ne!(photo.to_uri_string(), alias.to_uri_string());
    let path = photo.as_local_path().unwrap();
    let trash = rig.dir.0.join("moved");
    let catalog = &mut rig.catalog;
    for uri in [&before, &photo, &alias, &after] {
        assert!(catalog.toggle_favorite(uri, &rig.plugins, None, None));
    }
    for (remove, expected) in [
        (None, Some(&after)),
        (Some(&after), Some(&before)),
        (Some(&before), None),
    ] {
        if let Some(remove) = remove {
            assert!(!catalog.toggle_favorite(remove, &rig.plugins, None, None));
        }
        for browse_elsewhere in [false, true] {
            catalog.invalidate_favorite_items();
            catalog.set_filter(MediaFilter::FavoritesOnly, Some(&photo));
            let scan = catalog.begin_favorite_scan().unwrap().run();
            assert!(catalog.finish_favorite_scan(scan, Some(&photo)));
            // Both saved records stay editable. Neither direction of the
            // filmstrip can turn to the other spelling of this same image.
            assert_eq!(catalog.items().iter().filter(|i| i.uri == photo).count(), 2);
            for current in [&photo, &alias] {
                let next = catalog
                    .photo_step_target(current, 1)
                    .map(|step| match step {
                        StepAction::OpenMediaUri { uri, .. } => uri,
                        _ => panic!("favorite photo step must open the next local file"),
                    });
                assert_eq!(next.as_ref(), expected);
                assert!(!matches!(
                    catalog.photo_step_target(current, -1),
                    Some(StepAction::OpenMediaUri { uri, .. }) if uri == photo
                ));
            }
            assert_eq!(
                catalog.photo_uris().iter().filter(|&u| u == &photo).count(),
                1
            );
            assert_eq!(catalog.playable_count(), catalog.photo_uris().len());
            assert_eq!(catalog.local_photo_count(), catalog.playable_count());
            if browse_elsewhere {
                catalog.set_filter(MediaFilter::All, Some(&photo));
                assert!(catalog.photo_uris().is_empty());
                assert!(catalog.play_source_view(Some(&photo)).is_some());
            }
            std::fs::rename(path, &trash).unwrap();
            let outcome = catalog.remove_trashed_local_photo(
                path,
                &rig.plugins,
                Some(&photo),
                Some(path),
                true,
            );
            assert_eq!(outcome.next_photo.as_ref(), expected);
            assert_eq!(
                catalog
                    .favorite_items()
                    .iter()
                    .filter(|item| item.uri == photo && item.unavailable)
                    .count(),
                2
            );
            assert!(catalog.store().is_favorite(&photo));
            assert!(catalog.store().is_favorite(&alias));
            std::fs::rename(&trash, path).unwrap();
        }
    }
}

#[test]
fn favorite_alias_actions_select_only_the_saved_record() {
    let mut rig = CatalogRig::new("favorite-alias-actions");
    let catalog = &mut rig.catalog;
    for path in ["album/clip.mp4", "album/./clip.mp4"] {
        assert!(catalog.toggle_favorite(&MediaUri::parse(path), &rig.plugins, None, None));
    }
    catalog.set_filter(MediaFilter::FavoritesOnly, None);
    let scan = catalog.begin_favorite_scan().unwrap().run();
    assert!(catalog.finish_favorite_scan(scan, None));
    let first = catalog.items()[0].uri.clone();
    let second = catalog.items()[1].uri.clone();
    assert_eq!(first, second);
    assert_ne!(first.to_uri_string(), second.to_uri_string());
    let key = CatalogItemKey::new(&catalog.items()[1]);
    let (_, selected) = key.resolve(catalog).unwrap();
    assert_eq!(selected.uri.to_uri_string(), second.to_uri_string());
    assert_eq!(
        catalog
            .item_by_row_uri(&second)
            .unwrap()
            .uri
            .to_uri_string(),
        second.to_uri_string()
    );

    assert!(!catalog.toggle_favorite(&second, &rig.plugins, None, None));
    let scan = catalog.begin_favorite_scan().unwrap().run();
    assert!(catalog.finish_favorite_scan(scan, None));
    assert!(catalog.item_by_row_uri(&first).is_some());
    assert!(catalog.item_by_row_uri(&second).is_none());
    assert!(key.resolve(catalog).is_none());
}

#[test]
fn favorite_alias_replacement_retires_cached_and_pending_rows() {
    let original = MediaUri::parse("album/clip.mp4");
    let alias = MediaUri::parse("album/./clip.mp4");
    for pending in [false, true] {
        let mut rig = CatalogRig::new("favorite-alias-refresh");
        let data_dir = rig.data_dir();
        let catalog = &mut rig.catalog;
        assert!(catalog.toggle_favorite(&original, &rig.plugins, None, None));
        catalog.set_filter(MediaFilter::FavoritesOnly, None);
        let old = catalog.begin_favorite_scan().unwrap().run();
        if !pending {
            assert!(catalog.finish_favorite_scan(old.clone(), None));
        }
        let mut peer = Store::load_from_dir(&data_dir);
        assert!(peer.remove_favorite(&original));
        assert!(peer.toggle_favorite(&alias));
        assert!(catalog.refresh_shared_stores());
        assert!(catalog.items().is_empty());
        let fresh = catalog.begin_favorite_scan().unwrap().run();
        assert!(!catalog.finish_favorite_scan(old.clone(), None));
        // A scan from another window can also have a matching generation.
        let mut foreign = old;
        foreign.generation = fresh.generation;
        assert!(!catalog.finish_favorite_scan(foreign, None));
        assert!(catalog.finish_favorite_scan(fresh, None));
        assert!(catalog.store().is_favorite(&catalog.items()[0].uri));
        assert_eq!(
            catalog.items()[0].uri.to_uri_string(),
            alias.to_uri_string()
        );
    }
}

#[test]
fn refresh_shared_stores_invalidates_favorites_cache_for_rescan() {
    let mut rig = CatalogRig::new("favorites-refresh-sync");
    let media_dir = rig.dir.0.join("favs");
    std::fs::create_dir_all(&media_dir).unwrap();
    let f1 = media_dir.join("f1.mp4");
    let f2 = media_dir.join("f2.mp4");
    std::fs::write(&f1, b"1").unwrap();
    std::fs::write(&f2, b"2").unwrap();
    let u1 = MediaUri::Local(f1.clone());
    let u2 = MediaUri::Local(f2.clone());

    assert!(rig.catalog.toggle_favorite(&u1, &rig.plugins, None, None));
    rig.catalog
        .set_filter(MediaFilter::FavoritesOnly, Some(&u1));
    let job1 = rig
        .catalog
        .begin_favorite_scan()
        .expect("initial favorites scan");
    assert!(rig.catalog.finish_favorite_scan(job1.run(), Some(&u1)));
    assert_eq!(
        rig.catalog
            .items()
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>(),
        vec!["f1.mp4"]
    );
    assert!(rig.catalog.begin_favorite_scan().is_none());

    let snapshot = std::sync::Arc::clone(rig.catalog.store().favorites());
    rig.catalog.rebuild_rows(&rig.plugins, Some(&u1), Some(&f1));
    assert!(std::sync::Arc::ptr_eq(
        &snapshot,
        rig.catalog.store().favorites()
    ));
    assert!(rig.catalog.begin_favorite_scan().is_none());

    // Sibling window writes a second favorite directly to the shared app-data store on disk.
    let mut peer_store = Store::load_from_dir(&rig.data_dir());
    assert!(peer_store.toggle_favorite(&u2));

    assert!(rig.catalog.refresh_shared_stores());
    assert_eq!(&*snapshot, std::slice::from_ref(&u1));
    assert_eq!(rig.catalog.store().favorites().len(), 2);
    let job2 = rig
        .catalog
        .begin_favorite_scan()
        .expect("refresh_shared_stores must clear stale favorite_items cache");
    let result = job2.run();
    let mut foreign = result.clone();
    foreign.items.reverse();
    assert!(!rig.catalog.finish_favorite_scan(foreign, Some(&u1)));
    assert!(rig.catalog.is_favorite_scan_in_flight());
    assert!(rig.catalog.finish_favorite_scan(result, Some(&u1)));
    assert_eq!(
        rig.catalog
            .items()
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>(),
        vec!["f1.mp4", "f2.mp4"]
    );
    rig.catalog.set_search_query(".mp4", Some(&u2));
    assert!(std::sync::Arc::ptr_eq(
        rig.catalog.cache.filtered.as_ref().unwrap(),
        &rig.catalog.favorite_rows
    ));
    rig.catalog.set_search_query("f2", Some(&u2));
    assert!(!std::sync::Arc::ptr_eq(
        rig.catalog.cache.filtered.as_ref().unwrap(),
        &rig.catalog.favorite_rows
    ));
    assert_eq!(rig.catalog.items().len(), 1);
    assert_eq!(rig.catalog.current_playable_number(), Some(1));
    rig.catalog.clear_search_query(Some(&u2));
    assert!(std::sync::Arc::ptr_eq(
        rig.catalog.cache.filtered.as_ref().unwrap(),
        &rig.catalog.favorite_rows
    ));
    assert_eq!(rig.catalog.current_playable_number(), Some(2));
}

#[test]
fn favorite_search_steps_from_the_hidden_item_in_saved_order() {
    let mut rig = CatalogRig::new("favorite-search");
    let [first, middle, last] =
        ["a", "b", "c"].map(|key| MediaUri::HttpUrl(format!("https://example.invalid/{key}.mp4")));
    for uri in [&first, &middle, &last] {
        assert!(rig.catalog.toggle_favorite(uri, &rig.plugins, None, None));
    }
    for (uri, title) in [(&first, "Match First"), (&last, "Match Last")] {
        rig.catalog.store.push_recent_with_title(uri, Some(title));
    }
    let current = Some(&middle);
    rig.catalog.set_filter(MediaFilter::FavoritesOnly, current);
    let result = rig.catalog.begin_favorite_scan().unwrap().run();
    assert!(rig.catalog.finish_favorite_scan(result, current));
    rig.catalog.set_search_query("MATCH", current);
    assert_eq!(rig.catalog.items().len(), 2);
    for (delta, expected) in [(-1, &first), (1, &last)] {
        let action = rig.step(current, StepOptions { delta, ..NEXT });
        assert!(matches!(action, StepAction::OpenCatalogItem(item) if &item.uri == expected));
    }
    rig.catalog.set_search_query("Last", current);
    assert!(rig.catalog.can_step_media(&rig.plugins, current, 1, false));
    assert!(
        matches!(rig.step(current, NEXT), StepAction::OpenCatalogItem(item) if item.uri == last)
    );
}

#[test]
fn favorite_history_refresh_preserves_playback_when_titles_leave_the_search() {
    use crate::sidebar_pages::PlaylistView;
    let (_dir, data, locations, mut app) = CatalogRig::new_app_model("favorite-history");
    let uris =
        ["a", "b", "c"].map(|key| MediaUri::HttpUrl(format!("https://example.invalid/{key}.mp4")));
    let current = &uris[2];
    for uri in &uris {
        assert!(app.toggle_favorite(uri));
        app.catalog
            .store
            .push_recent_with_title(uri, Some("History only"));
    }
    // A captured subset and the full browser have different visible positions.
    let extra = MediaUri::HttpUrl("https://example.invalid/d.mp4".into());
    assert!(app.toggle_favorite(&extra));
    app.playback.session_mut().uri = Some(current.clone());
    app.playback.session_mut().title = Some("Playing title".into());
    app.catalog
        .set_filter(MediaFilter::FavoritesOnly, Some(current));
    let response = app.catalog.begin_favorite_scan().unwrap().run();
    assert!(app.finish_favorite_scan(response));
    app.catalog.set_search_query("history", Some(current));
    let shuffle = app.catalog.play_source_shuffle().clone();
    let mut peer = super::open_catalog(&locations, &data);
    peer.set_filter(MediaFilter::FavoritesOnly, Some(current));
    let pending = peer.begin_favorite_scan().unwrap().run();

    assert!(peer.remove_recent(&uris[0]));
    assert!(!app.refresh_shared_stores());
    assert_eq!(app.catalog.items().len(), 2);
    assert_eq!(app.catalog.current_playable_number(), Some(2));
    assert_eq!(
        app.catalog.play_source_view(Some(current)).unwrap().2,
        Some(2)
    );
    app.catalog.clear_recent().unwrap();
    peer.observe_recent_clear();
    assert!(peer.finish_favorite_scan(pending, Some(current)));
    assert!(Store::load_from_dir(&data).recent().is_empty());
    assert!(!app.refresh_shared_stores());
    assert!(app.catalog.items().is_empty());
    assert_eq!(app.catalog.current_playable_number(), None);
    assert_eq!(
        app.playback.session().title.as_deref(),
        Some("Playing title")
    );
    assert_eq!(app.catalog.play_source_shuffle(), &shuffle);
    let view = PlaylistView::new(&app.catalog, &app.plugins, Some(current));
    assert_eq!(view.position(), Some((3, 3)));
    for (i, uri) in uris.iter().enumerate() {
        let row = view.source_row(i).unwrap();
        assert_eq!(row.key.uri(), uri);
        assert_eq!(row.title, uri.display_name());
        assert_eq!(peer.items()[i].name, row.title);
    }
    app.catalog.clear_search_query(Some(current));
    assert_eq!(app.catalog.current_playable_number(), Some(3));
    assert!(app.catalog.items().iter().eq(peer.items().iter()));
    assert_eq!(app.catalog.items().len(), 4);
}

#[test]
fn favorite_history_clear_waits_for_commit_and_covers_hidden_sources() {
    let mut rig = CatalogRig::new("favorite-history-clear");
    let uri = MediaUri::HttpUrl("https://example.invalid/a.mp4".into());
    assert!(rig.catalog.toggle_favorite(&uri, &rig.plugins, None, None));
    rig.catalog
        .record_media_opened(Some(uri.clone()), true, Some("History only"));
    rig.catalog
        .set_filter(MediaFilter::FavoritesOnly, Some(&uri));
    let job = rig.catalog.begin_favorite_scan().unwrap();
    assert!(rig.catalog.finish_favorite_scan(job.run(), Some(&uri)));
    let path = rig.data_dir().join("recent.tsv");
    let original = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"corrupt\n").unwrap();
    assert!(rig.catalog.clear_recent().is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"corrupt\n");
    assert_eq!(rig.catalog.items()[0].name, "History only");
    rig.catalog.set_filter(MediaFilter::All, None);
    std::fs::write(&path, original).unwrap();
    let mut peer = super::open_catalog(&rig.locations_file(), &rig.data_dir());
    peer.clear_recent().unwrap();
    rig.catalog.observe_recent_clear();
    assert_eq!(
        rig.catalog.play_source_view(Some(&uri)).unwrap().1[0].name,
        "a.mp4"
    );
    rig.catalog
        .set_filter(MediaFilter::FavoritesOnly, Some(&uri));
    assert_eq!(rig.catalog.items()[0].name, "a.mp4");
}

#[test]
fn queue_return_resolves_history_at_resume_without_changing_the_user_title() {
    for favorite in [false, true] {
        let mut rig = CatalogRig::new("favorite-history-return");
        let anchor = MediaUri::HttpUrl("https://example.invalid/anchor.mp4".into());
        let cut_in = MediaUri::HttpUrl("https://example.invalid/insert.mp4".into());
        rig.catalog
            .record_media_opened(Some(anchor.clone()), true, Some("History only"));
        if favorite {
            assert!(
                rig.catalog
                    .toggle_favorite(&anchor, &rig.plugins, None, None)
            );
            rig.catalog
                .set_filter(MediaFilter::FavoritesOnly, Some(&anchor));
            let job = rig.catalog.begin_favorite_scan().unwrap();
            assert!(rig.catalog.finish_favorite_scan(job.run(), Some(&anchor)));
        }
        assert!(rig.catalog.push_queue_item(QueueItem::new(
            cut_in.clone(),
            "User title",
            Kind::Video
        )));
        assert!(
            matches!(confirmed_queue_step(&mut rig, &anchor, NEXT), StepAction::OpenMediaUri {uri, ..} if uri == cut_in)
        );
        rig.catalog.clear_recent().unwrap();
        assert_eq!(rig.catalog.queue().items()[0].title, "User title");
        assert_eq!(rig.catalog.queue_return_anchor(), Some(&anchor));
        let previous = rig.step(Some(&cut_in), StepOptions { delta: -1, ..NEXT });
        if favorite {
            assert!(
                matches!(previous, StepAction::OpenCatalogItem(item) if item.uri == anchor && item.name == "anchor.mp4")
            );
        } else {
            assert!(
                matches!(previous, StepAction::OpenMediaUri { uri, title: None, .. } if uri == anchor)
            );
        }
    }
}

#[test]
fn capture_sort_source_switch_bookmark_local_browse_close_and_queue_return_guards() {
    let mut rig = CatalogRig::new("capture-sort-and-queue-return");
    let media_dir = rig.dir.0.join("photos");
    std::fs::create_dir_all(&media_dir).unwrap();
    let p1 = media_dir.join("p1.jpg");
    let p2 = media_dir.join("p2.jpg");
    std::fs::write(&p1, b"jpg1").unwrap();
    std::fs::write(&p2, b"jpg2").unwrap();
    let u1 = MediaUri::Local(p1.clone());

    let scan = library::scan_local_or_share(&media_dir);
    rig.show_directory(
        media_dir.clone(),
        scan.entries,
        Some(&u1),
        Some(p1.as_path()),
    );

    // 1. CaptureSort started on Local must NOT stay wedged in `Running` if the source switches
    //    to a plugin source before completion arrives and then switches back to Local.
    rig.catalog.set_sort(
        SortBy::DateTaken,
        SortOrder::Asc,
        &rig.plugins,
        Some(&u1),
        Some(p1.as_path()),
    );
    let job1 = rig
        .catalog
        .begin_capture_sort()
        .expect("capture sort starts");
    assert!(rig.catalog.begin_capture_sort().is_none());
    // A second window can start its first sort on the very same folder.
    // Its empty result must not mark this window's request as complete.
    let mut peer = super::open_catalog(&rig.locations_file(), &rig.data_dir());
    peer.install_local_directory(rig.catalog.local_dir().clone());
    peer.set_sort(SortBy::DateTaken, SortOrder::Asc, &rig.plugins, None, None);
    let foreign = peer.begin_capture_sort().unwrap().run();
    assert!(!rig.catalog.finish_capture_sort(foreign, Some(&u1)));
    assert!(matches!(
        rig.catalog.jobs.capture_sort,
        crate::catalog::taken::CaptureSort::Running(_)
    ));
    let fake_plugin_source = || {
        crate::ActiveSource::Plugin(Box::new(crate::PluginSourceView {
            plugin_id: "demo.nas".into(),
            plugin_name: "NAS".into(),
            source_id: "nas".into(),
            source_name: "NAS".into(),
            supports_search: false,
            auth_command_id: None,
            folder_id: None,
            parent_id: None,
            title: "NAS".into(),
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
    rig.catalog.active_source = fake_plugin_source();
    let completed1 = job1.run();
    assert!(!rig.catalog.finish_capture_sort(completed1, Some(&u1)));
    let _ = rig
        .catalog
        .browse_local_source(&mut rig.plugins, Some(&u1), Some(p1.as_path()));
    let job2 = rig
        .catalog
        .begin_capture_sort()
        .expect("capture sort must not stay wedged in Running after source switch");
    // Un-EXIF'd synthetic JPEGs return `false` (no permutation applied) and transition to `Done`.
    assert!(!rig.catalog.finish_capture_sort(job2.run(), Some(&u1)));

    // 2. `prepare_open_bookmark(Local)` closes active plugin browse state.
    rig.catalog.active_source = fake_plugin_source();
    let local_bm = rig
        .catalog
        .pin_bookmark("Photos".into(), MediaUri::Local(media_dir.clone()), None)
        .unwrap();
    let (action, _) = rig
        .catalog
        .prepare_open_bookmark(&mut rig.plugins, &local_bm);
    assert_eq!(action, crate::BookmarkAction::OpenLocal(media_dir.clone()));
    assert!(rig.catalog.active_source().is_local());
    assert!(rig.plugins.active_browse_view().is_none());

    // 3. `remove_queue_at` / `remove_queue_uri` emptying queue clears `queue_return` & `queue_played`;
    //    `can_step_media(1)` validates `current` membership and return-source capacity.
    let solo_dir = rig.dir.0.join("solo");
    std::fs::create_dir_all(&solo_dir).unwrap();
    let solo_file = solo_dir.join("only.mp4");
    std::fs::write(&solo_file, b"mp4").unwrap();
    let solo_uri = MediaUri::Local(solo_file.clone());
    let solo_scan = library::scan_local_or_share(&solo_dir);
    rig.show_directory(
        solo_dir,
        solo_scan.entries,
        Some(&solo_uri),
        Some(solo_file.as_path()),
    );
    let q_item = MediaUri::HttpUrl("https://example.com/cutin.mp4".into());
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(q_item.clone(), "CutIn", Kind::Video,))
    );
    rig.catalog.begin_queue_cut_in(&rig.plugins, &solo_uri);
    rig.catalog
        .record_media_opened(Some(q_item.clone()), false, None);
    assert_eq!(rig.catalog.queue_return_anchor(), Some(&solo_uri));
    // Manual Next wraps back to the solo folder's anchor after the cut-in.
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&q_item), 1, false)
    );
    // Stepping back to the anchor is still possible.
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&q_item), -1, false)
    );
    assert!(matches!(
        rig.step(Some(&q_item), WRAP_NEXT),
        StepAction::OpenCatalogItem(item) if item.uri == solo_uri
    ));
    // Emptying queue via `remove_queue_at` clears `queue_return` and `queue_played`.
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(q_item.clone(), "CutIn", Kind::Video))
    );
    rig.catalog.begin_queue_cut_in(&rig.plugins, &solo_uri);
    assert!(rig.catalog.remove_queue_at(0).is_some());
    assert!(rig.catalog.queue_return_anchor().is_none());
    assert!(rig.catalog.queue_played().is_empty());
    assert!(
        !rig.catalog
            .can_step_media(&rig.plugins, Some(&solo_uri), 1, false)
    );

    // Emptying queue via `remove_queue_uri` also clears `queue_return` and `queue_played`.
    let scan = library::scan_local_or_share(&media_dir);
    rig.show_directory(media_dir, scan.entries, Some(&u1), Some(p1.as_path()));
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(q_item.clone(), "CutIn", Kind::Video,))
    );
    rig.catalog.begin_queue_cut_in(&rig.plugins, &u1);
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&q_item), 1, false)
    );
    assert!(rig.catalog.remove_queue_uri(&q_item));
    assert!(rig.catalog.queue_return_anchor().is_none());
    assert!(rig.catalog.queue_played().is_empty());
}

#[test]
fn replace_checked_preserves_live_and_disk_state_on_stale_private_or_corrupt_input() {
    use crate::catalog::QueueReplaceError;
    use crate::sidebar_pages::{PlaylistView, PlaylistVirtualRow};

    let mut rig = CatalogRig::new("queue-atomic");
    let path = rig.data_dir().join("queue.json");
    let item = |name: &str| QueueItem::new(MediaUri::Local(PathBuf::from(name)), name, Kind::Audio);
    let rev = rig.catalog.queue().revision();
    assert_eq!(
        rig.catalog
            .replace_queue_checked(rev, vec![item("a"), item("b"), item("a")]),
        Ok(2)
    );
    let original = std::fs::read(&path).unwrap();
    let key = PlaylistView::new(&rig.catalog, &rig.plugins, None)
        .row_key(PlaylistVirtualRow::Queue { queue_index: 0 })
        .unwrap();
    let current = rig.catalog.queue().revision();
    assert_eq!(
        rig.catalog.replace_queue_checked(rev, vec![item("late")]),
        Err(QueueReplaceError::Stale)
    );
    assert_eq!(
        rig.catalog.replace_queue_checked(current, vec![]),
        Err(QueueReplaceError::Empty)
    );
    let private = QueueItem::new(
        MediaUri::HttpUrl("https://example.com/song?token=x".into()),
        "secret",
        Kind::Audio,
    );
    assert!(matches!(
        rig.catalog
            .replace_queue_checked(current, vec![item("new"), private]),
        Err(QueueReplaceError::Store(_))
    ));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(PlaylistView::new(&rig.catalog, &rig.plugins, None).matches_row(&key));
    rig.catalog.sync_queue_privacy(true);
    assert_eq!(
        rig.catalog
            .replace_queue_checked(rig.catalog.queue().revision(), vec![item("private")]),
        Ok(1)
    );
    rig.catalog.sync_queue_privacy(false);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(!PlaylistView::new(&rig.catalog, &rig.plugins, None).matches_row(&key));
    std::fs::write(&path, b"{bad").unwrap();
    let before = rig.catalog.queue().revision();
    assert!(matches!(
        rig.catalog.replace_queue_checked(before, vec![item("c")]),
        Err(QueueReplaceError::Store(_))
    ));
    assert_eq!(rig.catalog.queue().revision(), before);
    assert_eq!(rig.catalog.queue().items(), &[item("a"), item("b")]);
    assert_eq!(std::fs::read(&path).unwrap(), b"{bad");
}

#[test]
fn displayed_shuffle_slots_are_read_only_and_survive_cut_in_and_previous() {
    use crate::sidebar_pages::{PlaylistView, PlaylistVirtualRow};
    use iris_core::settings::OnEof;
    let mut rig = CatalogRig::new("queue-shuffle-projection");
    let dir = rig.dir.0.join("series");
    std::fs::create_dir_all(&dir).unwrap();
    for n in 1..=6 {
        std::fs::write(dir.join(format!("{n}.mp4")), b"fixture").unwrap();
    }
    let scan = library::scan_local_or_share(&dir);
    let current = MediaUri::Local(dir.join("1.mp4"));
    rig.show_directory(dir, scan.entries, Some(&current), current.as_local_path());
    let order = rig.catalog.play_source_shuffle().order();
    let items = rig.catalog.play_source_view(None).unwrap().1;
    let anchor = items[order[1]].uri.clone();
    let next_source = items[order[2]].uri.clone();
    rig.catalog.select_playlist_source(anchor.clone());
    // The same URI can appear in both lists. Explicit source selection owns the anchor.
    for uri in [
        anchor.clone(),
        MediaUri::Local("x".into()),
        MediaUri::Local("y".into()),
    ] {
        rig.catalog
            .push_queue_item(QueueItem::new(uri, "same", Kind::Audio));
    }
    let next = rig.catalog.queue().get(2).unwrap().clone();
    assert_eq!(
        rig.catalog.insert_queue_next(Some(&anchor), next.clone()),
        0
    );
    assert_eq!(rig.catalog.queue().get(0), Some(&next));
    rig.catalog.set_queue_order(QueueOrder::Shuffle);
    let round = rig.catalog.play_source_shuffle().clone();
    let rev = rig.catalog.queue().revision();
    let mut queue = Vec::new();
    for _ in 0..2 {
        let view =
            PlaylistView::with_mode(&rig.catalog, &rig.plugins, Some(&anchor), OnEof::Shuffle);
        assert!(view.current_queue_index().is_none());
        assert!(view.played_slots().is_empty());
        assert_eq!(
            view.row_key(PlaylistVirtualRow::Source {
                source_index: view.anchor().unwrap() + 1
            })
            .unwrap()
            .uri(),
            &next_source
        );
        queue = (0..view.queue_len())
            .map(|slot| {
                let ix = view.queue_index(slot).unwrap();
                assert_eq!(view.flat_row_index_for_queue(ix, true), Some(3 + slot));
                view.queue_item_by_index(ix).unwrap().uri.clone()
            })
            .collect();
    }
    assert_eq!(rig.catalog.play_source_shuffle(), &round);
    assert_eq!(rig.catalog.queue().revision(), rev);
    let step = |rig: &mut CatalogRig, cur: &MediaUri, delta| match confirmed_queue_step(
        rig,
        cur,
        StepOptions {
            delta,
            wrap: true,
            shuffle: true,
        },
    ) {
        StepAction::OpenMediaUri { uri, .. } => uri,
        StepAction::OpenCatalogItem(item) => item.uri,
        other => panic!("expected navigation, got {other:?}"),
    };
    assert_eq!(step(&mut rig, &anchor, 1), queue[0]);
    assert_eq!(step(&mut rig, &queue[0], 1), queue[1]);
    assert_eq!(step(&mut rig, &queue[1], -1), queue[0]);
    assert_eq!(step(&mut rig, &queue[0], -1), anchor);
    let mut cur = anchor;
    for uri in queue {
        cur = step(&mut rig, &cur, 1);
        assert_eq!(cur, uri);
    }
    assert_eq!(step(&mut rig, &cur, 1), next_source);
    let view = PlaylistView::with_mode(
        &rig.catalog,
        &rig.plugins,
        Some(&next_source),
        OnEof::Shuffle,
    );
    assert_eq!(view.played_slots(), 1..2);
    assert!(view.source_row(1).unwrap().watched);
    assert_eq!(view.source_row(1).unwrap().watched_ratio, Some(1.0));
    assert!(!view.source_row(0).unwrap().watched);
}
