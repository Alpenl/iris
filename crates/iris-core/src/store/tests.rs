use super::recent::MAX_RECENT;
use super::{MAX_RECORDS, Record, RecordEdit, Records, Store, prune_records, push_hex};
use crate::fs_util;
use crate::media_uri::MediaUri;
use crate::test_util::TestDir;
use std::collections::BTreeMap;
use std::path::Path;

fn hex_str(s: &str) -> String {
    let mut out = String::new();
    push_hex(s.as_bytes(), &mut out);
    out
}

#[test]
fn scrub_current_files_even_past_the_recent_limit() {
    let dir = TestDir::new("store-scrub-past-limit");
    let key = hex_str("https://cdn.test/video?ticket=secret");
    let mut recent = String::new();
    for i in 0..MAX_RECENT {
        push_hex(format!("file-{i}.mkv").as_bytes(), &mut recent);
        recent.push('\n');
    }
    recent.push_str(&key);
    std::fs::write(dir.join("recent.tsv"), recent).unwrap();
    std::fs::write(dir.join("records.tsv"), format!("{key}\t1\t10\t20\n")).unwrap();
    let store = Store::load_from_dir(dir.path());
    assert_eq!(store.recent().len(), MAX_RECENT);
    assert!(store.records().is_empty());
    assert!(
        !std::fs::read_to_string(dir.join("recent.tsv"))
            .unwrap()
            .contains(&key)
    );
    assert!(std::fs::read(dir.join("records.tsv")).unwrap().is_empty());
}

#[test]
fn recent_validates_public_rows_before_deduplication_and_truncation() {
    let first = hex_str("first.mp4");
    let title = hex_str("First");
    let prefix = format!("{first}\t{title}\tfuture\tdata\n");
    let full = (1..MAX_RECENT).fold(prefix.clone(), |mut text, i| {
        push_hex(format!("clip-{i}.mp4").as_bytes(), &mut text);
        text.push('\n');
        text
    });
    for (start, key) in [(&prefix, first.clone()), (&full, hex_str("last.mp4"))] {
        for suffix in ["\tzz", "\t\tfuture\0column", "\t"] {
            let dir = TestDir::new("recent-invalid-discarded");
            let path = dir.join("recent.tsv");
            let original = format!("{start}{key}{suffix}\n");
            std::fs::write(&path, &original).unwrap();
            let mut store = Store::load_from_dir(dir.path());
            assert!(store.is_recent_write_blocked());
            assert_eq!(
                store.recent_title(&MediaUri::parse("first.mp4")),
                Some("First")
            );
            store.push_recent(&MediaUri::parse("new.mp4"));
            store.save_on_shutdown();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
    }

    let dir = TestDir::new("recent-valid-duplicate");
    let path = dir.join("recent.tsv");
    std::fs::write(
        &path,
        format!("{prefix}{first}\t{}\tsecond\n", hex_str("Duplicate")),
    )
    .unwrap();
    let store = Store::load_from_dir(dir.path());
    assert!(!store.is_recent_write_blocked());
    assert_eq!(std::fs::read_to_string(path).unwrap(), prefix);
}

#[test]
fn recent_alias_promotion_keeps_the_original_row_and_sibling_title() {
    let dir = TestDir::new("recent-alias-promote");
    let path = dir.join("recent.tsv");
    let original = MediaUri::parse("folder/./clip.mp4");
    let alias = MediaUri::parse("folder/clip.mp4");
    assert_eq!(original, alias);
    assert_ne!(original.to_uri_string(), alias.to_uri_string());
    let front = format!("{}\n", hex_str("front.mp4"));
    let row = |title: &str| {
        format!(
            "{}\t{}\tfuture\t42\n",
            hex_str("folder/./clip.mp4"),
            hex_str(title)
        )
    };
    let duplicate = format!(
        "{}\t{}\tother\n",
        hex_str("folder/clip.mp4"),
        hex_str("Unused")
    );
    std::fs::write(&path, format!("{front}{}{duplicate}", row("Old"))).unwrap();
    let mut stale = Store::load_from_dir(dir.path());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("{front}{}", row("Old"))
    );

    let mut sibling = Store::load_from_dir(dir.path());
    sibling.push_recent_with_title(&original, Some("Sibling"));
    sibling.push_recent(&MediaUri::parse("front.mp4"));
    stale.push_recent(&alias);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("{}{front}", row("Sibling"))
    );
    assert_eq!(stale.recent_title(&original), Some("Sibling"));
    assert_eq!(stale.recent_title(&alias), Some("Sibling"));
    assert!(stale.remove_recent(&alias));
    stale.push_recent(&alias);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("{}\n{front}", hex_str("folder/clip.mp4"))
    );
}

#[test]
fn recent_reopen_after_contended_removal_does_not_restore_deleted_metadata() {
    for (sibling_changed, evicted) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = TestDir::new("recent-locked-reopen");
        let path = dir.join("recent.tsv");
        let original = MediaUri::parse("folder/./clip.mp4");
        let alias = MediaUri::parse("folder/clip.mp4");
        let row = |title: &str| {
            format!(
                "{}\t{}\tfuture\t42\n",
                hex_str("folder/./clip.mp4"),
                hex_str(title)
            )
        };
        let other = format!("{}\t\tfuture\tkeep\n", hex_str("other.mp4"));
        std::fs::write(&path, format!("{}{other}", row("Old"))).unwrap();
        let mut store = Store::load_from_dir(dir.path());
        let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
        assert!(store.remove_recent(&original));
        store.push_recent(&alias);
        if evicted {
            // Force the reopen out of the bounded list, then make room for one
            // on-disk row. The original delete must not target a newer record.
            let extra = |i| MediaUri::parse(&format!("new-{i}.mp4"));
            for i in 0..MAX_RECENT {
                store.push_recent(&extra(i));
            }
            assert!(store.remove_recent(&extra(0)));
        }
        assert!(store.is_dirty());
        assert_eq!(store.recent_title(&alias), None);
        drop(lock);
        if sibling_changed {
            Store::load_from_dir(dir.path()).push_recent_with_title(&original, Some("Sibling"));
        }
        store.save();
        assert!(!store.is_dirty());
        let saved = std::fs::read_to_string(path).unwrap();
        if evicted {
            assert_eq!(store.recent().len(), MAX_RECENT);
            let tail = if sibling_changed {
                row("Sibling")
            } else {
                other
            };
            assert!(saved.ends_with(&tail));
        } else {
            let first = if sibling_changed {
                row("Sibling")
            } else {
                format!("{}\n", hex_str("folder/clip.mp4"))
            };
            assert_eq!(saved, format!("{first}{other}"));
        }
        assert_eq!(
            store.recent_title(&alias),
            sibling_changed.then_some("Sibling")
        );
    }
}

#[test]
fn recent_alias_retry_preserves_a_tail_row_promoted_within_the_same_batch() {
    let dir = TestDir::new("recent-alias-retry");
    let path = dir.join("recent.tsv");
    let tail = format!(
        "{}\t{}\tmeta\t42\n",
        hex_str("folder/./clip.mp4"),
        hex_str("Label")
    );
    let head = (0..MAX_RECENT - 1)
        .map(|i| format!("{}\n", hex_str(&format!("{i}.mp4"))))
        .collect::<Vec<_>>();
    let before = format!("{}{tail}", head.concat());
    std::fs::write(&path, &before).unwrap();
    let mut store = Store::load_from_dir(dir.path());
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    store.push_recent(&MediaUri::parse("new.mp4"));
    store.push_recent(&MediaUri::parse("folder/clip.mp4"));
    assert_eq!(store.recent().len(), MAX_RECENT);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    drop(lock);
    store.save();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!(
            "{tail}{}\n{}",
            hex_str("new.mp4"),
            head[..MAX_RECENT - 2].concat()
        )
    );
}

#[test]
fn recent_alias_updates_the_front_title_and_protects_corrupt_duplicate_columns() {
    let dir = TestDir::new("recent-alias-update");
    let path = dir.join("recent.tsv");
    let key = hex_str("folder//clip.mp4");
    let alias = MediaUri::parse("folder/clip.mp4");
    std::fs::write(&path, format!("{key}\t\tmeta\t42\n")).unwrap();
    let mut store = Store::load_from_dir(dir.path());
    store.push_recent_with_title(&alias, Some("New"));
    let updated = format!("{key}\t{}\tmeta\t42\n", hex_str("New"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), updated);
    assert_eq!(store.recent_title(&alias), Some("New"));

    let damaged = format!("{updated}{}\t\tbad\0column\n", hex_str("folder/clip.mp4"));
    std::fs::write(&path, &damaged).unwrap();
    store.push_recent_with_title(&alias, Some("Blocked"));
    assert!(store.is_recent_write_blocked());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
}

#[test]
fn session_only_links_never_become_records_or_history() {
    let dir = TestDir::new("store-privacy");
    let mut store = Store::load_from_dir(dir.path());
    for raw in [
        "https://user:password@example.test/clip.mp4",
        "https://bearer@example.test/clip.mp4",
        "https://example.test/clip.mp4?provider-specific-field=private",
        "https://example.test/clip.mp4#access=private",
    ] {
        let uri = MediaUri::parse(raw);
        store.push_recent(&uri);
        assert!(!store.remember(&uri, 40., 120., false));
        assert!(!store.toggle_favorite(&uri));
    }
    assert!(store.recent().is_empty());
    assert!(store.records().is_empty());
    assert!(!store.is_dirty());
    assert!(!dir.join("records.tsv").exists());
    assert!(!dir.join("recent.tsv").exists());
    let public = MediaUri::parse("https://example.test/public/clip.mp4");
    store.push_recent(&public);
    assert!(store.remember(&public, 40., 120., false));
    assert!(store.toggle_favorite(&public));
    let reopened = Store::load_from_dir(dir.path());
    assert_eq!(reopened.recent(), std::slice::from_ref(&public));
    assert_eq!(reopened.resume(&public), 40.);
    assert!(reopened.is_favorite(&public));
}

#[test]
fn nul_paths_never_enter_recent_or_playback_records() {
    let dir = TestDir::new("store-nul-path");
    let mut store = Store::load_from_dir(dir.path());
    for uri in [
        MediaUri::archive(dir.join("a\0b.zip"), "clip.mp4"),
        MediaUri::Local(dir.join("a\0b.mp4")),
    ] {
        store.push_recent(&uri);
        assert!(!store.remember(&uri, 40., 120., false));
        assert!(!store.toggle_favorite(&uri));
    }
    assert!(store.recent().is_empty());
    assert!(store.records().is_empty());
    assert!(!dir.join("records.tsv").exists());
    assert!(!dir.join("recent.tsv").exists());
}

#[test]
fn recent_rejects_bidi_uri_components_before_hex_roundtrip() {
    let dir = TestDir::new("store-recent-uri-controls");
    let mut store = Store::load_from_dir(dir.path());
    let bidi = MediaUri::Plugin {
        plugin_id: "plugin".into(),
        source_id: "source".into(),
        entry_id: "entry\u{202e}".into(),
    };
    store.push_recent(&bidi);
    assert!(store.recent().is_empty());
    assert!(!dir.join("recent.tsv").exists());

    let encoded = hex_str("iris-plugin://plugin/source/entry%E2%80%AE");
    std::fs::write(dir.join("recent.tsv"), format!("{encoded}\n")).unwrap();
    let loaded = Store::load_from_dir(dir.path());
    assert!(loaded.is_recent_write_blocked());
    assert!(loaded.recent().is_empty());
    assert_eq!(
        std::fs::read_to_string(dir.join("recent.tsv")).unwrap(),
        format!("{encoded}\n")
    );

    let records_dir = TestDir::new("store-record-uri-controls");
    let record = format!("{encoded}\t1\t10.000\t100.000\n");
    std::fs::write(records_dir.join("records.tsv"), &record).unwrap();
    let mut records_store = Store::load_from_dir(records_dir.path());
    assert!(records_store.is_records_write_blocked());
    assert!(records_store.records().is_empty());
    assert!(!records_store.toggle_favorite(&bidi));
    assert!(!records_store.remember(&bidi, 10., 100., false));
    assert_eq!(
        std::fs::read_to_string(records_dir.join("records.tsv")).unwrap(),
        record
    );
}

#[cfg(unix)]
#[test]
fn symlinked_tsv_files_are_rejected_without_following_targets() {
    let dir = TestDir::new("store-symlinked-tsv");
    let record_target = dir.join("records-target.tsv");
    let recent_target = dir.join("recent-target.tsv");
    let record = hex_str("https://example.com/clip.mp4");
    let record_bytes = format!("{record}\t1\t10\t100\n").into_bytes();
    let recent_bytes = format!("{record}\n").into_bytes();
    std::fs::write(&record_target, &record_bytes).unwrap();
    std::fs::write(&recent_target, &recent_bytes).unwrap();
    std::os::unix::fs::symlink(&record_target, dir.join("records.tsv")).unwrap();
    std::os::unix::fs::symlink(&recent_target, dir.join("recent.tsv")).unwrap();

    let store = Store::load_from_dir(dir.path());
    assert!(store.is_records_write_blocked());
    assert!(store.is_recent_write_blocked());
    assert_eq!(std::fs::read(&record_target).unwrap(), record_bytes);
    assert_eq!(std::fs::read(&recent_target).unwrap(), recent_bytes);
}

