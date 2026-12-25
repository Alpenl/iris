//! End-to-end headless archive pass-through tests (`AppModel<Session>` + real `.zip`/`.cbz`
//! archives): natural ordering, sidebar/catalog browsing, filmstrip & prefetch, slideshow,
//! read-only guards, private staging cleanup on switch/stop/shutdown, and fail-closed
//! encrypted/corrupt/traversal error handling.

use std::io::Write;

use super::*;
use crate::{BookmarkAction, DirRow, LocalOpenIntent, MediaOpenCommit, resolve_queue_paths};
use iris_core::locale::UiLocale;
use iris_core::player::{Session, prepare, prepare_archive};
use iris_core::store::AnnotationError;
use zip::write::SimpleFileOptions;

// A valid 16 × 10 RGB PNG.
const PNG_16X10: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 16, 0, 0, 0, 10, 8, 2,
    0, 0, 0, 50, 220, 73, 203, 0, 0, 0, 20, 73, 68, 65, 84, 120, 156, 99, 152, 146, 168, 74, 18,
    98, 24, 213, 48, 52, 53, 0, 0, 254, 98, 176, 65, 217, 35, 84, 0, 0, 0, 0, 0, 73, 69, 78, 68,
    174, 66, 96, 130,
];

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in entries {
        writer.start_file(*name, opts).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}

fn write_encrypted_zip(path: &Path) {
    // Write a valid ZIP then flip bit 0 (encrypted) in both the local file header
    // and the central directory header so zip reports UnsupportedArchive("Password required").
    write_zip(path, &[("secret.png", PNG_16X10)]);
    let mut bytes = std::fs::read(path).unwrap();
    // Local file header general purpose bit flag at offset 6..8.
    bytes[6] |= 0x01;
    // Central directory header signature PK\x01\x02 -> flags at +8..+10.
    let cd_pos = bytes
        .windows(4)
        .position(|w| w == b"PK\x01\x02")
        .expect("central directory signature");
    bytes[cd_pos + 8] |= 0x01;
    std::fs::write(path, bytes).unwrap();
}

fn build_headless_app(dir: &TempAppDir) -> AppModel<Session> {
    let (parts, _, _, _) = build_test_app_model(dir, Rc::default());
    let (player, _rx) =
        PlaybackOrchestrator::open_window(Session::new_headless(true).unwrap(), Instant::now())
            .unwrap();
    let mut app = AppModel::from_parts(player, parts.catalog, parts.plugins, parts.workbench);
    app.apply_startup_session_settings();
    app
}

