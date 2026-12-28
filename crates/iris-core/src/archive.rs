//! Read-only, fail-closed local archive pass-through (`.zip` / `.cbz`).
//!
//! Strictly unencrypted Store / Deflate ZIP containers with bounded entry counts,
//! uncompressed sizes, decompression ratios, path-traversal / symlink rejection,
//! zero-temp-file in-memory photo extraction, and opaque RAII private staging for
//! video/audio + matched sidecar subtitles.
//!
//! Password tables / brute-force cracking and non-free formats (`.rar` / `.cbr`)
//! are intentionally excluded.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use zip::CompressionMethod;
use zip::ZipArchive;
use zip::result::ZipError;

use crate::library::{self, Kind, natural_cmp};
use crate::locale::UiLocale;
use crate::photo::FileVersion;
use crate::text::has_control_or_bidi;

pub use crate::library::{ARCHIVE_EXT, is_archive};

/// Hard ceiling on total central-directory entries accepted in a single archive.
pub const MAX_ARCHIVE_ENTRIES: usize = 8_192;
/// Hard ceiling on playable media entries indexed from a single archive.
pub const MAX_MEDIA_ENTRIES: usize = 4_096;
/// Hard ceiling on UTF-8 byte length of a normalized archive entry path.
pub const MAX_ENTRY_PATH_BYTES: usize = 512;
/// Hard ceiling on directory nesting depth inside an archive.
pub const MAX_ENTRY_DEPTH: usize = 16;
/// Hard ceiling on uncompressed bytes read into memory for a single photo entry (64 MiB).
pub const MAX_PHOTO_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
/// Hard ceiling on uncompressed bytes for a single sidecar subtitle entry (4 MiB).
pub const MAX_SUBTITLE_ENTRY_BYTES: u64 = 4 * 1024 * 1024;
/// Hard ceiling on uncompressed bytes for a single staged video/audio entry (1 GiB).
pub const MAX_STAGED_MEDIA_ENTRY_BYTES: u64 = 1024 * 1024 * 1024;
/// Hard ceiling on total bytes staged in one private per-session directory (1 GiB + 32 MiB slack for subs).
pub const MAX_SESSION_STAGING_BYTES: u64 = MAX_STAGED_MEDIA_ENTRY_BYTES + 32 * 1024 * 1024;
/// Maximum number of sidecar subtitle entries matched and staged for one video/audio item.
pub const MAX_SIDECAR_SUBTITLES: usize = 8;
/// Maximum allowed uncompressed-to-compressed ratio for compressed entries larger than [`RATIO_EXEMPT_BYTES`].
pub const MAX_DECOMPRESSION_RATIO: u64 = 100;
/// Small compressed entries up to 16 KiB (e.g. blank images or short subtitle files)
/// are exempt from the ratio check while still strictly bounded by byte limits.
pub const RATIO_EXEMPT_BYTES: u64 = 16 * 1024;

const STREAM_CHUNK_BYTES: usize = 64 * 1024;
/// Cap upfront `Vec` pre-allocation from untrusted central-directory headers so a crafted
/// or truncated archive cannot force large allocations before bytes actually stream in.
const INITIAL_READ_RESERVE_CAP: usize = 256 * 1024;

/// Structured, fail-closed errors from archive inspection, validation, or extraction.
#[derive(Debug)]
pub enum ArchiveError {
    /// Archive or entry requires decryption (no password tables supported).
    Encrypted,
    /// Archive contains path traversal, drive prefix, backslash, NUL, bidi/control char,
    /// duplicate colliding entry, or symlink / special Unix file mode.
    UnsafeEntry,
    /// Entry count, uncompressed size, or total staging budget exceeded safety bounds.
    LimitExceeded,
    /// Decompression ratio exceeded [`MAX_DECOMPRESSION_RATIO`] (or forged header size mismatch).
    BombDetected,
    /// Entry uses a compression method other than `Stored` or `Deflated`.
    UnsupportedCompression,
    /// Archive is valid and safe but contains zero playable media entries.
    Empty,
    /// Requested entry path does not exist in the archive.
    EntryNotFound,
    /// Archive header, central directory, CRC, or compressed stream is corrupt or unsupported.
    Corrupt,
    /// Local filesystem I/O failure opening the archive or creating private staging.
    Io(io::Error),
}

impl ArchiveError {
    /// User-facing localized error text without exposing raw filesystem paths or entry names.
    pub const fn localized_message(&self, locale: UiLocale) -> &'static str {
        match self {
            Self::Encrypted => {
                locale.pick("暂不支持加密压缩包", "Encrypted archives are not supported")
            }
            Self::UnsafeEntry => locale.pick(
                "压缩包包含不安全的路径或符号链接，已拒绝打开",
                "Archive contains unsafe paths or symlinks and was rejected",
            ),
            Self::LimitExceeded => locale.pick(
                "压缩包超出安全大小或条目数量限制",
                "Archive exceeds safety size or entry limits",
            ),
            Self::BombDetected => locale.pick(
                "压缩包解压比例异常，已拒绝打开",
                "Archive decompression ratio exceeds safety limits",
            ),
            Self::UnsupportedCompression => locale.pick(
                "压缩包使用不受支持的压缩算法（仅支持 Store / Deflate）",
                "Archive uses an unsupported compression method (Store / Deflate only)",
            ),
            Self::Empty => locale.pick(
                "压缩包中没有可播放的媒体文件",
                "Archive contains no playable media files",
            ),
            Self::EntryNotFound => {
                locale.pick("压缩包中找不到指定条目", "Entry not found in archive")
            }
            Self::Corrupt => locale.pick(
                "压缩包已损坏或格式不受支持",
                "Archive is corrupt or unsupported",
            ),
            Self::Io(_) => locale.pick("无法读取压缩包文件", "Unable to read archive file"),
        }
    }
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.localized_message(UiLocale::En))
    }
}

