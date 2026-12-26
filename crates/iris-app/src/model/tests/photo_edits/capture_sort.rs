use super::*;

fn stamp(path: &Path, date: &[u8; 19]) {
    // JPEG APP1 with IFD0 -> ExifIFD -> DateTimeOriginal, no pixel decode.
    let mut bytes = b"\xff\xd8\xff\xe1\0\x48Exif\0\0II*\0\x08\0\0\0".to_vec();
    bytes.extend(b"\x01\0\x69\x87\x04\0\x01\0\0\0\x1a\0\0\0\0\0\0\0");
    bytes.extend(b"\x01\0\x03\x90\x02\0\x14\0\0\0\x2c\0\0\0\0\0\0\0");
    bytes.extend(date);
    bytes.extend([0, 0xff, 0xd9]);
    std::fs::write(path, bytes).unwrap();
}

fn sort(app: &mut App, order: SortOrder) {
    let current = app.playback.session().current_media_uri();
    app.catalog.set_sort(
        SortBy::DateTaken,
        order,
        &app.plugins,
        current.as_ref(),
        None,
    );
}

#[test]
fn capture_order_drives_filtered_steps_and_auto_advance_but_not_the_queue() {
    let dir = TempAppDir::new("capture-steps");
    let mut app = album(&dir);
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.join(name));
    stamp(&a, b"2024:01:02 12:00:00");
    stamp(&b, b"2023:01:02 12:00:00");
    stamp(&c, b"2025:01:02 12:00:00");
    sort(&mut app, SortOrder::Asc);
    let job = app.catalog_mut().begin_capture_sort().unwrap();
    assert!(app.catalog_mut().begin_capture_sort().is_none());
    app.set_search_query(".jpg".into());
    filter(&mut app, Rating::Unrated, Color::Any);
    app.begin_local_open(Some(b.clone()));
    assert!(app.finish_capture_sort(job.run()));
    assert_eq!(
        app.catalog.photo_uris(),
        &[
            MediaUri::Local(b.clone()),
            MediaUri::Local(a.clone()),
            MediaUri::Local(c.clone()),
        ]
    );
    assert_eq!(app.catalog.filmstrip_index(), 1); // committed a
    assert_eq!(app.selected_photo_index(), Some(0)); // pending b
    assert_eq!(
        destination(app.photo_step_target(1)),
        Some(MediaUri::from(a.clone()))
    );
    app.cancel_in_flight_media_loads();

    app.set_photo_auto_advance(true);
    assert_eq!(
        destination(rate(&mut app, 4).advance),
        Some(MediaUri::from(c.clone()))
    );
    assert_eq!(
        app.catalog.photo_uris(),
        &[MediaUri::Local(b.clone()), MediaUri::Local(c.clone())]
    );
    assert_eq!(
        destination(app.photo_step_target(-1)),
        Some(MediaUri::from(b.clone()))
    );
    assert_eq!(
        destination(app.photo_step_target(1)),
        Some(MediaUri::from(c))
    );
    assert!(app.catalog_mut().begin_capture_sort().is_none());

    filter(&mut app, Rating::Any, Color::Any);
    for name in ["a.jpg", "b.jpg", "c.jpg"] {
        assert!(app.push_queue_item(QueueItem::new(
            MediaUri::from(dir.join(name)),
            name,
            Kind::Photo
        )));
    }
    app.set_queue_order(QueueOrder::Sequential);
    assert_eq!(
        destination(app.photo_step_target(1)),
        Some(MediaUri::from(b))
    );
    assert_eq!(
        app.catalog().queue_items_snapshot()[0].uri,
        MediaUri::from(a)
    );
}

#[test]
fn capture_sort_rejects_stale_results_and_refreshes_same_name_replacements() {
    let dir = TempAppDir::new("capture-epoch");
    let mut app = album(&dir);
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.join(name));
    stamp(&a, b"2025:02:29 00:00:00"); // impossible date
    stamp(&b, b"2024:02:29 20:00:00");
    stamp(&c, b"2024:02:29 20:00:00");
    sort(&mut app, SortOrder::Asc);
    let old = app.catalog_mut().begin_capture_sort().unwrap().run();
    sort(&mut app, SortOrder::Desc);
    let job = app.catalog_mut().begin_capture_sort().unwrap();
    assert!(!app.finish_capture_sort(old));
    // Reopening the same cached parent bumps the navigation generation,
    // but must neither cancel this pass nor schedule another for every photo.
    let snapshot = app.catalog.local_dir().clone();
    app.catalog.install_local_directory(snapshot.clone());
    app.rebuild_directory_rows();
    assert!(app.finish_capture_sort(job.run()));
    assert_eq!(
        app.catalog.photo_uris(),
        &[
            MediaUri::Local(b.clone()),
            MediaUri::Local(c.clone()),
            MediaUri::Local(a.clone()),
        ]
    );
    assert!(app.catalog_mut().begin_capture_sort().is_none());
    sort(&mut app, SortOrder::Asc);
    let asc = app.catalog_mut().begin_capture_sort().unwrap().run();
    assert!(app.finish_capture_sort(asc));
    assert_eq!(
        app.catalog.photo_uris(),
        &[
            MediaUri::Local(b.clone()),
            MediaUri::Local(c.clone()),
            MediaUri::Local(a.clone()),
        ]
    );

    // The directory entries can have identical length and coarse mtime.
    stamp(&a, b"2024:02:29 19:59:59");
    let (ticket, generation) = app.begin_local_directory_refresh().unwrap();
    let scan = iris_core::library::ScanResult {
        entries: snapshot.entries,
        subfolders: snapshot.subfolders,
    };
    assert!(app.finish_local_directory_refresh(
        &ticket,
        crate::catalog::LocalRefreshOutcome::Local(scan),
        generation
    ));
    let refreshed = app.catalog_mut().begin_capture_sort().unwrap().run();
    app.finish_capture_sort(refreshed);
    assert_eq!(
        app.catalog.photo_uris(),
        &[MediaUri::Local(a), MediaUri::Local(b), MediaUri::Local(c)]
    );

    sort(&mut app, SortOrder::Desc);
    let stale = app.catalog_mut().begin_capture_sort().unwrap().run();
    app.set_privacy_mode(true);
    assert!(!app.finish_capture_sort(stale));
    let private = app.catalog_mut().begin_capture_sort().unwrap().run();
    app.set_privacy_mode(false);
    assert!(!app.finish_capture_sort(private));
    let old_dir = app.catalog_mut().begin_capture_sort().unwrap().run();
    app.catalog
        .install_local_directory(LocalDirectory::default());
    app.rebuild_directory_rows();
    assert!(!app.finish_capture_sort(old_dir));
    assert!(app.catalog.photo_uris().is_empty());
}
