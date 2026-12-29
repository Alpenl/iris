//! Off-UI-thread folder scanning and photo header preparation (`safe_resolve_path` + `scan_local_or_share`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;

use crate::archive::{self, ArchiveDirectory, ArchiveEntry, ArchiveError, ArchiveStaging};
use crate::catalog::LocalDirectory;
use crate::library::{self, Entry, FolderEntry, Kind, ScanResult};
use crate::media_uri::MediaUri;
use crate::photo::{self, Photo};

/// Scanned directory backing a prepared open — either a local folder or a read-only archive.
#[derive(Clone, Debug)]
pub enum PreparedDirectory {
    Local(Arc<LocalDirectory>),
    Archive(Arc<ArchiveDirectory>),
}

impl Default for PreparedDirectory {
    fn default() -> Self {
        Self::Local(Arc::default())
    }
}

impl PreparedDirectory {
    pub fn as_local(&self) -> Option<&Arc<LocalDirectory>> {
        match self {
            Self::Local(dir) => Some(dir),
            Self::Archive(_) => None,
        }
    }

    pub fn as_archive(&self) -> Option<&Arc<ArchiveDirectory>> {
        match self {
            Self::Local(_) => None,
            Self::Archive(dir) => Some(dir),
        }
    }

    pub fn folder(&self) -> Option<&Path> {
        self.as_local().and_then(|dir| dir.folder())
    }

    pub fn archive_path(&self) -> Option<&Path> {
        self.as_archive().map(|dir| dir.archive_path())
    }

    pub fn entries(&self) -> &[Entry] {
        self.as_local().map_or(&[], |dir| dir.entries())
    }

    pub fn archive_entries(&self) -> &[ArchiveEntry] {
        self.as_archive().map_or(&[], |dir| dir.entries())
    }

    pub fn subfolders(&self) -> &[FolderEntry] {
        self.as_local().map_or(&[], |dir| dir.subfolders())
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Self::Local(dir) => dir.entries.is_empty() && dir.subfolders.is_empty(),
            Self::Archive(dir) => dir.entries.is_empty(),
        }
    }
}

/// A bad photo is not a playable item. Keep the already-scanned entries so
/// the caller can still select a neighbour, including on a cold folder or archive open.
#[derive(Debug)]
pub struct UnreadablePhoto {
    pub uri: MediaUri,
    pub directory: PreparedDirectory,
}

impl UnreadablePhoto {
    pub fn path(&self) -> Option<&Path> {
        self.uri.as_local_path()
    }
}

impl std::fmt::Display for UnreadablePhoto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unable to read photo")
    }
}

pub(super) enum PreparedTarget {
    None,
    Local {
        path: PathBuf,
        kind: Option<Kind>,
        photo: Option<Photo>,
        native_photo: bool,
    },
    ArchivePhoto {
        archive: PathBuf,
        entry: String,
        display_name: String,
        bytes: Arc<[u8]>,
        photo: Photo,
        native_photo: bool,
    },
    ArchiveMedia {
        archive: PathBuf,
        entry: String,
        display_name: String,
        kind: Kind,
        staging: Arc<ArchiveStaging>,
    },
}

/// A folder/archive scan and photo probe done off the UI thread, ready to load.
pub struct Prepared {
    pub(super) directory: PreparedDirectory,
    pub(super) target: PreparedTarget,
}

impl Prepared {
    /// The local file that will load, if any; local records are keyed by this path.
    pub fn target(&self) -> Option<&Path> {
        match &self.target {
            PreparedTarget::Local { path, .. } => Some(path.as_path()),
            _ => None,
        }
    }

    /// Canonical [`MediaUri`] of the item that will load, if any.
    pub fn target_uri(&self) -> Option<MediaUri> {
        match &self.target {
            PreparedTarget::None => None,
            PreparedTarget::Local { path, .. } => Some(MediaUri::Local(path.clone())),
            PreparedTarget::ArchivePhoto { archive, entry, .. }
            | PreparedTarget::ArchiveMedia { archive, entry, .. } => {
                Some(MediaUri::archive(archive.clone(), entry.clone()))
            }
        }
    }

    /// Bounded in-memory bytes for an archive photo (never written to a temp file).
    pub fn archive_photo_bytes(&self) -> Option<&Arc<[u8]>> {
        match &self.target {
            PreparedTarget::ArchivePhoto { bytes, .. } => Some(bytes),
            _ => None,
        }
    }

    /// Private RAII staging directory for a timed video/audio archive entry, if any.
    pub fn archive_staging(&self) -> Option<&Arc<ArchiveStaging>> {
        match &self.target {
            PreparedTarget::ArchiveMedia { staging, .. } => Some(staging),
            _ => None,
        }
    }

    pub fn is_archive_target(&self) -> bool {
        matches!(
            self.target,
            PreparedTarget::ArchivePhoto { .. } | PreparedTarget::ArchiveMedia { .. }
        )
    }

    pub fn folder(&self) -> Option<&Path> {
        self.directory.folder()
    }

    pub fn archive_path(&self) -> Option<&Path> {
        self.directory.archive_path()
    }

    pub fn directory(&self) -> &PreparedDirectory {
        &self.directory
    }

    pub fn entries(&self) -> &[Entry] {
        self.directory.entries()
    }

