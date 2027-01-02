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
use gpui::{Context, Entity, Subscription, Task, prelude::*};
use iris_data::db::DbError;
use iris_editor::{Editor, EditorEvent, Selection};
use iris_plugin_host::highlights::NoteTarget;
use std::{collections::VecDeque, ops::Range, rc::Rc, sync::Arc, time::Duration};

pub(super) const LIMIT: usize = 256 * 1024;
const PAUSE: Duration = Duration::from_millis(800);

pub(super) struct FlushWaiter {
    reply: oneshot::Sender<bool>,
    failed: bool,
}

impl FlushWaiter {
    pub(super) fn channel() -> (Self, oneshot::Receiver<bool>) {
        let (reply, answer) = oneshot::channel();
        (
            Self {
                reply,
                failed: false,
            },
            answer,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FlushState {
    pub pending_insertions: usize,
    pub pending_creates: usize,
    pub tabs_settled: bool,
    pub any_exposed: bool,
    pub waiting: Option<bool>,
}

impl FlushState {
    /// `None` while any received capture, note creation, insertion, attachment,
    /// checkpoint/save job, or kept-text write is still in progress.
    /// Otherwise `Some(stored)` indicating whether all work reached storage.
    pub fn verdict(self, failed: bool) -> Option<bool> {
        if self.pending_insertions > 0 || self.pending_creates > 0 || !self.tabs_settled {
            return None;
        }
        let waiting = self.waiting?;
        Some(waiting && !failed && !self.any_exposed)
    }

    pub(super) fn answer(self, flushes: &mut Vec<FlushWaiter>) {
        if self.verdict(false).is_some() {
            for waiter in flushes.drain(..) {
                let stored = self.verdict(waiter.failed).unwrap_or(false);
                _ = waiter.reply.send(stored);
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Frame {
    pub jpeg: Arc<Vec<u8>>,
    pub sha: String,
    pub revision: u64,
    pub inserted: Range<usize>,
}

impl Frame {
    /// A digest identifies the file, not one occurrence in the editor. Only
    /// the exact fragment we inserted is ours to remove, never a later edit.
    pub(super) fn retraction(
        &self,
        doc: &str,
        revision: u64,
        composing: bool,
    ) -> Option<Range<usize>> {
        if composing || revision != self.revision {
            return None;
        }
        let fragment = doc.get(self.inserted.clone())?;
        let range = text::reference(fragment, &self.sha)?;
        Some(self.inserted.start + range.start..self.inserted.start + range.end)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SaveMode {
    #[default]
    Normal,
    Copy,
    CopyAndRetire,
}

pub(super) struct Tab {
    pub id: u64,
    pub key: Key,
    pub target: NoteTarget,
    pub work: Work,
    pub editor: Entity<Editor>,
    pub progress: Progress,
    pub reading: Reading,
    pub saved_text: Option<Arc<str>>,
    /// Only the tab owns the live export selection. The worker holds a weak reference.
    pub exporting: Option<Arc<()>>,
    pub frames: VecDeque<Frame>,
    pub closing: bool,
    pub damaged: bool,
    save_mode: SaveMode,
    listed: Option<(Key, String, bool)>,
    pub pause: Option<Task<()>>,
    pub reverting: Option<Task<()>>,
    _events: Subscription,
}

pub(super) fn revert_may_apply(
    idle: bool,
    closing: bool,
    damaged: bool,
    current_rev: u64,
    expected_rev: u64,
) -> bool {
    idle && !closing && !damaged && current_rev == expected_rev
}

enum SavedDone {
    Kept(Key),
    Saved(store::Saved, Arc<str>, SaveMode),
}

type JobOutcome = std::result::Result<SavedDone, store::SaveError>;

/// Pops the attached frame only when that job actually carried it.
pub(super) fn finish_frame(
    frames: &mut VecDeque<Frame>,
    attaching: Option<&str>,
    ok: bool,
    flushes: &mut [FlushWaiter],
) -> Option<Frame> {
    let sha = attaching?;
    let frame = frames
        .iter()
        .position(|f| f.sha == sha)
        .and_then(|at| frames.remove(at));
    if ok {
        return None;
    }
    // A successful checkpoint of the remaining text cannot recover the picture.
    fail_flushes(flushes);
    frame
}

fn fail_flushes(flushes: &mut [FlushWaiter]) {
    for waiter in flushes {
        waiter.failed = true;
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

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Leave {
    Remove,
    Save,
    Stay,
}

pub(super) fn leave(progress: &Progress, blank: bool) -> Leave {
    if !progress.dirty() || (blank && progress.unrecorded()) {
        Leave::Remove
    } else if progress.failed() {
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

    pub(super) fn tab_pos(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn with_note(&self, key: Key) -> Option<u64> {
        self.tabs
            .iter()
            .find(|t| t.key == key.latest())
            .map(|t| t.id)
    }

    pub(super) fn open(&mut self, key: Key, cx: &mut Context<Self>) {
        if let Some(id) = self.with_note(key) {
            self.opening = None;
            return self.activate(id, cx);
        }
        self.opening = Some(self.run_db(
            cx,
            move |db| store::open(db, key.latest()),
            |v, opened, cx| match opened {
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
        self.creating_notes += 1;
        if !start.is_empty() || for_insert {
            self.bump_content();
        }
        self.run_db(
            cx,
            move |db| store::create(db, target.clone()),
            move |v, opened, cx| {
                v.creating_notes = v.creating_notes.saturating_sub(1);
                if for_insert {
                    v.creating_for_insert = false;
                }
                match opened {
                    Ok(mut opened) => {
                        let quoted = !start.is_empty();
                        opened.text = start;
                        let id = v.open_tab(opened, false, cx);
                        if for_insert {
                            v.pump(Some(id), cx);
                        }
                        if quoted {
                            v.want(id, Job::Keep, cx);
                        }
                    }
                    Err(_) => {
                        if !start.is_empty() || for_insert {
                            v.mark_flush_failed();
                        }
                        if for_insert {
                            v.insertions.retain(|i| i.tab.is_some());
                            v.pump(None, cx);
                        }
                        v.warn_l(
                            "现在不能新建笔记，请稍后再试。",
                            "A note cannot be created now. Please try again later.",
                            cx,
                        );
                    }
                }
                v.answer_flushes(cx);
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
        if let Some(id) = self.with_note(opened.key) {
            return id;
        }
        let (a, docked) = (self.appearance, self.docked);
        let editor = cx.new(|cx| {
            let mut e = Editor::new(note_style(a, docked), labels(a), cx);
            e.set_limit(LIMIT);
            e.conceal(Rc::new(is_own), cx);
            e.set_text(&opened.text, cx);
            e.select(Selection::caret(e.text().len()), cx);
            e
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
        let at = self
            .active
            .and_then(|id| self.tab_pos(id))
            .map_or(self.tabs.len(), |at| at + 1);
        let mut progress = Progress::opened(editor.read(cx).revision(), stored, opened.key.saved());
        if !opened.text.is_empty() {
            progress.written();
        }
        self.tabs.insert(
            at,
            Tab {
                id,
                key: opened.key,
                target: opened.target,
                work: opened.work,
                progress,
                reading: Reading::of(editor.read(cx).text()),
                saved_text: opened.key.saved().then(|| opened.text.into()),
                exporting: None,
                editor,
                frames: VecDeque::new(),
                closing: false,
                damaged: false,
                save_mode: SaveMode::Normal,
                listed: None,
                pause: None,
                reverting: None,
                _events: events,
            },
        );
        self.bump_content();
        cx.notify();
        id
    }

    fn changed(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_mut(id) else { return };
        tab.exporting = None;
        tab.reverting = None;
        tab.closing = false;
        let editor = tab.editor.read(cx);
        let edited = tab.progress.edited(editor.revision());
        tab.reading = Reading::of(&editor.committed_text());
        tab.pause = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            _ = this.update(cx, |v, cx| {
                v.want(id, Job::Keep, cx);
                if v.active == Some(id) {
                    v.refresh_related(cx);
                }
            });
        }));
        if edited {
            self.bump_content();
        }
        if self.active == Some(id) {
            self.bump_marks();
            self.sync_page(cx);
        }
        cx.notify();
    }

    pub(super) fn focus_editor(&mut self, cx: &mut Context<Self>) {
        self.request_focus(cx);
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
            self.opening = None;
            if let Some(before) = self.active.replace(id) {
                if let Some(tab) = self.tab_mut(before) {
                    tab.exporting = None;
                }
                self.want(before, Job::Keep, cx);
            }
            self.bump_marks();
            self.related.clear();
            self.refresh_related(cx);
            self.sync_page(cx);
        }
        self.browsing = false;
        cx.notify();
    }

    pub(super) fn step_tab(&mut self, back: bool, cx: &mut Context<Self>) {
        if let Some(at) = self.active.and_then(|id| self.tab_pos(id)) {
            self.activate(self.tabs[step(at, self.tabs.len(), back)].id, cx);
        }
    }

    pub(super) fn close_tab(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.exporting = None;
            tab.reverting = None;
            tab.closing = true;
            tab.progress.clear_failure();
            self.drive(id, cx);
        }
    }

    fn remove(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(at) = self.tab_pos(id) else { return };
        self.tabs.remove(at);
        self.bump_content();
        if self.active == Some(id) {
            self.opening = None;
            self.active = None;
            self.bump_marks();
            match neighbor(at, self.tabs.len()) {
                Some(next) => {
                    let next = self.tabs[next].id;
                    self.select(next, cx);
                    self.focus_editor(cx);
                }
                None => {
                    self.refresh_related(cx);
                    self.sync_page(cx);
                    self.focus_editor(cx);
                }
            }
        }
        self.refresh_list(Duration::ZERO, cx);
        self.refresh_mentions(false, cx);
        cx.notify();
    }

    pub(super) fn want(&mut self, id: u64, job: Job, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(id) {
            if job == Job::Save {
                tab.reverting = None;
            }
            tab.progress.want(job);
            self.drive(id, cx);
        }
    }

    pub(super) fn drive(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_mut(id) else { return };
        if !tab.progress.idle() || tab.reverting.is_some() {
            return;
        }
        let committed = tab.editor.read(cx).committed_text();
        tab.frames
            .retain(|f| text::reference(&committed, &f.sha).is_some());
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
        let text: Arc<str> = committed.into();
        let save_mode = if job == Job::Save {
            std::mem::take(&mut tab.save_mode)
        } else {
            SaveMode::Normal
        };
        let work = tab.work.clone();
        self.run_db(
            cx,
            move |db| -> store::Result<JobOutcome> {
                let outcome = match (&frame, job) {
                    (Some(f), _) => store::attach(db, &work, text.to_string(), &f.jpeg)
                        .map(SavedDone::Kept)
                        .map_err(|error| store::SaveError { error, kept: None }),
                    (None, Job::Keep) => store::checkpoint(db, &work, text.to_string())
                        .map(SavedDone::Kept)
                        .map_err(|error| store::SaveError { error, kept: None }),
                    (None, Job::Save) => {
                        let save = match save_mode {
                            SaveMode::Normal => store::save,
                            SaveMode::Copy => store::save_copy,
                            SaveMode::CopyAndRetire => store::save_copy_and_retire,
                        };
                        save(db, &work, text.to_string())
                            .map(|n| SavedDone::Saved(n, text.clone(), save_mode))
                    }
                };
                match outcome {
                    Err(store::SaveError {
                        error: DbError::Busy,
                        kept: None,
                    }) => Err(DbError::Busy),
                    other => Ok(other),
                }
            },
            move |v, done, cx| {
                let outcome = match done {
                    Ok(outcome) => outcome,
                    Err(error) => Err(store::SaveError { error, kept: None }),
                };
                v.finished(id, job, attaching, outcome, cx);
            },
        )
        .detach();
        cx.notify();
    }

    fn finished(
        &mut self,
        id: u64,
        job: Job,
        attaching: Option<String>,
        done: JobOutcome,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.tab_pos(id) else { return };
        let tab = &mut self.tabs[at];
        let failed_frame = finish_frame(
            &mut tab.frames,
            attaching.as_deref(),
            done.is_ok(),
            &mut self.flushes,
        );
        match &done {
            Ok(_) => tab.progress.done(true),
            Err(store::SaveError { kept: Some(_), .. }) => tab.progress.done_with_checkpoint(),
            Err(_) => tab.progress.done(false),
        }
        match done {
            Ok(SavedDone::Kept(key)) => {
                tab.key = key;
                if let Some(sha) = attaching.filter(|_| self.active == Some(id)) {
                    self.pictures.forget(&sha, cx);
                    self.sync_pictures(cx);
                }
            }
            Ok(SavedDone::Saved(note, text, mode)) => {
                let moved = tab.key.id() != note.id;
                (tab.key, tab.saved_text, tab.damaged) = (Key::Saved(note.id), Some(text), false);
                match mode {
                    SaveMode::CopyAndRetire if note.retired => self.tell(
                        "已另存为副本并移除损坏记录。",
                        "Saved as a copy and retired the damaged record.",
                        cx,
                    ),
                    SaveMode::CopyAndRetire => self.tell(
                        "已另存为副本，损坏记录未移除。",
                        "Saved as a copy; the damaged record was left in place.",
                        cx,
                    ),
                    SaveMode::Copy => self.tell("已另存为副本。", "Saved as a copy.", cx),
                    SaveMode::Normal if note.copied || moved => self.tell(
                        "这篇笔记在别处改动过，你写的内容已另存为一份副本。",
                        "This note was changed elsewhere, so your text was saved as a separate copy.",
                        cx,
                    ),
                    SaveMode::Normal => {}
                }
            }
            Err(store::SaveError { error, kept }) => {
                if let Some(kept_key) = kept {
                    tab.key = kept_key;
                }
                if let Some(frame) = failed_frame {
                    tab.closing = false;
                    self.retract(id, &frame, cx);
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
            let listed = (tab.key, tab.reading.title.clone(), tab.progress.dirty());
            if tab.listed.as_ref() != Some(&listed) {
                tab.listed = Some(listed);
                self.refresh_list(Duration::ZERO, cx);
                self.refresh_mentions(false, cx);
            }
        }
        self.drive(id, cx);
        cx.notify();
    }

    pub(super) fn save_copy(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.save_mode = SaveMode::Copy;
            self.want(id, Job::Save, cx);
        }
    }

    pub(super) fn save_copy_and_retire(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_mut(id) {
            tab.save_mode = SaveMode::CopyAndRetire;
            self.want(id, Job::Save, cx);
        }
    }

    fn retract(&mut self, id: u64, frame: &Frame, cx: &mut Context<Self>) {
        let Some(editor) = self.tab(id).map(|tab| tab.editor.clone()) else {
            return;
        };
        let changed = editor.update(cx, |e, cx| {
            if let Some(range) = frame.retraction(e.text(), e.revision(), e.is_composing()) {
                let before = e.revision();
                e.replace(range, "", cx);
                e.revision() != before
            } else {
                false
            }
        });
        if !changed {
            return self.warn_l(
                "画面没能存下来，已保留笔记原文。请检查图片链接。",
                "The picture could not be stored. Your text was kept. Check the image link.",
                cx,
            );
        }
        let (rev, committed) = {
            let e = editor.read(cx);
            (e.revision(), e.committed_text().into_owned())
        };
        let edited = if let Some(tab) = self.tab_mut(id) {
            let edited = tab.progress.edited(rev);
            tab.reading = Reading::of(&committed);
            // Immediately queue a checkpoint for the retracted text so
            // `drive()` scrubs any previously stored broken link now.
            tab.progress.want(Job::Keep);
            edited
        } else {
            false
        };
        if edited {
            self.bump_content();
        }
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
            match leave(
                &tab.progress,
                tab.editor.read(cx).committed_text().trim().is_empty(),
            ) {
                Leave::Remove => self.remove(id, cx),
                Leave::Save => self.want(id, Job::Save, cx),
                Leave::Stay => tab.closing = false,
            }
        }
        self.answer_flushes(cx);
    }

    pub(super) fn mark_flush_failed(&mut self) {
        fail_flushes(&mut self.flushes);
    }

    pub(super) fn flush_state(&self) -> FlushState {
        FlushState {
            pending_insertions: self.insertions.len(),
            pending_creates: self.creating_notes,
            tabs_settled: self
                .tabs
                .iter()
                .all(|t| t.progress.settled() && t.frames.is_empty() && t.reverting.is_none()),
            any_exposed: self.tabs.iter().any(|t| t.progress.exposed()),
            waiting: self.waiting.verdict(),
        }
    }

    pub fn flush(&mut self, cx: &mut Context<Self>) -> Task<bool> {
        for tab in &mut self.tabs {
            tab.exporting = None;
            tab.progress.clear_failure();
        }
        self.waiting.ask_again();
        let (waiter, answer) = FlushWaiter::channel();
        self.flushes.push(waiter);
        self.answer_flushes(cx);
        cx.spawn(async move |_, _| answer.await.unwrap_or(false))
    }

    pub(super) fn answer_flushes(&mut self, cx: &mut Context<Self>) {
        self.flushes.retain(|w| !w.reply.is_canceled());
        if self.flushes.is_empty() {
            return;
        }
        let exposed: Vec<_> = self
            .tabs
            .iter()
            .filter(|t| t.progress.needs_keep())
            .map(|t| t.id)
            .collect();
        exposed
            .into_iter()
            .for_each(|id| self.want(id, Job::Keep, cx));
        self.flush_state().answer(&mut self.flushes);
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