#[test]
fn scrub_existing_files_before_clear() {
    let dir = TestDir::new("store-scrub");
    let unsafe_key = hex_str("https://a.test/1?ticket=private");
    let plugin = MediaUri::parse("iris-plugin://provider/source/item");
    let stable = hex_str(&plugin.to_uri_string());
    std::fs::write(
        dir.join("records.tsv"),
        format!("{stable}\t1\t30\t90\n{unsafe_key}\t1\t20\t100\n"),
    )
    .unwrap();
    std::fs::write(dir.join("recent.tsv"), format!("{stable}\n{unsafe_key}\n")).unwrap();
    let mut store = Store::load_from_dir(dir.path());
    assert_eq!(store.records().len(), 1);
    assert_eq!(store.recent(), std::slice::from_ref(&plugin));
    assert!(store.is_favorite(&plugin));
    for filename in ["records.tsv", "recent.tsv"] {
        let contents = std::fs::read_to_string(dir.join(filename)).unwrap();
        assert!(contents.contains(&stable));
        assert!(!contents.contains(unsafe_key.as_str()));
    }
    store.clear_recent().unwrap();
    assert!(store.remove_favorite(&plugin));
    assert!(store.reset_progress(&plugin).unwrap());
    let reopened = Store::load_from_dir(dir.path());
    assert!(reopened.records().is_empty());
    assert!(reopened.recent().is_empty());
}

#[test]
fn failed_flush_retains_edits_and_preserves_previous_data() {
    let dir = TestDir::new("store-retry");
    let first = MediaUri::parse("first.mkv");
    let second = MediaUri::parse("second.mkv");
    let mut store = Store::load_from_dir(dir.path());
    assert!(store.toggle_favorite(&first));
    store.push_recent(&first);
    // Make the existing files unreadable as TSV without permission tricks or sleeps.
    for file in ["records", "recent"] {
        let path = dir.join(format!("{file}.tsv"));
        std::fs::rename(&path, dir.join(file)).unwrap();
        std::fs::create_dir(path).unwrap();
    }
    assert!(store.remember(&second, 30., 90., false));
    store.push_recent(&second);
    assert!(store.is_dirty());
    assert!(store.remember(&second, 45., 90., false));
    for file in ["records", "recent"] {
        let path = dir.join(format!("{file}.tsv"));
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(dir.join(file), path).unwrap();
    }
    store.save();
    assert!(!store.is_dirty());
    let reopened = Store::load_from_dir(dir.path());
    assert!(reopened.is_favorite(&first));
    assert_eq!(reopened.resume(&second), 45.);
    assert_eq!(reopened.recent(), &[second, first]);
}

#[test]
fn remember_rejects_out_of_duration_samples_after_existing_progress() {
    let dir = TestDir::new("store-progress-range");
    let clip = MediaUri::parse("range.mkv");
    let mut store = Store::load_from_dir(dir.path());
    assert!(store.remember(&clip, 20., 100., false));
    assert_eq!(store.resume(&clip), 20.);

    // Existing records used to bypass the near-EOF guard and accept positions
    // beyond duration, which could poison the persisted resume point.
    assert!(!store.remember(&clip, 200., 100., false));
    assert!(!store.remember(&clip, 96., 100., false));
    assert_eq!(store.resume(&clip), 20.);
    assert_eq!(
        store.records().get(&clip.to_uri_string()).unwrap().position,
        20.
    );
}

#[test]
fn stale_instances_merge_fields_and_never_restore_unrelated_deletes() {
    let dir = TestDir::new("store-merge");
    let x = MediaUri::parse("x.mkv");
    let y = MediaUri::parse("y.mkv");
    let mut a = Store::load_from_dir(dir.path());
    let mut b = Store::load_from_dir(dir.path());
    assert!(a.remember(&x, 30., 100., false));
    assert!(b.toggle_favorite(&x));
    a.save();
    assert!(a.is_favorite(&x));
    assert!(b.toggle_favorite(&y));
    assert_eq!(b.resume(&x), 30.);
    a.push_recent(&x);
    b.push_recent(&y);
    assert_eq!(b.recent(), &[y.clone(), x.clone()]);
    b.clear_recent().unwrap();
    a.push_recent(&y);
    assert!(b.reset_progress(&x).unwrap());
    assert!(b.remove_favorite(&x));
    assert!(a.remember(&y, 50., 100., false));
    a.save();
    let reopened = Store::load_from_dir(dir.path());
    assert!(!reopened.records().contains_key(&x.to_uri_string()));
    assert_eq!(reopened.recent(), std::slice::from_ref(&y));
    assert!(reopened.is_favorite(&y));
    assert_eq!(reopened.resume(&y), 50.);
}

#[test]
fn removing_a_favorite_without_progress_preserves_a_siblings_first_play() {
    let dir = TestDir::new("store-first-play-unfavorite");
    let clip = MediaUri::parse("episode.mkv");
    let mut sibling = Store::load_from_dir(dir.path());
    assert!(sibling.toggle_favorite(&clip));
    let mut player = Store::load_from_dir(dir.path());
    assert!(player.remember(&clip, 25., 100., false));
    let queued = player.prepare_progress_flush().unwrap();
    assert!(sibling.remove_favorite(&clip));

    player.refresh_from_disk();
    let receipt = queued.run();
    assert_eq!(receipt.outcome, super::ProgressFlushOutcome::Cancelled);
    player.finish_progress_flush(receipt);
    let reopened = Store::load_from_dir(dir.path());
    assert!(!reopened.is_favorite(&clip));
    assert_eq!(reopened.resume(&clip), 25.);
}

#[test]
fn progress_pending_before_another_instances_reset_does_not_undo_it() {
    let dir = TestDir::new("store-pending-reset");
    let x = MediaUri::parse("episode.mkv");
    let mut first = Store::load_from_dir(dir.path());
    assert!(first.remember(&x, 30., 100., false));
    first.save();
    let mut second = Store::load_from_dir(dir.path());
    assert!(first.remember(&x, 35., 100., false));
    assert!(second.reset_progress(&x).unwrap());
    first.save();
    assert_eq!(first.resume(&x), 0.);
    assert!(Store::load_from_dir(dir.path()).records().is_empty());
}

#[test]
fn repeated_pause_cannot_overwrite_a_sibling_resume_point_or_coverage() {
    for (peer_position, peer_duration, background) in [
        (55., 100., false),
        (10., 100., false),
        (55., 200., false),
        (55., 100., true),
    ] {
        let dir = TestDir::new("store-sibling-pause");
        let clip = MediaUri::parse("episode.mp4");
        let mut player = Store::load_from_dir(dir.path());
        player.bind_playback_record(Some(&clip));
        assert!(player.remember(&clip, 30., 100., false));
        let pending = background.then(|| player.prepare_progress_flush().unwrap());
        if !background {
            player.save();
        }
        let mut peer = Store::load_from_dir(dir.path());
        peer.bind_playback_record(Some(&clip));
        peer.watch_interval(peer_position - 1., peer_position, peer_duration);
        assert!(peer.remember(&clip, peer_position, peer_duration, false));
        peer.save();
        if let Some(flush) = pending {
            player.finish_progress_flush(flush.run());
        } else {
            player.refresh_from_disk();
        }
        assert_eq!(player.resume(&clip), peer_position);
        assert!(!player.remember(&clip, 30., 100., false));
        player.refresh_from_disk();
        assert!(!player.remember(&clip, 30.1, 100., false));
        player.save_on_shutdown();
        assert_eq!(Store::load_from_dir(dir.path()).records(), peer.records());

        // Seeking back to this exact position is a new user action.
        player.playback_advanced();
        assert!(player.remember(&clip, 30., 100., false));
        player.save();
        assert_eq!(Store::load_from_dir(dir.path()).resume(&clip), 30.);
    }
}

#[test]
fn a_different_exit_sample_still_persists_after_a_sibling_update() {
    for (position, duration) in [(7., 100.), (41., 100.), (30., 200.)] {
        let dir = TestDir::new("store-active-exit");
        let clip = MediaUri::parse("episode.mp4");
        let mut player = Store::load_from_dir(dir.path());
        player.bind_playback_record(Some(&clip));
        assert!(player.remember(&clip, 30., 100., false));
        player.save();
        let mut peer = Store::load_from_dir(dir.path());
        assert!(peer.remember(&clip, 55., 100., false));
        peer.save();
        player.refresh_from_disk();
        assert!(player.remember(&clip, position, duration, false));
        player.save_on_shutdown();
        let row = Store::load_from_dir(dir.path()).records()[&clip.to_uri_string()];
        assert_eq!((row.position, row.duration), (position, duration));
    }
}

#[test]
fn private_movement_cannot_rearm_cleared_progress_on_exit() {
    for favorite in [false, true] {
        let dir = TestDir::new("store-private-clear");
        let clip = MediaUri::parse("episode.mp4");
        let mut player = Store::load_from_dir(dir.path());
        player.bind_playback_record(Some(&clip));
        if favorite {
            assert!(player.toggle_favorite(&clip));
        }
        assert!(player.remember(&clip, 30., 100., false));
        player.save();
        assert!(
            Store::load_from_dir(dir.path())
                .reset_progress(&clip)
                .unwrap()
        );
        player.refresh_from_disk();
        player.suppress_playback_progress(true);
        player.playback_advanced();
        player.watch_interval(79., 80., 100.);
        player.suppress_playback_progress(false);
        assert!(!player.remember(&clip, 80., 100., false));
        player.save_on_shutdown();
        let disk = Store::load_from_dir(dir.path());
        assert_eq!(disk.is_favorite(&clip), favorite);
        assert_eq!(disk.watched_ratio(&clip), None);

        player.playback_advanced();
        player.watch_interval(80., 81., 100.);
        assert!(player.remember(&clip, 81., 100., false));
        player.save();
        let mut expected = super::Watched::default();
        expected.mark(80., 81., 100.);
        let row = Store::load_from_dir(dir.path()).records()[&clip.to_uri_string()];
        assert_eq!((row.position, row.watched), (81., expected));
    }
}

#[test]
fn a_paused_sample_stays_retired_across_import_and_later_sibling_progress() {
    let dir = TestDir::new("store-playback-import");
    let episode = MediaUri::parse("iris-plugin://iris.webdav/home/episode");
    let mut store = Store::load_from_dir(dir.path());
    store.bind_playback_record(Some(&episode));
    assert!(store.remember(&episode, 30., 100., false));
    store.save();
    let mut sibling = Store::load_from_dir(dir.path());
    assert!(sibling.reset_progress(&episode).unwrap());
    store.reload_imported_history(dir.path(), true, false);
    assert!(sibling.remember(&episode, 55., 100., false));
    sibling.save();
    store.refresh_from_disk();
    assert!(!store.remember(&episode, 30., 100., false));
    assert_eq!(store.resume(&episode), 55.);
    store.playback_advanced();
    assert!(store.remember(&episode, 30., 100., false));
}

