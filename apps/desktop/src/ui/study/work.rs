//! All document IDs are supplied by the profile writer. Commands carry
//! the selected checkpoint, never a title or a path from a contribution.
use super::{
    Addition, AppendTarget, Capability, Command, Contribution, Invocation, Mode, NoteTarget, Target,
};
use iris_base::rt::CancelToken;
use iris_data::{
    annotations::Draft,
    db::{Database, DbError},
    library::LibraryIndex,
};
use iris_plugin_host::highlights::DeliveryOutcome as Outcome;
use std::{sync::Arc, time::Instant};

#[derive(Clone)]
pub(super) struct Guard {
    panel: Arc<Invocation>,
    action: Arc<Invocation>,
    target: Target,
    mode: Mode,
    cap: Capability,
    primary: Capability,
    expires: Instant,
    pub stop: CancelToken,
}
impl Guard {
    pub fn new(
        entry: &Contribution,
        cap: Capability,
        panel: Arc<Invocation>,
        action: Arc<Invocation>,
    ) -> Option<Self> {
        if !entry.auth.contains(cap) {
            return None;
        }
        let stop = CancelToken::new();
        panel.worker().cancel_token().link(&stop).ok()?;
        action.worker().cancel_token().link(&stop).ok()?;
        Some(Self {
            panel,
            action,
            target: entry.target,
            mode: entry.mode,
            primary: entry.primary,
            cap,
            expires: entry.auth.expires()?,
            stop,
        })
    }

    pub fn limit(&mut self, expires: Instant) {
        self.expires = self.expires.min(expires);
    }

    pub fn active(&self) -> bool {
        !self.stop.is_cancelled()
            && Instant::now() < self.expires
            && self.panel.active()
            && self.action.active()
    }
    pub fn check(&self) -> Result<(), DbError> {
        self.active().then_some(()).ok_or(DbError::Stale)
    }
    fn permits(&self, target: Target, mode: Mode, work: &Work) -> bool {
        if self.target != target || self.mode != mode {
            return false;
        }
        let required = match (mode, work) {
            (Mode::Editor, Work::Insert(_, Addition::Frame { .. })) => Capability::InsertVideoFrame,
            (Mode::Editor, Work::Insert(_, Addition::Excerpt { .. })) => {
                Capability::ReadSubtitleCue
            }
            (Mode::Minutes, Work::Insert(_, Addition::Minutes(_)))
            | (Mode::Highlight(Command::NoteHighlight), Work::Insert(_, Addition::Highlight(_)))
            | (Mode::Editor | Mode::Highlight(Command::NoteHighlight), Work::Save(_))
            | (Mode::Editor, Work::Record(..))
            | (
                Mode::Editor | Mode::Minutes | Mode::Highlight(Command::NoteHighlight),
                Work::New | Work::Read,
            ) => self.primary,
            _ => return false,
        };
        required == self.cap
    }
}

pub(super) struct Row {
    pub target: AppendTarget,
    pub preview: String,
}

pub(super) struct Catalog {
    pub rows: Vec<Row>,
    pub digest: String,
    pub selected: Option<usize>,
}

impl Catalog {
    pub fn row(&self) -> Option<&Row> {
        self.rows.get(self.selected?)
    }
    pub fn step(&mut self, next: bool) {
        let n = self.rows.len();
        if n == 0 {
            return;
        }
        self.selected = Some(match self.selected {
            None if next => 0,
            None => n - 1,
            Some(i) if next => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
        })
    }
}

pub(super) enum Work {
    Read,
    New,
    Record(AppendTarget, String),
    Save(AppendTarget),
    Insert(AppendTarget, Addition),
}

pub(super) struct Reply {
    pub outcome: Outcome,
    pub result: Result<Catalog, DbError>,
}

pub(super) fn digest(db: &Database<'_>, target: Target) -> Result<String, DbError> {
    if db.session_id() != target.session || db.profile_id() != target.media.profile.0 {
        return Err(DbError::Stale);
    }
    let entry = LibraryIndex::entry(db, target.media).map_err(|_| DbError::Stale)?;
    target.marker_digest(&entry).ok_or(DbError::Stale)
}

fn accepts(target: Target, mode: Mode, row: AppendTarget) -> bool {
    row.session == target.session
        && row.profile == target.media.profile
        && match mode {
            Mode::Minutes => row.media.is_none() && row.draft.is_none(),
            _ => row.media == Some(target.media),
        }
}

fn preview(text: &str, mode: Mode) -> String {
    // This stays in the native confirmation UI. A sender only receives
    // the delivery outcome. Never send it this label or the original.
    let text = if mode == Mode::Minutes {
        text.lines()
            .find(|s| !s.trim().is_empty())
            .unwrap_or_default()
    } else {
        text
    };
    let mut lines = text.lines().rev().take(5).collect::<Vec<_>>();
    lines.reverse();
    let s = lines.join("\n");
    let mut preview: String = s
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .take(380)
        .collect();
    if preview.trim().is_empty() {
        preview = "空白笔记".into()
    }
    preview
}

