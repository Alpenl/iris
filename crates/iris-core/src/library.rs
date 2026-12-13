//! Folder scanning, slow-share-safe path resolution, sorting, and media classification.

use std::cmp::Ordering;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Threshold above which slow network shares skip per-file `stat`/`metadata()` syscalls.
const SLOW_SHARE_FAST_SCAN_THRESHOLD: usize = 150;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Video,
    Photo,
    Audio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Name,
    Modified,
    Size,
    /// Local folders only. The app resolves EXIF in the background, using
    /// natural name order here for ties and undated files in both directions.
    DateTaken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortOrder {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub modified_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    pub path: PathBuf,
    pub name: String,
}

#[derive(Debug, Clone, Default)]
pub struct ScanResult {
    pub entries: Vec<Entry>,
    pub subfolders: Vec<FolderEntry>,
}

pub const VIDEO_EXT: &[&str] = &[
    "mp4", "m4v", "mkv", "mov", "webm", "avi", "ts", "m2ts", "flv", "wmv", "mpg", "mpeg",
];
pub const PHOTO_EXT: &[&str] = &[
    "jpg", "jpeg", "png", "apng", "webp", "gif", "heic", "heif", "avif", "tif", "tiff", "bmp",
];
/// Only the local photo pipeline can verify and present these formats.
/// Do not advertise them to a streaming plugin backed by mpv.
pub(crate) const LOCAL_PREVIEW_EXT: &[&str] = &["dng", "cr2", "nef", "arw", "jxl"];
pub const AUDIO_EXT: &[&str] = &[
    "mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "alac", "aiff", "wma",
];
const SUBTITLE_EXT: &[&str] = &["srt", "ass", "ssa", "vtt", "sub", "sup", "idx", "lrc"];

/// Canonical media extensions supported by Iris across video, photo, and audio,
/// in deterministic category order (shared by OS file associations and packaging).
pub fn media_extensions() -> impl Iterator<Item = &'static str> {
    VIDEO_EXT
        .iter()
        .chain(PHOTO_EXT.iter())
        .chain(LOCAL_PREVIEW_EXT.iter())
        .chain(AUDIO_EXT.iter())
        .copied()
}

pub fn is_subtitle(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SUBTITLE_EXT.iter().any(|k| e.eq_ignore_ascii_case(k)))
}

pub fn kind_of(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?;
    if VIDEO_EXT.iter().any(|k| ext.eq_ignore_ascii_case(k)) {
        Some(Kind::Video)
    } else if PHOTO_EXT
        .iter()
        .chain(LOCAL_PREVIEW_EXT)
        .any(|k| ext.eq_ignore_ascii_case(k))
    {
        Some(Kind::Photo)
    } else if AUDIO_EXT.iter().any(|k| ext.eq_ignore_ascii_case(k)) {
        Some(Kind::Audio)
    } else {
        None
    }
}

/// Stream classification uses only the URL path. A playlist title, query
/// string or fragment can contain unrelated file names.
pub fn stream_kind(url: &url::Url) -> Kind {
    url.path_segments()
        .and_then(|mut segments| segments.rfind(|segment| !segment.is_empty()))
        .and_then(|segment| kind_of(Path::new(segment)))
        .unwrap_or(Kind::Video)
}

fn meta_size_and_mtime(meta: Option<std::fs::Metadata>) -> (u64, u64) {
    meta.map_or((0, 0), |m| {
        let secs = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        (m.len(), secs)
    })
}

pub fn entry_from_path(path: PathBuf) -> Option<Entry> {
    let kind = kind_of(&path)?;
    let name = path.file_name()?.to_string_lossy().into_owned();
    let (size, modified_secs) = if is_slow_network_path(&path) {
        (0, 0)
    } else {
        meta_size_and_mtime(std::fs::metadata(&path).ok())
    };
    Some(Entry {
        path,
        name,
        kind,
        size,
        modified_secs,
    })
}

