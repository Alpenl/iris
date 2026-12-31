//! Everything notes read from or write to the profile. These run on the
//! profile worker and never on the UI thread.
use super::{Kind, Place, preview};
use iris_app::{
    OpenIntent, file_intent, is_video,
    resume::{MediaKey, PointLink, References, TimeLink},
};
use iris_base::{
    fs_util::new_file::{NewFile, content_sha256},
    text::hex_encode,
};
use iris_data::{
    annotations::{Draft, FrameIssue, Latest, Note, NoteId, Original},
    db::{Database, DbError},
    library::{IndexError, LibraryFile, LibraryIndex},
};
use iris_plugin_host::highlights::NoteTarget;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

#[cfg(test)]
mod tests;

pub(super) type Result<T> = std::result::Result<T, DbError>;

/// The text itself stays in the editor; this only carries which revision and
/// checkpoint it belongs to. A refused job therefore never loses anything.
#[derive(Clone)]
pub(super) struct Work(Arc<Mutex<Draft>>);

impl Work {
    fn lock(&self) -> Result<MutexGuard<'_, Draft>> {
        self.0.lock().map_err(|_| DbError::Stale)
    }
}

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
    /// The text after the title.
    pub excerpt: String,
    /// Another row has the same title.
    pub twin: bool,
    pub media: Option<MediaKey>,
    pub conflict: bool,
}

impl Row {
    fn draft(draft: &Draft) -> Option<Self> {
        let title = preview::title(&draft.markdown);
        Some(Self {
            key: Key::Draft(draft.id(), draft.revision()?),
            excerpt: preview::excerpt(&draft.markdown, &title),
            title,
            twin: false,
            media: bound(&draft.target()),
            conflict: draft.conflict_of().is_some(),
        })
    }

    fn saved(note: &Note) -> Self {
        let title = preview::title(note.markdown());
        Self {
            key: Key::Saved(note.id()),
            excerpt: preview::excerpt(note.markdown(), &title),
            title,
            twin: false,
            media: bound(&note.target()),
            conflict: note.conflict_of().is_some(),
        }
    }
}

