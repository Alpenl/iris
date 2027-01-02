//! Times, pictures, captions and photo points handed over by the player.
use super::super::store;
use super::{
    NotesView,
    follow::unlocated,
    tabs::Frame,
    text::{Piece, Reading},
};
use gpui::Context;
use iris_app::resume::MediaKey;
use iris_editor::Selection;
use std::sync::Arc;

pub(super) struct Insertion {
    pub(super) tab: Option<u64>,
    media: MediaKey,
    title: String,
    piece: Piece,
}

impl NotesView {
    pub(super) fn insert(&mut self, media: MediaKey, piece: Piece, cx: &mut Context<Self>) {
        let title = self.media_heading(media);
        self.insertions.push_back(Insertion {
            tab: self.active,
            media,
            title,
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
                            view.mark_flush_failed();
                            view.warn(unlocated(view.appearance.english(), error), cx);
                        }
                    }
                }
                view.pump(None, cx);
                view.answer_flushes(cx);
                cx.notify();
            },
        );
        self.digest_task = Some((media, task));
    }

    pub(super) fn pump(&mut self, made: Option<u64>, cx: &mut Context<Self>) {
        if let Some(id) = made {
            self.creating_for_insert = false;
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
                if !self.creating_for_insert {
                    self.creating_for_insert = true;
                    let title = (!next.title.is_empty()).then(|| next.title.clone());
                    self.begin_note(media, title, true, cx);
                }
                return;
            }
            if let Some(insertion) = self.insertions.pop_front() {
                self.put(insertion, cx);
            }
        }
        self.answer_flushes(cx);
    }

    fn put(
        &mut self,
        Insertion {
            tab, media, piece, ..
        }: Insertion,
        cx: &mut Context<Self>,
    ) {
        let english = self.appearance.english();
        let Some(digest) = self.digests.get(&media).cloned() else {
            self.mark_flush_failed();
            return self.warn(unlocated(english, iris_data::db::DbError::Stale), cx);
        };
        let Some((id, pts, editor)) = tab.and_then(|id| self.tab_mut(id)).map(|tab| {
            tab.closing = false;
            (
                tab.id,
                Some(tab.reading.point_count(&digest)),
                tab.editor.clone(),
            )
        }) else {
            self.mark_flush_failed();
            return self.warn_l(
                "原来那篇笔记已经关闭，没有插入。",
                "That note was closed, so nothing was inserted.",
                cx,
            );
        };
        if editor.read(cx).is_composing() {
            self.mark_flush_failed();
            return self.warn_l(
                "请先完成输入，再插入这段内容。",
                "Finish composing text before inserting this item.",
                cx,
            );
        }
        let Some(text) =
            piece.text_with_points(media, &digest, pts, editor.read(cx).text(), english)
        else {
            self.mark_flush_failed();
            return self.warn_l("这段内容插不进来。", "This could not be inserted.", cx);
        };
        let inserted = editor.update(cx, |e, cx| {
            e.select(Selection::caret(e.caret()), cx);
            let start = e.caret();
            let before = e.revision();
            e.insert(&text, cx);
            (e.revision() != before).then(|| start..e.caret())
        });
        let Some(inserted) = inserted else {
            self.mark_flush_failed();
            return;
        };
        let (rev, committed) = {
            let e = editor.read(cx);
            (e.revision(), e.committed_text().into_owned())
        };
        let (edited, has_frame) = if let Some(tab) = self.tab_mut(id) {
            tab.reverting = None;
            let edited = tab.progress.edited(rev);
            tab.reading = Reading::of(&committed);
            let has_frame = if let Piece::Frame { jpeg, sha, .. } = piece {
                tab.frames.push_back(Frame {
                    jpeg: Arc::new(jpeg),
                    sha,
                    revision: rev,
                    inserted,
                });
                true
            } else {
                false
            };
            (edited, has_frame)
        } else {
            (false, false)
        };
        if edited {
            self.bump_content();
        }
        if has_frame {
            self.drive(id, cx);
        }
        if self.active == Some(id) {
            self.bump_marks();
            self.sync_page(cx);
            self.focus_editor(cx);
        }
    }
}