#[cfg(not(windows))]
fn is_unc_str(raw: &str) -> bool {
    if raw.len() >= 8 && raw.as_bytes()[..8].eq_ignore_ascii_case(br"\\?\UNC\") {
        return true;
    }
    if raw.starts_with(r"\\") && !raw.starts_with(r"\\?\") && !raw.starts_with(r"\\.\") {
        let rest = &raw[2..];
        return rest.contains('\\') && !rest.starts_with('\\');
    }
    false
}

/// Detects high-latency network mounts using Windows UNC/mapped-drive prefixes
/// and macOS mount flags.
pub fn is_slow_network_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;

        if let Some(Component::Prefix(prefix)) = path.components().next() {
            match prefix.kind() {
                Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => return true,
                Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
                    // Win32 DRIVE_REMOTE; the API requires a trailing separator.
                    const DRIVE_REMOTE: u32 = 4;
                    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
                    return unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOTE;
                }
                _ => {}
            }
        }
        false
    }

    #[cfg(not(windows))]
    {
        #[cfg(unix)]
        let unc = {
            use std::os::unix::ffi::OsStrExt;
            path.as_os_str().as_bytes().starts_with(b"\\\\") && is_unc_str(&path.to_string_lossy())
        };
        #[cfg(not(unix))]
        let unc = is_unc_str(&path.to_string_lossy());
        #[cfg(target_os = "macos")]
        let unc = unc || (path.is_absolute() && macos_network_mount(path));
        unc
    }
}

#[cfg(target_os = "macos")]
fn macos_network_mount(path: &Path) -> bool {
    use std::ffi::{CStr, OsStr};
    use std::mem::{MaybeUninit, size_of};
    use std::os::unix::ffi::OsStrExt;
    use std::sync::{Mutex, PoisonError};
    use std::time::{Duration, Instant};

    const CACHE_TTL: Duration = Duration::from_secs(2);

    struct MountTableCache {
        refreshed_at: Instant,
        has_network: bool,
        /// `(mount_point, is_network)` sorted by descending byte length so first prefix match wins.
        mounts: Vec<(PathBuf, bool)>,
    }

    static MOUNT_CACHE: Mutex<Option<MountTableCache>> = Mutex::new(None);

    let now = Instant::now();
    let mut guard = MOUNT_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let stale = guard
        .as_ref()
        .is_none_or(|c| now.saturating_duration_since(c.refreshed_at) >= CACHE_TTL);
    if stale {
        // Use the cached mount table without waiting for a network volume to respond.
        let mut mounts = Vec::new();
        let mut has_network = false;
        let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        if count > 0
            && let Ok(bytes) = i32::try_from(count as usize * size_of::<libc::statfs>())
        {
            let mut raw: Vec<MaybeUninit<libc::statfs>> = Vec::with_capacity(count as usize);
            let filled =
                unsafe { libc::getfsstat(raw.as_mut_ptr().cast(), bytes, libc::MNT_NOWAIT) };
            let n = filled.min(count).max(0) as usize;
            mounts.reserve(n);
            for i in 0..n {
                let mount = unsafe { &*raw.as_ptr().add(i).cast::<libc::statfs>() };
                let name = unsafe { CStr::from_ptr(mount.f_mntonname.as_ptr()) }.to_bytes();
                let is_net = mount.f_flags & libc::MNT_LOCAL as u32 == 0;
                has_network |= is_net;
                mounts.push((PathBuf::from(OsStr::from_bytes(name)), is_net));
            }
            mounts.sort_unstable_by_key(|a| std::cmp::Reverse(a.0.as_os_str().len()));
        }
        *guard = Some(MountTableCache {
            refreshed_at: now,
            has_network,
            mounts,
        });
    }
    let cache = guard.as_ref().expect("populated above");
    if !cache.has_network {
        return false;
    }
    for (mount, is_net) in &cache.mounts {
        if path.starts_with(mount) {
            return *is_net;
        }
    }
    false
}

