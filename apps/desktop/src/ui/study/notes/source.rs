//! Profile-owned history. A selection stays a document ID and revision, even
//! for imported Markdown with no matching media or installed extension.
use super::super::{AppendTarget, NoteTarget, Target, work};
use super::{frames, lines};
use iris_app::resume::{References, TimeLink};
use iris_base::{
    rt::CancelToken,
    text::{has_control_or_bidi, has_disallowed_multiline_char},
};
use iris_data::{
    annotations::{Draft, FrameIssue, Note, NoteId, Original},
    db::{Database, DbError},
};
use std::{sync::Arc, time::Duration};

type Result<T> = std::result::Result<T, DbError>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Key {
    Saved(NoteId),
    Draft(AppendTarget),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Selection {
    pub key: Key,
    pub revision: u64,
}

// A link belongs to an occurrence in one exact note revision. Keep only
// identities and the confirmed playback time base across a trip to the player.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::study) struct Citation {
    pub(super) selection: Selection,
    pub(super) index: usize,
    pub(super) cut: (Target, Duration),
}

impl Citation {
    pub(super) fn current(
        &self,
        cut: Option<(Target, Duration)>,
        selection: Selection,
        index: usize,
    ) -> bool {
        cut == Some(self.cut) && selection == self.selection && index == self.index
    }

    fn resolve(self, db: &Database<'_>, doc: &Document) -> Result<Duration> {
        if doc.selection != self.selection {
            return Err(DbError::Conflict);
        }
        let (target, duration) = self.cut;
        let digest = work::digest(db, target)?;
        let (_, link) = doc.links.get(self.index).ok_or(DbError::Stale)?;
        match doc.target.seek(link, target.media, &digest, duration) {
            Some(iris_app::Action::Seek(position)) => Ok(position),
            _ => Err(DbError::Stale),
        }
    }
}

pub(super) fn stamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn append_quote(markdown: &mut String, at: &TimeLink, prior: usize, text: &str) -> Result<()> {
    if text.trim().is_empty() {
        return Err(DbError::Invalid);
    }
    markdown.push_str(&format!("\n\n[{}]({at}) {text}", stamp(at.position_ms)));
    // An unclosed literal block must not swallow a newly quoted link.
    if References::read(markdown).times.get(prior) != Some(at) {
        return Err(DbError::Invalid);
    }
    Ok(())
}

pub(super) struct Document {
    pub selection: Selection,
    pub target: NoteTarget,
    pub copy: bool,
    pub links: Vec<(usize, TimeLink)>,
    pub frames: Vec<frames::Reference>,
    body: Body,
}

// Keep the exact profile-owned revision the user read. Re-loading after a
// conflict and applying the same line number could edit a different passage.
enum Body {
    Saved(Arc<Note>),
    Draft(String),
}

impl Document {
    fn saved(note: Note) -> Self {
        let index = References::lines(note.markdown());
        let frames = index
            .frames
            .into_iter()
            .map(|(line, label, digest)| frames::Reference::new(line, label, digest))
            .collect();
        Self {
            selection: Selection {
                key: Key::Saved(note.id()),
                revision: note.revision(),
            },
            target: note.target(),
            copy: note.conflict_of().is_some(),
            links: index.times,
            frames,
            body: Body::Saved(Arc::new(note)),
        }
    }

    pub fn body(&self) -> &str {
        match &self.body {
            Body::Saved(note) => note.markdown(),
            Body::Draft(text) => text,
        }
    }

    pub fn conflict_copy(&self, edit: Edit, text: String) -> Option<Request> {
        let Body::Saved(note) = &self.body else {
            return None;
        };
        let (Edit::Line(to, _) | Edit::Append(to)) = edit else {
            return None;
        };
        (to == self.selection).then(|| Request::SaveCopy(edit, text, note.clone()))
    }

    fn read(db: &Database<'_>, key: Key) -> Result<Self> {
        match key {
            Key::Saved(id) => Ok(Self::saved(db.note(id)?)),
            Key::Draft(to) => Ok(Self::draft(to, checkpoint(db, to)?)),
        }
    }

    fn draft(to: AppendTarget, draft: Draft) -> Self {
        Self {
            selection: Selection {
                key: Key::Draft(to),
                revision: to.revision,
            },
            target: draft.target(),
            copy: false,
            links: References::timed_lines(&draft.markdown),
            frames: Vec::new(),
            body: Body::Draft(draft.markdown),
        }
    }
}

pub(super) struct Originals {
    pub at: usize,
    pub count: usize,
    pub selected: Option<Arc<Original>>,
}