#[test]
fn unified_store_roundtrips_local_and_plugin_tsvs() {
    let dir = TestDir::new("store-unified");

    let local_path = "/素材/hello\tworld\n100%.mp4";
    let local_uri = MediaUri::from(Path::new(local_path));
    let webdav_uri = MediaUri::Plugin {
        plugin_id: "iris.webdav".into(),
        source_id: "home-nas".into(),
        entry_id: "/Movies/Sci Fi/ep1.mkv".into(),
    };
    std::fs::write(
        dir.join("records.tsv"),
        format!(
            "{}\t1\t25.000\t100.000\n{}\t1\t30.000\t120.000\n",
            hex_str(&local_uri.to_uri_string()),
            hex_str(&webdav_uri.to_uri_string()),
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("recent.tsv"),
        format!(
            "{}\n{}\n",
            hex_str(&local_uri.to_uri_string()),
            hex_str(&webdav_uri.to_uri_string()),
        ),
    )
    .unwrap();

    let mut store = Store::load_from_dir(dir.path());
    assert!(store.is_favorite(&local_uri));
    assert_eq!(store.resume_path(Path::new(local_path)), 25.0);
    assert!(store.is_favorite(&webdav_uri));
    assert_eq!(store.progress_ratio(&webdav_uri), Some(0.25));
    assert_eq!(store.recent().len(), 2);

    // A synchronous flush acknowledges changes only after the write succeeds.
    let cloud_item = MediaUri::Plugin {
        plugin_id: "acme.cloud".into(),
        source_id: "drive".into(),
        entry_id: "ep2".into(),
    };
    assert!(store.remember(&cloud_item, 15.0, 60.0, false));
    assert!(store.is_dirty());
    store.save();
    assert!(!store.is_dirty());

    let mut reloaded = Store::load_from_dir(dir.path());
    assert!(reloaded.is_favorite(&webdav_uri));
    assert_eq!(reloaded.resume(&cloud_item), 15.0);

    // EOF persists 100% completion (`watched_ratio == 1.0`) while suppressing `resume` (`0.0`).
    assert!(reloaded.remember(&cloud_item, 60.0, 60.0, true));
    assert_eq!(reloaded.watched_ratio(&cloud_item), Some(1.0));
    assert_eq!(reloaded.progress_ratio(&cloud_item), None);
    assert_eq!(reloaded.resume(&cloud_item), 0.0);
    assert_eq!(reloaded.clear_progress().unwrap(), 3);
    assert!(reloaded.is_favorite(&webdav_uri));
    assert_eq!(reloaded.resume(&webdav_uri), 0.0);
    assert_eq!(reloaded.resume(&cloud_item), 0.0);
    assert_eq!(reloaded.watched_ratio(&cloud_item), None);
}

#[test]
fn oversized_history_drops_evicted_columns_but_keeps_the_last_duplicate_row() {
    let dir = TestDir::new("store-prune-future-columns");
    let path = dir.join("records.tsv");
    let id = |i| format!("clip-{i:05}.mp4");
    let key = |i| hex_str(&id(i));
    let mut player = Store::load_from_dir(dir.path());
    let reopened = MediaUri::parse(&id(0));
    assert!(player.remember(&reopened, 54., 120., false));

    let mut rows = String::new();
    let last = 2 * MAX_RECORDS;
    for i in 0..=last {
        rows.push_str(&format!("{}\t0\t12\t120\tfuture\t{i}\n", key(i)));
    }
    rows.push_str(&format!("{}\t0\t15\t120\tupdated\tvalue\n", key(last)));
    rows.push_str(&format!("{}\t0\t16\t120\n", key(last - 1)));
    std::fs::write(&path, rows).unwrap();

    let read = || {
        let mut records = Records::new();
        let mut extras = super::ExtraColumns::new();
        let result =
            Store::read_records(&path, &mut records, &mut extras, super::RecordSync::Save).unwrap();
        assert!(!result.corrupt);
        assert_eq!(records.len(), MAX_RECORDS);
        assert!(extras.keys().all(|k| records.contains_key(k)));
        assert_eq!(extras[&id(last)], "updated\tvalue");
        assert!(!extras.contains_key(&id(last - 1)));
        assert!(!extras.contains_key(&id(0)));
        records
    };
    assert!(!read().contains_key(&id(0)));
    player.save();
    assert_eq!(read()[&id(0)].position, 54.);
}

#[test]
fn record_pruning_retains_favorites_and_just_edited_progress() {
    let mut records = Records::new();
    let progress = Record {
        position: 10.,
        duration: 100.,
        ..Record::default()
    };
    for index in 0..MAX_RECORDS {
        records.insert(format!("clip-{index:04}.mp4"), progress);
    }
    records.insert(
        "a-favorite.mp4".into(),
        Record {
            favorite: true,
            ..Record::default()
        },
    );
    records.insert("a-new.mp4".into(), progress);
    let edits = BTreeMap::from([("a-new.mp4".into(), RecordEdit::default())]);
    assert_eq!(
        prune_records(&mut records, &edits),
        ["clip-0000.mp4", "clip-0001.mp4"]
    );
    assert_eq!(records.len(), MAX_RECORDS);
    assert!(records.contains_key("a-favorite.mp4"));
    assert!(records.contains_key("a-new.mp4"));
    assert!(!records.contains_key("clip-0000.mp4"));
    assert!(!records.contains_key("clip-0001.mp4"));
    assert!(records.contains_key("clip-0002.mp4"));
}

fn full_record_store(dir: &TestDir, first: &str) -> Store {
    let mut rows = hex_str("a-old.mp4");
    rows.push_str(first);
    for i in 1..MAX_RECORDS {
        let key = hex_str(&format!("favorite-{i}.mp4"));
        rows.push_str(&format!("{key}\t1\t0.000\t0.000\tfuture\n"));
    }
    std::fs::write(dir.path().join("records.tsv"), rows).unwrap();
    Store::load_from_dir(dir.path())
}

#[test]
fn progress_flush_reports_capacity_evictions_and_rebases_fresh_edits() {
    for old_progress in [false, true] {
        for during_flush in [false, true] {
            let dir = TestDir::new("store-flush-capacity");
            let old = MediaUri::parse("a-old.mp4");
            let new = MediaUri::parse("z-new.mp4");
            let evicted = if old_progress { &old } else { &new };
            let mut player = full_record_store(
                &dir,
                if old_progress {
                    "\t0\t14.000\t120.000\n"
                } else {
                    "\t1\t0.000\t0.000\n"
                },
            );
            player.bind_playback_record(Some(evicted));
            assert!(player.remember(&new, 45., 120., false));
            let flush = player.prepare_progress_flush().unwrap();
            if during_flush {
                assert!(player.remember(evicted, 54., 120., false));
            }
            let receipt = flush.run();
            assert!(receipt.is_committed());
            player.finish_progress_flush(receipt);
            let mut sibling = Store::load_from_dir(dir.path());
            assert_eq!(sibling.records().len(), MAX_RECORDS);
            assert_eq!(sibling.resume(evicted), 0.);
            assert_eq!(
                sibling.favorites().len(),
                MAX_RECORDS - usize::from(old_progress)
            );
            assert_eq!(player.is_dirty(), during_flush);
            if during_flush {
                assert_eq!(player.resume(evicted), 54.);
            } else {
                assert_eq!(player.records().len(), MAX_RECORDS);
                assert!(player.records() == sibling.records());
                let paused = if old_progress { 14. } else { 45. };
                assert!(!player.remember(evicted, paused, 120., false));
            }
            assert!(sibling.remove_favorite(&MediaUri::parse("favorite-1.mp4")));
            if !during_flush {
                player.playback_advanced();
                assert!(player.remember(evicted, 54., 120., false));
            }
            let receipt = player.prepare_progress_flush().unwrap().run();
            player.finish_progress_flush(receipt);
            let saved = Store::load_from_dir(dir.path());
            assert_eq!(saved.records().len(), MAX_RECORDS);
            assert_eq!(saved.resume(evicted), 54.);
            assert_eq!(player.resume(evicted), 54.);
            assert!(!player.is_dirty());
        }
    }
}

#[test]
fn capacity_eviction_does_not_hide_a_sibling_reset_or_retry_forever() {
    let dir = TestDir::new("store-flush-capacity-reset");
    let mut player = full_record_store(&dir, "\t1\t14.000\t120.000\tfuture\n");
    let reset = MediaUri::parse("a-old.mp4");
    let new = MediaUri::parse("z-new.mp4");
    assert!(player.remember(&reset, 26., 120., false));
    assert!(player.remember(&new, 45., 120., false));
    let flush = player.prepare_progress_flush().unwrap();
    let mut sibling = Store::load_from_dir(dir.path());
    assert!(sibling.reset_progress(&reset).unwrap());
    assert!(player.remember(&reset, 28., 120., false));
    assert!(player.remember(&new, 54., 120., false));
    player.finish_progress_flush(flush.run());
    assert!(player.is_favorite(&reset));
    assert_eq!(player.resume(&reset), 0.);
    assert_eq!(player.resume(&new), 54.);
    let retry = player.prepare_progress_flush().unwrap();
    player.finish_progress_flush(retry.run());
    assert!(player.prepare_progress_flush().is_none());
    assert!(!player.is_dirty());
    assert!(player.records() == sibling.records());
    assert!(
        std::fs::read_to_string(dir.join("records.tsv"))
            .unwrap()
            .lines()
            .all(|line| line.ends_with("\tfuture"))
    );
}

#[test]
fn favoriting_before_the_eviction_receipt_preserves_the_pending_position() {
    let dir = TestDir::new("store-favorite-during-eviction");
    let mut player = full_record_store(&dir, "\t1\t0.000\t0.000\n");
    let item = MediaUri::parse("z-new.mp4");
    assert!(player.remember(&item, 45., 120., false));
    let receipt = player.prepare_progress_flush().unwrap().run();
    assert!(receipt.is_committed());
    assert!(player.toggle_favorite(&item));
    player.finish_progress_flush(receipt);
    let saved = Store::load_from_dir(dir.path());
    assert_eq!(saved.records().len(), MAX_RECORDS);
    assert!(saved.is_favorite(&item));
    assert_eq!(saved.resume(&item), 45.);
}

#[test]
fn favorite_snapshot_tracks_membership_and_preserves_canonical_disk_order() {
    let dir = TestDir::new("store-favorite-snapshot");
    let mut store = Store::load_from_dir(dir.path());
    let first = MediaUri::parse("a.mp4");
    let last = MediaUri::parse("z.mp4");
    assert!(store.toggle_favorite(&last));
    assert!(store.toggle_favorite(&first));
    let snapshot = std::sync::Arc::clone(store.favorites());
    assert_eq!(&*snapshot, &[first.clone(), last.clone()]);
    assert!(store.remember(&first, 20., 100., false));
    assert!(std::sync::Arc::ptr_eq(store.favorites(), &snapshot));
    assert_eq!(store.resume_path(Path::new("a.mp4")), 20.);
    assert!(store.remove_favorite(&first));
    assert_eq!(&**store.favorites(), std::slice::from_ref(&last));
    assert_eq!(snapshot.len(), 2);
    let rows = std::fs::read_to_string(dir.join("records.tsv")).unwrap();
    assert_eq!(
        rows.lines()
            .map(|line| line.split_once('\t').unwrap().0)
            .collect::<Vec<_>>(),
        [hex_str("a.mp4"), hex_str("z.mp4")]
    );
    assert!(store.remove_favorite(&last));
    assert!(store.favorites().is_empty());
}

#[test]
fn favorite_snapshot_tracks_rows_across_same_size_same_time_replacements() {
    use std::fs::{self, File};
    use std::sync::Arc;

    let dir = TestDir::new("store-favorite-reload");
    let path = dir.join("records.tsv");
    let row = |key: &str, pos| format!("{}\t1\t{pos}.000\t100.000\n", hex_str(key));
    fs::write(&path, row("a.mp4", 20)).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let replace = |key: &str, pos| {
        fs_util::atomic_write(&path, row(key, pos)).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    };
    let mut store = Store::load_from_dir(&dir);
    let prior = Arc::clone(store.favorites());
    // The second edit retires the first at TSV precision, but its in-memory
    // sample is still different from the last complete read.
    let clip = MediaUri::parse("a.mp4");
    assert!(store.remember(&clip, 45., 100., false));
    assert!(store.remember(&clip, 20.0001, 100., false));
    assert!(!store.is_dirty());
    store.refresh_from_disk();
    assert_eq!(store.resume(&clip), 20.);
    replace("a.mp4", 30);
    store.refresh_from_disk();
    assert_eq!(store.resume(&MediaUri::parse("a.mp4")), 30.);
    assert!(Arc::ptr_eq(store.favorites(), &prior));

    replace("b.mp4", 30);
    store.refresh_from_disk();
    assert_eq!(&**store.favorites(), &[MediaUri::parse("b.mp4")]);
    assert_eq!(&*prior, &[MediaUri::parse("a.mp4")]);
}

#[test]
fn locked_records_keep_pending_edits_for_the_next_save() {
    let dir = TestDir::new("store-records-lock");
    let clip = MediaUri::parse("new.mp4");
    let mut store = Store::load_from_dir(dir.path());
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    assert!(store.toggle_favorite(&clip));
    assert!(store.is_dirty());
    assert!(!dir.join("records.tsv").exists());
    drop(lock);
    store.save();
    assert!(!store.is_dirty());
    assert!(Store::load_from_dir(dir.path()).is_favorite(&clip));
}

#[test]
fn shutdown_save_waits_for_a_briefly_held_records_lock() {
    let dir = TestDir::new("store-shutdown-brief-lock");
    let clip = MediaUri::parse("new.mp4");
    let mut store = Store::load_from_dir(dir.path());
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    assert!(store.remember(&clip, 30., 100., false));
    store.save();
    assert!(store.is_dirty());

    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(lock);
    });
    store.save_on_shutdown();
    release.join().unwrap();

    assert!(!store.is_dirty());
    assert_eq!(Store::load_from_dir(dir.path()).resume(&clip), 30.);
}

#[test]
fn shutdown_save_gives_up_after_the_lock_timeout_and_keeps_edits() {
    let dir = TestDir::new("store-shutdown-lock-timeout");
    let clip = MediaUri::parse("new.mp4");
    let mut store = Store::load_from_dir(dir.path());
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    assert!(store.remember(&clip, 30., 100., false));

    let started = std::time::Instant::now();
    store.save_on_shutdown();
    assert!(started.elapsed() >= super::SHUTDOWN_LOCK_TIMEOUT);
    assert!(store.is_dirty());
    assert!(!dir.join("records.tsv").exists());

    drop(lock);
    store.save();
    assert!(!store.is_dirty());
    assert_eq!(Store::load_from_dir(dir.path()).resume(&clip), 30.);
}

#[test]
fn opening_while_locked_loads_history_and_preserves_the_resume_baseline() {
    let dir = TestDir::new("store-startup-lock");
    let clip = MediaUri::parse("resume.mkv");
    let mut writer = Store::load_from_dir(dir.path());
    assert!(writer.toggle_favorite(&clip));
    assert!(writer.remember(&clip, 30., 100., false));
    writer.push_recent(&clip);

    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    let mut reader = Store::load_from_dir(dir.path());
    assert_eq!(reader.recent(), std::slice::from_ref(&clip));
    assert!(reader.is_favorite(&clip));
    assert_eq!(reader.resume(&clip), 30.);
    assert!(reader.remember(&clip, 40., 100., false));
    drop(lock);

    reader.save();
    assert_eq!(Store::load_from_dir(dir.path()).resume(&clip), 40.);
}

