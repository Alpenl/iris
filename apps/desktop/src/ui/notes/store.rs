//! Everything notes read from or write to the profile. These run on the
//! profile worker and never on the UI thread.
use super::Place;
use iris_app::resume::{MediaKey, PointLink, TimeLink};
use iris_data::{
    annotations::{Draft, FrameIssue, NoteId, Original},
    db::{Database, DbError},
};
use iris_plugin_host::highlights::NoteTarget;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

pub(super) type Result<T> = std::result::Result<T, DbError>;

/// The text itself stays in the editor; this only carries which revision and
/// checkpoint it belongs to. A refused job therefore never loses anything.
#[derive(Clone)]
pub(super) struct Work(Arc<Mutex<Draft>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Key {
    Saved(NoteId),
    /// An interrupted edit, by the note it belongs to and its database row.
    Draft(NoteId, u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub key: Key,
    pub title: String,
    pub media: Option<MediaKey>,
    pub conflict: bool,
}

#[derive(Default)]
pub(super) struct Listing {
    /// Newest first, interrupted edits before saved notes.
    pub rows: Vec<Row>,
    pub unavailable: usize,
}

pub(super) struct Opened {
    pub work: Work,
    pub id: NoteId,
    pub target: NoteTarget,
    pub text: String,
    /// False for a new note or a recovered draft.
    pub saved: bool,
}

pub(super) struct Saved {
    pub id: NoteId,
    /// The note changed elsewhere, so this text became a separate copy.
    pub copied: bool,
}

pub(super) fn list(_db: &Database<'_>, _query: &str) -> Result<Listing> {
    Ok(Listing::default())
}
pub(super) fn open(_db: &Database<'_>, _key: Key) -> Result<Opened> {
    Err(DbError::Invalid)
}
pub(super) fn create(db: &Database<'_>, target: NoteTarget) -> Result<Opened> {
    let draft = Draft::new(db, target.clone())?;
    Ok(Opened {
        id: draft.id(),
        target,
        text: String::new(),
        saved: false,
        work: Work(Arc::new(Mutex::new(draft))),
    })
}
/// Keep unsaved text across a crash or restart.
pub(super) fn checkpoint(_db: &mut Database<'_>, _work: &Work, _text: String) -> Result<()> {
    Err(DbError::Invalid)
}
pub(super) fn save(_db: &mut Database<'_>, _work: &Work, _text: String) -> Result<Saved> {
    Err(DbError::Invalid)
}
/// Save as a new note when the original file is damaged or gone.
pub(super) fn save_copy(_db: &mut Database<'_>, _work: &Work, _text: String) -> Result<Saved> {
    Err(DbError::Invalid)
}
/// Store a JPEG already referenced as `attachment:<digest>` in `text`.
pub(super) fn attach(
    _db: &mut Database<'_>,
    _work: &Work,
    _text: String,
    _jpeg: &[u8],
) -> Result<()> {
    Err(DbError::Invalid)
}
/// `None` when the file is missing. BGRA, ready for `RenderImage`.
pub(super) fn picture(
    _db: &Database<'_>,
    _work: &Work,
    _digest: &str,
) -> Result<Option<image::RgbaImage>> {
    Err(DbError::Invalid)
}
/// A link without a digest means the note's own media.
pub(super) fn locate_time(
    _db: &Database<'_>,
    _link: &TimeLink,
    _note: NoteTarget,
) -> Result<Place> {
    Err(DbError::Invalid)
}
pub(super) fn locate_point(
    _db: &Database<'_>,
    _link: &PointLink,
    _note: NoteTarget,
) -> Result<Place> {
    Err(DbError::Invalid)
}
pub(super) fn place(_db: &Database<'_>, _key: MediaKey) -> Result<Place> {
    Err(DbError::Invalid)
}
/// SHA-256 as written after `&media=` in a link.
pub(super) fn digest(_db: &Database<'_>, _key: MediaKey) -> Result<String> {
    Err(DbError::Invalid)
}
/// Notes about this file, or whose text points into it.
pub(super) fn mentions(_db: &Database<'_>, _key: MediaKey) -> Result<Vec<Row>> {
    Ok(Vec::new())
}
/// Every library file this text points into, in order, without repeats.
pub(super) fn related(_db: &Database<'_>, _text: &str, _note: NoteTarget) -> Result<Vec<Place>> {
    Ok(Vec::new())
}
pub(super) fn originals(_db: &Database<'_>) -> Result<Vec<Arc<Original>>> {
    Ok(Vec::new())
}
pub(super) fn restore(_db: &mut Database<'_>, _original: &Original) -> Result<Opened> {
    Err(DbError::Invalid)
}
/// Write a ZIP of a saved note and its pictures to a new file.
pub(super) fn export(_db: &Database<'_>, _id: NoteId, _path: PathBuf) -> Result<Vec<FrameIssue>> {
    Err(DbError::Invalid)
}