impl std::error::Error for ArchiveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for ArchiveError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// One validated playable media item inside a read-only archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveEntry {
    /// Canonical validated POSIX relative path inside the archive (e.g. `ch01/001.jpg`).
    pub entry_path: String,
    /// Human-readable label shown in the sidebar and window title.
    pub name: String,
    pub kind: Kind,
    /// Declared uncompressed byte size.
    pub size: u64,
    /// Best-effort Unix timestamp seconds (0 when unavailable).
    pub modified_secs: u64,
    /// Matched sidecar subtitle entry paths inside the same archive (video/audio only).
    pub subtitles: Vec<String>,
}

/// Indexed read-only view of a local `.zip` / `.cbz` archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveDirectory {
    pub archive_path: PathBuf,
    pub version: Option<FileVersion>,
    pub entries: Vec<ArchiveEntry>,
}

impl ArchiveDirectory {
    pub fn archive_path(&self) -> &Path {
        &self.archive_path
    }

    pub fn entries(&self) -> &[ArchiveEntry] {
        &self.entries
    }

    pub fn entry(&self, entry_path: &str) -> Option<&ArchiveEntry> {
        self.entries.iter().find(|e| e.entry_path == entry_path)
    }

    pub fn display_name(&self) -> String {
        self.archive_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.archive_path.display().to_string())
    }
}

/// One extracted sidecar subtitle inside a private per-session [`ArchiveStaging`] directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedSubtitle {
    /// Safe synthetic filename path inside the private staging directory (never raw entry text).
    pub path: PathBuf,
    /// Sanitized display label derived from the entry basename for track menus.
    pub title: String,
}

/// RAII owner of a private per-session temporary directory holding at most one staged
/// video/audio entry and its matched sidecar subtitles.
///
/// Guaranteed cleanup on media switch, `Session::stop`, `Session::shutdown`, error, and `Drop`.
#[derive(Debug)]
pub struct ArchiveStaging {
    dir: Mutex<Option<tempfile::TempDir>>,
    pub media_path: PathBuf,
    pub subtitles: Vec<StagedSubtitle>,
    pub total_bytes: u64,
}

impl ArchiveStaging {
    /// Immediately deletes the private temporary directory and its staged files.
    /// Idempotent and safe to call from `Session::shutdown(&self)` and `Drop`.
    pub fn cleanup(&self) {
        let mut guard = self.dir.lock().unwrap_or_else(PoisonError::into_inner);
        drop(guard.take());
    }

    /// Returns `true` if the backing temporary directory has not yet been cleaned up.
    pub fn is_alive(&self) -> bool {
        self.dir
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }
}

impl Drop for ArchiveStaging {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// Validates a non-directory relative archive entry path against traversal, absolute paths,
/// backslashes, Windows drive prefixes, NUL/control/bidi characters, and depth/length limits.
pub fn validate_entry_path(raw: &str) -> Result<(), ArchiveError> {
    if raw.is_empty() || raw.ends_with('/') {
        return Err(ArchiveError::UnsafeEntry);
    }
    validate_path_segments(raw)
}

fn validate_entry_path_allow_dir(raw: &str) -> Result<(), ArchiveError> {
    if raw.is_empty() {
        return Err(ArchiveError::UnsafeEntry);
    }
    let trimmed = raw.strip_suffix('/').unwrap_or(raw);
    if trimmed.is_empty() {
        return Err(ArchiveError::UnsafeEntry);
    }
    validate_path_segments(trimmed)
}

fn validate_path_segments(path: &str) -> Result<(), ArchiveError> {
    if path.len() > MAX_ENTRY_PATH_BYTES
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || has_control_or_bidi(path)
    {
        return Err(ArchiveError::UnsafeEntry);
    }
    let mut depth = 0usize;
    for seg in path.split('/') {
        depth += 1;
        if depth > MAX_ENTRY_DEPTH || seg.is_empty() || seg == "." || seg == ".." {
            return Err(ArchiveError::UnsafeEntry);
        }
        // Reject Windows drive prefixes (e.g. `C:` or `C:foo`) on the first segment.
        if depth == 1 && seg.contains(':') {
            return Err(ArchiveError::UnsafeEntry);
        }
    }
    Ok(())
}

/// Natural segment-by-segment comparison so `ch2/page10.jpg` orders after `ch2/page2.jpg`
/// and before `ch10/page1.jpg`.
pub fn compare_archive_paths(a: &str, b: &str) -> Ordering {
    let mut sa = a.split('/');
    let mut sb = b.split('/');
    loop {
        match (sa.next(), sb.next()) {
            (Some(pa), Some(pb)) => {
                let ord = natural_cmp(pa, pb);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (None, None) => return a.cmp(b),
        }
    }
}

fn is_ignored_metadata_entry(path: &str) -> bool {
    path.split('/')
        .any(|seg| seg.eq_ignore_ascii_case("__MACOSX") || seg.starts_with('.'))
}

fn check_unix_mode(unix_mode: Option<u32>, is_dir: bool) -> Result<(), ArchiveError> {
    let Some(mode) = unix_mode else {
        return Ok(());
    };
    let file_type = mode & 0o170000;
    match file_type {
        // 0 means MS-DOS / unspecified Unix mode; regular files are 0o100000, dirs are 0o040000.
        0 => Ok(()),
        0o100000 if !is_dir => Ok(()),
        0o040000 if is_dir => Ok(()),
        // Reject symlinks (0o120000), FIFOs, sockets, char/block devices, and mismatched dir/file modes.
        _ => Err(ArchiveError::UnsafeEntry),
    }
}

fn check_compression(method: CompressionMethod) -> Result<(), ArchiveError> {
    match method {
        CompressionMethod::Stored | CompressionMethod::Deflated => Ok(()),
        _ => Err(ArchiveError::UnsupportedCompression),
    }
}

fn check_entry_sizes(
    method: CompressionMethod,
    uncompressed: u64,
    compressed: u64,
    archive_file_len: u64,
) -> Result<(), ArchiveError> {
    if compressed > archive_file_len {
        return Err(ArchiveError::Corrupt);
    }
    if method == CompressionMethod::Stored && uncompressed != compressed {
        return Err(ArchiveError::Corrupt);
    }
    check_ratio(method, uncompressed, compressed)
}

fn check_ratio(
    method: CompressionMethod,
    uncompressed: u64,
    compressed: u64,
) -> Result<(), ArchiveError> {
    if method == CompressionMethod::Stored || uncompressed <= RATIO_EXEMPT_BYTES {
        return Ok(());
    }
    let max_allowed = compressed.max(1).saturating_mul(MAX_DECOMPRESSION_RATIO);
    if uncompressed > max_allowed {
        return Err(ArchiveError::BombDetected);
    }
    Ok(())
}

fn max_bytes_for_kind(kind: Kind) -> u64 {
    match kind {
        Kind::Photo => MAX_PHOTO_ENTRY_BYTES,
        Kind::Video | Kind::Audio => MAX_STAGED_MEDIA_ENTRY_BYTES,
    }
}

fn map_zip_error(err: ZipError) -> ArchiveError {
    match err {
        ZipError::Io(io_err) => ArchiveError::Io(io_err),
        ZipError::FileNotFound => ArchiveError::EntryNotFound,
        ZipError::UnsupportedArchive(msg) => {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("password") || lower.contains("encrypt") || lower.contains("aes") {
                ArchiveError::Encrypted
            } else if lower.contains("compression") {
                ArchiveError::UnsupportedCompression
            } else {
                ArchiveError::Corrupt
            }
        }
        _ => ArchiveError::Corrupt,
    }
}

fn open_zip_file(
    archive_path: &Path,
) -> Result<(ZipArchive<File>, Option<FileVersion>, u64), ArchiveError> {
    let file = File::open(archive_path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(ArchiveError::Corrupt);
    }
    let archive_file_len = meta.len();
    let version = (!library::is_slow_network_path(archive_path))
        .then(|| FileVersion::from_file(&file, &meta))
        .flatten();
    let archive = ZipArchive::new(file).map_err(map_zip_error)?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(ArchiveError::LimitExceeded);
    }
    Ok((archive, version, archive_file_len))
}

fn dos_datetime_to_unix_secs(dt: Option<zip::DateTime>) -> u64 {
    let Some(dt) = dt else {
        return 0;
    };
    let year = i64::from(dt.year());
    let month = i64::from(dt.month());
    let day = i64::from(dt.day());
    if !(1970..=2107).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return 0;
    }
    // Howard Hinnant's civil-from-days inverse for UTC timestamp approximation.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    if days < 0 {
        return 0;
    }
    let secs = days * 86_400
        + i64::from(dt.hour()) * 3_600
        + i64::from(dt.minute()) * 60
        + i64::from(dt.second());
    u64::try_from(secs).unwrap_or(0)
}