#[cfg(windows)]
#[test]
fn push_recent_path_strips_windows_verbatim_prefix_for_in_memory_dedup() {
    let dir = TestDir::new("store-recent-verbatim");
    let mut store = Store::load_from_dir(dir.path());
    let ordinary = Path::new(r"C:\Media\clip.mp4");
    let verbatim = Path::new(r"\\?\C:\Media\clip.mp4");
    store.push_recent(&MediaUri::from(ordinary));
    store.push_recent_path(verbatim);
    assert_eq!(store.recent(), &[MediaUri::from(ordinary)]);
}

#[test]
fn recent_title_revisions_survive_reordering_and_detect_eviction_and_replacement() {
    let dir = TestDir::new("store-title-revisions");
    let mut store = Store::load_from_dir(dir.path());
    let movie = MediaUri::parse("https://cdn.test/episode.mp4");
    store.push_recent_with_title(&movie, Some("Episode"));
    let original = store.recent_titles_revision();
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    let other = Store::load_from_dir(dir.path());
    assert_eq!(other.recent_title(&movie), Some("Episode"));
    assert_ne!(original, other.recent_titles_revision());

    store.push_recent(&MediaUri::parse("first.mp4"));
    store.push_recent_with_title(&movie, Some("  Episode  "));
    assert_eq!(store.recent()[0], movie);
    for i in 1..MAX_RECENT {
        store.push_recent(&MediaUri::parse(&format!("{i}.mp4")));
    }
    assert_eq!(store.recent_titles_revision(), original);
    store.push_recent(&MediaUri::parse("last.mp4"));
    assert_eq!(store.recent_title(&movie), None);
    assert_ne!(store.recent_titles_revision(), original);
    let evicted = store.recent_titles_revision();
    drop(lock);
    store.save();
    assert!(!store.is_dirty());
    assert_eq!(store.recent_titles_revision(), evicted);
    assert_eq!(Store::load_from_dir(dir.path()).recent_title(&movie), None);
}

#[test]
fn pending_recent_aliases_merge_against_locked_titles_and_surviving_rows() {
    let dir = TestDir::new("recent-alias-retry-titles");
    let path = dir.join("recent.tsv");
    let uri = |id: &str| MediaUri::Plugin {
        plugin_id: "demo.audio".into(),
        source_id: "album".into(),
        entry_id: id.into(),
    };
    let row = |id, title| {
        format!(
            "{}\t{}\tfuture\t{id}\n",
            hex_str(&uri(id).to_uri_string()),
            hex_str(title)
        )
    };
    std::fs::write(&path, [row("a", ""), row("b", ""), row("c", "")].concat()).unwrap();
    let mut stale = Store::load_from_dir(dir.path());
    let mut sibling = Store::load_from_dir(dir.path());
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    assert!(stale.backfill_plugin_recent_titles(
        "demo.audio",
        "album",
        [
            ("alias-a", "a", "Alias A"),
            ("alias-b", "b", "New B"),
            ("alias-c", "c", "Alias C")
        ],
    ));
    assert!(stale.is_dirty());
    drop(lock);

    sibling.backfill_plugin_recent_titles(
        "demo.audio",
        "album",
        [("a", "a", "Direct A"), ("b", "b", "Old B")],
    );
    assert!(sibling.remove_recent(&uri("c")));
    sibling.push_recent(&uri("d"));
    // B now has a direct title, even though its text matches the pending alias.
    stale.backfill_plugin_recent_titles("demo.audio", "album", [("b", "b", "New B")]);
    assert!(!stale.is_dirty());
    assert_eq!(stale.recent(), &[uri("d"), uri("a"), uri("b")]);
    assert_eq!(stale.recent_title(&uri("a")), Some("Direct A"));
    assert_eq!(stale.recent_title(&uri("b")), Some("New B"));
    assert_eq!(stale.recent_title(&uri("c")), None);
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        format!(
            "{}\n{}{}",
            hex_str(&uri("d").to_uri_string()),
            row("a", "Direct A"),
            row("b", "New B")
        )
    );
}

#[test]
fn recent_titles_persist_sanitize_preserve_and_backfill_exact_source() {
    let dir = TestDir::new("store-recent-titles");
    let bv1 = MediaUri::Plugin {
        plugin_id: "community.bilibili".into(),
        source_id: "recommend".into(),
        entry_id: "BV1nqyBzqEgd".into(),
    };
    let bv2 = MediaUri::Plugin {
        plugin_id: "community.bilibili".into(),
        source_id: "popular".into(),
        entry_id: "BV1EmykzjEU3".into(),
    };

    std::fs::write(
        dir.join("recent.tsv"),
        format!(
            "{}\n{}\n",
            hex_str(&bv1.to_uri_string()),
            hex_str(&bv2.to_uri_string())
        ),
    )
    .unwrap();

    let mut store = Store::load_from_dir(dir.path());
    assert_eq!(store.recent(), &[bv1.clone(), bv2.clone()]);
    assert_eq!(store.recent_title(&bv1), None);
    assert_eq!(store.recent_display_name(&bv1), "BV1nqyBzqEgd");

    // Different source_id never cross-backfills.
    assert!(!store.backfill_plugin_recent_titles(
        "community.bilibili",
        "history",
        [("BV1EmykzjEU3", "BV1EmykzjEU3", "Wrong Source Title")],
    ));
    assert_eq!(store.recent_title(&bv2), None);

    // Exact (plugin_id, source_id) populates and sanitizes titles without reordering recency.
    assert!(store.backfill_plugin_recent_titles(
        "community.bilibili",
        "popular",
        [(
            "BV1EmykzjEU3",
            "BV1EmykzjEU3",
            "  【4K】实拍\t演示\u{202E}\n视频  "
        )],
    ));
    assert_eq!(store.recent(), &[bv1.clone(), bv2.clone()]);
    assert_eq!(store.recent_display_name(&bv2), "【4K】实拍 演示 视频");

    // Keep the first nonempty name, even if it is unchanged or sanitizes away.
    for first in ["【4K】实拍 演示 视频", "\u{202E}"] {
        assert!(!store.backfill_plugin_recent_titles(
            "community.bilibili",
            "popular",
            [
                ("BV1EmykzjEU3", "BV1EmykzjEU3", first),
                ("BV1EmykzjEU3", "BV1EmykzjEU3", "Later duplicate")
            ],
        ));
    }
    assert_eq!(store.recent_display_name(&bv2), "【4K】实拍 演示 视频");

    // A failed backfill must not overwrite a newer explicit title on retry.
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    assert!(store.backfill_plugin_recent_titles(
        "community.bilibili",
        "recommend",
        [("BV1nqyBzqEgd", "BV1nqyBzqEgd", "older title")],
    ));
    assert!(store.is_dirty());
    drop(lock);
    store.push_recent_with_title(&bv1, Some("第一个测试标题"));
    assert!(!store.is_dirty());
    assert_eq!(store.recent_display_name(&bv1), "第一个测试标题");

    // Re-pushing without a title preserves the previously known title.
    store.push_recent(&bv1);
    assert_eq!(store.recent_display_name(&bv1), "第一个测试标题");

    // Reloading from disk round-trips both titles cleanly.
    let mut reopened = Store::load_from_dir(dir.path());
    assert_eq!(reopened.recent(), &[bv1.clone(), bv2.clone()]);
    assert_eq!(reopened.recent_display_name(&bv1), "第一个测试标题");
    assert_eq!(reopened.recent_display_name(&bv2), "【4K】实拍 演示 视频");

    // Clearing recent clears both URIs and titles.
    reopened.clear_recent().unwrap();
    assert!(reopened.recent().is_empty());
    assert_eq!(reopened.recent_title(&bv1), None);
}

#[test]
fn in_flight_progress_flush_never_resurrects_first_play_progress_after_reset_or_clear() {
    let dir = TestDir::new("store-flush-reset");
    let first_play = MediaUri::parse("first-play.mkv");
    let second_play = MediaUri::parse("second-play.mkv");
    let mut store = Store::load_from_dir(dir.path());

    // 1. First-time progress prepared for background flush, then reset_progress runs before flush.run().
    assert!(store.remember(&first_play, 25., 100., false));
    let flush1 = store.prepare_progress_flush().unwrap();
    assert!(store.reset_progress(&first_play).unwrap());
    let applied1 = flush1.run();
    assert_eq!(applied1.outcome, super::ProgressFlushOutcome::Cancelled);
    store.finish_progress_flush(applied1);
    assert_eq!(store.resume(&first_play), 0.);
    assert!(Store::load_from_dir(dir.path()).records().is_empty());

    // 2. First-time progress prepared for background flush, then clear_progress runs before flush.run().
    assert!(store.remember(&second_play, 40., 120., false));
    let flush2 = store.prepare_progress_flush().unwrap();
    assert_eq!(store.clear_progress().unwrap(), 1);
    let applied2 = flush2.run();
    assert_eq!(applied2.outcome, super::ProgressFlushOutcome::Cancelled);
    store.finish_progress_flush(applied2);
    assert_eq!(store.resume(&second_play), 0.);
    assert!(Store::load_from_dir(dir.path()).records().is_empty());

    // 3. Previously saved progress cleared by another window while background flush is in flight.
    assert!(store.remember(&first_play, 20., 100., false));
    store.save();
    let mut other_window = Store::load_from_dir(dir.path());
    assert!(store.remember(&first_play, 35., 100., false));
    let flush3 = store.prepare_progress_flush().unwrap();
    assert!(other_window.reset_progress(&first_play).unwrap());
    let applied3 = flush3.run();
    assert!(store.remember(&first_play, 38., 100., false));
    store.finish_progress_flush(applied3);
    assert!(!store.is_dirty());
    assert_eq!(store.resume(&first_play), 0.);
    assert!(!store.has_in_flight_flush());
    assert!(Store::load_from_dir(dir.path()).records().is_empty());
}

#[test]
fn sibling_clear_before_first_play_receipt_survives_refresh_and_shutdown() {
    let dir = TestDir::new("store-clear-before-receipt");
    let clip = MediaUri::parse("first-play.mkv");
    let other = MediaUri::parse("other.mkv");
    let mut player = Store::load_from_dir(dir.path());
    let mut sibling = Store::load_from_dir(dir.path());
    assert!(player.remember(&clip, 25., 100., false));
    let receipt = player.prepare_progress_flush().unwrap().run();
    assert!(receipt.is_committed());
    assert!(player.remember(&clip, 30., 100., false));
    assert!(player.remember(&other, 40., 100., false));

    // The worker has released records.lock but the UI has not handled its
    // receipt yet. A sibling clears progress and broadcasts a store refresh.
    assert_eq!(sibling.clear_progress().unwrap(), 1);
    player.refresh_from_disk();
    assert_eq!(player.resume(&clip), 0.);
    player.finish_progress_flush(receipt);
    player.save_on_shutdown();
    let reopened = Store::load_from_dir(dir.path());
    assert_eq!(reopened.resume(&clip), 0.);
    assert_eq!(reopened.resume(&other), 40.);
}

#[test]
fn progress_flush_does_not_replace_an_existing_in_flight_transaction() {
    let dir = TestDir::new("store-flush-single-flight");
    let clip = MediaUri::parse("single-flight.mkv");
    let mut store = Store::load_from_dir(dir.path());
    assert!(store.remember(&clip, 12., 90., false));

    let first = store.prepare_progress_flush().expect("first flush");
    assert!(store.prepare_progress_flush().is_none());

    let outcome = first.run();
    store.finish_progress_flush(outcome);
    assert_eq!(Store::load_from_dir(dir.path()).resume(&clip), 12.);
    assert!(!store.is_dirty());
}

