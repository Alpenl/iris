//! All document IDs are supplied by the profile writer. Commands carry
//! the selected checkpoint, never a title or a path from a contribution.
use super::{
    Addition, AppendTarget, Capability, Command, Contribution, Invocation, Mode, NoteTarget, Target,
};
use iris_base::{rt::CancelToken, text::has_control_or_bidi};
use iris_data::{
    annotations::{Draft, Latest, Note},
    db::{Database, DbError},
    library::LibraryIndex,
};
use iris_plugin_host::highlights::DeliveryOutcome as Outcome;
use std::{cmp::Reverse, collections::HashSet, sync::Arc, time::Instant};
use unicode_segmentation::UnicodeSegmentation;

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
    let lines = if mode == Mode::Minutes {
        text.lines()
            .find(|s| !s.trim().is_empty())
            .into_iter()
            .collect::<Vec<_>>()
    } else {
        let mut tail: Vec<_> = text.lines().rev().take(5).collect();
        tail.reverse();
        tail
    };
    let (mut out, mut chars) = (String::new(), 0usize);
    'outer: for (idx, line) in lines.into_iter().enumerate() {
        if idx > 0 {
            if chars >= 380 {
                break;
            }
            out.push('\n');
            chars += 1;
        }
        for g in line.graphemes(true) {
            if has_control_or_bidi(g) || g.chars().any(char::is_control) {
                continue;
            }
            let len = g.chars().count();
            if chars + len > 380 {
                break 'outer;
            }
            chars += len;
            out.push_str(g);
        }
    }
    if out.trim().is_empty() {
        "空白笔记".into()
    } else {
        out
    }
}

fn catalog(
    db: &Database<'_>,
    guard: &Guard,
    target: Target,
    mode: Mode,
    selected: Option<AppendTarget>,
    digest: String,
) -> Result<Catalog, DbError> {
    let (mut rows, mut open) = (Vec::new(), HashSet::new());
    for draft in db.drafts()?.open {
        guard.check()?;
        if matches!(draft.target(), NoteTarget::Unmatched(_)) {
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
    let mut push_saved = |note: Note| -> Result<(), DbError> {
        guard.check()?;
        if let Some(to) = note.append_target()
            && accepts(target, mode, to)
            && !open.contains(&to.note)
        {
            rows.push(Row {
                target: to,
                preview: preview(note.markdown(), mode),
            });
        }
        Ok(())
    };
    if mode != Mode::Minutes {
        for item in db.notes_about(target.media, None)? {
            if let Latest::Saved(note) = item {
                push_saved(note)?;
            }
        }
    } else {
        let mut saved = Vec::new();
        db.visit_notes("", |note| saved.push(note))?;
        saved.sort_by_key(|n| Reverse(n.revision()));
        for note in saved {
            push_saved(note)?;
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
            .find(|d| d.append_target(db) == Ok(row))
            .ok_or(DbError::Conflict);
    }
    if open
        .iter()
        .any(|d| d.append_target(db).is_ok_and(|t| t.note == row.note))
    {
        return Err(DbError::Conflict);
    }
    if let Some(media) = row.media {
        return db
            .notes_about(media, None)?
            .into_iter()
            .find_map(|item| match item {
                Latest::Saved(n) if n.append_target() == Some(row) => Some(n),
                _ => None,
            })
            .ok_or(DbError::Conflict)?
            .edit();
    }
    let mut found = None;
    db.visit_notes("", |n| {
        if found.is_none() && n.append_target() == Some(row) {
            found = Some(n)
        }
    })?;
    found.ok_or(DbError::Conflict)?.edit()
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
            draft.save_checked(db, || guard.check())?.append_target()
        }
        Work::New => {
            let mut draft = Draft::new(db, NoteTarget::Media(target.media))?;
            draft.checkpoint_checked(db, || guard.check())?;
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
            draft.checkpoint_checked(db, || guard.check())?;
            Some(draft.append_target(db)?)
        }
        Work::Save(row) if row.draft.is_some() && mode != Mode::Minutes => {
            valid(row)?;
            let mut draft = editor(db, row)?;
            draft.save_checked(db, || guard.check())?.append_target()
        }
        Work::Insert(row, item) => {
            valid(row)?;
            let revision = db.append_note(row, item, || guard.check())?;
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
        if let Work::Insert(
            _,
            Addition::Highlight(at) | Addition::Excerpt { at, .. } | Addition::Frame { at, .. },
        ) = &work
            && !at.matches(&current)
        {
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
