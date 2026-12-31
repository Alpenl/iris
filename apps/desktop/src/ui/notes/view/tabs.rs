//! Open notes and getting their text into the profile.
use super::super::{
    preview::Page,
    store::{self, Key, Opened, Work},
};
use super::{
    NotesView, ask,
    follow::is_own,
    labels, note_style,
    progress::{Job, Progress},
    text::{self, Reading},
};
use futures::channel::oneshot;
use gpui::{Context, Entity, Focusable as _, SharedString, Subscription, Task, prelude::*};
use iris_app::resume::MediaKey;
use iris_data::{
    annotations::NoteId,
    db::{Database, DbError},
};
use iris_editor::{Editor, EditorEvent, Selection};
use iris_plugin_host::highlights::NoteTarget;
use std::{collections::VecDeque, rc::Rc, sync::Arc, time::Duration};

/// The longest note the profile accepts.
pub(super) const LIMIT: usize = 256 * 1024;
const PAUSE: Duration = Duration::from_millis(800);

/// A picture the text already refers to but the profile does not hold yet.
#[derive(Clone)]
pub(super) struct Frame {
    pub jpeg: Arc<Vec<u8>>,
    pub sha: String,
}

pub(super) struct Tab {
    pub id: u64,
    pub note: NoteId,
    pub target: NoteTarget,
    pub work: Work,
    pub editor: Entity<Editor>,
    pub progress: Progress,
    pub reading: Reading,
    /// What "go back to the saved text" returns to, when it is known.
    pub saved_text: Option<Arc<str>>,
    pub frames: VecDeque<Frame>,
    pub closing: bool,
    /// The saved file is damaged or gone, so only a copy can be saved.
    pub damaged: bool,
    copy: bool,
    /// Title and state when the list was last read for this note.
    listed: Option<(String, bool)>,
    pause: Option<Task<()>>,
    _events: Subscription,
}

impl Tab {
    pub fn media(&self) -> Option<MediaKey> {
        match self.target {
            NoteTarget::Media(key) => Some(key),
            NoteTarget::General | NoteTarget::Unmatched(_) => None,
        }
    }
}

enum Done {
    Kept,
    Saved {
        note: store::Saved,
        text: Arc<str>,
        asked: bool,
    },
    Attached,
}

/// Every checkpoint gives a draft a new key, so a listed one may be out of
/// date. The note itself is still there under its id.
fn open_latest(db: &Database<'_>, key: Key) -> store::Result<Opened> {
    match store::open(db, key) {
        Err(DbError::Conflict) => {
            let rows = store::list(db, "")?.rows;
            let now = rows.iter().find(|row| note_of(row.key) == note_of(key));
            store::open(db, now.ok_or(DbError::Stale)?.key)
        }
        opened => opened,
    }
}

pub(super) fn note_of(key: Key) -> NoteId {
    match key {
        Key::Saved(id) | Key::Draft(id, _) => id,
    }
}

/// Where a step to the next or previous tab lands.
pub(super) fn step(at: usize, count: usize, back: bool) -> usize {
    (at + if back { count - 1 } else { 1 }) % count
}

/// The tab to show once the one at `at` is gone, out of `left` others.
pub(super) fn neighbor(at: usize, left: usize) -> Option<usize> {
    (left > 0).then(|| at.min(left - 1))
}

/// Take the item at `from` out and put it where `to` was.
pub(super) fn carry<T>(items: &mut Vec<T>, from: usize, to: usize) {
    let item = items.remove(from);
    items.insert(to, item);
}

/// What closing a tab still needs.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Leave {
    Remove,
    Save,
    /// The text could not be saved, so it stays on screen.
    Stay,
}

pub(super) fn leave(progress: &Progress, blank: bool) -> Leave {
    if !progress.dirty() || (blank && progress.unrecorded()) {
        Leave::Remove
    } else if progress.failed {
        Leave::Stay
    } else {
        Leave::Save
    }
}

impl NotesView {
    pub(super) fn active(&self) -> Option<&Tab> {
        self.active.and_then(|id| self.tab(id))
    }

    pub(super) fn tab(&self, id: u64) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    pub(super) fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    pub(super) fn title(&self, tab: &Tab) -> SharedString {
        self.named(&tab.reading.title)
    }

    fn with_note(&self, note: NoteId) -> Option<u64> {
        self.tabs
            .iter()
            .find(|tab| tab.note == note)
            .map(|tab| tab.id)
    }