#[test]
fn tsv_stores_preserve_future_trailing_columns_including_long_keys() {
    let dir = TestDir::new("store-forward-compat");
    let clip_a = MediaUri::parse("https://example.test/a.mp4");
    let clip_b = MediaUri::parse("https://example.test/b.mp4");
    // Long key near MAX_RECORD_KEY combined with future trailing columns must stay within MAX_LINE.
    let long_prefix = "https://example.test/";
    let long_url = format!(
        "{long_prefix}{}.mp4",
        "x".repeat(super::MAX_RECORD_KEY - long_prefix.len() - 4)
    );
    let long_clip = MediaUri::parse(&long_url);
    let key_a = hex_str(&clip_a.to_uri_string());
    let key_b = hex_str(&clip_b.to_uri_string());
    let key_long = hex_str(&long_clip.to_uri_string());
    let title_a = hex_str("Episode A");
    let long_title = hex_str(&"T".repeat(super::recent::MAX_RECENT_TITLE_BYTES));
    let long_extra = "e".repeat(super::MAX_EXTRA_COLUMNS_BYTES);

    std::fs::write(
        dir.join("records.tsv"),
        format!(
            "{key_a}\t1\t20.000\t120.000\tfuture_col1\tfuture_col2\n{key_long}\t1\t10.000\t60.000\t{long_extra}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("recent.tsv"),
        format!("{key_a}\t{title_a}\tmeta_a\t99\n{key_b}\t\tmeta_b\n{key_long}\t{long_title}\t{long_extra}\n"),
    )
    .unwrap();

    let mut store = Store::load_from_dir(dir.path());
    assert!(!store.is_records_write_blocked());
    assert!(!store.is_recent_write_blocked());
    assert!(store.is_favorite(&clip_a));
    assert!(store.is_favorite(&long_clip));
    assert_eq!(store.resume(&clip_a), 20.0);
    assert_eq!(
        store.recent(),
        &[clip_a.clone(), clip_b.clone(), long_clip.clone()]
    );
    assert_eq!(store.recent_title(&clip_a), Some("Episode A"));
    assert_eq!(store.recent_title(&clip_b), None);
    assert_eq!(
        store.recent_title(&long_clip).map(str::len),
        Some(super::recent::MAX_RECENT_TITLE_BYTES)
    );

    // Mutate progress via background ProgressFlush and promote recent entry.
    assert!(store.remember(&clip_a, 35.0, 120.0, false));
    let flush = store.prepare_progress_flush().unwrap();
    let applied = flush.run();
    store.finish_progress_flush(applied);
    store.push_recent(&clip_b);

    let records_text = std::fs::read_to_string(dir.join("records.tsv")).unwrap();
    assert!(records_text.contains(&format!(
        "{key_a}\t1\t35.000\t120.000\tfuture_col1\tfuture_col2\n"
    )));
    assert!(records_text.contains(&format!("{key_long}\t1\t10.000\t60.000\t{long_extra}\n")));
    let recent_text = std::fs::read_to_string(dir.join("recent.tsv")).unwrap();
    assert_eq!(
        recent_text,
        format!(
            "{key_b}\t\tmeta_b\n{key_a}\t{title_a}\tmeta_a\t99\n{key_long}\t{long_title}\t{long_extra}\n"
        )
    );
}

#[test]
fn corrupt_invalid_utf8_invalid_tails_and_oversized_tsv_rows_fail_closed_without_overwriting() {
    let dir = TestDir::new("store-fail-closed");
    let clip_a = MediaUri::parse("https://example.test/a.mp4");
    let clip_b = MediaUri::parse("https://example.test/b.mp4");
    let key_a = hex_str(&clip_a.to_uri_string());
    let title_a = hex_str("Episode A");

    // 1. Corrupt row in records.tsv & invalid UTF-8 in recent.tsv must fail closed.
    let corrupt_records = format!("{key_a}\t1\t20.000\t120.000\ninvalid\t1\tNaN\t60\n");
    let mut corrupt_recent = format!("{key_a}\n").into_bytes();
    corrupt_recent.extend_from_slice(&[0xff, 0xfe, b'\n']);
    std::fs::write(dir.join("records.tsv"), &corrupt_records).unwrap();
    std::fs::write(dir.join("recent.tsv"), &corrupt_recent).unwrap();

    let mut store = Store::load_from_dir(dir.path());
    assert!(store.is_records_write_blocked());
    assert!(store.is_recent_write_blocked());
    // Valid rows still readable in memory, while disk stays untouched.
    assert!(store.is_favorite(&clip_a));
    assert_eq!(store.recent(), std::slice::from_ref(&clip_a));
    assert_eq!(
        std::fs::read_to_string(dir.join("records.tsv")).unwrap(),
        corrupt_records
    );
    assert_eq!(
        std::fs::read(dir.join("recent.tsv")).unwrap(),
        corrupt_recent
    );

    // Subsequent mutations, background flush, and shutdown save must NOT overwrite either file.
    assert!(store.toggle_favorite(&clip_b));
    assert!(store.remember(&clip_b, 42.0, 120.0, false));
    assert!(store.prepare_progress_flush().is_none());
    store.push_recent(&clip_b);
    store.save();
    store.save_on_shutdown();
    assert_eq!(
        std::fs::read_to_string(dir.join("records.tsv")).unwrap(),
        corrupt_records
    );
    assert_eq!(
        std::fs::read(dir.join("recent.tsv")).unwrap(),
        corrupt_recent
    );

    // 2. Oversized extensions and non-tab control characters block rewriting.
    let extra_dir = TestDir::new("store-extra-cols-fail-closed");
    let extra_records = format!(
        "{key_a}\t1\t20.000\t120.000\t{}\n",
        "x".repeat(super::MAX_EXTRA_COLUMNS_BYTES + 1)
    );
    let extra_recent = format!("{key_a}\t{title_a}\textra\0col\n");
    std::fs::write(extra_dir.join("records.tsv"), &extra_records).unwrap();
    std::fs::write(extra_dir.join("recent.tsv"), &extra_recent).unwrap();
    let mut extra_store = Store::load_from_dir(extra_dir.path());
    assert!(extra_store.is_records_write_blocked());
    assert!(extra_store.is_recent_write_blocked());
    assert!(extra_store.toggle_favorite(&clip_b));
    extra_store.push_recent(&clip_b);
    extra_store.save();
    assert_eq!(
        std::fs::read_to_string(extra_dir.join("records.tsv")).unwrap(),
        extra_records
    );
    assert_eq!(
        std::fs::read_to_string(extra_dir.join("recent.tsv")).unwrap(),
        extra_recent
    );

    // 3. Oversized (> MAX_LINE) rows also fail closed without auto-scrubbing.
    let over_dir = TestDir::new("store-oversized-fail-closed");
    let oversized_records = format!(
        "{key_a}\t1\t10.000\t60.000\n{}\n",
        "a".repeat(super::tsv::MAX_LINE + 32)
    );
    let oversized_recent = format!("{key_a}\n{}\n", "b".repeat(super::tsv::MAX_LINE + 32));
    std::fs::write(over_dir.join("records.tsv"), &oversized_records).unwrap();
    std::fs::write(over_dir.join("recent.tsv"), &oversized_recent).unwrap();

    let mut over_store = Store::load_from_dir(over_dir.path());
    assert!(over_store.is_records_write_blocked());
    assert!(over_store.is_recent_write_blocked());
    assert!(over_store.toggle_favorite(&clip_b));
    over_store.push_recent(&clip_b);
    over_store.save();
    assert_eq!(
        std::fs::read_to_string(over_dir.join("records.tsv")).unwrap(),
        oversized_records
    );
    assert_eq!(
        std::fs::read_to_string(over_dir.join("recent.tsv")).unwrap(),
        oversized_recent
    );
}

#[test]
fn failed_clear_keeps_history_and_does_not_erase_later_opens_on_retry() {
    let dir = TestDir::new("store-clear-failure");
    let old = MediaUri::parse("old.mkv");
    let new = MediaUri::parse("new.mkv");
    let mut first = Store::load_from_dir(dir.path());
    first.push_recent(&old);
    let mut second = Store::load_from_dir(dir.path());
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    assert_eq!(
        first.clear_recent().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(first.recent(), std::slice::from_ref(&old));
    drop(lock);

    second.push_recent(&new);
    first.save_on_shutdown();
    assert_eq!(Store::load_from_dir(dir.path()).recent(), &[new, old]);

    let path = dir.join("recent.tsv");
    let bytes = std::fs::read(&path).unwrap();
    std::fs::rename(&path, dir.join("saved.tsv")).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(first.clear_recent().is_err());
    assert_eq!(first.recent().len(), 1);
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(dir.join("saved.tsv"), &path).unwrap();
    first.save();
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

#[test]
fn clear_recent_refuses_corrupt_history_without_losing_memory() {
    let dir = TestDir::new("store-clear-blocked");
    let mut first = Store::load_from_dir(dir.path());
    let item = MediaUri::parse("movie.mkv");
    first.push_recent(&item);
    let path = dir.join("recent.tsv");
    let original = format!("{}\ninvalid-hex\n", hex_str(&item.to_uri_string()));
    std::fs::write(&path, &original).unwrap();

    // Both a file that changed after startup and an already blocked file.
    let mut blocked = Store::load_from_dir(dir.path());
    assert!(blocked.is_recent_write_blocked());
    for store in [&mut first, &mut blocked] {
        assert_eq!(
            store.clear_recent().unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert!(store.is_recent_write_blocked());
        assert_eq!(store.recent(), std::slice::from_ref(&item));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }
}

#[test]
fn sibling_clear_rechecks_protected_history_before_saving_new_opens() {
    for damaged_again in [false, true] {
        let dir = TestDir::new("store-clear-repaired");
        let path = dir.join("recent.tsv");
        let mut first = Store::load_from_dir(dir.path());
        first.push_recent(&MediaUri::parse("old.mkv"));
        let original = std::fs::read(&path).unwrap();

        std::fs::write(&path, "broken\n").unwrap();
        let mut sibling = Store::load_from_dir(dir.path());
        assert!(sibling.is_recent_write_blocked());
        sibling.push_recent(&MediaUri::parse("stale.mkv"));
        std::fs::write(&path, original).unwrap();
        first.clear_recent().unwrap();
        sibling.observe_recent_clear();
        assert!(sibling.recent().is_empty());
        assert!(sibling.is_recent_write_blocked());

        if damaged_again {
            std::fs::write(&path, "broken again\n").unwrap();
        }
        let fresh = MediaUri::parse("fresh.mkv");
        sibling.push_recent(&fresh);
        sibling.save_on_shutdown();
        if damaged_again {
            assert!(sibling.is_recent_write_blocked());
            assert_eq!(std::fs::read(&path).unwrap(), b"broken again\n");
        } else {
            assert!(!sibling.is_recent_write_blocked());
            assert_eq!(Store::load_from_dir(dir.path()).recent(), &[fresh]);
        }
    }
}

#[test]
fn sibling_clear_drops_only_pre_clear_recent_edits_and_keeps_new_opens_and_progress() {
    let dir = TestDir::new("store-clear-sibling");
    let old = MediaUri::parse("old.mkv");
    let stale = MediaUri::parse("pending.mkv");
    let fresh = MediaUri::Plugin {
        plugin_id: "community.bilibili".into(),
        source_id: "popular".into(),
        entry_id: "BV1EmykzjEU3".into(),
    };
    let mut first = Store::load_from_dir(dir.path());
    first.push_recent_with_title(&old, Some("Old"));
    first.push_recent(&fresh);
    let mut sibling = Store::load_from_dir(dir.path());
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    assert!(sibling.remove_recent(&old));
    assert!(sibling.backfill_plugin_recent_titles(
        "community.bilibili",
        "popular",
        [("BV1EmykzjEU3", "BV1EmykzjEU3", "Stale title")],
    ));
    sibling.push_recent_with_title(&stale, Some("Stale"));
    assert!(sibling.remember(&stale, 32., 120., false));
    assert_eq!(sibling.recent_title(&stale), Some("Stale"));
    drop(lock);

    first.clear_recent().unwrap();
    sibling.observe_recent_clear();
    assert!(sibling.recent().is_empty());
    assert_eq!(sibling.recent_title(&stale), None);
    assert!(Store::load_from_dir(dir.path()).recent().is_empty());

    // Reopening the same URI must survive the old removal. A new unsaved
    // push must survive a delayed ordinary store refresh as well.
    first.push_recent_with_title(&old, Some("New"));
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    sibling.push_recent(&fresh);
    drop(lock);
    sibling.refresh_from_disk();
    let disk = Store::load_from_dir(dir.path());
    assert_eq!(disk.recent_title(&fresh), None);
    assert_eq!(disk.recent_title(&old), Some("New"));
    assert_eq!(disk.recent(), &[fresh, old]);
    assert_eq!(disk.resume(&stale), 32.);
    assert_eq!(sibling.recent(), disk.recent());
}

#[test]
fn remove_recent_persists_deletion_and_allows_repromotion() {
    let dir = TestDir::new("store-remove-recent");
    let first = MediaUri::parse("https://example.test/one.mp4");
    let second = MediaUri::parse("https://example.test/two.mp4");
    let mut store = Store::load_from_dir(dir.path());
    store.push_recent_with_title(&first, Some("One"));
    store.push_recent_with_title(&second, Some("Two"));
    assert_eq!(store.recent(), &[second.clone(), first.clone()]);

    assert!(store.remove_recent(&first));
    assert!(!store.remove_recent(&first));
    assert_eq!(store.recent(), std::slice::from_ref(&second));

    let mut reloaded = Store::load_from_dir(dir.path());
    assert_eq!(reloaded.recent(), std::slice::from_ref(&second));
    assert_eq!(reloaded.recent_title(&first), None);

    reloaded.push_recent_with_title(&first, Some("One Again"));
    let reopened = Store::load_from_dir(dir.path());
    assert_eq!(reopened.recent(), &[first.clone(), second]);
    assert_eq!(reopened.recent_title(&first), Some("One Again"));
}

#[test]
fn prune_missing_local_records_prunes_missing_and_preserves_existing_and_network_paths() {
    let dir = TestDir::new("store-prune-missing");
    let live_file = dir.join("live.mp4");
    std::fs::write(&live_file, b"ok").unwrap();
    let gone_file = dir.join("deleted.mp4");
    let unc_share = MediaUri::Local(std::path::PathBuf::from(r"\\nas-offline\media\movie.mkv"));
    let remote_http = MediaUri::parse("https://example.test/stream.mp4");

    let live_uri = MediaUri::from(live_file.as_path());
    let gone_uri = MediaUri::from(gone_file.as_path());

    let mut store = Store::load_from_dir(dir.path());
    store.push_recent(&live_uri);
    store.push_recent(&gone_uri);
    store.push_recent(&unc_share);
    store.push_recent(&remote_http);
    assert!(store.toggle_favorite(&gone_uri));
    assert!(store.remember(&gone_uri, 30.0, 120.0, false));
    assert!(store.remember(&live_uri, 25.0, 120.0, false));
    assert!(store.remember(&unc_share, 40.0, 120.0, false));
    store.save();

    let pruned = store.prune_missing_local_records().unwrap();
    assert_eq!(pruned, 1);
    assert!(!store.records().contains_key(&gone_uri.to_uri_string()));
    assert!(!store.recent().contains(&gone_uri));
    assert!(store.recent().contains(&live_uri));
    assert!(store.recent().contains(&unc_share));
    assert!(store.recent().contains(&remote_http));
    assert_eq!(store.resume(&live_uri), 25.0);
    assert_eq!(store.resume(&unc_share), 40.0);

    let reloaded = Store::load_from_dir(dir.path());
    assert!(!reloaded.records().contains_key(&gone_uri.to_uri_string()));
    assert!(!reloaded.recent().contains(&gone_uri));
    assert!(reloaded.recent().contains(&live_uri));
    assert!(reloaded.recent().contains(&unc_share));
    assert!(reloaded.recent().contains(&remote_http));
}

#[test]
fn prune_matches_missing_aliases_without_removing_unseen_archive_entries() {
    let dir = TestDir::new("prune-aliases");
    let base = dir.join("series");
    std::fs::create_dir(&base).unwrap();
    // Parent components retain the native spelling in persistent keys.
    let original = base.join("../missing.zip");
    let alias = base.join(".././missing.zip");
    let local = MediaUri::from(original.clone());
    let entry = MediaUri::archive(&original, "clip.mp4");
    let peer_item = MediaUri::archive(&alias, "other.mp4");
    let mut peer = Store::load_from_dir(&dir);
    peer.push_recent(&local);
    peer.push_recent(&entry);
    let mut stale = Store::load_from_dir(&dir);
    assert!(stale.remember(&local, 15., 120., false));
    for (recent, alternate) in [
        (local, MediaUri::from(alias.clone())),
        (entry, MediaUri::archive(&alias, "clip.mp4")),
    ] {
        assert_eq!(recent, alternate);
        assert_ne!(recent.to_uri_string(), alternate.to_uri_string());
        assert!(peer.toggle_favorite(&alternate));
    }
    assert!(peer.toggle_favorite(&peer_item));
    assert_eq!(stale.prune_missing_local_records().unwrap(), 2);
    let reopened = Store::load_from_dir(&dir);
    for store in [&stale, &reopened] {
        assert!(store.recent().is_empty());
        assert_eq!(store.records().len(), 1);
        assert!(store.is_favorite(&peer_item));
    }
}

#[test]
fn pruning_a_missing_recent_item_removes_progress_saved_by_a_sibling() {
    let dir = TestDir::new("store-prune-sibling-progress");
    let path = dir.join("movie.mp4");
    std::fs::write(&path, b"ok").unwrap();
    let clip = MediaUri::from(path.as_path());
    let mut player = Store::load_from_dir(dir.path());
    player.push_recent(&clip);
    let mut sibling = Store::load_from_dir(dir.path());
    assert!(player.remember(&clip, 20., 100., false));
    let receipt = player.prepare_progress_flush().unwrap().run();
    assert!(receipt.is_committed());
    player.finish_progress_flush(receipt);

    std::fs::remove_file(path).unwrap();
    assert_eq!(sibling.prune_missing_local_records().unwrap(), 1);
    let disk = Store::load_from_dir(dir.path());
    assert!(disk.records().is_empty());
    assert!(disk.recent().is_empty());
}

#[test]
fn prune_rejects_an_empty_snapshot_after_a_failed_load_until_refresh() {
    for file in ["records.tsv", "recent.tsv"] {
        let dir = TestDir::new("store-prune-failed-load");
        let path = dir.join(file);
        std::fs::write(&path, b"not-hex\n").unwrap();
        let mut store = Store::load_from_dir(dir.path());
        assert!(store.records().is_empty());
        assert!(store.recent().is_empty());
        assert!(store.prune_missing_local_records().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"not-hex\n");

        std::fs::write(&path, b"").unwrap();
        store.refresh_from_disk();
        assert_eq!(store.prune_missing_local_records().unwrap(), 0);
    }
}

#[test]
fn failed_canonical_rewrite_keeps_valid_history_and_never_replays_pruning() {
    let dir = TestDir::new("store-prune-read-only");
    let clip = MediaUri::from(dir.join("missing.mp4").as_path());
    let key = hex_str(&clip.to_uri_string());
    let title = hex_str("Missing");
    // The store's write barrier simulates a read-only directory without
    // depending on file permissions. Uppercase hex requires a rewrite.
    let barrier = crate::profile_restore::portable_journal_path(&dir.join("settings.conf"));
    for (file, fields) in [
        ("records.tsv", "\t1\t15.000\t100.000".to_owned()),
        ("recent.tsv", format!("\t{title}")),
    ] {
        let path = dir.join(file);
        let original = format!("{}{fields}\tfuture\n", key.to_ascii_uppercase());
        std::fs::write(&path, &original).unwrap();
        std::fs::write(&barrier, b"pending").unwrap();

        let mut store = Store::load_from_dir(dir.path());
        assert!(store.prune_missing_local_records().is_err());
        if file == "records.tsv" {
            assert!(store.is_favorite(&clip));
            assert_eq!(store.resume(&clip), 15.);
        } else {
            assert!(store.clear_recent().is_err());
            assert_eq!(store.recent(), std::slice::from_ref(&clip));
            assert_eq!(store.recent_title(&clip), Some("Missing"));
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        std::fs::remove_file(&barrier).unwrap();
        store.save();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{key}{fields}\tfuture\n")
        );
        assert_eq!(store.prune_missing_local_records().unwrap(), 1);
        assert!(std::fs::read(path).unwrap().is_empty());
    }
}

#[test]
fn lock_open_failure_keeps_history_readable_and_blocks_pruning_until_a_locked_save() {
    let dir = TestDir::new("store-prune-lock-open");
    let lock = dir.join("records.lock");
    std::fs::create_dir(&lock).unwrap();
    let clip = MediaUri::from(dir.join("missing.mp4").as_path());
    let key = hex_str(&clip.to_uri_string());
    let records = format!("{key}\t1\t15.000\t100.000\n");
    let recent = format!("{key}\t{}\tfuture\n", hex_str("Missing"));
    std::fs::write(dir.join("records.tsv"), &records).unwrap();
    std::fs::write(dir.join("recent.tsv"), &recent).unwrap();

    let journal = crate::profile_restore::portable_journal_path(&dir.join("settings.conf"));
    std::fs::write(&journal, b"pending").unwrap();
    let pending = Store::load_from_dir(dir.path());
    assert!(pending.records().is_empty());
    assert!(pending.recent().is_empty());
    assert!(pending.is_records_write_blocked());
    assert!(pending.is_recent_write_blocked());
    std::fs::remove_file(journal).unwrap();

    let mut store = Store::load_from_dir(dir.path());
    assert!(store.is_favorite(&clip));
    assert_eq!(store.resume(&clip), 15.);
    assert_eq!(store.recent(), std::slice::from_ref(&clip));
    assert_eq!(store.recent_title(&clip), Some("Missing"));
    assert!(store.is_records_write_blocked());
    assert!(store.is_recent_write_blocked());
    assert!(store.prune_missing_local_records().is_err());

    std::fs::remove_dir(lock).unwrap();
    store.save();
    assert_eq!(store.resume(&clip), 15.);
    assert!(store.recent().contains(&clip));
    assert_eq!(
        std::fs::read_to_string(dir.join("records.tsv")).unwrap(),
        records
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("recent.tsv")).unwrap(),
        recent
    );
    assert_eq!(store.prune_missing_local_records().unwrap(), 1);
}

#[test]
fn read_only_resume_distinguishes_a_sibling_clear_from_corrupt_history() {
    let dir = TestDir::new("store-read-only-resume");
    let clip = MediaUri::parse("episode.mp4");
    let records = dir.join("records.tsv");
    let key = hex_str(&clip.to_uri_string());
    std::fs::write(&records, format!("{key}\t0\t15.000\t100.000\n")).unwrap();
    let lock = dir.join("records.lock");
    std::fs::create_dir(&lock).unwrap();
    let mut player = Store::load_from_dir(dir.path());
    assert!(player.is_records_write_blocked());
    assert_eq!(player.resume(&clip), 15.);
    player.bind_playback_record(Some(&clip));

    std::fs::remove_dir(lock).unwrap();
    let mut sibling = Store::load_from_dir(dir.path());
    assert!(sibling.reset_progress(&clip).unwrap());
    player.refresh_from_disk();
    assert!(!player.is_records_write_blocked());
    assert!(!player.remember(&clip, 15., 100., false));
    player.save();
    assert!(std::fs::read(&records).unwrap().is_empty());

    player.playback_advanced();
    assert!(player.remember(&clip, 25., 100., false));
    player.save();
    std::fs::write(&records, b"broken\n").unwrap();
    player.refresh_from_disk();
    assert!(player.is_records_write_blocked());
    assert!(player.remember(&clip, 30., 100., false));
    player.save_on_shutdown();
    assert_eq!(std::fs::read(records).unwrap(), b"broken\n");
}

#[test]
fn corrupt_refresh_keeps_the_progress_baseline_until_repair() {
    for clear in [true, false] {
        let dir = TestDir::new("store-progress-repair");
        let clip = MediaUri::parse("episode.mp4");
        let records = dir.join("records.tsv");
        let key = hex_str(&clip.to_uri_string());
        let row = |position: f64, duration: f64| {
            format!("{key}\t1\t{position:.3}\t{duration:.3}\tfuture\n")
        };
        std::fs::write(&records, row(15., 100.)).unwrap();
        let mut player = Store::load_from_dir(dir.path());
        player.bind_playback_record(Some(&clip));

        std::fs::write(&records, b"broken\n").unwrap();
        player.refresh_from_disk();
        assert!(player.is_records_write_blocked());
        if clear {
            // A window blur samples the same paused position.
            assert!(!player.remember(&clip, 15., 100., false));
        } else {
            player.playback_advanced();
            assert!(player.remember(&clip, 25., 100., false));
        }
        player.save();
        assert_eq!(std::fs::read(&records).unwrap(), b"broken\n");

        std::fs::write(&records, row(15., 100.)).unwrap();
        if clear {
            let mut sibling = Store::load_from_dir(dir.path());
            assert!(sibling.reset_progress(&clip).unwrap());
        }
        player.refresh_from_disk();
        assert!(!player.is_records_write_blocked());
        if clear {
            assert!(!player.remember(&clip, 15., 100., false));
        }
        player.save_on_shutdown();
        let expected = if clear { row(0., 0.) } else { row(25., 100.) };
        assert_eq!(std::fs::read_to_string(&records).unwrap(), expected);
    }
}

#[test]
fn prune_rejects_corrupt_recent_without_queuing_a_later_removal() {
    let dir = TestDir::new("store-prune-recent-corrupt");
    let path = dir.join("movie.mp4");
    let clip = MediaUri::from(path.as_path());
    let mut stale = Store::load_from_dir(dir.path());
    assert!(stale.toggle_favorite(&clip));
    assert!(stale.remember(&clip, 20., 100., false));
    stale.push_recent(&clip);
    let records = dir.join("records.tsv");
    let before = std::fs::read(&records).unwrap();
    let recent = dir.join("recent.tsv");
    let saved = std::fs::read(&recent).unwrap();
    std::fs::write(&recent, b"not-hex\n").unwrap();
    assert!(stale.prune_missing_local_records().is_err());
    assert!(stale.is_recent_write_blocked());
    assert_eq!(std::fs::read(&records).unwrap(), before);
    assert_eq!(std::fs::read(&recent).unwrap(), b"not-hex\n");
    stale.refresh_from_disk();
    assert!(stale.recent().contains(&clip));

    std::fs::write(path, b"restored").unwrap();
    std::fs::write(&recent, saved).unwrap();
    stale.refresh_from_disk();
    stale.save_on_shutdown();
    let disk = Store::load_from_dir(dir.path());
    assert!(disk.recent().contains(&clip));
    assert!(disk.is_favorite(&clip));
    assert_eq!(disk.resume(&clip), 20.);
}

#[test]
fn failed_prune_never_erases_a_reopened_file_on_shutdown() {
    let dir = TestDir::new("store-prune-locked");
    let path = dir.join("movie.mp4");
    let clip = MediaUri::from(path.as_path());
    let mut stale = Store::load_from_dir(dir.path());
    assert!(stale.toggle_favorite(&clip));
    stale.push_recent(&clip);
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    assert_eq!(
        stale.prune_missing_local_records().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(stale.is_favorite(&clip));
    drop(lock);

    std::fs::write(path, b"ok").unwrap();
    let mut player = Store::load_from_dir(dir.path());
    assert!(player.remember(&clip, 30., 100., false));
    player.push_recent(&clip);
    stale.save_on_shutdown();
    let disk = Store::load_from_dir(dir.path());
    assert!(disk.is_favorite(&clip));
    assert_eq!(disk.resume(&clip), 30.);
    assert!(disk.recent().contains(&clip));
}

#[test]
fn pruning_a_missing_file_supersedes_a_committed_progress_receipt() {
    let dir = TestDir::new("store-prune-before-receipt");
    let path = dir.join("movie.mp4");
    std::fs::write(&path, b"ok").unwrap();
    let clip = MediaUri::from(path.as_path());
    let mut player = Store::load_from_dir(dir.path());
    player.push_recent(&clip);
    assert!(player.remember(&clip, 20., 100., false));
    let receipt = player.prepare_progress_flush().unwrap().run();
    assert!(receipt.is_committed());

    let mut sibling = Store::load_from_dir(dir.path());
    assert!(sibling.remember(&clip, 30., 100., false));
    sibling.save();
    std::fs::remove_file(path).unwrap();
    assert_eq!(player.prune_missing_local_records().unwrap(), 1);
    player.finish_progress_flush(receipt);
    assert!(player.records().is_empty());
    let disk = Store::load_from_dir(dir.path());
    assert!(disk.records().is_empty());
    assert!(disk.recent().is_empty());
}

#[test]
fn refresh_from_disk_merges_sibling_window_updates_without_losing_local_edits() {
    let dir = TestDir::new("multi-window-refresh");
    let media_a = MediaUri::Local(dir.path().join("alpha.mp4"));
    let media_b = MediaUri::Local(dir.path().join("beta.mp4"));

    // Window A and Window B both load the same store directory.
    let mut win_a = Store::load_from_dir(dir.path());
    let mut win_b = Store::load_from_dir(dir.path());

    // Window A marks `media_a` as favorite, records progress, pushes recent, and flushes to disk.
    assert!(win_a.toggle_favorite(&media_a));
    assert!(win_a.remember(&media_a, 42.0, 200.0, false));
    win_a.push_recent(&media_a);
    win_a.save();

    // Window B has an unsaved local progress update on `media_b`.
    assert!(win_b.remember(&media_b, 17.5, 180.0, false));

    // Window B refreshes from disk after receiving a sibling store-sync notification.
    // Because Window B had dirty local edits, `refresh_from_disk()` merges and commits
    // them atomically under `records.lock`, clearing `dirty` while preserving both
    // Window A's disk updates and Window B's local edits.
    win_b.refresh_from_disk();
    assert!(win_b.is_favorite(&media_a));
    assert_eq!(win_b.resume(&media_a), 42.0);
    assert!(win_b.recent().contains(&media_a));
    assert_eq!(win_b.resume(&media_b), 17.5);
    assert!(!win_b.is_dirty());

    // Disk immediately contains BOTH Window A's favorite/progress and Window B's progress.
    let final_disk = Store::load_from_dir(dir.path());
    assert!(final_disk.is_favorite(&media_a));
    assert_eq!(final_disk.resume(&media_a), 42.0);
    assert_eq!(final_disk.resume(&media_b), 17.5);
}

#[test]
fn failed_clear_progress_never_arms_deferred_wipe_on_later_repair_or_unlock() {
    let dir = TestDir::new("store-clear-progress-no-deferred-wipe");
    let clip_a = MediaUri::parse("https://example.test/a.mp4");
    let clip_b = MediaUri::parse("https://example.test/b.mp4");

    // (a) Calling clear_progress while records_write_blocked must fail closed and NOT wipe
    //     repaired progress when refresh_from_disk() runs later.
    std::fs::write(dir.join("records.tsv"), "corrupt-line\n").unwrap();
    let mut blocked = Store::load_from_dir(dir.path());
    assert!(blocked.is_records_write_blocked());
    assert!(blocked.clear_progress().is_err());

    std::fs::write(
        dir.join("records.tsv"),
        format!("{}\t0\t45.000\t200.000\n", hex_str(&clip_a.to_uri_string())),
    )
    .unwrap();
    blocked.refresh_from_disk();
    assert!(!blocked.is_records_write_blocked());
    assert_eq!(blocked.resume(&clip_a), 45.0);
    assert_eq!(Store::load_from_dir(dir.path()).resume(&clip_a), 45.0);

    // (b) Calling clear_progress while records.lock is contended must fail closed, keep
    //     prepare_progress_flush usable, and NOT wipe sibling-window progress saved afterward.
    let mut win_a = Store::load_from_dir(dir.path());
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    assert!(win_a.clear_progress().is_err());
    assert_eq!(win_a.resume(&clip_a), 45.0);
    drop(lock);

    let mut win_b = Store::load_from_dir(dir.path());
    assert!(win_b.remember(&clip_b, 30.0, 120.0, false));
    win_b.save();

    assert!(win_a.remember(&clip_a, 60.0, 200.0, false));
    assert!(win_a.prepare_progress_flush().is_some());
    win_a.save();

    let after = Store::load_from_dir(dir.path());
    assert_eq!(after.resume(&clip_a), 60.0);
    assert_eq!(after.resume(&clip_b), 30.0);
}

#[test]
fn failed_single_reset_cannot_clear_a_newer_sibling_save_on_shutdown() {
    let dir = TestDir::new("store-single-reset-locked");
    let x = MediaUri::parse("episode.mkv");
    let mut a = Store::load_from_dir(dir.path());
    assert!(a.remember(&x, 20., 100., false));
    a.save();
    let mut b = Store::load_from_dir(dir.path());
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    let failed = a.reset_progress(&x);
    drop(lock);
    assert!(b.remember(&x, 60., 100., false));
    b.save();
    a.save_on_shutdown();
    assert_eq!(Store::load_from_dir(dir.path()).resume(&x), 60.);
    assert_eq!(failed.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(a.resume(&x), 20.);
}

#[test]
fn flush_conflict_retires_the_batch_and_new_progress_uses_the_disk_baseline() {
    let dir = TestDir::new("store-flush-conflict");
    let x = MediaUri::parse("x.mkv");
    let y = MediaUri::parse("y.mkv");
    let mut a = Store::load_from_dir(dir.path());
    assert!(a.remember(&x, 20., 100., false));
    a.save();
    let mut b = Store::load_from_dir(dir.path());
    assert!(a.remember(&x, 35., 100., false));
    assert!(a.remember(&y, 25., 100., false));
    let batch = a.prepare_progress_flush().unwrap();
    assert!(b.remember(&x, 40., 100., false));
    b.save();
    assert!(a.remember(&y, 30., 100., false));
    a.finish_progress_flush(batch.run());
    assert!(!a.has_in_flight_flush());
    assert_eq!(a.resume(&x), 40.);
    assert_eq!(a.resume(&y), 30.);
    assert!(a.remember(&x, 55., 100., false));
    let batch = a.prepare_progress_flush().unwrap();
    a.finish_progress_flush(batch.run());
    assert!(!a.is_dirty());
    let disk = Store::load_from_dir(dir.path());
    assert_eq!(disk.resume(&x), 55.);
    assert_eq!(disk.resume(&y), 30.);
}

#[test]
fn corrupt_records_during_flush_block_retries_until_refresh() {
    let dir = TestDir::new("store-flush-blocked");
    let x = MediaUri::parse("episode.mkv");
    let mut a = Store::load_from_dir(dir.path());
    assert!(a.remember(&x, 30., 100., false));
    let batch = a.prepare_progress_flush().unwrap();
    let path = dir.join("records.tsv");
    std::fs::write(&path, "broken").unwrap();
    a.finish_progress_flush(batch.run());
    assert!(a.is_records_write_blocked());
    assert!(!a.has_in_flight_flush());
    assert!(a.prepare_progress_flush().is_none());
    a.save_on_shutdown();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "broken");
    std::fs::write(&path, "").unwrap();
    a.refresh_from_disk();
    assert!(!a.is_records_write_blocked());
    assert_eq!(Store::load_from_dir(dir.path()).resume(&x), 30.);
}

#[test]
fn reset_preserves_favorite_extensions_and_unrelated_pending_edits() {
    let dir = TestDir::new("store-reset-extras");
    let x = MediaUri::parse("https://example.test/x.mp4");
    let y = MediaUri::parse("y.mp4");
    let path = dir.join("records.tsv");
    let key = hex_str(&x.to_uri_string());
    std::fs::write(&path, format!("{key}\t1\t20.000\t100.000\tmore\tdata\n")).unwrap();
    let mut store = Store::load_from_dir(dir.path());
    assert!(store.remember(&y, 15., 100., false));
    let pending = store.prepare_progress_flush().unwrap();
    assert!(store.reset_progress(&x).unwrap());
    assert!(!store.reset_progress(&x).unwrap());
    store.finish_progress_flush(pending.run());
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains(&format!("{key}\t1\t0.000\t0.000\tmore\tdata\n"))
    );
    let disk = Store::load_from_dir(dir.path());
    assert!(disk.is_favorite(&x));
    assert_eq!(disk.resume(&x), 0.);
    assert_eq!(disk.resume(&y), 15.);
}

#[test]
fn overlapping_aborted_flush_receipt_cannot_steal_new_flush_or_drop_edits() {
    let dir = TestDir::new("store-flush-fenced-overlap");
    let clip = MediaUri::parse("overlap.mkv");
    let mut store = Store::load_from_dir(dir.path());
    assert!(store.remember(&clip, 20., 100., false));
    store.save();

    // Prepare flush #1 and let it commit to disk before EOF aborts it on the UI thread.
    assert!(store.remember(&clip, 30., 100., false));
    let flush1 = store.prepare_progress_flush().unwrap();
    let flush1_id = flush1.id();
    let receipt1 = flush1.run();
    assert!(receipt1.is_committed());

    // EOF aborts flush #1 and queues 100% completion, allowing flush #2 to be prepared.
    assert!(store.remember(&clip, 100., 100., true));
    let flush2 = store.prepare_progress_flush().unwrap();
    assert!(flush2.id() > flush1_id);

    // Late receipt #1 (whether Committed, Blocked, Retry, or Cancelled) must be ignored
    // without stealing flush #2's active state, poisoning write_guard, or dropping edits.
    store.finish_progress_flush(receipt1);
    assert!(store.has_in_flight_flush());
    assert!(store.is_dirty());
    assert!(!store.is_records_write_blocked());

    store.finish_progress_flush(super::ProgressFlushReceipt {
        flush_id: flush1_id,
        outcome: super::ProgressFlushOutcome::Blocked,
    });
    assert!(!store.is_records_write_blocked());
    assert!(store.has_in_flight_flush());

    // Flush #2 uses flush #1's committed position (30.0) and saves EOF completion cleanly.
    let receipt2 = flush2.run();
    assert!(receipt2.is_committed());
    store.finish_progress_flush(receipt2);
    assert!(!store.has_in_flight_flush());
    assert!(!store.is_dirty());
    let reopened = Store::load_from_dir(dir.path());
    assert_eq!(reopened.resume(&clip), 0.);
    assert_eq!(reopened.progress_ratio(&clip), None);
    assert_eq!(reopened.watched_ratio(&clip), Some(1.0));
}

#[test]
fn save_wouldblock_abort_allows_fenced_second_flush_without_stale_receipt_interference() {
    let dir = TestDir::new("store-flush-wouldblock-overlap");
    let clip = MediaUri::parse("wouldblock.mkv");
    let mut store = Store::load_from_dir(dir.path());
    assert!(store.remember(&clip, 25., 100., false));
    let flush1 = store.prepare_progress_flush().unwrap();

    // Sync save hits WouldBlock after aborting flush #1.
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    store.save();
    drop(lock);

    // A newer progress sample and flush #2 can now be prepared before flush #1's receipt returns.
    assert!(store.remember(&clip, 40., 100., false));
    let flush2 = store.prepare_progress_flush().unwrap();
    assert!(flush2.id() > flush1.id());

    let receipt1 = flush1.run();
    assert_eq!(receipt1.outcome, super::ProgressFlushOutcome::Cancelled);
    store.finish_progress_flush(receipt1);
    assert!(store.has_in_flight_flush());
    assert!(store.is_dirty());

    let receipt2 = flush2.run();
    assert!(receipt2.is_committed());
    store.finish_progress_flush(receipt2);
    assert!(!store.has_in_flight_flush());
    assert!(!store.is_dirty());
    assert_eq!(Store::load_from_dir(dir.path()).resume(&clip), 40.);
}

#[test]
fn clear_progress_aborts_in_flight_before_locking_and_in_memory_clear_drops_in_flight() {
    let dir = TestDir::new("store-clear-aborts-before-lock");
    let clip = MediaUri::parse("clear-abort.mkv");
    let mut store = Store::load_from_dir(dir.path());
    assert!(store.remember(&clip, 25., 100., false));
    let flush = store.prepare_progress_flush().unwrap();

    // Even when `records.lock` is contended, `clear_progress` must cancel the in-flight flush first.
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    assert_eq!(
        store.clear_progress().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(lock);
    let receipt = flush.run();
    assert_eq!(receipt.outcome, super::ProgressFlushOutcome::Cancelled);
    store.finish_progress_flush(receipt);
    assert!(!store.has_in_flight_flush());
    assert!(Store::load_from_dir(dir.path()).records().is_empty());

    // In-memory clear path (`target_dir() == None`) must also clear in-flight state.
    assert!(store.remember(&clip, 30., 100., false));
    let flush_mem = store.prepare_progress_flush().unwrap();
    assert_eq!(
        store.clear_progress_in_memory(super::RecordSync::ClearAll),
        1
    );
    assert!(!store.has_in_flight_flush());
    assert_eq!(
        flush_mem.run().outcome,
        super::ProgressFlushOutcome::Cancelled
    );
}

#[test]
fn reverted_or_sub_millisecond_identical_progress_edits_do_not_rewrite_records_tsv() {
    let dir = TestDir::new("store-skip-noop-writes");
    let clip = MediaUri::parse("https://example.test/movie.mkv");
    let key = hex_str(&clip.to_uri_string());
    let path = dir.join("records.tsv");
    let completed_clip = MediaUri::parse("https://example.test/completed.mkv");
    let completed_key = hex_str(&completed_clip.to_uri_string());
    // Use 4-decimal formatting as a sentinel: `read_records` accepts it without `needs_rewrite`,
    // whereas `write_records` would rewrite it to 3 decimals (`42.123\t120.456`).
    let sentinel = format!("{completed_key}\t0\t60.0000\t60.0000\n{key}\t0\t42.1230\t120.4560\n");
    std::fs::write(&path, &sentinel).unwrap();

    let mut store = Store::load_from_dir(dir.path());
    assert!(!store.is_dirty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), sentinel);

    // 1. Seek away and back to an equivalent millisecond position before any flush -> edit cancels out.
    assert!(store.remember(&clip, 80.0, 120.456, false));
    assert!(store.is_dirty());
    assert!(store.remember(&clip, 42.1234, 120.4561, false));
    assert!(!store.is_dirty());
    assert!(store.prepare_progress_flush().is_none());
    store.save();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), sentinel);

    // 2. Replaying an already-completed item partway and reaching EOF again before any flush ->
    //    edit cancels out back to `(60.0, 60.0)` without dirtying or rewriting `records.tsv`.
    assert!(store.remember(&completed_clip, 15.0, 60.0, false));
    assert!(store.is_dirty());
    assert!(store.remember(&completed_clip, 60.0, 60.0, true));
    assert!(!store.is_dirty());
    assert!(!store.remember(&completed_clip, 60.0, 60.0, true));
    assert!(store.prepare_progress_flush().is_none());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), sentinel);

    // 3. Even when a flush commits an edit whose serialized `{:.3}` matches disk (e.g. after an
    //    aborted in-flight flush that cancelled before writing), `ProgressFlush::commit` and
    //    `sync_records` both skip `write_records`.
    assert!(store.remember(&clip, 85.0, 120.456, false));
    let aborted = store.prepare_progress_flush().unwrap();
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    store.save(); // aborts `aborted` without committing due to lock contention
    drop(lock);
    assert_eq!(
        aborted.run().outcome,
        super::ProgressFlushOutcome::Cancelled
    );

    // Returning to `42.1234` while `clip` is in `active_flush` keeps the edit so a real
    // racing commit would be rolled back, yet because disk still holds `42.1230` (`42.123`),
    // committing the flush detects serialized equality and skips rewriting `records.tsv`.
    assert!(store.remember(&clip, 42.1234, 120.4561, false));
    assert!(store.is_dirty());
    let flush = store.prepare_progress_flush().unwrap();
    let receipt = flush.run();
    assert!(receipt.is_committed());
    store.finish_progress_flush(receipt);
    assert!(!store.is_dirty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), sentinel);

    // 4. Synchronous `save()` (`sync_records`) likewise skips `write_records` on identical `{:.3}`.
    assert!(store.remember(&clip, 90.0, 120.456, false));
    let aborted_sync = store.prepare_progress_flush().unwrap();
    let lock = fs_util::lock_file(&dir.join("records.lock")).unwrap();
    store.save();
    drop(lock);
    assert_eq!(
        aborted_sync.run().outcome,
        super::ProgressFlushOutcome::Cancelled
    );
    assert!(store.remember(&clip, 42.1234, 120.4561, false));
    assert!(store.is_dirty());
    store.save();
    assert!(!store.is_dirty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), sentinel);
}

