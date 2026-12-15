//! Unified URI-keyed personal records and recent media list (`records.tsv`, `recent.tsv`).
//! Stored in the application data directory, never beside media files.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::fs_util;
use crate::media_uri::MediaUri;
use iris_base::rt::CancelToken;
mod annotations;
mod folder_skip;
mod queue;
mod recent;
mod tsv;
pub use annotations::{
    AnnotationEdit, AnnotationError, AnnotationPage, AnnotationSnapshot, AnnotationTarget,
    Annotations, ColorLabel, PhotoMarkChange, TimeMarker, format_markers_ffmetadata,
    format_markers_markdown,
};
pub use folder_skip::FolderSkip;
pub use queue::{MAX_QUEUE_BYTES, MAX_QUEUE_ITEMS, QueueStore, QueueStoreError};
use recent::read_recent;
use tsv::{
    RowStatus, TsvReadOutcome, canonical_hex_matches, decode_any_media_uri, push_hex, read_tsv,
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Record {
    pub favorite: bool,
    pub position: f64,
    pub duration: f64,
}

/// Lock wait for the final save on shutdown. A background flush holds `records.lock`
/// across an fsync, which often outlasts `fs_util::lock_file`'s 20ms; the wait only
/// happens under contention.
const SHUTDOWN_LOCK_TIMEOUT: Duration = Duration::from_secs(1);

const MAX_RECORDS: usize = 4096;
const MAX_RECORD_KEY: usize = 128 * 1024;
const MAX_RECORD_BYTES: usize = 16 * 1024 * 1024;
// Two fixed-point f64 fields (up to 313 bytes each), flag and separators.
const MAX_RECORD_FIELDS: usize = 640;
const MAX_EXTRA_COLUMNS_BYTES: usize = 4096;

type Records = BTreeMap<String, Record>;
type ExtraColumns = BTreeMap<String, String>;

fn valid_extra_tail(tail: &str) -> bool {
    tail.len() <= MAX_EXTRA_COLUMNS_BYTES && !tail.chars().any(|c| c.is_control() && c != '\t')
}

#[derive(Clone, Debug, Default)]
struct RecordEdit {
    favorite: Option<bool>,
    progress_before: Option<Option<(f64, f64)>>,
    progress: Option<(f64, f64)>,
}

pub struct ProgressFlush {
    dir: PathBuf,
    edits: BTreeMap<String, RecordEdit>,
    cancel: CancelToken,
}

impl ProgressFlush {
    pub fn run(self) -> Option<BTreeMap<String, (f64, f64)>> {
        if self.cancel.is_cancelled() {
            return None;
        }
        let _lock = fs_util::lock_file(&self.dir.join("records.lock")).ok()?;
        if self.cancel.is_cancelled() {
            return None;
        }
        let path = self.dir.join("records.tsv");
        let mut records = Records::new();
        let mut extras = ExtraColumns::new();
        let outcome = Store::read_records(&path, &mut records, &mut extras).ok()?;
        if outcome.corrupt {
            log::warn!("refusing to overwrite corrupt records.tsv during background flush");
            return None;
        }
        let mut changed = outcome.needs_rewrite;
        let mut applied = BTreeMap::new();
        for (key, edit) in &self.edits {
            let Some((position, duration)) = edit.progress else {
                continue;
            };
            let old = records.get(key).copied();
            let mut record = old.unwrap_or_default();
            if edit.matches_progress(old) {
                record.position = position;
                record.duration = duration;
                applied.insert(key.clone(), (position, duration));
            }
            if record == Record::default() {
                changed |= records.remove(key).is_some();
            } else if old != Some(record) {
                records.insert(key.clone(), record);
                changed = true;
            }
        }
        changed |= prune_records(&mut records, &self.edits);
        if changed {
            // Cancelled while holding the lock: the store keeps these edits for its next
            // save, so skip the write and release the lock sooner.
            if self.cancel.is_cancelled() {
                return None;
            }
            Store::write_records(&path, &records, &extras).ok()?;
        }
        Some(applied)
    }
}

impl RecordEdit {
    fn remember_progress(&mut self, before: Option<(f64, f64)>, after: (f64, f64)) {
        if self.progress.is_none() {
            self.progress_before = Some(before);
        }
        self.progress = Some(after);
    }

    fn matches_progress(&self, old: Option<Record>) -> bool {
        // TSV rounds to milliseconds. A conflicting on-disk edit, including a
        // reset by another window while this save was pending, takes precedence.
        match self.progress_before {
            None => true,
            Some(None) => old.is_none_or(|record| {
                record.position.abs() <= 0.000_501 && record.duration.abs() <= 0.000_501
            }),
            Some(Some((pos, dur))) => old.is_some_and(|record| {
                (record.position - pos).abs() <= 0.000_501
                    && (record.duration - dur).abs() <= 0.000_501
            }),
        }
    }
}

#[derive(Default, Debug)]
pub struct Store {
    suppress_playback_progress: bool,
    annotations: annotations::AnnotationStore,
    records: BTreeMap<String, Record>,
    /// O(1) lookup mirror of `records` for zero-alloc `is_favorite` / `progress_ratio` / `resume`.
    fast_records: HashMap<String, Record>,
    recent: Vec<MediaUri>,
    recent_titles: BTreeMap<String, String>,
    edits: BTreeMap<String, RecordEdit>,
    in_flight: BTreeMap<String, (f64, f64)>,
    in_flight_abort: Option<CancelToken>,
    recent_pushes: Vec<(MediaUri, Option<String>)>,
    recent_removals: HashSet<MediaUri>,
    recent_title_updates: BTreeMap<String, String>,
    refresh_records: bool,
    refresh_recent: bool,
    records_write_blocked: bool,
    recent_write_blocked: bool,
    backing_dir: Option<PathBuf>,
}

impl Store {
    pub fn load() -> Self {
        match fs_util::data_dir() {
            Some(dir) => Self::load_from_dir(&dir),
            None => Self::default(),
        }
    }

    pub fn load_from_dir(dir: &Path) -> Self {
        let mut store = Self {
            annotations: annotations::AnnotationStore::load(dir),
            backing_dir: Some(dir.to_path_buf()),
            refresh_records: true,
            refresh_recent: true,
            ..Self::default()
        };
        match fs_util::lock_file(&dir.join("records.lock")) {
            Ok(_lock) => store.sync(dir),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                // Each canonical file is atomically replaced. Read the last complete
                // snapshots now, and defer writes until we own the lock.
                let mut ignored_extras = ExtraColumns::new();
                match Self::read_records(
                    &dir.join("records.tsv"),
                    &mut store.records,
                    &mut ignored_extras,
                ) {
                    Ok(outcome) => {
                        if outcome.corrupt {
                            store.records_write_blocked = true;
                        }
                    }
                    Err(e) => {
                        store.records_write_blocked = true;
                        log::error!("reading records during lock contention: {e}");
                    }
                }
                store.rebuild_fast_records();
                let mut ignored_recent_extras = ExtraColumns::new();
                match read_recent(
                    &dir.join("recent.tsv"),
                    &mut store.recent,
                    &mut store.recent_titles,
                    &mut ignored_recent_extras,
                ) {
                    Ok(outcome) => {
                        if outcome.corrupt {
                            store.recent_write_blocked = true;
                        }
                    }
                    Err(e) => {
                        store.recent_write_blocked = true;
                        log::error!("reading recent list during lock contention: {e}");
                    }
                }
            }
            Err(e) => log::error!("locking media store failed: {e}"),
        }
        store
    }

    fn target_dir(&self) -> Option<PathBuf> {
        self.backing_dir.clone().or_else(fs_util::data_dir)
    }

    pub fn records(&self) -> &BTreeMap<String, Record> {
        &self.records
    }
    pub fn is_records_write_blocked(&self) -> bool {
        self.records_write_blocked
    }
    pub fn is_recent_write_blocked(&self) -> bool {
        self.recent_write_blocked
    }
    pub fn annotations(&self, uri: &MediaUri) -> Option<&Annotations> {
        self.annotations.get(uri)
    }
    /// Failed reads cannot be interpreted as an album full of unrated photos.
    pub fn annotations_available(&self) -> bool {
        self.annotations.loaded
    }
    pub fn annotation_target(&self) -> Result<AnnotationTarget, AnnotationError> {
        Ok(AnnotationTarget::new(
            self.target_dir().ok_or(AnnotationError::Io)?,
        ))
    }
    pub fn apply_annotation_snapshot(
        &mut self,
        snapshot: AnnotationSnapshot,
    ) -> Result<bool, AnnotationError> {
        if self.target_dir().as_ref() != Some(&snapshot.directory) {
            return Err(AnnotationError::Denied);
        }
        Ok(self.annotations.accept(snapshot))
    }

    pub fn favorites(&self) -> Vec<MediaUri> {
        self.records
            .iter()
            .filter(|(_, r)| r.favorite)
            .map(|(k, _)| MediaUri::parse(k))
            .collect()
    }

    fn read_records(
        path: &Path,
        out: &mut Records,
        extras: &mut ExtraColumns,
    ) -> io::Result<TsvReadOutcome> {
        let mut bytes = record_bytes(out);
        read_tsv(path, |line| {
            let mut fields = line.splitn(5, '\t');
            let (Some(raw), Some(favorite @ ("0" | "1")), Some(position), Some(duration), tail) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                return RowStatus::Corrupt;
            };
            let (Some(uri), Ok(position), Ok(duration)) = (
                decode_any_media_uri(raw),
                position.parse::<f64>(),
                duration.parse::<f64>(),
            ) else {
                return RowStatus::Corrupt;
            };
            if !position.is_finite() || !duration.is_finite() || position < 0. || duration < 0. {
                return RowStatus::Corrupt;
            }
            let key = uri.to_uri_string();
            if key.is_empty() || key.len() > MAX_RECORD_KEY {
                return RowStatus::Corrupt;
            }
            if !uri.may_share_identity() {
                return RowStatus::NeedsRewrite;
            }
            let mut needs_rewrite = !canonical_hex_matches(raw, &key);
            if let Some(extra) = tail {
                if valid_extra_tail(extra) {
                    extras.insert(key.clone(), extra.to_owned());
                } else {
                    return RowStatus::Corrupt;
                }
            } else {
                extras.remove(&key);
            }
            let cost = key.len() * 2 + MAX_RECORD_FIELDS;
            if out
                .insert(
                    key,
                    Record {
                        favorite: favorite == "1",
                        position,
                        duration,
                    },
                )
                .is_none()
            {
                bytes += cost;
            }
            if bytes > MAX_RECORD_BYTES * 2 || out.len() > MAX_RECORDS * 2 {
                needs_rewrite |= prune_records(out, &BTreeMap::new());
                bytes = record_bytes(out);
            }
            if needs_rewrite {
                RowStatus::NeedsRewrite
            } else {
                RowStatus::Ok
            }
        })
    }

    fn abort_in_flight_flush(&mut self) {
        if let Some(abort) = self.in_flight_abort.take() {
            abort.cancel();
        }
    }

    pub fn save(&mut self) {
        if let Err(e) = self.save_with_lock(fs_util::lock_file) {
            log::error!("locking media store failed: {e}");
        }
    }

    /// Reloads on-disk records, recent items, and annotations while preserving and
    /// merging any pending local edits under `records.lock` for multi-window sync.
    pub fn refresh_from_disk(&mut self) {
        let Some(dir) = self.target_dir() else {
            return;
        };
        self.refresh_records = true;
        self.refresh_recent = true;
        self.save();
        self.annotations.refresh(&dir);
    }

    /// Unlike `save()`, waits up to 1 second for `records.lock` for the final save before shutdown.
    pub fn save_on_shutdown(&mut self) {
        if let Err(e) =
            self.save_with_lock(|path| fs_util::lock_file_with_timeout(path, SHUTDOWN_LOCK_TIMEOUT))
        {
            if e.kind() == io::ErrorKind::WouldBlock {
                log::error!(
                    "saving media store on shutdown gave up: records.lock still held after {SHUTDOWN_LOCK_TIMEOUT:?}; unsaved changes are lost"
                );
            } else {
                log::error!("locking media store failed: {e}");
            }
        }
    }

    fn save_with_lock(
        &mut self,
        lock: impl FnOnce(&Path) -> io::Result<std::fs::File>,
    ) -> io::Result<()> {
        if !self.is_dirty() {
            return Ok(());
        }
        self.abort_in_flight_flush();
        let Some(dir) = self.target_dir() else {
            return Ok(());
        };
        let _lock = lock(&dir.join("records.lock"))?;
        self.sync(&dir);
        Ok(())
    }

    pub fn prepare_progress_flush(&mut self) -> Option<ProgressFlush> {
        if self.records_write_blocked
            || self.refresh_records
            || self.refresh_recent
            || !self.recent_pushes.is_empty()
            || !self.recent_removals.is_empty()
            || !self.recent_title_updates.is_empty()
            || self.edits.is_empty()
            || self.edits.values().any(|e| e.favorite.is_some())
        {
            return None;
        }
        let dir = self.target_dir()?;
        self.abort_in_flight_flush();
        for (k, e) in &self.edits {
            if let Some(prog) = e.progress {
                self.in_flight.insert(k.clone(), prog);
            }
        }
        let cancel = CancelToken::new();
        self.in_flight_abort = Some(cancel.clone());
        Some(ProgressFlush {
            dir,
            edits: self.edits.clone(),
            cancel,
        })
    }

    pub fn finish_progress_flush(&mut self, applied: Option<BTreeMap<String, (f64, f64)>>) {
        self.in_flight_abort = None;
        let Some(applied) = applied else {
            self.in_flight.clear();
            return;
        };
        for (key, done) in applied {
            self.in_flight.remove(&key);
            let remove = if let Some(edit) = self.edits.get_mut(&key) {
                if edit.favorite.is_none() && edit.progress == Some(done) {
                    true
                } else {
                    edit.progress_before = Some(Some(done));
                    false
                }
            } else {
                false
            };
            if remove {
                self.edits.remove(&key);
            }
        }
    }

    fn sync(&mut self, dir: &Path) {
        if (self.refresh_records || (!self.records_write_blocked && !self.edits.is_empty()))
            && let Err(e) = self.sync_records(dir)
        {
            log::error!("synchronizing records failed: {e}");
        }
        if (self.refresh_recent
            || (!self.recent_write_blocked
                && (!self.recent_pushes.is_empty()
                    || !self.recent_removals.is_empty()
                    || !self.recent_title_updates.is_empty())))
            && let Err(e) = self.sync_recent(dir)
        {
            log::error!("synchronizing recent list failed: {e}");
        }
    }

    pub fn is_dirty(&self) -> bool {
        let records_dirty =
            self.refresh_records || (!self.records_write_blocked && !self.edits.is_empty());
        let recent_dirty = self.refresh_recent
            || (!self.recent_write_blocked
                && (!self.recent_pushes.is_empty()
                    || !self.recent_removals.is_empty()
                    || !self.recent_title_updates.is_empty()));
        records_dirty || recent_dirty
    }

    fn sync_records(&mut self, dir: &Path) -> io::Result<()> {
        if self.records_write_blocked && !self.refresh_records {
            return Ok(());
        }
        let path = dir.join("records.tsv");
        let mut records = Records::new();
        let mut extras = ExtraColumns::new();
        let current_outcome = match Self::read_records(&path, &mut records, &mut extras) {
            Ok(outcome) => outcome,
            Err(e) => {
                if self.refresh_records {
                    self.records_write_blocked = true;
                    self.refresh_records = false;
                }
                return Err(e);
            }
        };
        if current_outcome.corrupt {
            log::warn!(
                "parsing records from {} failed; keeping file intact and blocking writes",
                path.display()
            );
            self.records_write_blocked = true;
            if self.refresh_records {
                self.records = records;
                self.rebuild_fast_records();
                self.refresh_records = false;
            }
            return Ok(());
        }
        self.records_write_blocked = false;
        let mut changed = current_outcome.needs_rewrite;
        for (key, edit) in &self.edits {
            let old = records.get(key).copied();
            let mut record = old.unwrap_or_default();
            if let Some(favorite) = edit.favorite {
                record.favorite = favorite;
            }
            if let Some((position, duration)) = edit.progress
                && (edit.matches_progress(old)
                    || self.in_flight.get(key).is_some_and(|&(pos, dur)| {
                        old.is_some_and(|r| {
                            (r.position - pos).abs() <= 0.000_501
                                && (r.duration - dur).abs() <= 0.000_501
                        })
                    }))
            {
                record.position = position;
                record.duration = duration;
            }
            if record == Record::default() {
                changed |= records.remove(key).is_some();
            } else if old != Some(record) {
                records.insert(key.clone(), record);
                changed = true;
            }
        }
        changed |= prune_records(&mut records, &self.edits);
        if changed {
            Self::write_records(&path, &records, &extras)?;
        }
        self.records = records;
        self.rebuild_fast_records();
        self.edits.clear();
        self.in_flight.clear();
        self.refresh_records = false;
        Ok(())
    }

    fn write_records(path: &Path, records: &Records, extras: &ExtraColumns) -> io::Result<()> {
        let mut text = String::with_capacity(records.len() * 96);
        for (k, r) in records {
            push_hex(k.as_bytes(), &mut text);
            let _ = write!(
                text,
                "\t{}\t{:.3}\t{:.3}",
                u8::from(r.favorite),
                r.position,
                r.duration
            );
            if let Some(tail) = extras.get(k) {
                text.push('\t');
                text.push_str(tail);
            }
            text.push('\n');
        }
        fs_util::atomic_write(path, text)
    }

    fn rebuild_fast_records(&mut self) {
        self.fast_records.clear();
        self.fast_records.reserve(self.records.len());
        for (k, &v) in &self.records {
            self.fast_records.insert(k.clone(), v);
        }
    }

    fn set_record(&mut self, key: String, record: Record) {
        self.fast_records.insert(key.clone(), record);
        self.records.insert(key, record);
    }

    fn remove_record(&mut self, key: &str) -> Option<Record> {
        self.fast_records.remove(key);
        self.records.remove(key)
    }

    #[inline]
    fn record_for(&self, uri: &MediaUri) -> Option<Record> {
        uri.with_uri_str(|key| self.fast_records.get(key).copied())
    }

    pub fn is_favorite(&self, uri: &MediaUri) -> bool {
        self.record_for(uri).is_some_and(|r| r.favorite)
    }

    pub fn toggle_favorite(&mut self, uri: &MediaUri) -> bool {
        if !uri.may_share_identity() {
            return false;
        }
        let key = uri.to_uri_string();
        if key.is_empty() || key.len() > MAX_RECORD_KEY {
            return false;
        }
        let mut r = self.fast_records.get(&key).copied().unwrap_or_default();
        r.favorite = !r.favorite;
        let fav = r.favorite;
        if !fav && r.position <= 0. && r.duration <= 0. {
            self.remove_record(&key);
        } else {
            self.set_record(key.clone(), r);
        }
        self.edits.entry(key).or_default().favorite = Some(fav);
        self.save();
        fav
    }

    pub fn remove_favorite(&mut self, uri: &MediaUri) -> bool {
        let key = uri.to_uri_string();
        if let Some(mut r) = self.fast_records.get(&key).copied()
            && r.favorite
        {
            r.favorite = false;
            if r.position <= 0. && r.duration <= 0. {
                self.remove_record(&key);
            } else {
                self.set_record(key.clone(), r);
            }
            self.edits.entry(key).or_default().favorite = Some(false);
            self.save();
            return true;
        }
        false
    }

    pub fn progress_ratio(&self, uri: &MediaUri) -> Option<f32> {
        let r = self.record_for(uri)?;
        if r.duration > 0. && r.position >= 5. && r.position < r.duration - 5. {
            Some((r.position / r.duration).clamp(0., 1.) as f32)
        } else {
            None
        }
    }

    /// Raw watch progress ratio `(position / duration).clamp(0.0, 1.0)` whenever a record
    /// has `duration > 0` and `position >= 5.0` (including near-end records where
    /// [`Self::progress_ratio`] returns `None` to suppress resume).
    pub fn watched_ratio(&self, uri: &MediaUri) -> Option<f32> {
        let r = self.record_for(uri)?;
        if r.duration.is_finite() && r.duration > 0. && r.position.is_finite() && r.position >= 5. {
            Some((r.position / r.duration).clamp(0., 1.) as f32)
        } else {
            None
        }
    }

    pub fn resume(&self, uri: &MediaUri) -> f64 {
        self.record_for(uri)
            .filter(|r| r.position >= 5. && r.position < r.duration - 5.)
            .map_or(0., |r| r.position)
    }

    pub fn resume_path(&self, path: &Path) -> f64 {
        #[cfg(unix)]
        if let Some(raw) = crate::media_uri::clean_unix_file_uri_path(path)
            && 7 + raw.len() <= 512
        {
            let mut buf = [0u8; 512];
            buf[..7].copy_from_slice(b"file://");
            buf[7..7 + raw.len()].copy_from_slice(raw.as_bytes());
            let key = std::str::from_utf8(&buf[..7 + raw.len()]).expect("ASCII file URI");
            return self
                .fast_records
                .get(key)
                .filter(|r| r.position >= 5. && r.position < r.duration - 5.)
                .map_or(0., |r| r.position);
        }
        self.resume(&MediaUri::from(path))
    }

    /// This window's current media stays private through stop, shutdown and plugin
    /// handoff, until another media open succeeds outside privacy mode.
    pub fn suppress_playback_progress(&mut self, suppress: bool) {
        self.suppress_playback_progress = suppress;
    }

    pub fn playback_progress_suppressed(&self) -> bool {
        self.suppress_playback_progress
    }

    pub fn remember(&mut self, uri: &MediaUri, position: f64, duration: f64, eof: bool) -> bool {
        if self.suppress_playback_progress
            || !uri.may_share_identity()
            || !position.is_finite()
            || !duration.is_finite()
            || duration <= 0.
        {
            return false;
        }
        let key = uri.to_uri_string();
        if key.is_empty() || key.len() > MAX_RECORD_KEY {
            return false;
        }
        let previous = self.fast_records.get(&key).copied();
        let before = previous.map(|r| (r.position, r.duration));
        if eof {
            let Some(r) = previous else { return false };
            if r.favorite && r.position == 0. && r.duration == 0. {
                return false;
            }
            self.abort_in_flight_flush();
            self.edits
                .entry(key.clone())
                .or_default()
                .remember_progress(before, (0., 0.));
            if r.favorite {
                self.set_record(
                    key,
                    Record {
                        position: 0.,
                        duration: 0.,
                        ..r
                    },
                );
            } else {
                self.remove_record(&key);
            }
            return true;
        }
        let next_pos = position.max(0.);
        if let Some(r) = previous {
            if (r.position - next_pos).abs() < 0.25 && (r.duration - duration).abs() < 0.01 {
                return false;
            }
        } else if next_pos < 5. || next_pos >= duration - 5. {
            return false;
        }
        self.edits
            .entry(key.clone())
            .or_default()
            .remember_progress(before, (next_pos, duration));
        self.set_record(
            key,
            Record {
                favorite: previous.is_some_and(|r| r.favorite),
                position: next_pos,
                duration,
            },
        );
        true
    }

    pub fn remember_path(&mut self, path: &Path, position: f64, duration: f64, eof: bool) -> bool {
        self.remember(&MediaUri::from(path), position, duration, eof)
    }

    pub fn reset_progress(&mut self, uri: &MediaUri) -> bool {
        let key = uri.to_uri_string();
        let Some(r) = self.fast_records.get(&key).copied() else {
            return false;
        };
        if r.position <= 0. && r.duration <= 0. {
            return false;
        }
        self.abort_in_flight_flush();
        if r.favorite {
            self.set_record(
                key.clone(),
                Record {
                    position: 0.,
                    duration: 0.,
                    ..r
                },
            );
        } else {
            self.remove_record(&key);
        }
        let edit = self.edits.entry(key).or_default();
        edit.progress = Some((0., 0.));
        edit.progress_before = None;
        self.save();
        true
    }

    /// Commits an explicit progress clear synchronously under `records.lock`.
    /// Fails closed (returning `0`) when write-blocked, locked, or corrupt without
    /// arming any deferred clear flag that could wipe future progress.
    pub fn clear_progress(&mut self) -> usize {
        if self.records_write_blocked {
            log::warn!("refusing to clear progress while records.tsv is write-blocked");
            return 0;
        }
        let Some(dir) = self.target_dir() else {
            self.abort_in_flight_flush();
            let cleared = clear_record_progress(&mut self.records);
            self.rebuild_fast_records();
            self.edits.retain(|_, edit| {
                edit.progress = None;
                edit.progress_before = None;
                edit.favorite.is_some()
            });
            return cleared;
        };
        let _lock = match fs_util::lock_file(&dir.join("records.lock")) {
            Ok(lock) => lock,
            Err(e) => {
                log::warn!("clearing progress skipped: locking records.lock failed ({e})");
                return 0;
            }
        };
        let path = dir.join("records.tsv");
        let mut disk_records = Records::new();
        let mut extras = ExtraColumns::new();
        let outcome = match Self::read_records(&path, &mut disk_records, &mut extras) {
            Ok(outcome) => outcome,
            Err(e) => {
                log::warn!("clearing progress failed reading {}: {e}", path.display());
                return 0;
            }
        };
        if outcome.corrupt {
            log::warn!(
                "parsing records from {} failed during clear_progress; keeping file intact and blocking writes",
                path.display()
            );
            self.records_write_blocked = true;
            return 0;
        }
        let disk_cleared = clear_record_progress(&mut disk_records);
        let mut changed = outcome.needs_rewrite || disk_cleared > 0;
        for (key, edit) in &self.edits {
            if let Some(favorite) = edit.favorite {
                let old = disk_records.get(key).copied();
                let mut record = old.unwrap_or_default();
                record.favorite = favorite;
                if record == Record::default() {
                    changed |= disk_records.remove(key).is_some();
                } else if old != Some(record) {
                    disk_records.insert(key.clone(), record);
                    changed = true;
                }
            }
        }
        changed |= prune_records(&mut disk_records, &self.edits);
        if changed && let Err(e) = Self::write_records(&path, &disk_records, &extras) {
            log::error!("writing records during clear_progress failed: {e}");
            return 0;
        }
        self.abort_in_flight_flush();
        let local_cleared = clear_record_progress(&mut self.records);
        self.records = disk_records;
        self.rebuild_fast_records();
        self.edits.clear();
        self.in_flight.clear();
        self.refresh_records = false;
        if local_cleared > 0 {
            local_cleared
        } else {
            disk_cleared
        }
    }

    /// Removes records and recent entries for local files confirmed missing (`ErrorKind::NotFound`).
    ///
    /// Explicitly skips network/remote paths detected by [`crate::library::is_slow_network_path`]
    /// so offline SMB/UNC/NFS shares are never stat-blocked or erroneously pruned.
    pub fn prune_missing_local_records(&mut self) -> usize {
        let mut candidates: Vec<MediaUri> = Vec::new();
        let mut seen: HashSet<MediaUri> = HashSet::new();
        for key in self.records.keys() {
            let uri = MediaUri::parse(key);
            if matches!(uri, MediaUri::Local(_)) && seen.insert(uri.clone()) {
                candidates.push(uri);
            }
        }
        for uri in &self.recent {
            if matches!(uri, MediaUri::Local(_)) && seen.insert(uri.clone()) {
                candidates.push(uri.clone());
            }
        }

        let mut missing = Vec::new();
        for uri in candidates {
            let MediaUri::Local(ref path) = uri else {
                continue;
            };
            if crate::library::is_slow_network_path(path) {
                continue;
            }
            if matches!(std::fs::metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound) {
                missing.push(uri);
            }
        }
        if missing.is_empty() {
            return 0;
        }

        self.abort_in_flight_flush();
        for uri in &missing {
            let key = uri.to_uri_string();
            if self.remove_record(&key).is_some() {
                let edit = self.edits.entry(key.clone()).or_default();
                edit.favorite = Some(false);
                edit.progress = Some((0., 0.));
                edit.progress_before = None;
            }
            self.recent.retain(|u| u != uri);
            self.recent_titles.remove(&key);
            self.recent_pushes.retain(|(u, _)| u != uri);
            self.recent_title_updates.remove(&key);
            self.recent_removals.insert(uri.clone());
        }
        self.save();
        missing.len()
    }
}

