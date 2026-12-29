//! Profile-owned history. A selection stays a document ID and revision, even
//! for imported Markdown with no matching media or installed extension.
use super::super::{AppendTarget, NoteTarget, Target, work};
use super::lines;
use iris_base::{rt::CancelToken, text::has_control_or_bidi};
use iris_data::{
    annotations::{Draft, Note, NoteId},
    db::{Database, DbError},
};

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
    pub body: String,
}

impl Document {
    fn saved(note: &Note) -> Self {
        Self {
            selection: Selection {
                key: Key::Saved(note.id()),
                revision: note.revision(),
            },
            target: note.target(),
            copy: note.conflict_of().is_some(),
            body: note.markdown().to_owned(),
        }
    }

    fn read(db: &Database<'_>, key: Key) -> Result<Self> {
        match key {
            Key::Saved(id) => Ok(Self::saved(&db.note(id)?)),
            Key::Draft(to) => {
                let draft = checkpoint(db, to)?;
                Ok(Self {
                    selection: Selection {
                        key,
                        revision: to.revision,
                    },
                    target: draft.target(),
                    copy: false,
                    body: draft.markdown,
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
    Export(Selection, super::Destination),
}

pub(super) enum Reply {
    Loaded(History),
    Selected(usize, Document),
    Saved(Document),
    Exported(usize),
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

fn save(db: &mut Database<'_>, edit: Edit, text: String, stop: &CancelToken) -> Result<Document> {
    if text.chars().count() > 4000
        || has_control_or_bidi(&text)
        || text.contains(['\u{2028}', '\u{2029}'])
    {
        return Err(DbError::Invalid);
    }
    let mut draft = match edit {
        Edit::New(media) => {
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
        Edit::Append(selected) | Edit::Line(selected, _) => editor(db, selected)?,
        Edit::Recover(selected) if matches!(selected.key, Key::Draft(_)) && text.is_empty() => {
            editor(db, selected)?
        }
        Edit::Recover(_) => return Err(DbError::Invalid),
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
    Ok(Document::saved(&draft.save(db)?))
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
        Request::Write(edit, text) => save(db, edit, text, stop).map(Reply::Saved),
        Request::Export(selected, destination) => {
            let note = verified(db, selected)?;
            let issues = note.export_checked(db, &destination.path, || {
                !stop.is_cancelled() && destination.anchor.check().is_ok()
            })?;
            Ok(Reply::Exported(issues.len()))
        }
    }
}
