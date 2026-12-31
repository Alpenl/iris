//! Text another part of Iris can no longer hold, taken in without a window.
use super::super::store::{self, Opened};
use super::{BUSY_PAUSE, NotesView, ask, tabs::LIMIT};
use gpui::Context;
use iris_data::db::{Database, DbError};
use iris_plugin_host::highlights::NoteTarget;

struct Entry {
    id: u64,
    text: String,
    /// The last try did not reach the profile. Another one follows.
    failed: bool,
}

/// Texts that are only in memory so far.
#[derive(Default)]
pub(super) struct Waiting {
    next: u64,
    entries: Vec<Entry>,
}

impl Waiting {
    pub fn push(&mut self, text: String) -> u64 {
        self.next += 1;
        self.entries.push(Entry {
            id: self.next,
            text,
            failed: false,
        });
        self.next
    }

    pub fn text(&self, id: u64) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.text.as_str())
    }

    /// Whether this is the first failure since the last flush.
    pub fn failed(&mut self, id: u64) -> bool {
        self.entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .is_some_and(|entry| !std::mem::replace(&mut entry.failed, true))
    }

    pub fn stored(&mut self, id: u64) {
        self.entries.retain(|entry| entry.id != id);
    }

    /// A flush judges by a try that ends after it was asked for.
    pub fn ask_again(&mut self) {
        for entry in &mut self.entries {
            entry.failed = false;
        }
    }

    /// `None` while a try is still open, then whether everything is stored.
    pub fn verdict(&self) -> Option<bool> {
        if self.entries.is_empty() {
            Some(true)
        } else {
            self.entries
                .iter()
                .all(|entry| entry.failed)
                .then_some(false)
        }
    }
}

/// Pieces the profile accepts. Joined together they are the text again.
pub(super) fn pieces(mut text: &str, limit: usize) -> Vec<&str> {
    let mut pieces = Vec::new();
    while text.len() > limit {
        let (piece, rest) = text.split_at(text.floor_char_boundary(limit));
        pieces.push(piece);
        text = rest;
    }
    if !text.is_empty() {
        pieces.push(text);
    }
    pieces
}

/// The draft and its checkpoint in one job, so no empty note is left over.
fn draft(db: &mut Database<'_>, text: &str) -> store::Result<Opened> {
    let mut opened = store::create(db, NoteTarget::General)?;
    store::checkpoint(db, &opened.work, text.to_owned())?;
    opened.text = text.to_owned();
    Ok(opened)
}

impl NotesView {
    /// Take in text that would otherwise be lost, word for word, as a new
    /// unsaved note. It neither takes the focus nor replaces the open note.
    /// Until the profile has it, `flush` answers `false`.
    pub fn keep(&mut self, text: String, cx: &mut Context<Self>) {
        for piece in pieces(&text, LIMIT) {
            let id = self.waiting.push(piece.to_owned());
            self.store_waiting(id, cx);
        }
    }

    fn store_waiting(&mut self, id: u64, cx: &mut Context<Self>) {
        let profile = self.profile.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let text = this.read_with(cx, |view, _| view.waiting.text(id).map(str::to_owned));
                let Ok(Some(text)) = text else { return };
                let opened = ask(&profile, cx, move |db| draft(db, &text)).await;
                let stored = opened.is_ok();
                let alive = this.update(cx, |view, cx| view.waited(id, opened, cx));
                if stored || alive.is_err() {
                    return;
                }
                cx.background_executor().timer(BUSY_PAUSE).await;
            }
        })
        .detach();
    }

    fn waited(&mut self, id: u64, opened: Result<Opened, DbError>, cx: &mut Context<Self>) {
        match opened {
            Ok(opened) => {
                self.waiting.stored(id);
                let tab = self.add(opened, true, cx);
                if self.active.is_none() {
                    self.select(tab, cx);
                }
                self.refresh_list(std::time::Duration::ZERO, cx);
            }
            Err(_) => {
                if self.waiting.failed(id) {
                    self.warn(
                        self.appearance.label(
                            "有一段文字还没存进笔记，正在重试。请先不要退出。",
                            "Some text is not in your notes yet. Iris is trying again. Please do not quit.",
                        ),
                        cx,
                    );
                }
            }
        }
        self.answer_flushes(cx);
        cx.notify();
    }
}
