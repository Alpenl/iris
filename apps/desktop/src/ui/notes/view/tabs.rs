//! Open notes and getting their text into the profile.
use super::super::{
    is_own,
    store::{self, Key, Opened, Work},
};
use super::{
    NotesView, labels, note_style,
    progress::{Job, Progress},
    text::{self, Reading},
};
use futures::channel::oneshot;
use gpui::{Context, Entity, Focusable as _, SharedString, Subscription, Task, prelude::*};
use iris_data::{
    annotations::NoteId,
    db::{Database, DbError},
};
use iris_editor::{Editor, EditorEvent, Selection};
use iris_plugin_host::highlights::NoteTarget;
use std::{collections::VecDeque, rc::Rc, sync::Arc, time::Duration};

pub(super) const LIMIT: usize = 256 * 1024;
const PAUSE: Duration = Duration::from_millis(800);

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
    pub reading_rev: u64,
    pub related_sent: Option<Arc<[Option<String>]>>,
    pub saved_text: Option<Arc<str>>,
    pub frames: VecDeque<Frame>,
    pub closing: bool,
    pub damaged: bool,
    copy: bool,
    listed: Option<(NoteId, String, bool)>,
    pause: Option<Task<()>>,
    _events: Subscription,
}

type SavedDone = Option<(store::Saved, Arc<str>, bool)>;

/// Resolves a stale draft key via `Key::Saved(id)` (newest draft, else saved).
pub(super) fn open_latest(db: &Database<'_>, key: Key) -> store::Result<Opened> {
    match store::open(db, key) {
        Err(DbError::Conflict) => store::open(db, Key::Saved(note_of(key))),
        opened => opened,
    }
}

/// Pops the attached frame only when that job actually carried it.
pub(super) fn finish_frame(
    frames: &mut VecDeque<Frame>,
    attaching: Option<&str>,
    ok: bool,
) -> Option<String> {
    let sha = attaching?;
    if let Some(at) = frames.iter().position(|f| f.sha == sha) {
        frames.remove(at);
    }
    (!ok).then(|| sha.to_owned())
}

pub(super) fn note_of(key: Key) -> NoteId {
    match key {
        Key::Saved(id) | Key::Draft(id, _) => id,
    }
}

pub(super) fn step(at: usize, count: usize, back: bool) -> usize {
    if count <= 1 {
        0
    } else {
        (at % count + if back { count - 1 } else { 1 }) % count
    }
}

pub(super) fn neighbor(at: usize, left: usize) -> Option<usize> {
    (left > 0).then(|| at.min(left - 1))
}