impl Originals {
    fn read(db: &Database<'_>, at: usize, stop: &CancelToken) -> Result<Self> {
        let mut entries = db.preview_originals()?;
        check(stop)?;
        let count = entries.len();
        if count != 0 && at >= count {
            return Err(DbError::Stale);
        }
        // Keep a broken item's position so it can be skipped explicitly.
        let selected = entries.nth(at).and_then(Result::ok).map(Arc::new);
        Ok(Self {
            at,
            count,
            selected,
        })
    }

    pub fn adjacent(&self, forward: bool) -> Option<Request> {
        if self.count < 2 {
            return None;
        }
        let next = (self.at + if forward { 1 } else { self.count - 1 }) % self.count;
        Some(Request::Originals(next))
    }

    pub fn confirm(&self) -> Option<Request> {
        self.selected
            .as_ref()
            .filter(|entry| entry.available())
            .cloned()
            .map(Request::RestoreOriginal)
    }
}

#[derive(Default)]
pub(super) struct History {
    pub rows: Vec<Key>,
    pub at: usize,
    pub document: Option<Document>,
    pub unavailable: usize,
    pub undo: Option<Undo>,
}

#[derive(Clone)]
pub(super) struct Undo {
    selection: Selection,
    original: Arc<Note>,
}

impl Undo {
    pub fn added<'a>(&self, doc: &'a Document) -> Option<&'a str> {
        if self.selection != doc.selection
            || self.selection.key != Key::Saved(self.original.id())
            || self.selection.revision <= self.original.revision()
        {
            return None;
        }
        let prior = self.original.markdown();
        let added = doc.body().strip_prefix(prior)?;
        let added = if prior.is_empty() {
            added
        } else {
            added.strip_prefix("\n\n")?
        };
        (!added.is_empty()).then_some(added)
    }
}

impl History {
    fn load(db: &Database<'_>, query: &str, stop: &CancelToken) -> Result<Self> {
        let hits = db.search_notes(query)?;
        let mut unavailable = hits.damaged_index_rows + hits.unavailable.len();
        let mut rows: Vec<_> = hits.matches.into_iter().map(Key::Saved).collect();
        if query.is_empty() {
            let drafts = db.drafts()?;
            unavailable += drafts.damaged_rows;
            for draft in drafts.open {
                check(stop)?;
                // No insertion identity is available for orphaned drafts.
                // Never match by text, position, or a similar filename.
                if let Ok(to) = draft.append_target(db) {
                    rows.push(Key::Draft(to));
                } else {
                    unavailable += 1;
                }
            }
        }
        check(stop)?;
        let document = rows
            .first()
            .map(|key| Document::read(db, *key))
            .transpose()?;
        Ok(Self {
            rows,
            at: 0,
            document,
            unavailable,
            undo: None,
        })
    }

    // Keep the user's result set in order until they explicitly refresh it.
    // A saved draft may also have an older saved occurrence in this list.
    pub fn remember(&mut self, doc: Document, edit: Option<Edit>) {
        self.undo = match (edit, self.document.as_ref()) {
            (Some(Edit::Append(to) | Edit::Quote(Citation { selection: to, .. })), Some(old))
                if old.selection == to && doc.selection.key == to.key =>
            {
                if let Body::Saved(original) = &old.body {
                    let undo = Undo {
                        selection: doc.selection,
                        original: original.clone(),
                    };
                    undo.added(&doc).is_some().then_some(undo)
                } else {
                    None
                }
            }
            _ => None,
        };
        let key = doc.selection.key;
        if matches!(self.rows.get(self.at), Some(Key::Draft(_)))
            && !matches!(edit, Some(Edit::New(_)))
        {
            self.rows.remove(self.at);
        }
        if let Some(index) = self.rows.iter().position(|k| *k == key) {
            self.at = index;
        } else {
            self.at = self.at.min(self.rows.len());
            self.rows.insert(self.at, key);
        }
        self.document = Some(doc);
    }