    pub fn archive_entries(&self) -> &[ArchiveEntry] {
        self.directory.archive_entries()
    }

    pub fn subfolders(&self) -> &[FolderEntry] {
        self.directory.subfolders()
    }

    pub fn kind(&self) -> Option<Kind> {
        match &self.target {
            PreparedTarget::None => None,
            PreparedTarget::Local { kind, .. } => *kind,
            PreparedTarget::ArchivePhoto { .. } => Some(Kind::Photo),
            PreparedTarget::ArchiveMedia { kind, .. } => Some(*kind),
        }
    }

    pub(super) fn native_photo(&self) -> bool {
        match &self.target {
            PreparedTarget::Local { native_photo, .. }
            | PreparedTarget::ArchivePhoto { native_photo, .. } => *native_photo,
            _ => false,
        }
    }

    fn target_is_preview_format(&self) -> bool {
        match &self.target {
            PreparedTarget::Local { path, .. } => photo::is_preview_format(path),
            PreparedTarget::ArchivePhoto { entry, .. } => {
                photo::is_preview_format(Path::new(entry))
            }
            _ => false,
        }
    }

    fn photo_ref(&self) -> Option<&Photo> {
        match &self.target {
            PreparedTarget::Local { photo, .. } => photo.as_ref(),
            PreparedTarget::ArchivePhoto { photo, .. } => Some(photo),
            _ => None,
        }
    }

    /// Version of the actual photo (or backing archive file) chosen by the scan.
    pub fn photo_version(&self) -> Option<&photo::FileVersion> {
        self.photo_ref()?.version()
    }

    /// A GIF or a PNG/WebP advertising animation. Decode must still confirm
    /// a second frame before showing playback controls.
    pub fn animation_candidate(&self) -> Option<&Photo> {
        self.photo_ref().filter(|photo| photo.animation_candidate)
    }

    /// The first TIFF IFD can be a small thumbnail. Use the dimensions of
    /// the verified sensor or JPEG XL codestream, preserving the file version.
    pub fn select_preview(
        &mut self,
        stored: (u32, u32),
        orientation: u16,
        display: (u32, u32),
    ) -> bool {
        let is_preview = self.target_is_preview_format();
        let has_version = self.photo_version().is_some();
        let valid = self.kind() == Some(Kind::Photo)
            && is_preview
            && has_version
            && (1..=8).contains(&orientation)
            && stored.0 > 0
            && stored.1 > 0
            && stored.0.max(stored.1) <= 16_384
            && u64::from(stored.0) * u64::from(stored.1) <= 100_000_000
            && crate::geometry::OrientationTransform::from_exif_orientation(orientation)
                .transformed_dimensions(stored.0, stored.1)
                == display;
        let (header, native_photo) = match &mut self.target {
            PreparedTarget::Local {
                photo,
                native_photo,
                ..
            } => {
                *native_photo = false;
                let Some(header) = photo.as_mut() else {
                    return false;
                };
                (header, native_photo)
            }
            PreparedTarget::ArchivePhoto {
                photo,
                native_photo,
                ..
            } => {
                *native_photo = false;
                (photo, native_photo)
            }
            _ => return false,
        };
        if !valid {
            return false;
        }
        header.size = Some(stored);
        header.exif_orientation = Some(orientation);
        header.filter_orientation = false;
        header.rotate_cw = 0;
        header.mirror = None;
        *native_photo = header.display_dimensions(0) == Some(display);
        *native_photo
    }

    /// Only a successfully decoded still with the same oriented source
    /// dimensions may replace the backend load. Preview pixels can be smaller.
    pub fn select_native_photo(&mut self, source: (u32, u32)) -> bool {
        let is_preview = self.target_is_preview_format();
        match &mut self.target {
            PreparedTarget::Local {
                kind,
                photo,
                native_photo,
                ..
            } => {
                *native_photo = *kind == Some(Kind::Photo)
                    && !is_preview
                    && source.0 > 0
                    && source.1 > 0
                    && photo.as_ref().is_some_and(|p| {
                        p.display_dimensions(0) == Some(source)
                            && match p.bmp {
                                None | Some(photo::BmpLayout::Opaque) => true,
                                // Only the Windows decoder reads the fourth byte itself.
                                Some(photo::BmpLayout::Bgra { .. }) => cfg!(windows),
                                Some(photo::BmpLayout::Other) => false,
                            }
                    });
                *native_photo
            }
            PreparedTarget::ArchivePhoto {
                photo,
                native_photo,
                ..
            } => {
                if is_preview || source.0 == 0 || source.1 == 0 {
                    *native_photo = false;
                    return false;
                }
                let bmp_ok = match photo.bmp {
                    None | Some(photo::BmpLayout::Opaque) => true,
                    Some(photo::BmpLayout::Bgra { .. }) => cfg!(windows),
                    Some(photo::BmpLayout::Other) => false,
                };
                if photo.size.is_some() {
                    *native_photo = bmp_ok && photo.display_dimensions(0) == Some(source);
                } else if bmp_ok
                    && source.0.max(source.1) <= 16_384
                    && u64::from(source.0) * u64::from(source.1) <= 100_000_000
                {
                    // Formats without a Rust container header parser (e.g. ICO/TGA) still
                    // decoded cleanly in memory by the native/image decoder.
                    photo.size = Some(source);
                    photo.exif_orientation = Some(1);
                    photo.filter_orientation = false;
                    photo.rotate_cw = 0;
                    photo.mirror = None;
                    *native_photo = true;
                } else {
                    *native_photo = false;
                }
                *native_photo
            }
            _ => false,
        }
    }
}

