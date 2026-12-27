mod fencing_queue;
mod persistence;

use std::path::PathBuf;
use std::time::Instant;

use iris_api::v2::{
    Capability, HostCommand, Id, Reply, WireU64,
    source::{SourceDescriptor, SourceEntry, SourceFilter, SourcePage},
};
use iris_api::{CommandSpec, SelectOption, SourceEntryKind, StreamVariant};
use iris_core::bookmarks::LocationStore;
use iris_core::catalog::{LocalDirectory, MediaFilter, SidebarMode};
use iris_core::library::{self, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_core::settings::Settings;
use iris_core::store::Store;
use iris_core::vault::CredentialVault;
use iris_plugin_host::{PluginHost, PluginStatus};

use super::{CatalogController, CatalogCounts, DirRow, StepOptions};
use crate::plugins::{
    ActiveSource, PluginBatchOutcome, PluginContext, PluginController, SourceBrowseParams,
};
use crate::test_support::{FakePlayer, TempDir, build_routed_wat, package_zip, wait_until};

pub(super) struct CatalogRig {
    dir: TempDir,
    catalog: CatalogController,
    plugins: PluginController,
    player: FakePlayer,
    settings: Settings,
}

impl CatalogRig {
    fn new(label: &str) -> Self {
        let dir = TempDir::new(label);
        let data_dir = dir.0.join("app-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let host = PluginHost::open_in(&data_dir, CredentialVault::in_memory(), &[], false)
            .expect("open test PluginHost");
        let now = Instant::now();
        let (plugins, _wake_rx) = PluginController::open_window(host, &[], "graphite", now);
        let locations = LocationStore::load_from(&data_dir.join("locations.json"));
        let store = Store::load_from_dir(&data_dir);
        let catalog = CatalogController::with_stores(
            locations,
            store,
            SidebarMode::Browse,
            SortBy::Name,
            SortOrder::Asc,
        );
        Self {
            dir,
            catalog,
            plugins,
            player: FakePlayer::default(),
            settings: Settings::default(),
        }
    }

    fn new_app_model(label: &str) -> (TempDir, PathBuf, PathBuf, crate::AppModel<FakePlayer>) {
        let dir = TempDir::new(label);
        let data_dir = dir.0.join("app-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let locations_file = data_dir.join("locations.json");
        let host = PluginHost::open_in(&data_dir, CredentialVault::in_memory(), &[], false)
            .expect("open test PluginHost");
        let now = Instant::now();
        let (plugins, _wake_rx) = PluginController::open_window(host, &[], "graphite", now);
        let locations = LocationStore::load_from(&locations_file);
        let store = Store::load_from_dir(&data_dir);
        let catalog = CatalogController::with_stores(
            locations,
            store,
            SidebarMode::Browse,
            SortBy::Name,
            SortOrder::Asc,
        );
        let app = crate::AppModel::from_parts(
            crate::playback::PlaybackOrchestrator::new(FakePlayer::default(), now),
            catalog,
            plugins,
            crate::workbench::StartupWorkbench::from_paths(
                data_dir.join("settings.conf"),
                data_dir.join("keymap.json"),
            )
            .workbench,
        );
        (dir, data_dir, locations_file, app)
    }

    fn data_dir(&self) -> PathBuf {
        self.dir.0.join("app-data")
    }

    fn locations_file(&self) -> PathBuf {
        self.data_dir().join("locations.json")
    }

    fn poll(&mut self, now: Instant) -> PluginBatchOutcome {
        let plugins = &mut self.plugins;
        let player = &mut self.player;
        let settings = &self.settings;
        let out = self.catalog.with_plugin_parts(|store, active_source| {
            plugins.poll(
                PluginContext {
                    player,
                    store,
                    settings,
                    active_source,
                    ownership: None,
                },
                now,
            )
        });
        let cur_uri = self.player.uri.clone();
        let cur_local = self.player.local_path.clone();
        self.catalog.apply_plugin_domain_changes(
            out.domain,
            &self.plugins,
            cur_uri.as_ref(),
            cur_local.as_deref(),
        );
        out
    }

    fn install_plugin(
        &mut self,
        id: &str,
        perms: &[Capability],
        commands: &[CommandSpec],
        wat_src: &str,
    ) {
        let bytes = package_zip(id, perms, commands, &[], None, wat_src);
        let pkg_path = self.dir.0.join(format!("{id}.irisplugin"));
        std::fs::write(&pkg_path, bytes).unwrap();
        let _ = self.plugins.review_package_path(pkg_path);
        wait_until("review summary ready", || {
            let _ = self.poll(Instant::now());
            self.plugins.review_summary().is_some()
        });
        let _ = self.plugins.approve_host_consent();
        wait_until("plugin installed", || {
            let _ = self.poll(Instant::now());
            !self.plugins.has_host_consent()
                && self.plugins.list().iter().any(|p| {
                    p.id == id && matches!(p.status, PluginStatus::Dormant | PluginStatus::Ready)
                })
        });
        if !self.plugins.window().is_ready(id) {
            let _ = self
                .plugins
                .activate_plugin(id, &self.player, self.catalog.store());
        }
        wait_until("plugin ready", || {
            let ready = self.plugins.window().is_ready(id);
            let _ = self.poll(Instant::now());
            ready
                && !self.plugins.has_host_consent()
                && self
                    .plugins
                    .list()
                    .iter()
                    .any(|p| p.id == id && p.status == PluginStatus::Ready)
        });
    }

    fn wait_for_source(&mut self, plugin_id: &str, source_id: &str) {
        wait_until("media source registered", || {
            let _ = self.poll(Instant::now());
            self.plugins
                .window()
                .media_sources()
                .iter()
                .any(|(pid, _, desc)| *pid == plugin_id && desc.id == source_id)
        });
    }
}

impl Drop for CatalogRig {
    fn drop(&mut self) {
        self.plugins.shutdown();
    }
}

pub(super) fn page_json_with_req_echo(page: &SourcePage) -> String {
    serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ProvideSourcePage {
            request_id: Id(999_999_991),
            page: Box::new(page.clone()),
        }],
    })
    .unwrap()
    .replace("999999991", "{{REQ}}")
}

#[test]
fn filmstrip_decodes_every_visible_thumbnail_even_at_the_edges() {
    use iris_core::library::{Entry, Kind};

    let mut rig = CatalogRig::new("filmstrip-edges");
    let folder = rig.dir.0.join("Photos");
    let entries = (0..27)
        .map(|i| {
            let name = format!("image-{i:02}.jpg");
            Entry {
                path: folder.join(&name),
                name,
                kind: Kind::Photo,
                size: 1,
                modified_secs: 0,
            }
        })
        .collect();
    rig.catalog.set_local_directory(
        LocalDirectory {
            folder: Some(folder),
            entries,
            subfolders: vec![],
        },
        &rig.plugins,
        None,
        None,
    );
    for pos in 0usize..27 {
        let current = rig.catalog.photo_uris()[pos].clone();
        rig.catalog.sync_current_selection(Some(&current));
        let photos = rig.catalog.photo_uris();
        let work = rig.catalog.prioritized_filmstrip_window(Some(pos), true);
        assert_eq!(work.len(), 13);
        assert_eq!(work[0], photos[pos]);
        let start = pos.saturating_sub(6).min(photos.len() - 13);
        assert!(photos[start..start + 13].iter().all(|p| work.contains(p)));
        if pos > 0 && pos + 1 < photos.len() {
            assert_eq!(work[1], photos[pos + 1]);
            assert_eq!(work[2], photos[pos - 1]);
        }
    }
}

#[test]
fn photo_navigation_follows_filtered_order_and_leaves_queue_cut_ins_alone() {
    use crate::catalog::StepAction;
    use iris_core::catalog::QueueItem;
    use iris_core::library::{Entry, Kind};

    let mut rig = CatalogRig::new("photo-navigation");
    let folder = rig.dir.0.join("Mixed");
    let entries = ["a_trip.jpg", "b.mp4", "c.jpg", "d.mp3", "e_trip.png"]
        .into_iter()
        .map(|name| {
            let path = folder.join(name);
            Entry {
                kind: library::kind_of(&path).unwrap(),
                path,
                name: name.to_owned(),
                size: 1,
                modified_secs: 0,
            }
        })
        .collect();
    let a = MediaUri::Local(folder.join("a_trip.jpg"));
    let c = MediaUri::Local(folder.join("c.jpg"));
    let e = MediaUri::Local(folder.join("e_trip.png"));
    rig.catalog.set_local_directory(
        LocalDirectory {
            folder: Some(folder),
            entries,
            subfolders: vec![],
        },
        &rig.plugins,
        Some(&a),
        a.as_local_path(),
    );
    let target = |catalog: &CatalogController, current: &MediaUri, delta| {
        catalog
            .photo_step_target(current, delta)
            .map(|action| match action {
                StepAction::OpenMediaUri { uri, .. } => uri,
                other => panic!("unexpected photo step {other:?}"),
            })
    };
    let movie = MediaUri::Local(rig.dir.0.join("queued.mp4"));
    rig.catalog
        .push_queue_item(QueueItem::new(movie, "Movie", Kind::Video));
    let queued = rig.catalog.queue().clone();
    assert_eq!(target(&rig.catalog, &a, 1), Some(c.clone()));
    // Second key repeat arrives while C is being prepared and A is still displayed.
    assert_eq!(target(&rig.catalog, &c, 1), Some(e.clone()));
    assert_eq!(target(&rig.catalog, &a, -1), Some(e.clone()));
    assert_eq!(target(&rig.catalog, &a, 0), None);
    assert_eq!(rig.catalog.queue(), &queued);
    assert!(rig.catalog.queue_return_anchor().is_none());
    rig.catalog.set_sort(
        SortBy::Name,
        SortOrder::Desc,
        &rig.plugins,
        Some(&a),
        a.as_local_path(),
    );
    assert_eq!(target(&rig.catalog, &a, 1), Some(e.clone()));
    rig.catalog.set_search_query("trip", Some(&a));
    assert_eq!(target(&rig.catalog, &a, -1), Some(e.clone()));
    assert_eq!(target(&rig.catalog, &c, 1), None);
    rig.catalog.set_search_query("a_trip", Some(&a));
    assert_eq!(target(&rig.catalog, &a, 1), None);

    // Explicit queue wins over the browsed folder, skipping non-photos without consuming them.
    rig.catalog
        .push_queue_item(QueueItem::new(a.clone(), "A", Kind::Photo));
    // The same photo is 1 / 1 in the filtered folder and 2 / 2 in the active queue.
    assert_eq!(
        rig.catalog.photo_counter_strings(Some(&a), true, true),
        ("2".to_owned(), "2".to_owned())
    );
    assert_eq!(target(&rig.catalog, &a, 1), None);
    rig.catalog
        .push_queue_item(QueueItem::new(c.clone(), "C", Kind::Photo));
    let before = rig.catalog.queue().clone();
    assert_eq!(target(&rig.catalog, &a, -1), Some(c.clone()));
    assert_eq!(target(&rig.catalog, &c, 1), Some(a.clone()));
    assert_eq!(rig.catalog.queue(), &before);
    rig.catalog.sync_queue_privacy(true);
    rig.catalog
        .push_queue_item(QueueItem::new(e.clone(), "Private", Kind::Photo));
    assert_eq!(target(&rig.catalog, &c, 1), Some(e));
    rig.catalog.sync_queue_privacy(false);
    assert_eq!(target(&rig.catalog, &c, 1), Some(a));
    assert_eq!(rig.catalog.queue(), &before);
}