fn split_parent_and_name(entry_path: &str) -> (&str, &str) {
    entry_path.rsplit_once('/').unwrap_or(("", entry_path))
}

fn filename_stem(filename: &str) -> &str {
    match filename.rfind('.') {
        Some(dot) if dot > 0 => &filename[..dot],
        _ => filename,
    }
}

fn assign_subtitles(entries: &mut [ArchiveEntry], mut subtitles: Vec<String>) {
    if subtitles.is_empty() {
        return;
    }
    let mut by_dir: HashMap<&str, HashMap<String, Vec<_>>> = HashMap::new();
    for entry in entries {
        if matches!(entry.kind, Kind::Video | Kind::Audio) {
            let (parent, base) = split_parent_and_name(&entry.entry_path);
            by_dir
                .entry(parent)
                .or_default()
                .entry(filename_stem(base).to_lowercase())
                .or_default()
                .push(&mut entry.subtitles);
        }
    }

    subtitles.sort_unstable_by(|a, b| compare_archive_paths(a, b));
    for path in subtitles {
        let (parent, base) = split_parent_and_name(&path);
        let Some(media) = by_dir.get_mut(parent) else {
            continue;
        };
        // Strip suffixes from the right so "Film 2.en.srt" belongs to "Film 2",
        // even when "Film" is also present. Same-stem containers share the track.
        let mut stem = filename_stem(base);
        loop {
            if let Some(groups) = media.get_mut(&stem.to_lowercase()) {
                for tracks in groups {
                    if tracks.len() < MAX_SIDECAR_SUBTITLES {
                        tracks.push(path.clone());
                    }
                }
                break;
            }
            let Some((prefix, _)) = stem.rsplit_once(['.', '_', '-', ' ']) else {
                break;
            };
            stem = prefix;
        }
    }
}

