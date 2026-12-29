//! Ordinary per-photo marks are profile data. Opening a comparison, advancing
//! the album and copying selected files still belong to the culling flow.
mod panel;
#[cfg(test)]
mod tests;
mod work;

use super::{
    CancelToken, Command, Context, DbError, Desktop, Subscription, Target, Window, foreground,
};
use crate::{platform::photo_actions::Photo, ui::kit::Appearance};
use iris_app::resume::ColorLabel;
use iris_data::annotations::MarkSnapshot;
use panel::Editor;
use work::Book;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    Read,
    Rate(u8),
    Color(Option<ColorLabel>),
    Reject,
    Undo,
    Redo,
}

impl Edit {
    fn command(command: Command) -> Option<Self> {
        use Command::*;
        Some(match command {
            ClearPhotoRating => Self::Rate(0),
            RatePhoto1 => Self::Rate(1),
            RatePhoto2 => Self::Rate(2),
            RatePhoto3 => Self::Rate(3),
            RatePhoto4 => Self::Rate(4),
            RatePhoto5 => Self::Rate(5),
            PhotoReject => Self::Reject,
            PhotoUndo => Self::Undo,
            PhotoRedo => Self::Redo,
            _ => return None,
        })
    }
}

#[derive(Default)]
pub(super) struct State {
    book: Option<Book>,
    editor: Option<Editor>,
    pending: Option<CancelToken>,
    watch: Option<[Subscription; 2]>,
}

impl Drop for State {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl State {
    pub fn is_open(&self) -> bool {
        self.editor.is_some()
    }

    fn cancel(&mut self) {
        if let Some(token) = self.pending.take() {
            token.cancel();
        }
    }

    fn owns(&self, token: &CancelToken) -> bool {
        !token.is_cancelled() && self.pending.as_ref().is_some_and(|p| p.same_token(token))
    }

    pub fn pause(&mut self, window: &mut Window, cx: &mut Context<Desktop>) -> bool {
        self.cancel();
        if let Some(editor) = &mut self.editor {
            editor.interrupt(window, cx);
            true
        } else {
            self.watch = None;
            false
        }
    }
}

impl Desktop {
    fn mark_target(&self) -> Option<(Target, &Photo)> {
        let target = self.current_progress()?;
        if self.source_playback.is_some()
            || self.reference_mode().preview()
            || self.player.state().animated_image
            || self.player.state().animation_failed
            || self.command_owner() != Some(target.load)
        {
            return None;
        }
        Some((target, self.current_photo()?))
    }

    pub(super) fn photo_marks_current(&self) -> bool {
        self.mark_target().is_some_and(|(target, photo)| {
            self.study
                .marks
                .book
                .as_ref()
                .is_some_and(|book| book.matches(target, photo))
        })
    }

    pub(in crate::ui) fn photo_marks_available(&self) -> bool {
        self.study.marks.pending.is_none() && self.mark_target().is_some()
    }

    pub(in crate::ui) fn photo_mark_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(edit) = Edit::command(command) else {
            return false;
        };
        self.start_marks(edit, window, cx)
    }

