//! Personal metadata lives only in the application Store, never in media files.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use iris_base::rt::CheckedIdCounter;
use serde::{Deserialize, Serialize};

use crate::bounded_json::{self, BoundedJsonError};
use crate::media_uri::{MediaUri, has_malformed_percent_escape, starts_with_known_scheme};
use crate::player::Chapter;

pub(super) const BYTE_LIMIT: usize = 16 << 20;
const MEDIA_LIMIT: usize = 4096;
const MARKER_LIMIT: usize = 10_000;

static NEXT_REVISION: CheckedIdCounter = CheckedIdCounter::new(1);

pub(super) fn next_revision() -> Result<u64, AnnotationError> {
    NEXT_REVISION.next().ok_or(AnnotationError::QuotaExceeded)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotationError {
    InvalidArgument,
    Denied,
    QuotaExceeded,
    Backpressure,
    RangeInvalid,
    Conflict,
    Cancelled,
    Io,
}

impl std::fmt::Display for AnnotationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidArgument => f.write_str("invalid annotation argument"),
            Self::Denied => f.write_str("annotation identity denied"),
            Self::QuotaExceeded => f.write_str("annotation quota exceeded"),
            Self::Backpressure => f.write_str("annotation store busy"),
            Self::RangeInvalid => f.write_str("annotation range invalid"),
            Self::Conflict => f.write_str("the photo mark has changed"),
            Self::Cancelled => f.write_str("annotation operation cancelled"),
            Self::Io => f.write_str("annotation I/O error"),
        }
    }
}

impl std::error::Error for AnnotationError {}

impl From<BoundedJsonError> for AnnotationError {
    fn from(value: BoundedJsonError) -> Self {
        match value {
            BoundedJsonError::QuotaExceeded => Self::QuotaExceeded,
            BoundedJsonError::Invalid => Self::InvalidArgument,
        }
    }
}