    pub fn adjacent(&self, forward: bool) -> Option<Request> {
        let count = self.rows.len();
        if count < 2 || self.at >= count {
            return None;
        }
        let index = (self.at + if forward { 1 } else { count - 1 }) % count;
        Some(Request::Select(index, self.rows[index]))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Edit {
    New(Option<Target>),
    Append(Selection),
    Quote(Citation),
    Line(Selection, usize),
    Recover(Selection),
}

pub(super) enum Request {
    List(String),
    Originals(usize),
    RestoreOriginal(Arc<Original>),
    Return(Citation),
    Seek(Citation),
    Frame(frames::Location),
    Undo(Undo),
    Select(usize, Key),
    Write(Edit, String),
    Annotate(String, String),
    SaveCopy(Edit, String, Arc<Note>),
    Export(Selection, super::Destination),
}

pub(super) enum Reply {
    Loaded(History),
    Originals(Originals),
    Restored(Document),
    Returned(History, Option<usize>),
    Seek(Citation, Duration),
    Frame(frames::Location, frames::Decoded),
    Selected(usize, Document),
    Saved(Document),
    Exported(Vec<FrameIssue>),
}

fn check(stop: &CancelToken) -> Result<()> {
    (!stop.is_cancelled()).then_some(()).ok_or(DbError::Stale)
}

fn checkpoint(db: &Database<'_>, to: AppendTarget) -> Result<Draft> {
    db.drafts()?
        .open
        .into_iter()
        .find(|d| d.append_target(db) == Ok(to))
        .ok_or(DbError::Conflict)
}

fn verified(db: &Database<'_>, selection: Selection) -> Result<Note> {
    let Key::Saved(id) = selection.key else {
        return Err(DbError::Invalid);
    };
    let note = db.note(id)?;
    if note.revision() != selection.revision {
        return Err(DbError::Conflict);
    }
    Ok(note)
}

/// A picker result is only a proposal. Reject a changed entry, an occupied
/// filename or the profile itself before asking the user to confirm.
pub(super) fn review(
    db: &Database<'_>,
    owner: (u64, u64),
    stop: &CancelToken,
    selection: Selection,
    target: super::Destination,
) -> Result<super::Destination> {
    if (db.profile_id(), db.session_id()) != owner {
        return Err(DbError::Stale);
    }
    check(stop)?;
    verified(db, selection)?;
    if target.path.starts_with(db.profile().root()?) {
        return Err(DbError::Invalid);
    }
    target.anchor.check().map_err(|_| DbError::Stale)?;
    check(stop)?;
    Ok(target)
}

fn editor(db: &Database<'_>, selection: Selection) -> Result<Draft> {
    match selection.key {
        Key::Draft(to) if selection.revision == to.revision => checkpoint(db, to),
        Key::Draft(_) => Err(DbError::Conflict),
        Key::Saved(id) => {
            let current = verified(db, selection)?;
            let drafts = db.drafts()?;
            if drafts.damaged_rows != 0 || drafts.open.iter().any(|draft| draft.id() == id) {
                return Err(DbError::Conflict);
            }
            current.edit()
        }
    }
}

pub(super) fn valid_excerpt(excerpt: &str) -> bool {
    excerpt.len() <= 4096 && !excerpt.trim().is_empty() && !has_disallowed_multiline_char(excerpt)
}

fn validate_line(text: &str) -> Result<()> {
    if text.chars().count() > 4000
        || has_control_or_bidi(text)
        || text.contains(['\u{2028}', '\u{2029}'])
    {
        return Err(DbError::Invalid);
    }
    Ok(())
}

// The viewer supplies literal text, never Markdown. Indent every line so
// even attachment and time-link syntax cannot create active references.
fn annotated_text(excerpt: &str, annotation: &str) -> Result<String> {
    validate_line(annotation)?;
    if !valid_excerpt(excerpt) || annotation.trim().is_empty() {
        return Err(DbError::Invalid);
    }
    let mut text = String::new();
    for line in excerpt.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        text.push_str("    ");
        text.push_str(line);
        text.push('\n');
    }
    text.push('\n');
    text.push_str(annotation);
    Ok(text)
}

fn save(
    db: &mut Database<'_>,
    edit: Edit,
    text: String,
    original: Option<&Note>,
    stop: &CancelToken,
) -> Result<Document> {
    validate_line(&text)?;
    let mut draft = match (edit, original) {
        (Edit::Append(to) | Edit::Line(to, _), Some(note))
            if to.key == Key::Saved(note.id()) && to.revision == note.revision() =>
        {
            note.edit()?
        }
        (_, Some(_)) => return Err(DbError::Stale),
        (Edit::New(media), None) => {
            let target = if let Some(target) = media {
                if target.mode != iris_data::ProfileMode::Normal {
                    return Err(DbError::Stale);
                }
                work::digest(db, target)?;
                NoteTarget::Media(target.media)
            } else {
                NoteTarget::General
            };
            Draft::new(db, target)?
        }
        (Edit::Append(selected) | Edit::Line(selected, _), None) => editor(db, selected)?,
        (Edit::Quote(link), None) if matches!(link.selection.key, Key::Saved(_)) => {
            editor(db, link.selection)?
        }
        (Edit::Recover(selected), None)
            if matches!(selected.key, Key::Draft(_)) && text.is_empty() =>
        {
            editor(db, selected)?
        }
        (Edit::Recover(_) | Edit::Quote(_), None) => return Err(DbError::Invalid),
    };
    match edit {
        Edit::Recover(_) => {}
        Edit::Quote(link) => {
            let doc = Document::read(db, link.selection.key)?;
            link.resolve(db, &doc)?;
            append_quote(
                &mut draft.markdown,
                &doc.links[link.index].1,
                doc.links.len(),
                &text,
            )?;
        }
        Edit::Line(_, index) => {
            if !lines::replace(&mut draft.markdown, index, &text) {
                return Err(DbError::Invalid);
            }
        }
        Edit::Append(_) | Edit::New(_) => {
            if text.trim().is_empty() {
                return Err(DbError::Invalid);
            }
            if !draft.markdown.is_empty() {
                draft.markdown.push_str("\n\n");
            }
            draft.markdown.push_str(&text);
        }
    }
    check(stop)?;
    let saved = if original.is_some() {
        draft.save_as_copy(db)?
    } else {
        draft.save(db)?
    };
    Ok(Document::saved(saved))
}

pub(super) fn run(
    db: &mut Database<'_>,
    owner: (u64, u64),
    stop: &CancelToken,
    request: Request,
) -> Result<Reply> {
    if (db.profile_id(), db.session_id()) != owner {
        return Err(DbError::Stale);
    }
    check(stop)?;
    match request {
        Request::List(query) => History::load(db, query.trim(), stop).map(Reply::Loaded),
        Request::Originals(at) => Originals::read(db, at, stop).map(Reply::Originals),
        Request::RestoreOriginal(original) => {
            let draft = original.restore(db, || !stop.is_cancelled())?;
            let to = draft.append_target(db)?;
            Ok(Reply::Restored(Document::draft(to, draft)))
        }
        Request::Return(link) => {
            let mut history = History::load(db, "", stop)?;
            if let Some(at) = history
                .rows
                .iter()
                .position(|key| *key == link.selection.key)
            {
                let doc = Document::read(db, link.selection.key)?;
                if doc.selection == link.selection && link.index < doc.links.len() {
                    history.at = at;
                    history.document = Some(doc);
                    return Ok(Reply::Returned(history, Some(link.index)));
                }
            }
            Ok(Reply::Returned(history, None))
        }
        Request::Seek(link) => {
            let doc = Document::read(db, link.selection.key)?;
            let position = link.resolve(db, &doc)?;
            check(stop)?;
            Ok(Reply::Seek(link, position))
        }
        Request::Frame(location) => {
            let note = verified(db, location.selection)?;
            check(stop)?;
            let decoded = match note.frame_image(db, location.index) {
                Ok(Some(mut pixels)) => {
                    check(stop)?;
                    // The atlas consumes BGRA. Conversion stays on this worker.
                    for pixel in pixels.pixels_mut() {
                        pixel.0.swap(0, 2);
                    }
                    frames::Decoded::Image(pixels)
                }
                Ok(None) => frames::Decoded::Missing,
                Err(DbError::Corrupt) => frames::Decoded::Damaged,
                Err(e) => return Err(e),
            };
            check(stop)?;
            Ok(Reply::Frame(location, decoded))
        }
        Request::Undo(undo) => {
            let current = Document::read(db, undo.selection.key)?;
            undo.added(&current).ok_or(DbError::Conflict)?;
            let mut draft = editor(db, undo.selection)?;
            draft.markdown = undo.original.markdown().to_owned();
            check(stop)?;
            draft.save(db).map(Document::saved).map(Reply::Saved)
        }
        Request::Select(index, key) => Ok(Reply::Selected(index, Document::read(db, key)?)),
        Request::Write(edit, text) => save(db, edit, text, None, stop).map(Reply::Saved),
        Request::Annotate(excerpt, annotation) => {
            let body = annotated_text(&excerpt, &annotation)?;
            let mut draft = Draft::new(db, NoteTarget::General)?;
            draft.markdown = body;
            check(stop)?;
            Ok(Reply::Saved(Document::saved(draft.save(db)?)))
        }
        Request::SaveCopy(edit, text, original) => {
            save(db, edit, text, Some(&original), stop).map(Reply::Saved)
        }
        Request::Export(selected, destination) => {
            let note = verified(db, selected)?;
            let issues = note.export_checked(db, &destination.path, || {
                !stop.is_cancelled() && destination.anchor.check().is_ok()
            })?;
            Ok(Reply::Exported(issues))
        }
    }
}