fn mark_twins(rows: &mut [Row]) {
    let mut counts = HashMap::new();
    for row in &*rows {
        *counts.entry(row.title.clone()).or_insert(0) += 1;
    }
    for row in rows {
        row.twin = counts[&row.title] > 1;
    }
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

impl Opened {
    fn new(draft: Draft, saved: bool) -> Self {
        Self {
            id: draft.id(),
            target: draft.target(),
            text: draft.markdown.clone(),
            saved,
            work: Work(Arc::new(Mutex::new(draft))),
        }
    }
}

pub(super) struct Saved {
    pub id: NoteId,
    /// The note changed elsewhere, so this text became a separate copy.
    pub copied: bool,
}

fn bound(target: &NoteTarget) -> Option<MediaKey> {
    match target {
        NoteTarget::Media(key) => Some(*key),
        NoteTarget::General | NoteTarget::Unmatched(_) => None,
    }
}

fn index_error(error: IndexError) -> DbError {
    match error {
        IndexError::Database(error) => error,
        IndexError::Library(_) => DbError::Stale,
        IndexError::File(kind) => std::io::Error::from(kind).into(),
    }
}

pub(super) fn list(db: &Database<'_>, query: &str) -> Result<Listing> {
    let mut listing = Listing::default();
    let mut editing = HashSet::new();
    if query.is_empty() {
        let mut drafts = db.drafts()?;
        listing.unavailable += drafts.damaged_rows;
        drafts.open.sort_by_key(|draft| Reverse(draft.revision()));
        for draft in &drafts.open {
            editing.insert(draft.id());
            listing.rows.extend(Row::draft(draft));
        }
    }
    let mut saved = Vec::new();
    let missed = db.visit_notes(query, |note| {
        if !editing.contains(&note.id()) {
            saved.push((note.revision(), Row::saved(&note)));
        }
    })?;
    saved.sort_by_key(|(revision, _)| Reverse(*revision));
    listing.rows.extend(saved.into_iter().map(|(_, row)| row));
    mark_twins(&mut listing.rows);
    listing.unavailable += missed.damaged_index_rows + missed.notes.len();
    Ok(listing)
}
pub(super) fn open(db: &Database<'_>, key: Key) -> Result<Opened> {
    let mut drafts = db.drafts()?.open.into_iter();
    match key {
        Key::Draft(id, revision) => drafts
            .find(|draft| draft.id() == id && draft.revision() == Some(revision))
            .map(|draft| Opened::new(draft, false))
            .ok_or(DbError::Conflict),
        Key::Saved(id) => {
            // A second editor would save a needless conflict copy later.
            let interrupted = drafts
                .filter(|draft| draft.id() == id)
                .max_by_key(Draft::revision);
            match interrupted {
                Some(draft) => Ok(Opened::new(draft, false)),
                None => Ok(Opened::new(db.note(id)?.edit()?, true)),
            }
        }
    }
}
pub(super) fn create(db: &Database<'_>, target: NoteTarget) -> Result<Opened> {
    Ok(Opened::new(Draft::new(db, target)?, false))
}
/// Keep unsaved text across a crash or restart.
pub(super) fn checkpoint(db: &mut Database<'_>, work: &Work, text: String) -> Result<()> {
    let mut draft = work.lock()?;
    draft.markdown = text;
    draft.checkpoint(db)
}
pub(super) fn save(db: &mut Database<'_>, work: &Work, text: String) -> Result<Saved> {
    let mut draft = work.lock()?;
    let before = draft.id();
    draft.markdown = text;
    let id = draft.save(db)?.id();
    Ok(Saved {
        id,
        copied: id != before,
    })
}
/// The stored note can no longer be read, so keep this text as a new one.
pub(super) fn save_copy(db: &mut Database<'_>, work: &Work, text: String) -> Result<Saved> {
    let mut draft = work.lock()?;
    draft.markdown = text;
    Ok(Saved {
        id: draft.save_as_copy(db)?.id(),
        copied: true,
    })
}
/// Store a JPEG already referenced as `attachment:<digest>` in `text`.
pub(super) fn attach(db: &mut Database<'_>, work: &Work, text: String, jpeg: &[u8]) -> Result<()> {
    let mut draft = work.lock()?;
    draft.markdown = text;
    // The picture first: a stored text never points at one that was refused.
    draft.attach(db, &hex_encode(&content_sha256(jpeg)), jpeg)?;
    draft.checkpoint(db)
}
/// `None` when the file is missing. BGRA, ready for `RenderImage`.
pub(super) fn picture(
    db: &Database<'_>,
    work: &Work,
    digest: &str,
) -> Result<Option<image::RgbaImage>> {
    let mut picture = work.lock()?.picture(db, digest)?;
    if let Some(image) = &mut picture {
        for pixel in image.pixels_mut() {
            pixel.0.swap(0, 2);
        }
    }
    Ok(picture)
}

fn describe(file: &LibraryFile) -> Place {
    // The title of a local entry is its file name.
    let name = Path::new(&file.title);
    let kind = match file_intent(name) {
        OpenIntent::Image => Kind::Photo,
        OpenIntent::Media if !is_video(name) => Kind::Audio,
        _ => Kind::Video,
    };
    Place {
        key: file.key,
        title: file.title.clone(),
        path: file.path.clone(),
        kind,
    }
}
/// Among identical copies, one that can be opened now, then the note's own.
fn choose<'a>(
    files: &'a [LibraryFile],
    digest: &str,
    own: Option<MediaKey>,
) -> Option<&'a LibraryFile> {
    files
        .iter()
        .filter(|file| file.digest.as_deref() == Some(digest))
        .min_by_key(|file| (file.path.is_none(), Some(file.key) != own, file.key))
}
fn locate(db: &Database<'_>, media: Option<&str>, note: &NoteTarget) -> Result<Place> {
    let own = bound(note);
    let Some(digest) = media else {
        return place(db, own.ok_or(DbError::Stale)?);
    };
    let files = LibraryIndex::copies(db, &HashSet::from([digest])).map_err(index_error)?;
    choose(&files, digest, own)
        .map(describe)
        .ok_or(DbError::Stale)
}
/// A link without a digest means the note's own media.
pub(super) fn locate_time(db: &Database<'_>, link: &TimeLink, note: NoteTarget) -> Result<Place> {
    locate(db, link.media.as_deref(), &note)
}
pub(super) fn locate_point(db: &Database<'_>, link: &PointLink, note: NoteTarget) -> Result<Place> {
    locate(db, Some(&link.media), &note)
}
pub(super) fn place(db: &Database<'_>, key: MediaKey) -> Result<Place> {
    let file = LibraryIndex::file(db, key).map_err(index_error)?;
    Ok(describe(&file))
}
/// SHA-256 as written after `&media=` in a link.
pub(super) fn digest(db: &Database<'_>, key: MediaKey) -> Result<String> {
    let file = LibraryIndex::file(db, key).map_err(index_error)?;
    // Never vouch for the contents of a file that is not there.
    file.path.and(file.digest).ok_or(DbError::Stale)
}
/// Notes about this file, or whose text points into it.
pub(super) fn mentions(db: &Database<'_>, key: MediaKey) -> Result<Vec<Row>> {
    // A file that is offline or gone from the library still has its own notes.
    let digest = match LibraryIndex::file(db, key).map_err(index_error) {
        Ok(file) => file.digest,
        Err(DbError::Stale | DbError::Corrupt) => None,
        Err(error) => return Err(error),
    };
    let notes = db.notes_about(key, digest.as_deref())?;
    let mut rows: Vec<_> = notes
        .iter()
        .filter_map(|note| match note {
            Latest::Draft(draft) => Row::draft(draft),
            Latest::Saved(note) => Some(Row::saved(note)),
        })
        .collect();
    mark_twins(&mut rows);
    Ok(rows)
}
/// Every library file this text points into, in order, without repeats.
pub(super) fn related(db: &Database<'_>, text: &str, note: NoteTarget) -> Result<Vec<Place>> {
    let links = References::read(text).media;
    let wanted = links.iter().flatten().map(String::as_str).collect();
    let files = LibraryIndex::copies(db, &wanted).map_err(index_error)?;
    let own = bound(&note);
    let mut seen = HashSet::new();
    let mut places = Vec::new();
    for link in &links {
        // A link to a file the library no longer knows is simply left out.
        let found = match link {
            Some(digest) => choose(&files, digest, own).map(describe),
            None => match own.map(|key| place(db, key)) {
                Some(Ok(place)) => Some(place),
                None | Some(Err(DbError::Stale | DbError::Corrupt)) => None,
                Some(Err(error)) => return Err(error),
            },
        };
        places.extend(found.filter(|place| seen.insert(place.key)));
    }
    Ok(places)
}
/// Texts on disk that no note owns and that were not recovered before.
pub(super) fn originals(db: &Database<'_>) -> Result<Vec<Arc<Original>>> {
    Ok(db
        .preview_originals()?
        .filter_map(std::result::Result::ok)
        .filter(Original::available)
        .map(Arc::new)
        .collect())
}
pub(super) fn restore(db: &mut Database<'_>, original: &Original) -> Result<Opened> {
    Ok(Opened::new(original.restore(db, || true)?, false))
}
/// Write a ZIP of a saved note and its pictures to a new file.
pub(super) fn export(db: &Database<'_>, id: NoteId, path: PathBuf) -> Result<Vec<FrameIssue>> {
    let name = path.file_name().ok_or(DbError::Invalid)?;
    let parent = path.parent().ok_or(DbError::Invalid)?;
    if !crate::startup::is_local_path(&path) {
        return Err(DbError::Invalid);
    }
    let path = crate::startup::resolve_local(parent)
        .ok_or(DbError::Invalid)?
        .join(name);
    let anchor = NewFile::selected(&path)?;
    // Checked again after the archive is synced, just before it is published.
    db.note(id)?
        .export_checked(db, &path, || anchor.check().is_ok())
}
