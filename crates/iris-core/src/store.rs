//! Unified URI-keyed personal records and recent media list (`records.tsv`, `recent.tsv`).
//! Stored in the application data directory, never beside media files.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::fs_util;
use crate::media_uri::MediaUri;
use crate::write_guard::WriteGuard;
use iris_base::rt::{CancelToken, CheckedIdCounter};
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
use recent::{read_recent, validate_recent_bytes};
use tsv::{RowStatus, TsvReadOutcome, decode_media_key, push_hex, read_tsv, read_tsv_reader};

/// Persistent viewing coverage. Unlike resume position, seeking never fills a gap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Watched([u64; 16]);

impl Watched {
    const BINS: usize = 1024;
    fn mark(&mut self, from: f64, to: f64, duration: f64) {
        let first = (from / duration * Self::BINS as f64) as usize;
        let end = (to / duration * Self::BINS as f64).ceil() as usize;
        for i in first..end.min(Self::BINS) {
            self.0[i / 64] |= 1 << (i % 64);
        }
    }

    // Carry only this window's new bins across a concurrent disk update.
    // Copying the whole old bitmap could undo a sibling's reset and replay.
    fn rebase(&mut self, duration: f64, before: ProgressSample, disk: ProgressSample) -> bool {
        if disk.1 <= 0. || (disk.1 - duration).abs() >= 1. {
            return false;
        }
        let old = if (before.1 - duration).abs() < 1. {
            before.2
        } else {
            Self::default()
        };
        for ((word, prior), saved) in self.0.iter_mut().zip(old.0).zip(disk.2.0) {
            *word = (*word & !prior) | saved;
        }
        true
    }

    pub fn ranges(&self) -> impl Iterator<Item = (f32, f32)> + '_ {
        let mut start = None;
        (0..=Self::BINS).filter_map(move |i| {
            if i < Self::BINS && self.0[i / 64] & (1 << (i % 64)) != 0 {
                start.get_or_insert(i);
                None
            } else {
                start
                    .take()
                    .map(|a| (a as f32 / Self::BINS as f32, i as f32 / Self::BINS as f32))
            }
        })
    }
}

type ProgressSample = (f64, f64, Watched);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Record {
    pub watched: Watched,
    pub favorite: bool,
    pub position: f64,
    pub duration: f64,
}

impl Record {
    fn sample(self) -> ProgressSample {
        (self.position, self.duration, self.watched)
    }
    fn resume_position(self) -> Option<f64> {
        (self.position >= 5. && self.position < self.duration - 5.).then_some(self.position)
    }
}

/// Lock wait for the final save on shutdown. A background flush holds `records.lock`
/// across an fsync, which often outlasts `fs_util::lock_file`'s 20ms; the wait only
/// happens under contention.
const SHUTDOWN_LOCK_TIMEOUT: Duration = Duration::from_secs(1);

const MAX_RECORDS: usize = 4096;
const MAX_RECORD_KEY: usize = 128 * 1024;
const MAX_RECORD_BYTES: usize = 16 * 1024 * 1024;
// Two fixed-point f64 fields (up to 313 bytes each), flag and separators.
const MAX_RECORD_FIELDS: usize = 912;
const MAX_EXTRA_COLUMNS_BYTES: usize = 4096;

type Records = BTreeMap<String, Record>;
type ExtraColumns = BTreeMap<String, String>;

pub(crate) const MAX_RECORDS_FILE_BYTES: usize = MAX_RECORD_BYTES;
pub(crate) const MAX_RECENT_FILE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_ANNOTATIONS_FILE_BYTES: usize = annotations::BYTE_LIMIT;
pub(crate) const MAX_FOLDER_SKIPS_FILE_BYTES: usize = folder_skip::LIMIT;

pub(crate) fn validate_records_tsv_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_RECORDS_FILE_BYTES {
        return Err("records.tsv exceeds size limit".into());
    }
    let mut out = Records::new();
    let mut extras = ExtraColumns::new();
    let mut size = 0;
    let outcome = read_tsv_reader(bytes, |line| {
        parse_record_line(line, &mut out, &mut extras, &mut size, RecordSync::Save)
    })
    .map_err(|e| e.to_string())?;
    if outcome.corrupt {
        return Err("corrupt records.tsv row".into());
    }
    Ok(())
}

pub(crate) fn validate_recent_tsv_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_RECENT_FILE_BYTES {
        return Err("recent.tsv exceeds size limit".into());
    }
    validate_recent_bytes(bytes)
}

pub(crate) fn validate_queue_json_bytes(bytes: &[u8]) -> Result<(), String> {
    queue::validate_persisted_bytes(bytes)
}

pub(crate) fn validate_annotations_json_bytes(bytes: &[u8]) -> Result<(), String> {
    annotations::validate_persisted_bytes(bytes)
}

pub(crate) fn validate_folder_skips_json_bytes(bytes: &[u8]) -> Result<(), String> {
    folder_skip::validate_persisted_bytes(bytes)
}