#[test]
fn photo_queue_counters_use_absolute_positions_and_repeated_steps_follow_pending_targets() {
    use crate::catalog::StepAction;
    use iris_core::catalog::QueueItem;
    use iris_core::library::Kind;

    let mut rig = CatalogRig::new("photo-queue-repeat");
    let a = MediaUri::Local(rig.dir.0.join("a.jpg"));
    let b = MediaUri::Local(rig.dir.0.join("b.jpg"));
    let c = MediaUri::Local(rig.dir.0.join("c.jpg"));
    let remote = MediaUri::HttpUrl("https://example.org/remote.jpg".into());
    for (uri, title, kind) in [
        (a.clone(), "A", Kind::Photo),
        (
            MediaUri::Local(rig.dir.0.join("movie.mp4")),
            "Clip",
            Kind::Video,
        ),
        (b.clone(), "B", Kind::Photo),
        (c.clone(), "C", Kind::Photo),
        (remote.clone(), "Remote", Kind::Photo),
    ] {
        assert!(
            rig.catalog
                .push_queue_item(QueueItem::new(uri, title, kind))
        );
    }
    let counter = |catalog: &CatalogController, uri: &MediaUri| {
        catalog.photo_counter_strings(Some(uri), uri.as_local_path().is_some(), true)
    };
    assert_eq!(counter(&rig.catalog, &b), ("3".to_owned(), "5".to_owned()));
    rig.catalog
        .set_filter(MediaFilter::FavoritesOnly, Some(&remote));
    assert_eq!(
        counter(&rig.catalog, &remote),
        ("5".to_owned(), "5".to_owned())
    );

    // A is still displayed. Each key arrives before the previous local open commits.
    let before = rig.catalog.queue().clone();
    let mut pending = a.clone();
    for (dir, expected) in [(1, &b), (1, &c), (-1, &b), (-1, &a), (-1, &remote)] {
        let Some(StepAction::OpenMediaUri { uri, .. }) =
            rig.catalog.photo_step_target(&pending, dir)
        else {
            panic!("missing queued photo after {pending:?}");
        };
        assert_eq!(&uri, expected);
        pending = uri;
    }
    assert_eq!(rig.catalog.queue(), &before);
    assert!(rig.catalog.remove_queue_uri(&b));
    assert_eq!(counter(&rig.catalog, &b), ("—".to_owned(), "4".to_owned()));
    assert!(
        matches!(rig.catalog.photo_step_target(&b, 1), Some(StepAction::OpenMediaUri { uri, .. }) if uri == c)
    );
    assert!(
        matches!(rig.catalog.photo_step_target(&b, -1), Some(StepAction::OpenMediaUri { uri, .. }) if uri == a)
    );
}

#[test]
fn local_directory_browsing_sorting_filtering_filmstrip_and_cached_parent_scan() {
    let mut rig = CatalogRig::new("catalog-local-browse");
    let media_root = rig.dir.0.join("Library").join("SummerTrip");
    std::fs::create_dir_all(media_root.join("SubB")).unwrap();
    std::fs::create_dir_all(media_root.join("SubA")).unwrap();

    let clip = media_root.join("b_clip.mp4");
    let song = media_root.join("a_song.mp3");
    let pic_z = media_root.join("z_pic.jpg");
    let pic_m = media_root.join("m_pic.png");
    let pic_y = media_root.join("y_pic.webp");
    std::fs::write(&clip, vec![b'v'; 4096]).unwrap();
    std::fs::write(&song, vec![b'a'; 1024]).unwrap();
    std::fs::write(&pic_z, vec![b'p'; 512]).unwrap();
    std::fs::write(&pic_m, vec![b'p'; 2048]).unwrap();
    std::fs::write(&pic_y, vec![b'p'; 256]).unwrap();

    let mut scan = library::scan_local_or_share(&media_root);
    for entry in &mut scan.entries {
        entry.modified_secs = match entry.name.as_str() {
            "a_song.mp3" => 100,
            "b_clip.mp4" => 500,
            "m_pic.png" => 300,
            "y_pic.webp" => 400,
            "z_pic.jpg" => 200,
            _ => 1,
        };
    }
    let local_dir = LocalDirectory {
        folder: Some(media_root.clone()),
        entries: scan.entries,
        subfolders: scan.subfolders,
    };

    let current_pic_uri = MediaUri::Local(pic_m.clone());
    rig.catalog.set_local_directory(
        local_dir,
        &rig.plugins,
        Some(&current_pic_uri),
        Some(pic_m.as_path()),
    );

    assert_eq!(
        rig.catalog.counts(),
        CatalogCounts {
            video: 1,
            audio: 1,
            photo: 3,
            favorite: 0,
        }
    );
    assert_eq!(rig.catalog.counts().total_media(), 5);
    assert_eq!(rig.catalog.playable_count(), 5);
    assert_eq!(rig.catalog.current_playable_number(), Some(3));
    assert_eq!(rig.catalog.sidebar_header_title(), "SummerTrip");
    assert_eq!(
        rig.catalog
            .photo_counter_strings(Some(&current_pic_uri), true, true),
        ("3".to_owned(), "5".to_owned())
    );

    assert_eq!(
        rig.catalog.rows().first(),
        Some(&DirRow::Up {
            parent_local: media_root.parent().map(PathBuf::from),
            parent_plugin: None,
        })
    );
    let item_names = |c: &CatalogController| -> Vec<String> {
        c.items().iter().map(|i| i.name.clone()).collect()
    };
    assert_eq!(
        item_names(&rig.catalog),
        vec![
            "SubA",
            "SubB",
            "a_song.mp3",
            "b_clip.mp4",
            "m_pic.png",
            "y_pic.webp",
            "z_pic.jpg"
        ]
    );
    assert_eq!(
        rig.catalog.current_row_index(Some(&current_pic_uri)),
        Some(5)
    );

    let pic_m_uri = MediaUri::Local(pic_m.clone());
    let pic_y_uri = MediaUri::Local(pic_y.clone());
    let pic_z_uri = MediaUri::Local(pic_z.clone());
    assert_eq!(
        rig.catalog.photo_uris(),
        &[pic_m_uri.clone(), pic_y_uri.clone(), pic_z_uri.clone()]
    );
    assert_eq!(rig.catalog.filmstrip_index(), 0);
    assert_eq!(
        rig.catalog.prioritized_filmstrip_window(Some(0), true),
        vec![pic_m_uri.clone(), pic_y_uri.clone(), pic_z_uri.clone()]
    );
    assert!(
        rig.catalog
            .prioritized_filmstrip_window(None, true)
            .is_empty()
    );
    assert!(
        rig.catalog
            .prioritized_filmstrip_window(Some(0), false)
            .is_empty()
    );

    // Local photo folders add capture time to the six ordinary sort modes.
    let s1 = rig
        .catalog
        .cycle_sort(&rig.plugins, Some(&current_pic_uri), Some(&pic_m));
    assert_eq!(s1, Some((SortBy::Name, SortOrder::Desc)));
    assert_eq!(
        &item_names(&rig.catalog)[..3],
        &["SubB", "SubA", "z_pic.jpg"]
    );

    let s2 = rig
        .catalog
        .cycle_sort(&rig.plugins, Some(&current_pic_uri), Some(&pic_m));
    assert_eq!(s2, Some((SortBy::Modified, SortOrder::Desc)));
    assert_eq!(item_names(&rig.catalog)[2], "b_clip.mp4");

    let s3 = rig
        .catalog
        .cycle_sort(&rig.plugins, Some(&current_pic_uri), Some(&pic_m));
    assert_eq!(s3, Some((SortBy::Modified, SortOrder::Asc)));
    assert_eq!(item_names(&rig.catalog)[2], "a_song.mp3");

    let s4 = rig
        .catalog
        .cycle_sort(&rig.plugins, Some(&current_pic_uri), Some(&pic_m));
    assert_eq!(s4, Some((SortBy::Size, SortOrder::Desc)));
    assert_eq!(item_names(&rig.catalog)[2], "b_clip.mp4");

    let s5 = rig
        .catalog
        .cycle_sort(&rig.plugins, Some(&current_pic_uri), Some(&pic_m));
    assert_eq!(s5, Some((SortBy::Size, SortOrder::Asc)));
    assert_eq!(item_names(&rig.catalog)[2], "y_pic.webp");

    let s6 = rig
        .catalog
        .cycle_sort(&rig.plugins, Some(&current_pic_uri), Some(&pic_m));
    assert_eq!(s6, Some((SortBy::DateTaken, SortOrder::Desc)));
    let job = rig.catalog.begin_capture_sort().unwrap();
    assert!(
        !rig.catalog
            .finish_capture_sort(job.run(), Some(&current_pic_uri))
    );
    assert!(rig.catalog.begin_capture_sort().is_none());
    assert_eq!(
        &item_names(&rig.catalog)[..3],
        &["SubA", "SubB", "a_song.mp3"]
    );
    assert_eq!(
        rig.catalog
            .cycle_sort(&rig.plugins, Some(&current_pic_uri), Some(&pic_m)),
        Some((SortBy::DateTaken, SortOrder::Asc))
    );
    assert_eq!(
        rig.catalog
            .cycle_sort(&rig.plugins, Some(&current_pic_uri), Some(&pic_m)),
        Some((SortBy::Name, SortOrder::Asc))
    );

    rig.catalog
        .set_filter(MediaFilter::Photo, Some(&current_pic_uri));
    assert!(matches!(
        rig.catalog.rows().first(),
        Some(DirRow::Up { .. })
    ));
    assert_eq!(
        item_names(&rig.catalog),
        vec!["SubA", "SubB", "m_pic.png", "y_pic.webp", "z_pic.jpg"]
    );
    assert_eq!(rig.catalog.playable_count(), 3);
    assert_eq!(rig.catalog.current_playable_number(), Some(1));

    rig.catalog
        .set_filter(MediaFilter::All, Some(&current_pic_uri));
    rig.catalog.set_search_query("clip", Some(&current_pic_uri));
    assert_eq!(item_names(&rig.catalog), vec!["b_clip.mp4"]);
    assert_eq!(rig.catalog.current_playable_number(), None);
    assert!(rig.catalog.photo_uris().is_empty());

    // Filtering photos updates filmstrip photo_uris and filmstrip_index to match filtered items.
    rig.catalog
        .set_search_query("pic", Some(&MediaUri::Local(pic_z.clone())));
    assert_eq!(
        rig.catalog.photo_uris(),
        &[pic_m_uri.clone(), pic_y_uri.clone(), pic_z_uri.clone()]
    );
    assert_eq!(rig.catalog.filmstrip_index(), 2);
    rig.catalog
        .set_search_query("z_pic", Some(&MediaUri::Local(pic_z.clone())));
    assert_eq!(rig.catalog.photo_uris(), std::slice::from_ref(&pic_z_uri));
    assert_eq!(rig.catalog.filmstrip_index(), 0);

    rig.catalog.clear_search_query(Some(&current_pic_uri));
    assert!(matches!(
        rig.catalog.rows().first(),
        Some(DirRow::Up { .. })
    ));
    assert_eq!(rig.catalog.current_playable_number(), Some(3));
    assert_eq!(rig.catalog.photo_uris(), &[pic_m_uri, pic_y_uri, pic_z_uri]);
    assert_eq!(rig.catalog.filmstrip_index(), 0);

    let cached = rig
        .catalog
        .cached_parent_scan(&clip)
        .expect("sibling reuses cached scan");
    assert_eq!(cached.folder(), Some(media_root.as_path()));
    assert_eq!(cached.entries().len(), 5);
    assert!(std::sync::Arc::ptr_eq(&cached, &rig.catalog.local_dir));
    let ticket = rig.catalog.begin_local_directory_refresh().unwrap();
    assert!(rig.catalog.finish_local_directory_refresh(
        &ticket,
        crate::catalog::LocalRefreshOutcome::Local(library::ScanResult::default()),
        false,
        &rig.plugins,
        None,
        None,
    ));
    let refreshed = rig.catalog.cached_parent_scan(&clip).unwrap();
    assert!(!std::sync::Arc::ptr_eq(&cached, &refreshed));
    assert!(refreshed.entries().is_empty());
    assert_eq!(cached.entries().len(), 5);
    assert!(
        rig.catalog
            .cached_parent_scan(&media_root.join("SubA").join("other.mp4"))
            .is_none()
    );
}

