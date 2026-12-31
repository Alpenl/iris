//! One profile writer for marks and drafts. Committed Markdown and original
//! JPEGs are immutable files. Their SQLite entries can never replace the files.
mod recovery;
use crate::db::{Change, Collection, Database, DbError, Record};
use iris_base::{
    bounded_json, fs_util,
    text::{CaseInsensitiveNeedle, has_control_or_bidi, hex_encode},
};
use iris_core::{
    annotations::{
        Addition, AppendTarget, ColorLabel, Mark, MarkChange, NOTE_BYTES, NoteTarget, PhotoFilter,
        PhotoMarks, References,
    },
    history::valid_digest,
    library::{ContentId, ContentRevision, MediaKey, ProfileId},
};
pub use recovery::Original;
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::{self, Cursor, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

type Result<T> = std::result::Result<T, DbError>;
const JSON_LIMIT: usize = 2 << 20; // 256 KiB Markdown, including worst-case JSON escaping.
pub(crate) const IMAGE_LIMIT: usize = 4 << 20;
pub(crate) const FRAME_BUDGET: usize = 128 << 20;

fn decode<T: DeserializeOwned + Serialize>(row: &Record) -> Result<T> {
    bounded_json::decode_exact(&row.value, JSON_LIMIT).map_err(|_| DbError::Corrupt)
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    bounded_json::encode(value, JSON_LIMIT).map_err(|_| DbError::Limit)
}

fn check_media(db: &Database<'_>, key: MediaKey) -> Result<()> {
    if key.profile.0 != db.profile_id() {
        return Err(DbError::Stale);
    }
    if key.content.0 == 0 || key.revision.0 == 0 {
        return Err(DbError::Invalid);
    }
    Ok(())
}

fn check_session(db: &Database<'_>, session: u64) -> Result<()> {
    if db.session_id() != session {
        return Err(DbError::Stale);
    }
    db.revision()?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredMarks {
    rating: u8,
    color: Option<String>,
    rejected: bool,
    // A peer can change one field and set it back between two reads.
    versions: [u64; 3],
}

fn field(mark: Mark) -> usize {
    match mark {
        Mark::Rating(_) => 0,
        Mark::Color(_) => 1,
        Mark::Rejected(_) => 2,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MarkSnapshot {
    media: MediaKey,
    session: u64,
    revision: Option<u64>,
    marks: PhotoMarks,
    versions: [u64; 3],
}

impl MarkSnapshot {
    pub fn value(self) -> PhotoMarks {
        self.marks
    }
    pub fn media(self) -> MediaKey {
        self.media
    }

    fn commit(self, db: &mut Database<'_>, change: MarkChange) -> Result<Self> {
        let marks = change
            .apply(self.media, self.marks)
            .ok_or(DbError::Conflict)?;
        let mut versions = self.versions;
        let version = &mut versions[field(change.target())];
        *version = version.checked_add(1).ok_or(DbError::Limit)?;
        let bytes = encode_marks(marks, versions)?;
        let revision = db.commit(
            self.session,
            &[Change {
                collection: Collection::PhotoMarks,
                key: &mark_key(self.media),
                expected: self.revision,
                value: &bytes,
            }],
        )?;
        Ok(Self {
            marks,
            versions,
            revision: Some(revision),
            ..self
        })
    }
}

pub(crate) fn encode_marks(marks: PhotoMarks, versions: [u64; 3]) -> Result<Vec<u8>> {
    encode(&StoredMarks {
        rating: marks.rating(),
        color: marks.color().map(|c| c.as_str().to_owned()),
        rejected: marks.rejected(),
        versions,
    })
}

pub(crate) fn mark_key(media: MediaKey) -> String {
    format!("{}.{}", media.content.0, media.revision.0)
}

impl Database<'_> {
    pub fn photo_marks(&self, media: MediaKey) -> Result<MarkSnapshot> {
        check_media(self, media)?;
        let (revision, marks, versions) =
            match self.get(Collection::PhotoMarks, &mark_key(media))? {
                None => (None, PhotoMarks::default(), [0; 3]),
                Some(row) => {
                    let data: StoredMarks = decode(&row)?;
                    if data.versions.iter().any(|v| *v > row.revision) {
                        return Err(DbError::Corrupt);
                    }
                    let color = data
                        .color
                        .as_deref()
                        .map(|c| ColorLabel::parse(c).ok_or(DbError::Corrupt))
                        .transpose()?;
                    let value = PhotoMarks::new(data.rating, color, data.rejected)
                        .ok_or(DbError::Corrupt)?;
                    (Some(row.revision), value, data.versions)
                }
            };
        Ok(MarkSnapshot {
            media,
            session: self.session_id(),
            revision,
            marks,
            versions,
        })
    }

    pub fn filter_marks(
        &self,
        candidates: &[MediaKey],
        filter: PhotoFilter,
    ) -> Result<Vec<MediaKey>> {
        if !filter.valid() {
            return Err(DbError::Invalid);
        }
        let mut matches = Vec::new();
        for &media in candidates {
            if filter.matches(self.photo_marks(media)?.marks) {
                matches.push(media);
            }
        }
        Ok(matches)
    }
}

#[derive(Clone, Copy)]
struct Edit {
    session: u64,
    change: MarkChange,
    version: u64,
}

impl Edit {
    fn same_field(self, other: Edit) -> bool {
        self.session == other.session
            && self.change.media == other.change.media
            && field(self.change.target()) == field(other.change.target())
            && self.version == other.version
    }
}

/// One window's last 100 changes. The cursor moves only after publication.
/// Rebase only edits of the same field that this window has kept current.
#[derive(Default)]
pub struct MarkHistory {
    entries: Vec<Edit>,
    cursor: usize,
}

impl MarkHistory {
    fn publish(
        &mut self,
        db: &mut Database<'_>,
        current: MarkSnapshot,
        change: MarkChange,
    ) -> Result<MarkSnapshot> {
        let column = field(change.target());
        let edit = Edit {
            session: current.session,
            change,
            version: current.versions[column],
        };
        let saved = current.commit(db, change)?;
        for prior in &mut self.entries {
            if prior.same_field(edit) {
                prior.version = saved.versions[column];
            }
        }
        Ok(saved)
    }

    pub fn set(
        &mut self,
        db: &mut Database<'_>,
        snapshot: MarkSnapshot,
        mark: Mark,
    ) -> Result<MarkSnapshot> {
        check_session(db, snapshot.session)?;
        let current = db.photo_marks(snapshot.media)?;
        let column = field(mark);
        if snapshot.versions[column] != current.versions[column] {
            return Err(DbError::Conflict);
        }
        if current.marks.matches(mark) && snapshot.marks.matches(mark) {
            return Ok(current);
        }
        let change = snapshot
            .marks
            .change(snapshot.media, mark)
            .ok_or(DbError::Invalid)?;
        let saved = self.publish(db, current, change)?;
        self.entries.truncate(self.cursor);
        if self.entries.len() == 100 {
            self.entries.remove(0);
        }
        self.entries.push(Edit {
            session: snapshot.session,
            change,
            version: saved.versions[column],
        });
        self.cursor = self.entries.len();
        Ok(saved)
    }

    fn replay(&mut self, db: &mut Database<'_>, index: usize, undo: bool) -> Result<MarkSnapshot> {
        let edit = *self.entries.get(index).ok_or(DbError::Invalid)?;
        check_session(db, edit.session)?;
        let current = db.photo_marks(edit.change.media)?;
        if current.versions[field(edit.change.target())] != edit.version {
            // Consume the conflict itself, never the user's next valid action.
            self.cursor = self.entries[..self.cursor]
                .iter()
                .filter(|e| !e.same_field(edit))
                .count();
            self.entries.retain(|e| !e.same_field(edit));
            return Err(DbError::Conflict);
        }
        let change = if undo {
            edit.change.inverse()
        } else {
            edit.change
        };
        let saved = self.publish(db, current, change)?;
        self.cursor = if undo { index } else { index + 1 };
        Ok(saved)
    }

    pub fn undo(&mut self, db: &mut Database<'_>) -> Result<MarkSnapshot> {
        let index = self.cursor.checked_sub(1).ok_or(DbError::Invalid)?;
        self.replay(db, index, true)
    }

    pub fn redo(&mut self, db: &mut Database<'_>) -> Result<MarkSnapshot> {
        self.replay(db, self.cursor, false)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NoteId([u8; 16]);

impl NoteId {
    fn fresh() -> Result<Self> {
        let mut bytes = [0; 16];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| DbError::Storage)?;
        Ok(Self(bytes))
    }

    fn key(self) -> String {
        hex_encode(&self.0)
    }
}

pub(crate) fn sha(bytes: &[u8]) -> String {
    hex_encode(digest::digest(&digest::SHA256, bytes).as_ref())
}

/// Stable identifiers only. An old URI is compared in memory and never
/// copied to the index, recovery checkpoint, archive metadata or logs.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Card {
    profile: u64,
    id: NoteId,
    assets: NoteId,
    conflict_of: Option<NoteId>,
    media: Option<(u64, u64)>,
    legacy_digest: Option<String>,
}

impl Card {
    fn new(db: &Database<'_>, target: NoteTarget) -> Result<Self> {
        let id = NoteId::fresh()?;
        let (media, legacy_digest) = match target {
            NoteTarget::General => (None, None),
            NoteTarget::Media(key) => {
                check_media(db, key)?;
                (Some((key.content.0, key.revision.0)), None)
            }
            NoteTarget::Unmatched(digest) if valid_digest(&digest) => (None, Some(digest)),
            _ => return Err(DbError::Invalid),
        };
        Ok(Self {
            profile: db.profile_id(),
            id,
            assets: id,
            conflict_of: None,
            media,
            legacy_digest,
        })
    }

    fn validate(&self, profile: u64) -> Result<()> {
        if self.profile != profile
            || self
                .media
                .is_some_and(|(content, revision)| content == 0 || revision == 0)
            || self
                .legacy_digest
                .as_deref()
                .is_some_and(|v| !valid_digest(v))
            || self.conflict_of == Some(self.id)
            || (self.conflict_of.is_none() && self.assets != self.id)
        {
            return Err(DbError::Corrupt);
        }
        Ok(())
    }

    fn target(&self) -> NoteTarget {
        if let Some((content, revision)) = self.media {
            NoteTarget::Media(MediaKey {
                profile: ProfileId(self.profile),
                content: ContentId(content),
                revision: ContentRevision(revision),
            })
        } else if let Some(key) = &self.legacy_digest {
            NoteTarget::Unmatched(key.clone())
        } else {
            NoteTarget::General
        }
    }

    fn frame_name(&self, digest: &str) -> String {
        format!("{}-{digest}.jpg", self.assets.key())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    card: Card,
    digest: String,
}

impl Document {
    fn read(db: &Database<'_>, key: &str, record: &Record) -> Result<Self> {
        Self::checked(db.profile_id(), key, record)
    }

    fn checked(profile: u64, key: &str, record: &Record) -> Result<Self> {
        let doc: Self = decode(record)?;
        doc.card.validate(profile)?;
        if key != doc.card.id.key() || !valid_digest(&doc.digest) {
            return Err(DbError::Corrupt);
        }
        Ok(doc)
    }

    fn file_name(&self) -> String {
        format!("{}-{}.md", self.card.id.key(), self.digest)
    }

    fn contents(&self, db: &Database<'_>) -> Result<String> {
        // A preview of a damaged index must not recreate a missing directory.
        let root = db.profile().root()?.join("works");
        if !root
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_dir() && !fs_util::is_symlink_or_reparse(&meta))
        {
            return Err(DbError::Corrupt);
        }
        let path = works(db)?.join(self.file_name());
        crate::profile::single_file(&path)
            .map_err(|_| DbError::Corrupt)?
            .ok_or(DbError::Corrupt)?;
        let text = fs_util::read_regular_utf8_bounded(&path, NOTE_BYTES)
            .map_err(|_| DbError::Corrupt)?
            .ok_or(DbError::Corrupt)?;
        if sha(text.as_bytes()) != self.digest {
            return Err(DbError::Corrupt);
        }
        Ok(text)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Checkpoint {
    Open {
        id: NoteId,
        card: Card,
        base: Option<u64>,
        text: String,
    },
    Saved(NoteId),
}

impl Checkpoint {
    fn read(db: &Database<'_>, key: &str, row: &Record) -> Result<Self> {
        Self::checked(db.profile_id(), key, row)
    }

    fn checked(profile: u64, key: &str, row: &Record) -> Result<Self> {
        let value: Self = decode(row)?;
        if let Self::Open {
            id,
            card,
            base,
            text,
        } = &value
        {
            card.validate(profile)?;
            if id.key() != key || *base == Some(0) || text.len() > NOTE_BYTES {
                return Err(DbError::Corrupt);
            }
        }
        Ok(value)
    }
}

// Resolve attachment ownership here, including shared frames of conflict
// copies. The backup reader never interprets a second copy of the row format.
pub(crate) struct WorkFiles {
    pub note: NoteId,
    pub markdown: Option<String>,
    pub frames: Vec<String>,
}

pub(crate) fn work_files(
    profile: u64,
    collection: Collection,
    key: &str,
    record: &Record,
    read_text: impl FnOnce(&str) -> Result<String>,
) -> Result<Option<WorkFiles>> {
    let (card, markdown, text) = match collection {
        Collection::Notes => {
            let doc = Document::checked(profile, key, record)?;
            let name = doc.file_name();
            let text = read_text(&name)?;
            if text.len() > NOTE_BYTES || sha(text.as_bytes()) != doc.digest {
                return Err(DbError::Corrupt);
            }
            (doc.card, Some(name), text)
        }
        Collection::NoteDrafts => match Checkpoint::checked(profile, key, record)? {
            Checkpoint::Saved(_) => return Ok(None),
            Checkpoint::Open { card, text, .. } => (card, None, text),
        },
        _ => return Err(DbError::Invalid),
    };
    let frames = References::read(&text)
        .frames()
        .map(|digest| card.frame_name(digest))
        .collect();
    Ok(Some(WorkFiles {
        note: card.id,
        markdown,
        frames,
    }))
}

/// Read-only snapshot. Editing opens a separate window-local draft.
pub struct Note {
    session: u64,
    revision: u64,
    doc: Document,
    markdown: String,
}

impl Note {
    pub fn id(&self) -> NoteId {
        self.doc.card.id
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn target(&self) -> NoteTarget {
        self.doc.card.target()
    }
    pub fn conflict_of(&self) -> Option<NoteId> {
        self.doc.card.conflict_of
    }
    pub fn markdown(&self) -> &str {
        &self.markdown
    }

    pub fn edit(&self) -> Result<Draft> {
        Ok(Draft {
            card: self.doc.card.clone(),
            base: Some(self.revision),
            checkpoint: NoteId::fresh()?,
            checkpoint_revision: None,
            session: self.session,
            markdown: self.markdown.clone(),
        })
    }

    fn verify(&self, db: &Database<'_>) -> Result<()> {
        check_session(db, self.session)?;
        let current = db.note(self.id())?;
        if current.revision != self.revision
            || current.doc.card != self.doc.card
            || current.doc.digest != self.doc.digest
        {
            return Err(DbError::Conflict);
        }
        Ok(())
    }
}

pub struct Draft {
    card: Card,
    base: Option<u64>,
    checkpoint: NoteId,
    checkpoint_revision: Option<u64>,
    session: u64,
    pub markdown: String,
}

impl Draft {
    pub fn new(db: &Database<'_>, target: NoteTarget) -> Result<Self> {
        Ok(Self {
            card: Card::new(db, target)?,
            base: None,
            checkpoint: NoteId::fresh()?,
            checkpoint_revision: None,
            session: db.session_id(),
            markdown: String::new(),
        })
    }

    /// The importer supplies the exact old document stem and, if known,
    /// an independently verified (cut, canonical URI) pair.
    pub fn import(
        db: &Database<'_>,
        stem: &str,
        markdown: String,
        source: Option<(MediaKey, &str)>,
    ) -> Result<Self> {
        if markdown.len() > NOTE_BYTES {
            return Err(DbError::Limit);
        }
        let verified = source
            .filter(|(_, uri)| !uri.trim().is_empty() && !has_control_or_bidi(uri))
            .map(|(key, uri)| (key, sha(uri.as_bytes())));
        let target = NoteTarget::imported(
            stem,
            verified
                .as_ref()
                .map(|(key, digest)| (*key, digest.as_str())),
        )
        .ok_or(DbError::Invalid)?;
        let mut draft = Self::new(db, target)?;
        if draft.card.media.is_some() {
            draft.card.legacy_digest = Some(stem.to_owned());
        }
        draft.markdown = markdown;
        Ok(draft)
    }

    pub fn target(&self) -> NoteTarget {
        self.card.target()
    }
    pub fn id(&self) -> NoteId {
        self.card.id
    }
    pub fn conflict_of(&self) -> Option<NoteId> {
        self.card.conflict_of
    }
    /// Identifies the stored checkpoint. `None` before the first one.
    pub fn revision(&self) -> Option<u64> {
        self.checkpoint_revision
    }

    // The frozen client has exactly one document per stem. Reuse that
    // identity within this destination even after a process interruption.
    // Ordinary drafts and explicit conflict copies still get random IDs.
    pub(crate) fn legacy_document(
        db: &Database<'_>,
        stem: &str,
        markdown: String,
        source: Option<(MediaKey, &str)>,
    ) -> Result<Self> {
        let mut draft = Self::import(db, stem, markdown, source)?;
        let mut hash = digest::Context::new(&digest::SHA256);
        hash.update(b"iris legacy note");
        hash.update(&db.profile_id().to_be_bytes());
        hash.update(stem.as_bytes());
        let mut id = [0; 16];
        id.copy_from_slice(&hash.finish().as_ref()[..16]);
        draft.card.id = NoteId(id);
        draft.card.assets = draft.card.id;
        Ok(draft)
    }

    pub(crate) fn existing_import(&self, db: &Database<'_>) -> Result<bool> {
        check_session(db, self.session)?;
        let key = self.card.id.key();
        let Some(row) = db.get(Collection::Notes, &key)? else {
            return Ok(false);
        };
        let doc = Document::read(db, &key, &row)?;
        if doc.card != self.card || doc.contents(db)? != self.markdown {
            return Err(DbError::Conflict);
        }
        Ok(true)
    }

    // The read-only original is already a recovery point. Creating an editor
    // checkpoint here would leave a duplicate open draft after an interruption.
    pub(crate) fn publish_import<'a>(
        &self,
        db: &mut Database<'_>,
        frames: impl Iterator<Item = &'a str>,
        preflight: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        check_session(db, self.session)?;
        let doc = Document {
            card: self.card.clone(),
            digest: sha(self.markdown.as_bytes()),
        };
        let index = encode(&doc)?;
        let name = doc.file_name();
        publish_immutable(db, &name, self.markdown.as_bytes(), None)?;
        let root = works(db)?;
        let mut files = Vec::new();
        for digest in frames {
            let path = root.join(doc.card.frame_name(digest));
            let stamp = fs_util::FileStamp::read(&path)?.ok_or(DbError::Stale)?;
            frame_bytes(&root, &doc.card, digest)?.ok_or(DbError::Stale)?;
            files.push((path, stamp));
        }
        let path = root.join(name);
        let stamp = fs_util::FileStamp::read(&path)?.ok_or(DbError::Stale)?;
        doc.contents(db)?;
        files.push((path, stamp));
        db.commit_checked(
            self.session,
            &[Change {
                collection: Collection::Notes,
                key: &self.card.id.key(),
                expected: None,
                value: &index,
            }],
            || {
                preflight()?;
                for (path, stamp) in &files {
                    fs_util::FileStamp::verify(path, Some(stamp)).map_err(|_| DbError::Stale)?;
                }
                Ok(())
            },
        )?;
        Ok(())
    }

    /// Saving a second recovery of the same draft never steals the first
    /// editor's newer checkpoint. Keep the caller's text on every error.
    pub fn checkpoint(&mut self, db: &mut Database<'_>) -> Result<()> {
        check_session(db, self.session)?;
        if self.markdown.len() > NOTE_BYTES {
            return Err(DbError::Limit);
        }
        let mut id = self.checkpoint;
        let mut expected = self.checkpoint_revision;
        let key = id.key();
        let current = db.get(Collection::NoteDrafts, &key)?;
        if current.as_ref().map(|row| row.revision) != expected
            || current
                .as_ref()
                .is_some_and(|row| Checkpoint::read(db, &key, row).is_err())
        {
            id = NoteId::fresh()?;
            expected = None;
        }
        self.write_checkpoint(db, id, expected, || Ok(()))
    }

    fn write_checkpoint(
        &mut self,
        db: &mut Database<'_>,
        id: NoteId,
        expected: Option<u64>,
        preflight: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let bytes = encode(&Checkpoint::Open {
            id,
            card: self.card.clone(),
            base: self.base,
            text: self.markdown.clone(),
        })?;
        let revision = db.commit_checked(
            self.session,
            &[Change {
                collection: Collection::NoteDrafts,
                key: &id.key(),
                expected,
                value: &bytes,
            }],
            preflight,
        )?;
        self.checkpoint = id;
        self.checkpoint_revision = Some(revision);
        Ok(())
    }

    /// Explicit recovery even if the original has disappeared, changed
    /// outside the app, or uses a newer index format. No old row is replaced.
    pub fn save_as_copy(&mut self, db: &mut Database<'_>) -> Result<Note> {
        check_session(db, self.session)?;
        let id = NoteId::fresh()?;
        self.card.conflict_of = Some(self.card.id);
        self.card.id = id;
        self.base = None;
        self.save(db)
    }

    pub fn save(&mut self, db: &mut Database<'_>) -> Result<Note> {
        // Persist the unsaved text first. Crashing after publishing a file
        // but before committing its index leaves both recoverable.
        self.checkpoint(db)?;
        let mut card = self.card.clone();
        let key = card.id.key();
        let current = db.get(Collection::Notes, &key)?;
        let previous = current
            .as_ref()
            .map(|row| Document::read(db, &key, row))
            .transpose()?;
        if let Some(doc) = &previous {
            if doc.card != card {
                return Err(DbError::Conflict);
            }
            doc.contents(db)?;
        }
        let mut expected = self.base;
        if current.as_ref().map(|row| row.revision) != self.base {
            card.conflict_of = Some(card.id);
            card.id = NoteId::fresh()?;
            expected = None;
        }
        let doc = Document {
            card,
            digest: sha(self.markdown.as_bytes()),
        };
        let index = encode(&doc)?;
        let receipt = encode(&Checkpoint::Saved(doc.card.id))?;
        publish_immutable(db, &doc.file_name(), self.markdown.as_bytes(), None)?;
        if let Some(old) = &previous {
            old.contents(db)?;
        }
        doc.contents(db)?;
        let revision = db.commit(
            self.session,
            &[
                Change {
                    collection: Collection::Notes,
                    key: &doc.card.id.key(),
                    expected,
                    value: &index,
                },
                Change {
                    collection: Collection::NoteDrafts,
                    key: &self.checkpoint.key(),
                    expected: self.checkpoint_revision,
                    value: &receipt,
                },
            ],
        )?;
        self.base = Some(revision);
        self.card = doc.card.clone();
        self.checkpoint_revision = Some(revision);
        Ok(Note {
            session: self.session,
            revision,
            doc,
            markdown: self.markdown.clone(),
        })
    }

    /// Import only referenced, digest-verified JPEG bytes. Never open a
    /// filename or URL supplied by the Markdown itself.
    pub fn attach(&self, db: &Database<'_>, digest: &str, bytes: &[u8]) -> Result<()> {
        check_session(db, self.session)?;
        if self.markdown.len() > NOTE_BYTES || bytes.len() > IMAGE_LIMIT {
            return Err(DbError::Limit);
        }
        if !References::read(&self.markdown)
            .frames()
            .any(|name| name == digest)
        {
            return Err(DbError::Invalid);
        }
        verify_jpeg(digest, bytes)?;
        publish_immutable(
            db,
            &self.card.frame_name(digest),
            bytes,
            Some(self.card.assets),
        )
    }

    /// The editor can hold a newer text than this draft, so the digest need
    /// not be referenced here. Only this note's own pictures can be selected.
    pub fn picture(&self, db: &Database<'_>, digest: &str) -> Result<Option<image::RgbaImage>> {
        check_session(db, self.session)?;
        if !valid_digest(digest) {
            return Err(DbError::Invalid);
        }
        Ok(read_frame(&works(db)?, &self.card, digest)?.map(|frame| frame.pixels.into_rgba8()))
    }
}

/// Rows left out of a listing. They never hide the readable ones.
#[derive(Default)]
pub struct Unreadable {
    pub notes: Vec<NoteId>,
    pub damaged_index_rows: usize,
}

/// The current version of a note: an interrupted edit, or its saved text.
pub enum Latest {
    Draft(Draft),
    Saved(Note),
}

pub struct NoteSearch {
    /// Newest revision first. Ask for a fresh snapshot before editing.
    pub matches: Vec<NoteId>,
    pub unavailable: Vec<NoteId>,
    pub damaged_index_rows: usize,
}

pub struct DraftRecovery {
    pub open: Vec<Draft>,
    pub damaged_rows: usize,
}

impl Database<'_> {
    pub fn note(&self, id: NoteId) -> Result<Note> {
        let key = id.key();
        let record = self.get(Collection::Notes, &key)?.ok_or(DbError::Invalid)?;
        let doc = Document::read(self, &key, &record)?;
        let markdown = doc.contents(self)?;
        Ok(Note {
            session: self.session_id(),
            revision: record.revision,
            doc,
            markdown,
        })
    }

    /// Return identities only. A reader must obtain the current revision
    /// before editing or exporting. An empty query lists the note history.
    pub fn search_notes(&self, query: &str) -> Result<NoteSearch> {
        let mut hits = Vec::new();
        let missed = self.visit_notes(query, |note| hits.push((note.revision, note.id())))?;
        hits.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        Ok(NoteSearch {
            matches: hits.into_iter().map(|(_, id)| id).collect(),
            unavailable: missed.notes,
            damaged_index_rows: missed.damaged_index_rows,
        })
    }

    /// Every readable saved note containing `query`, in no particular order.
    pub fn visit_notes(&self, query: &str, mut visit: impl FnMut(Note)) -> Result<Unreadable> {
        let needle = CaseInsensitiveNeedle::new(query);
        let mut scratch = String::new();
        let mut missed = Unreadable::default();
        for (key, row) in self.list(Collection::Notes, "")? {
            let Ok(doc) = Document::read(self, &key, &row) else {
                missed.damaged_index_rows += 1;
                continue;
            };
            match doc.contents(self) {
                Ok(markdown) => {
                    if needle.is_empty() || needle.matches_with_scratch(&markdown, &mut scratch) {
                        visit(Note {
                            session: self.session_id(),
                            revision: row.revision,
                            doc,
                            markdown,
                        });
                    }
                }
                Err(DbError::Corrupt) => missed.notes.push(doc.card.id),
                Err(err) => return Err(err),
            }
        }
        Ok(missed)
    }

    /// Notes bound to this file, or whose current text links into it by
    /// digest. Each note appears once, interrupted edits first, newest first.
    pub fn notes_about(&self, media: MediaKey, digest: Option<&str>) -> Result<Vec<Latest>> {
        check_media(self, media)?;
        let about = |target: NoteTarget, text: &str| {
            target == NoteTarget::Media(media)
                || digest.is_some_and(|digest| {
                    References::read(text)
                        .media
                        .iter()
                        .any(|link| link.as_deref() == Some(digest))
                })
        };
        let mut drafts = self.drafts()?.open;
        drafts.sort_by_key(|draft| std::cmp::Reverse(draft.revision()));
        // An edit in progress supersedes the saved text, even when it no
        // longer points at this file.
        let mut edited = HashSet::new();
        let mut found = Vec::new();
        for draft in drafts {
            if edited.insert(draft.id()) && about(draft.target(), &draft.markdown) {
                found.push(Latest::Draft(draft));
            }
        }
        let mut saved = Vec::new();
        self.visit_notes("", |note| {
            if !edited.contains(&note.id()) && about(note.target(), note.markdown()) {
                saved.push(note);
            }
        })?;
        saved.sort_by_key(|note| std::cmp::Reverse(note.revision));
        found.extend(saved.into_iter().map(Latest::Saved));
        Ok(found)
    }

    pub fn drafts(&self) -> Result<DraftRecovery> {
        let mut recovery = DraftRecovery {
            open: Vec::new(),
            damaged_rows: 0,
        };
        for (key, row) in self.list(Collection::NoteDrafts, "")? {
            match Checkpoint::read(self, &key, &row) {
                Ok(Checkpoint::Open {
                    id,
                    card,
                    base,
                    text,
                }) => recovery.open.push(Draft {
                    session: self.session_id(),
                    checkpoint: id,
                    checkpoint_revision: Some(row.revision),
                    card,
                    base,
                    markdown: text,
                }),
                Ok(Checkpoint::Saved(_)) => {}
                Err(_) => recovery.damaged_rows += 1,
            }
        }
        Ok(recovery)
    }

    /// Includes older revisions, interrupted publications and external edits.
    /// Recovery is explicit. An unfamiliar file is never rebound by its name.
    pub fn recoverable_originals(&self) -> Result<Vec<PathBuf>> {
        // Looking for a missing original must not create a works directory.
        match fs::symlink_metadata(self.profile().root()?.join("works")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        let root = works(self)?;
        let mut indexed = BTreeSet::new();
        for (key, row) in self.list(Collection::Notes, "")? {
            if let Ok(doc) = Document::read(self, &key, &row)
                && doc.contents(self).is_ok()
            {
                indexed.insert(root.join(doc.file_name()));
            }
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "md")
                && !indexed.contains(&path)
                && entry.file_type()?.is_file()
            {
                files.push(path);
            }
        }
        files.sort();
        Ok(files)
    }

    /// Copy a selected, detached text to a new general draft. Old filenames
    /// cannot authorize media binding or access to a different note's frames.
    pub fn recover_original(&self, path: &Path) -> Result<Draft> {
        if path.parent() != Some(works(self)?.as_path())
            || !self
                .recoverable_originals()?
                .iter()
                .any(|candidate| candidate == path)
        {
            return Err(DbError::Invalid);
        }
        crate::profile::single_file(path)?.ok_or(DbError::Stale)?;
        let markdown =
            fs_util::read_regular_utf8_bounded(path, NOTE_BYTES)?.ok_or(DbError::Stale)?;
        Ok(Draft {
            markdown,
            ..Draft::new(self, NoteTarget::General)?
        })
    }
}

fn works(db: &Database<'_>) -> Result<PathBuf> {
    Ok(db.profile().works_dir()?)
}

fn persist_new(
    staged: NamedTempFile,
    target: &Path,
    verify: impl FnOnce() -> Result<()>,
) -> Result<()> {
    staged.as_file().sync_all()?;
    let stamp = fs_util::FileStamp::from_file(staged.as_file(), &staged.as_file().metadata()?)?;
    verify()?;
    fs_util::FileStamp::verify(staged.path(), Some(&stamp))?;
    staged
        .persist_noclobber(target)
        .map_err(|err| DbError::from(err.error))?;
    Ok(())
}

fn publish_immutable(
    db: &Database<'_>,
    name: &str,
    bytes: &[u8],
    frames: Option<NoteId>,
) -> Result<()> {
    let _guard = db.profile().publish_guard()?;
    db.writable_stamp()?;
    let root = works(db)?;
    let destination = root.join(name);
    if crate::profile::single_file(&destination)
        .map_err(|_| DbError::Corrupt)?
        .is_some()
    {
        let file = fs_util::open_regular_file(&destination)?.ok_or(DbError::Stale)?;
        return if file.metadata()?.len() == bytes.len() as u64
            && fs_util::file_matches_bytes(file, bytes)?
        {
            Ok(())
        } else {
            Err(DbError::Corrupt)
        };
    }
    if let Some(owner) = frames {
        let prefix = format!("{}-", owner.key());
        let mut available = FRAME_BUDGET
            .checked_sub(bytes.len())
            .ok_or(DbError::Limit)? as u64;
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|s| s.starts_with(&prefix) && s.ends_with(".jpg"))
            {
                let meta = entry.path().symlink_metadata()?;
                if !meta.is_file() || fs_util::is_symlink_or_reparse(&meta) {
                    return Err(DbError::Corrupt);
                }
                available = available.checked_sub(meta.len()).ok_or(DbError::Limit)?;
            }
        }
    }
    let mut staged = NamedTempFile::new_in(&root)?;
    staged.write_all(bytes)?;
    persist_new(staged, &destination, || {
        if works(db)? != root {
            return Err(DbError::Stale);
        }
        db.revision()?;
        Ok(())
    })
}

pub(crate) fn verify_jpeg(expected: &str, bytes: &[u8]) -> Result<()> {
    decode_frame(expected, bytes).map(drop)
}

fn decode_frame(expected: &str, bytes: &[u8]) -> Result<image::DynamicImage> {
    if bytes.len() > IMAGE_LIMIT {
        return Err(DbError::Limit);
    }
    if sha(bytes) != expected {
        return Err(DbError::Corrupt);
    }
    // Do not accept a plausible header in place of a decodable image.
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1600);
    limits.max_image_height = Some(1000);
    limits.max_alloc = Some(16 << 20);
    reader.limits(limits);
    reader.decode().map_err(|_| DbError::Corrupt)
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub enum FrameIssue {
    Missing(String),
    Damaged(String),
}

struct VerifiedFrame {
    bytes: Vec<u8>,
    pixels: image::DynamicImage,
}

fn frame_bytes(root: &Path, card: &Card, digest: &str) -> Result<Option<Vec<u8>>> {
    Ok(read_frame(root, card, digest)?.map(|frame| frame.bytes))
}

fn read_frame(root: &Path, card: &Card, digest: &str) -> Result<Option<VerifiedFrame>> {
    let path = root.join(card.frame_name(digest));
    if crate::profile::single_file(&path)
        .map_err(|_| DbError::Corrupt)?
        .is_none()
    {
        return Ok(None);
    }
    let bytes =
        fs_util::read_regular_file_bounded(&path, IMAGE_LIMIT).map_err(|err| match err.kind() {
            io::ErrorKind::InvalidInput | io::ErrorKind::IsADirectory => DbError::Corrupt,
            _ => DbError::from(err),
        })?;
    let Some(bytes) = bytes else { return Ok(None) };
    let pixels = decode_frame(digest, &bytes)?;
    Ok(Some(VerifiedFrame { bytes, pixels }))
}

fn export_destination(db: &Database<'_>, path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(DbError::Invalid);
    }
    let parent = path.parent().ok_or(DbError::Invalid)?;
    let name = path.file_name().ok_or(DbError::Invalid)?;
    #[cfg(windows)]
    if name.to_string_lossy().contains(':') {
        return Err(DbError::Invalid);
    }
    let metadata = parent.symlink_metadata()?;
    if !metadata.is_dir() || fs_util::is_symlink_or_reparse(&metadata) {
        return Err(DbError::Invalid);
    }
    let parent = parent.canonicalize()?;
    if parent.starts_with(db.profile().root()?) {
        return Err(DbError::Invalid);
    }
    let new = parent.join(name);
    match new.symlink_metadata() {
        Ok(_) => Err(DbError::Conflict),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(new),
        Err(e) => Err(e.into()),
    }
}

impl Note {
    /// A read-only preview can request only an image referenced in this
    /// verified revision. Missing and damaged files are distinct outcomes.
    pub fn frame(&self, db: &Database<'_>, digest: &str) -> Result<Option<Vec<u8>>> {
        self.verify(db)?;
        if !References::read(&self.markdown)
            .frames()
            .any(|name| name == digest)
        {
            return Err(DbError::Invalid);
        }
        frame_bytes(&works(db)?, &self.doc.card, digest)
    }

    /// Decode one saved occurrence. No caller-supplied path or digest can
    /// select another note's attachment. Verify the same revision as export.
    pub fn frame_image(&self, db: &Database<'_>, index: usize) -> Result<Option<image::RgbaImage>> {
        self.verify(db)?;
        let lines = References::lines(&self.markdown);
        let (_, _, digest) = lines.frames.get(index).ok_or(DbError::Invalid)?;
        Ok(read_frame(&works(db)?, &self.doc.card, digest)?.map(|frame| frame.pixels.into_rgba8()))
    }

    /// Called only for an explicit destination. The portable Markdown uses
    /// relative links. The original is always included byte-for-byte.
    pub fn export(&self, db: &Database<'_>, path: &Path) -> Result<Vec<FrameIssue>> {
        self.export_checked(db, path, || true)
    }

    /// The owning desktop window can lose its selection while the archive
    /// is being assembled. Revocation drops the staging file. Recheck the
    /// exact note, destination and caller after syncing, before publication.
    pub fn export_checked(
        &self,
        db: &Database<'_>,
        path: &Path,
        mut active: impl FnMut() -> bool,
    ) -> Result<Vec<FrameIssue>> {
        if !active() {
            return Err(DbError::Stale);
        }
        self.verify(db)?;
        let target = export_destination(db, path)?;
        let root = works(db)?;
        if !active() {
            return Err(DbError::Stale);
        }
        let mut staged = NamedTempFile::new_in(target.parent().ok_or(DbError::Invalid)?)?;
        let mut zip = ZipWriter::new(staged.as_file_mut());
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .unix_permissions(0o600);
        let mut add = |name: &str, bytes: &[u8]| -> Result<()> {
            zip.start_file(name, options)
                .map_err(|_| DbError::Storage)?;
            zip.write_all(bytes)?;
            Ok(())
        };
        let refs = References::read(&self.markdown);
        add("original.md", self.markdown.as_bytes())?;
        add("note.md", refs.portable().as_bytes())?;
        let mut issues = Vec::new();
        let mut available = FRAME_BUDGET;
        let frames = refs.frames().collect::<Vec<_>>();
        for &digest in &frames {
            if !active() {
                return Err(DbError::Stale);
            }
            match frame_bytes(&root, &self.doc.card, digest) {
                Ok(None) => issues.push(FrameIssue::Missing(digest.to_owned())),
                Err(DbError::Corrupt) => issues.push(FrameIssue::Damaged(digest.to_owned())),
                Err(err) => return Err(err),
                Ok(Some(bytes)) => {
                    available = available.checked_sub(bytes.len()).ok_or(DbError::Limit)?;
                    add(&format!("attachments/{digest}.jpg"), &bytes)?;
                }
            }
        }
        #[derive(Serialize)]
        struct Summary<'a> {
            revision: u64,
            original_sha256: &'a str,
            legacy_media_sha256: Option<&'a str>,
            frames: Vec<&'a str>,
            issues: &'a [FrameIssue],
        }
        add(
            "note.json",
            &encode(&Summary {
                revision: self.revision,
                original_sha256: &self.doc.digest,
                legacy_media_sha256: self.doc.card.legacy_digest.as_deref(),
                frames,
                issues: &issues,
            })?,
        )?;
        zip.finish().map_err(|_| DbError::Storage)?;
        let _guard = db.profile().publish_guard()?;
        persist_new(staged, &target, || {
            self.verify(db)?;
            if works(db)? != root || export_destination(db, path)? != target || !active() {
                return Err(DbError::Stale);
            }
            Ok(())
        })?;
        Ok(issues)
    }
}