#[test]
fn eof_persists_full_watched_ratio_across_reloads_including_short_clips_without_enabling_resume() {
    let dir = TestDir::new("store-eof-watched-ratio");
    let ep = MediaUri::Plugin {
        plugin_id: "community.bilibili".into(),
        source_id: "recommend".into(),
        entry_id: "ugc:BV1xx:1001".into(),
    };
    let short_ep = MediaUri::Plugin {
        plugin_id: "community.bilibili".into(),
        source_id: "recommend".into(),
        entry_id: "ugc:BV1xx:1002".into(),
    };

    let mut store = Store::load_from_dir(dir.path());
    assert!(store.remember(&ep, 120.0, 600.0, false));
    assert_eq!(store.progress_ratio(&ep), Some(0.2));
    assert_eq!(store.watched_ratio(&ep), Some(0.2));
    assert_eq!(store.resume(&ep), 120.0);

    // Reaching EOF upgrades watched_ratio to 1.0 while clearing resume / progress_ratio.
    assert!(store.remember(&ep, 600.0, 600.0, true));
    // Short clips (< 5s) with no prior mid-stream sample also record 1.0 on EOF.
    assert!(store.remember(&short_ep, 3.2, 3.2, true));
    store.save();

    let reopened = Store::load_from_dir(dir.path());
    for completed in [&ep, &short_ep] {
        assert_eq!(reopened.watched_ratio(completed), Some(1.0));
        assert_eq!(reopened.progress_ratio(completed), None);
        assert_eq!(reopened.resume(completed), 0.0);
    }
}