fn open_cloud_root(label: &str) -> CatalogRig {
    let mut rig = CatalogRig::new(label);
    let local_folder = rig.dir.0.join("LocalVideos");
    std::fs::create_dir_all(&local_folder).unwrap();
    let local_file = local_folder.join("local_ep.mkv");
    std::fs::write(&local_file, b"local").unwrap();
    let scan = library::scan_local_or_share(&local_folder);
    rig.catalog.set_local_directory(
        LocalDirectory {
            folder: Some(local_folder.clone()),
            entries: scan.entries,
            subfolders: scan.subfolders,
        },
        &rig.plugins,
        None,
        None,
    );

    let init_sources = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetSources {
            sources: vec![SourceDescriptor {
                id: "drive".into(),
                name: "Cloud Drive".into(),
                subtitle: Some("dav.example".into()),
                badge: Some("CloudBadge".into()),
                icon: Some("cloud".into()),
                supports_search: true,
                requires_auth: false,
                auth_command_id: None,
                configurable: false,
                removable: true,
            }],
        }],
    })
    .unwrap();

    let search_page = page_json_with_req_echo(&SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: "drive".into(),
        folder_id: None,
        parent_id: None,
        title: "Search: eva".into(),
        entries: vec![SourceEntry {
            playback_id: None,
            details: None,
            id: "eva01".into(),
            name: "EVA Episode 01".into(),
            kind: SourceEntryKind::Video,
            size: Some(WireU64(1_000)),
            modified_secs: None,
            duration: Some(1440.0),
            subtitle: None,
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        }],
        next_page: None,
        filters: Vec::new(),
        authenticated: true,
        auth_hint: None,
        breadcrumbs: Vec::new(),
    });

    let filtered_page = page_json_with_req_echo(&SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: "drive".into(),
        folder_id: None,
        parent_id: None,
        title: "Movies Only".into(),
        entries: vec![SourceEntry {
            playback_id: None,
            details: None,
            id: "mov1".into(),
            name: "Feature Film".into(),
            kind: SourceEntryKind::Video,
            size: None,
            modified_secs: None,
            duration: Some(7200.0),
            subtitle: None,
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        }],
        next_page: None,
        filters: vec![SourceFilter {
            id: "genre".into(),
            label: "类型".into(),
            selected: Some("movie".into()),
            options: vec![SelectOption {
                value: "movie".into(),
                label: "电影".into(),
            }],
            required: false,
        }],
        authenticated: true,
        auth_hint: None,
        breadcrumbs: Vec::new(),
    });

    let sub_page = page_json_with_req_echo(&SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: "drive".into(),
        folder_id: Some("sub1".into()),
        parent_id: Some("root".into()),
        title: "Season 1".into(),
        entries: vec![SourceEntry {
            playback_id: None,
            details: None,
            id: "s1e1".into(),
            name: "S01E01.mkv".into(),
            kind: SourceEntryKind::Video,
            size: None,
            modified_secs: None,
            duration: Some(1200.0),
            subtitle: None,
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        }],
        next_page: None,
        filters: Vec::new(),
        authenticated: true,
        auth_hint: None,
        breadcrumbs: Vec::new(),
    });

    let page_two = page_json_with_req_echo(&SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: "drive".into(),
        folder_id: None,
        parent_id: None,
        title: "Cloud Root".into(),
        entries: vec![SourceEntry {
            playback_id: None,
            details: None,
            id: "vid2".into(),
            name: "Zebra Ep 2.mp4".into(),
            kind: SourceEntryKind::Video,
            size: Some(WireU64(2_000)),
            modified_secs: Some(WireU64(200)),
            duration: Some(600.0),
            subtitle: None,
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        }],
        next_page: Some("token_p3".into()),
        filters: Vec::new(),
        authenticated: true,
        auth_hint: None,
        breadcrumbs: Vec::new(),
    });
    let page_three = page_json_with_req_echo(&SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: "drive".into(),
        folder_id: None,
        parent_id: None,
        title: "Cloud Root".into(),
        entries: vec![SourceEntry {
            playback_id: None,
            details: None,
            id: "vid3".into(),
            name: "Middle Ep 3.mp4".into(),
            kind: SourceEntryKind::Video,
            size: Some(WireU64(3_000)),
            modified_secs: Some(WireU64(300)),
            duration: Some(620.0),
            subtitle: None,
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        }],
        next_page: Some("token_p4".into()),
        filters: Vec::new(),
        authenticated: true,
        auth_hint: None,
        breadcrumbs: Vec::new(),
    });
    let page_four = page_json_with_req_echo(&SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: "drive".into(),
        folder_id: None,
        parent_id: None,
        title: "Cloud Root".into(),
        entries: vec![SourceEntry {
            playback_id: None,
            details: None,
            id: "vid4".into(),
            name: "Alpha Ep 4.mp4".into(),
            kind: SourceEntryKind::Video,
            size: Some(WireU64(1_000)),
            modified_secs: Some(WireU64(400)),
            duration: Some(640.0),
            subtitle: None,
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        }],
        next_page: None,
        filters: Vec::new(),
        authenticated: true,
        auth_hint: None,
        breadcrumbs: Vec::new(),
    });

    let page_one = page_json_with_req_echo(&SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: "drive".into(),
        folder_id: None,
        parent_id: None,
        title: "Cloud Root".into(),
        entries: vec![
            SourceEntry {
                playback_id: None,
                details: None,
                id: "sub1".into(),
                name: "Season 1".into(),
                kind: SourceEntryKind::Folder,
                size: None,
                modified_secs: None,
                duration: None,
                subtitle: Some("1 item".into()),
                variants: Vec::new(),
                thumbnail: None,
                badge: None,
                description: None,
                watched_ratio: None,
                actions: Vec::new(),
                playable_folder: false,
            },
            SourceEntry {
                playback_id: None,
                details: None,
                id: "vid1".into(),
                name: "🚀 Launch Video.mp4".into(),
                kind: SourceEntryKind::Video,
                size: Some(WireU64(4_000)),
                modified_secs: Some(WireU64(100)),
                duration: Some(300.0),
                subtitle: None,
                variants: vec![StreamVariant {
                    id: "1080p".into(),
                    label: "1080P".into(),
                }],
                thumbnail: None,
                badge: None,
                description: None,
                watched_ratio: None,
                actions: Vec::new(),
                playable_folder: false,
            },
        ],
        next_page: Some("token_p2".into()),
        filters: vec![SourceFilter {
            id: "genre".into(),
            label: "类型".into(),
            selected: None,
            options: vec![SelectOption {
                value: "movie".into(),
                label: "电影".into(),
            }],
            required: false,
        }],
        authenticated: true,
        auth_hint: None,
        breadcrumbs: Vec::new(),
    });

    let wat = build_routed_wat(
        &[
            (b"w_opened", &init_sources),
            (b"\"eva 4k\"", &search_page),
            (b"\"movie\"}", &filtered_page),
            (b":\"sub1\",", &sub_page),
            (b"token_p4", &page_four),
            (b"token_p3", &page_three),
            (b"token_p2", &page_two),
            (b"ce_brows", &page_one),
        ],
        r#"{"ok":[]}"#,
    );
    rig.install_plugin("demo.cloud", &[Capability::MediaSource], &[], &wat);
    rig.wait_for_source("demo.cloud", "drive");

    rig.catalog.set_sidebar_mode(SidebarMode::Browse);
    let (started, _) = rig.catalog.browse_plugin_source(
        &mut rig.plugins,
        SourceBrowseParams {
            plugin_id: "demo.cloud",
            source_id: "drive",
            folder_id: None,
            page: None,
            query: None,
        },
        Instant::now(),
    );
    assert!(started);
    assert_eq!(rig.catalog.sidebar_mode(), SidebarMode::Browse);

    wait_until("page 1 loaded", || {
        let _ = rig.poll(Instant::now());
        matches!(
            rig.catalog.active_source(),
            ActiveSource::Plugin(ps) if !ps.loading && ps.next_page.as_deref() == Some("token_p2")
        )
    });
    assert_eq!(rig.catalog.sidebar_header_title(), "Cloud Root");
    assert!(matches!(
        rig.catalog.rows().last(),
        Some(DirRow::LoadMore { next_page, .. }) if next_page == "token_p2"
    ));
    rig
}