fn parse_record_line(
    line: &str,
    out: &mut Records,
    extras: &mut ExtraColumns,
    bytes: &mut usize,
    op: RecordSync<'_>,
) -> RowStatus {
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
    let (Some((uri, key, mut needs_rewrite)), Ok(position), Ok(duration)) = (
        decode_media_key(raw),
        position.parse::<f64>(),
        duration.parse::<f64>(),
    ) else {
        return RowStatus::Corrupt;
    };
    if !position.is_finite() || !duration.is_finite() || position < 0. || duration < 0. {
        return RowStatus::Corrupt;
    }
    let mut watched = Watched::default();
    let mut tail = tail;
    if let Some(encoded) = tail.and_then(|v| v.strip_prefix("watched=")) {
        let (bits, rest) = encoded
            .split_once('\t')
            .map_or((encoded, None), |(a, b)| (a, Some(b)));
        let mut bytes = [0; Watched::BINS / 8];
        if tsv::decode_hex_into(bits, &mut bytes).is_none() || tsv_f64_eq(duration, 0.) {
            return RowStatus::Corrupt;
        }
        for (word, chunk) in watched.0.iter_mut().zip(bytes.as_chunks::<8>().0) {
            *word = u64::from_be_bytes(*chunk);
        }
        tail = rest;
    }
    // A second reserved field would become active if a reset removed the
    // first. Reject this ambiguous row before it can poison a later rewrite.
    if tail.is_some_and(|extra| extra.starts_with("watched=") || !valid_extra_tail(extra)) {
        return RowStatus::Corrupt;
    }
    // A sibling may have saved progress under an equivalent path spelling
    // since we loaded a recent entry. Compare the validated URI under lock.
    if !uri.may_share_identity()
        || matches!(op, RecordSync::Prune(missing) if missing.contains(&uri))
    {
        return RowStatus::NeedsRewrite;
    }
    if let Some(extra) = tail {
        extras.insert(key.clone(), extra.to_owned());
    } else if !extras.is_empty() {
        extras.remove(&key);
    }
    let cost = key.len() * 2 + MAX_RECORD_FIELDS;
    if out
        .insert(
            key,
            Record {
                favorite: favorite == "1",
                watched,
                position,
                duration,
            },
        )
        .is_none()
    {
        *bytes += cost;
    }
    if *bytes > MAX_RECORD_BYTES * 2 || out.len() > MAX_RECORDS * 2 {
        for evicted in prune_records(out, &BTreeMap::new()) {
            extras.remove(&evicted);
            needs_rewrite = true;
        }
        *bytes = record_bytes(out);
    }
    if needs_rewrite {
        RowStatus::NeedsRewrite
    } else {
        RowStatus::Ok
    }
}

fn valid_extra_tail(tail: &str) -> bool {
    tail.len() <= MAX_EXTRA_COLUMNS_BYTES && !tail.chars().any(|c| c.is_control() && c != '\t')
}

fn tsv_f64_eq(a: f64, b: f64) -> bool {
    if a == b {
        return true;
    }
    if (a - b).abs() > 0.0011 {
        return false;
    }
    format!("{a:.3}") == format!("{b:.3}")
}

fn records_serialize_equal(a: Record, b: Record) -> bool {
    a.watched == b.watched
        && a.favorite == b.favorite
        && tsv_f64_eq(a.position, b.position)
        && tsv_f64_eq(a.duration, b.duration)
}

#[derive(Clone, Debug, Default)]
struct RecordEdit {
    favorite: Option<bool>,
    // An absent row and a favorite without playback both have zero progress.
    progress_before: Option<ProgressSample>,
    progress: Option<ProgressSample>,
}

pub struct ProgressFlush {
    flush_id: u64,
    dir: PathBuf,
    edits: BTreeMap<String, RecordEdit>,
    publication: Arc<Mutex<Option<ProgressFlushOutcome>>>,
    cancel: CancelToken,
}

/// Fenced result returned by [`ProgressFlush::run`] and passed to [`Store::finish_progress_flush`].
#[derive(Clone, Debug, PartialEq)]
pub struct ProgressFlushReceipt {
    pub flush_id: u64,
    pub outcome: ProgressFlushOutcome,
}

impl ProgressFlushReceipt {
    pub const fn is_committed(&self) -> bool {
        matches!(self.outcome, ProgressFlushOutcome::Committed(_))
    }
}

/// Only changes relative to the submitted batch. A sibling reset overrides
/// pending samples. Capacity eviction leaves a newer local sample eligible.
#[derive(Debug, PartialEq)]
pub struct ProgressCommit {
    conflicts: BTreeMap<String, Option<Record>>,
    evicted: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ProgressFlushOutcome {
    Committed(Arc<ProgressCommit>),
    Cancelled,
    Retry,
    Blocked,
}

impl ProgressFlush {
    pub const fn id(&self) -> u64 {
        self.flush_id
    }

    pub fn run(self) -> ProgressFlushReceipt {
        let flush_id = self.flush_id;
        let outcome = match self.commit() {
            Ok(outcome) => outcome,
            Err(err) => {
                log::warn!("background progress save failed: {err}");
                ProgressFlushOutcome::Retry
            }
        };
        ProgressFlushReceipt { flush_id, outcome }
    }

    fn commit(self) -> io::Result<ProgressFlushOutcome> {
        if self.cancel.is_cancelled() {
            return Ok(ProgressFlushOutcome::Cancelled);
        }
        let _lock = fs_util::lock_file(&self.dir.join("records.lock"))?;
        if self.cancel.is_cancelled() {
            return Ok(ProgressFlushOutcome::Cancelled);
        }
        let path = self.dir.join("records.tsv");
        let mut records = Records::new();
        let mut extras = ExtraColumns::new();
        let outcome = Store::read_records(&path, &mut records, &mut extras, RecordSync::Save)?;
        if outcome.corrupt {
            log::warn!("refusing to overwrite corrupt records.tsv during background flush");
            return Ok(ProgressFlushOutcome::Blocked);
        }
        let mut changed = outcome.needs_rewrite;
        let mut conflicts = BTreeMap::new();
        for (key, edit) in &self.edits {
            let old = records.get(key).copied();
            let mut record = old.unwrap_or_default();
            if !edit.apply_progress(&mut record) {
                conflicts.insert(key.clone(), old.map(|_| record));
            }
            if record == Record::default() {
                changed |= records.remove(key).is_some();
            } else if !old.is_some_and(|prev| records_serialize_equal(prev, record)) {
                records.insert(key.clone(), record);
                changed = true;
            }
        }
        let evicted = prune_records(&mut records, &self.edits);
        // Keep the final cancellation check and publication indivisible to a
        // superseding flush. A synchronous writer also holds records.lock, so
        // it always sees the commit before merging a newer disk snapshot.
        let mut publication = self.publication.lock().unwrap_or_else(|e| e.into_inner());
        if self.cancel.is_cancelled() {
            return Ok(ProgressFlushOutcome::Cancelled);
        }
        if changed || !evicted.is_empty() {
            Store::write_records(&path, &records, &extras, outcome.original.as_ref())?;
        }
        let outcome =
            ProgressFlushOutcome::Committed(Arc::new(ProgressCommit { conflicts, evicted }));
        *publication = Some(outcome.clone());
        Ok(outcome)
    }
}

#[derive(Clone, Copy)]
enum RecordSync<'a> {
    Save,
    Prune(&'a HashSet<&'a MediaUri>),
    Reset(&'a str),
    ClearAll,
}

impl RecordSync<'_> {
    fn clears(self, key: &str) -> bool {
        match self {
            Self::Save | Self::Prune(_) => false,
            Self::Reset(target) => key == target,
            Self::ClearAll => true,
        }
    }
}