#[cfg(not(windows))]
fn normalize_unc_str(raw: &str) -> PathBuf {
    let (prefix, tail) = if raw.len() >= 8 && raw.as_bytes()[..8].eq_ignore_ascii_case(br"\\?\UNC\")
    {
        (r"\\?\UNC\", &raw[8..])
    } else {
        (r"\\", &raw[2..])
    };

    let mut parts = tail.split(['\\', '/']).filter(|s| !s.is_empty());
    let Some(server) = parts.next() else {
        return PathBuf::from(raw);
    };
    let Some(share) = parts.next() else {
        return PathBuf::from(format!("{prefix}{server}"));
    };

    let mut stack: Vec<&str> = Vec::new();
    for seg in parts {
        if seg == "." {
            continue;
        }
        if seg == ".." {
            stack.pop();
            continue;
        }
        stack.push(seg);
    }

    let mut out = format!(r"{prefix}{server}\{share}");
    for seg in stack {
        out.push('\\');
        out.push_str(seg);
    }
    PathBuf::from(out)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    #[cfg(not(windows))]
    if let Some(raw) = path.to_str().filter(|raw| is_unc_str(raw)) {
        return normalize_unc_str(raw);
    }

    let base = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };

    let mut normalized = PathBuf::new();
    let mut root_locked = false;
    for comp in base.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => {
                normalized.push(comp.as_os_str());
                root_locked = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = normalized
                    .components()
                    .next_back()
                    .is_some_and(|c| matches!(c, Component::Normal(_)));
                if can_pop {
                    normalized.pop();
                } else if !root_locked {
                    normalized.push("..");
                }
            }
            Component::Normal(seg) => normalized.push(seg),
        }
    }
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}

/// Strips redundant Windows verbatim disk and UNC prefixes when ordinary paths
/// still address the same file. Preserve long paths and literal trailing spaces/dots.
pub(crate) fn strip_windows_verbatim_disk(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    if let Some(ordinary) = windows_unverbatim_path(&path) {
        return ordinary;
    }
    path
}

#[cfg(windows)]
pub(crate) fn windows_unverbatim_path(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Prefix;

    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    let raw = path.to_str()?.strip_prefix(r"\\?\")?;
    let tail = raw.get(prefix.as_os_str().len().checked_sub(4)?..)?;
    if !path.is_absolute()
        || path.as_os_str().encode_wide().count() >= 248
        || raw.contains('/')
        || tail.split('\\').any(windows_verbatim_component)
    {
        return None;
    }
    match prefix.kind() {
        Prefix::VerbatimDisk(_) => Some(PathBuf::from(raw)),
        Prefix::VerbatimUNC(_, _) => Some(PathBuf::from(format!(r"\\{}", &raw[4..]))),
        _ => None,
    }
}

#[cfg(windows)]
pub(crate) fn windows_verbatim_component(component: &str) -> bool {
    if component.ends_with([' ', '.']) || component.contains(':') {
        return true;
    }
    let (stem, _) = component.split_once('.').unwrap_or((component, ""));
    let stem = stem.trim_end_matches(' ');
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
    {
        return true;
    }
    let Some(port) = stem.get(..3) else {
        return false;
    };
    (port.eq_ignore_ascii_case("COM") || port.eq_ignore_ascii_case("LPT"))
        && matches!(
            &stem[3..],
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
}

/// Resolves `path` safely across local disks and network shares.
/// Avoids blocking `std::fs::canonicalize()` syscalls (and Windows `\\?\UNC\` rewrites)
/// on slow network shares, falling back gracefully to lexical normalization.
pub fn safe_resolve_path(path: &Path) -> PathBuf {
    let absolute;
    let checked = if !path.is_absolute()
        && let Ok(cwd) = std::env::current_dir()
    {
        absolute = cwd.join(path);
        absolute.as_path()
    } else {
        path
    };
    if is_slow_network_path(path) || (checked != path && is_slow_network_path(checked)) {
        #[cfg(not(windows))]
        if let Some(raw) = path.to_str().filter(|raw| is_unc_str(raw)) {
            return normalize_unc_str(raw);
        }
        let path = strip_windows_verbatim_disk(checked.to_path_buf());
        #[cfg(windows)]
        if matches!(path.components().next(), Some(Component::Prefix(p)) if p.kind().is_verbatim())
        {
            return path;
        }
        return lexical_normalize(&path);
    }
    match std::fs::canonicalize(path) {
        Ok(canon) => strip_windows_verbatim_disk(canon),
        Err(_) => lexical_normalize(path),
    }
}

fn is_hidden_name(name: &std::ffi::OsStr) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_bytes().starts_with(b".")
    }
    #[cfg(not(unix))]
    {
        name.to_string_lossy().starts_with('.')
    }
}

