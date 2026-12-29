//! Profile-owned history. A selection stays a document ID and revision, even
//! for imported Markdown with no matching media or installed extension.
use super::super::{AppendTarget, NoteTarget, Target, work};
use super::lines;
use iris_base::{
    rt::CancelToken,
    text::{has_control_or_bidi, has_disallowed_multiline_char},
};
use iris_data::{
    annotations::{Draft, FrameIssue, Note, NoteId},
    db::{Database, DbError},
};
use std::sync::Arc;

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

pub(super) struct Document {
    pub selection: Selection,
    pub target: NoteTarget,
    pub copy: bool,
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
        Self {
            selection: Selection {
                key: Key::Saved(note.id()),
                revision: note.revision(),
            },
            target: note.target(),
            copy: note.conflict_of().is_some(),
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
            Key::Draft(to) => {
                let draft = checkpoint(db, to)?;
                Ok(Self {
                    selection: Selection {
                        key,
                        revision: to.revision,
                    },
                    target: draft.target(),
                    copy: false,
                    body: Body::Draft(draft.markdown),
                })
            }
        }
    }
}

#[derive(Default)]
pub(super) struct History {
    pub rows: Vec<Key>,
    pub at: usize,
    pub document: Option<Document>,
    pub unavailable: usize,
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
        })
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
    Line(Selection, usize),
    Recover(Selection),
}

pub(super) enum Request {
    List(String),
    Select(usize, Key),
    Write(Edit, String),
    Annotate(String, String),
    SaveCopy(Edit, String, Arc<Note>),
    Export(Selection, super::Destination),
}

pub(super) enum Reply {
    Loaded(History),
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
        (Edit::Recover(selected), None)
            if matches!(selected.key, Key::Draft(_)) && text.is_empty() =>
        {
            editor(db, selected)?
        }
        (Edit::Recover(_), None) => return Err(DbError::Invalid),
    };
    match edit {
        Edit::Recover(_) => {}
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