impl RecordEdit {
    fn remember_progress(&mut self, before: ProgressSample, after: ProgressSample) {
        if self.progress.is_none() {
            self.progress_before = Some(before);
        }
        self.progress = Some(after);
    }

    fn is_progress_noop(&self) -> bool {
        let (Some((old_pos, old_dur, old_bits)), Some((pos, dur, bits))) =
            (self.progress_before, self.progress)
        else {
            return false;
        };
        old_bits == bits && tsv_f64_eq(old_pos, pos) && tsv_f64_eq(old_dur, dur)
    }

    /// Return whether this window owns the resume point. On conflict the
    /// on-disk position wins, but independent intervals can still be combined.
    fn apply_progress(&self, record: &mut Record) -> bool {
        let (Some(before), Some((position, duration, mut watched))) =
            (self.progress_before, self.progress)
        else {
            return true;
        };
        // TSV rounds to milliseconds.
        if record.watched == before.2
            && (record.position - before.0).abs() <= 0.000_501
            && (record.duration - before.1).abs() <= 0.000_501
        {
            record.position = position;
            record.duration = duration;
            record.watched = watched;
            true
        } else {
            if watched.rebase(duration, before, record.sample()) {
                record.watched = watched;
            }
            false
        }
    }
}

#[derive(Debug)]
struct ActiveProgressFlush {
    id: u64,
    sent: BTreeMap<String, ProgressSample>,
    cancel: CancelToken,
    publication: Arc<Mutex<Option<ProgressFlushOutcome>>>,
}

/// A paused sample belongs to one playable item, even when a plugin resolves
/// a different child under the same catalog entry. A sibling can update the
/// stored position without advancing the player in this window.
#[derive(Debug)]
struct PlaybackRecord {
    key: String,
    state: SampleState,
    // Only the active playback owns uncommitted coverage. Promote it on
    // the same discrete boundaries as resume position, never on a timer.
    coverage: Option<(f64, Watched)>,
}

#[derive(Debug, PartialEq)]
enum SampleState {
    FirstPlay,
    Recorded,
    Sampled { position: f64, duration: f64 },
    Cleared,
}

#[derive(Debug)]
struct RecordsStore {
    playback: Option<PlaybackRecord>,
    records: Records,
    /// Only a complete, unmodified read can answer a read-only refresh.
    loaded: Option<fs_util::FileStamp>,
    /// Shared, sorted identities. Rebuilding a sidebar must not reparse every URI.
    favorites: OnceLock<Arc<[MediaUri]>>,
    edits: BTreeMap<String, RecordEdit>,
    active_flush: Option<ActiveProgressFlush>,
    next_flush_id: CheckedIdCounter,
    refresh: bool,
    write_guard: WriteGuard,
}

impl Default for RecordsStore {
    fn default() -> Self {
        Self {
            playback: None,
            records: Records::new(),
            loaded: None,
            favorites: OnceLock::new(),
            edits: BTreeMap::new(),
            active_flush: None,
            next_flush_id: CheckedIdCounter::new(1),
            refresh: false,
            write_guard: WriteGuard::default(),
        }
    }
}

fn favorite_keys(records: &Records) -> impl Iterator<Item = &str> {
    records
        .iter()
        .filter_map(|(key, row)| row.favorite.then_some(key.as_str()))
}

impl RecordsStore {
    fn is_dirty(&self) -> bool {
        self.refresh || (!self.write_guard.is_blocked() && !self.edits.is_empty())
    }

    // Even a read-only snapshot can supply the resume position. Only trust
    // missing progress as evidence of a clear after a successful read.
    fn observe_playback(&mut self, previous: Option<Record>) {
        let Some(sample) = &mut self.playback else {
            return;
        };
        if sample.state == SampleState::Cleared {
            return;
        }
        if let Some(row) = self
            .records
            .get(&sample.key)
            .filter(|r| r.position > 0. || r.duration > 0.)
        {
            if let Some((duration, bits)) = &mut sample.coverage {
                bits.rebase(
                    *duration,
                    previous.unwrap_or_default().sample(),
                    row.sample(),
                );
            }
            if sample.state == SampleState::FirstPlay {
                sample.state = SampleState::Sampled {
                    position: row.position,
                    duration: row.duration,
                };
            }
        } else if sample.state != SampleState::FirstPlay && !self.write_guard.is_blocked() {
            sample.coverage = None;
            sample.state = SampleState::Cleared;
        }
    }

    fn playing_record(&self) -> Option<Record> {
        self.playback
            .as_ref()
            .and_then(|p| self.records.get(&p.key))
            .copied()
    }

    fn replace(&mut self, records: Records, loaded: Option<fs_util::FileStamp>) {
        let previous = self.playing_record();
        self.loaded = loaded;
        if self.favorites.get().is_some()
            && favorite_keys(&self.records).ne(favorite_keys(&records))
        {
            self.favorites.take();
        }
        self.records = records;
        self.observe_playback(previous);
    }

    fn set(&mut self, key: String, record: Record) {
        let active = self.playback.as_ref().is_some_and(|p| p.key == key);
        self.loaded = None;
        let old = self.records.insert(key, record);
        if record.favorite != old.is_some_and(|row| row.favorite) {
            self.favorites.take();
        }
        if active {
            self.observe_playback(old);
        }
    }

    // Capacity is independent of playback. Retain the paused sample so a
    // later movement can be recorded without retrying the same sample.
    fn evict(&mut self, key: &str) -> Option<Record> {
        self.loaded = None;
        let old = self.records.remove(key);
        if old.is_some_and(|row| row.favorite) {
            self.favorites.take();
        }
        old
    }

    fn remove(&mut self, key: &str) -> Option<Record> {
        let old = self.evict(key);
        if self.playback.as_ref().is_some_and(|p| p.key == key) {
            self.observe_playback(old);
        }
        old
    }

    fn abort_active_flush(&mut self) {
        if let Some(active) = &self.active_flush {
            active.cancel.cancel();
        }
    }

    fn clear_in_flight(&mut self) {
        self.abort_active_flush();
        self.active_flush = None;
    }