fn sanitize_subtitle_title(entry_path: &str) -> String {
    let (_, base) = split_parent_and_name(entry_path);
    let mut out = String::new();
    for ch in base.chars() {
        if crate::text::is_control_or_bidi(ch) {
            continue;
        }
        if out.len() + ch.len_utf8() > 64 {
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        "Subtitle".to_owned()
    } else {
        out
    }
}

/// Validates and indexes playable media entries (and matched sidecar subtitles) inside
/// a local unencrypted `.zip` / `.cbz` archive, sorted in natural order.
///
/// Fails closed on encrypted archives, path traversal, symlinks, duplicate normalized paths,
/// unsupported compression methods on media/subtitle entries, and zip-bomb size/ratio limits.
pub fn index_archive(archive_path: &Path) -> Result<ArchiveDirectory, ArchiveError> {
    let (mut archive, version, archive_file_len) = open_zip_file(archive_path)?;
    let mut seen_files: HashSet<String> = HashSet::with_capacity(archive.len().min(256));
    let mut media_entries: Vec<ArchiveEntry> = Vec::new();
    let mut subtitles = Vec::new();

    for index in 0..archive.len() {
        let file = archive.by_index_raw(index).map_err(map_zip_error)?;
        // Check encryption FIRST before compression method (WinZip AES uses method 99).
        if file.encrypted() {
            return Err(ArchiveError::Encrypted);
        }
        let raw_name =
            std::str::from_utf8(file.name_raw()).map_err(|_| ArchiveError::UnsafeEntry)?;
        if file.is_symlink() {
            return Err(ArchiveError::UnsafeEntry);
        }
        let is_dir = raw_name.ends_with('/') || file.is_dir();
        check_unix_mode(file.unix_mode(), is_dir)?;
        validate_entry_path_allow_dir(raw_name)?;

        if is_dir {
            if file.size() != 0 || file.compressed_size() > archive_file_len {
                return Err(ArchiveError::Corrupt);
            }
            continue;
        }

        let normalized_key = raw_name.to_ascii_lowercase();
        if !seen_files.insert(normalized_key) {
            return Err(ArchiveError::UnsafeEntry);
        }

        if is_ignored_metadata_entry(raw_name) {
            continue;
        }

        let entry_as_path = Path::new(raw_name);
        if let Some(kind) = library::kind_of(entry_as_path) {
            check_compression(file.compression())?;
            let size = file.size();
            if size > max_bytes_for_kind(kind) {
                return Err(ArchiveError::LimitExceeded);
            }
            check_entry_sizes(
                file.compression(),
                size,
                file.compressed_size(),
                archive_file_len,
            )?;
            if media_entries.len() >= MAX_MEDIA_ENTRIES {
                return Err(ArchiveError::LimitExceeded);
            }
            let modified_secs = dos_datetime_to_unix_secs(file.last_modified());
            media_entries.push(ArchiveEntry {
                entry_path: raw_name.to_owned(),
                name: raw_name.to_owned(),
                kind,
                size,
                modified_secs,
                subtitles: Vec::new(),
            });
        } else if library::is_subtitle(entry_as_path) {
            check_compression(file.compression())?;
            let size = file.size();
            if size > MAX_SUBTITLE_ENTRY_BYTES {
                return Err(ArchiveError::LimitExceeded);
            }
            check_entry_sizes(
                file.compression(),
                size,
                file.compressed_size(),
                archive_file_len,
            )?;
            subtitles.push(raw_name.to_owned());
        }
    }

    assign_subtitles(&mut media_entries, subtitles);
    media_entries.sort_unstable_by(|a, b| compare_archive_paths(&a.entry_path, &b.entry_path));

    Ok(ArchiveDirectory {
        archive_path: archive_path.to_path_buf(),
        version,
        entries: media_entries,
    })
}

fn inspect_target_raw(
    archive: &mut ZipArchive<File>,
    entry_path: &str,
    max_bytes: u64,
    archive_file_len: u64,
) -> Result<(usize, CompressionMethod, u64, u64), ArchiveError> {
    validate_entry_path(entry_path)?;
    let target_index = archive
        .index_for_name(entry_path)
        .ok_or(ArchiveError::EntryNotFound)?;
    let raw = archive.by_index_raw(target_index).map_err(map_zip_error)?;
    if raw.encrypted() {
        return Err(ArchiveError::Encrypted);
    }
    let raw_name = std::str::from_utf8(raw.name_raw()).map_err(|_| ArchiveError::UnsafeEntry)?;
    if raw_name != entry_path || raw.is_symlink() || raw.is_dir() {
        return Err(ArchiveError::UnsafeEntry);
    }
    check_unix_mode(raw.unix_mode(), false)?;
    let method = raw.compression();
    check_compression(method)?;
    let declared_size = raw.size();
    let compressed_size = raw.compressed_size();
    if declared_size > max_bytes {
        return Err(ArchiveError::LimitExceeded);
    }
    check_entry_sizes(method, declared_size, compressed_size, archive_file_len)?;
    Ok((target_index, method, declared_size, compressed_size))
}

fn stream_checked<R: Read>(
    reader: &mut R,
    method: CompressionMethod,
    declared_size: u64,
    compressed_size: u64,
    max_bytes: u64,
    mut sink: impl FnMut(&[u8]) -> Result<(), ArchiveError>,
) -> Result<u64, ArchiveError> {
    let mut buf = [0u8; STREAM_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                return Err(ArchiveError::Corrupt);
            }
            Err(err) => return Err(ArchiveError::Io(err)),
        };
        total = total
            .checked_add(n as u64)
            .ok_or(ArchiveError::LimitExceeded)?;
        if total > max_bytes {
            return Err(ArchiveError::LimitExceeded);
        }
        check_ratio(method, total, compressed_size)?;
        if total > declared_size {
            return Err(ArchiveError::BombDetected);
        }
        sink(&buf[..n])?;
    }
    if total != declared_size {
        return Err(ArchiveError::Corrupt);
    }
    Ok(total)
}