#[test]
fn archive_photo_browsing_natural_order_filmstrip_bookmarks_queue_and_read_only_guards() {
    let dir = TempAppDir::new("archive-photo-browse");
    let cbz = dir.join("comic_vol1.cbz");
    write_zip(
        &cbz,
        &[
            ("page_10.png", PNG_16X10),
            ("page_2.png", PNG_16X10),
            ("page_1.png", PNG_16X10),
            ("bonus/extra.png", PNG_16X10),
            ("__MACOSX/._page_1.png", PNG_16X10),
            ("notes.txt", b"ignored"),
        ],
    );

    // 1. Local directory scan surfaces `.cbz` alongside folders so Browse sidebar opens it.
    let scan = iris_core::library::scan_local_or_share(&dir.path);
    assert!(
        scan.subfolders.iter().any(|f| f.path == cbz),
        "archive must appear in local folder scan subfolders"
    );

    let mut app = build_headless_app(&dir);

    // 2. Opening the `.cbz` via `prepare(&cbz, None)` indexes entries and loads the first photo
    //    natively in memory with ZERO temp files written inside `dir`.
    let before_entries: BTreeSet<_> = std::fs::read_dir(&dir.path)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    let gen1 = app.begin_local_open(Some(cbz.clone()));
    let mut prepared = prepare(&cbz, None).expect("prepare cbz archive");
    assert!(prepared.archive_photo_bytes().is_some());
    assert!(prepared.select_native_photo((16, 10)));
    let commit =
        app.commit_prepared_local_open(gen1, Ok(prepared), LocalOpenIntent::Select, Instant::now());
    assert!(
        matches!(commit, MediaOpenCommit::Opened { .. }),
        "expected Opened, got {commit:?}"
    );
    let after_entries: BTreeSet<_> = std::fs::read_dir(&dir.path)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        before_entries, after_entries,
        "photo archive open must not write any files into workspace directory"
    );

    // 3. Catalog transitions into ActiveSource::Archive with natural ordering & Up row.
    assert!(app.catalog().active_source().is_archive());
    assert_eq!(app.catalog().sidebar_header_title(), "comic_vol1.cbz");
    assert_eq!(
        app.catalog().rows().first(),
        Some(&DirRow::Up {
            parent_local: cbz.parent().map(Path::to_path_buf),
            parent_plugin: None,
        })
    );
    let item_names: Vec<_> = app
        .catalog()
        .items()
        .iter()
        .map(|item| item.name.as_str())
        .collect();
    assert_eq!(
        item_names,
        vec!["bonus/extra.png", "page_1.png", "page_2.png", "page_10.png"]
    );
    assert_eq!(app.catalog().photo_uris().len(), 4);
    assert_eq!(app.selected_photo_index(), Some(0));

    // 4. Stepping, filmstrip window, prefetch plan, and gallery listing all use MediaUri::Archive.
    let archive_path = app
        .catalog()
        .archive_dir()
        .expect("archive_dir installed")
        .archive_path()
        .to_path_buf();
    let page1_uri = MediaUri::archive(&archive_path, "page_1.png");
    let page10_uri = MediaUri::archive(&archive_path, "page_10.png");
    assert!(matches!(
        app.photo_step_target(1),
        Some(StepAction::OpenMediaUri {
            replay: None,
            uri,
            title: None,
        }) if uri == page1_uri
    ));
    assert!(matches!(
        app.photo_step_target(-1),
        Some(StepAction::OpenMediaUri {
            replay: None,
            uri,
            title: None,
        }) if uri == page10_uri
    ));
    assert!(app.photo_filmstrip_available());
    let filmstrip = app.prioritized_filmstrip_window();
    assert_eq!(filmstrip.len(), 4);
    assert!(filmstrip.iter().all(MediaUri::is_archive));
    let plan = app
        .catalog()
        .photo_prefetch_plan(1, crate::catalog::DEFAULT_PHOTO_CACHE_BYTES, &[]);
    assert!(plan.targets.iter().all(|slot| slot.uri.is_archive()));

    // 5. Stepping to page_1.png via begin_archive_open + cached ArchiveDirectory works seamlessly.
    let cached = app
        .catalog()
        .cached_archive_scan(&archive_path)
        .expect("cached ArchiveDirectory available");
    let gen2 = app.begin_archive_open(page1_uri.clone());
    assert_eq!(app.selected_photo_index(), Some(1));
    let mut prep2 = prepare_archive(&archive_path, Some("page_1.png"), Some(cached)).unwrap();
    assert!(prep2.select_native_photo((16, 10)));
    let commit2 =
        app.commit_prepared_local_open(gen2, Ok(prep2), LocalOpenIntent::Select, Instant::now());
    assert!(matches!(commit2, MediaOpenCommit::Opened { .. }));
    assert_eq!(
        app.playback().view().current_media_uri().as_ref(),
        Some(&page1_uri)
    );

    // 6. Strictly read-only: annotations, culling, and local export are disabled on archive items.
    assert!(!app.can_access_photo_annotations());
    assert!(!app.can_cull_photos());
    assert!(app.filtered_local_photos().is_empty());
    assert_eq!(app.filtered_photos().len(), 4);
    assert!(
        app.begin_host_annotation(Some(AnnotationEdit::Rating { rating: 5 }))
            .is_err()
    );
    let target = app
        .catalog()
        .store()
        .annotation_target()
        .expect("annotation target");
    let archive_uris = [page1_uri.clone()];
    assert!(matches!(
        target.transact(
            Some((&archive_uris, &AnnotationEdit::Rating { rating: 3 })),
            "host",
            |_, _| Ok(Arc::new(())),
            || Ok(()),
        ),
        Err(AnnotationError::Denied)
    ));

    // 7. Bookmarks pin the backing `.cbz` path and open it back as OpenLocal; queue expands entries.
    let bm = app.pin_current_location().expect("pin archive bookmark");
    assert_eq!(bm.uri, MediaUri::Local(archive_path.clone()));
    let (bm_action, _) = app.prepare_open_bookmark(&bm);
    assert_eq!(bm_action, BookmarkAction::OpenLocal(archive_path.clone()));
    let queue_items = resolve_queue_paths(vec![cbz]);
    assert_eq!(queue_items.len(), 4);
    assert!(queue_items.iter().all(|q| q.uri.is_archive()));

    app.playback.shutdown();
}

