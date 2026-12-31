//! Times, pictures, captions and photo points handed over by the player.
use super::super::store;
use super::{
    NotesView, ask,
    follow::unlocated,
    tabs::Frame,
    text::{Piece, Reading},
};
use gpui::{Context, Window};
use iris_app::resume::MediaKey;
use iris_editor::Selection;
use iris_plugin_host::highlights::NoteTarget;
use std::sync::Arc;

pub(super) struct Insertion {
    /// The note that was open when the player answered.
    tab: Option<u64>,
    media: MediaKey,
    piece: Piece,
}

impl NotesView {
    pub(super) fn insert(&mut self, media: MediaKey, piece: Piece, cx: &mut Context<Self>) {
        self.insertions.push_back(Insertion {
            tab: self.active,
            media,
            piece,
        });
        self.pump(None, cx);
    }

    /// Learn how links name this file.
    pub(super) fn read_digest(&mut self, media: MediaKey, cx: &mut Context<Self>) {
        let profile = self.profile.clone();
        self.digest_task = Some(cx.spawn(async move |this, cx| {
            let digest = ask(&profile, cx, move |db| store::digest(db, media)).await;
            let _ = this.update(cx, |view, cx| {
                view.digest_task = None;
                match digest {
                    Ok(digest) => {
                        view.digests.insert(media, digest);
                    }
                    Err(error) => {
                        view.digests.remove(&media);
                        let before = view.insertions.len();
                        view.insertions.retain(|insertion| insertion.media != media);
                        if view.insertions.len() < before {
                            view.warn(unlocated(view.appearance.english(), error), cx);
                        }
                    }
                }
                view.pump(None, cx);
                cx.notify();
            });
        }));
    }

    /// Insert whatever is ready, in order, and fetch what the next one needs.
    /// `made` is the note that was just created for them.
    pub(super) fn pump(&mut self, made: Option<u64>, cx: &mut Context<Self>) {
        if let Some(id) = made {
            self.creating = false;
            for insertion in &mut self.insertions {
                insertion.tab.get_or_insert(id);
            }
        }
        while let Some(next) = self.insertions.front() {
            let media = next.media;
            if !self.digests.contains_key(&media) {
                if self.digest_task.is_none() {
                    self.read_digest(media, cx);
                }
                return;
            }
            if next.tab.is_none() {
                if !self.creating {
                    self.creating = true;
                    self.create(NoteTarget::Media(media), String::new(), cx);
                }
                return;
            }
            if let Some(insertion) = self.insertions.pop_front() {
                self.later(cx, move |view, window, cx| {
                    view.put(insertion, window, cx);
                });
            }
        }
    }

    /// The caret may have moved since; the note must still be the same one.
    fn put(&mut self, insertion: Insertion, window: &mut Window, cx: &mut Context<Self>) {
        let a = self.appearance;
        let Insertion { tab, media, piece } = insertion;
        let digest = self.digests.get(&media).cloned();
        let Some((tab, digest)) = tab.and_then(|id| self.tab_mut(id)).zip(digest) else {
            self.warn(
                a.label(
                    "原来那篇笔记已经关闭，没有插入。",
                    "That note was closed, so nothing was inserted.",
                ),
                cx,
            );
            return;
        };
        let editor = tab.editor.clone();
        let reading = Reading::of(editor.read(cx).text());
        let Some(text) = piece.text(media, &digest, &reading, a.english()) else {
            let message = a.label("这段内容插不进来。", "This could not be inserted.");
            self.warn(message, cx);
            return;
        };
        let fits = editor.update(cx, |editor, cx| {
            // Once, at one caret, and never in place of selected words.
            let caret = Selection::caret(editor.caret());
            editor.select(caret, window, cx);
            let before = editor.revision();
            editor.insert(&text, window, cx);
            editor.revision() != before
        });
        let id = tab.id;
        if let (true, Piece::Frame { jpeg, sha, .. }) = (fits, piece) {
            tab.progress.edited(editor.read(cx).revision());
            tab.frames.push_back(Frame {
                jpeg: Arc::new(jpeg),
                sha,
            });
            self.drive(id, cx);
        }
        if self.active == Some(id) {
            self.focus_editor(cx);
        }
    }
}
