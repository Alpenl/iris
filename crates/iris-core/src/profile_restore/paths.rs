//! Profile filenames and paths shared by save, restore and export.

use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};

use super::{JOURNAL, LOCK, PORTABLE_JOURNAL, invalid};
use crate::fs_util;

pub(crate) const CREDENTIAL_INDEX: &str = "credential_index.json";

/// Filename persisted inside the Iris configuration/data directory.
pub const STARTUP_HEALTH_FILE_NAME: &str = "startup-health.json";

/// Decision marker stored inside `portable_data/` once the user either imports
/// configuration or explicitly chooses to keep a fresh portable profile.
pub const PORTABLE_IMPORT_STATE_FILE: &str = "portable-import.json";

/// Canonical allowlisted user configuration and media-data files eligible for
/// copying from the standard data directory into `portable_data/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PortableProfileFile {
    Settings,
    Keymap,
    Presets,
    Bookmarks,
    Records,
    Recent,
    Queue,
    Annotations,
    FolderSkips,
}

impl PortableProfileFile {
    pub const ALL: [Self; 9] = [
        Self::Settings,
        Self::Keymap,
        Self::Presets,
        Self::Bookmarks,
        Self::Records,
        Self::Recent,
        Self::Queue,
        Self::Annotations,
        Self::FolderSkips,
    ];

    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Settings => "settings.conf",
            Self::Keymap => "keymap.json",
            Self::Presets => "presets.json",
            Self::Bookmarks => "locations.json",
            Self::Records => "records.tsv",
            Self::Recent => "recent.tsv",
            Self::Queue => "queue.json",
            Self::Annotations => "annotations.json",
            Self::FolderSkips => "folder-skips.json",
        }
    }

    pub(super) fn override_path(self) -> Option<PathBuf> {
        match self {
            Self::Settings => fs_util::settings_path(),
            Self::Keymap => std::env::var_os("IRIS_KEYMAP").map(PathBuf::from),
            Self::Presets => std::env::var_os("IRIS_PRESETS").map(PathBuf::from),
            _ => None,
        }
    }

    pub(crate) fn path(self) -> Option<PathBuf> {
        self.override_path()
            .or_else(|| fs_util::data_dir().map(|d| d.join(self.file_name())))
    }
}

// Use the conservative, case-insensitive comparison on platforms whose
// default file systems can alias two spellings before either one exists.
fn same_name(a: &OsStr, b: &OsStr) -> bool {
    if a == b {
        return true;
    }
    #[cfg(any(target_os = "macos", windows))]
    if a.as_encoded_bytes().is_ascii() && b.as_encoded_bytes().is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    #[cfg(target_os = "macos")]
    {
        // On APFS a filename may have both canonical and full case-fold
        // aliases (e.g. a decomposed accent or long s). Never strip accents.
        let (Some(a), Some(b)) = (a.to_str(), b.to_str()) else {
            return false;
        };
        let nfd = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd();
        unicase::eq(nfd.normalize(a).as_ref(), nfd.normalize(b).as_ref())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
        let a: Vec<_> = a.encode_wide().collect();
        let b: Vec<_> = b.encode_wide().collect();
        // SAFETY: Both UTF-16 slices are live for the call. Win32 paths fit
        // in i32. Use ordinal casing without normalizing distinct NTFS names.
        unsafe {
            CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
                == CSTR_EQUAL
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    false
}

fn control_name(name: &OsStr) -> bool {
    [LOCK, JOURNAL, PORTABLE_JOURNAL]
        .iter()
        .any(|file| same_name(name, file.as_ref()))
}

fn reserved_name(name: &OsStr, owner: &str) -> bool {
    control_name(name)
        || PortableProfileFile::ALL
            .into_iter()
            .map(PortableProfileFile::file_name)
            .filter(|&file| file != owner)
            .chain([
                PORTABLE_IMPORT_STATE_FILE,
                STARTUP_HEALTH_FILE_NAME,
                CREDENTIAL_INDEX,
                "records.lock",
                "queue.lock",
                "annotations.lock",
                "folder-skips.lock",
                "vault.lock",
            ])
            .any(|file| same_name(name, file.as_ref()))
}

// No preflight may create a directory. A missing component followed by ".."
// becomes traversable once create_dir_all runs. Resolve existing symlinks
// before folding that component so a different directory cannot be selected.
fn directory(dir: &Path) -> io::Result<PathBuf> {
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    match dir.canonicalize() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        other => return other,
    }
    let mut result = PathBuf::new();
    for part in std::path::absolute(dir)?.components() {
        if part == Component::ParentDir {
            result.pop();
        } else {
            result.push(part);
            if matches!(part, Component::Normal(_)) && result.try_exists()? {
                result = result.canonicalize()?;
            }
        }
    }
    Ok(result)
}

pub(super) fn parent(path: &Path) -> io::Result<PathBuf> {
    directory(path.parent().ok_or_else(invalid)?)
}

fn same_parent(a: &Path, b: &Path) -> io::Result<bool> {
    Ok(a.parent() == b.parent() || same_name(parent(a)?.as_os_str(), parent(b)?.as_os_str()))
}

/// Compare rename targets, including missing files and aliases of an existing file.
/// Journal entries keep their exact spelling, even on case-insensitive volumes.
pub fn same_destination(a: &Path, b: &Path) -> io::Result<bool> {
    let (Some(left), Some(right)) = (a.file_name(), b.file_name()) else {
        return Err(invalid());
    };
    if same_name(left, right) && same_parent(a, b)? {
        return Ok(true);
    }
    Ok(matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y))
}