    fn has_in_flight_for(&self, key: &str) -> bool {
        self.active_flush
            .as_ref()
            .is_some_and(|active| active.sent.contains_key(key))
    }

    fn record_progress_edit(&mut self, key: &str, before: ProgressSample, after: ProgressSample) {
        let in_flight = self.has_in_flight_for(key);
        let edit = self.edits.entry(key.to_owned()).or_default();
        edit.remember_progress(before, after);
        if !in_flight && edit.is_progress_noop() {
            self.retire_progress_edit(key);
        }
    }

    fn retire_progress_edit(&mut self, key: &str) -> Option<bool> {
        let edit = self.edits.get_mut(key)?;
        if let Some(favorite) = edit.favorite {
            edit.progress = None;
            edit.progress_before = None;
            Some(favorite)
        } else {
            self.edits.remove(key);
            None
        }
    }
}

#[derive(Default, Debug)]
pub(super) struct RecentStore {
    /// Last accepted disk version, including the file identity after a rename.
    accepted: Option<fs_util::FileStamp>,
    pub(super) items: Vec<MediaUri>,
    pub(super) titles: HashMap<MediaUri, String>,
    titles_revision: u64,
    pub(super) pushes: Vec<MediaUri>,
    removals: HashMap<MediaUri, recent::RecentRemoval>,
    title_updates: HashMap<MediaUri, recent::TitleUpdate>,
    pub(super) refresh: bool,
    pub(super) write_guard: WriteGuard,
}

impl RecentStore {
    fn has_pending_edits(&self) -> bool {
        !self.pushes.is_empty() || !self.removals.is_empty() || !self.title_updates.is_empty()
    }

    fn is_dirty(&self) -> bool {
        self.refresh || (!self.write_guard.is_blocked() && self.has_pending_edits())
    }
}

