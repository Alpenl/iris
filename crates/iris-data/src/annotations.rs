//! One profile writer for marks and drafts. Committed Markdown and original
//! JPEGs are immutable files. Their SQLite entries can never replace the files.
mod recovery;
use crate::{
    db::{Change, Collection, Database, DbError, Record},
    library::LibraryIndex,
};
use iris_base::{
    bounded_json, fs_util,
    rt::CancelToken,
    text::{CaseInsensitiveNeedle, has_control_or_bidi, hex_encode},
};
use iris_core::{
    annotations::{
        Addition, AppendTarget, ColorLabel, Mark, MarkChange, NOTE_BYTES, NoteTarget, PhotoFilter,
        PhotoMarks, References,
    },
    history::valid_digest,
    library::{ContentId, ContentRevision, Location, MediaKey, ProfileId},
};
pub use recovery::Original;
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::Write as _,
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

fn has_frame_ref(markdown: &str, digest: &str) -> bool {
    References::read(markdown).frames().any(|n| n == digest)
}
fn change<'a>(
    collection: Collection,
    key: &'a str,
    expected: Option<u64>,
    value: &'a [u8],
) -> Change<'a> {
    Change {
        collection,
        key,
        expected,
        value,
    }
}
fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    bounded_json::encode(value, JSON_LIMIT).map_err(|_| DbError::Limit)
}
pub(crate) fn mark_key(media: MediaKey) -> String {
    format!("{}.{}", media.content.0, media.revision.0)
}
pub(crate) fn sha(bytes: &[u8]) -> String {
    hex_encode(digest::digest(&digest::SHA256, bytes).as_ref())
}
pub(crate) fn verify_jpeg(expected: &str, bytes: &[u8]) -> Result<()> {
    decode_frame(expected, bytes).map(drop)
}
fn valid_caret(body: &str, pos: usize) -> bool {
    body.is_char_boundary(pos) && !(body[..pos].ends_with('\r') && body[pos..].starts_with('\n'))
}

fn decode_bytes<T: DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<T> {
    bounded_json::decode_exact(bytes, JSON_LIMIT).map_err(|_| DbError::Corrupt)
}

fn publish_doc(
    db: &Database<'_>,
    card: Card,
    markdown: &str,
    publication: &mut Publication<'_>,
) -> Result<(Document, Vec<u8>)> {
    let doc = Document {
        card,
        digest: sha(markdown.as_bytes()),
    };
    let index = encode(&doc)?;
    publish_immutable(db, &doc.file_name(), markdown.as_bytes(), None, publication)?;
    Ok((doc, index))
}

fn decode_picture(
    db: &Database<'_>,
    card: &Card,
    digest: &str,
) -> Result<Option<image::RgbaImage>> {
    Ok(read_frame(&db.profile().works_dir()?, card, digest)?.map(|(_, p)| p.into_rgba8()))
}

fn load_open_checkpoint(
    db: &Database<'_>,
    id: NoteId,
    expected_rev: u64,
) -> Result<(Card, Option<u64>, String)> {
    let key = id.key();
    let row = db
        .get(Collection::NoteDrafts, &key)?
        .filter(|r| r.revision == expected_rev)
        .ok_or(DbError::Conflict)?;
    match Checkpoint::checked_bytes(db.profile_id(), &key, &row.value)? {
        Checkpoint::Open {
            card, base, text, ..
        } => Ok((card, base, text)),
        Checkpoint::Saved(_) => Err(DbError::Conflict),
    }
}

fn verify_note_card(db: &Database<'_>, key: &str, card: &Card, row: &Record) -> Result<Document> {
    let doc = Document::checked_bytes(db.profile_id(), key, &row.value)?;
    if doc.card != *card {
        return Err(DbError::Conflict);
    }
    doc.contents(db)?;
    Ok(doc)
}

fn fast_decode_marks(revision: u64, bytes: &[u8]) -> Option<(PhotoMarks, [u64; 3])> {
    use crate::db::{json_bool, json_plain_str, json_u64};
    let (r, rest) = json_u64(bytes.strip_prefix(b"{\"rating\":")?)?;
    let rest = rest.strip_prefix(b",\"color\":")?;
    let (color, rest) = if let Some(after) = rest.strip_prefix(b"null") {
        (None, after)
    } else {
        let (label, after) = json_plain_str(rest)?;
        (Some(ColorLabel::parse(label)?), after)
    };
    let (rejected, rest) = json_bool(rest.strip_prefix(b",\"rejected\":")?)?;
    let (v0, rest) = json_u64(rest.strip_prefix(b",\"versions\":[")?)?;
    let (v1, rest) = json_u64(rest.strip_prefix(b",")?)?;
    let (v2, rest) = json_u64(rest.strip_prefix(b",")?)?;
    (rest == b"]}" && v0 <= revision && v1 <= revision && v2 <= revision)
        .then(|| PhotoMarks::new(u8::try_from(r).ok()?, color, rejected))
        .flatten()
        .map(|m| (m, [v0, v1, v2]))
}

pub(crate) fn decode_marks_row(revision: u64, bytes: &[u8]) -> Result<(PhotoMarks, [u64; 3])> {
    if let Some(parsed) = fast_decode_marks(revision, bytes) {
        return Ok(parsed);
    }
    let data: StoredMarks = decode_bytes(bytes)?;
    if data.versions.iter().any(|&v| v > revision) {
        return Err(DbError::Corrupt);
    }
    let color = data
        .color
        .as_deref()
        .map(|c| ColorLabel::parse(c).ok_or(DbError::Corrupt))
        .transpose()?;
    Ok((
        PhotoMarks::new(data.rating, color, data.rejected).ok_or(DbError::Corrupt)?,
        data.versions,
    ))
}

fn check_media(db: &Database<'_>, key: MediaKey) -> Result<()> {
    if key.profile.0 != db.profile_id() {
        Err(DbError::Stale)
    } else if key.content.0 == 0 || key.revision.0 == 0 {
        Err(DbError::Invalid)
    } else {
        Ok(())
    }
}

fn check_session(db: &Database<'_>, session: u64) -> Result<()> {
    if db.session_id() != session {
        return Err(DbError::Stale);
    }
    db.revision().map(drop)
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
        let v = &mut versions[field(change.target())];
        *v = v.checked_add(1).ok_or(DbError::Limit)?;
        let (key, bytes) = (mark_key(self.media), encode_marks(marks, versions)?);
        let op = self::change(Collection::PhotoMarks, &key, self.revision, &bytes);
        let revision = Some(db.commit(self.session, &[op])?);
        Ok(Self {
            marks,
            versions,
            revision,
            ..self
        })
    }
}

pub(crate) fn encode_marks(marks: PhotoMarks, versions: [u64; 3]) -> Result<Vec<u8>> {
    let color = marks.color().map(|c| c.as_str().to_owned());
    encode(&StoredMarks {
        rating: marks.rating(),
        color,
        rejected: marks.rejected(),
        versions,
    })
}