#[test]
fn photo_queue_filter_does_not_hide_plugin_entries_or_navigation() {
    use crate::catalog::{PhotoColorFilter, PhotoFilter, PhotoRatingFilter, StepAction};
    use iris_core::catalog::QueueItem;
    use iris_core::library::Kind;
    use iris_core::store::ColorLabel;

    let mut rig = open_cloud_root("catalog-photo-queue-browse");
    let [a, b] = ["a.jpg", "b.jpg"].map(|name| MediaUri::Local(rig.dir.0.join(name)));
    for uri in [&a, &b] {
        assert!(
            rig.catalog
                .push_queue_item(QueueItem::new(uri.clone(), "Photo", Kind::Photo))
        );
    }
    rig.player.uri = Some(a.clone());
    rig.player.local_path = a.as_local_path().map(ToOwned::to_owned);
    let original = rig.catalog.rows().to_vec();
    assert!(matches!(
        original.as_slice(),
        [DirRow::Item(folder), DirRow::Item(media), DirRow::LoadMore { .. }]
            if folder.is_folder() && media.media_kind() == Some(Kind::Video)
    ));
    let unrated = PhotoFilter {
        rating: PhotoRatingFilter::Unrated,
        ..Default::default()
    };
    rig.catalog.set_photo_filter(unrated, Some(&a));
    assert_eq!(rig.catalog.rows(), original);
    assert!(matches!(
        rig.catalog.photo_step_target(&a, 1),
        Some(StepAction::OpenMediaUri { uri, .. }) if uri == b
    ));

    rig.catalog.set_filter(MediaFilter::Video, Some(&a));
    assert_eq!(rig.catalog.photo_filter(), unrated);
    let red = PhotoFilter {
        color: PhotoColorFilter::Label(ColorLabel::Red),
        ..unrated
    };
    rig.catalog.set_photo_filter(red, Some(&a));
    assert_eq!(rig.catalog.filter(), MediaFilter::Video);
    assert_eq!(rig.catalog.playable_count(), 1);
    assert!(rig.catalog.photo_step_target(&a, 1).is_none());
    rig.catalog.set_filter(MediaFilter::All, Some(&a));
    assert_eq!(rig.catalog.rows(), original);

    let (started, _) = rig.catalog.browse_plugin_source(
        &mut rig.plugins,
        SourceBrowseParams {
            plugin_id: "demo.cloud",
            source_id: "drive",
            folder_id: Some("sub1".into()),
            page: None,
            query: None,
        },
        Instant::now(),
    );
    assert!(started);
    wait_until("subfolder loaded while culling the queue", || {
        let _ = rig.poll(Instant::now());
        matches!(
            rig.catalog.active_source(),
            ActiveSource::Plugin(ps) if !ps.loading && ps.folder_id.as_deref() == Some("sub1")
        )
    });
    assert!(matches!(
        rig.catalog.rows(),
        [DirRow::Up { parent_plugin: Some(_), .. }, DirRow::Item(item)] if item.name == "S01E01.mkv"
    ));
    assert_eq!(rig.catalog.photo_filter(), red);
    assert_eq!(rig.catalog.matching_queue_photos(), 0);

    rig.catalog.set_filter(MediaFilter::Video, Some(&a));
    rig.catalog
        .browse_local_source(&mut rig.plugins, Some(&a), a.as_local_path());
    assert_eq!(rig.catalog.items().len(), 1);
    assert_eq!(rig.catalog.items()[0].name, "local_ep.mkv");
    assert_eq!(rig.catalog.matching_queue_photos(), 0);
}

#[test]
fn plugin_page_timeout_is_a_pagination_update_only_for_the_matching_request() {
    let mut rig = open_cloud_root("catalog-page-timeout");
    let (started, out) = rig.catalog.browse_plugin_source(
        &mut rig.plugins,
        SourceBrowseParams {
            plugin_id: "demo.cloud",
            source_id: "drive",
            folder_id: None,
            page: Some("token_p2".into()),
            query: None,
        },
        Instant::now(),
    );
    assert!(started);
    let [crate::PluginSideEffect::ScheduleBrowseTimeout { request_id, .. }] =
        out.effects.as_slice()
    else {
        panic!("expected a page timeout");
    };
    let mut timeout = || {
        rig.plugins.on_source_request_timeout(
            &mut rig.catalog.active_source,
            "demo.cloud",
            *request_id,
        )
    };
    let first = timeout();
    assert!(first.domain.catalog_changed && first.domain.catalog_pagination);
    let stale = timeout();
    assert!(!stale.domain.catalog_changed && !stale.domain.catalog_pagination);
    assert!(!rig.plugins.has_pending_pagination());
}

#[test]
fn plugin_source_switching_pagination_filters_remote_search_and_return_to_local() {
    let mut rig = open_cloud_root("catalog-plugin-browse");

    // Paginate across 3 consecutive next_page requests (`token_p2` -> `token_p3` -> `token_p4` -> None).
    let gen_before_page2 = rig.catalog.dir_generation();
    for (token, expected_items, expected_next) in [
        ("token_p2", 3, Some("token_p3")),
        ("token_p3", 4, Some("token_p4")),
        ("token_p4", 5, None),
    ] {
        let (started_next, request) = rig.catalog.browse_plugin_source(
            &mut rig.plugins,
            SourceBrowseParams {
                plugin_id: "demo.cloud",
                source_id: "drive",
                folder_id: None,
                page: Some(token.into()),
                query: None,
            },
            Instant::now(),
        );
        assert!(started_next, "pagination token {token} should start");
        assert!(request.domain.catalog_changed && request.domain.catalog_pagination);
        assert!(rig.plugins.has_pending_pagination());
        assert_eq!(rig.catalog.dir_generation(), gen_before_page2);
        wait_until("paginated page appended", || {
            let reply = rig.poll(Instant::now());
            if rig.catalog.items().len() != expected_items {
                return false;
            }
            assert!(reply.domain.catalog_changed && reply.domain.catalog_pagination);
            true
        });
        assert!(!rig.plugins.has_pending_pagination());
        match expected_next {
            Some(next) => assert!(matches!(
                rig.catalog.rows().last(),
                Some(DirRow::LoadMore { next_page, .. }) if next_page == next
            )),
            None => assert!(!matches!(
                rig.catalog.rows().last(),
                Some(DirRow::LoadMore { .. })
            )),
        }
    }

    // Remote plugin sources default to native feed order (`active_sort() == None`) so
    // paginated pages append strictly at the bottom even when page 1 has high-codepoint
    // titles like emoji (`🚀`).
    let item_names = |c: &CatalogController| -> Vec<String> {
        c.items().iter().map(|i| i.name.clone()).collect()
    };
    let native_order = vec![
        "Season 1".to_owned(),
        "🚀 Launch Video.mp4".to_owned(),
        "Zebra Ep 2.mp4".to_owned(),
        "Middle Ep 3.mp4".to_owned(),
        "Alpha Ep 4.mp4".to_owned(),
    ];
    assert_eq!(rig.catalog.active_sort(), None);
    assert_eq!(item_names(&rig.catalog), native_order);

    // Clicking sort on a plugin source cycles None -> 6 modes -> None without mutating
    // the user's persisted local-folder `(sort_by, sort_order)`.
    assert_eq!(
        rig.catalog.cycle_sort(&rig.plugins, None, None),
        Some((SortBy::Name, SortOrder::Asc))
    );
    assert_eq!(
        item_names(&rig.catalog),
        vec![
            "Season 1",
            "Alpha Ep 4.mp4",
            "Middle Ep 3.mp4",
            "Zebra Ep 2.mp4",
            "🚀 Launch Video.mp4",
        ]
    );
    assert_eq!(
        rig.catalog.cycle_sort(&rig.plugins, None, None),
        Some((SortBy::Name, SortOrder::Desc))
    );
    assert_eq!(
        (rig.catalog.sort_by(), rig.catalog.sort_order()),
        (SortBy::Name, SortOrder::Asc),
        "plugin sort override must not overwrite local sort preference"
    );
    assert_eq!(
        rig.catalog.cycle_sort(&rig.plugins, None, None),
        Some((SortBy::Modified, SortOrder::Desc))
    );
    assert_eq!(
        rig.catalog.cycle_sort(&rig.plugins, None, None),
        Some((SortBy::Modified, SortOrder::Asc))
    );
    assert_eq!(
        rig.catalog.cycle_sort(&rig.plugins, None, None),
        Some((SortBy::Size, SortOrder::Desc))
    );
    assert_eq!(
        rig.catalog.cycle_sort(&rig.plugins, None, None),
        Some((SortBy::Size, SortOrder::Asc))
    );
    assert_eq!(rig.catalog.cycle_sort(&rig.plugins, None, None), None);
    assert_eq!(item_names(&rig.catalog), native_order);

    // Enable a plugin sort override, then navigate into a subfolder: new views reset to `None`.
    assert_eq!(
        rig.catalog.cycle_sort(&rig.plugins, None, None),
        Some((SortBy::Name, SortOrder::Asc))
    );

    // Navigate into plugin subfolder: row 0 becomes `DirRow::Up` with `parent_plugin`.
    let (_, request) = rig.catalog.browse_plugin_source(
        &mut rig.plugins,
        SourceBrowseParams {
            plugin_id: "demo.cloud",
            source_id: "drive",
            folder_id: Some("sub1".into()),
            page: None,
            query: None,
        },
        Instant::now(),
    );
    assert!(request.domain.catalog_changed && !request.domain.catalog_pagination);
    assert!(!rig.plugins.has_pending_pagination());
    assert_eq!(rig.catalog.active_sort(), None);
    wait_until("subfolder loaded", || {
        let reply = rig.poll(Instant::now());
        assert!(!reply.domain.catalog_pagination);
        matches!(
            rig.catalog.active_source(),
            ActiveSource::Plugin(ps) if !ps.loading && ps.folder_id.as_deref() == Some("sub1")
        )
    });
    assert_eq!(
        rig.catalog.rows().first(),
        Some(&DirRow::Up {
            parent_local: None,
            parent_plugin: Some(("demo.cloud".into(), "drive".into(), Some("root".into()))),
        })
    );

    // Source filter selection triggers remote browse with `"genre":"movie"`.
    let _ = rig.catalog.browse_plugin_source(
        &mut rig.plugins,
        SourceBrowseParams {
            plugin_id: "demo.cloud",
            source_id: "drive",
            folder_id: None,
            page: None,
            query: None,
        },
        Instant::now(),
    );
    wait_until("back at root", || {
        let _ = rig.poll(Instant::now());
        !rig.plugins.source_filters().is_empty()
    });
    assert!(
        rig.catalog
            .select_plugin_source_filter(
                &mut rig.plugins,
                "genre",
                Some("movie".into()),
                false,
                Instant::now(),
            )
            .is_some()
    );
    wait_until("filtered page loaded", || {
        let _ = rig.poll(Instant::now());
        rig.catalog.sidebar_header_title() == "Movies Only"
    });
    assert_eq!(rig.catalog.items()[0].name, "Feature Film");

    // Remote search submission trims query, records `remote_search_query`, and skips local
    // substring filtering so multi-word server hits (`"eva 4k"` -> `"EVA Episode 01"`) are
    // preserved while media-type filters and unsubmitted edits still work as expected.
    rig.catalog.set_search_query("  eva 4k  ", None);
    assert!(
        rig.catalog
            .submit_directory_search(&mut rig.plugins, None, Instant::now())
            .is_some()
    );
    wait_until("remote search page loaded", || {
        let _ = rig.poll(Instant::now());
        rig.catalog.sidebar_header_title() == "Search: eva"
    });
    assert!(matches!(
        rig.catalog.active_source(),
        ActiveSource::Plugin(ps) if ps.remote_search_query.as_deref() == Some("eva 4k")
    ));
    assert_eq!(rig.catalog.items().len(), 1);
    assert_eq!(rig.catalog.items()[0].name, "EVA Episode 01");

    // Media-type filter still narrows remote search results.
    rig.catalog.set_filter(MediaFilter::Audio, None);
    assert!(rig.catalog.items().is_empty());
    rig.catalog.set_filter(MediaFilter::All, None);
    assert_eq!(rig.catalog.items()[0].name, "EVA Episode 01");

    // Editing search text without submitting still filters the loaded page locally.
    rig.catalog.set_search_query("unmatched local edit", None);
    assert!(rig.catalog.items().is_empty());
    rig.catalog.set_search_query("  eva 4k  ", None);
    assert_eq!(rig.catalog.items()[0].name, "EVA Episode 01");

    // Clearing search while a remote search query is active re-browses with `query: None`
    // and restores the normal feed cleanly.
    let cleared = rig
        .catalog
        .clear_directory_search(&mut rig.plugins, None, Instant::now());
    assert!(matches!(cleared, Some((true, _))));
    assert!(rig.catalog.search_query().is_empty());
    assert!(matches!(
        rig.catalog.active_source(),
        ActiveSource::Plugin(ps) if ps.remote_search_query.is_none()
    ));
    wait_until("normal feed restored after clearing remote search", || {
        let _ = rig.poll(Instant::now());
        rig.catalog.sidebar_header_title() == "Cloud Root"
    });
    assert_eq!(rig.catalog.items().len(), 2);
    assert_eq!(rig.catalog.items()[0].name, "Season 1");
    assert_eq!(rig.catalog.items()[1].name, "🚀 Launch Video.mp4");

    // Clearing again without an active remote search does not issue a redundant browse.
    assert!(
        rig.catalog
            .clear_directory_search(&mut rig.plugins, None, Instant::now())
            .is_none()
    );

    // Returning to local source closes plugin browse view and restores local rows immediately.
    let _ = rig
        .catalog
        .browse_local_source(&mut rig.plugins, None, None);
    assert!(rig.catalog.active_source().is_local());
    assert!(
        rig.catalog
            .clear_directory_search(&mut rig.plugins, None, Instant::now())
            .is_none()
    );
    assert_eq!(
        rig.catalog.active_sort(),
        Some((SortBy::Name, SortOrder::Asc))
    );
    assert!(rig.plugins.active_browse_view().is_none());
    assert_eq!(rig.catalog.items().len(), 1);
    assert_eq!(rig.catalog.items()[0].name, "local_ep.mkv");
}