#[test]
fn non_shareable_uri_rows_still_validate_trailing_columns_and_fail_closed_when_corrupt() {
    let dir = TestDir::new("store-private-row-fail-closed");
    let private_uri = hex_str("https://a.test/1?ticket=private");
    let valid_uri = hex_str("iris-plugin://provider/source/item");

    // 1. `records.tsv`: private URI with oversized or control-char extra tail MUST fail closed
    //    instead of returning `NeedsRewrite` and clobbering the file.
    let bad_records = format!(
        "{valid_uri}\t1\t10\t100\n{private_uri}\t1\t20\t100\t{}\n",
        "x".repeat(5000)
    );
    let records_path = dir.join("records.tsv");
    std::fs::write(&records_path, &bad_records).unwrap();

    // 2. `recent.tsv`: private URI with malformed hex title or bad extra tail MUST fail closed.
    let bad_recent = format!("{valid_uri}\n{private_uri}\tNOT_VALID_HEX!\n");
    let recent_path = dir.join("recent.tsv");
    std::fs::write(&recent_path, &bad_recent).unwrap();

    let mut store = Store::load_from_dir(dir.path());
    assert!(store.is_records_write_blocked());
    assert!(store.is_recent_write_blocked());
    assert_eq!(std::fs::read_to_string(&records_path).unwrap(), bad_records);
    assert_eq!(std::fs::read_to_string(&recent_path).unwrap(), bad_recent);

    let candidate = MediaUri::parse("iris-plugin://provider/source/new");
    assert!(store.toggle_favorite(&candidate));
    store.push_recent(&candidate);
    store.save();
    assert_eq!(std::fs::read_to_string(&records_path).unwrap(), bad_records);
    assert_eq!(std::fs::read_to_string(&recent_path).unwrap(), bad_recent);
}