/// Ordinary photos are sniffed from their bytes. For mandatory previews and
/// mpv's extension-specific demuxer options, keep the target's suffix.
fn same_media_decoder(input: &Path, target: &Path) -> bool {
    let Some(kind) = library::kind_of(input) else {
        return false;
    };
    if kind == Kind::Photo && !photo::is_preview_format(input) {
        return library::kind_of(target) == Some(Kind::Photo) && !photo::is_preview_format(target);
    }
    input
        .extension()
        .zip(target.extension())
        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// Use the directory entry as the media identity, just like a folder scan.
/// Keep resolving the parent (e.g. macOS /var), directories and archives.
pub fn resolve_media_path(input: &Path) -> PathBuf {
    let resolved = library::safe_resolve_path(input);
    if input != resolved
        && same_media_decoder(input, &resolved)
        && !library::is_slow_network_path(input)
        && !library::is_slow_network_path(&resolved)
        && input.is_symlink()
        && resolved.is_file()
        && let Some(name) = input.file_name()
    {
        let parent = input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        return library::safe_resolve_path(parent).join(name);
    }
    resolved
}

/// Resolves `path` to its folder listing (or read-only archive index) and photo header
/// metadata without blocking on slow network share `canonicalize` or full per-file `stat` scans.
pub fn prepare(path: &Path, cached: Option<Arc<LocalDirectory>>) -> Result<Prepared> {
    let path = resolve_media_path(path);
    let meta = match std::fs::metadata(&path) {
        Ok(meta) => meta,
        Err(error) if library::kind_of(&path) == Some(Kind::Photo) => {
            // A removable drive or a deleted file can disappear after scanning.
            // Retain the current album and its last known position on failure.
            return Err(anyhow::Error::from(error).context(UnreadablePhoto {
                uri: MediaUri::Local(path),
                directory: PreparedDirectory::default(),
            }));
        }
        Err(error) => return Err(error.into()),
    };
    if meta.is_file() && archive::is_archive(&path) {
        return prepare_archive(&path, None, None);
    }
    let (folder, file) = if meta.is_dir() {
        (path, None)
    } else if meta.is_file() {
        (
            path.parent().unwrap_or(Path::new(".")).to_path_buf(),
            Some(path),
        )
    } else {
        anyhow::bail!("media path is not a regular file or directory");
    };
    let directory = cached
        .filter(|d| d.folder() == Some(folder.as_path()))
        .unwrap_or_else(|| {
            let ScanResult {
                entries,
                subfolders,
            } = library::scan_local_or_share(&folder);
            Arc::new(LocalDirectory {
                folder: Some(folder),
                entries,
                subfolders,
            })
        });
    let (target, kind, needs_file_check) = match file {
        Some(file) => {
            let kind = library::kind_of(&file);
            (Some(file), kind, false)
        }
        None => directory.entries.first().map_or((None, None, false), |e| {
            (Some(e.path.clone()), Some(e.kind), true)
        }),
    };
    if needs_file_check
        && let Some(path) = &target
        && !std::fs::metadata(path)?.is_file()
    {
        anyhow::bail!("media path is not a regular file");
    }
    prepare_target(directory, target, kind)
}

/// Indexes a local read-only `.zip` / `.cbz` archive (reusing `cached_archive` when its
/// backing path and `FileVersion` still match) and prepares either the requested entry or
/// the first natural-order entry.
///
/// - Photos are extracted purely into bounded memory (ZERO temp files).
/// - Video/audio items (plus matched sidecar subtitles) are staged in a private RAII
///   [`ArchiveStaging`] directory with opaque filenames.
pub fn prepare_archive(
    archive_path: &Path,
    entry_path: Option<&str>,
    cached_archive: Option<Arc<ArchiveDirectory>>,
) -> Result<Prepared> {
    let archive_path = library::safe_resolve_path(archive_path);
    if !archive::is_archive(&archive_path) {
        return Err(ArchiveError::Corrupt.into());
    }
    let archive_dir = cached_archive
        .filter(|dir| {
            dir.archive_path() == archive_path.as_path()
                && dir.version.is_some()
                && dir.version == photo::FileVersion::read_archive(&archive_path)
        })
        .map_or_else(|| archive::index_archive(&archive_path).map(Arc::new), Ok)?;
    if archive_dir.entries.is_empty() {
        return Err(ArchiveError::Empty.into());
    }
    let entry = match entry_path {
        Some(wanted) => {
            archive::validate_entry_path(wanted)?;
            archive_dir
                .entry(wanted)
                .ok_or(ArchiveError::EntryNotFound)?
                .clone()
        }
        None => archive_dir.entries[0].clone(),
    };
    let directory = PreparedDirectory::Archive(Arc::clone(&archive_dir));
    match entry.kind {
        Kind::Photo => {
            let bytes = archive::read_entry_bytes(
                &archive_path,
                &entry.entry_path,
                archive::MAX_PHOTO_ENTRY_BYTES,
                archive_dir.version.as_ref(),
            )?;
            let mut photo = match photo::probe_bytes_for_open(&bytes, Some(&entry.entry_path)) {
                Ok(photo) => photo,
                Err(error) => {
                    return Err(error.context(UnreadablePhoto {
                        uri: MediaUri::archive(archive_path, entry.entry_path),
                        directory,
                    }));
                }
            };
            photo.version = archive_dir.version.clone();
            Ok(Prepared {
                directory,
                target: PreparedTarget::ArchivePhoto {
                    archive: archive_path,
                    entry: entry.entry_path,
                    display_name: entry.name,
                    bytes: Arc::from(bytes),
                    photo,
                    native_photo: false,
                },
            })
        }
        Kind::Video | Kind::Audio => {
            let staging =
                archive::stage_media_entry(&archive_path, &entry.entry_path, &entry.subtitles)?;
            Ok(Prepared {
                directory,
                target: PreparedTarget::ArchiveMedia {
                    archive: archive_path,
                    entry: entry.entry_path,
                    display_name: entry.name,
                    kind: entry.kind,
                    staging,
                },
            })
        }
    }
}

fn prepare_target(
    directory: Arc<LocalDirectory>,
    target: Option<PathBuf>,
    kind: Option<Kind>,
) -> Result<Prepared> {
    let photo = match target.as_deref() {
        Some(path) if kind == Some(Kind::Photo) => match photo::probe_for_open(path) {
            Ok(photo) => Some(photo),
            Err(error) => {
                return Err(error.context(UnreadablePhoto {
                    uri: MediaUri::Local(path.to_owned()),
                    directory: PreparedDirectory::Local(directory),
                }));
            }
        },
        _ => None,
    };
    Ok(Prepared {
        directory: PreparedDirectory::Local(directory),
        target: match target {
            Some(path) => PreparedTarget::Local {
                path,
                kind,
                photo,
                native_photo: false,
            },
            None => PreparedTarget::None,
        },
    })
}

/// Expands selected folders in place and preserves the first occurrence of each media file.
pub fn prepare_queue(paths: Vec<PathBuf>) -> Result<Prepared> {
    let single = paths.len() == 1;
    let mut entries = Vec::new();
    for path in paths {
        let path = resolve_media_path(&path);
        let Ok(metadata) = path.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            entries.extend(library::scan_local_or_share(&path).entries);
        } else if single && metadata.is_file() && archive::is_archive(&path) {
            return prepare_archive(&path, None, None);
        } else if metadata.is_file()
            && let Some(entry) = library::entry_with_metadata(path, |_| Some(metadata))
        {
            entries.push(entry);
        }
    }
    crate::catalog::retain_first_by_key(&mut entries, |entry| &entry.path);
    let first = entries
        .first()
        .ok_or_else(|| anyhow::anyhow!("no playable media in selection"))?;
    let folder = first
        .path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let target = first.path.clone();
    let kind = first.kind;
    prepare_target(
        Arc::new(LocalDirectory {
            folder: Some(folder),
            entries,
            subfolders: vec![],
        }),
        Some(target),
        Some(kind),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use iris_mpv::Mpv;

    use super::{LocalDirectory, UnreadablePhoto, prepare, prepare_queue};
    use crate::library::{self, Kind};
    use crate::media_uri::MediaUri;
    use crate::player::{
        Command, RemoteMediaRequest, RemoteSubtitle, Session, SessionEvent, Track, TrackKind,
        step_speed, step_speed_by_cents,
    };
    use crate::settings::Settings;
    use crate::test_util::TestDir;

    #[test]
    fn an_unverified_preview_fails_before_mpv_can_open_a_thumbnail() {
        let dir = TestDir::new("no-unverified-preview");
        let mut session = Session::new_headless(true).unwrap();
        for ext in ["DNG", "NEF", "CR2", "ARW", "JXL"] {
            let path = dir.join(format!("renamed.{ext}"));
            std::fs::write(&path, tiny_jpeg()).unwrap();
            let item = prepare(&path, None).unwrap();
            assert_eq!(item.kind(), Some(Kind::Photo));
            assert!(session.open(item, 0.).is_err());
            assert!(session.current().is_none());
            assert!(session.machine.source.entry_id().is_none());
        }
    }

    #[test]
    fn native_photo_switch_retains_user_rotation_and_private_identity_only_for_the_same_file() {
        let dir = TestDir::new("native-switch");
        let path = dir.join("one.png");
        let other = dir.join("two.png");
        std::fs::write(&path, tiny_jpeg()).unwrap();
        std::fs::write(&other, tiny_jpeg()).unwrap();
        let item = |path: &std::path::Path, native: bool| {
            let mut p = prepare(path, None).unwrap();
            if let super::PreparedTarget::Local { photo, .. } = &mut p.target {
                let photo = photo.as_mut().unwrap();
                photo.size = Some((48, 32));
                photo.exif_orientation = Some(6);
            }
            if native {
                assert!(p.select_native_photo((32, 48)));
            }
            p
        };
        let mut s = Session::new_headless(true).unwrap();
        s.open(item(&path, true), 0.).unwrap();
        s.set_private_identity(true);
        s.execute(Command::RotateMedia(90)).unwrap();
        s.execute(Command::ToggleHFlip).unwrap();
        assert!(s.switch_photo_backend(item(&other, false)).is_err());
        assert!(s.switch_photo_backend(item(&path, true)).is_err());
        assert_eq!(s.native_photo_rotation(), Some(90));
        for native in [false, true] {
            s.switch_photo_backend(item(&path, native)).unwrap();
            assert_eq!(s.is_native_photo(), native);
            assert_eq!(s.display_rotation(), 180);
            assert_eq!(s.display_flips(), (true, false));
            assert!(!s.may_share_current_identity());
        }
        s.open(item(&other, true), 0.).unwrap();
        assert_eq!(s.native_photo_rotation(), Some(0));
        assert_eq!(s.display_flips(), (false, false));
        assert!(s.may_share_current_identity());
    }

    #[test]
    fn only_the_explicit_bgra_decoder_can_replace_mpv_for_32_bit_bmp() {
        let dir = TestDir::new("bmp-alpha");
        let path = dir.join("alpha.bmp");
        // The fourth byte can be alpha even without an explicit bit mask.
        let mut bmp = [0_u8; 58];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2] = 58;
        bmp[10] = 54;
        bmp[14] = 40;
        bmp[18] = 1;
        bmp[22] = 1;
        bmp[26] = 1;
        bmp[28] = 32;
        bmp[54..].copy_from_slice(&[0, 255, 0, 64]);
        std::fs::write(&path, bmp).unwrap();
        let mut prepared = prepare(&path, None).unwrap();
        assert_eq!(prepared.photo_ref().unwrap().size, Some((1, 1)));
        assert_eq!(prepared.select_native_photo((1, 1)), cfg!(windows));
        bmp[30] = 3;
        std::fs::write(&path, bmp).unwrap();
        assert!(!prepare(&path, None).unwrap().select_native_photo((1, 1)));
    }

    #[test]
    fn native_photo_has_no_backend_entry_and_ignores_late_player_updates() {
        use crate::player::SessionUpdate;
        let dir = TestDir::new("native-photo");
        let path = dir.join("a.jpg");
        std::fs::write(&path, tiny_jpeg()).unwrap();
        let mut prepared = prepare(&path, None).unwrap();
        if let super::PreparedTarget::Local { photo, .. } = &mut prepared.target {
            let photo = photo.as_mut().unwrap();
            photo.size = Some((4000, 3000));
            photo.exif_orientation = Some(6);
        }
        assert!(!prepared.select_native_photo((4000, 3000)));
        assert!(prepared.select_native_photo((3000, 4000)));
        let mut session = Session::new_headless(true).unwrap();
        session.open(prepared, 0.).unwrap();
        assert_eq!(session.machine.source.entry_id(), None);
        assert_eq!(
            session.current(),
            Some(library::safe_resolve_path(&path).as_path())
        );
        assert_eq!(session.display_size(), (3000, 4000));
        assert!(session.is_loaded());
        for event in [
            SessionEvent::Error(-1),
            SessionEvent::QueueOverflow,
            SessionEvent::Width(9),
            SessionEvent::SourceRotation(90),
            SessionEvent::Ended(true),
            SessionEvent::Loaded,
        ] {
            assert!(
                session
                    .apply_update(&SessionUpdate {
                        playlist_entry_id: None,
                        event
                    })
                    .is_none()
            );
        }
        assert!(
            session
                .apply_update(&SessionUpdate {
                    playlist_entry_id: Some(9),
                    event: SessionEvent::Width(7)
                })
                .is_none()
        );
        assert!(
            session
                .apply_update(&SessionUpdate {
                    playlist_entry_id: None,
                    event: SessionEvent::Volume(71.)
                })
                .is_some()
        );
        assert!(session.is_loaded() && !session.state().ended);
        assert_eq!(session.state().volume, 71.);
        assert_eq!(session.native_photo_rotation(), Some(0));
        session.execute(Command::ToggleHFlip).unwrap();
        assert_eq!(session.display_flips(), (true, false));
        session.execute(Command::RotateMedia(90)).unwrap();
        assert_eq!(session.display_flips(), (false, true));
        assert_eq!(session.native_photo_rotation(), Some(90));
        assert_eq!(session.display_size(), (4000, 3000));
        assert_eq!(session.media_stats().resolution, Some((4000, 3000)));
        assert!(session.mpv.get_property_string("path").is_err());
        let screenshot = dir.join("shot.png");
        assert!(
            session
                .execute(Command::Screenshot {
                    path: screenshot.clone(),
                    with_subs: false,
                })
                .is_err()
        );
        assert!(!screenshot.exists());
        let video = dir.join("clip.mp4");
        std::fs::write(&video, b"stub").unwrap();
        let mut next = prepare(&video, None).unwrap();
        assert!(!next.select_native_photo((4000, 3000)));
        session.open(next, 0.).unwrap();
        assert_eq!(session.native_photo_rotation(), None);
        assert_eq!(session.kind(), Some(Kind::Video));
        assert!(session.machine.source.entry_id().is_some());
        assert_eq!(session.display_flips(), (false, false));
        session.stop().unwrap();
    }

    #[test]
    fn prepare_targets_file_or_first_entry_and_reuses_listing() {
        let dir = TestDir::new("prepare");
        for name in ["ep10.mp4", "ep2.mp4", "notes.txt"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let folder = library::safe_resolve_path(&dir);

        let opened = prepare(&dir, None).unwrap();
        assert_eq!(opened.folder(), Some(folder.as_path()));
        assert_eq!(opened.entries().len(), 2);
        assert_eq!(opened.target(), Some(folder.join("ep2.mp4").as_path()));
        assert_eq!(opened.kind(), Some(Kind::Video));

        let cached = Arc::new(LocalDirectory {
            folder: Some(folder.clone()),
            entries: vec![opened.entries()[1].clone()],
            subfolders: Vec::new(),
        });
        let file = prepare(&dir.join("ep10.mp4"), Some(Arc::clone(&cached))).unwrap();
        assert!(Arc::ptr_eq(&cached, file.directory().as_local().unwrap()));
        assert_eq!(file.target(), Some(folder.join("ep10.mp4").as_path()));
        assert_eq!(file.entries().len(), 1);

        let other = prepare(
            &dir.join("ep10.mp4"),
            Some(Arc::new(LocalDirectory {
                folder: Some(PathBuf::from("/elsewhere")),
                ..Default::default()
            })),
        )
        .unwrap();
        assert_eq!(other.entries().len(), 2);

        assert!(prepare(&dir.join("missing.mp4"), None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn media_links_keep_the_scanned_name_under_the_resolved_parent() {
        use std::os::unix::fs::symlink;

        let root = TestDir::new("linked-album");
        let album = root.join("album.jpg");
        let shortcut = root.join("shortcut.jpg");
        let real = root.join("real.jpeg");
        std::fs::create_dir(&album).unwrap();
        std::fs::write(&real, tiny_jpeg()).unwrap();
        symlink(&album, &shortcut).unwrap();
        symlink("../real.jpeg", album.join("cover.JPG")).unwrap();

        let folder = library::safe_resolve_path(&album);
        let link = folder.join("cover.JPG");
        let input = shortcut.join("cover.JPG");
        let scan = prepare(&shortcut, None).unwrap();
        assert_eq!(scan.folder(), Some(folder.as_path()));
        assert_eq!(scan.target(), Some(link.as_path()));
        let cached = scan.directory().as_local().unwrap();
        let mut item = prepare(&input, Some(Arc::clone(cached))).unwrap();
        assert!(Arc::ptr_eq(cached, item.directory().as_local().unwrap()));
        assert_eq!(item.target(), Some(link.as_path()));
        assert_eq!(
            item.photo_version(),
            crate::photo::FileVersion::read(&real).as_ref()
        );
        assert!(item.select_native_photo((2, 1)));
        let mut session = Session::new_headless(true).unwrap();
        session.open(item, 0.).unwrap();
        assert_eq!(session.current(), Some(link.as_path()));
        assert_eq!(
            session.current_media_uri(),
            Some(MediaUri::from(link.clone()))
        );

        let batch = prepare_queue(vec![input.clone(), shortcut, real.clone()]).unwrap();
        assert_eq!(batch.entries().len(), 2);
        assert_eq!(batch.entries()[0].path, link);
        assert_eq!(batch.entries()[1].path, library::safe_resolve_path(&real));
        std::fs::write(real, []).unwrap();
        let err = prepare(&input, None)
            .err()
            .unwrap()
            .downcast::<UnreadablePhoto>()
            .unwrap();
        assert_eq!(err.path(), Some(link.as_path()));
        assert_eq!(err.directory.folder(), Some(folder.as_path()));
    }

    #[cfg(unix)]
    #[test]
    fn a_photo_link_cannot_bypass_the_targets_preview_requirement() {
        let root = TestDir::new("linked-preview");
        let raw = root.join("camera.dng");
        let alias = root.join("alias.jpg");
        std::fs::write(&raw, tiny_jpeg()).unwrap();
        std::os::unix::fs::symlink(&raw, &alias).unwrap();
        let mut item = prepare(&alias, None).unwrap();
        assert_eq!(
            item.target(),
            Some(library::safe_resolve_path(&raw).as_path())
        );
        assert!(!item.select_native_photo((2, 1)));
    }

    #[test]
    fn reject_empty_or_plain_text_photos_before_opening_a_path_folder_or_queue() {
        let dir = TestDir::new("bad-photo");
        let path = dir.join("one.png");
        for data in [b"".as_slice(), b"plain text instead of pixels\n"] {
            std::fs::write(&path, data).unwrap();
            let canonical = library::safe_resolve_path(&path);
            for result in [
                prepare(&path, None),
                prepare(&dir, None),
                prepare_queue(vec![path.clone()]),
            ] {
                let failure = result.err().unwrap().downcast::<UnreadablePhoto>().unwrap();
                assert_eq!(failure.path(), Some(canonical.as_path()));
                assert_eq!(failure.directory.entries().len(), 1);
                assert_eq!(failure.directory.entries()[0].path, canonical);
            }
        }

        // Unrecognised images are still the backend's decision, including
        // textual Netpbm, SVG and XPM files with a misleading suffix.
        for data in [
            b"P1\n1 1\n0\n".as_slice(),
            b"<svg xmlns='http://www.w3.org/2000/svg'/>",
            b"/* XPM */\nstatic char *x[]={\"1 1 1 1\",\"a c red\",\"a\"};",
            b"\x00\x00\x01\x00",
        ] {
            std::fs::write(&path, data).unwrap();
            assert!(prepare(&path, None).is_ok());
        }
    }

    // A 2 x 1 grayscale JPEG, including the entropy-coded scan and EOI.
    fn tiny_jpeg() -> Vec<u8> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        STANDARD
            .decode(concat!(
                "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkS",
                "Ew8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/wAALCAAB",
                "AAIBAREA/8QAFAABAAAAAAAAAAAAAAAAAAAABP/EABQQAQAAAAAAAAAAAAAAAAAA",
                "AAD/2gAIAQEAAD8AO//Z",
            ))
            .unwrap()
    }

    #[test]
    fn check_the_main_jpeg_scan_without_requiring_eoi_at_the_end_of_the_file() {
        let dir = TestDir::new("jpeg-scan");
        let path = dir.join("picture.png");
        let mut jpeg = tiny_jpeg();
        // A thumbnail's end marker in APP1 does not terminate the main scan.
        jpeg.splice(2..2, *b"\xff\xe1\x00\x0cExif\0\0\xff\xd8\xff\xd9");
        let eoi = jpeg.len() - 2;
        std::fs::write(&path, &jpeg[..eoi]).unwrap();
        assert_eq!(crate::photo::probe(&path).size, Some((2, 1)));
        assert!(prepare(&path, None).is_err());
        assert!(prepare_queue(vec![path.clone()]).is_err());

        for tail in [
            b"".as_slice(),
            b"trailing data",
            b"\0\0\0\x10ftypmp42\0\0\0\0",
            &[0; 16 * 1024],
        ] {
            std::fs::write(&path, [&jpeg, tail].concat()).unwrap();
            let item = prepare(&path, None).unwrap();
            assert_eq!(item.photo_ref().unwrap().size, Some((2, 1)));
            assert!(prepare_queue(vec![path.clone()]).is_ok());
        }
    }

    #[test]
    fn a_queue_can_commit_its_first_photo_with_the_probed_version() {
        let dir = TestDir::new("native-queue");
        let path = dir.join("still.jpg");
        std::fs::write(&path, tiny_jpeg()).unwrap();
        let mut queue = prepare_queue(vec![path.clone()]).unwrap();
        let version = crate::photo::FileVersion::read(&path).unwrap();
        assert_eq!(queue.photo_version(), Some(&version));
        assert!(queue.animation_candidate().is_none());
        assert!(queue.select_native_photo((2, 1)));
        let mut session = Session::new_headless(true).unwrap();
        session.open(queue, 0.).unwrap();
        assert!(session.is_native_photo());
        assert_eq!(session.display_size(), (2, 1));
    }

    #[test]
    fn multi_open_expands_folders_in_place_without_repeating_files() {
        let dir = TestDir::new("queue-batch");
        for name in ["b.mp4", "a.mkv", "title.srt"] {
            std::fs::write(dir.join(name), []).unwrap();
        }
        let queue = prepare_queue(vec![
            dir.join("b.mp4"),
            dir.to_path_buf(),
            dir.join("a.mkv"),
        ])
        .unwrap();
        assert_eq!(
            queue
                .entries()
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["b.mp4", "a.mkv"]
        );
    }

    #[test]
    fn speed_steps_and_subtitle_safe_area_update_backend() {
        assert_eq!(step_speed(0.99, 1), 1.);
        assert_eq!(step_speed(1.01, -1), 1.);
        assert_eq!(step_speed(1.0, 1), 1.25);
        assert_eq!(step_speed(1.0, -1), 0.75);
        assert_eq!(step_speed(3.0, 1), 4.0);
        assert_eq!(step_speed(4.0, 1), 4.0);
        assert_eq!(step_speed(0.25, -1), 0.25);

        assert_eq!(step_speed_by_cents(1.0, 1), 1.01);
        assert_eq!(step_speed_by_cents(1.0, -1), 0.99);
        assert_eq!(step_speed_by_cents(4.0, 1), 4.0);
        assert_eq!(step_speed_by_cents(0.25, -1), 0.25);
        assert_eq!(step_speed_by_cents(f64::NAN, 1), 1.01);
        let mut s = 1.0;
        for _ in 0..100 {
            s = step_speed_by_cents(s, 1);
        }
        assert_eq!(s, 2.0);

        let mut session = Session::new().unwrap();
        let _render = session.render_handle();
        // `sub-margin-y-offset` is new in mpv 0.42. Homebrew has no 0.42 bottle
        // for Intel macs, so that CI runner links 0.41, which lacks the option.
        // Skip only on MPV_ERROR_PROPERTY_NOT_FOUND (-8); other errors still fail.
        match session.mpv.get_property_f64("sub-margin-y-offset") {
            Ok(_) => {}
            Err(e) if e.code == -8 => {
                eprintln!(
                    "skipping subtitle safe area: libmpv lacks sub-margin-y-offset (mpv < 0.42)"
                );
                session.shutdown();
                return;
            }
            Err(e) => panic!("{e}"),
        }
        let wait_for = |mpv: &Mpv, value| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if mpv.get_property_f64("sub-margin-y-offset").ok() == Some(value as f64) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("subtitle safe margin never became {value}");
        };
        session.subtitle_inset(132., 900.);
        wait_for(&session.mpv, 106);
        session.subtitle_inset(0., 900.);
        wait_for(&session.mpv, 0);
        session.shutdown();
    }

    #[test]
    fn session_validates_local_uri_and_remote_subtitles() {
        let _hls_guard = crate::player::backend::HLS_PROBE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = TestDir::new("session-uri");
        let clip = dir.join("demo.mp4");
        std::fs::write(&clip, b"stub").unwrap();

        let mut session = Session::new().unwrap();
        let prepared = prepare(&clip, None).unwrap();
        let target_path = prepared.target().unwrap().to_path_buf();
        session.open(prepared, 0.).unwrap();
        assert_eq!(session.current(), Some(target_path.as_path()));
        assert_eq!(
            session.current_uri(),
            Some(MediaUri::Local(target_path).to_uri_string().as_str())
        );
        assert!(session.current_uri().unwrap().starts_with("file:///"));

        let bad_scheme = RemoteMediaRequest {
            uri: MediaUri::HttpUrl("https://cdn.example.com/v.mp4".into()),
            title: "Bad".into(),
            playback_url: "lavfi://testsrc".into(),
            headers: BTreeMap::new(),
            kind: Kind::Video,
            is_live: false,
            photo: None,
            subtitles: Vec::new(),
        };
        assert!(
            session
                .open_remote(bad_scheme, &Settings::default(), 0.)
                .is_err()
        );

        let mut auth_headers = BTreeMap::new();
        auth_headers.insert("Authorization".into(), "Bearer top-secret".into());
        let invalid_attachment = RemoteMediaRequest {
            uri: MediaUri::HttpUrl("http://127.0.0.1:19999/media".into()),
            title: "Caption validation".into(),
            playback_url: "http://127.0.0.1:19999/media".into(),
            headers: BTreeMap::new(),
            kind: Kind::Video,
            is_live: false,
            photo: None,
            subtitles: vec![RemoteSubtitle::InlineText("\u{feff}#EXTM3U\n".into())],
        };
        assert!(
            session
                .open_remote(invalid_attachment, &Settings::default(), 0.)
                .is_err()
        );

        let safe_remote = RemoteMediaRequest {
            uri: MediaUri::Plugin {
                plugin_id: "iris.webdav".into(),
                source_id: "nas".into(),
                entry_id: "/ep1.mkv".into(),
            },
            title: "EP1".into(),
            playback_url: "http://127.0.0.1:19999/dav/ep1.mkv".into(),
            headers: auth_headers,
            kind: Kind::Video,
            is_live: false,
            photo: None,
            subtitles: vec![
                RemoteSubtitle::Url("http://127.0.0.1:19999/dav/ep1.chs.ass".into()),
                RemoteSubtitle::InlineText("1\n00:00:01,000 --> 00:00:02,000\nHi\n".into()),
            ],
        };
        session
            .open_remote(safe_remote, &Settings::default(), 12.5)
            .unwrap();
        assert_eq!(session.current(), None);
        assert_eq!(session.current_title(), Some("EP1"));

        session.machine.state.tracks = vec![Track {
            id: 1,
            kind: TrackKind::Audio,
            title: String::new(),
            lang: "jpn".into(),
            codec: "flac".into(),
            selected: false,
            external: false,
            external_path: None,
            is_text_codec: false,
        }];
        session.apply(&SessionEvent::Audio("1".into()));
        assert!(session.state().tracks[0].selected);
        session
            .execute(Command::SetVideoEq {
                brightness: 150,
                contrast: -150,
                saturation: 10,
                gamma: 0,
            })
            .unwrap();
        assert_eq!(session.state().eq_brightness, 100);
        assert_eq!(session.state().eq_contrast, -100);

        // Video mirror filters automatically switch AutoSafe -> auto-copy and restore auto-safe when cleared.
        session.execute(Command::ToggleHFlip).unwrap();
        assert!(session.state().hflip);
        let wait_hwdec = |mpv: &Mpv, want: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if mpv.get_property_string("hwdec").ok().as_deref() == Some(want) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!(
                "expected hwdec={want}, got {:?}",
                mpv.get_property_string("hwdec")
            );
        };
        wait_hwdec(&session.mpv, "auto-copy");
        session.execute(Command::ToggleHFlip).unwrap();
        assert!(!session.state().hflip);
        wait_hwdec(&session.mpv, "auto-safe");

        session.shutdown();
    }

    #[test]
    fn loads_real_track_list_json_from_libmpv_if_test_media_present() {
        let media_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-media");
        let mkv = ["03-bars-scope-subs.mkv", "02-tracks.mkv"]
            .into_iter()
            .map(|n| media_dir.join(n))
            .find(|p| p.is_file());
        let Some(mkv) = mkv else {
            return;
        };
        let mut session = Session::new().unwrap();
        let mut events = session.events().unwrap();
        assert!(session.events().is_none());
        let prepared = prepare(&mkv, None).unwrap();
        session.open(prepared, 0.).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline && !session.is_loaded() {
            if let Ok(update) = events.try_recv() {
                session.apply_update(&update);
            } else {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        session.flush_deferred();
        assert!(session.is_loaded());
        assert!(!session.tracks_of(TrackKind::Sub).is_empty());
        session.shutdown();
    }
}