fn scan_dir_with_mode(dir: &Path, slow_share: bool) -> ScanResult {
    let Ok(read) = std::fs::read_dir(dir) else {
        return ScanResult::default();
    };
    let mut entries = Vec::new();
    let mut subfolders = Vec::new();
    let mut process = |item: std::fs::DirEntry, fast_skip_stat: bool| {
        let os_name = item.file_name();
        if is_hidden_name(&os_name) {
            return;
        }
        let Ok(ft) = item.file_type() else {
            return;
        };
        if ft.is_dir() {
            subfolders.push(FolderEntry {
                path: item.path(),
                name: os_name.to_string_lossy().into_owned(),
            });
        } else if ft.is_file() {
            let Some(kind) = kind_of(Path::new(&os_name)) else {
                return;
            };
            let (size, modified_secs) = if fast_skip_stat {
                (0, 0)
            } else {
                meta_size_and_mtime(item.metadata().ok())
            };
            entries.push(Entry {
                path: item.path(),
                name: os_name.to_string_lossy().into_owned(),
                kind,
                size,
                modified_secs,
            });
        } else if ft.is_symlink() {
            if fast_skip_stat {
                if let Some(kind) = kind_of(Path::new(&os_name)) {
                    entries.push(Entry {
                        path: item.path(),
                        name: os_name.to_string_lossy().into_owned(),
                        kind,
                        size: 0,
                        modified_secs: 0,
                    });
                }
            } else if let Ok(meta) = item.metadata() {
                if meta.is_dir() {
                    subfolders.push(FolderEntry {
                        path: item.path(),
                        name: os_name.to_string_lossy().into_owned(),
                    });
                } else if meta.is_file()
                    && let Some(kind) = kind_of(Path::new(&os_name))
                {
                    let (size, modified_secs) = meta_size_and_mtime(Some(meta));
                    entries.push(Entry {
                        path: item.path(),
                        name: os_name.to_string_lossy().into_owned(),
                        kind,
                        size,
                        modified_secs,
                    });
                }
            }
        }
    };

    if slow_share {
        let items: Vec<std::fs::DirEntry> = read
            .flatten()
            .filter(|e| !is_hidden_name(&e.file_name()))
            .collect();
        let fast_skip_stat = items.len() > SLOW_SHARE_FAST_SCAN_THRESHOLD;
        for item in items {
            process(item, fast_skip_stat);
        }
    } else {
        for item in read.flatten() {
            process(item, false);
        }
    }

    entries.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    subfolders.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    ScanResult {
        entries,
        subfolders,
    }
}

/// Scans `dir` for media files and subfolders, switching automatically to a zero-`stat`
/// fast scan on slow network shares with more than 150 entries.
pub fn scan_local_or_share(dir: &Path) -> ScanResult {
    scan_dir_with_mode(dir, is_slow_network_path(dir))
}

pub fn sort_entries(entries: &mut [Entry], by: SortBy, order: SortOrder) {
    entries.sort_by(|a, b| {
        let ord = match by {
            SortBy::Name => natural_cmp(&a.name, &b.name),
            SortBy::DateTaken => return natural_cmp(&a.name, &b.name),
            SortBy::Modified => a
                .modified_secs
                .cmp(&b.modified_secs)
                .then_with(|| natural_cmp(&a.name, &b.name)),
            SortBy::Size => a
                .size
                .cmp(&b.size)
                .then_with(|| natural_cmp(&a.name, &b.name)),
        };
        match order {
            SortOrder::Asc => ord,
            SortOrder::Desc => ord.reverse(),
        }
    });
}

pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.;
    const MB: f64 = KB * 1024.;
    const GB: f64 = MB * 1024.;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Compares file names the way people read them: runs of ASCII digits
/// compare by value (`ep2` before `ep10`), other characters compare
/// case-insensitively. Names that only differ in case or leading zeros
/// fall back to a plain comparison, so the order is total and stable.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut ia, mut ib) = (0usize, 0usize);
    loop {
        if ia == ab.len() {
            return if ib == bb.len() {
                a.cmp(b)
            } else {
                Ordering::Less
            };
        }
        if ib == bb.len() {
            return Ordering::Greater;
        }
        let ca = ab[ia];
        let cb = bb[ib];
        // Fast path when both bytes are ASCII: avoids UTF-8 decoding and Unicode case tables.
        // Non-ASCII code points (including U+0130 / U+212A) always fall through below.
        if ca < 0x80 && cb < 0x80 {
            if ca.is_ascii_digit() && cb.is_ascii_digit() {
                let mut ea = ia + 1;
                while ea < ab.len() && ab[ea].is_ascii_digit() {
                    ea += 1;
                }
                let mut eb = ib + 1;
                while eb < bb.len() && bb[eb].is_ascii_digit() {
                    eb += 1;
                }
                let mut za = ia;
                while za < ea && ab[za] == b'0' {
                    za += 1;
                }
                let mut zb = ib;
                while zb < eb && bb[zb] == b'0' {
                    zb += 1;
                }
                let ma = &ab[za..ea];
                let mb = &bb[zb..eb];
                let ord = ma.len().cmp(&mb.len()).then_with(|| ma.cmp(mb));
                if ord != Ordering::Equal {
                    return ord;
                }
                ia = ea;
                ib = eb;
            } else {
                let la = ca.to_ascii_lowercase();
                let lb = cb.to_ascii_lowercase();
                if la != lb {
                    return la.cmp(&lb);
                }
                ia += 1;
                ib += 1;
            }
            continue;
        }
        let c = a[ia..].chars().next().expect("ia < ab.len()");
        let d = b[ib..].chars().next().expect("ib < bb.len()");
        let ord = c.to_lowercase().cmp(d.to_lowercase());
        if ord != Ordering::Equal {
            return ord;
        }
        ia += c.len_utf8();
        ib += d.len_utf8();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AUDIO_EXT, Entry, Kind, PHOTO_EXT, SortBy, SortOrder, VIDEO_EXT, is_slow_network_path,
        is_subtitle, kind_of, media_extensions, natural_cmp, safe_resolve_path, scan_dir_with_mode,
        sort_entries,
    };
    use crate::test_util::TestDir;
    use std::cmp::Ordering::{Equal, Greater, Less};
    use std::path::{Path, PathBuf};

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        v.sort_by(|a, b| natural_cmp(a, b));
        v
    }

    #[test]
    fn numbers_compare_by_value() {
        assert_eq!(
            sorted(&["ep10.mkv", "ep2.mkv", "ep1.mkv", "ep100.mkv"]),
            ["ep1.mkv", "ep2.mkv", "ep10.mkv", "ep100.mkv"]
        );
        assert_eq!(
            sorted(&["IMG_0010.HEIC", "IMG_9.heic", "img_0002.jpg"]),
            ["img_0002.jpg", "IMG_9.heic", "IMG_0010.HEIC"]
        );
    }

    #[test]
    fn letters_ignore_case() {
        assert_eq!(natural_cmp("b.png", "A.png"), Greater);
        assert_eq!(natural_cmp("abc", "ABD"), Less);
    }

    #[test]
    fn ties_are_broken_deterministically() {
        assert_ne!(natural_cmp("a.jpg", "A.jpg"), Equal);
        assert_ne!(natural_cmp("x01", "x1"), Equal);
        assert_eq!(natural_cmp("same", "same"), Equal);
        assert_eq!(natural_cmp("ep", "ep1"), Less);
    }

    #[test]
    fn huge_numbers_do_not_overflow() {
        assert_eq!(
            natural_cmp("a99999999999999999999999", "a100000000000000000000000"),
            Less
        );
    }

    #[test]
    fn natural_cmp_matches_unicode_case_folding_edge_cases() {
        // Kelvin sign U+212A lowercases to 'k'; dotted capital I U+0130 lowercases to "i\u{307}".
        assert_eq!(natural_cmp("\u{212A}2", "k10"), Less);
        assert_eq!(natural_cmp("Ép2", "ép10"), Less);
        assert_eq!(natural_cmp("第2话", "第10话"), Less);
        assert_eq!(natural_cmp("file_001", "FILE_1"), Greater); // tiebreaker: 'f' > 'F'
    }

    #[test]
    fn classifies_audio_and_subtitles() {
        assert_eq!(kind_of(Path::new("track.flac")), Some(Kind::Audio));
        assert_eq!(kind_of(Path::new("clip.mkv")), Some(Kind::Video));
        assert_eq!(kind_of(Path::new("shot.HEIC")), Some(Kind::Photo));
        assert!(is_subtitle(Path::new("movie.chs.ass")));
        assert!(!is_subtitle(Path::new("movie.mp4")));
    }

    #[test]
    fn media_extensions_are_unique_canonical_and_classified() {
        let exts: Vec<&str> = media_extensions().collect();
        assert_eq!(
            exts.len(),
            VIDEO_EXT.len() + PHOTO_EXT.len() + super::LOCAL_PREVIEW_EXT.len() + AUDIO_EXT.len()
        );
        let mut seen = std::collections::HashSet::new();
        for ext in exts {
            assert!(!ext.is_empty());
            assert!(
                ext.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
                "extension `{ext}` must be lowercase ASCII alphanumeric"
            );
            assert!(seen.insert(ext), "duplicate extension `{ext}`");
            assert!(
                kind_of(Path::new(&format!("sample.{ext}"))).is_some(),
                "extension `{ext}` must classify as media"
            );
        }
    }

    #[test]
    fn sorts_by_size_and_modified() {
        let mut items = vec![
            Entry {
                path: PathBuf::from("b.mp4"),
                name: "b.mp4".into(),
                kind: Kind::Video,
                size: 100,
                modified_secs: 20,
            },
            Entry {
                path: PathBuf::from("a.mp4"),
                name: "a.mp4".into(),
                kind: Kind::Video,
                size: 500,
                modified_secs: 10,
            },
        ];
        sort_entries(&mut items, SortBy::Size, SortOrder::Desc);
        assert_eq!(items[0].name, "a.mp4");
        sort_entries(&mut items, SortBy::Modified, SortOrder::Desc);
        assert_eq!(items[0].name, "b.mp4");
    }

    #[test]
    fn slow_network_path_helpers_and_large_share_fast_scan() {
        assert!(is_slow_network_path(Path::new(r"\\nas\media\Movies")));
        assert!(is_slow_network_path(Path::new(r"\\?\UNC\nas\media\Movies")));
        assert!(!is_slow_network_path(Path::new("/Users/alpen/Movies")));

        let resolved_unc = safe_resolve_path(Path::new(r"\\nas\media\Movies\..\Anime\.\ep1.mkv"));
        assert_eq!(resolved_unc, PathBuf::from(r"\\nas\media\Anime\ep1.mkv"));

        let dir = TestDir::new("fast-share-scan");
        std::fs::create_dir_all(dir.join("SubFolder")).unwrap();
        for i in 1..=160 {
            std::fs::write(dir.join(format!("ep{i}.mp4")), b"stub").unwrap();
        }
        let res = scan_dir_with_mode(dir.path(), true);
        assert_eq!(res.subfolders.len(), 1);
        assert_eq!(res.entries.len(), 160);
        assert_eq!(res.entries[0].name, "ep1.mp4");
        assert_eq!(res.entries[1].name, "ep2.mp4");
        assert_eq!(res.entries[9].name, "ep10.mp4");
        assert_eq!(res.entries[0].size, 0);
    }
}
