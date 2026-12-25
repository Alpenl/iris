//! Headless `.m3u`/`.m3u8` playlist import/export and persistent `QueueStore` helpers
//! for [`CatalogController`].

use std::path::{Path, PathBuf};

use iris_core::catalog::QueueItem;
use iris_core::fs_util;
use iris_core::playlist::{
    PlaylistEntry, PlaylistError, parse_local_playlist_file, write_m3u8_file,
};
use iris_core::store::QueueStore;

use super::CatalogController;

/// Result of importing parsed `.m3u` / `.m3u8` playlist entries into [`CatalogController`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistImportOutcome {
    pub added: usize,
    pub skipped: usize,
    pub auto_open: Option<QueueItem>,
}

/// Result of exporting the current queue to a local `.m3u8` file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaylistExportOutcome {
    pub exported: usize,
    pub skipped: usize,
}

/// Converts parsed [`PlaylistEntry`] items into deduplicable [`QueueItem`]s.
pub fn playlist_entries_to_queue_items(entries: Vec<PlaylistEntry>) -> Vec<QueueItem> {
    entries
        .into_iter()
        .map(PlaylistEntry::into_queue_item)
        .collect()
}

/// Reads and parses a local `.m3u` / `.m3u8` file off the UI thread (never via `libmpv`).
pub fn load_playlist_from_path(path: &Path) -> Result<(Vec<QueueItem>, usize), PlaylistError> {
    let parsed = parse_local_playlist_file(path)?;
    Ok((
        playlist_entries_to_queue_items(parsed.entries),
        parsed.skipped_count,
    ))
}