    pub(in crate::ui) fn begin_photo_marks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.start_marks(Edit::Read, window, cx) {
            self.message = Some(self.appearance.label(
                "请先打开资料库中已载入的静态照片。",
                "Open a still photo from your library first.",
            ));
            cx.notify();
        }
    }

    fn start_marks(&mut self, edit: Edit, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.modal_open()
            || self.choosing
            || !foreground(window)
            || self.gallery.focused(window)
            || self.study.marks.pending.is_some()
        {
            return false;
        }
        let Some((target, photo)) = self.mark_target() else {
            return false;
        };
        if !self.photo_marks_current() {
            self.study.marks.book = Some(Book::new(target, photo.clone()));
        }
        if edit == Edit::Read {
            self.cancel_speed(cx);
            self.cancel_preview(cx);
            self.shortcut_keys.clear();
            self.study.marks.editor = Some(Editor::new(self, window, cx));
        }
        self.study.marks.watch = Some(Self::watch_study_window(window, cx));
        self.submit_marks(edit, window, cx);
        true
    }

    fn submit_marks(&mut self, edit: Edit, window: &mut Window, cx: &mut Context<Self>) {
        if !foreground(window) || !self.photo_marks_current() || self.study.marks.pending.is_some()
        {
            return;
        }
        let Some(profile) = self.profile.clone() else {
            return;
        };
        let state = &mut self.study.marks;
        let Some(book) = state.book.clone() else {
            return;
        };
        let seen = state.editor.as_ref().and_then(|editor| editor.seen);
        if let Some(editor) = &mut state.editor {
            if seen.is_none() && edit != Edit::Read {
                return;
            }
            editor.wait(window, cx);
        }
        let token = CancelToken::new();
        state.pending = Some(token.clone());
        let session = profile.session_id();
        let job = cx
            .background_executor()
            .spawn(book.run(profile, token.clone(), seen, edit));
        cx.spawn_in(window, async move |weak, cx| {
            let result = job.await;
            // A committed change remains visible to other windows even if
            // this editor closed while waiting for the profile writer.
            if edit != Edit::Read
                && let Ok(saved) = &result
            {
                gpui::AsyncApp::update(cx, |cx| {
                    Desktop::gallery_marks_changed(cx, session, saved.media());
                });
            }
            let _ = weak.update_in(cx, |view, window, cx| {
                if !view.study.marks.owns(&token) {
                    return;
                }
                if !view.photo_marks_current() {
                    let visible = view.study.marks.is_open();
                    view.study.marks = State::default();
                    if visible {
                        window.focus(&view.focus, cx);
                    }
                    cx.notify();
                    return;
                }
                if !foreground(window) {
                    view.study.marks.pause(window, cx);
                    return;
                }
                let state = &mut view.study.marks;
                state.pending = None;
                let message = report(view.appearance, edit, &result);
                if let Some(editor) = &mut state.editor {
                    editor.finish(edit, result.ok(), message, window, cx);
                } else {
                    state.watch = None;
                    view.message = Some(message);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

fn report(a: Appearance, edit: Edit, result: &Result<MarkSnapshot, DbError>) -> &'static str {
    match result {
        Ok(_) if edit == Edit::Read => a.label(
            "标记只保存在本机资料中。",
            "Marks are stored in the local profile.",
        ),
        Ok(_) if edit == Edit::Rate(0) => a.label(
            "已清除评分，色标不变。",
            "Rating cleared. Color label kept.",
        ),
        Ok(mark) if edit == Edit::Reject && mark.value().rejected() => a.label(
            "已标记淘汰。原图仍保留。",
            "Marked rejected. The original is unchanged.",
        ),
        Ok(_) if edit == Edit::Reject => a.label("已取消淘汰标记。", "Rejection cleared."),
        Ok(_) if edit == Edit::Undo => a.label("已撤销本次标记。", "Photo mark undone."),
        Ok(_) if edit == Edit::Redo => a.label("已重做本次标记。", "Photo mark redone."),
        Ok(_) => a.label("照片标记已保存。", "Photo mark saved."),
        Err(DbError::Conflict) => a.label(
            "其他窗口已修改这项标记。请重新读取。",
            "Another window changed this mark. Reload first.",
        ),
        Err(DbError::Invalid) if matches!(edit, Edit::Undo | Edit::Redo) => a.label(
            "当前照片没有可恢复的操作。",
            "No change to undo or redo on this photo.",
        ),
        Err(DbError::Stale) => a.label(
            "照片或资料已改变，请重新打开。",
            "The photo or profile changed. Reopen the photo.",
        ),
        Err(_) => a.label(
            "未能确认标记，请重新读取后核对。",
            "The change could not be confirmed. Reload to check.",
        ),
    }
}
