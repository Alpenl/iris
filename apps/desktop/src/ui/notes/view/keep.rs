//! Text another part of Iris can no longer hold, taken in without a window.
use super::super::store::{self, Opened};
use super::{BUSY_PAUSE, NotesView, ask, tabs::LIMIT};
use gpui::Context;
use iris_data::db::DbError;
use iris_plugin_host::highlights::NoteTarget;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Waiting {
    next: u64,
    entries: HashMap<u64, (String, bool)>,
}

impl Waiting {
    pub fn push(&mut self, text: String) -> u64 {
        self.next += 1;
        self.entries.insert(self.next, (text, false));
        self.next
    }

    pub fn text(&self, id: u64) -> Option<&str> {
        self.entries.get(&id).map(|e| e.0.as_str())
    }

    pub fn failed(&mut self, id: u64) -> bool {
        self.entries
            .get_mut(&id)
            .is_some_and(|e| !std::mem::replace(&mut e.1, true))
    }

    pub fn stored(&mut self, id: u64) {
        self.entries.remove(&id);
    }

    pub fn ask_again(&mut self) {
        self.entries.values_mut().for_each(|e| e.1 = false);
    }

    pub fn verdict(&self) -> Option<bool> {
        if self.entries.is_empty() {
            Some(true)
        } else {
            self.entries.values().all(|e| e.1).then_some(false)
        }
    }
}

use unicode_segmentation::UnicodeSegmentation;

pub(super) fn pieces(mut text: &str, limit: usize) -> Vec<&str> {
    let mut pieces = Vec::new();
    while text.len() > limit {
        let mut cut = 0;
        for (i, g) in text.grapheme_indices(true) {
            if i + g.len() > limit {
                break;
            }
            cut = i + g.len();
        }
        if cut == 0 {
            cut = text
                .floor_char_boundary(limit)
                .max(text.chars().next().map_or(text.len(), char::len_utf8));
        }
        let (piece, rest) = text.split_at(cut);
        pieces.push(piece);
        text = rest;
    }
    if !text.is_empty() {
        pieces.push(text);
    }
    pieces
}

impl NotesView {
    pub fn keep(&mut self, text: String, cx: &mut Context<Self>) {
        let mut pushed = false;
        for piece in pieces(&text, LIMIT) {
            let id = self.waiting.push(piece.to_owned());
            self.store_waiting(id, cx);
            pushed = true;
        }
        if pushed {
            self.bump_content();
        }
    }

    fn store_waiting(&mut self, id: u64, cx: &mut Context<Self>) {
        let profile = self.profile.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some(text)) =
                    this.read_with(cx, |v, _| v.waiting.text(id).map(str::to_owned))
                else {
                    return;
                };
                let opened = ask(&profile, cx, move |db| {
                    let mut opened = store::create(db, NoteTarget::General)?;
                    opened.key = store::checkpoint(db, &opened.work, text.clone())?;
                    opened.text = text.clone();
                    Ok(opened)
                })
                .await;
                let stored = opened.is_ok();
                let alive = this.update(cx, |v, cx| v.waited(id, opened, cx));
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
            Err(_) if self.waiting.failed(id) => self.warn_l(
                "有一段文字还没存进笔记，正在重试。请先不要退出。",
                "Some text is not in your notes yet. Iris is trying again. Please do not quit.",
                cx,
            ),
            Err(_) => {}
        }
        self.answer_flushes(cx);
        cx.notify();
    }
}