#[test]
fn catalog_cache_coherence_lazy_index_favorites_and_unicode_search() {
    use crate::catalog::StepAction;
    use iris_core::library::{Entry, Kind};
    use iris_core::settings::Settings;

    let dir = TempDir::new("cache-coherence");
    let now = Instant::now();
    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut plugins, _wake) = PluginController::open_window(host, &[], "graphite", now);
    let mut player = FakePlayer::default();
    let settings = Settings::default();
    let mut catalog = CatalogController::with_stores(
        LocationStore::load_from(&dir.0.join("locations.json")),
        Store::load_from_dir(&dir.0.join("store")),
        SidebarMode::Browse,
        SortBy::Name,
        SortOrder::Asc,
    );

    let folder = dir.0.join("media");
    std::fs::create_dir_all(&folder).unwrap();
    let files = [
        ("Alpha_01.mkv", Kind::Video, 100),
        ("İstanbul_Clip.mkv", Kind::Video, 300),
        ("Kelvin_Audio.flac", Kind::Audio, 200),
        ("Σίγμα_Photo.png", Kind::Photo, 150),
        ("中文影片_Mix.mp4", Kind::Video, 400),
    ];
    let entries: Vec<Entry> = files
        .iter()
        .enumerate()
        .map(|(i, (name, kind, size))| {
            let p = folder.join(name);
            std::fs::write(&p, b"x").unwrap();
            Entry {
                path: p,
                name: (*name).into(),
                kind: *kind,
                size: *size,
                modified_secs: 1000 + i as u64,
            }
        })
        .collect();
    let local_dir = LocalDirectory {
        folder: Some(folder.clone()),
        entries,
        subfolders: Vec::new(),
    };
    let alpha_uri = MediaUri::Local(folder.join("Alpha_01.mkv"));
    let sigma_uri = MediaUri::Local(folder.join("Σίγμα_Photo.png"));

    catalog.set_local_directory(local_dir.clone(), &plugins, Some(&alpha_uri), None);
    assert_eq!(catalog.playable_count(), 5);
    assert_eq!(catalog.current_playable_number(), Some(1));
    assert_eq!(catalog.current_row_index(Some(&alpha_uri)), Some(1));

    // Stepping updates cleanly via lazy uri_slots & playable_indices.
    match catalog.step(
        &mut plugins,
        &mut player,
        &settings,
        Some(&alpha_uri),
        StepOptions {
            delta: 1,
            wrap: true,
            shuffle: false,
        },
        now,
    ) {
        StepAction::OpenCatalogItem(it) => assert_ne!(it.uri, alpha_uri),
        other => panic!("expected OpenCatalogItem step, got {other:?}"),
    }

    // Local UI navigation closes any plugin browse before preparing the file.
    // This must still cancel stale work without dropping the lazy row index.
    let generation = catalog.dir_generation();
    let _ = catalog.close_plugin_browse(&mut plugins);
    assert_ne!(catalog.dir_generation(), generation);
    assert!(catalog.cache.built_rows_key.is_some());
    catalog.set_local_directory(local_dir, &plugins, Some(&sigma_uri), None);
    assert_eq!(catalog.filmstrip_index(), 0);
    assert_eq!(
        catalog.current_row_index(Some(&sigma_uri)),
        catalog
            .rows()
            .iter()
            .position(|r| matches!(r, DirRow::Item(it) if it.uri == sigma_uri))
    );

    // In-place re-sort invalidates lazy uri_slots so row_index and step reflect the new order.
    catalog.set_sort(
        SortBy::Size,
        SortOrder::Desc,
        &plugins,
        Some(&alpha_uri),
        None,
    );
    assert_eq!(catalog.items()[0].name, "中文影片_Mix.mp4");
    assert_eq!(catalog.items().last().unwrap().name, "Alpha_01.mkv");
    assert_eq!(
        catalog.current_row_index(Some(&alpha_uri)),
        Some(catalog.rows().len() - 1)
    );
    match catalog.step(
        &mut plugins,
        &mut player,
        &settings,
        Some(&alpha_uri),
        StepOptions {
            delta: 1,
            wrap: true,
            shuffle: false,
        },
        now,
    ) {
        StepAction::OpenCatalogItem(it) => assert_eq!(it.name, "中文影片_Mix.mp4"),
        other => panic!("expected wrapped OpenCatalogItem to largest file, got {other:?}"),
    }

    // Toggle favorite in All filter updates store without dropping current rows, and FavoritesOnly reflects it.
    assert!(catalog.toggle_favorite(&alpha_uri, &plugins, Some(&alpha_uri), None));
    assert_eq!(catalog.items().len(), 5);
    assert_eq!(catalog.counts().favorite, 1);

    // Unicode + mixed CJK/ASCII search parity against `.to_lowercase().contains(...)`.
    for query in ["alpha", "i", "k", "σ", "中文", "mix", "CLIP"] {
        catalog.set_search_query(query, None);
        let q_lo = query.to_lowercase();
        let expected: Vec<&str> = files
            .iter()
            .map(|(n, _, _)| *n)
            .filter(|n| n.to_lowercase().contains(&q_lo))
            .collect();
        let mut actual: Vec<&str> = catalog.items().iter().map(|i| i.name.as_str()).collect();
        let mut exp_sorted = expected;
        actual.sort_unstable();
        exp_sorted.sort_unstable();
        assert_eq!(actual, exp_sorted, "search mismatch for query `{query}`");
    }

    plugins.shutdown();
}