// A missing directory may be created even when a later ".." walks back out.
// Inspect the requested parents before collapsing them into the rename target.
pub(super) fn conflicts_with_parent(path: &Path, slot: &Path, profile: bool) -> io::Result<bool> {
    let name = slot.file_name().ok_or_else(invalid)?;
    if path.parent() == slot.parent() && !path.components().any(|c| c == Component::ParentDir) {
        return Ok(false);
    }
    for dir in path.ancestors().skip(1) {
        let Some(part) = dir.file_name() else {
            continue;
        };
        let reserved = if profile {
            reserved_name(part, "")
        } else {
            control_name(part)
        };
        if (reserved || same_name(part, name)) && same_parent(dir, slot)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Check both write orders. A file and a directory can never share a slot.
pub fn destinations_overlap(a: &Path, b: &Path) -> io::Result<bool> {
    Ok(same_destination(a, b)?
        || conflicts_with_parent(a, b, false)?
        || conflicts_with_parent(b, a, false)?)
}

// The standard installation is still a known profile when portable mode is active.
fn standard_settings() -> Option<PathBuf> {
    fs_util::portable_data_dir()?;
    Some(fs_util::standard_data_dir()?.join(PortableProfileFile::Settings.file_name()))
}

/// Match profile-owned names only in their own directory. A redirected
/// store's directory must also leave its own lock and journal slots free.
pub fn reserved_destination(profile: &Path, path: &Path, owner: &str) -> io::Result<bool> {
    let Some(name) = path.file_name() else {
        return Ok(true);
    };
    if !owner.is_empty() && control_name(name) {
        return Ok(true);
    }
    for slot in [Some(profile), standard_settings().as_deref()]
        .into_iter()
        .flatten()
    {
        if (reserved_name(name, owner) && same_parent(path, slot)?)
            || conflicts_with_parent(path, slot, true)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn overrides() -> impl Iterator<Item = (PortableProfileFile, PathBuf)> {
    use PortableProfileFile::{Keymap, Presets, Settings};
    [Settings, Keymap, Presets]
        .into_iter()
        .filter_map(|file| {
            let path = file.override_path()?;
            path.file_name()?;
            Some((file, path))
        })
        .chain(standard_settings().map(|path| (Settings, path)))
}

pub(crate) fn overlaps_override(path: &Path, owner: &str) -> io::Result<bool> {
    for (file, other) in overrides() {
        // Even the canonical file of the same store may be an override's parent.
        if conflicts_with_parent(path, &other, file == PortableProfileFile::Settings)?
            || conflicts_with_parent(&other, path, false)?
            || (file.file_name() != owner && same_destination(path, &other)?)
            || (owner.is_empty()
                && path.file_name().is_some_and(control_name)
                && same_parent(path, &other)?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

// Check the entire batch and unselected overrides before creating any directory.
pub(super) fn check_parents(profile: &Path, files: &[&Path]) -> io::Result<()> {
    for &file in files {
        if file.file_name().is_none_or(control_name) || conflicts_with_parent(file, profile, true)?
        {
            return Err(invalid());
        }
        for &other in files {
            if conflicts_with_parent(file, other, false)? {
                return Err(invalid());
            }
        }
        for (kind, other) in overrides() {
            if conflicts_with_parent(file, &other, kind == PortableProfileFile::Settings)? {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

pub(crate) fn protected_export(path: &Path) -> io::Result<bool> {
    let profile = fs_util::settings_path();
    let protected = |path: &Path| {
        if let Some(profile) = &profile
            && reserved_destination(profile, path, "")?
        {
            return Ok(true);
        }
        overlaps_override(path, "")
    };
    if protected(path)? {
        return Ok(true);
    }
    // A symlink may lead directly inside a protected directory, hiding its name.
    let target = parent(path)?.join(path.file_name().ok_or_else(invalid)?);
    Ok(target != path && protected(&target)?)
}
