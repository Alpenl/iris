//! Everything notes read from or write to the profile (worker thread only).
use super::{Kind, Place, preview};
use iris_app::{OpenIntent, file_intent, is_video, resume::MediaKey};
use iris_base::{
    fs_util::new_file::{NewFile, content_sha256},
    rt::CancelToken,
    text::hex_encode,
};
use iris_data::{
    annotations::{
        Draft, FrameIssue, Latest, Note, NoteId, Original, PreparedExport, PreparedPicture,
        StagedExport,
    },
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

#[derive(Clone)]
pub(super) struct Work(Arc<Mutex<Draft>>);

impl Work {
    fn lock(&self) -> Result<MutexGuard<'_, Draft>> {
        self.0.lock().map_err(|_| DbError::Stale)
    }

    fn with_text(&self, text: String) -> Result<MutexGuard<'_, Draft>> {
        let mut d = self.lock()?;
        d.markdown = text;
        Ok(d)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Key {
    Saved(NoteId),
    Draft(NoteId, NoteId, Option<u64>),
}

impl Key {
    fn draft(d: &Draft) -> Self {
        Self::Draft(d.id(), d.checkpoint_id(), d.revision())
    }

    /// Live tabs follow one checkpoint across edits. The history still
    /// carries the precise revision it displayed for snapshot reads.
    pub fn latest(self) -> Self {
        match self {
            Self::Draft(note, checkpoint, _) => Self::Draft(note, checkpoint, None),
            Self::Saved(_) => self,
        }
    }

    pub fn id(self) -> NoteId {
        match self {
            Self::Draft(note, ..) | Self::Saved(note) => note,
        }
    }

    pub fn saved(self) -> bool {
        matches!(self, Self::Saved(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub key: Key,
    pub title: String,
    pub excerpt: String,
    pub twin: bool,
    pub media: Option<MediaKey>,
    pub conflict: bool,
}

impl Row {
    fn make(key: Key, markdown: &str, target: &NoteTarget, conflict: bool) -> Self {
        let (title, excerpt) = preview::title_and_excerpt(markdown);
        Self {
            key,
            title,
            excerpt,
            twin: false,
            media: bound(target),
            conflict,
        }
    }

    fn draft(d: &Draft) -> Option<Self> {
        let key = Key::Draft(d.id(), d.checkpoint_id(), Some(d.revision()?));
        Some(Self::make(
            key,
            &d.markdown,
            &d.target(),
            d.conflict_of().is_some(),
        ))
    }

    fn saved(n: &Note) -> Self {
        Self::make(
            Key::Saved(n.id()),
            n.markdown(),
            &n.target(),
            n.conflict_of().is_some(),
        )
    }
}

fn mark_twins<T>(rows: &mut [T], title: fn(&T) -> &str, set: fn(&mut T, bool)) {
    let mut first = HashMap::<&str, usize>::with_capacity(rows.len());
    let mut twin = vec![false; rows.len()];
    for (i, row) in rows.iter().enumerate() {
        let t = title(row);
        if let Some(&prev) = first.get(t) {
            (twin[prev], twin[i]) = (true, true);
        } else {
            first.insert(t, i);
        }
    }
    rows.iter_mut().zip(twin).for_each(|(r, t)| set(r, t));
}

fn mark_row_twins(rows: &mut [Row]) {
    mark_twins(rows, |r| &r.title, |r, t| r.twin = t);
}

#[cfg(test)]
pub(super) fn bench_twins(notes: &[String]) -> usize {
    let mut rows: Vec<_> = notes
        .iter()
        .map(|md| (preview::title_and_excerpt(md), false))
        .collect();
    mark_twins(&mut rows, |r| &r.0.0, |r, t| r.1 = t);
    rows.len()
}

#[derive(Default)]
pub(super) struct Listing {
    pub rows: Vec<Row>,
    pub unavailable: usize,
}

pub(super) struct Opened {
    pub work: Work,
    pub key: Key,
    pub target: NoteTarget,
    pub text: String,
}

impl Opened {
    fn new(draft: Draft, saved: bool) -> Self {
        Self {
            key: if saved {
                Key::Saved(draft.id())
            } else {
                Key::draft(&draft).latest()
            },
            target: draft.target(),
            text: draft.markdown.clone(),
            work: Work(Arc::new(Mutex::new(draft))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SaveError {
    pub error: DbError,
    /// When `Draft::save` persisted an open draft checkpoint before failing
    /// (for example `DbError::Corrupt` on the original `.md`), carry that exact
    /// key so the tab tracks the same checkpoint listed in the sidebar.
    pub kept: Option<Key>,
}

pub(super) struct Saved {
    pub id: NoteId,
    pub copied: bool,
    pub retired: bool,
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
    let (mut listing, mut editing) = (Listing::default(), HashSet::new());
    if query.is_empty() {
        let mut drafts = db.drafts()?;
        listing.unavailable += drafts.damaged_rows;
        drafts.open.sort_by_key(|d| Reverse(d.revision()));
        for draft in &drafts.open {
            if let Some(base) = draft.base_revision() {
                editing.insert((draft.id(), base));
            }
            listing.rows.extend(Row::draft(draft));
        }
    }
    let mut saved = Vec::new();
    let missed = db.visit_notes(query, |note| {
        if !editing.contains(&(note.id(), note.revision())) {
            saved.push((note.revision(), Row::saved(&note)));
        }
    })?;
    saved.sort_by_key(|(rev, _)| Reverse(*rev));
    listing.rows.extend(saved.into_iter().map(|(_, row)| row));
    mark_row_twins(&mut listing.rows);
    listing.unavailable += missed.damaged_index_rows + missed.notes.len();
    Ok(listing)
}

pub(super) fn open(db: &Database<'_>, key: Key) -> Result<Opened> {
    match key {
        Key::Draft(id, checkpoint, expected) => match db.latest_checkpoint(id, checkpoint)? {
            Latest::Draft(d)
                if expected.is_none() || (d.id() == id && d.revision() == expected) =>
            {
                Ok(Opened::new(d, false))
            }
            Latest::Saved(n) if expected.is_none() => Ok(Opened::new(n.edit()?, true)),
            _ => Err(DbError::Conflict),
        },
        Key::Saved(id) => {
            let note = db.note(id)?;
            let mut edits = db
                .drafts()?
                .open
                .into_iter()
                .filter(|d| d.id() == id && d.base_revision() == Some(note.revision()));
            // A single interrupted edit can resume from a saved search hit.
            // Multiple edits need an explicit choice in the history.
            match (edits.next(), edits.next()) {
                (Some(edit), None) => Ok(Opened::new(edit, false)),
                _ => Ok(Opened::new(note.edit()?, true)),
            }
        }
    }
}

pub(super) fn create(db: &Database<'_>, target: NoteTarget) -> Result<Opened> {
    Ok(Opened::new(Draft::new(db, target)?, false))
}
pub(super) fn checkpoint(db: &mut Database<'_>, work: &Work, text: String) -> Result<Key> {
    let mut draft = work.with_text(text)?;
    draft.checkpoint(db)?;
    Ok(Key::draft(&draft).latest())
}
fn save_with(
    db: &mut Database<'_>,
    work: &Work,
    text: String,
    copy: bool,
) -> std::result::Result<Saved, SaveError> {
    let mut d = work
        .with_text(text)
        .map_err(|error| SaveError { error, kept: None })?;
    let before = d.id();
    let before_cp = (d.checkpoint_id(), d.revision());
    let outcome = if copy { d.save_as_copy(db) } else { d.save(db) };
    match outcome {
        Ok(note) => {
            let id = note.id();
            Ok(Saved {
                id,
                copied: copy || id != before,
                retired: false,
            })
        }
        Err(error) => {
            let after_cp = (d.checkpoint_id(), d.revision());
            let kept =
                (after_cp.1.is_some() && after_cp != before_cp).then(|| Key::draft(&d).latest());
            Err(SaveError { error, kept })
        }
    }
}

pub(super) fn save(
    db: &mut Database<'_>,
    work: &Work,
    text: String,
) -> std::result::Result<Saved, SaveError> {
    save_with(db, work, text, false)
}

pub(super) fn save_copy(
    db: &mut Database<'_>,
    work: &Work,
    text: String,
) -> std::result::Result<Saved, SaveError> {
    save_with(db, work, text, true)
}

/// Save a healthy copy first; only once the copy is persisted on disk and in
/// the database, retire the old damaged note record (leaving disk files intact).
pub(super) fn save_copy_and_retire(
    db: &mut Database<'_>,
    work: &Work,
    text: String,
) -> std::result::Result<Saved, SaveError> {
    let old_id = work
        .lock()
        .map_err(|error| SaveError { error, kept: None })?
        .id();
    let mut saved = save_with(db, work, text, true)?;
    if saved.id != old_id {
        saved.retired = matches!(db.retire_damaged_note(old_id), Ok(true));
    }
    Ok(saved)
}

/// Reload the latest saved original read-only without dispatching `Job::Save`.
/// Reading `db.note(id)` first ensures a damaged original fails closed before
/// discarding any draft checkpoint.
pub(super) fn revert(db: &mut Database<'_>, work: &Work) -> Result<Opened> {
    let id = work.lock()?.id();
    let note = db.note(id)?;
    if !db.is_read_only() {
        work.lock()?.discard_checkpoint(db)?;
    }
    Ok(Opened::new(note.edit()?, true))
}
pub(super) fn attach(db: &mut Database<'_>, work: &Work, text: String, jpeg: &[u8]) -> Result<Key> {
    let mut d = work.with_text(text)?;
    d.attach(db, &hex_encode(&content_sha256(jpeg)), jpeg)?;
    d.checkpoint(db)?;
    Ok(Key::draft(&d).latest())
}

/// Validate session, digest, and works root on the profile writer so JPEG
/// disk reads and decoding run off-writer without blocking other queries.
pub(super) fn prepare_picture(
    db: &Database<'_>,
    work: &Work,
    digest: &str,
) -> Result<PreparedPicture> {
    work.lock()?.prepare_picture(db, digest)
}

/// `None` when missing. BGRA, ready for `RenderImage`.
pub(super) fn decode_picture(
    prepared: PreparedPicture,
    cancel: &CancelToken,
) -> Result<Option<image::RgbaImage>> {
    let mut pic = prepared.decode(cancel)?;
    if let Some(img) = &mut pic {
        img.as_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .for_each(|px| px.swap(0, 2));
    }
    Ok(pic)
}

#[cfg(test)]
pub(super) fn picture(
    db: &Database<'_>,
    work: &Work,
    digest: &str,
) -> Result<Option<image::RgbaImage>> {
    decode_picture(prepare_picture(db, work, digest)?, &CancelToken::new())
}

fn describe(file: &LibraryFile) -> Place {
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

fn file_rank(file: &LibraryFile, own: Option<MediaKey>) -> (bool, bool, MediaKey) {
    (file.path.is_none(), Some(file.key) != own, file.key)
}

pub(super) fn locate(db: &Database<'_>, media: Option<&str>, note: &NoteTarget) -> Result<Place> {
    let own = bound(note);
    let Some(digest) = media else {
        return place(db, own.ok_or(DbError::Stale)?);
    };
    let files = LibraryIndex::copies(db, &HashSet::from([digest])).map_err(index_error)?;
    files
        .iter()
        .filter(|f| f.digest.as_deref() == Some(digest))
        .min_by_key(|f| file_rank(f, own))
        .map(describe)
        .ok_or(DbError::Stale)
}

pub(super) fn place(db: &Database<'_>, key: MediaKey) -> Result<Place> {
    LibraryIndex::file(db, key)
        .map(|f| describe(&f))
        .map_err(index_error)
}

pub(super) fn digest(db: &Database<'_>, key: MediaKey) -> Result<String> {
    let file = LibraryIndex::file(db, key).map_err(index_error)?;
    file.path.and(file.digest).ok_or(DbError::Stale)
}

pub(super) fn mentions(db: &Database<'_>, key: MediaKey) -> Result<Vec<Row>> {
    let digest = match LibraryIndex::file(db, key).map_err(index_error) {
        Ok(file) => file.digest,
        Err(DbError::Stale | DbError::Corrupt) => None,
        Err(error) => return Err(error),
    };
    let mut rows: Vec<_> = db
        .notes_about(key, digest.as_deref())?
        .iter()
        .filter_map(|note| match note {
            Latest::Draft(draft) => Row::draft(draft),
            Latest::Saved(note) => Some(Row::saved(note)),
        })
        .collect();
    mark_row_twins(&mut rows);
    Ok(rows)
}

#[cfg(test)]
pub(super) fn related(db: &Database<'_>, text: &str, note: NoteTarget) -> Result<Vec<Place>> {
    related_links(db, &iris_app::resume::References::read(text).media, note)
}

pub(super) fn related_links(
    db: &Database<'_>,
    links: &[Option<String>],
    note: NoteTarget,
) -> Result<Vec<Place>> {
    let own = bound(&note);
    let wanted: HashSet<&str> = links.iter().flatten().map(String::as_str).collect();
    let files = if wanted.is_empty() {
        Vec::new()
    } else {
        LibraryIndex::copies(db, &wanted).map_err(index_error)?
    };
    let mut best = HashMap::<&str, &LibraryFile>::with_capacity(wanted.len());
    for f in &files {
        if let Some(d) = f.digest.as_deref()
            && best
                .get(d)
                .is_none_or(|c| file_rank(f, own) < file_rank(c, own))
        {
            best.insert(d, f);
        }
    }
    let (mut own_checked, mut seen, mut places) = (false, HashSet::new(), Vec::new());
    for link in links {
        match link {
            Some(d) => {
                if let Some(&f) = best.get(d.as_str())
                    && seen.insert(f.key)
                {
                    places.push(describe(f));
                }
            }
            None if !own_checked => {
                own_checked = true;
                match own.map(|k| place(db, k)) {
                    Some(Ok(p)) if seen.insert(p.key) => places.push(p),
                    Some(Err(e)) if !matches!(e, DbError::Stale | DbError::Corrupt) => {
                        return Err(e);
                    }
                    _ => {}
                }
            }
            None => {}
        }
    }
    Ok(places)
}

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

pub(super) struct Export {
    path: PathBuf,
    anchor: NewFile,
}

impl Export {
    /// Capture the directory before waiting for the editor or profile queue.
    pub fn selected(path: &Path) -> Result<Self> {
        if !crate::startup::is_local_path(path) {
            return Err(DbError::Invalid);
        }
        let (Some(name), Some(parent)) = (path.file_name(), path.parent()) else {
            return Err(DbError::Invalid);
        };
        let path = crate::startup::resolve_local(parent)
            .ok_or(DbError::Invalid)?
            .join(name);
        let anchor = NewFile::selected(&path)?;
        Ok(Self { path, anchor })
    }

    pub fn prepare(
        &self,
        db: &Database<'_>,
        work: &Work,
        active: impl Fn() -> bool,
    ) -> Result<PreparedExport> {
        active().then_some(()).ok_or(DbError::Stale)?;
        self.anchor.check()?;
        let note = work.lock()?.saved_note(db)?;
        note.prepare_export(db, &self.path)
    }

    pub fn stage(
        &self,
        prepared: PreparedExport,
        active: impl Fn() -> bool,
    ) -> Result<StagedExport> {
        prepared.stage(|| active() && self.anchor.check().is_ok())
    }

    pub fn publish(
        &self,
        db: &Database<'_>,
        staged: StagedExport,
        active: impl Fn() -> bool,
    ) -> Result<Vec<FrameIssue>> {
        active().then_some(()).ok_or(DbError::Stale)?;
        self.anchor.check()?;
        staged.publish(db, || active() && self.anchor.check().is_ok())
    }

    #[cfg(test)]
    pub fn write(
        &self,
        db: &Database<'_>,
        work: &Work,
        active: impl Fn() -> bool,
    ) -> Result<Vec<FrameIssue>> {
        let prepared = self.prepare(db, work, &active)?;
        let staged = self.stage(prepared, &active)?;
        self.publish(db, staged, active)
    }
}