#[test]
fn watched_intervals_survive_flush_skip_gaps_and_reset_with_progress() {
    let dir = TestDir::new("watched-intervals");
    let uri = MediaUri::from(Path::new("/videos/demo.mp4"));
    let mut store = Store::load_from_dir(dir.path());
    store.bind_playback_record(Some(&uri));
    store.watch_interval(0., 10., 100.);
    store.watch_interval(12., 2., 100.);
    store.watch_interval(70., 80., 100.);
    store.remember(&uri, 80., 100., false);
    let receipt = store.prepare_progress_flush().unwrap().run();
    store.finish_progress_flush(receipt);
    let mut reopened = Store::load_from_dir(dir.path());
    reopened.bind_playback_record(Some(&uri));
    let ranges = reopened.watched().unwrap().ranges().collect::<Vec<_>>();
    assert_eq!(ranges.len(), 2);
    assert!(ranges[0].1 < 0.11 && ranges[1].0 > 0.69);
    reopened.suppress_playback_progress(true);
    reopened.watch_interval(10., 70., 100.);
    assert!(reopened.watched().is_none());
    reopened.suppress_playback_progress(false);
    assert_eq!(reopened.watched().unwrap().ranges().count(), 2);
    reopened.reset_progress(&uri).unwrap();
    assert!(reopened.watched().is_none());
}

#[test]
fn concurrent_coverage_survives_refresh_save_and_late_receipts() {
    enum At {
        BeforeSample,
        Save,
        Receipt,
        NewerSample,
    }
    for at in [At::BeforeSample, At::Save, At::Receipt, At::NewerSample] {
        let dir = TestDir::new("watched-concurrent");
        let clip = MediaUri::parse("episode.mp4");
        let mut a = Store::load_from_dir(dir.path());
        let mut b = Store::load_from_dir(dir.path());
        a.bind_playback_record(Some(&clip));
        b.bind_playback_record(Some(&clip));
        a.watch_interval(10., 11., 100.);
        if !matches!(at, At::BeforeSample) {
            assert!(a.remember(&clip, 11., 100., false));
        }
        let flush = matches!(at, At::Receipt | At::NewerSample)
            .then(|| a.prepare_progress_flush().unwrap());
        b.watch_interval(60., 61., 100.);
        assert!(b.remember(&clip, 61., 100., false));
        b.save();
        let mut expected = *b.watched().unwrap();
        expected.mark(10., 11., 100.);
        let position = match at {
            At::BeforeSample => {
                a.refresh_from_disk();
                assert!(a.remember(&clip, 11., 100., false));
                11.
            }
            At::Save | At::Receipt => 61.,
            At::NewerSample => {
                a.watch_interval(11., 12., 100.);
                assert!(a.remember(&clip, 12., 100., false));
                expected.mark(11., 12., 100.);
                12.
            }
        };
        if let Some(flush) = flush {
            a.finish_progress_flush(flush.run());
            assert_eq!(a.watched(), Some(&expected));
        }
        a.save();
        assert!(!a.is_dirty());
        let disk = Store::load_from_dir(dir.path());
        assert_eq!(disk.resume(&clip), position);
        assert_eq!(disk.records()[&clip.to_uri_string()].watched, expected);
    }
}

#[test]
fn pending_coverage_cannot_restore_a_reset_or_cross_a_duration_change() {
    for replacement in [None, Some(100.), Some(200.)] {
        let dir = TestDir::new("watched-reset");
        let clip = MediaUri::parse("episode.mp4");
        let mut a = Store::load_from_dir(dir.path());
        a.bind_playback_record(Some(&clip));
        a.watch_interval(10., 11., 100.);
        assert!(a.remember(&clip, 11., 100., false));
        a.save();
        let mut b = Store::load_from_dir(dir.path());
        a.watch_interval(30., 31., 100.);
        assert!(a.remember(&clip, 31., 100., false));
        let flush = a.prepare_progress_flush().unwrap();
        assert!(b.reset_progress(&clip).unwrap());
        let mut expected = super::Watched::default();
        if let Some(duration) = replacement {
            b.bind_playback_record(Some(&clip));
            b.watch_interval(60., 61., duration);
            assert!(b.remember(&clip, 61., duration, false));
            b.save();
            expected.mark(60., 61., duration);
            if duration == 100. {
                expected.mark(30., 31., 100.);
            }
        }
        a.finish_progress_flush(flush.run());
        a.save_on_shutdown();
        let disk = Store::load_from_dir(dir.path());
        if replacement.is_some() {
            assert_eq!(disk.records()[&clip.to_uri_string()].watched, expected);
        } else {
            assert!(disk.records().is_empty());
            assert!(a.watched().is_none());
        }
    }
}

#[test]
fn watched_tail_is_strict_and_preserves_unknown_columns() {
    let dir = TestDir::new("watched-extension");
    let uri = MediaUri::from(Path::new("/videos/demo.mp4"));
    let key = hex_str(&uri.to_uri_string());
    let path = dir.join("records.tsv");
    std::fs::write(&path, format!("{key}\t0\t15\t100\textra\tvalue\n")).unwrap();
    let mut store = Store::load_from_dir(dir.path());
    store.bind_playback_record(Some(&uri));
    store.watch_interval(15., 18., 100.);
    store.remember(&uri, 18., 100., false);
    store.save();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("\twatched=") && saved.ends_with("\textra\tvalue\n"));
    assert!(!store.remember(&uri, 0.0001, 0.0001, true));

    let mixed = "ABcD0123456789ef".repeat(16);
    let upper = format!(
        "{}\t0\t15\t100\twatched={mixed}\textra\tvalue\n",
        key.to_ascii_uppercase()
    );
    std::fs::write(&path, upper).unwrap();
    let mut store = Store::load_from_dir(&dir);
    assert_eq!(
        store.records()[&uri.to_uri_string()].watched.0,
        [0xabcd_0123_4567_89ef; 16]
    );
    assert!(store.toggle_favorite(&uri));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!(
            "{key}\t1\t15.000\t100.000\twatched={}\textra\tvalue\n",
            mixed.to_ascii_lowercase()
        )
    );
    for corrupt in [
        saved.replace("watched=", "watched=!"),
        format!("{key}\t0\t15\t100\twatched={}!\n", &mixed[..255]),
        saved.replace("extra", "watched=future"),
        saved.replace("100.000", "0.0001"),
        saved.replace('\n', "\r\r\n"),
    ] {
        std::fs::write(&path, &corrupt).unwrap();
        let mut store = Store::load_from_dir(dir.path());
        assert!(store.is_records_write_blocked());
        assert!(super::validate_records_tsv_bytes(corrupt.as_bytes()).is_err());
        assert!(store.clear_progress().is_err());
        store.save();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), corrupt);
    }
}