pub(super) fn carry<T>(items: &mut Vec<T>, from: usize, to: usize) {
    if from != to && from < items.len() && to < items.len() {
        let item = items.remove(from);
        items.insert(to, item);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Leave {
    Remove,
    Save,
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
        self.tabs.iter().find(|t| t.id == id)
    }
    pub(super) fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }
    pub(super) fn title(&self, tab: &Tab) -> SharedString {
        self.named(&tab.reading.title)
    }
    pub(super) fn tab_pos(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }
    fn with_note(&self, note: NoteId) -> Option<u64> {
        self.tabs.iter().find(|t| t.note == note).map(|t| t.id)
    }

    pub(super) fn open(&mut self, key: Key, cx: &mut Context<Self>) {
        if let Some(id) = self.with_note(note_of(key)) {
            self.opening = None;
            return self.activate(id, cx);
        }
        self.opening = Some(self.run_db(
            cx,
            move |db| open_latest(db, key),
            |v, res, cx| match res {
                Ok(opened) => _ = v.open_tab(opened, true, cx),
                Err(_) => {
                    v.refresh_list(Duration::ZERO, cx);
                    v.warn_l(
                        "打不开这篇笔记，它可能已经改动或被移走。",
                        "This note could not be opened. It may have changed or moved.",
                        cx,
                    );
                }
            },
        ));
    }

    pub(super) fn create_note(
        &mut self,
        target: NoteTarget,
        start: String,
        for_insert: bool,
        cx: &mut Context<Self>,
    ) {
        self.run_db(
            cx,
            move |db| store::create(db, target.clone()),
            move |v, opened, cx| {
                if for_insert {
                    v.creating = false;
                }
                let Ok(mut opened) = opened else {
                    if for_insert {
                        v.insertions.retain(|i| i.tab.is_some());
                        v.pump(None, cx);
                    }
                    return v.warn_l(
                        "现在不能新建笔记，请稍后再试。",
                        "A note cannot be created now. Please try again later.",
                        cx,
                    );
                };
                let quoted = !start.is_empty();
                opened.text = start;
                let id = v.open_tab(opened, false, cx);
                if quoted {
                    v.want(id, Job::Keep, cx);
                }
                if for_insert {
                    v.pump(Some(id), cx);
                }
            },
        )
        .detach();
    }

    pub(super) fn open_tab(&mut self, opened: Opened, stored: bool, cx: &mut Context<Self>) -> u64 {
        let id = self.add(opened, stored, cx);
        self.activate(id, cx);
        id
    }

    pub(super) fn new_note(&mut self, cx: &mut Context<Self>) {
        self.create_note(NoteTarget::General, String::new(), false, cx);
    }

    pub(super) fn add(&mut self, opened: Opened, stored: bool, cx: &mut Context<Self>) -> u64 {
        if let Some(id) = self.with_note(opened.id) {
            return id;
        }
        let a = self.appearance;
        let editor = cx.new(|cx| {
            let mut e = Editor::new(note_style(a), labels(a), cx);
            e.set_limit(LIMIT);
            e.conceal(Rc::new(is_own), cx);
            e.set_text(&opened.text, cx);
            e
        });
        let fresh = editor.clone();
        self.later(cx, move |_, window, cx| {
            fresh.update(cx, |e, cx| {
                e.select(Selection::caret(e.text().len()), window, cx)
            });
        });
        self.next_tab += 1;
        let id = self.next_tab;
        let events = cx.subscribe(&editor, move |v, _, event, cx| match event {
            EditorEvent::Changed => v.changed(id, cx),
            EditorEvent::Link(target) => v.follow(target, cx),
            EditorEvent::Full => v.warn_l(
                "这篇笔记已经写满，刚才的内容没有加进去。请另建一篇接着写。",
                "This note is full, so the last change was not made. Please continue in a new note.",
                cx,
            ),
            EditorEvent::Submit { .. } | EditorEvent::Cancel => {}
        });
        let (rev, reading) = {
            let e = editor.read(cx);
            (e.revision(), Reading::of(e.text()))
        };
        let mut progress = Progress::opened(rev, stored, opened.saved);
        if !opened.text.is_empty() {
            progress.written();
        }
        let at = self
            .active
            .and_then(|id| self.tab_pos(id))
            .map_or(self.tabs.len(), |at| at + 1);
        self.tabs.insert(
            at,
            Tab {
                id,
                note: opened.id,
                target: opened.target,
                work: opened.work,
                progress,
                reading,
                reading_rev: rev,
                related_sent: None,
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

    fn clamp_outline_popup(&mut self, max_len: usize) {
        if let Some(super::popup::Popup::Outline { selected }) = &mut self.popup {
            if max_len == 0 {
                self.popup = None;
            } else {
                *selected = (*selected).min(max_len - 1);
            }
        }
    }

    fn changed(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_mut(id) else { return };
        tab.closing = false;
        let (marks_changed, outline_len) = {
            let editor = tab.editor.read(cx);
            let rev = editor.revision();
            tab.progress.edited(rev);
            if tab.reading_rev == rev {
                return;
            }
            let next = Reading::of(editor.text());
            let (changed, len) = (!tab.reading.same_marks(&next), next.outline.len());
            (tab.reading, tab.reading_rev) = (next, rev);
            (changed, len)
        };
        tab.pause = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            _ = this.update(cx, |v, cx| {
                v.want(id, Job::Keep, cx);
                if v.active == Some(id) {
                    v.refresh_related(cx);
                }
            });
        }));
        if self.active == Some(id) {
            self.clamp_outline_popup(outline_len);
            if marks_changed {
                self.bump_marks();
            }
            self.sync_page(cx);
        }
        cx.notify();
    }

    pub(super) fn focus_editor(&mut self, cx: &mut Context<Self>) {
        self.later(cx, |view, window, cx| {
            let focus = view
                .active()
                .map_or_else(|| view.focus.clone(), |t| t.editor.focus_handle(cx));
            window.focus(&focus, cx);
        });
    }

    pub(super) fn activate(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.closing = false;
        }
        self.select(id, cx);
        self.focus_editor(cx);
    }

    pub(super) fn select(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.active != Some(id) {
            self.clamp_outline_popup(0);
            if let Some(before) = self.active.replace(id) {
                self.want(before, Job::Keep, cx);
            }
            if let Some(tab) = self.tab_mut(id) {
                tab.related_sent = None;
            }
            self.bump_marks();
            self.related.clear();
            self.refresh_related(cx);
            self.sync_page(cx);
        }
        if let Some(at) = self.tab_pos(id) {
            self.strip.scroll_to_item(at);
        }
        cx.notify();
    }

    pub(super) fn step_tab(&mut self, back: bool, cx: &mut Context<Self>) {
        if self.tabs.len() > 1
            && let Some(at) = self.active.and_then(|id| self.tab_pos(id))
        {
            self.activate(self.tabs[step(at, self.tabs.len(), back)].id, cx);
        }
    }

    pub(super) fn move_tab(&mut self, id: u64, place: Option<u64>, cx: &mut Context<Self>) {
        let to = place.map_or(self.tabs.len().checked_sub(1), |p| self.tab_pos(p));
        if let Some((from, to)) = self.tab_pos(id).zip(to)
            && from != to
            && !self.tabs[from].closing
        {
            carry(&mut self.tabs, from, to);
            self.activate(id, cx);
        }
    }

    pub(super) fn close_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(id) {
            (tab.closing, tab.progress.failed) = (true, false);
            self.drive(id, cx);
        }
    }

    fn remove(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(at) = self.tab_pos(id) else { return };
        self.tabs.remove(at);
        if self.active == Some(id) {
            self.clamp_outline_popup(0);
            self.active = None;
            self.bump_marks();
            if let Some(next) = neighbor(at, self.tabs.len()) {
                self.select(self.tabs[next].id, cx);
            } else {
                self.refresh_related(cx);
                self.sync_page(cx);
            }
            self.focus_editor(cx);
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

    pub(super) fn drive(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_mut(id) else { return };
        if !tab.progress.idle() {
            return;
        }
        tab.frames
            .retain(|f| text::reference(tab.editor.read(cx).text(), &f.sha).is_some());
        let frame = tab.frames.front().cloned();
        let attaching = frame.as_ref().map(|f| f.sha.clone());
        let job = if frame.is_some() {
            tab.progress.start(Job::Keep);
            Job::Keep
        } else if let Some(job) = tab.progress.next() {
            job
        } else {
            return self.settled(id, cx);
        };
        let text: Arc<str> = tab.editor.read(cx).text().into();
        let copy = job == Job::Save && std::mem::take(&mut tab.copy);
        let work = tab.work.clone();
        self.run_db(
            cx,
            move |db| match (&frame, job) {
                (Some(f), _) => store::attach(db, &work, text.to_string(), &f.jpeg).map(|()| None),
                (None, Job::Keep) => store::checkpoint(db, &work, text.to_string()).map(|()| None),
                (None, Job::Save) => {
                    let save = if copy { store::save_copy } else { store::save };
                    save(db, &work, text.to_string()).map(|n| Some((n, text.clone(), copy)))
                }
            },
            move |v, done, cx| v.finished(id, job, attaching, done, cx),
        )
        .detach();
        cx.notify();
    }

    fn finished(
        &mut self,
        id: u64,
        job: Job,
        attaching: Option<String>,
        done: store::Result<SavedDone>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tab_mut(id) else { return };
        tab.progress.done(done.is_ok());
        match done {
            Ok(None) => {
                finish_frame(&mut tab.frames, attaching.as_deref(), true);
                if let Some(sha) = attaching.filter(|_| self.active == Some(id)) {
                    self.pictures.forget(&sha, cx);
                    self.sync_pictures(cx);
                }
            }
            Ok(Some((note, text, asked))) => {
                let moved = tab.note != note.id;
                (tab.note, tab.saved_text, tab.damaged) = (note.id, Some(text), false);
                if asked {
                    self.tell("已另存为副本。", "Saved as a copy.", cx);
                } else if note.copied || moved {
                    self.tell(
                        "这篇笔记在别处改动过，你写的内容已另存为一份副本。",
                        "This note was changed elsewhere, so your text was saved as a separate copy.",
                        cx,
                    );
                }
            }
            Err(error) => {
                if let Some(sha) = finish_frame(&mut tab.frames, attaching.as_deref(), false) {
                    tab.closing = false;
                    self.retract(id, sha, cx);
                } else if job == Job::Save && matches!(error, DbError::Corrupt) {
                    tab.damaged = true;
                    self.select(id, cx);
                } else {
                    let (zh, en) = save_failure(error);
                    self.warn_l(zh, en, cx);
                }
            }
        }
        if let Some(tab) = self.tab_mut(id) {
            let listed = (tab.note, tab.reading.title.clone(), tab.progress.dirty());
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
        self.later(cx, move |v, w, cx| {
            if let Some(tab) = v.tab(id) {
                tab.editor.clone().update(cx, |e, cx| {
                    if let Some(range) = text::reference(e.text(), &sha) {
                        e.replace(range, "", w, cx);
                    }
                });
            }
        });
        self.warn_l(
            "画面没能存下来，只留下了时间。",
            "The picture could not be stored. Only its time was kept.",
            cx,
        );
    }

    fn settled(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(id)
            && tab.closing
        {
            match leave(&tab.progress, tab.editor.read(cx).text().trim().is_empty()) {
                Leave::Remove => self.remove(id, cx),
                Leave::Save => self.want(id, Job::Save, cx),
                Leave::Stay => tab.closing = false,
            }
        }
        self.answer_flushes(cx);
    }

    pub fn flush(&mut self, cx: &mut Context<Self>) -> Task<bool> {
        self.tabs.iter_mut().for_each(|t| t.progress.failed = false);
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
        let exposed: Vec<_> = self
            .tabs
            .iter()
            .filter(|t| t.progress.settled() && t.progress.exposed() && !t.progress.failed)
            .map(|t| t.id)
            .collect();
        for id in exposed {
            self.want(id, Job::Keep, cx);
        }
        if self
            .tabs
            .iter()
            .all(|t| t.progress.settled() && t.frames.is_empty())
            && let Some(waiting) = self.waiting.verdict()
        {
            let stored = waiting && !self.tabs.iter().any(|t| t.progress.exposed());
            self.flushes.drain(..).for_each(|r| _ = r.send(stored));
        }
    }
}

fn save_failure(error: DbError) -> (&'static str, &'static str) {
    match error {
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
    }
}