    pub(super) fn open(&mut self, key: Key, cx: &mut Context<Self>) {
        if let Some(id) = self.with_note(note_of(key)) {
            self.opening = None;
            self.activate(id, cx);
            return;
        }
        let profile = self.profile.clone();
        self.opening = Some(cx.spawn(async move |this, cx| {
            let opened = ask(&profile, cx, move |db| open_latest(db, key)).await;
            let _ = this.update(cx, |view, cx| match opened {
                Ok(opened) => {
                    let id = view.add(opened, true, cx);
                    view.activate(id, cx);
                }
                Err(_) => {
                    view.refresh_list(Duration::ZERO, cx);
                    view.warn(
                        view.appearance.label(
                            "打不开这篇笔记，它可能已经改动或被移走。",
                            "This note could not be opened. It may have changed or moved.",
                        ),
                        cx,
                    );
                }
            });
        }));
    }

    /// Nothing is stored until something is typed.
    pub(super) fn create(&mut self, target: NoteTarget, start: String, cx: &mut Context<Self>) {
        let profile = self.profile.clone();
        cx.spawn(async move |this, cx| {
            let opened = ask(&profile, cx, move |db| store::create(db, target.clone())).await;
            let _ = this.update(cx, |view, cx| {
                view.creating = false;
                match opened {
                    Ok(mut opened) => {
                        let quoted = !start.is_empty();
                        opened.text = start;
                        let id = view.add(opened, false, cx);
                        view.activate(id, cx);
                        if quoted {
                            view.want(id, Job::Keep, cx);
                        }
                        view.pump(Some(id), cx);
                    }
                    Err(_) => {
                        view.insertions.clear();
                        view.warn(
                            view.appearance.label(
                                "现在不能新建笔记，请稍后再试。",
                                "A note cannot be created now. Please try again later.",
                            ),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn new_note(&mut self, cx: &mut Context<Self>) {
        self.create(NoteTarget::General, String::new(), cx);
    }

    /// The tab for this note, behind the open one until it is activated.
    /// `stored`: the profile holds this text already.
    pub(super) fn add(&mut self, opened: Opened, stored: bool, cx: &mut Context<Self>) -> u64 {
        // The note may have been opened another way in the meantime.
        if let Some(id) = self.with_note(opened.id) {
            return id;
        }
        let a = self.appearance;
        let editor = cx.new(|cx| {
            let mut editor = Editor::new(note_style(a), labels(a), cx);
            editor.set_limit(LIMIT);
            editor.conceal(Rc::new(is_own), cx);
            editor.set_text(&opened.text, cx);
            editor
        });
        // Writing goes on where the text stops, never in front of its heading.
        let fresh = editor.clone();
        self.later(cx, move |_, window, cx| {
            fresh.update(cx, |editor, cx| {
                let end = editor.text().len();
                editor.select(Selection::caret(end), window, cx);
            });
        });
        self.next_tab += 1;
        let id = self.next_tab;
        let events = cx.subscribe(&editor, move |view, _, event, cx| match event {
            EditorEvent::Changed => view.changed(id, cx),
            EditorEvent::Link(target) => view.follow(target, cx),
            EditorEvent::Full => view.warn(
                view.appearance.label(
                    "这篇笔记已经写满，刚才的内容没有加进去。请另建一篇接着写。",
                    "This note is full, so the last change was not made. Please continue in a new note.",
                ),
                cx,
            ),
            EditorEvent::Submit { .. } | EditorEvent::Cancel => {}
        });
        let at = self
            .active
            .and_then(|id| self.tabs.iter().position(|tab| tab.id == id))
            .map_or(self.tabs.len(), |at| at + 1);
        let mut progress = Progress::opened(editor.read(cx).revision(), stored, opened.saved);
        if !opened.text.is_empty() {
            progress.written();
        }
        self.tabs.insert(
            at,
            Tab {
                id,
                note: opened.id,
                target: opened.target,
                work: opened.work,
                progress,
                reading: Reading::of(editor.read(cx).text()),
                saved_text: opened.saved.then(|| opened.text.into()),
                editor,
                frames: VecDeque::new(),
                closing: false,
                damaged: false,
                copy: false,
                listed: None,
                pause: None,
                _events: events,
            },
        );
        cx.notify();
        id
    }

    fn changed(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_mut(id) else { return };
        let editor = tab.editor.read(cx);
        tab.progress.edited(editor.revision());
        tab.reading = Reading::of(editor.text());
        tab.pause = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let _ = this.update(cx, |view, cx| {
                view.want(id, Job::Keep, cx);
                if view.active == Some(id) {
                    view.refresh_related(cx);
                }
            });
        }));
        if self.active == Some(id) {
            self.sync_page(cx);
        }
        cx.notify();
    }

    pub(super) fn focus_editor(&mut self, cx: &mut Context<Self>) {
        self.later(cx, |view, window, cx| {
            let focus = match view.active() {
                Some(tab) => tab.editor.focus_handle(cx),
                None => view.focus.clone(),
            };
            window.focus(&focus, cx);
        });
    }

    pub(super) fn activate(&mut self, id: u64, cx: &mut Context<Self>) {
        self.select(id, cx);
        self.focus_editor(cx);
    }

    /// Show a tab and leave the focus where it is.
    pub(super) fn select(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.active != Some(id) {
            if let Some(before) = self.active.replace(id) {
                self.want(before, Job::Keep, cx);
            }
            self.related.clear();
            self.refresh_related(cx);
            self.sync_page(cx);
        }
        if let Some(at) = self.tabs.iter().position(|tab| tab.id == id) {
            self.strip.scroll_to_item(at);
        }
        cx.notify();
    }

    pub(super) fn step_tab(&mut self, back: bool, cx: &mut Context<Self>) {
        let at = self.tabs.iter().position(|tab| Some(tab.id) == self.active);
        if let Some(at) = at {
            self.activate(self.tabs[step(at, self.tabs.len(), back)].id, cx);
        }
    }

    /// Put a dragged tab in the place of another, or last.
    pub(super) fn move_tab(&mut self, id: u64, place: Option<u64>, cx: &mut Context<Self>) {
        let at = |id| self.tabs.iter().position(|tab| tab.id == id);
        // Either may have closed during the drag.
        let to = place.map_or(self.tabs.len().checked_sub(1), at);
        if let Some((from, to)) = at(id).zip(to) {
            carry(&mut self.tabs, from, to);
            self.activate(id, cx);
        }
    }

    pub(super) fn close_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.closing = true;
            // An earlier failure is no reason not to try again now.
            tab.progress.failed = false;
            self.drive(id, cx);
        }
    }

    fn remove(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(at) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        self.tabs.remove(at);
        if self.active == Some(id) {
            self.active = None;
            match neighbor(at, self.tabs.len()) {
                Some(next) => self.activate(self.tabs[next].id, cx),
                None => {
                    self.refresh_related(cx);
                    self.sync_page(cx);
                    self.focus_editor(cx);
                }
            }
        }
        self.refresh_list(Duration::ZERO, cx);
        self.refresh_mentions(cx);
        cx.notify();
    }

    pub(super) fn want(&mut self, id: u64, job: Job, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.progress.want(job);
            self.drive(id, cx);
        }
    }

    /// Start the next write of this tab. Each tab has one under way at most.
    pub(super) fn drive(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_mut(id) else { return };
        if !tab.progress.idle() {
            return;
        }
        // Deleted again before it was stored.
        tab.frames
            .retain(|frame| text::reference(tab.editor.read(cx).text(), &frame.sha).is_some());
        let frame = tab.frames.front().cloned();
        let job = if frame.is_some() {
            tab.progress.start(Job::Keep);
            Job::Keep
        } else if let Some(job) = tab.progress.next() {
            job
        } else {
            self.settled(id, cx);
            return;
        };
        let text: Arc<str> = tab.editor.read(cx).text().into();
        let copy = job == Job::Save && std::mem::take(&mut tab.copy);
        let (work, profile) = (tab.work.clone(), self.profile.clone());
        // Not tied to the view: a write that was asked for always runs.
        cx.spawn(async move |this, cx| {
            let done = ask(&profile, cx, move |db| match (&frame, job) {
                (Some(frame), _) => {
                    store::attach(db, &work, text.to_string(), &frame.jpeg).map(|()| Done::Attached)
                }
                (None, Job::Keep) => {
                    store::checkpoint(db, &work, text.to_string()).map(|()| Done::Kept)
                }
                (None, Job::Save) => {
                    let save = if copy { store::save_copy } else { store::save };
                    save(db, &work, text.to_string()).map(|note| Done::Saved {
                        note,
                        text: text.clone(),
                        asked: copy,
                    })
                }
            })
            .await;
            let _ = this.update(cx, |view, cx| view.finished(id, job, done, cx));
        })
        .detach();
        cx.notify();
    }

    fn finished(&mut self, id: u64, job: Job, done: store::Result<Done>, cx: &mut Context<Self>) {
        let a = self.appearance;
        let Some(tab) = self.tab_mut(id) else { return };
        tab.progress.done(done.is_ok());
        match done {
            Ok(Done::Kept) => {}
            Ok(Done::Attached) => {
                let sha = tab.frames.pop_front().map(|frame| frame.sha);
                if let Some(sha) = sha.filter(|_| self.active == Some(id)) {
                    self.pictures.forget(&sha, cx);
                    self.sync_pictures(cx);
                }
            }
            Ok(Done::Saved { note, text, asked }) => {
                tab.note = note.id;
                tab.saved_text = Some(text);
                tab.damaged = false;
                if asked {
                    self.tell(a.label("已另存为副本。", "Saved as a copy."), cx);
                } else if note.copied {
                    self.tell(
                        a.label(
                            "这篇笔记在别处改动过，你写的内容已另存为一份副本。",
                            "This note was changed elsewhere, so your text was saved as a separate copy.",
                        ),
                        cx,
                    );
                }
            }
            Err(error) => {
                if let Some(frame) = tab.frames.pop_front() {
                    // The text is about to change, so closing has to wait.
                    tab.closing = false;
                    self.retract(id, frame.sha, cx);
                } else if job == Job::Save && matches!(error, DbError::Corrupt) {
                    // Explained beside the button that saves a copy.
                    tab.damaged = true;
                    self.select(id, cx);
                } else {
                    self.warn(save_failure(a.english(), error), cx);
                }
            }
        }
        // Reading every note after each checkpoint would be wasteful.
        if let Some(tab) = self.tab_mut(id) {
            let listed = (tab.reading.title.clone(), tab.progress.dirty());
            if tab.listed.as_ref() != Some(&listed) {
                tab.listed = Some(listed);
                self.refresh_list(Duration::ZERO, cx);
                self.refresh_mentions(cx);
            }
        }
        self.drive(id, cx);
        cx.notify();
    }

    pub(super) fn save_copy(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.copy = true;
            self.want(id, Job::Save, cx);
        }
    }

    fn retract(&mut self, id: u64, sha: String, cx: &mut Context<Self>) {
        self.later(cx, move |view, window, cx| {
            if let Some(tab) = view.tab(id) {
                tab.editor.clone().update(cx, |editor, cx| {
                    if let Some(range) = text::reference(editor.text(), &sha) {
                        editor.replace(range, "", window, cx);
                    }
                });
            }
        });
        self.warn(
            self.appearance.label(
                "画面没能存下来，只留下了时间。",
                "The picture could not be stored. Only its time was kept.",
            ),
            cx,
        );
    }

    /// Nothing is under way for this tab any more.
    fn settled(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(id)
            && tab.closing
        {
            let blank = tab.editor.read(cx).text().trim().is_empty();
            match leave(&tab.progress, blank) {
                Leave::Remove => self.remove(id, cx),
                Leave::Save => self.want(id, Job::Save, cx),
                Leave::Stay => tab.closing = false,
            }
        }
        self.answer_flushes(cx);
    }

    /// Checkpoint every unsaved tab. The host waits before closing or quitting.
    /// `false` means some text could not be stored; keep the window open.
    pub fn flush(&mut self, cx: &mut Context<Self>) -> Task<bool> {
        for tab in &mut self.tabs {
            tab.progress.failed = false;
        }
        self.waiting.ask_again();
        let (reply, answer) = oneshot::channel();
        self.flushes.push(reply);
        self.answer_flushes(cx);
        cx.spawn(async move |_, _| answer.await.unwrap_or(false))
    }

    pub(super) fn answer_flushes(&mut self, cx: &mut Context<Self>) {
        if self.flushes.is_empty() {
            return;
        }
        let exposed = self
            .tabs
            .iter()
            .filter(|tab| tab.progress.settled() && tab.progress.exposed() && !tab.progress.failed)
            .map(|tab| tab.id)
            .collect::<Vec<_>>();
        for id in exposed {
            self.want(id, Job::Keep, cx);
        }
        let settled = self
            .tabs
            .iter()
            .all(|tab| tab.progress.settled() && tab.frames.is_empty());
        if let Some(waiting) = self.waiting.verdict().filter(|_| settled) {
            let stored = waiting && !self.tabs.iter().any(|tab| tab.progress.exposed());
            for reply in self.flushes.drain(..) {
                let _ = reply.send(stored);
            }
        }
    }
}

fn save_failure(english: bool, error: DbError) -> &'static str {
    let (zh, en) = match error {
        DbError::ReadOnly => (
            "现在的资料是只读的，内容没有保存，还留在这里。",
            "This profile is read-only. Your text is not saved but still here.",
        ),
        DbError::Limit => (
            "这篇笔记太长，没有保存。内容还留在这里。",
            "This note is too long to save. Your text is still here.",
        ),
        DbError::Busy => (
            "资料正被占用，还没有保存。内容还留在这里，请稍后再试。",
            "The profile is in use, so nothing is saved yet. Your text is still here.",
        ),
        _ => (
            "保存失败，内容还留在这里。请检查磁盘空间后再试。",
            "Saving failed. Your text is still here. Check the disk space and try again.",
        ),
    };
    if english { en } else { zh }
}

impl Tab {
    pub fn page(&self, cx: &gpui::App) -> Page {
        Page::parse(self.editor.read(cx).text())
    }
}
