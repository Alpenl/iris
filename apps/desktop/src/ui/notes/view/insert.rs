//! Times, pictures, captions and photo points handed over by the player.
use super::super::store;
use super::{NotesView, follow::unlocated, tabs::Frame, text::Piece};
use gpui::{Context, Window};
use iris_app::resume::MediaKey;
use iris_editor::Selection;
use std::sync::Arc;

pub(super) struct Insertion {
    pub(super) tab: Option<u64>,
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

    pub(super) fn read_digest(&mut self, media: MediaKey, cx: &mut Context<Self>) {
        let task = self.run_db(
            cx,
            move |db| store::digest(db, media),
            move |view, digest, cx| {
                if view.digest_task.as_ref().is_some_and(|(k, _)| *k == media) {
                    view.digest_task = None;
                }
                match digest {
                    Ok(digest) => {
                        view.digests.insert(media, digest);
                        view.bump_marks();
                    }
                    Err(error) => {
                        if view.digests.remove(&media).is_some() {
                            view.bump_marks();
                        }
                        let before = view.insertions.len();
                        view.insertions.retain(|i| i.media != media);
                        if view.insertions.len() < before {
                            view.warn(unlocated(view.appearance.english(), error), cx);
                        }
                    }
                }
                view.pump(None, cx);
                cx.notify();
            },
        );
        self.digest_task = Some((media, task));
    }

    pub(super) fn pump(&mut self, made: Option<u64>, cx: &mut Context<Self>) {
        if let Some(id) = made {
            self.creating = false;
            self.insertions
                .iter_mut()
                .for_each(|i| _ = i.tab.get_or_insert(id));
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
                    self.begin_note(media, true, cx);
                }
                return;
            }
            if let Some(insertion) = self.insertions.pop_front() {
                self.later(cx, move |v, w, cx| v.put(insertion, w, cx));
            }
        }
    }

    fn put(
        &mut self,
        Insertion { tab, media, piece }: Insertion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let english = self.appearance.english();
        let Some(digest) = self.digests.get(&media).cloned() else {
            return self.warn(unlocated(english, iris_data::db::DbError::Stale), cx);
        };
        let Some(tab) = tab.and_then(|id| self.tab_mut(id)) else {
            return self.warn_l(
                "原来那篇笔记已经关闭，没有插入。",
                "That note was closed, so nothing was inserted.",
                cx,
            );
        };
        tab.closing = false;
        let pts = Some(tab.reading.point_count(&digest));
        let editor = tab.editor.clone();
        if editor.read(cx).is_composing() {
            return self.warn_l(
                "请先完成输入，再插入这段内容。",
                "Finish composing text before inserting this item.",
                cx,
            );
        }
        let Some(text) =
            piece.text_with_points(media, &digest, pts, editor.read(cx).text(), english)
        else {
            return self.warn_l("这段内容插不进来。", "This could not be inserted.", cx);
        };
        let fits = editor.update(cx, |e, cx| {
            e.select(Selection::caret(e.caret()), window, cx);
            let before = e.revision();
            e.insert(&text, window, cx);
            e.revision() != before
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