#[test]
fn name_sort_flip_in_place_matches_full_sort_with_case_ties_and_photos() {
    use iris_core::catalog::CatalogItem;
    use iris_core::library::{FolderEntry, Kind};

    let mut rig = CatalogRig::new("name-flip-parity");
    let folder = rig.dir.0.join("album");
    std::fs::create_dir_all(folder.join("sub_b")).unwrap();
    std::fs::create_dir_all(folder.join("sub_a")).unwrap();
    // Deliberately include case-insensitive natural-name ties plus mixed media kinds.
    let raw_entries = vec![
        library::Entry {
            path: folder.join("b_2.jpg"),
            name: "b_2.jpg".into(),
            kind: Kind::Photo,
            size: 20,
            modified_secs: 20,
        },
        library::Entry {
            path: folder.join("a.mp4"),
            name: "a.mp4".into(),
            kind: Kind::Video,
            size: 10,
            modified_secs: 10,
        },
        library::Entry {
            path: folder.join("A.mp4"),
            name: "A.mp4".into(),
            kind: Kind::Video,
            size: 11,
            modified_secs: 11,
        },
        library::Entry {
            path: folder.join("b_10.jpg"),
            name: "b_10.jpg".into(),
            kind: Kind::Photo,
            size: 30,
            modified_secs: 30,
        },
        library::Entry {
            path: folder.join("c.png"),
            name: "c.png".into(),
            kind: Kind::Photo,
            size: 40,
            modified_secs: 40,
        },
    ];
    let local_dir = LocalDirectory {
        folder: Some(folder.clone()),
        entries: raw_entries,
        subfolders: vec![
            FolderEntry {
                path: folder.join("sub_b"),
                name: "sub_b".into(),
            },
            FolderEntry {
                path: folder.join("sub_a"),
                name: "sub_a".into(),
            },
        ],
    };
    let cur = MediaUri::Local(folder.join("b_10.jpg"));
    rig.catalog
        .set_local_directory(local_dir, &rig.plugins, Some(&cur), cur.as_local_path());

    let mut expected_asc: Vec<CatalogItem> = rig.catalog.items().to_vec();
    let mut expected_desc = expected_asc.clone();
    iris_core::catalog::sort_catalog_items_with_order(
        &mut expected_asc,
        SortBy::Name,
        SortOrder::Asc,
    );
    iris_core::catalog::sort_catalog_items_with_order(
        &mut expected_desc,
        SortBy::Name,
        SortOrder::Desc,
    );

    assert_eq!(rig.catalog.items(), expected_asc.as_slice());

    // Flip Name Asc -> Desc (hits O(N) tie-stable reverse path).
    rig.catalog.set_sort(
        SortBy::Name,
        SortOrder::Desc,
        &rig.plugins,
        Some(&cur),
        cur.as_local_path(),
    );
    assert_eq!(
        rig.catalog.items(),
        expected_desc.as_slice(),
        "Name Desc in-place reverse must match full sort including case-insensitive tie order"
    );
    let desc_row_items: Vec<&CatalogItem> = rig
        .catalog
        .rows()
        .iter()
        .filter_map(|r| match r {
            DirRow::Item(it) => Some(it),
            _ => None,
        })
        .collect();
    assert_eq!(desc_row_items, expected_desc.iter().collect::<Vec<_>>());
    assert_eq!(
        rig.catalog.photo_uris(),
        &[
            MediaUri::Local(folder.join("c.png")),
            MediaUri::Local(folder.join("b_10.jpg")),
            MediaUri::Local(folder.join("b_2.jpg")),
        ]
    );
    assert_eq!(rig.catalog.filmstrip_index(), 1);
    assert_eq!(
        rig.catalog.current_row_index(Some(&cur)),
        rig.catalog
            .rows()
            .iter()
            .position(|r| matches!(r, DirRow::Item(it) if it.uri == cur))
    );

    // Flip Name Desc -> Asc (returns bit-for-bit to expected_asc).
    rig.catalog.set_sort(
        SortBy::Name,
        SortOrder::Asc,
        &rig.plugins,
        Some(&cur),
        cur.as_local_path(),
    );
    assert_eq!(rig.catalog.items(), expected_asc.as_slice());
    assert_eq!(
        rig.catalog.photo_uris(),
        &[
            MediaUri::Local(folder.join("b_2.jpg")),
            MediaUri::Local(folder.join("b_10.jpg")),
            MediaUri::Local(folder.join("c.png")),
        ]
    );
    assert_eq!(rig.catalog.filmstrip_index(), 1);
}

#[test]
fn directory_media_filter_preserves_subfolders_aligns_navigation_and_keeps_queue_independent() {
    use crate::catalog::{StepAction, StepOptions};
    use iris_core::catalog::QueueItem;
    use iris_core::library::Kind;

    let mut rig = CatalogRig::new("catalog-dir-media-filter");
    let root = rig.dir.0.join("MixedRoot");
    let sub = root.join("SubAlbum");
    let photo_only = root.join("PhotosOnly");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&photo_only).unwrap();

    let v1 = root.join("01_clip.mp4");
    let p1 = root.join("02_cover.jpg");
    let a1 = root.join("03_ost.mp3");
    let p2 = root.join("04_still.png");
    let v2 = root.join("05_clip.mkv");
    let sub_v = sub.join("sub_clip.mp4");
    let sub_p = sub.join("sub_pic.jpg");
    let only_p1 = photo_only.join("a.jpg");
    let only_p2 = photo_only.join("b.jpg");
    for f in [&v1, &p1, &a1, &p2, &v2, &sub_v, &sub_p, &only_p1, &only_p2] {
        std::fs::write(f, b"x").unwrap();
    }

    let u_v1 = MediaUri::Local(v1.clone());
    let u_p1 = MediaUri::Local(p1.clone());
    let u_a1 = MediaUri::Local(a1.clone());
    let u_p2 = MediaUri::Local(p2.clone());
    let u_v2 = MediaUri::Local(v2.clone());
    let u_sub_v = MediaUri::Local(sub_v.clone());
    let u_only_p1 = MediaUri::Local(only_p1.clone());

    let open_dir = |rig: &mut CatalogRig, dir: &std::path::Path, cur: Option<&MediaUri>| {
        let scan = library::scan_local_or_share(dir);
        rig.catalog.set_local_directory(
            LocalDirectory {
                folder: Some(dir.to_path_buf()),
                entries: scan.entries,
                subfolders: scan.subfolders,
            },
            &rig.plugins,
            cur,
            cur.and_then(MediaUri::as_local_path),
        );
    };
    let step = |rig: &mut CatalogRig, cur: &MediaUri, delta: isize, wrap: bool| {
        rig.catalog.step(
            &mut rig.plugins,
            &mut rig.player,
            &rig.settings,
            Some(cur),
            StepOptions {
                delta,
                wrap,
                shuffle: false,
            },
            Instant::now(),
        )
    };
    let item_names = |c: &CatalogController| -> Vec<String> {
        c.items().iter().map(|i| i.name.clone()).collect()
    };

    // 1. Default (`All`): shows `..`, subfolders, and all media kinds; Next from v1 goes to p1.
    open_dir(&mut rig, &root, Some(&u_v1));
    assert_eq!(rig.catalog.filter(), MediaFilter::All);
    assert!(matches!(
        rig.catalog.rows().first(),
        Some(DirRow::Up { .. })
    ));
    assert_eq!(
        item_names(&rig.catalog),
        vec![
            "PhotosOnly",
            "SubAlbum",
            "01_clip.mp4",
            "02_cover.jpg",
            "03_ost.mp3",
            "04_still.png",
            "05_clip.mkv",
        ]
    );
    assert_eq!(rig.catalog.playable_count(), 5);
    assert!(matches!(
        step(&mut rig, &u_v1, 1, false),
        StepAction::OpenCatalogItem(it) if it.uri == u_p1
    ));

    // 2. Switch to `Video`: keeps `..` and subfolders, hides photos & audio, and aligns Prev/Next
    //    (and EOF auto-continue) to skip photos & audio completely.
    rig.catalog.set_filter(MediaFilter::Video, Some(&u_v1));
    assert!(matches!(
        rig.catalog.rows().first(),
        Some(DirRow::Up { .. })
    ));
    assert_eq!(
        item_names(&rig.catalog),
        vec!["PhotosOnly", "SubAlbum", "01_clip.mp4", "05_clip.mkv"]
    );
    assert_eq!(rig.catalog.playable_count(), 2);
    assert_eq!(rig.catalog.current_playable_number(), Some(1));
    assert!(matches!(
        step(&mut rig, &u_v1, 1, false),
        StepAction::OpenCatalogItem(it) if it.uri == u_v2
    ));
    assert!(matches!(
        step(&mut rig, &u_v2, -1, false),
        StepAction::OpenCatalogItem(it) if it.uri == u_v1
    ));
    assert!(matches!(
        step(&mut rig, &u_v2, 1, false),
        StepAction::EndOfList
    ));
    assert!(matches!(
        step(&mut rig, &u_v2, 1, true),
        StepAction::OpenCatalogItem(it) if it.uri == u_v1
    ));

    // 3. Switch to `Photo` while playing a video (`v1`, now excluded from the active directory):
    //    stale video play_source is invalidated so Next/Prev step strictly to photos in sort order.
    rig.catalog.set_filter(MediaFilter::Photo, Some(&u_v1));
    assert!(matches!(
        rig.catalog.rows().first(),
        Some(DirRow::Up { .. })
    ));
    assert_eq!(
        item_names(&rig.catalog),
        vec!["PhotosOnly", "SubAlbum", "02_cover.jpg", "04_still.png"]
    );
    assert_eq!(rig.catalog.playable_count(), 2);
    assert_eq!(rig.catalog.current_playable_number(), None);
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&u_v1), 1, false)
    );
    assert!(matches!(
        step(&mut rig, &u_v1, 1, false),
        StepAction::OpenCatalogItem(it) if it.uri == u_p1
    ));
    assert!(matches!(
        step(&mut rig, &u_v1, -1, false),
        StepAction::EndOfList
    ));
    assert!(matches!(
        step(&mut rig, &u_v1, -1, true),
        StepAction::OpenCatalogItem(it) if it.uri == u_p2
    ));

    // Now open `p1` under `Photo`: stepping stays strictly inside `[p1, p2]`.
    rig.catalog
        .rebuild_rows(&rig.plugins, Some(&u_p1), Some(&p1));
    assert_eq!(rig.catalog.current_playable_number(), Some(1));
    assert!(matches!(
        step(&mut rig, &u_p1, 1, false),
        StepAction::OpenCatalogItem(it) if it.uri == u_p2
    ));
    assert!(matches!(
        step(&mut rig, &u_p2, 1, false),
        StepAction::EndOfList
    ));

    // Switch back to `Video` while viewing `p1` (in the middle of the directory):
    // Next jumps forward to `v2`, Prev jumps backward to `v1`, never landing on `a1` or `p2`.
    rig.catalog.set_filter(MediaFilter::Video, Some(&u_p1));
    assert!(matches!(
        step(&mut rig, &u_p1, 1, false),
        StepAction::OpenCatalogItem(it) if it.uri == u_v2
    ));
    assert!(matches!(
        step(&mut rig, &u_p1, -1, false),
        StepAction::OpenCatalogItem(it) if it.uri == u_v1
    ));

    // 4. Filter composes cleanly with search query (hides `..`, filters matching folders & videos).
    rig.catalog.set_search_query("05", Some(&u_v1));
    assert!(!matches!(
        rig.catalog.rows().first(),
        Some(DirRow::Up { .. })
    ));
    assert_eq!(item_names(&rig.catalog), vec!["05_clip.mkv"]);
    assert_eq!(rig.catalog.playable_count(), 1);
    rig.catalog.set_search_query("sub", Some(&u_v1));
    assert_eq!(item_names(&rig.catalog), vec!["SubAlbum"]);
    assert_eq!(rig.catalog.playable_count(), 0);
    rig.catalog.clear_search_query(Some(&u_v1));
    assert!(matches!(
        rig.catalog.rows().first(),
        Some(DirRow::Up { .. })
    ));

    // 5. Navigating into a subfolder preserves the active `Video` filter.
    open_dir(&mut rig, &sub, Some(&u_sub_v));
    assert_eq!(rig.catalog.filter(), MediaFilter::Video);
    assert!(matches!(
        rig.catalog.rows().first(),
        Some(DirRow::Up { .. })
    ));
    assert_eq!(item_names(&rig.catalog), vec!["sub_clip.mp4"]);
    assert_eq!(rig.catalog.playable_count(), 1);

    // 6. Entering a photo-only folder while `Video` is active keeps `..` visible, reports 0 videos,
    //    and prevents stepping into hidden photos.
    open_dir(&mut rig, &photo_only, Some(&u_only_p1));
    assert_eq!(rig.catalog.filter(), MediaFilter::Video);
    assert_eq!(rig.catalog.rows().len(), 1);
    assert!(matches!(
        rig.catalog.rows().first(),
        Some(DirRow::Up { .. })
    ));
    assert_eq!(rig.catalog.playable_count(), 0);
    assert!(
        !rig.catalog
            .can_step_media(&rig.plugins, Some(&u_only_p1), 1, false)
    );
    assert!(matches!(
        step(&mut rig, &u_only_p1, 1, false),
        StepAction::Noop
    ));

    // 7. Manual PlayQueue remains completely unaffected by the Browse directory filter.
    open_dir(&mut rig, &root, Some(&u_v1));
    rig.catalog.set_filter(MediaFilter::Video, Some(&u_v1));
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(u_p1.clone(), "02_cover.jpg", Kind::Photo))
    );
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(u_a1.clone(), "03_ost.mp3", Kind::Audio))
    );
    assert!(
        rig.catalog
            .push_queue_item(QueueItem::new(u_v2.clone(), "05_clip.mkv", Kind::Video))
    );
    assert!(rig.catalog.is_queue_active(Some(&u_p1)));
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&u_p1), 1, false)
    );
    assert!(matches!(
        step(&mut rig, &u_p1, 1, false),
        StepAction::OpenMediaUri { uri, .. } if uri == u_a1
    ));
    assert!(matches!(
        step(&mut rig, &u_a1, 1, false),
        StepAction::OpenMediaUri { uri, .. } if uri == u_v2
    ));

    // 8. Browsing a different folder (and changing filter there) does not clobber the active
    //    playing folder's captured filtered `play_source`.
    rig.catalog.clear_queue();
    open_dir(&mut rig, &root, Some(&u_v1));
    rig.catalog.set_filter(MediaFilter::Video, Some(&u_v1));
    assert!(matches!(
        step(&mut rig, &u_v1, 1, false),
        StepAction::OpenCatalogItem(it) if it.uri == u_v2
    ));
    open_dir(&mut rig, &photo_only, Some(&u_v1));
    rig.catalog.set_filter(MediaFilter::Photo, Some(&u_v1));
    assert!(
        rig.catalog
            .can_step_media(&rig.plugins, Some(&u_v1), 1, false)
    );
    assert!(matches!(
        step(&mut rig, &u_v1, 1, false),
        StepAction::OpenCatalogItem(it) if it.uri == u_v2
    ));
}