impl Card {
    fn selection(
        &self,
        session: u64,
        revision: u64,
        draft: Option<NoteId>,
    ) -> Option<AppendTarget> {
        let media = match self.target() {
            NoteTarget::Unmatched(_) => return None,
            NoteTarget::General => None,
            NoteTarget::Media(key) => Some(key),
        };
        Some(AppendTarget {
            profile: ProfileId(self.profile),
            session,
            note: self.id.0,
            draft: draft.map(|id| id.0),
            caret: None,
            revision,
            media,
        })
    }

    fn appended(
        &self,
        db: &Database<'_>,
        mut body: String,
        target: AppendTarget,
        item: Addition,
    ) -> Result<String> {
        let attachment = match &item {
            Addition::Frame { jpeg, .. } if jpeg.len() > IMAGE_LIMIT => return Err(DbError::Limit),
            Addition::Frame { jpeg, .. } => Some(sha(jpeg)),
            _ => None,
        };
        let fragment = item
            .fragment(target, attachment.as_deref())
            .ok_or(DbError::Invalid)?;
        let pos = target.caret.unwrap_or(body.len());
        if !body.is_char_boundary(pos)
            || (body[..pos].ends_with('\r') && body[pos..].starts_with('\n'))
        {
            return Err(DbError::Invalid);
        }
        let prefix = if pos == 0 { "" } else { "\n\n" };
        let suffix = if pos == body.len() { "" } else { "\n\n" };
        if body.len() + prefix.len() + fragment.len() + suffix.len() > NOTE_BYTES {
            return Err(DbError::Limit);
        }
        body.insert_str(pos, &format!("{prefix}{fragment}{suffix}"));
        if let (Addition::Frame { jpeg, .. }, Some(digest)) = (item, attachment) {
            if !References::read(&body).frames().any(|id| id == digest) {
                return Err(DbError::Invalid);
            }
            verify_jpeg(&digest, &jpeg)?;
            publish_immutable(db, &self.frame_name(&digest), &jpeg, Some(self.assets))?;
        }
        Ok(body)
    }
}