/// Serializes `u64` as a canonical decimal JSON string matching on-disk format.
mod decimal_u64 {
    use serde::{Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        let mut buf = [0u8; 20];
        let mut n = *value;
        let mut pos = buf.len();
        loop {
            pos -= 1;
            buf[pos] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        let text = std::str::from_utf8(&buf[pos..]).expect("ASCII decimal digits");
        serializer.serialize_str(text)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        struct Visitor;
        impl de::Visitor<'_> for Visitor {
            type Value = u64;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("canonical unsigned decimal string")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<u64, E> {
                if value.is_empty()
                    || !value.bytes().all(|b| b.is_ascii_digit())
                    || (value.len() > 1 && value.starts_with('0'))
                {
                    return Err(E::custom("non-canonical integer string"));
                }
                value
                    .parse::<u64>()
                    .map_err(|_| E::custom("integer out of range"))
            }
        }
        deserializer.deserialize_str(Visitor)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorLabel {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Gray,
}

impl ColorLabel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Gray => "gray",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeMarker {
    pub id: String,
    #[serde(with = "decimal_u64")]
    pub position_ms: u64,
    pub label: String,
    pub color: Option<ColorLabel>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnnotationEdit {
    Rating { rating: u8 },
    Color { color: Option<ColorLabel> },
    Rejected { rejected: bool },
    Photo(PhotoMarkChange),
    UpsertMarker { marker: TimeMarker },
    RemoveMarker { id: String },
}

/// A single field, observed in the UI and checked again under annotations.lock.
/// Undo never restores a stale copy of unrelated labels or time markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhotoMarkChange {
    Rating {
        before: u8,
        after: u8,
    },
    Color {
        before: Option<ColorLabel>,
        after: Option<ColorLabel>,
    },
    Rejected {
        before: bool,
        after: bool,
    },
}

impl PhotoMarkChange {
    pub fn reversed(self) -> Self {
        match self {
            Self::Rating { before, after } => Self::Rating {
                before: after,
                after: before,
            },
            Self::Color { before, after } => Self::Color {
                before: after,
                after: before,
            },
            Self::Rejected { before, after } => Self::Rejected {
                before: after,
                after: before,
            },
        }
    }

    pub fn matches_before(self, value: Option<&Annotations>) -> bool {
        match self {
            Self::Rating { before, .. } => value.map_or(0, |v| v.rating) == before,
            Self::Color { before, .. } => value.and_then(|v| v.color) == before,
            Self::Rejected { before, .. } => value.is_some_and(|v| v.rejected) == before,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnotationPage {
    pub index: u32,
    pub rating: u8,
    pub color: Option<ColorLabel>,
    pub markers: Vec<TimeMarker>,
    pub next_marker: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Annotations {
    #[serde(default)]
    pub rating: u8,
    pub color: Option<ColorLabel>,
    /// Host-only culling flag.
    #[serde(default)]
    pub rejected: bool,
    #[serde(default)]
    pub markers: BTreeMap<String, TimeMarker>,
}

fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn validate_label(value: &str) -> Result<(), AnnotationError> {
    if value.len() > 256 {
        return Err(AnnotationError::QuotaExceeded);
    }
    if value
        .chars()
        .any(|c| (c.is_control() && c != '\n' && c != '\t') || crate::text::is_bidi_format(c))
    {
        return Err(AnnotationError::InvalidArgument);
    }
    Ok(())
}

pub(crate) fn validate_edit(edit: &AnnotationEdit) -> Result<(), AnnotationError> {
    match edit {
        AnnotationEdit::Rating { rating } if *rating > 5 => Err(AnnotationError::InvalidArgument),
        AnnotationEdit::Photo(PhotoMarkChange::Rating { before, after })
            if *before > 5 || *after > 5 =>
        {
            Err(AnnotationError::InvalidArgument)
        }
        AnnotationEdit::UpsertMarker { marker } => {
            if !is_valid_id(&marker.id) {
                return Err(AnnotationError::InvalidArgument);
            }
            validate_label(&marker.label)
        }
        AnnotationEdit::RemoveMarker { id } => {
            if !is_valid_id(id) {
                return Err(AnnotationError::InvalidArgument);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

impl Annotations {
    pub(super) fn edit(&mut self, edit: &AnnotationEdit) -> Result<(), AnnotationError> {
        validate_edit(edit)?;
        match edit {
            AnnotationEdit::Rating { rating } => self.rating = *rating,
            AnnotationEdit::Color { color } => self.color = *color,
            AnnotationEdit::Rejected { rejected } => self.rejected = *rejected,
            AnnotationEdit::Photo(change) => {
                if !change.matches_before(Some(self)) {
                    return Err(AnnotationError::Conflict);
                }
                match change {
                    PhotoMarkChange::Rating { after, .. } => self.rating = *after,
                    PhotoMarkChange::Color { after, .. } => self.color = *after,
                    PhotoMarkChange::Rejected { after, .. } => self.rejected = *after,
                }
            }
            AnnotationEdit::UpsertMarker { marker } => {
                if self.markers.len() >= 1000 && !self.markers.contains_key(&marker.id) {
                    return Err(AnnotationError::QuotaExceeded);
                }
                self.markers.insert(marker.id.clone(), marker.clone());
            }
            AnnotationEdit::RemoveMarker { id } => {
                self.markers.remove(id);
            }
        }
        Ok(())
    }
    pub(super) fn empty(&self) -> bool {
        !self.rejected && self.rating == 0 && self.color.is_none() && self.markers.is_empty()
    }
}

mod background;
pub use background::{AnnotationSnapshot, AnnotationTarget};

type Records = BTreeMap<String, Annotations>;

#[derive(Default)]
pub(super) struct AnnotationStore {
    records: Arc<Records>,
    pub(super) loaded: bool,
    /// A failed disk refresh keeps the last accepted records for display, but
    /// blocks annotation reads that could classify missing data as unrated and
    /// all new writes until a valid snapshot is observed.
    pub(super) write_guard: crate::write_guard::WriteGuard,
    pub(super) revision: u64,
    lease: Option<Arc<dyn Any + Send + Sync>>,
}

impl std::fmt::Debug for AnnotationStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnnotationStore")
            .field("records", &self.records.len())
            .field("loaded", &self.loaded)
            .field("write_blocked", &self.write_guard.is_blocked())
            .finish()
    }
}

impl AnnotationStore {
    pub fn load(directory: &Path) -> Self {
        let mut store = Self::default();
        store.refresh(directory);
        store
    }

    pub(super) fn is_write_blocked(&self) -> bool {
        self.write_guard.is_blocked()
    }

    pub(super) fn refresh(&mut self, directory: &Path) {
        // A delayed background read must not roll back a newer disk refresh.
        // Reserve before checking for the first writer, which creates the lock.
        let Ok(revision) = next_revision() else {
            return;
        };
        // An active writer may already have its revision but not yet published.
        // Keep the accepted view without waiting or creating files on a read.
        let _guard = match crate::fs_util::open_regular_file(&directory.join("annotations.lock")) {
            Ok(Some(file)) if file.try_lock_shared().is_ok() => Some(file),
            Ok(None) => None,
            Err(_) => {
                self.write_guard.mark_load_error();
                self.revision = revision;
                return;
            }
            _ => return,
        };
        self.read_snapshot(directory, revision);
    }

    pub(super) fn refresh_after_import(&mut self, directory: &Path) {
        // Allocate inside the importer's write lock to fence every earlier
        // transaction, including snapshots still queued for UI delivery.
        if let Ok(revision) = next_revision() {
            self.read_snapshot(directory, revision);
        }
    }

    fn read_snapshot(&mut self, directory: &Path, revision: u64) {
        let records = match read(&directory.join("annotations.json")) {
            Ok((records, _)) => records,
            Err(_) => {
                // Keep the last accepted snapshot when a refresh cannot read
                // the new file. Replacing `self` before parsing would silently
                // discard usable in-memory annotations and contradict the
                // fail-closed persistence contract. The snapshot remains useful
                // for display, while all annotation-dependent operations are
                // disabled until a valid disk snapshot is seen again.
                // Fence delayed snapshots from before this failed read.
                self.write_guard.mark_load_error();
                self.revision = revision;
                log::warn!(
                    "could not load personal annotations; existing data will not be replaced and writes are blocked"
                );
                return;
            }
        };
        self.records = Arc::new(records);
        self.loaded = true;
        self.write_guard.clear();
        self.revision = revision;
        self.lease = None;
    }

    /// Blocks annotation reads and writes after a background transaction cannot
    /// read the canonical file. Advance the revision so a delayed snapshot
    /// from before the failure cannot silently clear the fail-closed state.
    pub(super) fn block_writes(&mut self) {
        self.write_guard.mark_load_error();
        if let Ok(revision) = next_revision() {
            self.revision = revision;
        }
    }

    pub fn get(&self, uri: &MediaUri) -> Option<&Annotations> {
        uri.with_uri_str(|k| self.records.get(k))
    }
}

pub(super) fn validate_persisted_bytes(bytes: &[u8]) -> Result<(), String> {
    let value: Records = bounded_json::decode(bytes, BYTE_LIMIT).map_err(|e| e.to_string())?;
    validate(&value).map_err(|e| e.to_string())
}

pub(super) fn read(
    path: &Path,
) -> Result<(Records, Option<crate::fs_util::FileStamp>), AnnotationError> {
    let Some((bytes, original)) = crate::fs_util::read_stamped_file_bounded(path, BYTE_LIMIT)
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::InvalidData {
                AnnotationError::QuotaExceeded
            } else {
                AnnotationError::Io
            }
        })?
    else {
        return Ok((BTreeMap::new(), None));
    };
    // All annotation structs derive `#[serde(deny_unknown_fields)]` and hold no floats,
    // so 2-pass `bounded_json::decode` enforces size, depth, duplicate keys, and exact schema.
    let value: Records = bounded_json::decode(&bytes, BYTE_LIMIT)?;
    validate(&value)?;
    Ok((value, Some(original)))
}

pub(super) fn validate(records: &Records) -> Result<(), AnnotationError> {
    if records.len() > MEDIA_LIMIT
        || records.values().map(|v| v.markers.len()).sum::<usize>() > MARKER_LIMIT
    {
        return Err(AnnotationError::QuotaExceeded);
    }
    for (key, value) in records {
        let parsed = MediaUri::parse(key);
        if key.len() > 8192
            || (has_malformed_percent_escape(key) && starts_with_known_scheme(key))
            || parsed.is_archive()
            || !parsed.may_share_identity()
            || parsed.with_uri_str(|canonical| canonical != key)
            || value.rating > 5
            || value.markers.len() > 1000
        {
            return Err(AnnotationError::InvalidArgument);
        }
        for (id, marker) in &value.markers {
            if id != &marker.id {
                return Err(AnnotationError::InvalidArgument);
            }
            validate_edit(&AnnotationEdit::UpsertMarker {
                marker: marker.clone(),
            })?;
        }
    }
    Ok(())
}

fn format_marker_timestamp_ms(position_ms: u64) -> String {
    let total_secs = position_ms / 1000;
    let millis = position_ms % 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs / 60) % 60;
    let secs = total_secs % 60;
    if hours > 0 {
        if millis > 0 {
            format!("{hours}:{mins:02}:{secs:02}.{millis:03}")
        } else {
            format!("{hours}:{mins:02}:{secs:02}")
        }
    } else if millis > 0 {
        format!("{mins:02}:{secs:02}.{millis:03}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

fn sanitize_single_line_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.chars() {
        if crate::text::is_disallowed_multiline_char(ch) {
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

fn escape_ffmetadata(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                continue;
            }
            out.push_str("\\\n");
            continue;
        }
        if (ch.is_control() && !matches!(ch, '\n' | '\t')) || crate::text::is_bidi_format(ch) {
            continue;
        }
        if matches!(ch, '=' | ';' | '#' | '\\' | '\n') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Formats `markers` and `chapters` into a clean, chronologically ordered Markdown document.
pub fn format_markers_markdown(
    title: &str,
    markers: &[TimeMarker],
    chapters: &[Chapter],
) -> String {
    let heading = sanitize_single_line_text(title);
    let heading = if heading.is_empty() {
        "Media Markers"
    } else {
        heading.as_str()
    };

    let mut out = String::new();
    let _ = writeln!(out, "# {heading}");

    let mut sorted_markers: Vec<&TimeMarker> = markers.iter().collect();
    sorted_markers.sort_by(|a, b| a.position_ms.cmp(&b.position_ms).then(a.id.cmp(&b.id)));
    if !sorted_markers.is_empty() {
        out.push_str("\n## Markers\n");
        for marker in sorted_markers {
            let ts = format_marker_timestamp_ms(marker.position_ms);
            let label = sanitize_single_line_text(&marker.label);
            let label = if label.is_empty() {
                "Marker"
            } else {
                label.as_str()
            };
            if let Some(color) = marker.color {
                let _ = writeln!(out, "- `{ts}` [{}] {label}", color.as_str());
            } else {
                let _ = writeln!(out, "- `{ts}` {label}");
            }
        }
    }

    let mut sorted_chapters: Vec<(u64, String)> = chapters
        .iter()
        .enumerate()
        .filter_map(|(ix, ch)| {
            if !ch.time.is_finite() || ch.time < 0.0 {
                return None;
            }
            let ms = (ch.time * 1000.0).round() as u64;
            let name = sanitize_single_line_text(&ch.title);
            let name = if name.is_empty() {
                format!("Chapter {}", ix + 1)
            } else {
                name
            };
            Some((ms, name))
        })
        .collect();
    sorted_chapters.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    if !sorted_chapters.is_empty() {
        out.push_str("\n## Chapters\n");
        for (ms, name) in sorted_chapters {
            let ts = format_marker_timestamp_ms(ms);
            let _ = writeln!(out, "- `{ts}` {name}");
        }
    }

    out
}

/// Formats `markers` and `chapters` into an FFmpeg `;FFMETADATA1` chapter document with
/// spec-compliant escaping of `=`, `;`, `#`, `\`, and newlines.
pub fn format_markers_ffmetadata(markers: &[TimeMarker], chapters: &[Chapter]) -> String {
    let mut points: Vec<(u64, u8, String)> = Vec::with_capacity(markers.len() + chapters.len());
    for marker in markers {
        let label = if marker.label.trim().is_empty() {
            format_marker_timestamp_ms(marker.position_ms)
        } else {
            marker.label.clone()
        };
        points.push((marker.position_ms, 0, label));
    }
    for (ix, ch) in chapters.iter().enumerate() {
        if !ch.time.is_finite() || ch.time < 0.0 {
            continue;
        }
        let ms = (ch.time * 1000.0).round() as u64;
        let title = if ch.title.trim().is_empty() {
            format!("Chapter {}", ix + 1)
        } else {
            ch.title.clone()
        };
        points.push((ms, 1, title));
    }
    points.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));

    let mut out = String::from(";FFMETADATA1\n");
    for (ix, (start_ms, _, title)) in points.iter().enumerate() {
        let end_ms = points
            .get(ix + 1)
            .map_or(*start_ms, |(next_start, _, _)| (*next_start).max(*start_ms));
        let escaped = escape_ffmetadata(title);
        let _ = writeln!(
            out,
            "\n[CHAPTER]\nTIMEBASE=1/1000\nSTART={start_ms}\nEND={end_ms}\ntitle={escaped}"
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        AnnotationEdit, AnnotationError, AnnotationStore, AnnotationTarget, ColorLabel, TimeMarker,
        format_markers_ffmetadata, format_markers_markdown, read,
    };
    use crate::fs_util;
    use crate::media_uri::MediaUri;
    use crate::player::Chapter;
    use crate::test_util::TestDir;
    use std::any::Any;
    use std::sync::Arc;

    fn noop_reserve(_: &str, _: u64) -> Result<Arc<dyn Any + Send + Sync>, AnnotationError> {
        Ok(Arc::new(()))
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_annotations_file_is_rejected_without_following_target() {
        let dir = TestDir::new("annotations-symlink");
        let target = dir.path().join("target.json");
        let path = dir.path().join("annotations.json");
        std::fs::write(&target, b"{}").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();

        let store = AnnotationStore::load(dir.path());
        assert!(store.is_write_blocked());
        assert_eq!(std::fs::read(&target).unwrap(), b"{}");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_annotations_lock_blocks_refresh_without_following_target() {
        let dir = TestDir::new("annotations-lock-symlink");
        let target = dir.path().join("target.lock");
        let path = dir.path().join("annotations.lock");
        std::fs::write(&target, b"untouched").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();

        let store = AnnotationStore::load(dir.path());
        assert!(store.is_write_blocked());
        assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
    }

    #[test]
    fn literal_percent_in_a_relative_photo_path_round_trips() {
        let dir = TestDir::new("annotations-percent-path");
        let uri = MediaUri::parse("100%.jpg");
        AnnotationTarget::new(dir.path().to_path_buf())
            .transact(
                Some((
                    std::slice::from_ref(&uri),
                    &AnnotationEdit::Rating { rating: 4 },
                )),
                "test",
                noop_reserve,
                || Ok(()),
            )
            .unwrap();
        let store = AnnotationStore::load(dir.path());
        assert_eq!(store.get(&uri).map(|row| row.rating), Some(4));
    }

    #[test]
    fn refresh_corrupt_file_keeps_last_accepted_snapshot() {
        let dir = TestDir::new("annotations-refresh-corrupt");
        let source = dir.path().join("video.mp4");
        std::fs::write(&source, b"source bytes").unwrap();
        let uri = MediaUri::from(source);
        let uris = [uri.clone()];
        let target = AnnotationTarget::new(dir.path().to_path_buf());
        target
            .transact(
                Some((&uris, &AnnotationEdit::Rating { rating: 4 })),
                "test",
                noop_reserve,
                || Ok(()),
            )
            .unwrap();

        let mut store = AnnotationStore::load(dir.path());
        let revision = store.revision;
        assert_eq!(store.get(&uri).map(|value| value.rating), Some(4));
        let path = dir.path().join("annotations.json");
        let original = std::fs::read(&path).unwrap();

        // A newer transaction can be queued for this window while its refresh
        // is in flight. It must not be accepted after a corrupt read fences the
        // disk revision.
        let newer = target
            .transact(
                Some((&uris, &AnnotationEdit::Rating { rating: 5 })),
                "test",
                noop_reserve,
                || Ok(()),
            )
            .unwrap();
        let valid = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"broken").unwrap();
        store.refresh(dir.path());
        assert!(store.revision > revision);
        assert!(store.loaded);
        assert!(store.is_write_blocked());
        assert_eq!(store.get(&uri).map(|value| value.rating), Some(4));
        assert!(!store.accept(newer));
        assert!(store.is_write_blocked());
        assert_eq!(store.get(&uri).map(|value| value.rating), Some(4));

        // Resuming operations is visible even when the repaired file contains
        // the exact same records as the last snapshot shown in this window.
        std::fs::write(&path, original).unwrap();
        let reload = || {
            target
                .transact(None, "test", noop_reserve, || Ok(()))
                .unwrap()
        };
        assert!(store.accept(reload()));
        assert!(!store.is_write_blocked());
        assert!(!store.accept(reload()));

        std::fs::write(&path, valid).unwrap();
        store.refresh(dir.path());
        assert!(!store.is_write_blocked());
        assert_eq!(store.get(&uri).map(|value| value.rating), Some(5));
    }

    #[test]
    fn annotations_merge_via_transact_reject_corrupt_and_never_write_media() {
        let dir = TestDir::new("annotations");
        let source = dir.path().join("video.mp4");
        std::fs::write(&source, b"source bytes").unwrap();
        let uri = MediaUri::from(source.clone());
        let uris = [uri.clone()];
        let target = AnnotationTarget::new(dir.path().to_path_buf());

        let snap1 = target
            .transact(
                Some((&uris, &AnnotationEdit::Rating { rating: 4 })),
                "a",
                noop_reserve,
                || Ok(()),
            )
            .unwrap();
        let snap2 = target
            .transact(
                Some((
                    &uris,
                    &AnnotationEdit::UpsertMarker {
                        marker: TimeMarker {
                            id: "note".into(),
                            position_ms: 1250,
                            label: "Review".into(),
                            color: Some(ColorLabel::Blue),
                        },
                    },
                )),
                "b",
                noop_reserve,
                || Ok(()),
            )
            .unwrap();
        let snap3 = target
            .transact(
                Some((
                    &uris,
                    &AnnotationEdit::Color {
                        color: Some(ColorLabel::Green),
                    },
                )),
                "a",
                noop_reserve,
                || Ok(()),
            )
            .unwrap();

        let mut store = AnnotationStore::load(dir.path());
        store.accept(snap3);
        store.accept(snap1);
        store.accept(snap2);
        let value = store.get(&uri).unwrap();
        assert_eq!(value.rating, 4);
        assert_eq!(value.color, Some(ColorLabel::Green));
        assert_eq!(value.markers["note"].position_ms, 1250);
        assert_eq!(std::fs::read(&source).unwrap(), b"source bytes");

        // File lock contention fails with Backpressure.
        let lock = fs_util::lock_file(&dir.path().join("annotations.lock")).unwrap();
        let accepted = store.revision;
        store.refresh(dir.path());
        assert_eq!(store.revision, accepted);
        assert_eq!(store.get(&uri).unwrap().rating, 4);
        assert!(matches!(
            target.transact(
                Some((&uris, &AnnotationEdit::Rating { rating: 5 })),
                "a",
                noop_reserve,
                || Ok(()),
            ),
            Err(AnnotationError::Backpressure)
        ));
        drop(lock);

        // Corrupt JSON is rejected without replacing on-disk contents.
        let json_path = dir.path().join("annotations.json");
        std::fs::write(&json_path, b"broken").unwrap();
        assert!(!AnnotationStore::load(dir.path()).loaded);
        assert!(
            target
                .transact(
                    Some((&uris, &AnnotationEdit::Rating { rating: 1 })),
                    "a",
                    noop_reserve,
                    || Ok(()),
                )
                .is_err()
        );
        assert_eq!(std::fs::read(&json_path).unwrap(), b"broken");

        // Unknown fields and duplicate keys remain rejected under 2-pass `bounded_json::decode`.
        let key = uri.to_uri_string();
        let invalid =
            serde_json::json!({ &key: { "rating": 3, "color": null, "rejected": "yes" } })
                .to_string();
        std::fs::write(&json_path, &invalid).unwrap();
        assert!(matches!(
            target.transact(
                Some((&uris, &AnnotationEdit::Rejected { rejected: true })),
                "a",
                noop_reserve,
                || Ok(()),
            ),
            Err(AnnotationError::Io)
        ));
        assert_eq!(std::fs::read_to_string(&json_path).unwrap(), invalid);

        std::fs::write(
            &json_path,
            serde_json::json!({ &key: { "rating": 3, "color": null, "unknown": 1 } }).to_string(),
        )
        .unwrap();
        assert_eq!(read(&json_path), Err(AnnotationError::InvalidArgument));

        std::fs::write(
            &json_path,
            format!(r#"{{"{key}":{{"rating":1,"rating":2,"color":null}}}}"#),
        )
        .unwrap();
        assert_eq!(read(&json_path), Err(AnnotationError::InvalidArgument));

        // Non-canonical MediaUri keys and malformed percent-escapes must fail closed.
        for bad_key in [
            "FILE:///movies/non_canonical_scheme.mp4",
            "file://localhost/movies/non_canonical_host.mp4",
            "https://example.com/trailing_space.mp4 ",
            "iris-plugin://vendor.plug/src/bad%ZZescape",
            "iris-local:broken%2",
        ] {
            let payload =
                serde_json::json!({ bad_key: { "rating": 2, "color": null } }).to_string();
            std::fs::write(&json_path, &payload).unwrap();
            assert_eq!(
                read(&json_path),
                Err(AnnotationError::InvalidArgument),
                "expected fail-closed rejection for {bad_key}"
            );
            assert!(!AnnotationStore::load(dir.path()).loaded);
            assert_eq!(std::fs::read_to_string(&json_path).unwrap(), payload);
        }
    }

    #[test]
    fn formats_markers_and_chapters_as_markdown_in_chronological_order() {
        let markers = vec![
            TimeMarker {
                id: "m2".into(),
                position_ms: 90_000,
                label: "Key\nScene".into(),
                color: None,
            },
            TimeMarker {
                id: "m1".into(),
                position_ms: 1_250,
                label: "Opening Cut".into(),
                color: Some(ColorLabel::Blue),
            },
            TimeMarker {
                id: "m3".into(),
                position_ms: 3_661_050,
                label: "".into(),
                color: Some(ColorLabel::Red),
            },
        ];
        let chapters = vec![
            Chapter {
                title: "Act 2".into(),
                time: 120.0,
            },
            Chapter {
                title: "Invalid".into(),
                time: f64::NAN,
            },
            Chapter {
                title: "Intro".into(),
                time: 0.0,
            },
        ];

        let md = format_markers_markdown("Episode 01\nDirector's Cut", &markers, &chapters);
        let expected = concat!(
            "# Episode 01 Director's Cut\n",
            "\n## Markers\n",
            "- `00:01.250` [blue] Opening Cut\n",
            "- `01:30` Key Scene\n",
            "- `1:01:01.050` [red] Marker\n",
            "\n## Chapters\n",
            "- `00:00` Intro\n",
            "- `02:00` Act 2\n",
        );
        assert_eq!(md, expected);
    }

    #[test]
    fn formats_ffmetadata_with_spec_escaping_and_monotonic_chapter_bounds() {
        assert_eq!(format_markers_ffmetadata(&[], &[]), ";FFMETADATA1\n");

        let markers = vec![TimeMarker {
            id: "esc".into(),
            position_ms: 12_500,
            label: "a=b;c#d\\e\r\nline2".into(),
            color: Some(ColorLabel::Green),
        }];
        let chapters = vec![
            Chapter {
                title: "Opening".into(),
                time: 0.0,
            },
            Chapter {
                title: "Finale=End".into(),
                time: 60.0,
            },
        ];

        let meta = format_markers_ffmetadata(&markers, &chapters);
        let expected = concat!(
            ";FFMETADATA1\n",
            "\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=12500\ntitle=Opening\n",
            "\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=12500\nEND=60000\ntitle=a\\=b\\;c\\#d\\\\e\\\nline2\n",
            "\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=60000\nEND=60000\ntitle=Finale\\=End\n",
        );
        assert_eq!(meta, expected);
    }
}