#[test]
fn archive_staged_media_cleans_up_private_temp_dir_on_switch_stop_and_shutdown() {
    let dir = TempAppDir::new("archive-staging-cleanup");
    let zip_path = dir.join("clips.zip");
    write_zip(
        &zip_path,
        &[
            ("ep01.mp4", b"not-a-real-mp4-header-but-staged"),
            ("ep01.srt", b"1\n00:00:00,000 --> 00:00:01,000\nHello\n"),
            ("ep02.mp3", b"ID3fake-audio-payload"),
            ("cover.png", PNG_16X10),
        ],
    );

    let mut app = build_headless_app(&dir);

    // 1. Prepare & open timed video entry -> private staged directory exists with opaque names.
    let prepared_video = prepare_archive(&zip_path, Some("ep01.mp4"), None).unwrap();
    let staging = prepared_video
        .archive_staging()
        .expect("timed media must carry ArchiveStaging");
    let staged_media = staging.media_path.clone();
    let staged_root = staged_media
        .parent()
        .expect("staged media parent temp dir")
        .to_path_buf();
    assert!(staged_media.exists());
    assert_eq!(
        staged_media.file_name().and_then(|n| n.to_str()),
        Some("media.mp4"),
        "staged media must use opaque filename, never raw archive entry name"
    );
    assert_eq!(staging.subtitles.len(), 1);
    assert_eq!(
        staging.subtitles[0]
            .path
            .file_name()
            .and_then(|n| n.to_str()),
        Some("sub_00.srt")
    );

    let gen1 = app.begin_archive_open(MediaUri::archive(&zip_path, "ep01.mp4"));
    let _ = app.commit_prepared_local_open(
        gen1,
        Ok(prepared_video),
        LocalOpenIntent::Select,
        Instant::now(),
    );

    // 2. Switching to an archive photo must immediately delete the previous staged directory!
    let mut prepared_photo = prepare_archive(&zip_path, Some("cover.png"), None).unwrap();
    assert!(prepared_photo.archive_staging().is_none());
    assert!(prepared_photo.select_native_photo((16, 10)));
    let gen2 = app.begin_archive_open(MediaUri::archive(&zip_path, "cover.png"));
    let commit2 = app.commit_prepared_local_open(
        gen2,
        Ok(prepared_photo),
        LocalOpenIntent::Select,
        Instant::now(),
    );
    assert!(matches!(commit2, MediaOpenCommit::Opened { .. }));
    assert!(
        !staged_root.exists(),
        "switching away from archive video must delete staged temp dir: {}",
        staged_root.display()
    );

    // 3. Opening a second timed audio entry then shutting down must also delete its staged dir.
    let prepared_audio = prepare_archive(&zip_path, Some("ep02.mp3"), None).unwrap();
    let staged_audio_root = prepared_audio
        .archive_staging()
        .expect("audio entry must carry ArchiveStaging")
        .media_path
        .parent()
        .expect("staged audio parent temp dir")
        .to_path_buf();
    assert!(staged_audio_root.exists());
    let gen3 = app.begin_archive_open(MediaUri::archive(&zip_path, "ep02.mp3"));
    let _ = app.commit_prepared_local_open(
        gen3,
        Ok(prepared_audio),
        LocalOpenIntent::Select,
        Instant::now(),
    );

    app.playback.shutdown();
    assert!(
        !staged_audio_root.exists(),
        "session shutdown must delete staged archive temp dir: {}",
        staged_audio_root.display()
    );
}

#[test]
fn encrypted_corrupt_and_traversal_archives_fail_closed_with_localized_errors() {
    let dir = TempAppDir::new("archive-errors");

    // 1. Encrypted archive fails cleanly with localized message (no password dictionary).
    let enc = dir.join("locked.zip");
    write_encrypted_zip(&enc);
    let mut app = build_headless_app(&dir);
    for (locale, expected) in [
        (UiLocale::ZhHans, "暂不支持加密压缩包"),
        (UiLocale::En, "Encrypted archives are not supported"),
    ] {
        app.active_locale = locale;
        app.playback.set_locale(locale);
        let load_gen = app.begin_local_open(Some(enc.clone()));
        let commit = app.commit_prepared_local_open(
            load_gen,
            prepare(&enc, None),
            LocalOpenIntent::Select,
            Instant::now(),
        );
        match commit {
            MediaOpenCommit::Failed {
                message,
                is_error_toast,
                ..
            } => {
                assert!(is_error_toast);
                assert_eq!(message, expected);
            }
            other => panic!("expected Failed for encrypted archive, got {other:?}"),
        }
        assert!(app.catalog().active_source().is_local());
    }

    // 2. Corrupt / truncated archive fails closed.
    let corrupt = dir.join("broken.zip");
    std::fs::write(&corrupt, b"PK\x03\x04truncated-garbage").unwrap();
    let load_gen = app.begin_local_open(Some(corrupt.clone()));
    let commit = app.commit_prepared_local_open(
        load_gen,
        prepare(&corrupt, None),
        LocalOpenIntent::Select,
        Instant::now(),
    );
    assert!(matches!(
        commit,
        MediaOpenCommit::Failed {
            is_error_toast: true,
            ..
        }
    ));

    // 3. Archive with path traversal entry fails closed.
    let traversal = dir.join("evil.cbz");
    write_zip(&traversal, &[("../escape.png", PNG_16X10)]);
    let load_gen = app.begin_local_open(Some(traversal.clone()));
    let commit = app.commit_prepared_local_open(
        load_gen,
        prepare(&traversal, None),
        LocalOpenIntent::Select,
        Instant::now(),
    );
    assert!(matches!(
        commit,
        MediaOpenCommit::Failed {
            is_error_toast: true,
            ..
        }
    ));
    assert!(app.catalog().active_source().is_local());

    app.playback.shutdown();
}