impl Note {
    pub fn append_target(&self) -> Option<AppendTarget> {
        self.doc.card.selection(self.session, self.revision, None)
    }
}

impl Draft {
    /// Only a checkpoint that still matches the editor can receive an insertion.
    pub fn append_target(&self, db: &Database<'_>) -> Result<AppendTarget> {
        check_session(db, self.session)?;
        let revision = self.checkpoint_revision.ok_or(DbError::Conflict)?;
        let key = self.checkpoint.key();
        let row = db
            .get(Collection::NoteDrafts, &key)?
            .ok_or(DbError::Conflict)?;
        if row.revision != revision
            || !matches!(
                Checkpoint::read(db, &key, &row)?,
                Checkpoint::Open { card, base, text, .. }
                    if card == self.card && base == self.base && text == self.markdown
            )
        {
            return Err(DbError::Conflict);
        }
        self.card
            .selection(self.session, revision, Some(self.checkpoint))
            .ok_or(DbError::Invalid)
    }

    /// Capture a collapsed selection after composition has finished. Moving
    /// it while the player captures a frame invalidates this choice.
    pub fn insertion_target(&self, db: &Database<'_>, caret: usize) -> Result<AppendTarget> {
        let target = self.append_target(db)?;
        if target.media.is_none()
            || !self.markdown.is_char_boundary(caret)
            || (self.markdown[..caret].ends_with('\r') && self.markdown[caret..].starts_with('\n'))
        {
            return Err(DbError::Invalid);
        }
        Ok(AppendTarget {
            caret: Some(caret),
            ..target
        })
    }