fn record_bytes(records: &Records) -> usize {
    records
        .keys()
        .map(|key| key.len() * 2 + MAX_RECORD_FIELDS)
        .sum()
}

fn prune_records(records: &mut Records, edits: &BTreeMap<String, RecordEdit>) -> bool {
    let mut bytes = record_bytes(records);
    let mut count = records.len();
    if count <= MAX_RECORDS && bytes <= MAX_RECORD_BYTES {
        return false;
    }
    // Drop unedited progress before favorites or records changed in this transaction.
    // Existing TSV rows have no timestamps, so use canonical key order as the tie breaker.
    for (favorite, edited) in [(false, false), (false, true), (true, false), (true, true)] {
        records.retain(|key, record| {
            if (count > MAX_RECORDS || bytes > MAX_RECORD_BYTES)
                && record.favorite == favorite
                && edits.contains_key(key) == edited
            {
                count -= 1;
                bytes -= key.len() * 2 + MAX_RECORD_FIELDS;
                false
            } else {
                true
            }
        });
        if count <= MAX_RECORDS && bytes <= MAX_RECORD_BYTES {
            break;
        }
    }
    true
}

fn clear_record_progress(records: &mut Records) -> usize {
    let mut cleared = 0;
    records.retain(|_, r| {
        if r.position > 0. || r.duration > 0. {
            cleared += 1;
            r.position = 0.;
            r.duration = 0.;
        }
        r.favorite
    });
    cleared
}

#[cfg(test)]
mod tests;