impl Database<'_> {
    pub fn photo_marks(&self, media: MediaKey) -> Result<MarkSnapshot> {
        check_media(self, media)?;
        let (revision, marks, versions) =
            match self.get(Collection::PhotoMarks, &mark_key(media))? {
                None => (None, PhotoMarks::default(), [0; 3]),
                Some(row) => {
                    let (v, vers) = decode_marks_row(row.revision, &row.value)?;
                    (Some(row.revision), v, vers)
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
        filter.valid().then_some(()).ok_or(DbError::Invalid)?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        check_media(self, candidates[0])?;
        self.check_live()?;
        let default_matches = filter.matches(PhotoMarks::default());
        let mut by_key = None;
        if candidates.len() >= 64 {
            let cap = i64::try_from(candidates.len()).unwrap_or(i64::MAX - 1) + 1;
            let dense_cap = (candidates.len() * 2 + 1).min(262_145);
            let mut stmt = self.conn_for_read().prepare_cached(
                "SELECT key, revision, value FROM records WHERE collection=?1 LIMIT ?2",
            )?;
            let mut rows = stmt.query(rusqlite::params![Collection::PhotoMarks as i64, cap])?;
            let (mut dense, mut overflow, mut count) = (Vec::new(), HashMap::new(), 0i64);
            while let Some(row) = rows.next()? {
                if count == 0 {
                    dense.resize(dense_cap, 0u8);
                }
                count += 1;
                if count >= cap {
                    break;
                }
                let key = row.get_ref(0)?.as_str().map_err(|_| DbError::Corrupt)?;
                if let Some((c, rest)) = crate::db::json_u64(key.as_bytes()).filter(|&(c, _)| c > 0)
                    && let Some(rest) = rest.strip_prefix(b".")
                    && let Some((r, b"")) = crate::db::json_u64(rest).filter(|&(r, _)| r > 0)
                {
                    let raw_rev = row.get_ref(1)?.as_i64().map_err(|_| DbError::Corrupt)?;
                    let rev = crate::db::from_sql_int(raw_rev)?;
                    let blob = row.get_ref(2)?.as_blob().map_err(|_| DbError::Corrupt)?;
                    let res = decode_marks_row(rev, blob).map(|v| filter.matches(v.0));
                    if r == 1 && (c as usize) < dense_cap {
                        dense[c as usize] = res.as_ref().map_or(3, |&hit| 1 + u8::from(hit));
                        if res.is_err() {
                            overflow.insert((c, 1), res);
                        }
                    } else {
                        overflow.insert((c, r), res);
                    }
                }
            }
            drop(rows);
            drop(stmt);
            if count == 0 {
                for &m in candidates {
                    check_media(self, m)?;
                }
                self.check_live()?;
                return Ok(if default_matches {
                    candidates.to_vec()
                } else {
                    Vec::new()
                });
            }
            if count < cap {
                by_key = Some((dense, overflow));
            }
        }
        let p_sql = "SELECT revision, value FROM records WHERE collection=?1 AND key=?2";
        let mut stmt = by_key
            .is_none()
            .then(|| self.conn_for_read().prepare_cached(p_sql))
            .transpose()?;
        let (mut matches, mut key) = (Vec::new(), String::with_capacity(44));
        for &media in candidates {
            check_media(self, media)?;
            let hit = if let Some((dense, overflow)) = &by_key {
                let (c, r) = (media.content.0, media.revision.0);
                if r == 1 && (c as usize) < dense.len() {
                    match dense[c as usize] {
                        0 => default_matches,
                        1 => false,
                        2 => true,
                        _ => overflow[&(c, 1)]?,
                    }
                } else {
                    overflow
                        .get(&(c, r))
                        .copied()
                        .transpose()?
                        .unwrap_or(default_matches)
                }
            } else {
                key.clear();
                let _ = write!(&mut key, "{}.{}", media.content.0, media.revision.0);
                let mut rows = stmt
                    .as_mut()
                    .unwrap()
                    .query(rusqlite::params![Collection::PhotoMarks as i64, &key])?;
                match rows.next()? {
                    None => default_matches,
                    Some(r) => {
                        let rev = crate::db::from_sql_int(r.get(0).map_err(|_| DbError::Corrupt)?)?;
                        let blob = r.get_ref(1)?.as_blob().map_err(|_| DbError::Corrupt)?;
                        filter.matches(decode_marks_row(rev, blob)?.0)
                    }
                }
            };
            if hit {
                matches.push(media);
            }
        }
        self.check_live()?;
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
        self.replay(
            db,
            self.cursor.checked_sub(1).ok_or(DbError::Invalid)?,
            true,
        )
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
        let bad = self.profile != profile
            || self.media.is_some_and(|(c, r)| c == 0 || r == 0)
            || self
                .legacy_digest
                .as_deref()
                .is_some_and(|v| !valid_digest(v))
            || self.conflict_of == Some(self.id)
            || (self.conflict_of.is_none() && self.assets != self.id);
        (!bad).then_some(()).ok_or(DbError::Corrupt)
    }

    fn target(&self) -> NoteTarget {
        match (self.media, &self.legacy_digest) {
            (Some((c, r)), _) => NoteTarget::Media(MediaKey {
                profile: ProfileId(self.profile),
                content: ContentId(c),
                revision: ContentRevision(r),
            }),
            (None, Some(k)) => NoteTarget::Unmatched(k.clone()),
            (None, None) => NoteTarget::General,
        }
    }

    fn frame_name(&self, digest: &str) -> String {
        format!("{}-{digest}.jpg", self.assets.key())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    card: Card,
    digest: String,
}

impl Document {
    fn checked_bytes(profile: u64, key: &str, bytes: &[u8]) -> Result<Self> {
        let doc: Self = decode_bytes(bytes)?;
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
        self.contents_in(&existing_works_for_read(db)?)
    }

    fn contents_in(&self, works_root: &Path) -> Result<String> {
        let path = works_root.join(self.file_name());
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

    fn verified_stamp(&self, db: &Database<'_>) -> Result<(PathBuf, fs_util::FileStamp)> {
        let root = existing_works_for_read(db)?;
        let path = root.join(self.file_name());
        crate::profile::single_file(&path)
            .map_err(|_| DbError::Corrupt)?
            .ok_or(DbError::Corrupt)?;
        let (text, stamp) = fs_util::read_stamped_utf8_bounded(&path, NOTE_BYTES)
            .map_err(|_| DbError::Corrupt)?
            .ok_or(DbError::Corrupt)?;
        if sha(text.as_bytes()) != self.digest {
            return Err(DbError::Corrupt);
        }
        fs_util::FileStamp::verify(&path, Some(&stamp)).map_err(|_| DbError::Stale)?;
        Ok((path, stamp))
    }
}

fn verify_work_stamps(
    profile: &crate::Profile,
    files: &[(PathBuf, fs_util::FileStamp)],
) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let root = profile
        .validated_works_dir()
        .map_err(|_| DbError::Stale)?
        .ok_or(DbError::Stale)?;
    for (path, stamp) in files {
        if path.parent() != Some(root.as_path()) {
            return Err(DbError::Stale);
        }
        crate::profile::single_file(path)
            .map_err(|_| DbError::Stale)?
            .ok_or(DbError::Stale)?;
        fs_util::FileStamp::verify(path, Some(stamp)).map_err(|_| DbError::Stale)?;
    }
    Ok(())
}

fn existing_works_for_read(db: &Database<'_>) -> Result<PathBuf> {
    // A preview of a damaged index must not recreate a missing directory.
    db.profile().root()?;
    db.profile()
        .validated_works_dir()
        .map_err(|_| DbError::Corrupt)?
        .ok_or(DbError::Corrupt)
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
    fn draft(self, session: u64, revision: u64) -> Option<Draft> {
        let Self::Open {
            id,
            card,
            base,
            text,
        } = self
        else {
            return None;
        };
        Some(Draft {
            session,
            checkpoint: id,
            checkpoint_revision: Some(revision),
            card,
            base,
            markdown: text,
        })
    }

    fn checked_bytes(profile: u64, key: &str, bytes: &[u8]) -> Result<Self> {
        let value: Self = decode_bytes(bytes)?;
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
            let doc = Document::checked_bytes(profile, key, &record.value)?;
            let name = doc.file_name();
            let text = read_text(&name)?;
            if text.len() > NOTE_BYTES || sha(text.as_bytes()) != doc.digest {
                return Err(DbError::Corrupt);
            }
            (doc.card, Some(name), text)
        }
        Collection::NoteDrafts => match Checkpoint::checked_bytes(profile, key, &record.value)? {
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
    pub fn append_target(&self) -> Option<AppendTarget> {
        self.doc.card.selection(self.session, self.revision, None)
    }
    pub fn export(&self, db: &Database<'_>, path: &Path) -> Result<Vec<FrameIssue>> {
        self.export_checked(db, path, || true)
    }

    /// A read-only preview can request only an image referenced in this
    /// verified revision. Missing and damaged files are distinct outcomes.
    pub fn frame(&self, db: &Database<'_>, digest: &str) -> Result<Option<Vec<u8>>> {
        self.verify(db)?;
        has_frame_ref(&self.markdown, digest)
            .then_some(())
            .ok_or(DbError::Invalid)?;
        Ok(read_frame(&db.profile().works_dir()?, &self.doc.card, digest)?.map(|(b, _)| b))
    }

    /// Decode one saved occurrence. No caller-supplied path or digest can
    /// select another note's attachment. Verify the same revision as export.
    pub fn frame_image(&self, db: &Database<'_>, index: usize) -> Result<Option<image::RgbaImage>> {
        self.verify(db)?;
        let lines = References::lines(&self.markdown);
        decode_picture(
            db,
            &self.doc.card,
            lines.frames.get(index).ok_or(DbError::Invalid)?.2,
        )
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
        verify_note_ref(db, self.session, self.revision, &self.doc)
    }
}

fn verify_note_ref(db: &Database<'_>, session: u64, revision: u64, doc: &Document) -> Result<()> {
    check_session(db, session)?;
    let cur = db.note(doc.card.id)?;
    (cur.revision == revision && cur.doc.card == doc.card && cur.doc.digest == doc.digest)
        .then_some(())
        .ok_or(DbError::Conflict)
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
        (markdown.len() <= NOTE_BYTES)
            .then_some(())
            .ok_or(DbError::Limit)?;
        let verified = source
            .filter(|(_, uri)| !uri.trim().is_empty() && !has_control_or_bidi(uri))
            .map(|(key, uri)| (key, sha(uri.as_bytes())));
        let target = NoteTarget::imported(stem, verified.as_ref().map(|(k, d)| (*k, d.as_str())))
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
    /// Export the exact revision held by this editor. Re-reading by ID alone
    /// could disclose another window's work after a file picker was opened.
    pub fn saved_note(&self, db: &Database<'_>) -> Result<Note> {
        check_session(db, self.session)?;
        let revision = self.base.ok_or(DbError::Stale)?;
        let note = db.note(self.id())?;
        if note.revision != revision || note.doc.card != self.card || note.markdown != self.markdown
        {
            return Err(DbError::Stale);
        }
        Ok(note)
    }

    /// Identifies the stored checkpoint. `None` before the first one.
    pub fn revision(&self) -> Option<u64> {
        self.checkpoint_revision
    }

    /// Distinguishes independently recoverable edits of the same note.
    pub fn checkpoint_id(&self) -> NoteId {
        self.checkpoint
    }

    pub fn base_revision(&self) -> Option<u64> {
        self.base
    }

    // The frozen client has exactly one document per stem. Reuse that
    // identity within this destination even after a process interruption.
    // Ordinary editor drafts and their conflict copies keep random IDs.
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

    /// An explicitly reviewed re-import keeps both the edited note and its
    /// attachments independent. The same text and binding select the same copy
    /// after a crash, even if the original has since been edited again.
    pub(crate) fn legacy_copy(&mut self) {
        let mut hash = digest::Context::new(&digest::SHA256);
        hash.update(b"iris legacy note copy");
        hash.update(&self.card.id.0);
        let (content, revision) = self.card.media.unwrap_or_default();
        hash.update(&content.to_be_bytes());
        hash.update(&revision.to_be_bytes());
        hash.update(self.markdown.as_bytes());
        self.card.conflict_of = Some(self.card.id);
        self.card
            .id
            .0
            .copy_from_slice(&hash.finish().as_ref()[..16]);
        self.card.assets = self.card.id;
    }

    pub(crate) fn existing_import(&self, db: &Database<'_>) -> Result<bool> {
        check_session(db, self.session)?;
        let key = self.card.id.key();
        let Some(row) = db.get(Collection::Notes, &key)? else {
            return Ok(false);
        };
        let doc = Document::checked_bytes(db.profile_id(), &key, &row.value)?;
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
        let (doc, index) = publish_doc(
            db,
            self.card.clone(),
            &self.markdown,
            &mut Publication::default(),
        )?;
        let root = db.profile().works_dir()?;
        let mut files = Vec::new();
        for digest in frames {
            let path = root.join(doc.card.frame_name(digest));
            crate::profile::single_file(&path)
                .map_err(|_| DbError::Corrupt)?
                .ok_or(DbError::Stale)?;
            let (bytes, stamp) = fs_util::read_stamped_file_bounded(&path, IMAGE_LIMIT)
                .map_err(|err| match err.kind() {
                    io::ErrorKind::InvalidInput | io::ErrorKind::IsADirectory => DbError::Corrupt,
                    _ => DbError::from(err),
                })?
                .ok_or(DbError::Stale)?;
            decode_frame(digest, &bytes)?;
            fs_util::FileStamp::verify(&path, Some(&stamp)).map_err(|_| DbError::Stale)?;
            files.push((path, stamp));
        }
        files.push(doc.verified_stamp(db)?);
        let key = self.card.id.key();
        let profile = db.profile();
        db.commit_checked(
            self.session,
            &[change(Collection::Notes, &key, None, &index)],
            || {
                preflight()?;
                verify_work_stamps(profile, &files)
            },
        )?;
        Ok(())
    }

    /// Saving a second recovery of the same draft never steals the first
    /// editor's newer checkpoint. Keep the caller's text on every error.
    pub fn checkpoint(&mut self, db: &mut Database<'_>) -> Result<()> {
        self.checkpoint_checked(db, || Ok(()))
    }

    pub fn checkpoint_checked(
        &mut self,
        db: &mut Database<'_>,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        check_session(db, self.session)?;
        (self.markdown.len() <= NOTE_BYTES)
            .then_some(())
            .ok_or(DbError::Limit)?;
        let (mut id, mut expected) = (self.checkpoint, self.checkpoint_revision);
        let key = id.key();
        let cur = db.get(Collection::NoteDrafts, &key)?;
        let same = match cur {
            Some(row) if Some(row.revision) == expected => {
                match Checkpoint::checked_bytes(db.profile_id(), &key, &row.value) {
                    Ok(Checkpoint::Open {
                        card, base, text, ..
                    }) if card == self.card && base == self.base => {
                        // Saving an already durable draft need not advance its
                        // revision before the final authorization check.
                        if text == self.markdown {
                            return check();
                        }
                        true
                    }
                    Ok(Checkpoint::Saved(note)) => note == self.card.id,
                    _ => false,
                }
            }
            Some(_) => false,
            None => expected.is_none(),
        };
        if !same {
            (id, expected) = (NoteId::fresh()?, None);
        }
        self.write_checkpoint(db, id, expected, check)
    }

    fn write_checkpoint(
        &mut self,
        db: &mut Database<'_>,
        id: NoteId,
        expected: Option<u64>,
        preflight: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let cp = Checkpoint::Open {
            id,
            card: self.card.clone(),
            base: self.base,
            text: self.markdown.clone(),
        };
        let (key, bytes) = (id.key(), encode(&cp)?);
        let rev = db.commit_checked(
            self.session,
            &[change(Collection::NoteDrafts, &key, expected, &bytes)],
            preflight,
        )?;
        (self.checkpoint, self.checkpoint_revision) = (id, Some(rev));
        Ok(())
    }

    /// Remove this editor's own open checkpoint if it is still at the exact
    /// revision and card/base held by this draft, leaving `Saved` receipts and
    /// other editors' checkpoints untouched.
    pub fn discard_checkpoint(&mut self, db: &mut Database<'_>) -> Result<()> {
        check_session(db, self.session)?;
        if db.is_read_only() {
            return Err(DbError::ReadOnly);
        }
        if let Some(expected) = self.checkpoint_revision {
            let key = self.checkpoint.key();
            if let Some(row) = db.get(Collection::NoteDrafts, &key)?
                && row.revision == expected
                && matches!(
                    Checkpoint::checked_bytes(db.profile_id(), &key, &row.value),
                    Ok(Checkpoint::Open { card, base, .. })
                        if card == self.card && base == self.base
                )
            {
                db.delete_keys(self.session, &[(Collection::NoteDrafts, key)])?;
            }
            self.checkpoint_revision = None;
        }
        Ok(())
    }

    /// Explicit recovery even if the original has disappeared, changed
    /// outside the app, or uses a newer index format. No old row is replaced.
    pub fn save_as_copy(&mut self, db: &mut Database<'_>) -> Result<Note> {
        self.save_inner(db, true, &mut Publication::default())
    }

    pub fn save(&mut self, db: &mut Database<'_>) -> Result<Note> {
        self.save_inner(db, false, &mut Publication::default())
    }

    pub fn save_checked(
        &mut self,
        db: &mut Database<'_>,
        check: impl Fn() -> Result<()>,
    ) -> Result<Note> {
        Publication::guarded(db, &check, |db, files| self.save_inner(db, false, files))
    }

    fn save_inner(
        &mut self,
        db: &mut Database<'_>,
        copy: bool,
        files: &mut Publication<'_>,
    ) -> Result<Note> {
        check_session(db, self.session)?;
        files.check()?;
        // Persist the unsaved text first. Crashing after publishing a file
        // but before committing its index leaves both recoverable. A new,
        // empty document has no text to recover if its grant expires.
        if !self.markdown.is_empty() || self.base.is_some() || self.checkpoint_revision.is_some() {
            self.checkpoint_checked(db, || files.check())?;
        }
        let mut card = self.card.clone();
        let key = card.id.key();
        let current = if copy {
            None
        } else {
            db.get(Collection::Notes, &key)?
        };
        let previous = current
            .as_ref()
            .map(|row| verify_note_card(db, &key, &card, row))
            .transpose()?;
        let mut expected = self.base;
        if copy || current.as_ref().map(|row| row.revision) != self.base {
            card.conflict_of = Some(card.id);
            card.id = NoteId::fresh()?;
            expected = None;
        }
        let (doc, index) = publish_doc(db, card, &self.markdown, files)?;
        let receipt = encode(&Checkpoint::Saved(doc.card.id))?;
        let mut verified = Vec::with_capacity(2);
        if let Some(old) = &previous {
            verified.push(old.verified_stamp(db)?);
        }
        verified.push(doc.verified_stamp(db)?);
        let (dk, ck) = (doc.card.id.key(), self.checkpoint.key());
        let ops = [
            change(Collection::Notes, &dk, expected, &index),
            change(
                Collection::NoteDrafts,
                &ck,
                self.checkpoint_revision,
                &receipt,
            ),
        ];
        let profile = db.profile();
        let revision = db.commit_checked(self.session, &ops, || {
            files.check()?;
            verify_work_stamps(profile, &verified)
        })?;
        self.card = doc.card.clone();
        (self.base, self.checkpoint_revision) = (Some(revision), Some(revision));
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
        has_frame_ref(&self.markdown, digest)
            .then_some(())
            .ok_or(DbError::Invalid)?;
        verify_jpeg(digest, bytes)?;
        publish_immutable(
            db,
            &self.card.frame_name(digest),
            bytes,
            Some(self.card.assets),
            &mut Publication::default(),
        )
        .map(drop)
    }

    /// Validate session, digest and works root on the profile writer, returning
    /// an off-writer token that reads and decodes the JPEG cooperatively.
    pub fn prepare_picture(&self, db: &Database<'_>, digest: &str) -> Result<PreparedPicture> {
        check_session(db, self.session)?;
        valid_digest(digest).then_some(()).ok_or(DbError::Invalid)?;
        Ok(PreparedPicture {
            root: db.profile().works_dir()?,
            card: self.card.clone(),
            digest: digest.to_owned(),
        })
    }

    /// The editor can hold a newer text than this draft, so the digest need
    /// not be referenced here. Only this note's own pictures can be selected.
    pub fn picture(&self, db: &Database<'_>, digest: &str) -> Result<Option<image::RgbaImage>> {
        self.prepare_picture(db, digest)?
            .decode(&CancelToken::new())
    }
}

/// Verified off-writer handle to read and decode one note attachment without
/// holding the profile writer thread.
pub struct PreparedPicture {
    root: PathBuf,
    card: Card,
    digest: String,
}

impl PreparedPicture {
    pub fn decode(self, cancel: &CancelToken) -> Result<Option<image::RgbaImage>> {
        (!cancel.is_cancelled())
            .then_some(())
            .ok_or(DbError::Stale)?;
        let Some(bytes) = read_frame_bytes(&self.root, &self.card, &self.digest)? else {
            return Ok(None);
        };
        (!cancel.is_cancelled())
            .then_some(())
            .ok_or(DbError::Stale)?;
        let image = decode_frame(&self.digest, &bytes)?.into_rgba8();
        (!cancel.is_cancelled())
            .then_some(())
            .ok_or(DbError::Stale)?;
        Ok(Some(image))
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

#[derive(Default)]
pub struct DraftRecovery {
    pub open: Vec<Draft>,
    pub damaged_rows: usize,
}

fn note_is_damaged(
    profile: u64,
    key: &str,
    bytes: &[u8],
    works_dir: Option<&Path>,
) -> Result<bool> {
    let Ok(doc) = Document::checked_bytes(profile, key, bytes) else {
        return Ok(true);
    };
    let Some(dir) = works_dir else {
        // `validated_works_dir()` returned `Ok(None)`, meaning `works/` is truly absent on disk.
        return Ok(true);
    };
    let path = dir.join(doc.file_name());
    match crate::profile::single_file(&path) {
        Ok(Some(_)) => {}
        Ok(None) => return Ok(true),
        Err(err) if err.kind() == io::ErrorKind::InvalidInput => return Ok(true),
        Err(err) => return Err(err.into()),
    }
    let text = match fs_util::read_regular_utf8_bounded(&path, NOTE_BYTES) {
        Ok(Some(text)) => text,
        Ok(None) => return Ok(true),
        Err(err) if err.kind() == io::ErrorKind::InvalidData => return Ok(true),
        Err(err) => return Err(err.into()),
    };
    Ok(sha(text.as_bytes()) != doc.digest)
}

struct DamagedNotes {
    works_dir: Option<PathBuf>,
    keys: Vec<(Collection, String)>,
}

impl Database<'_> {
    pub fn note(&self, id: NoteId) -> Result<Note> {
        let key = id.key();
        let record = self.get(Collection::Notes, &key)?.ok_or(DbError::Invalid)?;
        let doc = Document::checked_bytes(self.profile_id(), &key, &record.value)?;
        let markdown = doc.contents(self)?;
        Ok(Note {
            session: self.session_id(),
            revision: record.revision,
            doc,
            markdown,
        })
    }

    /// Retire one damaged `Collection::Notes` index entry whose original work
    /// file or index record is definitively corrupt/missing, leaving all disk
    /// files intact. Fails closed on invalid/unreadable `works/` or healthy notes.
    pub fn retire_damaged_note(&mut self, id: NoteId) -> Result<bool> {
        if self.is_read_only() {
            return Err(DbError::ReadOnly);
        }
        self.profile().root()?;
        let works_dir = self.profile().validated_works_dir()?;
        let key = id.key();
        let Some(record) = self.get(Collection::Notes, &key)? else {
            return Ok(false);
        };
        if !note_is_damaged(self.profile_id(), &key, &record.value, works_dir.as_deref())? {
            return Err(DbError::Invalid);
        }
        self.profile().root()?;
        if self.profile().validated_works_dir()? != works_dir {
            return Err(DbError::Stale);
        }
        Ok(self.delete_keys(self.session_id(), &[(Collection::Notes, key)])? > 0)
    }

    fn collect_damaged_notes(&self) -> Result<DamagedNotes> {
        self.profile().root()?;
        let works_dir = self.profile().validated_works_dir()?;
        let profile = self.profile_id();
        let mut keys = Vec::new();
        self.for_each_prefix(Collection::Notes, "", |key, _, bytes| {
            if note_is_damaged(profile, key, bytes, works_dir.as_deref())? {
                keys.push((Collection::Notes, key.to_owned()));
            }
            Ok(())
        })?;
        Ok(DamagedNotes { works_dir, keys })
    }

    /// Count definitively damaged `Collection::Notes` index entries using the
    /// exact fail-closed validation shared with [`Self::retire_all_damaged_notes`].
    pub fn damaged_note_count(&self) -> Result<usize> {
        Ok(self.collect_damaged_notes()?.keys.len())
    }

    /// Atomically retire every damaged `Collection::Notes` index entry (corrupt
    /// index rows or missing/corrupt `.md` originals), preserving healthy notes
    /// and leaving all disk files intact. Fails closed on invalid/unreadable `works/`.
    pub fn retire_all_damaged_notes(&mut self) -> Result<usize> {
        if self.is_read_only() {
            return Err(DbError::ReadOnly);
        }
        let damaged = self.collect_damaged_notes()?;
        if damaged.keys.is_empty() {
            return Ok(0);
        }
        self.profile().root()?;
        if self.profile().validated_works_dir()? != damaged.works_dir {
            return Err(DbError::Stale);
        }
        self.delete_keys(self.session_id(), &damaged.keys)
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

    fn stream_notes(
        &self,
        mut want_doc: impl FnMut(&Document, u64) -> bool,
        mut on_note: impl FnMut(Note),
    ) -> Result<Unreadable> {
        let mut missed = Unreadable::default();
        let (profile, session) = (self.profile_id(), self.session_id());
        let mut works_root: Option<Result<PathBuf>> = None;
        self.for_each_prefix(Collection::Notes, "", |key, revision, bytes| {
            let Ok(doc) = Document::checked_bytes(profile, key, bytes) else {
                missed.damaged_index_rows += 1;
                return Ok(());
            };
            if !want_doc(&doc, revision) {
                return Ok(());
            }
            let text = works_root
                .get_or_insert_with(|| existing_works_for_read(self))
                .as_ref()
                .map_err(|e| *e)
                .and_then(|dir| doc.contents_in(dir));
            match text {
                Ok(markdown) => on_note(Note {
                    session,
                    revision,
                    doc,
                    markdown,
                }),
                Err(DbError::Corrupt) => missed.notes.push(doc.card.id),
                Err(err) => return Err(err),
            }
            Ok(())
        })?;
        if matches!(works_root, Some(Ok(_))) {
            self.profile().root()?;
        }
        Ok(missed)
    }

    /// Every readable saved note containing `query`, in no particular order.
    pub fn visit_notes(&self, query: &str, mut visit: impl FnMut(Note)) -> Result<Unreadable> {
        let needle = CaseInsensitiveNeedle::new(query);
        let mut scratch = String::new();
        self.stream_notes(
            |_, _| true,
            |note| {
                if needle.is_empty() || needle.matches_with_scratch(&note.markdown, &mut scratch) {
                    visit(note);
                }
            },
        )
    }

    /// Notes bound to this file, or whose current text links into it by
    /// digest. Each independent edit appears once, newest first. An edit
    /// replaces only the saved revision from which it actually started.
    pub fn notes_about(&self, media: MediaKey, digest: Option<&str>) -> Result<Vec<Latest>> {
        check_media(self, media)?;
        let searchable_digest = digest.filter(|d| valid_digest(d));
        let matches = |target: NoteTarget, text: &str| {
            target == NoteTarget::Media(media)
                || searchable_digest.is_some_and(|d| {
                    text.contains(d)
                        && References::read(text)
                            .media
                            .iter()
                            .any(|link| link.as_deref() == Some(d))
                })
        };
        let mut drafts = self.drafts()?.open;
        drafts.sort_by_key(|draft| std::cmp::Reverse(draft.revision()));
        let (mut edited, mut found, mut saved) = (HashSet::new(), Vec::new(), Vec::new());
        for draft in drafts {
            if let Some(base) = draft.base {
                edited.insert((draft.id(), base));
            }
            if matches(draft.target(), &draft.markdown) {
                found.push(Latest::Draft(draft));
            }
        }
        self.stream_notes(
            |doc, revision| {
                !edited.contains(&(doc.card.id, revision))
                    && (searchable_digest.is_some()
                        || doc.card.target() == NoteTarget::Media(media))
            },
            |note| {
                if matches(note.target(), &note.markdown) {
                    saved.push(note);
                }
            },
        )?;
        saved.sort_by_key(|note| std::cmp::Reverse(note.revision));
        found.extend(saved.into_iter().map(Latest::Saved));
        Ok(found)
    }

    /// A stale list row follows exactly its own checkpoint or save receipt.
    /// Another window editing the same note cannot redirect this selection.
    pub fn latest_checkpoint(&self, note: NoteId, checkpoint: NoteId) -> Result<Latest> {
        let key = checkpoint.key();
        let row = self
            .get(Collection::NoteDrafts, &key)?
            .ok_or(DbError::Conflict)?;
        let state = Checkpoint::checked_bytes(self.profile_id(), &key, &row.value)?;
        let selected = |id, parent| id == note || parent == Some(note);
        if let Checkpoint::Saved(id) = state {
            let saved = self.note(id)?;
            return selected(saved.id(), saved.conflict_of())
                .then_some(Latest::Saved(saved))
                .ok_or(DbError::Conflict);
        }
        state
            .draft(self.session_id(), row.revision)
            .filter(|d| selected(d.id(), d.conflict_of()))
            .map(Latest::Draft)
            .ok_or(DbError::Conflict)
    }

    pub fn drafts(&self) -> Result<DraftRecovery> {
        let (mut rec, profile, session) = (
            DraftRecovery::default(),
            self.profile_id(),
            self.session_id(),
        );
        self.for_each_prefix(Collection::NoteDrafts, "", |key, rev, bytes| {
            match Checkpoint::checked_bytes(profile, key, bytes) {
                Ok(state) => rec.open.extend(state.draft(session, rev)),
                Err(_) => rec.damaged_rows += 1,
            }
            Ok(())
        })?;
        Ok(rec)
    }

    /// Includes older revisions, interrupted publications and external edits.
    /// Recovery is explicit. An unfamiliar file is never rebound by its name.
    pub fn recoverable_originals(&self) -> Result<Vec<PathBuf>> {
        // Looking for a missing original must not create a works directory.
        let Some(root) = self.profile().validated_works_dir()? else {
            return Ok(Vec::new());
        };
        let profile = self.profile_id();
        let mut indexed = BTreeSet::new();
        self.for_each_prefix(Collection::Notes, "", |key, _, bytes| {
            if let Ok(doc) = Document::checked_bytes(profile, key, bytes)
                && doc.contents_in(&root).is_ok()
            {
                indexed.insert(root.join(doc.file_name()));
            }
            Ok(())
        })?;
        let mut files = Vec::new();
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "md")
                && !indexed.contains(&path)
                && entry.file_type()?.is_file()
            {
                files.push(path);
            }
        }
        self.profile().root()?;
        files.sort();
        Ok(files)
    }

    /// Copy a selected, detached text to a new general draft. Old filenames
    /// cannot authorize media binding or access to a different note's frames.
    pub fn recover_original(&self, path: &Path) -> Result<Draft> {
        self.check_live()?;
        let root = self
            .profile()
            .validated_works_dir()?
            .ok_or(DbError::Invalid)?;
        if path.parent() != Some(root.as_path())
            || !path.extension().is_some_and(|e| e == "md")
            || !path
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_file() && !fs_util::is_symlink_or_reparse(&meta))
        {
            return Err(DbError::Invalid);
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && let Some((id_hex, digest_hex)) =
                name.strip_suffix(".md").and_then(|s| s.split_once('-'))
            && id_hex.len() == 32
            && id_hex
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && valid_digest(digest_hex)
            && let Some(row) = self.get(Collection::Notes, id_hex)?
            && let Ok(doc) = Document::checked_bytes(self.profile_id(), id_hex, &row.value)
            && doc.file_name() == name
            && doc.contents_in(&root).is_ok()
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

/// A cancelled ZIP or Markdown write still owns its handle, but a renamed
/// directory or reused scratch name may designate someone else's file.
struct Staged(Option<NamedTempFile>);

impl Staged {
    fn new(folder: &Path) -> Result<Self> {
        let mut file = NamedTempFile::new_in(folder)?;
        file.disable_cleanup(true);
        Ok(Self(Some(file)))
    }

    fn file(&mut self) -> Result<&mut fs::File> {
        self.0
            .as_mut()
            .map(NamedTempFile::as_file_mut)
            .ok_or(DbError::Stale)
    }

    fn publish(mut self, target: &Path, verify: impl FnOnce() -> Result<()>) -> Result<fs::File> {
        let file = self.file()?;
        file.sync_all()?;
        let stamp = fs_util::FileStamp::from_file(file, &file.metadata()?)?;
        let approved = verify();
        let staged = self.0.take().ok_or(DbError::Stale)?;
        fs_util::FileStamp::verify(staged.path(), Some(&stamp)).map_err(|_| DbError::Stale)?;
        if let Err(error) = approved {
            self.0 = Some(staged);
            return Err(error);
        }
        staged.persist_noclobber(target).map_err(|err| {
            self.0 = Some(err.file);
            DbError::from(err.error)
        })
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(file) = &mut self.0
            && let Ok(Some(current)) = fs_util::open_regular_file(file.path())
            && fs_util::same_directory(file.as_file(), &current).unwrap_or(false)
        {
            file.disable_cleanup(false);
        }
    }
}

/// A guarded study operation can publish a frame and a new immutable text
/// before its final SQLite check. Only those exact new files can be retracted
/// on revocation. Ordinary I/O failures leave originals available for recovery.
#[derive(Default)]
struct Publication<'a> {
    authorize: Option<&'a dyn Fn() -> Result<()>>,
    denied: bool,
    created: Vec<(PathBuf, fs_util::FileStamp, u64)>,
}

impl Publication<'_> {
    fn check(&mut self) -> Result<()> {
        if let Some(authorize) = self.authorize {
            let result = authorize();
            self.denied |= result.is_err();
            result
        } else {
            Ok(())
        }
    }

    fn guarded<T>(
        db: &mut Database<'_>,
        authorize: &dyn Fn() -> Result<()>,
        write: impl FnOnce(&mut Database<'_>, &mut Publication<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut files = Publication {
            authorize: Some(authorize),
            ..Default::default()
        };
        let result = write(db, &mut files);
        if files.denied && !files.created.is_empty() {
            // SQLite has rolled back and released the publisher guard. Never
            // remove a file adopted by a later commit or replaced externally.
            let _guard = db.profile().publish_guard()?;
            let revision = db.revision()?;
            let root = db.profile().validated_works_dir()?.ok_or(DbError::Stale)?;
            for (path, stamp, at) in files.created.into_iter().rev() {
                if revision == at
                    && path.parent() == Some(root.as_path())
                    && crate::profile::single_file(&path).is_ok_and(|m| m.is_some())
                    && fs_util::FileStamp::verify(&path, Some(&stamp)).is_ok()
                {
                    fs::remove_file(path)?;
                }
            }
        }
        result
    }
}

fn publish_immutable(
    db: &Database<'_>,
    name: &str,
    bytes: &[u8],
    frames: Option<NoteId>,
    publication: &mut Publication<'_>,
) -> Result<(PathBuf, fs_util::FileStamp)> {
    publication.check()?;
    let _guard = db.profile().publish_guard()?;
    db.writable_stamp()?;
    let root = db.profile().works_dir()?;
    let destination = root.join(name);
    if crate::profile::single_file(&destination)
        .map_err(|_| DbError::Corrupt)?
        .is_some()
    {
        let file = fs_util::open_regular_file(&destination)?.ok_or(DbError::Stale)?;
        if !fs_util::has_single_link(&file).map_err(|_| DbError::Corrupt)? {
            return Err(DbError::Corrupt);
        }
        let meta = file.metadata()?;
        let stamp = fs_util::FileStamp::from_file(&file, &meta)?;
        if meta.len() != bytes.len() as u64 || !fs_util::file_matches_bytes(file, bytes)? {
            return Err(DbError::Corrupt);
        }
        fs_util::FileStamp::verify(&destination, Some(&stamp)).map_err(|_| DbError::Stale)?;
        return Ok((destination, stamp));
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
    let mut staged = Staged::new(&root)?;
    staged.file()?.write_all(bytes)?;
    let revision = db.revision()?;
    let file = staged.publish(&destination, || {
        if db.profile().works_dir()? != root {
            return Err(DbError::Stale);
        }
        if db.revision()? != revision {
            return Err(DbError::Stale);
        }
        publication.check()
    })?;
    let stamp = fs_util::FileStamp::published(&destination, file)?;
    if publication.authorize.is_some() {
        publication
            .created
            .push((destination.clone(), stamp, revision));
    }
    Ok((destination, stamp))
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

fn read_frame_bytes(root: &Path, card: &Card, digest: &str) -> Result<Option<Vec<u8>>> {
    let path = root.join(card.frame_name(digest));
    if crate::profile::single_file(&path)
        .map_err(|_| DbError::Corrupt)?
        .is_none()
    {
        return Ok(None);
    }
    fs_util::read_regular_file_bounded(&path, IMAGE_LIMIT).map_err(|err| match err.kind() {
        io::ErrorKind::InvalidInput | io::ErrorKind::IsADirectory => DbError::Corrupt,
        _ => DbError::from(err),
    })
}

fn read_frame(
    root: &Path,
    card: &Card,
    digest: &str,
) -> Result<Option<(Vec<u8>, image::DynamicImage)>> {
    let Some(bytes) = read_frame_bytes(root, card, digest)? else {
        return Ok(None);
    };
    let pixels = decode_frame(digest, &bytes)?;
    Ok(Some((bytes, pixels)))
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

/// Verified snapshot of a note export assembled on the profile writer so
/// heavy frame reads, ZIP writing, and `sync_all` can run off-writer.
pub struct PreparedExport {
    session: u64,
    revision: u64,
    doc: Document,
    markdown: String,
    own_media: Option<String>,
    path: PathBuf,
    target: PathBuf,
    root: PathBuf,
}

/// A fully written, synced temporary ZIP archive ready for final revision
/// verification and non-clobbering publication on the profile writer.
/// Dropping without publishing safely cleans up only our own scratch file.
pub struct StagedExport {
    session: u64,
    revision: u64,
    doc: Document,
    path: PathBuf,
    target: PathBuf,
    root: PathBuf,
    staged: Staged,
    issues: Vec<FrameIssue>,
}

impl PreparedExport {
    /// Assemble and sync the ZIP archive off the profile writer, checking
    /// `active()` before each attachment so cancellation aborts promptly.
    pub fn stage(self, mut active: impl FnMut() -> bool) -> Result<StagedExport> {
        active().then_some(()).ok_or(DbError::Stale)?;
        let mut staged = Staged::new(self.target.parent().ok_or(DbError::Invalid)?)?;
        let mut zip = ZipWriter::new(staged.file()?);
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .unix_permissions(0o600);
        let mut add = |name: &str, bytes: &[u8]| -> Result<()> {
            zip.start_file(name, options)
                .map_err(|_| DbError::Storage)?;
            Ok(zip.write_all(bytes)?)
        };
        let refs = References::read(&self.markdown);
        let has_bare_times = refs.times.iter().any(|link| link.media.is_none());
        let unresolved_time_lines = if has_bare_times && self.own_media.is_none() {
            References::timed_lines(&self.markdown)
                .into_iter()
                .filter_map(|(row, time)| time.media.is_none().then_some(row + 1))
                .collect::<BTreeSet<_>>()
        } else {
            BTreeSet::new()
        };
        add("original.md", self.markdown.as_bytes())?;
        add(
            "note.md",
            refs.portable(self.own_media.as_deref()).as_bytes(),
        )?;
        let (mut issues, mut available, frames) =
            (Vec::new(), FRAME_BUDGET, refs.frames().collect::<Vec<_>>());
        for &digest in &frames {
            active().then_some(()).ok_or(DbError::Stale)?;
            match read_frame(&self.root, &self.doc.card, digest) {
                Ok(None) => issues.push(FrameIssue::Missing(digest.to_owned())),
                Err(DbError::Corrupt) => issues.push(FrameIssue::Damaged(digest.to_owned())),
                Err(err) => return Err(err),
                Ok(Some((bytes, _))) => {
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
            unresolved_time_lines: BTreeSet<usize>,
            frames: Vec<&'a str>,
            issues: &'a [FrameIssue],
        }
        let summary = Summary {
            revision: self.revision,
            original_sha256: &self.doc.digest,
            legacy_media_sha256: self.doc.card.legacy_digest.as_deref(),
            unresolved_time_lines,
            frames,
            issues: &issues,
        };
        add("note.json", &encode(&summary)?)?;
        zip.finish().map_err(|_| DbError::Storage)?;
        staged.file()?.sync_all()?;
        active().then_some(()).ok_or(DbError::Stale)?;
        Ok(StagedExport {
            session: self.session,
            revision: self.revision,
            doc: self.doc,
            path: self.path,
            target: self.target,
            root: self.root,
            staged,
            issues,
        })
    }
}

impl StagedExport {
    /// Revalidate the exact note revision, works directory, destination path,
    /// and caller activity under the profile publish guard before renaming.
    pub fn publish(
        self,
        db: &Database<'_>,
        mut active: impl FnMut() -> bool,
    ) -> Result<Vec<FrameIssue>> {
        let _guard = db.profile().publish_guard()?;
        self.staged.publish(&self.target, || {
            verify_note_ref(db, self.session, self.revision, &self.doc)?;
            (db.profile().works_dir()? == self.root
                && export_destination(db, &self.path)? == self.target
                && active())
            .then_some(())
            .ok_or(DbError::Stale)
        })?;
        Ok(self.issues)
    }
}

impl Note {
    /// Validate this note revision, export destination, and any media digest
    /// binding on the profile writer so archive assembly can run off-writer.
    pub fn prepare_export(&self, db: &Database<'_>, path: &Path) -> Result<PreparedExport> {
        self.verify(db)?;
        let (target, root) = (export_destination(db, path)?, db.profile().works_dir()?);
        let refs = References::read(&self.markdown);
        let has_bare_times = refs.times.iter().any(|link| link.media.is_none());
        // Use only the exact indexed revision. A same-name replacement at
        // its old path is neither its content identity nor a file grant.
        let own_media =
            match self.target() {
                NoteTarget::Media(key) if has_bare_times => LibraryIndex::entry(db, key)
                    .ok()
                    .and_then(|entry| match entry.location {
                        Location::Local(file) => Some(hex_encode(&file.digest)),
                        Location::Remote { .. } => None,
                    }),
                _ => None,
            };
        Ok(PreparedExport {
            session: self.session,
            revision: self.revision,
            doc: self.doc.clone(),
            markdown: self.markdown.clone(),
            own_media,
            path: path.to_owned(),
            target,
            root,
        })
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
        active().then_some(()).ok_or(DbError::Stale)?;
        let prepared = self.prepare_export(db, path)?;
        let staged = prepared.stage(&mut active)?;
        staged.publish(db, active)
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
        publication: &mut Publication<'_>,
    ) -> Result<(String, Option<(PathBuf, fs_util::FileStamp)>)> {
        let attachment = match &item {
            Addition::Frame { jpeg, .. } if jpeg.len() > IMAGE_LIMIT => return Err(DbError::Limit),
            Addition::Frame { jpeg, .. } => Some(sha(jpeg)),
            _ => None,
        };
        let fragment = item
            .fragment(target, attachment.as_deref())
            .ok_or(DbError::Invalid)?;
        let pos = target.caret.unwrap_or(body.len());
        valid_caret(&body, pos)
            .then_some(())
            .ok_or(DbError::Invalid)?;
        let (pre, suf) = (
            if pos == 0 { "" } else { "\n\n" },
            if pos == body.len() { "" } else { "\n\n" },
        );
        if body.len() + pre.len() + fragment.len() + suf.len() > NOTE_BYTES {
            return Err(DbError::Limit);
        }
        body.insert_str(pos, &format!("{pre}{fragment}{suf}"));
        let frame = if let (Addition::Frame { jpeg, .. }, Some(digest)) = (item, attachment) {
            has_frame_ref(&body, &digest)
                .then_some(())
                .ok_or(DbError::Invalid)?;
            verify_jpeg(&digest, &jpeg)?;
            Some(publish_immutable(
                db,
                &self.frame_name(&digest),
                &jpeg,
                Some(self.assets),
                publication,
            )?)
        } else {
            None
        };
        Ok((body, frame))
    }
}

impl Draft {
    /// Only a checkpoint that still matches the editor can receive an insertion.
    pub fn append_target(&self, db: &Database<'_>) -> Result<AppendTarget> {
        check_session(db, self.session)?;
        let rev = self.checkpoint_revision.ok_or(DbError::Conflict)?;
        let (card, base, text) = load_open_checkpoint(db, self.checkpoint, rev)?;
        if card != self.card || base != self.base || text != self.markdown {
            return Err(DbError::Conflict);
        }
        self.card
            .selection(self.session, rev, Some(self.checkpoint))
            .ok_or(DbError::Invalid)
    }

    /// Capture a collapsed selection after composition has finished. Moving
    /// it while the player captures a frame invalidates this choice.
    pub fn insertion_target(&self, db: &Database<'_>, caret: usize) -> Result<AppendTarget> {
        let t = self.append_target(db)?;
        (t.media.is_some() && valid_caret(&self.markdown, caret))
            .then_some(AppendTarget {
                caret: Some(caret),
                ..t
            })
            .ok_or(DbError::Invalid)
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
        let (rev, body) = db.apply_addition(target, item, &mut Publication::default())?;
        (self.markdown, self.checkpoint_revision) = (body, Some(rev));
        Ok(rev)
    }
}

impl Database<'_> {
    /// Final synchronous effect of a reviewed append. A conflict cannot
    /// silently choose another document or fork a copy. Returning only a
    /// revision prevents the sending plugin from seeing any existing text.
    pub fn append_note(
        &mut self,
        target: AppendTarget,
        item: Addition,
        check: impl Fn() -> Result<()>,
    ) -> Result<u64> {
        target
            .caret
            .is_none()
            .then_some(())
            .ok_or(DbError::Invalid)?;
        Publication::guarded(self, &check, |db, files| {
            db.apply_addition(target, item, files)
        })
        .map(|(rev, _)| rev)
    }

    fn apply_addition(
        &mut self,
        target: AppendTarget,
        item: Addition,
        publication: &mut Publication<'_>,
    ) -> Result<(u64, String)> {
        publication.check()?;
        check_session(self, target.session)?;
        if target.profile.0 != self.profile_id() {
            return Err(DbError::Stale);
        }
        let id = NoteId(target.note);
        let mut verified = Vec::with_capacity(3);
        let (collection, key, value, body) = if let Some(draft) = target.draft {
            let checkpoint = NoteId(draft);
            let (card, base, text) = load_open_checkpoint(self, checkpoint, target.revision)?;
            if card.selection(self.session_id(), target.revision, Some(checkpoint))
                != Some(AppendTarget {
                    caret: None,
                    ..target
                })
            {
                return Err(DbError::Conflict);
            }
            let note_key = id.key();
            let prior = self.get(Collection::Notes, &note_key)?;
            if prior.as_ref().map(|r| r.revision) != base {
                return Err(DbError::Conflict);
            }
            let old = prior
                .as_ref()
                .map(|row| verify_note_card(self, &note_key, &card, row))
                .transpose()?;
            let (text, frame) = card.appended(self, text, target, item, publication)?;
            if let Some(old) = old {
                verified.push(old.verified_stamp(self)?);
            }
            verified.extend(frame);
            let encoded = encode(&Checkpoint::Open {
                id: checkpoint,
                card,
                base,
                text: text.clone(),
            })?;
            (Collection::NoteDrafts, checkpoint.key(), encoded, text)
        } else {
            let note = self.note(id)?;
            if note.append_target() != Some(target) {
                return Err(DbError::Conflict);
            }
            let profile = self.profile_id();
            self.for_each_prefix(Collection::NoteDrafts, "", |key, _, bytes| {
                if matches!(Checkpoint::checked_bytes(profile, key, bytes)?, Checkpoint::Open { card, .. } if card.id == id)
                {
                    return Err(DbError::Conflict);
                }
                Ok(())
            })?;
            let (body, frame) =
                note.doc
                    .card
                    .appended(self, note.markdown.clone(), target, item, publication)?;
            let (doc, value) = publish_doc(self, note.doc.card.clone(), &body, publication)?;
            note.verify(self)?;
            verified.extend(frame);
            verified.push(note.doc.verified_stamp(self)?);
            verified.push(doc.verified_stamp(self)?);
            (Collection::Notes, id.key(), value, body)
        };
        let profile = self.profile();
        let rev = self.commit_checked(
            target.session,
            &[change(collection, &key, Some(target.revision), &value)],
            || {
                publication.check()?;
                verify_work_stamps(profile, &verified)
            },
        )?;
        Ok((rev, body))
    }
}