#[test]
fn plugin_directory_media_filter_keeps_subfolders_parent_row_and_load_more() {
    let mut rig = open_cloud_root("catalog-plugin-dir-filter");

    // Root page has Folder("Season 1"), Video("🚀 Launch Video.mp4"), and LoadMore.
    // Under Photo filter, folder navigation and LoadMore remain accessible while non-matching
    // videos are hidden.
    rig.catalog.set_filter(MediaFilter::Photo, None);
    assert!(matches!(
        rig.catalog.rows(),
        [DirRow::Item(folder), DirRow::LoadMore { next_page, .. }]
            if folder.is_folder() && folder.name == "Season 1" && next_page == "token_p2"
    ));
    assert_eq!(rig.catalog.playable_count(), 0);

    // Under Video filter, both the subfolder and the video remain visible alongside LoadMore.
    rig.catalog.set_filter(MediaFilter::Video, None);
    assert!(matches!(
        rig.catalog.rows(),
        [
            DirRow::Item(folder),
            DirRow::Item(video),
            DirRow::LoadMore { next_page, .. }
        ] if folder.is_folder()
            && video.name == "🚀 Launch Video.mp4"
            && next_page == "token_p2"
    ));
    assert_eq!(rig.catalog.playable_count(), 1);

    // Entering a plugin subfolder keeps `DirRow::Up` visible while Video filter stays active.
    let (started, _) = rig.catalog.browse_plugin_source(
        &mut rig.plugins,
        SourceBrowseParams {
            plugin_id: "demo.cloud",
            source_id: "drive",
            folder_id: Some("sub1".into()),
            page: None,
            query: None,
        },
        Instant::now(),
    );
    assert!(started);
    wait_until("plugin subfolder loaded under Video filter", || {
        let _ = rig.poll(Instant::now());
        matches!(
            rig.catalog.active_source(),
            ActiveSource::Plugin(ps) if !ps.loading && ps.folder_id.as_deref() == Some("sub1")
        )
    });
    assert_eq!(rig.catalog.filter(), MediaFilter::Video);
    assert!(matches!(
        rig.catalog.rows(),
        [DirRow::Up { parent_plugin: Some(_), .. }, DirRow::Item(item)]
            if item.name == "S01E01.mkv"
    ));
}

#[test]
fn remove_trashed_local_photo_updates_directory_and_advances_next_prev_or_idle() {
    use crate::PhotoFilter;
    use iris_core::library::{Entry, Kind};

    let mut rig = CatalogRig::new("trash-dir-nav");
    let folder = rig.dir.0.join("album");
    std::fs::create_dir_all(&folder).unwrap();
    let p1 = folder.join("01.jpg");
    let p2 = folder.join("02.jpg");
    let p3 = folder.join("03.jpg");
    let p4 = folder.join("04.jpg");
    let vid = folder.join("05.mp4");

    let mk = |path: &PathBuf, kind: Kind| Entry {
        path: path.clone(),
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        kind,
        size: 100,
        modified_secs: 10,
    };
    let local_dir = LocalDirectory {
        folder: Some(folder.clone()),
        entries: vec![
            mk(&p1, Kind::Photo),
            mk(&p2, Kind::Photo),
            mk(&p3, Kind::Photo),
            mk(&p4, Kind::Photo),
            mk(&vid, Kind::Video),
        ],
        subfolders: Vec::new(),
    };
    let u1 = MediaUri::Local(p1.clone());
    let u2 = MediaUri::Local(p2.clone());
    let u3 = MediaUri::Local(p3.clone());
    let u4 = MediaUri::Local(p4.clone());
    rig.catalog
        .set_local_directory(local_dir, &rig.plugins, Some(&u2), Some(&p2));

    // 1. Trashing middle photo advances to the next photo (`03.jpg`) and removes `02.jpg`.
    let out = rig
        .catalog
        .remove_trashed_local_photo(&p2, &rig.plugins, Some(&u2), Some(&p2), true);
    assert_eq!(out.next_photo.as_ref(), Some(&u3));
    assert!(out.catalog_changed);
    assert!(!out.queue_changed);
    assert_eq!(
        rig.catalog.photo_uris(),
        &[u1.clone(), u3.clone(), u4.clone()]
    );
    assert_eq!(rig.catalog.filmstrip_index(), 1);

    // 2. Trashing the last photo (`04.jpg`) moves backward to previous (`03.jpg`), never wrapping.
    rig.catalog.rebuild_rows(&rig.plugins, Some(&u4), Some(&p4));
    let out = rig
        .catalog
        .remove_trashed_local_photo(&p4, &rig.plugins, Some(&u4), Some(&p4), true);
    assert_eq!(out.next_photo.as_ref(), Some(&u3));
    assert_eq!(rig.catalog.photo_uris(), &[u1.clone(), u3.clone()]);

    // 3. Respects Name Desc sort order: in `[03.jpg, 01.jpg]`, trashing `03.jpg` advances to `01.jpg`.
    rig.catalog.set_sort(
        SortBy::Name,
        SortOrder::Desc,
        &rig.plugins,
        Some(&u3),
        Some(&p3),
    );
    assert_eq!(rig.catalog.photo_uris(), &[u3.clone(), u1.clone()]);
    let out = rig
        .catalog
        .remove_trashed_local_photo(&p3, &rig.plugins, Some(&u3), Some(&p3), true);
    assert_eq!(out.next_photo.as_ref(), Some(&u1));
    assert_eq!(rig.catalog.photo_uris(), std::slice::from_ref(&u1));

    // 4. Trashing the sole remaining photo returns `None` (transition to idle/welcome, ignoring videos).
    let out = rig
        .catalog
        .remove_trashed_local_photo(&p1, &rig.plugins, Some(&u1), Some(&p1), true);
    assert_eq!(out.next_photo, None);
    assert!(rig.catalog.photo_uris().is_empty());

    // 5. Active PhotoFilter (`hide_rejected`) skips hidden photos and handles `still_viewing = false`.
    let local_dir2 = LocalDirectory {
        folder: Some(folder.clone()),
        entries: vec![
            mk(&p1, Kind::Photo),
            mk(&p2, Kind::Photo),
            mk(&p3, Kind::Photo),
        ],
        subfolders: Vec::new(),
    };
    rig.catalog.set_sort(
        SortBy::Name,
        SortOrder::Asc,
        &rig.plugins,
        Some(&u1),
        Some(&p1),
    );
    rig.catalog
        .set_local_directory(local_dir2.clone(), &rig.plugins, Some(&u1), Some(&p1));
    let target = rig.catalog.store().annotation_target().unwrap();
    let snapshot = target
        .transact(
            Some((
                std::slice::from_ref(&u2),
                &iris_core::store::AnnotationEdit::Rejected { rejected: true },
            )),
            "test",
            |_, _| Ok(std::sync::Arc::new(())),
            || Ok(()),
        )
        .unwrap();
    let _ = rig
        .catalog
        .with_plugin_parts(|store, _| store.apply_annotation_snapshot(snapshot).unwrap());
    let filter = PhotoFilter {
        hide_rejected: true,
        ..Default::default()
    };
    // Filtering after browsing away also applies to the captured playing folder.
    rig.catalog.set_local_directory(
        LocalDirectory {
            folder: Some(rig.dir.0.clone()),
            ..Default::default()
        },
        &rig.plugins,
        Some(&u1),
        Some(&p1),
    );
    rig.catalog.set_photo_filter(filter, Some(&u1));
    let out = rig
        .catalog
        .remove_trashed_local_photo(&p1, &rig.plugins, Some(&u1), Some(&p1), true);
    assert_eq!(out.next_photo.as_ref(), Some(&u3));

    rig.catalog
        .set_local_directory(local_dir2, &rig.plugins, Some(&u1), Some(&p1));
    assert_eq!(rig.catalog.photo_uris(), &[u1.clone(), u3.clone()]);

    // Trashing `01.jpg` while `02.jpg` is hidden advances straight to `03.jpg`.
    let out = rig
        .catalog
        .remove_trashed_local_photo(&p1, &rig.plugins, Some(&u1), Some(&p1), true);
    assert_eq!(out.next_photo.as_ref(), Some(&u3));
    assert_eq!(rig.catalog.photo_uris(), std::slice::from_ref(&u3));

    // `still_viewing = false` removes `02.jpg` cleanly without returning a navigation target.
    let out =
        rig.catalog
            .remove_trashed_local_photo(&p2, &rig.plugins, Some(&u3), Some(&p3), false);
    assert_eq!(out.next_photo, None);
    assert!(out.catalog_changed);
    assert_eq!(rig.catalog.photo_uris(), std::slice::from_ref(&u3));

    // A rejected photo can still be on screen when the filter is enabled.
    // Removing it must use its unfiltered queue position, even in shuffle.
    for order in [super::QueueOrder::Sequential, super::QueueOrder::Shuffle] {
        rig.catalog.clear_queue();
        for uri in [&u2, &u3] {
            rig.catalog
                .push_queue_item(iris_core::catalog::QueueItem::new(
                    uri.clone(),
                    "photo",
                    Kind::Photo,
                ));
        }
        rig.catalog.set_queue_order(order);
        let out =
            rig.catalog
                .remove_trashed_local_photo(&p2, &rig.plugins, Some(&u2), Some(&p2), true);
        assert_eq!(out.next_photo.as_ref(), Some(&u3));
    }
    rig.catalog.clear_queue();
}