/// Picks a valid initial directory for the native `.m3u8` save dialog.
pub fn default_playlist_export_dir(local_folder: Option<&Path>) -> PathBuf {
    if let Some(dir) = local_folder.filter(|p| p.is_dir()) {
        return dir.to_path_buf();
    }
    if let Some(dir) = fs_util::data_dir().filter(|p| p.is_dir()) {
        return dir;
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Export using the path chosen in the save dialog, before adding an extension.
pub fn export_queue_to_m3u8_file(
    items: &[QueueItem],
    dest: &Path,
) -> Result<PlaylistExportOutcome, PlaylistError> {
    let exported = write_m3u8_file(items, dest)?;
    Ok(PlaylistExportOutcome {
        exported,
        skipped: items.len() - exported,
    })
}

impl CatalogController {
    pub fn queue_store(&self) -> &QueueStore {
        &self.queue_store
    }

    pub fn is_queue_write_blocked(&self) -> bool {
        self.queue_store.is_write_blocked()
    }

    pub fn queue_items_snapshot(&self) -> Vec<QueueItem> {
        self.queue.items().to_vec()
    }

    /// Appends imported playlist items into `PlayQueue`, persists `queue.json`, and
    /// returns the first item to auto-open when the player is idle.
    pub fn import_playlist_items(
        &mut self,
        items: Vec<QueueItem>,
        skipped: usize,
        player_idle: bool,
    ) -> PlaylistImportOutcome {
        let (added, auto_open) = self.extend_queue_with_idle_check(items, player_idle);
        if added > 0 {
            let _ = self.save_queue();
        }
        PlaylistImportOutcome {
            added,
            skipped,
            auto_open,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PlaylistExportOutcome, default_playlist_export_dir, export_queue_to_m3u8_file,
        load_playlist_from_path,
    };
    use iris_core::catalog::QueueItem;
    use iris_core::library::Kind;
    use iris_core::media_uri::MediaUri;
    use iris_core::playlist::PlaylistError;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempPlaylistDir(PathBuf);
    impl TempPlaylistDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "iris-app-playlist-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempPlaylistDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn playlist_export_skips_session_only_links_and_their_titles() {
        let dir = TempPlaylistDir::new("session-only");
        let source = dir.0.join("in.m3u8");
        std::fs::write(
            &source,
            concat!(
                "#EXTM3U\n",
                "#EXTINF:-1,Private query\nhttps://example.org/a.mp4?token=secret\n",
                "#EXTINF:-1,Private fragment\nhttps://example.org/b.mp4#secret\n",
                "#EXTINF:-1,Private login\nhttps://user:secret@example.org/c.mp4\n",
                "#EXTINF:-1,Public\nhttps://example.org/d.mp4\n",
            ),
        )
        .unwrap();
        let (items, skipped) = load_playlist_from_path(&source).unwrap();
        assert_eq!((items.len(), skipped), (4, 0));

        let dest = dir.0.join("out.m3u8");
        let mixed = export_queue_to_m3u8_file(&items, &dest).unwrap();
        assert_eq!((mixed.exported, mixed.skipped), (1, 3));
        let text = std::fs::read_to_string(&dest).unwrap();
        assert_eq!(
            text,
            "#EXTM3U\n#EXTINF:-1,Public\nhttps://example.org/d.mp4\n"
        );

        let private = export_queue_to_m3u8_file(&items[..3], &dest).unwrap();
        assert_eq!((private.exported, private.skipped), (0, 3));
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), text);
    }

    #[test]
    fn playlist_export_rejects_overflow_before_replacing_the_destination() {
        use iris_core::playlist::{MAX_PLAYLIST_BYTES, MAX_PLAYLIST_ENTRIES};
        let dir = TempPlaylistDir::new("limits");
        let dest = dir.0.join("playlist.m3u8");
        let entries: Vec<_> = (0..=MAX_PLAYLIST_ENTRIES)
            .map(|i| {
                QueueItem::new(
                    MediaUri::HttpUrl(format!("https://example.org/{i}.mp4")),
                    "clip",
                    Kind::Video,
                )
            })
            .collect();
        let boundary = &entries[..MAX_PLAYLIST_ENTRIES];
        export_queue_to_m3u8_file(boundary, &dest).unwrap();
        let (loaded, skipped) = load_playlist_from_path(&dest).unwrap();
        assert_eq!(loaded.len(), MAX_PLAYLIST_ENTRIES);
        assert_eq!(skipped, 0);
        let original = std::fs::read(&dest).unwrap();
        assert_eq!(
            export_queue_to_m3u8_file(&entries, &dest),
            Err(PlaylistError::TooManyEntries {
                limit: MAX_PLAYLIST_ENTRIES
            })
        );
        assert_eq!(std::fs::read(&dest).unwrap(), original);

        let long = "a".repeat(4096);
        let oversized: Vec<_> = (0..MAX_PLAYLIST_BYTES / long.len())
            .map(|i| {
                QueueItem::new(
                    MediaUri::HttpUrl(format!("https://example.org/{i}/{long}.mp4")),
                    "clip",
                    Kind::Video,
                )
            })
            .collect();
        for file in [&dest, &dir.0.join("missing.m3u8")] {
            assert_eq!(
                export_queue_to_m3u8_file(&oversized, file),
                Err(PlaylistError::TooLarge {
                    limit: MAX_PLAYLIST_BYTES
                })
            );
        }
        assert!(!dir.0.join("missing.m3u8").exists());
        assert_eq!(std::fs::read(dest).unwrap(), original);
    }

    #[test]
    fn playlist_export_only_replaces_the_confirmed_path() {
        let dir = TempPlaylistDir::new("suffix");
        let items = [QueueItem::new(
            MediaUri::HttpUrl("https://example.org/clip.mp4".into()),
            "Clip",
            Kind::Video,
        )];
        for name in ["mix", "my.mix"] {
            let chosen = dir.0.join(name);
            let dest = dir.0.join(format!("{name}.m3u8"));
            export_queue_to_m3u8_file(&items, &chosen).unwrap();
            assert!(!chosen.exists());
            assert_eq!(load_playlist_from_path(&dest).unwrap().0, items);

            std::fs::write(&dest, b"keep").unwrap();
            assert_eq!(
                export_queue_to_m3u8_file(&items, &chosen),
                Err(PlaylistError::DestinationExists)
            );
            assert_eq!(std::fs::read(&dest).unwrap(), b"keep");
            export_queue_to_m3u8_file(&items, &dest).unwrap();
            assert_eq!(load_playlist_from_path(&dest).unwrap().0, items);
        }
        let m3u = dir.0.join("list.M3U");
        export_queue_to_m3u8_file(&items, &m3u).unwrap();
        assert_eq!(load_playlist_from_path(&m3u).unwrap().0, items);
    }

    #[test]
    fn playlist_export_import_roundtrip() {
        let dir = TempPlaylistDir::new("roundtrip");
        let clip = dir.0.join("ep01.mp4");
        std::fs::write(&clip, b"v").unwrap();
        let resolved_clip = iris_core::library::safe_resolve_path(&clip);

        assert_eq!(
            default_playlist_export_dir(Some(&dir.0)),
            dir.0.to_path_buf()
        );

        let items = vec![
            QueueItem::new(MediaUri::Local(resolved_clip.clone()), "EP 01", Kind::Video),
            QueueItem::new(
                MediaUri::HttpUrl("https://cdn.example.com/audio.mp3".into()),
                "Podcast",
                Kind::Audio,
            ),
            QueueItem::new(
                MediaUri::Plugin {
                    plugin_id: "iris.webdav".into(),
                    source_id: "nas".into(),
                    entry_id: "/remote.mkv".into(),
                },
                "Remote NAS",
                Kind::Video,
            ),
        ];

        let out_file = dir.0.join("exported.m3u8");
        let outcome = export_queue_to_m3u8_file(&items, &out_file).unwrap();
        assert_eq!(
            outcome,
            PlaylistExportOutcome {
                exported: 2,
                skipped: 1,
            }
        );

        let (loaded, skipped) = load_playlist_from_path(&out_file).unwrap();
        assert_eq!(skipped, 0);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].uri, MediaUri::Local(resolved_clip));
        assert_eq!(loaded[0].title, "EP 01");
        assert_eq!(loaded[1].kind, Kind::Audio);

        let hls_file = dir.0.join("live.m3u8");
        std::fs::write(&hls_file, "#EXTM3U\n#EXT-X-TARGETDURATION:4\nseg0.ts\n").unwrap();
        assert_eq!(
            load_playlist_from_path(&hls_file),
            Err(PlaylistError::HlsManifestNotSupported)
        );

        // Zero-exportable queue (plugin-only) must not create or overwrite the destination file.
        let plugin_only = vec![items[2].clone()];
        let missing_dest = dir.0.join("should-not-exist.m3u8");
        assert_eq!(
            export_queue_to_m3u8_file(&plugin_only, &missing_dest).unwrap(),
            PlaylistExportOutcome {
                exported: 0,
                skipped: 1,
            }
        );
        assert!(!missing_dest.exists());

        let existing_dest = dir.0.join("keep-existing.m3u8");
        std::fs::write(&existing_dest, "#EXTM3U\nkeep.mp4\n").unwrap();
        assert_eq!(
            export_queue_to_m3u8_file(&plugin_only, &existing_dest).unwrap(),
            PlaylistExportOutcome {
                exported: 0,
                skipped: 1,
            }
        );
        assert_eq!(
            std::fs::read_to_string(&existing_dest).unwrap(),
            "#EXTM3U\nkeep.mp4\n"
        );
    }
}