#[derive(Default, Debug)]
pub struct Store {
    suppress_playback_progress: bool,
    annotations: annotations::AnnotationStore,
    records: RecordsStore,
    pub(super) recent: RecentStore,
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
            records: RecordsStore {
                refresh: true,
                ..RecordsStore::default()
            },
            recent: RecentStore {
                refresh: true,
                ..RecentStore::default()
            },
            ..Self::default()
        };
        match fs_util::lock_file(&dir.join("records.lock")) {
            Ok(_lock) => store.sync(dir),
            Err(e) => {
                // A read-only profile may not even allow opening records.lock.
                // Keep both refreshes pending and fence destructive operations
                // until a locked reread succeeds. Ordinary contention can retry.
                let pending =
                    crate::profile_restore::is_restore_pending(&dir.join("settings.conf"));
                if pending || e.kind() != io::ErrorKind::WouldBlock {
                    store.records.write_guard.mark_load_error();
                    store.recent.write_guard.mark_load_error();
                    log::error!("locking media store failed: {e}");
                }
                // Each file is replaced atomically, but an interrupted import
                // can leave a mixture of old and new files until recovery.
                if pending {
                    return store;
                }
                let records = Self::read_records(
                    &dir.join("records.tsv"),
                    &mut store.records.records,
                    &mut ExtraColumns::new(),
                    RecordSync::Save,
                );
                check_unlocked_read(records, &mut store.records.write_guard, "records");
                store.records.observe_playback(None);
                let mut titles = HashMap::new();
                let recent = read_recent(
                    &dir.join("recent.tsv"),
                    &mut store.recent.items,
                    &mut titles,
                    &mut ExtraColumns::new(),
                );
                if let Ok(outcome) = &recent
                    && !outcome.corrupt
                {
                    store.recent.accepted = outcome.original;
                }
                check_unlocked_read(recent, &mut store.recent.write_guard, "recent list");
                store.recent.replace_titles(titles);
            }
        }
        store
    }

    /// Drop pre-import edits before accepting a replacement records.tsv. The
    /// new snapshot determines whether the current item still has progress.
    pub fn retire_replaced_records(&mut self) {
        if let Some(playback) = &mut self.records.playback {
            playback.coverage = None;
        }
        self.records.clear_in_flight();
        self.records.edits.clear();
        self.records.refresh = true;
    }

    /// The importer holds records.lock. Only replace the committed sets, so a
    /// recent-only import keeps pending progress and its active receipt.
    pub(crate) fn reload_imported_history(&mut self, dir: &Path, records: bool, recent: bool) {
        self.backing_dir = Some(dir.to_owned());
        let mut imported = Self::default();
        imported.records.refresh = records;
        imported.recent.refresh = recent;
        imported.sync(dir);
        if records {
            self.retire_replaced_records();
            // An already completed worker may deliver its receipt after the
            // next save starts. Never reuse that worker's id.
            std::mem::swap(
                &mut self.records.next_flush_id,
                &mut imported.records.next_flush_id,
            );
            imported.records.playback = self.records.playback.take();
            imported.records.observe_playback(None);
            self.records = imported.records;
        }
        if recent {
            self.recent = imported.recent;
        }
    }

    /// The importer still holds annotations.lock after committing the new file.
    pub(crate) fn reload_imported_annotations(&mut self, dir: &Path) {
        self.backing_dir = Some(dir.to_owned());
        self.annotations.refresh_after_import(dir);
    }

    fn target_dir(&self) -> Option<PathBuf> {
        self.backing_dir.clone().or_else(fs_util::data_dir)
    }

    pub fn records(&self) -> &BTreeMap<String, Record> {
        &self.records.records
    }
    pub fn is_records_write_blocked(&self) -> bool {
        self.records.write_guard.is_blocked()
    }
    pub fn is_recent_write_blocked(&self) -> bool {
        self.recent.write_guard.is_blocked()
    }
    pub fn is_annotations_write_blocked(&self) -> bool {
        self.annotations.is_write_blocked()
    }
    #[cfg(test)]
    pub(super) fn has_in_flight_flush(&self) -> bool {
        self.records.active_flush.is_some()
    }
    pub fn annotations(&self, uri: &MediaUri) -> Option<&Annotations> {
        self.annotations.get(uri)
    }
    /// Identifies the accepted annotation snapshot across edits and sibling windows.
    pub fn annotation_revision(&self) -> u64 {
        self.annotations.revision
    }
    /// Failed reads cannot be interpreted as an album full of unrated photos.
    pub fn annotations_available(&self) -> bool {
        self.annotations.loaded && !self.annotations.is_write_blocked()
    }
    pub fn annotation_target(&self) -> Result<AnnotationTarget, AnnotationError> {
        if self.annotations.is_write_blocked() {
            return Err(AnnotationError::Io);
        }
        Ok(AnnotationTarget::new(
            self.target_dir().ok_or(AnnotationError::Io)?,
        ))
    }
    /// Fences annotation operations after a background transaction reports a
    /// canonical-file I/O failure. A later successful refresh can clear it.
    pub fn block_annotation_writes(&mut self) {
        self.annotations.block_writes();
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

    /// Share one ordered snapshot across refreshes until membership changes.
    pub fn favorites(&self) -> &Arc<[MediaUri]> {
        self.records.favorites.get_or_init(|| {
            favorite_keys(&self.records.records)
                .map(MediaUri::parse)
                .collect()
        })
    }

    fn read_records(
        path: &Path,
        out: &mut Records,
        extras: &mut ExtraColumns,
        op: RecordSync<'_>,
    ) -> io::Result<TsvReadOutcome> {
        let mut bytes = record_bytes(out);
        read_tsv(path, |line| {
            parse_record_line(line, out, extras, &mut bytes, op)
        })
    }

    fn abort_in_flight_flush(&mut self) {
        self.records.abort_active_flush();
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
        self.records.refresh = true;
        self.recent.refresh = true;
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

    /// A cancelled worker either has not reached the final check (and can
    /// no longer write), is publishing, or has already committed. Never guess
    /// from a position that happened to be sent to the worker.
    fn settle_cancelled_flush(&mut self) -> io::Result<()> {
        let Some(active) = &self.records.active_flush else {
            return Ok(());
        };
        if !active.cancel.is_cancelled() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let flush_id = active.id;
        let outcome = active
            .publication
            .try_lock()
            .map_err(|_| io::ErrorKind::WouldBlock)?
            .take()
            .unwrap_or(ProgressFlushOutcome::Cancelled);
        self.finish_progress_flush(ProgressFlushReceipt { flush_id, outcome });
        Ok(())
    }

    pub fn prepare_progress_flush(&mut self) -> Option<ProgressFlush> {
        self.settle_cancelled_flush().ok()?;
        if self.records.write_guard.is_blocked()
            || self.records.refresh
            || self.recent.refresh
            || self.recent.has_pending_edits()
            || self.records.edits.is_empty()
            || self.records.edits.values().any(|e| e.favorite.is_some())
        {
            return None;
        }
        let dir = self.target_dir()?;
        let flush_id = self.records.next_flush_id.next()?;
        let mut sent = BTreeMap::new();
        for (k, e) in &self.records.edits {
            if let Some(prog) = e.progress {
                sent.insert(k.clone(), prog);
            }
        }
        let cancel = CancelToken::new();
        let publication = Arc::default();
        self.records.active_flush = Some(ActiveProgressFlush {
            id: flush_id,
            sent,
            cancel: cancel.clone(),
            publication: Arc::clone(&publication),
        });
        Some(ProgressFlush {
            flush_id,
            dir,
            edits: self.records.edits.clone(),
            publication,
            cancel,
        })
    }

    pub fn finish_progress_flush(&mut self, receipt: ProgressFlushReceipt) {
        let Some(active) = self
            .records
            .active_flush
            .take_if(|a| a.id == receipt.flush_id)
        else {
            return;
        };
        let mut pending = active.sent;
        let commit = match receipt.outcome {
            ProgressFlushOutcome::Committed(commit) => commit,
            ProgressFlushOutcome::Blocked => {
                self.records.write_guard.mark_load_error();
                return;
            }
            ProgressFlushOutcome::Retry | ProgressFlushOutcome::Cancelled => return,
        };
        for key in &commit.evicted {
            let sent = pending.remove(key);
            // The row can be outside the batch. A new sample or favorite
            // must be merged from the now-absent row on the next save.
            if let Some(edit) = self.records.edits.get_mut(key)
                && (edit.favorite == Some(true)
                    || (edit.progress.is_some() && edit.progress != sent))
            {
                edit.progress_before = edit.progress.as_ref().map(|_| Record::default().sample());
                continue;
            }
            self.records.retire_progress_edit(key);
            self.records.evict(key);
        }
        for (key, sent) in pending {
            let Some(edit) = self.records.edits.get_mut(&key) else {
                continue;
            };
            let disk = commit.conflicts.get(&key);
            // A sibling reset supersedes even samples queued before we observed
            // it. A later playback tick starts a fresh edit from the disk state.
            let reset =
                disk.is_some_and(|r| r.is_none_or(|r| r.duration == 0. && r.position == 0.));
            if edit.progress != Some(sent) && !reset {
                let saved = disk.copied().flatten().map_or(sent, Record::sample);
                edit.progress_before = Some(saved);
                if disk.is_some()
                    && let Some((_, duration, bits)) = &mut edit.progress
                    && bits.rebase(*duration, sent, saved)
                    && let Some(mut row) = self.records.records.get(&key).copied()
                {
                    row.watched = *bits;
                    self.records.set(key, row);
                }
                continue;
            }
            let favorite = self.records.retire_progress_edit(&key);
            if let Some(disk) = disk {
                let mut record = disk.unwrap_or_default();
                if let Some(favorite) = favorite {
                    record.favorite = favorite;
                }
                if record == Record::default() {
                    self.records.remove(&key);
                } else {
                    self.records.set(key, record);
                }
            }
        }
    }

    fn sync(&mut self, dir: &Path) {
        if self.records.is_dirty()
            && let Err(e) = self.sync_records(dir, RecordSync::Save)
        {
            log::error!("synchronizing records failed: {e}");
        }
        if self.recent.is_dirty()
            && let Err(e) = self
                .recent
                .read_locked(dir)
                .and_then(|file| self.recent.commit(dir, file, &HashSet::new()))
        {
            log::error!("synchronizing recent list failed: {e}");
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.records.is_dirty() || self.recent.is_dirty()
    }

    fn sync_records(&mut self, dir: &Path, op: RecordSync<'_>) -> io::Result<usize> {
        self.settle_cancelled_flush()?;
        let refreshing = self.records.refresh && matches!(op, RecordSync::Save);
        if self.records.write_guard.is_blocked() && !refreshing {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "records.tsv is write-blocked",
            ));
        }
        let path = dir.join("records.tsv");
        // Still prove the file is readable. A write always reads the complete
        // locked snapshot, including columns that are not retained in memory.
        let read_only = refreshing && self.records.edits.is_empty();
        if read_only
            && !self.records.write_guard.is_blocked()
            && let Some(loaded) = self.records.loaded
            && let Ok(Some((_, current))) = fs_util::open_stamped_file(&path)
            && current == loaded
        {
            self.records.observe_playback(self.records.playing_record());
            self.records.refresh = false;
            return Ok(0);
        }
        let mut records = Records::new();
        let mut extras = ExtraColumns::new();
        let current_outcome = match Self::read_records(&path, &mut records, &mut extras, op) {
            Ok(outcome) => outcome,
            Err(e) => {
                if refreshing {
                    self.records.write_guard.mark_load_error();
                    self.records.refresh = false;
                }
                return Err(e);
            }
        };
        if current_outcome.corrupt {
            log::warn!(
                "parsing records from {} failed; keeping file intact and blocking writes",
                path.display()
            );
            self.records.write_guard.mark_load_error();
            if refreshing {
                // Salvage readable rows when there is no history yet. Replacing
                // an existing snapshot with a partial one would make a paused
                // sample look like a first play and undo a reset after repair.
                if self.records.records.is_empty() {
                    self.records.replace(records, None);
                }
                self.records.refresh = false;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "corrupt records.tsv",
            ));
        }
        let mut changed = current_outcome.needs_rewrite;
        for (key, edit) in &self.records.edits {
            if let RecordSync::Prune(missing) = op
                && missing.contains(&MediaUri::parse(key))
            {
                continue;
            }
            let old = records.get(key).copied();
            let mut record = old.unwrap_or_default();
            if let Some(favorite) = edit.favorite {
                record.favorite = favorite;
            }
            if !op.clears(key) {
                edit.apply_progress(&mut record);
            }
            if record == Record::default() {
                changed |= records.remove(key).is_some();
            } else if !old.is_some_and(|prev| records_serialize_equal(prev, record)) {
                records.insert(key.clone(), record);
                changed = true;
            }
        }
        let mut cleared = 0;
        if matches!(op, RecordSync::Reset(_) | RecordSync::ClearAll) {
            // Count what the window showed, including unsaved first plays and
            // completed items.
            let visible = self
                .records
                .records
                .iter()
                .filter(|(k, r)| op.clears(k) && (r.position > 0. || r.duration > 0.))
                .count();
            let disk_cleared = clear_record_progress(&mut records, op);
            cleared = if visible > 0 { visible } else { disk_cleared };
            changed |= disk_cleared > 0;
        }
        changed |= !prune_records(&mut records, &self.records.edits).is_empty();
        let write = if changed {
            Self::write_records(&path, &records, &extras, current_outcome.original.as_ref())
        } else {
            Ok(())
        };
        // A read-only profile can still supply a valid snapshot even when its
        // canonical rewrite fails. Never publish a failed prune or reset.
        if write.is_ok() || refreshing {
            self.records.write_guard.clear();
            let loaded = current_outcome.original.filter(|_| read_only && !changed);
            self.records.replace(records, loaded);
        }
        write?;
        self.mark_playback_cleared(op);
        self.records.clear_in_flight();
        self.records.edits.clear();
        self.records.refresh = false;
        Ok(cleared)
    }

    fn write_records(
        path: &Path,
        records: &Records,
        extras: &ExtraColumns,
        original: Option<&fs_util::FileStamp>,
    ) -> io::Result<()> {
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
            if r.watched != Watched::default() {
                text.push_str("\twatched=");
                for word in r.watched.0 {
                    push_hex(&word.to_be_bytes(), &mut text);
                }
            }
            if let Some(tail) = extras.get(k) {
                text.push('\t');
                text.push_str(tail);
            }
            text.push('\n');
        }
        crate::profile_restore::guard_store_write(path)?;
        fs_util::atomic_write_at(path, text, original).map(drop)
    }

    #[inline]
    fn record_for(&self, uri: &MediaUri) -> Option<Record> {
        if self.records.records.is_empty() {
            return None;
        }
        uri.with_uri_str(|key| self.records.records.get(key).copied())
    }

    pub fn is_favorite(&self, uri: &MediaUri) -> bool {
        self.record_for(uri).is_some_and(|r| r.favorite)
    }

    pub fn toggle_favorite(&mut self, uri: &MediaUri) -> bool {
        if uri.has_forbidden_non_local_char() || !uri.may_share_identity() {
            return false;
        }
        let key = uri.to_uri_string();
        if key.is_empty() || key.len() > MAX_RECORD_KEY {
            return false;
        }
        let mut r = self.records.records.get(&key).copied().unwrap_or_default();
        r.favorite = !r.favorite;
        let fav = r.favorite;
        if !fav && r.position <= 0. && r.duration <= 0. {
            self.records.remove(&key);
        } else {
            self.records.set(key.clone(), r);
        }
        self.records.edits.entry(key).or_default().favorite = Some(fav);
        self.save();
        fav
    }

    pub fn remove_favorite(&mut self, uri: &MediaUri) -> bool {
        if uri.has_forbidden_non_local_char() || !uri.may_share_identity() {
            return false;
        }
        let key = uri.to_uri_string();
        if let Some(mut r) = self.records.records.get(&key).copied()
            && r.favorite
        {
            r.favorite = false;
            if r.position <= 0. && r.duration <= 0. {
                self.records.remove(&key);
            } else {
                self.records.set(key.clone(), r);
            }
            self.records.edits.entry(key).or_default().favorite = Some(false);
            self.save();
            return true;
        }
        false
    }

    pub fn progress_ratio(&self, uri: &MediaUri) -> Option<f32> {
        let r = self.record_for(uri)?;
        Some((r.resume_position()? / r.duration).clamp(0., 1.) as f32)
    }

    /// Raw watch progress ratio `(position / duration).clamp(0.0, 1.0)` whenever a record
    /// has `duration > 0` and either `position >= 5.0` or completed EOF (`position >= duration`),
    /// including near-end/completed records where [`Self::progress_ratio`] returns `None` to
    /// suppress resume.
    pub fn watched_ratio(&self, uri: &MediaUri) -> Option<f32> {
        let r = self.record_for(uri)?;
        if r.duration.is_finite()
            && r.duration > 0.
            && r.position.is_finite()
            && (r.position >= 5. || r.position >= r.duration - 1e-3)
        {
            Some((r.position / r.duration).clamp(0., 1.) as f32)
        } else {
            None
        }
    }

    pub fn resume(&self, uri: &MediaUri) -> f64 {
        self.record_for(uri)
            .and_then(Record::resume_position)
            .unwrap_or_default()
    }

    pub fn resume_path(&self, path: &Path) -> f64 {
        if self.records.records.is_empty() {
            return 0.;
        }
        MediaUri::with_local_path_uri_str(path, |key| {
            self.records
                .records
                .get(key)
                .copied()
                .and_then(Record::resume_position)
                .unwrap_or_default()
        })
    }

    /// Bind the resolved playable identity once per newly opened item.
    pub fn bind_playback_record(&mut self, uri: Option<&MediaUri>) {
        self.records.playback =
            uri.filter(|uri| uri.may_share_identity())
                .map(|uri| PlaybackRecord {
                    key: uri.to_uri_string(),
                    state: SampleState::FirstPlay,
                    coverage: None,
                });
        self.records.observe_playback(None);
    }

    /// An intentional seek, resume, step or a new EOF supersedes a cached paused sample.
    pub fn playback_advanced(&mut self) {
        // Moving privately must not re-arm a cleared position for the next
        // blur or shutdown. The first public movement can still resume saving.
        if !self.suppress_playback_progress
            && let Some(sample) = &mut self.records.playback
        {
            match sample.state {
                SampleState::Sampled { .. } => sample.state = SampleState::Recorded,
                SampleState::Cleared => {
                    sample.state = SampleState::FirstPlay;
                    self.records.observe_playback(None);
                }
                _ => {}
            }
        }
    }

    /// This window's current media stays private through stop, shutdown and plugin
    /// handoff, until another media open succeeds outside privacy mode.
    pub fn suppress_playback_progress(&mut self, suppress: bool) {
        self.suppress_playback_progress = suppress;
    }

    pub fn playback_progress_suppressed(&self) -> bool {
        self.suppress_playback_progress
    }

    pub fn watched(&self) -> Option<&Watched> {
        let playback = self.records.playback.as_ref()?;
        if self.suppress_playback_progress || playback.state == SampleState::Cleared {
            return None;
        }
        playback
            .coverage
            .as_ref()
            .map(|(_, bits)| bits)
            .or_else(|| self.records.records.get(&playback.key).map(|r| &r.watched))
    }

    pub fn watch_interval(&mut self, from: f64, to: f64, duration: f64) {
        let Some(playback) = &mut self.records.playback else {
            return;
        };
        if self.suppress_playback_progress
            || playback.state == SampleState::Cleared
            || self.records.write_guard.is_blocked()
            || playback.key.len() > MAX_RECORD_KEY
            || !duration.is_finite()
            || !(0. <= from && from < to && to <= duration)
            || duration < 0.001
        {
            return;
        }
        let (bound, bits) = playback.coverage.get_or_insert_with(|| {
            let watched = self
                .records
                .records
                .get(&playback.key)
                .filter(|r| (r.duration - duration).abs() < 1.)
                .map(|r| r.watched)
                .unwrap_or_default();
            (duration, watched)
        });
        if (*bound - duration).abs() >= 1. {
            *bits = Watched::default();
            *bound = duration;
        }
        bits.mark(from, to, duration);
    }

    pub fn remember(&mut self, uri: &MediaUri, position: f64, duration: f64, eof: bool) -> bool {
        if self.suppress_playback_progress
            || uri.has_forbidden_non_local_char()
            || !uri.may_share_identity()
            || !position.is_finite()
            || !duration.is_finite()
            || duration <= 0.
            || tsv_f64_eq(duration, 0.)
        {
            return false;
        }
        let key = uri.to_uri_string();
        if key.is_empty() || key.len() > MAX_RECORD_KEY {
            return false;
        }
        let mut playback = self.records.playback.as_mut().filter(|p| p.key == key);
        if playback
            .as_ref()
            .is_some_and(|p| p.state == SampleState::Cleared)
        {
            return false;
        }
        let previous = self.records.records.get(&key).copied();
        let before = previous.unwrap_or_default().sample();
        let coverage = playback
            .as_mut()
            .and_then(|p| p.coverage.take())
            .filter(|(d, _)| (*d - duration).abs() < 1.)
            .map(|(_, bits)| bits);
        let watched = coverage.unwrap_or_else(|| {
            if (before.1 - duration).abs() < 1. {
                before.2
            } else {
                Watched::default()
            }
        });
        let position = position.max(0.);
        // Retain coverage even for short media and near-end ticks without
        // moving the resume point into the five-second exclusion zone.
        let next_pos = if eof {
            duration
        } else if position < 5. || position >= duration - 5. {
            if coverage.is_none() || watched == before.2 {
                return false;
            }
            if (before.1 - duration).abs() < 1. {
                before.0
            } else {
                0.
            }
        } else {
            position
        };
        let unchanged = |pos: f64, dur: f64| {
            (pos - next_pos).abs() < if eof { 0.01 } else { 0.25 } && (dur - duration).abs() < 0.01
        };
        let same_record =
            watched == before.2 && previous.is_some_and(|r| unchanged(r.position, r.duration));
        if let Some(sample) = playback {
            // Blur and shutdown can repeat the same paused sample after a
            // sibling's newer resume point has been accepted. A seek, new
            // coverage or a genuinely different sample still counts.
            if coverage.is_none()
                && let SampleState::Sampled { position, duration } = sample.state
                && unchanged(position, duration)
            {
                return false;
            }
            let (position, duration) = if same_record {
                (before.0, before.1)
            } else {
                (next_pos, duration)
            };
            sample.state = SampleState::Sampled { position, duration };
        }
        if same_record {
            return false;
        }
        if eof {
            self.abort_in_flight_flush();
        }
        self.records
            .record_progress_edit(&key, before, (next_pos, duration, watched));
        self.records.set(
            key,
            Record {
                favorite: previous.is_some_and(|r| r.favorite),
                position: next_pos,
                duration,
                watched,
            },
        );
        true
    }

    pub fn remember_path(&mut self, path: &Path, position: f64, duration: f64, eof: bool) -> bool {
        self.remember(&MediaUri::from(path), position, duration, eof)
    }

    pub fn reset_progress(&mut self, uri: &MediaUri) -> io::Result<bool> {
        if !self
            .record_for(uri)
            .is_some_and(|r| r.position > 0. || r.duration > 0.)
        {
            return Ok(false);
        }
        uri.with_uri_str(|key| {
            self.clear_progress_matching(RecordSync::Reset(key))
                .map(|n| n > 0)
        })
    }

    pub fn clear_progress(&mut self) -> io::Result<usize> {
        self.clear_progress_matching(RecordSync::ClearAll)
    }

    // An explicit clear covers a first play even before the first disk
    // sample. An ordinary refresh that finds no row cannot infer that.
    fn mark_playback_cleared(&mut self, op: RecordSync<'_>) {
        if let Some(p) = &mut self.records.playback
            && op.clears(&p.key)
        {
            p.coverage = None;
            p.state = SampleState::Cleared;
        }
    }

    fn clear_progress_in_memory(&mut self, op: RecordSync<'_>) -> usize {
        self.records.loaded = None;
        let cleared = clear_record_progress(&mut self.records.records, op);
        self.mark_playback_cleared(op);
        self.records.edits.retain(|key, edit| {
            if !op.clears(key) {
                return true;
            }
            edit.progress = None;
            edit.progress_before = None;
            edit.favorite.is_some()
        });
        self.records.clear_in_flight();
        cleared
    }

    /// A user-requested clear exists only for this locked transaction. Never
    /// leave an unconditional deletion queued for a later save or shutdown.
    fn clear_progress_matching(&mut self, op: RecordSync<'_>) -> io::Result<usize> {
        self.abort_in_flight_flush();
        let Some(dir) = self.target_dir() else {
            return Ok(self.clear_progress_in_memory(op));
        };
        let _lock = fs_util::lock_file(&dir.join("records.lock"))?;
        self.sync_records(&dir, op)
    }

    /// Removes records and recent entries for local files confirmed missing (`ErrorKind::NotFound`).
    ///
    /// Explicitly skips network/remote paths detected by [`crate::library::is_slow_network_path`]
    /// so offline SMB/UNC/NFS shares are never stat-blocked or erroneously pruned.
    pub fn prune_missing_local_records(&mut self) -> io::Result<usize> {
        // A failed load can leave an empty or partial snapshot. It cannot
        // establish that there are no missing files.
        if self.is_records_write_blocked() || self.is_recent_write_blocked() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let candidates = self
            .records
            .records
            .keys()
            .map(|key| MediaUri::parse(key))
            .chain(self.recent.items.iter().cloned())
            .collect::<Vec<_>>();
        // Entries from one archive share a single filesystem check, but
        // count and remove only the identities this window inspected.
        let mut paths = HashMap::new();
        let mut missing = HashSet::new();
        for uri in &candidates {
            let path = match uri {
                MediaUri::Local(path) | MediaUri::Archive { archive: path, .. } => path,
                _ => continue,
            };
            if *paths.entry(path).or_insert_with(|| {
                !crate::library::is_slow_network_path(path)
                    && matches!(std::fs::metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
            }) {
                missing.insert(uri);
            }
        }
        if missing.is_empty() {
            return Ok(0);
        }

        // Prune only in this transaction. A failure must not schedule a
        // deletion for the next save after the user reopens the file.
        if let Some(dir) = self.target_dir() {
            let _lock = fs_util::lock_file(&dir.join("records.lock"))?;
            let recent = self.recent.read_locked(&dir)?;
            self.abort_in_flight_flush();
            self.sync_records(&dir, RecordSync::Prune(&missing))?;
            self.recent.commit(&dir, recent, &missing)?;
        } else {
            self.abort_in_flight_flush();
            for uri in candidates.iter().filter(|uri| missing.contains(uri)) {
                uri.with_uri_str(|key| {
                    self.records.remove(key);
                    self.records.edits.remove(key);
                });
                self.recent.forget(uri);
            }
        }
        Ok(missing.len())
    }
}