    /// Update this editor only after its exact recovery checkpoint has been
    /// committed. Saving afterwards preserves the inserted text and images.
    pub fn insert(
        &mut self,
        db: &mut Database<'_>,
        target: AppendTarget,
        caret: usize,
        item: Addition,
    ) -> Result<u64> {
        if self.insertion_target(db, caret)? != target {
            return Err(DbError::Conflict);
        }
        let (revision, body) = db.apply_addition(target, item)?;
        self.markdown = body;
        self.checkpoint_revision = Some(revision);
        Ok(revision)
    }
}

impl Database<'_> {
    /// Final synchronous effect of a reviewed append. A conflict cannot
    /// silently choose another document or fork a copy. Returning only a
    /// revision prevents the sending plugin from seeing any existing text.
    pub fn append_note(&mut self, target: AppendTarget, item: Addition) -> Result<u64> {
        if target.caret.is_some() {
            return Err(DbError::Invalid);
        }
        self.apply_addition(target, item)
            .map(|(revision, _)| revision)
    }

    fn apply_addition(&mut self, target: AppendTarget, item: Addition) -> Result<(u64, String)> {
        check_session(self, target.session)?;
        if target.profile.0 != self.profile_id() {
            return Err(DbError::Stale);
        }
        let id = NoteId(target.note);
        if let Some(draft) = target.draft {
            let checkpoint = NoteId(draft);
            let key = checkpoint.key();
            let row = self
                .get(Collection::NoteDrafts, &key)?
                .ok_or(DbError::Conflict)?;
            if row.revision != target.revision {
                return Err(DbError::Conflict);
            }
            let Checkpoint::Open {
                card, base, text, ..
            } = Checkpoint::read(self, &key, &row)?
            else {
                return Err(DbError::Conflict);
            };
            if card.selection(self.session_id(), row.revision, Some(checkpoint))
                != Some(AppendTarget {
                    caret: None,
                    ..target
                })
            {
                return Err(DbError::Conflict);
            }
            let prior = self.get(Collection::Notes, &id.key())?;
            if prior.as_ref().map(|r| r.revision) != base {
                return Err(DbError::Conflict);
            }
            if let Some(row) = prior {
                let doc = Document::read(self, &id.key(), &row)?;
                if doc.card != card {
                    return Err(DbError::Conflict);
                }
                doc.contents(self)?;
            }
            let text = card.appended(self, text, target, item)?;
            let encoded = encode(&Checkpoint::Open {
                id: checkpoint,
                card,
                base,
                text: text.clone(),
            })?;
            let revision = self.commit(
                target.session,
                &[Change {
                    collection: Collection::NoteDrafts,
                    key: &key,
                    expected: Some(target.revision),
                    value: &encoded,
                }],
            )?;
            return Ok((revision, text));
        }

        let note = self.note(id)?;
        if note.append_target() != Some(target) {
            return Err(DbError::Conflict);
        }
        for (key, row) in self.list(Collection::NoteDrafts, "")? {
            if matches!(Checkpoint::read(self, &key, &row)?, Checkpoint::Open { card, .. } if card.id == id)
            {
                return Err(DbError::Conflict);
            }
        }
        let card = &note.doc.card;
        let body = card.appended(self, note.markdown.clone(), target, item)?;
        let doc = Document {
            card: card.clone(),
            digest: sha(body.as_bytes()),
        };
        let value = encode(&doc)?;
        publish_immutable(self, &doc.file_name(), body.as_bytes(), None)?;
        note.verify(self)?;
        doc.contents(self)?;
        let revision = self.commit(
            target.session,
            &[Change {
                collection: Collection::Notes,
                key: &id.key(),
                expected: Some(target.revision),
                value: &value,
            }],
        )?;
        Ok((revision, body))
    }
}