/// Reads a single validated archive entry directly into bounded memory (ZERO temp files).
///
/// Enforces encryption rejection, path/symlink validation, compression-method checks,
/// byte limits, live decompression-ratio limits, and CRC/size integrity.
/// If supplied, the version must identify the same file as the prepared index.
pub fn read_entry_bytes(
    archive_path: &Path,
    entry_path: &str,
    max_bytes: u64,
    expected: Option<&FileVersion>,
) -> Result<Vec<u8>, ArchiveError> {
    let (mut archive, version, archive_file_len) = open_zip_file(archive_path)?;
    if expected.is_some() && version.as_ref() != expected {
        return Err(io::Error::other("archive changed since indexing").into());
    }
    let (index, method, declared_size, compressed_size) =
        inspect_target_raw(&mut archive, entry_path, max_bytes, archive_file_len)?;
    let mut file = archive.by_index(index).map_err(map_zip_error)?;
    let initial_cap = usize::try_from(declared_size)
        .map_err(|_| ArchiveError::LimitExceeded)?
        .min(INITIAL_READ_RESERVE_CAP);
    let mut out = Vec::new();
    out.try_reserve(initial_cap)
        .map_err(|_| ArchiveError::LimitExceeded)?;
    stream_checked(
        &mut file,
        method,
        declared_size,
        compressed_size,
        max_bytes,
        |chunk| {
            out.try_reserve(chunk.len())
                .map_err(|_| ArchiveError::LimitExceeded)?;
            out.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    Ok(out)
}

/// Stages one video/audio archive entry (plus up to [`MAX_SIDECAR_SUBTITLES`] matched sidecar
/// subtitles) into a private per-session temporary directory using opaque synthetic filenames.
///
/// Refuses to stage photos (`Kind::Photo` must decode directly from bounded memory with zero
/// temp files). Cleans up automatically if any extraction or validation check fails.
pub fn stage_media_entry(
    archive_path: &Path,
    entry_path: &str,
    subtitle_entries: &[String],
) -> Result<Arc<ArchiveStaging>, ArchiveError> {
    validate_entry_path(entry_path)?;
    let Some(media_ext) = library::safe_timed_media_extension(Path::new(entry_path)) else {
        return Err(ArchiveError::UnsafeEntry);
    };
    let (mut archive, _, archive_file_len) = open_zip_file(archive_path)?;
    let temp_dir = tempfile::Builder::new().prefix("iris-archive-").tempdir()?;

    let mut total_staged = 0u64;

    // Extract main video/audio entry to opaque `media.<safe_ext>`.
    let media_path = temp_dir.path().join(format!("media.{media_ext}"));
    {
        let remaining = MAX_SESSION_STAGING_BYTES
            .saturating_sub(total_staged)
            .min(MAX_STAGED_MEDIA_ENTRY_BYTES);
        let (index, method, declared_size, compressed_size) =
            inspect_target_raw(&mut archive, entry_path, remaining, archive_file_len)?;
        let mut entry = archive.by_index(index).map_err(map_zip_error)?;
        let mut out_file = File::create_new(&media_path)?;
        let written = stream_checked(
            &mut entry,
            method,
            declared_size,
            compressed_size,
            remaining,
            |chunk| {
                out_file.write_all(chunk)?;
                Ok(())
            },
        )?;
        out_file.flush()?;
        total_staged = total_staged.saturating_add(written);
    }

    // Extract matched sidecar subtitles to opaque `sub_NN.<safe_ext>`.
    let mut staged_subs = Vec::new();
    for (idx, sub_entry) in subtitle_entries
        .iter()
        .take(MAX_SIDECAR_SUBTITLES)
        .enumerate()
    {
        if validate_entry_path(sub_entry).is_err() {
            continue;
        }
        let Some(sub_ext) = library::safe_subtitle_extension(Path::new(sub_entry)) else {
            continue;
        };
        let remaining = MAX_SESSION_STAGING_BYTES
            .saturating_sub(total_staged)
            .min(MAX_SUBTITLE_ENTRY_BYTES);
        let Ok((index, method, declared_size, compressed_size)) =
            inspect_target_raw(&mut archive, sub_entry, remaining, archive_file_len)
        else {
            continue;
        };
        let sub_path = temp_dir.path().join(format!("sub_{idx:02}.{sub_ext}"));
        let extracted = (|| -> Result<u64, ArchiveError> {
            let mut entry = archive.by_index(index).map_err(map_zip_error)?;
            let mut out_file = File::create_new(&sub_path)?;
            let written = stream_checked(
                &mut entry,
                method,
                declared_size,
                compressed_size,
                remaining,
                |chunk| {
                    out_file.write_all(chunk)?;
                    Ok(())
                },
            )?;
            out_file.flush()?;
            Ok(written)
        })();
        match extracted {
            Ok(written) => {
                total_staged = total_staged.saturating_add(written);
                staged_subs.push(StagedSubtitle {
                    path: sub_path,
                    title: sanitize_subtitle_title(sub_entry),
                });
            }
            Err(_) => {
                let _ = std::fs::remove_file(&sub_path);
            }
        }
    }

    Ok(Arc::new(ArchiveStaging {
        dir: Mutex::new(Some(temp_dir)),
        media_path,
        subtitles: staged_subs,
        total_bytes: total_staged,
    }))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::Path;

    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    use super::{
        ArchiveError, MAX_ARCHIVE_ENTRIES, MAX_PHOTO_ENTRY_BYTES, compare_archive_paths,
        index_archive, is_archive, read_entry_bytes, stage_media_entry, validate_entry_path,
    };
    use crate::library::Kind;
    use crate::locale::UiLocale;
    use crate::test_util::TestDir;

    fn write_zip(path: &Path, entries: &[(&str, &[u8], CompressionMethod, Option<u32>)]) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for &(name, data, method, unix_mode) in entries {
            let mut opts = SimpleFileOptions::default().compression_method(method);
            if let Some(mode) = unix_mode {
                opts = opts.unix_permissions(mode);
            }
            writer.start_file(name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    /// Flip general-purpose bit 0 (encrypted flag) in both local file header and central directory
    /// of a valid single-entry ZIP to simulate a ZipCrypto / encrypted archive without needing
    /// encryption features compiled into the `zip` crate.
    fn flip_encrypted_flag(zip_bytes: &mut [u8]) {
        let mut i = 0;
        while i + 30 <= zip_bytes.len() {
            if &zip_bytes[i..i + 4] == b"PK\x03\x04" {
                zip_bytes[i + 6] |= 0x01;
                i += 4;
            } else if &zip_bytes[i..i + 4] == b"PK\x01\x02" && i + 10 <= zip_bytes.len() {
                zip_bytes[i + 8] |= 0x01;
                i += 4;
            } else {
                i += 1;
            }
        }
    }

    #[test]
    fn detects_supported_archive_extensions_only() {
        for ok in ["album.zip", "MANGA.CBZ", "sub/pack.Zip", "a.CbZ"] {
            assert!(is_archive(Path::new(ok)), "{ok}");
        }
        for bad in [
            "comic.cbr",
            "pack.rar",
            "archive.7z",
            "archive.tar",
            "clip.mp4",
            "pic.jpg",
            "noext",
        ] {
            assert!(!is_archive(Path::new(bad)), "{bad}");
        }
    }

    #[test]
    fn validates_entry_paths_against_traversal_drive_prefix_backslash_nul_and_bidi() {
        for good in [
            "01.jpg",
            "ch1/page_02.png",
            "a/b/c/video.mkv",
            "第2话/01.jpg",
        ] {
            assert!(validate_entry_path(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "/",
            "/abs.jpg",
            "../escape.jpg",
            "a/../escape.jpg",
            "a/./same.jpg",
            "a//b.jpg",
            "dir/",
            r"a\b.jpg",
            r"..\escape.jpg",
            "C:evil.jpg",
            "C:/evil.jpg",
            "bad\0name.jpg",
            "bad\nname.jpg",
            "bidi\u{202E}gpj.exe",
            "bidi\u{2066}name.jpg",
            &"a/".repeat(17),
            &format!("{}.jpg", "a".repeat(600)),
        ] {
            assert!(
                matches!(validate_entry_path(bad), Err(ArchiveError::UnsafeEntry)),
                "expected UnsafeEntry for {bad:?}"
            );
        }
    }

    #[test]
    fn indexes_media_naturally_matches_sidecar_subtitles_and_skips_macosx_metadata() {
        let dir = TestDir::new("archive-index");
        let cbz = dir.join("manga.cbz");
        write_zip(
            &cbz,
            &[
                ("ch10/page1.jpg", b"jpeg10", CompressionMethod::Stored, None),
                (
                    "ch2/page10.jpg",
                    b"jpeg2-10",
                    CompressionMethod::Deflated,
                    None,
                ),
                ("ch2/page2.jpg", b"jpeg2-2", CompressionMethod::Stored, None),
                ("ep1.mkv", b"video-data", CompressionMethod::Stored, None),
                (
                    "ep1.chs.ass",
                    b"[Script Info]\n",
                    CompressionMethod::Deflated,
                    None,
                ),
                (
                    "ep1.srt",
                    b"1\n00:00:01,000 --> 00:00:02,000\nhi\n",
                    CompressionMethod::Stored,
                    None,
                ),
                ("ep2.srt", b"other sub", CompressionMethod::Stored, None),
                ("track.flac", b"audio-data", CompressionMethod::Stored, None),
                (
                    "ComicInfo.xml",
                    b"<ComicInfo/>",
                    CompressionMethod::Stored,
                    None,
                ),
                (
                    "__MACOSX/ch2/._page2.jpg",
                    b"junk",
                    CompressionMethod::Stored,
                    None,
                ),
                (".DS_Store", b"junk", CompressionMethod::Stored, None),
            ],
        );

        let indexed = index_archive(&cbz).unwrap();
        let names: Vec<&str> = indexed
            .entries()
            .iter()
            .map(|e| e.entry_path.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "ch2/page2.jpg",
                "ch2/page10.jpg",
                "ch10/page1.jpg",
                "ep1.mkv",
                "track.flac",
            ]
        );
        assert_eq!(indexed.entries()[0].kind, Kind::Photo);
        assert_eq!(indexed.entries()[3].kind, Kind::Video);
        assert_eq!(indexed.entries()[3].subtitles, ["ep1.chs.ass", "ep1.srt"]);
        assert_eq!(indexed.entries()[4].kind, Kind::Audio);
        assert!(indexed.entries()[4].subtitles.is_empty());

        // In-memory photo read succeeds with exact bytes.
        let bytes = read_entry_bytes(&cbz, "ch2/page10.jpg", MAX_PHOTO_ENTRY_BYTES, None).unwrap();
        assert_eq!(bytes, b"jpeg2-10");
        assert!(matches!(
            compare_archive_paths("ch2/page2.jpg", "ch2/page10.jpg"),
            std::cmp::Ordering::Less
        ));
    }

    #[test]
    fn matches_unicode_subtitle_stems_with_and_without_language_suffixes() {
        let dir = TestDir::new("archive-unicode-subtitles");
        let archive = dir.join("subtitles.zip");
        write_zip(
            &archive,
            &[
                ("Été.mp4", b"video", CompressionMethod::Stored, None),
                ("été.srt", b"sub", CompressionMethod::Stored, None),
                ("été.fr.srt", b"fr", CompressionMethod::Stored, None),
                ("été2.srt", b"other", CompressionMethod::Stored, None),
                ("other/été.srt", b"other", CompressionMethod::Stored, None),
            ],
        );

        let indexed = index_archive(&archive).unwrap();
        let video = indexed.entry("Été.mp4").unwrap();
        assert_eq!(video.subtitles, ["été.fr.srt", "été.srt"]);
    }

    #[test]
    fn assigns_subtitles_only_to_the_longest_matching_media_stem_in_each_folder() {
        let dir = TestDir::new("archive-subtitle-ownership");
        let archive = dir.join("films.zip");
        write_zip(
            &archive,
            &[
                ("Été.mp4", b"first", CompressionMethod::Stored, None),
                ("Été 2.mp4", b"second", CompressionMethod::Stored, None),
                ("Été 2.mkv", b"second", CompressionMethod::Stored, None),
                ("été.srt", b"first", CompressionMethod::Stored, None),
                ("été 2.srt", b"second", CompressionMethod::Stored, None),
                ("été 2.fr.srt", b"fr", CompressionMethod::Stored, None),
                (
                    "other/Été 2.fr.mp4",
                    b"other",
                    CompressionMethod::Stored,
                    None,
                ),
            ],
        );
        let indexed = index_archive(&archive).unwrap();
        assert_eq!(indexed.entry("Été.mp4").unwrap().subtitles, ["été.srt"]);
        for name in ["Été 2.mp4", "Été 2.mkv"] {
            assert_eq!(
                indexed.entry(name).unwrap().subtitles,
                ["été 2.fr.srt", "été 2.srt"]
            );
        }
        assert!(
            indexed
                .entry("other/Été 2.fr.mp4")
                .unwrap()
                .subtitles
                .is_empty()
        );
    }

    #[test]
    fn stages_video_and_sidecar_subtitles_with_opaque_names_and_cleans_up_on_drop() {
        let dir = TestDir::new("archive-stage");
        let archive = dir.join("pack.zip");
        // Untrusted shell/mpv metacharacters in archive entry name must NEVER appear on disk.
        let weird_name = "Season 1/ep1;rm -rf --opt=1.mkv";
        let weird_sub = "Season 1/ep1;rm -rf --opt=1.chs.srt";
        write_zip(
            &archive,
            &[
                (
                    weird_name,
                    b"fake-mkv-payload",
                    CompressionMethod::Deflated,
                    None,
                ),
                (
                    weird_sub,
                    b"1\n00:00:00,000 --> 00:00:01,000\nHello\n",
                    CompressionMethod::Deflated,
                    None,
                ),
                ("pic.jpg", b"fake-jpeg", CompressionMethod::Stored, None),
            ],
        );

        // Photos MUST NOT be staged to disk.
        assert!(matches!(
            stage_media_entry(&archive, "pic.jpg", &[]),
            Err(ArchiveError::UnsafeEntry)
        ));

        let staging = stage_media_entry(&archive, weird_name, &[weird_sub.to_owned()]).unwrap();
        let media_path = staging.media_path.clone();
        let sub_path = staging.subtitles[0].path.clone();
        let temp_dir = media_path.parent().unwrap().to_path_buf();

        assert_eq!(
            media_path.file_name().unwrap().to_str().unwrap(),
            "media.mkv"
        );
        assert_eq!(
            sub_path.file_name().unwrap().to_str().unwrap(),
            "sub_00.srt"
        );
        assert_eq!(std::fs::read(&media_path).unwrap(), b"fake-mkv-payload");
        assert_eq!(
            std::fs::read(&sub_path).unwrap(),
            b"1\n00:00:00,000 --> 00:00:01,000\nHello\n"
        );
        assert!(staging.is_alive());

        // Explicit cleanup removes the entire private temp directory immediately.
        staging.cleanup();
        assert!(!staging.is_alive());
        assert!(!media_path.exists());
        assert!(!sub_path.exists());
        assert!(!temp_dir.exists());

        // Drop cleanup also deletes the temp directory.
        let staging2 = stage_media_entry(&archive, weird_name, &[]).unwrap();
        let temp_dir2 = staging2.media_path.parent().unwrap().to_path_buf();
        assert!(temp_dir2.exists());
        drop(staging2);
        assert!(!temp_dir2.exists());
    }

    #[test]
    fn rejects_encrypted_archives_with_clear_localized_error() {
        let dir = TestDir::new("archive-encrypted");
        let archive = dir.join("secret.zip");
        write_zip(
            &archive,
            &[(
                "page1.jpg",
                b"secret-bytes",
                CompressionMethod::Stored,
                None,
            )],
        );
        let mut raw = std::fs::read(&archive).unwrap();
        flip_encrypted_flag(&mut raw);
        std::fs::write(&archive, raw).unwrap();

        let err = index_archive(&archive).unwrap_err();
        assert!(matches!(err, ArchiveError::Encrypted));
        assert_eq!(
            err.localized_message(UiLocale::ZhHans),
            "暂不支持加密压缩包"
        );
        assert_eq!(
            err.localized_message(UiLocale::En),
            "Encrypted archives are not supported"
        );
        assert!(matches!(
            read_entry_bytes(&archive, "page1.jpg", MAX_PHOTO_ENTRY_BYTES, None),
            Err(ArchiveError::Encrypted)
        ));
    }

    #[test]
    fn rejects_path_traversal_and_symlinks_fail_closed() {
        let dir = TestDir::new("archive-unsafe");

        // Path traversal entry.
        let traversal = dir.join("traversal.zip");
        write_zip(
            &traversal,
            &[
                ("ok.jpg", b"ok", CompressionMethod::Stored, None),
                ("../escape.jpg", b"evil", CompressionMethod::Stored, None),
            ],
        );
        assert!(matches!(
            index_archive(&traversal),
            Err(ArchiveError::UnsafeEntry)
        ));
        assert!(matches!(
            read_entry_bytes(&traversal, "../escape.jpg", MAX_PHOTO_ENTRY_BYTES, None),
            Err(ArchiveError::UnsafeEntry)
        ));

        // Symlink entry created via ZipWriter::add_symlink (Unix mode 0o120777).
        let symlink_zip = dir.join("symlink.zip");
        {
            let file = std::fs::File::create(&symlink_zip).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .add_symlink("link.jpg", "/etc/passwd", SimpleFileOptions::default())
                .unwrap();
            writer.finish().unwrap();
        }
        assert!(matches!(
            index_archive(&symlink_zip),
            Err(ArchiveError::UnsafeEntry)
        ));
        assert!(matches!(
            read_entry_bytes(&symlink_zip, "link.jpg", MAX_PHOTO_ENTRY_BYTES, None),
            Err(ArchiveError::UnsafeEntry)
        ));

        // Duplicate case-colliding entry.
        let dup_zip = dir.join("dup.zip");
        write_zip(
            &dup_zip,
            &[
                ("Page1.jpg", b"one", CompressionMethod::Stored, None),
                ("page1.jpg", b"two", CompressionMethod::Stored, None),
            ],
        );
        assert!(matches!(
            index_archive(&dup_zip),
            Err(ArchiveError::UnsafeEntry)
        ));
    }

    #[test]
    fn rejects_zip_bomb_ratio_entry_count_and_size_limits() {
        let dir = TestDir::new("archive-bomb");

        // 1. High-ratio deflate bomb: 2 MiB of zeros compresses to ~2 KiB (> 1000:1 ratio).
        let bomb = dir.join("bomb.zip");
        let payload = vec![0u8; 2 * 1024 * 1024];
        write_zip(
            &bomb,
            &[("bomb.jpg", &payload, CompressionMethod::Deflated, None)],
        );
        assert!(matches!(
            index_archive(&bomb),
            Err(ArchiveError::BombDetected)
        ));
        assert!(matches!(
            read_entry_bytes(&bomb, "bomb.jpg", MAX_PHOTO_ENTRY_BYTES, None),
            Err(ArchiveError::BombDetected)
        ));

        // 2. Explicit size cap rejection on read_entry_bytes.
        let big = dir.join("big.zip");
        let data = vec![0xABu8; 4096];
        write_zip(&big, &[("pic.jpg", &data, CompressionMethod::Stored, None)]);
        assert!(matches!(
            read_entry_bytes(&big, "pic.jpg", 1024, None),
            Err(ArchiveError::LimitExceeded)
        ));

        // 3. Entry count limit (> MAX_ARCHIVE_ENTRIES).
        let many = dir.join("many.zip");
        {
            let file = std::fs::File::create(&many).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for i in 0..=MAX_ARCHIVE_ENTRIES {
                writer.start_file(format!("f{i}.txt"), opts).unwrap();
            }
            writer.finish().unwrap();
        }
        assert!(matches!(
            index_archive(&many),
            Err(ArchiveError::LimitExceeded)
        ));
    }

    #[test]
    fn rejects_corrupt_or_truncated_archives_fail_closed() {
        let dir = TestDir::new("archive-corrupt");
        let bad = dir.join("corrupt.zip");
        std::fs::write(&bad, b"PK\x03\x04this is not a valid zip archive").unwrap();
        assert!(matches!(index_archive(&bad), Err(ArchiveError::Corrupt)));
        assert!(matches!(
            read_entry_bytes(&bad, "a.jpg", MAX_PHOTO_ENTRY_BYTES, None),
            Err(ArchiveError::Corrupt)
        ));
    }

    #[test]
    fn rejects_forged_stored_and_oversized_declared_header_sizes() {
        let dir = TestDir::new("archive-forged-sizes");
        let patch_sizes = |bytes: &mut [u8], compressed: Option<u32>, uncompressed: u32| {
            let cd_pos = bytes
                .windows(4)
                .position(|w| w == b"PK\x01\x02")
                .expect("central directory signature");
            if let Some(comp) = compressed {
                bytes[18..22].copy_from_slice(&comp.to_le_bytes());
                bytes[cd_pos + 20..cd_pos + 24].copy_from_slice(&comp.to_le_bytes());
            }
            bytes[22..26].copy_from_slice(&uncompressed.to_le_bytes());
            bytes[cd_pos + 24..cd_pos + 28].copy_from_slice(&uncompressed.to_le_bytes());
        };

        // 1. Forged Stored entry where uncompressed_size (64 MiB) != compressed_size (4 B).
        let stored_mismatch = dir.join("forged-stored-mismatch.zip");
        write_zip(
            &stored_mismatch,
            &[("fake.jpg", b"tiny", CompressionMethod::Stored, None)],
        );
        let mut bytes = std::fs::read(&stored_mismatch).unwrap();
        patch_sizes(&mut bytes, None, MAX_PHOTO_ENTRY_BYTES as u32);
        std::fs::write(&stored_mismatch, &bytes).unwrap();
        assert!(matches!(
            index_archive(&stored_mismatch),
            Err(ArchiveError::Corrupt)
        ));
        assert!(matches!(
            read_entry_bytes(&stored_mismatch, "fake.jpg", MAX_PHOTO_ENTRY_BYTES, None),
            Err(ArchiveError::Corrupt)
        ));

        // 2. Forged Stored entry where compressed_size == uncompressed_size == 64 MiB
        //    but archive file itself is only ~120 bytes (`compressed_size > archive_file_len`).
        let stored_past_eof = dir.join("forged-stored-eof.zip");
        write_zip(
            &stored_past_eof,
            &[("giant.jpg", b"tiny", CompressionMethod::Stored, None)],
        );
        let mut bytes = std::fs::read(&stored_past_eof).unwrap();
        let forged_len = MAX_PHOTO_ENTRY_BYTES as u32;
        patch_sizes(&mut bytes, Some(forged_len), forged_len);
        std::fs::write(&stored_past_eof, &bytes).unwrap();
        assert!(matches!(
            index_archive(&stored_past_eof),
            Err(ArchiveError::Corrupt)
        ));
        assert!(matches!(
            read_entry_bytes(&stored_past_eof, "giant.jpg", MAX_PHOTO_ENTRY_BYTES, None),
            Err(ArchiveError::Corrupt)
        ));

        // 3. Forged Deflated entry whose compressed_size fits within the file and passes the
        //    100:1 ratio check, but whose declared uncompressed size (4 MiB) exceeds the real
        //    payload (64 KiB). Streaming must stay bounded and fail closed with Corrupt.
        let deflated_forged = dir.join("forged-deflated-size.zip");
        let mut state = 0x1234_5678u32;
        let payload: Vec<u8> = (0..(64 * 1024))
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        write_zip(
            &deflated_forged,
            &[("photo.jpg", &payload, CompressionMethod::Deflated, None)],
        );
        let mut bytes = std::fs::read(&deflated_forged).unwrap();
        patch_sizes(&mut bytes, None, 4 * 1024 * 1024);
        std::fs::write(&deflated_forged, &bytes).unwrap();
        assert!(matches!(
            read_entry_bytes(&deflated_forged, "photo.jpg", MAX_PHOTO_ENTRY_BYTES, None),
            Err(ArchiveError::Corrupt)
        ));
    }
}