fn check_unlocked_read(read: io::Result<TsvReadOutcome>, guard: &mut WriteGuard, name: &str) {
    match read {
        Ok(outcome) if !outcome.corrupt => return,
        Ok(_) => {}
        Err(e) => log::error!("reading {name} without the store lock: {e}"),
    }
    guard.mark_load_error();
}

fn record_bytes(records: &Records) -> usize {
    records
        .keys()
        .map(|key| key.len() * 2 + MAX_RECORD_FIELDS)
        .sum()
}

fn prune_records(records: &mut Records, edits: &BTreeMap<String, RecordEdit>) -> Vec<String> {
    let mut bytes = record_bytes(records);
    let mut count = records.len();
    let mut evicted = Vec::new();
    // Drop unedited progress before favorites or records changed in this transaction.
    // Existing TSV rows have no timestamps, so use canonical key order as the tie breaker.
    for (favorite, edited) in [(false, false), (false, true), (true, false), (true, true)] {
        if count <= MAX_RECORDS && bytes <= MAX_RECORD_BYTES {
            break;
        }
        for (key, _) in records.extract_if(.., |key, row| {
            row.favorite == favorite && edits.contains_key(key) == edited
        }) {
            count -= 1;
            bytes -= key.len() * 2 + MAX_RECORD_FIELDS;
            evicted.push(key);
            if count <= MAX_RECORDS && bytes <= MAX_RECORD_BYTES {
                break;
            }
        }
    }
    evicted
}

fn clear_record_progress(records: &mut Records, op: RecordSync<'_>) -> usize {
    let mut cleared = 0;
    records.retain(|key, r| {
        if !op.clears(key) {
            return true;
        }
        if r.position > 0. || r.duration > 0. {
            cleared += 1;
            r.position = 0.;
            r.duration = 0.;
            r.watched = Watched::default();
        }
        r.favorite
    });
    cleared
}

#[cfg(test)]
mod tests;