#[test]
fn remove_trashed_local_photo_handles_sequential_shuffled_and_mixed_queues() {
    use iris_core::catalog::QueueItem;
    use iris_core::library::Kind;

    let mut rig = CatalogRig::new("trash-queue-nav");
    let folder = rig.dir.0.join("q");
    std::fs::create_dir_all(&folder).unwrap();
    let p1 = folder.join("a.jpg");
    let v1 = folder.join("clip.mp4");
    let p2 = folder.join("b.jpg");
    let p3 = folder.join("c.jpg");

    let q_item = |p: &PathBuf, kind: Kind| {
        QueueItem::new(
            MediaUri::Local(p.clone()),
            p.file_name().unwrap().to_string_lossy().into_owned(),
            kind,
        )
    };
    let _ = rig.catalog.insert_queue_items(
        vec![
            q_item(&p1, Kind::Photo),
            q_item(&v1, Kind::Video),
            q_item(&p2, Kind::Photo),
            q_item(&p3, Kind::Photo),
        ],
        None,
        false,
    );

    // 1. Mixed queue: trashing `a.jpg` skips `clip.mp4` and advances to `b.jpg`.
    let u1 = MediaUri::Local(p1.clone());
    let u2 = MediaUri::Local(p2.clone());
    let u3 = MediaUri::Local(p3.clone());
    let out = rig
        .catalog
        .remove_trashed_local_photo(&p1, &rig.plugins, Some(&u1), Some(&p1), true);
    assert!(out.queue_changed);
    assert_eq!(out.next_photo.as_ref(), Some(&u2));
    assert!(!rig.catalog.queue().items().iter().any(|i| i.uri == u1));

    // 2. Last photo in queue (`c.jpg`) moves backward to `b.jpg` (never wrapping).
    let out = rig
        .catalog
        .remove_trashed_local_photo(&p3, &rig.plugins, Some(&u3), Some(&p3), true);
    assert!(out.queue_changed);
    assert_eq!(out.next_photo.as_ref(), Some(&u2));

    // 3. Last remaining photo in mixed queue (`b.jpg`) returns `None` instead of jumping to `clip.mp4`.
    let out = rig
        .catalog
        .remove_trashed_local_photo(&p2, &rig.plugins, Some(&u2), Some(&p2), true);
    assert!(out.queue_changed);
    assert_eq!(out.next_photo, None);
    assert_eq!(rig.catalog.queue().items().len(), 1);
    assert_eq!(rig.catalog.queue().items()[0].uri, MediaUri::Local(v1));
}

#[test]
fn name_sort_in_place_flip_excludes_unavailable_items_and_syncs_lazy_rows_and_favorites() {
    use crate::catalog::StepAction;

    let mut rig = CatalogRig::new("flip-sort-unavailable");
    let init_sources = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetSources {
            sources: vec![SourceDescriptor {
                id: "drive".into(),
                name: "Cloud Drive".into(),
                subtitle: None,
                badge: None,
                icon: None,
                supports_search: false,
                requires_auth: false,
                auth_command_id: None,
                configurable: false,
                removable: false,
            }],
        }],
    })
    .unwrap();
    let entry = |id: &str, name: &str, kind: SourceEntryKind, unavailable: bool| SourceEntry {
        playback_id: None,
        details: unavailable.then(|| {
            serde_json::from_value(serde_json::json!({ "unavailable_reason": "offline" })).unwrap()
        }),
        id: id.into(),
        name: name.into(),
        kind,
        size: None,
        modified_secs: None,
        duration: Some(120.0),
        subtitle: None,
        variants: Vec::new(),
        thumbnail: None,
        badge: None,
        description: None,
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    };
    let root_page = page_json_with_req_echo(&SourcePage {
        siblings: Vec::new(),
        revision: None,
        source_id: "drive".into(),
        folder_id: None,
        parent_id: None,
        title: "Mixed Availability".into(),
        entries: vec![
            entry("dir1", "Extras", SourceEntryKind::Folder, false),
            entry("ep1", "01_alpha.mp4", SourceEntryKind::Video, false),
            entry("ep2", "02_beta_offline.mp4", SourceEntryKind::Video, true),
            entry("ep3", "03_gamma.mp4", SourceEntryKind::Video, false),
        ],
        next_page: None,
        filters: Vec::new(),
        authenticated: true,
        auth_hint: None,
        breadcrumbs: Vec::new(),
    });
    let wat = build_routed_wat(
        &[(b"w_opened", &init_sources), (b"ce_brows", &root_page)],
        r#"{"ok":[]}"#,
    );
    rig.install_plugin("demo.cloud", &[Capability::MediaSource], &[], &wat);
    rig.wait_for_source("demo.cloud", "drive");

    let (started, _) = rig.catalog.browse_plugin_source(
        &mut rig.plugins,
        SourceBrowseParams {
            plugin_id: "demo.cloud",
            source_id: "drive",
            folder_id: None,
            page: None,
            query: None,
        },
        Instant::now(),
    );
    assert!(started);
    wait_until("mixed availability page loaded", || {
        let _ = rig.poll(Instant::now());
        matches!(rig.catalog.active_source(), ActiveSource::Plugin(ps) if !ps.loading)
    });

    let ep_uri = |id: &str| MediaUri::Plugin {
        plugin_id: "demo.cloud".into(),
        source_id: "drive".into(),
        entry_id: id.into(),
    };
    let u1 = ep_uri("ep1");
    let u2 = ep_uri("ep2");
    let u3 = ep_uri("ep3");

    // 1. Activate plugin `SortBy::Name` `Asc` and materialize `rows()` before flipping in place.
    assert_eq!(
        rig.catalog.cycle_sort(&rig.plugins, Some(&u1), None),
        Some((SortBy::Name, SortOrder::Asc))
    );
    assert_eq!(rig.catalog.playable_count(), 2);
    let asc_row_names: Vec<_> = rig
        .catalog
        .rows()
        .iter()
        .filter_map(|r| match r {
            DirRow::Item(it) => Some(it.name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        asc_row_names,
        vec![
            "Extras",
            "01_alpha.mp4",
            "02_beta_offline.mp4",
            "03_gamma.mp4"
        ]
    );

    // 2. Flip in place to `SortOrder::Desc`: `unavailable` `ep2` must remain excluded from
    //    `playable_count()`, `play_source_view`, and `step`, while materialized `rows()` reverses!
    assert_eq!(
        rig.catalog.cycle_sort(&rig.plugins, Some(&u3), None),
        Some((SortBy::Name, SortOrder::Desc))
    );
    assert_eq!(rig.catalog.playable_count(), 2);
    let desc_row_names: Vec<_> = rig
        .catalog
        .rows()
        .iter()
        .filter_map(|r| match r {
            DirRow::Item(it) => Some(it.name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        desc_row_names,
        vec![
            "Extras",
            "03_gamma.mp4",
            "02_beta_offline.mp4",
            "01_alpha.mp4"
        ]
    );

    rig.catalog
        .record_media_opened(Some(u3.clone()), true, Some("03_gamma.mp4"));
    let (_, source, pos) = rig
        .catalog
        .play_source_view(Some(&u3))
        .expect("play source committed");
    let playable_uris: Vec<_> = source.iter().map(|it| it.uri.clone()).collect();
    assert_eq!(playable_uris, vec![u3.clone(), u1.clone()]);
    assert!(!playable_uris.contains(&u2));
    assert_eq!(pos, Some(0));

    let next = rig.catalog.step(
        &mut rig.plugins,
        &mut rig.player,
        &rig.settings,
        Some(&u3),
        StepOptions {
            delta: 1,
            wrap: false,
            shuffle: false,
        },
        Instant::now(),
    );
    assert!(
        matches!(next, StepAction::OpenCatalogItem(ref item) if item.uri == u1),
        "stepping forward in Desc order must skip unavailable ep2 and land on ep1, got {next:?}"
    );

    // 3. Flip back to `Asc` in place and verify `play_source_view` + `FavoritesOnly` filtering.
    rig.catalog.plugin_sort_override = Some((SortBy::Name, SortOrder::Asc));
    rig.catalog.rebuild_rows(&rig.plugins, Some(&u1), None);
    rig.catalog
        .record_media_opened(Some(u1.clone()), true, Some("01_alpha.mp4"));
    assert_eq!(rig.catalog.playable_count(), 2);
    let (_, asc_source, asc_pos) = rig.catalog.play_source_view(Some(&u1)).unwrap();
    let asc_uris: Vec<_> = asc_source.iter().map(|it| it.uri.clone()).collect();
    assert_eq!(asc_uris, vec![u1.clone(), u3.clone()]);
    assert_eq!(asc_pos, Some(0));

    assert!(
        rig.catalog
            .toggle_favorite(&u3, &rig.plugins, Some(&u1), None)
    );
    assert_eq!(rig.catalog.counts().favorite, 1);
    rig.catalog.set_filter(MediaFilter::Video, Some(&u1));
    assert_eq!(rig.catalog.items().len(), 4);
    assert_eq!(rig.catalog.rows().len(), 4);
    assert_eq!(rig.catalog.playable_count(), 2);

    rig.catalog
        .set_filter(MediaFilter::FavoritesOnly, Some(&u3));
    let fav_job = rig
        .catalog
        .begin_favorite_scan()
        .expect("favorite scan scheduled for plugin favorite");
    assert!(rig.catalog.finish_favorite_scan(fav_job.run(), Some(&u3)));
    assert_eq!(rig.catalog.items().len(), 1);
    assert_eq!(rig.catalog.items()[0].uri, u3);
    assert_eq!(rig.catalog.rows().len(), 1);
}