fn catalog(
    db: &Database<'_>,
    guard: &Guard,
    target: Target,
    mode: Mode,
    selected: Option<AppendTarget>,
    digest: String,
) -> Result<Catalog, DbError> {
    let mut rows = Vec::new();
    let mut open = std::collections::HashSet::new();
    for draft in db.drafts()?.open {
        guard.check()?;
        if matches!(draft.target(), NoteTarget::Unmatched(_)) {
            // Retain unmatched originals without letting them block other notes.
            continue;
        }
        let to = draft.append_target(db)?;
        open.insert(to.note);
        if accepts(target, mode, to) {
            rows.push(Row {
                target: to,
                preview: preview(&draft.markdown, mode),
            });
        }
    }
    for id in db.search_notes("")?.matches {
        guard.check()?;
        let note = db.note(id)?;
        if let Some(to) = note.append_target()
            && accepts(target, mode, to)
            && !open.contains(&to.note)
        {
            rows.push(Row {
                target: to,
                preview: preview(note.markdown(), mode),
            });
        }
    }
    let selected = selected.and_then(|s| rows.iter().position(|r| r.target == s));
    Ok(Catalog {
        rows,
        digest,
        selected,
    })
}

fn editor(db: &Database<'_>, row: AppendTarget) -> Result<Draft, DbError> {
    let open = db.drafts()?.open;
    if row.draft.is_some() {
        return open
            .into_iter()
            .find(|draft| draft.append_target(db) == Ok(row))
            .ok_or(DbError::Conflict);
    }
    if open.iter().any(|draft| {
        draft
            .append_target(db)
            .is_ok_and(|target| target.note == row.note)
    }) {
        return Err(DbError::Conflict);
    }
    for id in db.search_notes("")?.matches {
        let note = db.note(id)?;
        if note.append_target() == Some(row) {
            return note.edit();
        }
    }
    Err(DbError::Conflict)
}

fn commit(
    db: &mut Database<'_>,
    guard: &Guard,
    target: Target,
    mode: Mode,
    work: Work,
) -> Result<Option<AppendTarget>, DbError> {
    guard.check()?;
    let valid = |row| {
        accepts(target, mode, row)
            .then_some(())
            .ok_or(DbError::Stale)
    };
    let selected = match work {
        Work::Read => None,
        Work::New if mode == Mode::Minutes => {
            let mut draft = Draft::new(db, NoteTarget::General)?;
            guard.check()?;
            draft.save(db)?.append_target()
        }
        Work::New => {
            let mut draft = Draft::new(db, NoteTarget::Media(target.media))?;
            guard.check()?;
            draft.checkpoint(db)?;
            Some(draft.append_target(db)?)
        }
        Work::Record(row, text) if mode == Mode::Editor => {
            valid(row)?;
            if text.trim().is_empty()
                || text.chars().count() > 4000
                || iris_base::text::has_control_or_bidi(&text)
            {
                return Err(DbError::Invalid);
            }
            let mut draft = editor(db, row)?;
            if !draft.markdown.is_empty() {
                draft.markdown.push_str("\n\n");
            }
            draft.markdown.push_str(&text);
            guard.check()?;
            draft.checkpoint(db)?;
            Some(draft.append_target(db)?)
        }
        Work::Save(row) if row.draft.is_some() && mode != Mode::Minutes => {
            valid(row)?;
            let mut draft = editor(db, row)?;
            guard.check()?;
            draft.save(db)?.append_target()
        }
        Work::Insert(row, item) => {
            valid(row)?;
            guard.check()?;
            let revision = db.append_note(row, item)?;
            Some(AppendTarget { revision, ..row })
        }
        _ => return Err(DbError::Invalid),
    };
    Ok(selected)
}

pub(super) fn run(
    db: &mut Database<'_>,
    guard: &Guard,
    target: Target,
    mode: Mode,
    previous: Option<&str>,
    work: Work,
) -> Reply {
    let mut outcome = Outcome::Rejected;
    let result = (|| {
        guard.check()?;
        if !guard.permits(target, mode, &work) {
            return Err(DbError::Stale);
        }
        let current = digest(db, target)?;
        if previous.is_some_and(|v| v != current) {
            return Err(DbError::Stale);
        }
        let selected = match commit(db, guard, target, mode, work) {
            Ok(target) => target,
            Err(error) => {
                outcome = match error {
                    DbError::Storage => Outcome::Unknown,
                    DbError::Stale | DbError::Conflict | DbError::ReadOnly | DbError::Busy => {
                        Outcome::Rejected
                    }
                    _ => Outcome::Failed,
                };
                return Err(error);
            }
        };
        // A failed refresh after the durable commit cannot turn a successful
        // insertion into an invitation to submit it twice.
        outcome = Outcome::Completed;
        guard.check()?;
        catalog(db, guard, target, mode, selected, current)
    })();
    Reply { outcome, result }
}
