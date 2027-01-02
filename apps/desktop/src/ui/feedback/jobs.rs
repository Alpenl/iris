//! Only this ordinary profile's serialized queue can read or publish drafts.
//! Native pickers and image work hold one cancelable dialog operation each.
use super::{Command, Desktop, Feedback, Job, Page, Storage, export, picture};
use gpui::{App, AsyncApp, Context, PathPromptOptions, Window};
use iris_app::{FeedbackPreview, Phase, diagnostics::WindowLive};
use iris_base::rt::CancelToken;
use iris_data::{
    db::{Database, DbError},
    feedback::{self, Draft, Revision},
};
use unicode_segmentation::UnicodeSegmentation;

#[cfg(test)]
mod tests;

// Finding a draft during startup or after a conflict is not permission to
// overwrite it. Discard its body until an explicit read can display it.
#[derive(Default)]
enum Cached {
    #[default]
    Unknown,
    Unseen,
    Exact(Draft),
}

#[derive(Default)]
pub(super) struct Drafts {
    latest: u64,
    cached: Cached,
}

impl Drafts {
    pub(super) fn storage(&self) -> Storage {
        match &self.cached {
            Cached::Unknown => Storage::Retry,
            Cached::Unseen => Storage::Written,
            Cached::Exact(draft) if draft.text().is_some() => Storage::Reviewed,
            Cached::Exact(_) => Storage::Empty,
        }
    }

    pub(super) fn shown(&self) -> Option<&str> {
        match &self.cached {
            Cached::Exact(draft) => draft.text(),
            _ => None,
        }
    }

    pub(super) fn forget(&mut self) {
        self.cached = Cached::Unknown;
    }

    fn changed(&mut self, generation: u64) -> bool {
        if self.latest >= generation {
            return false;
        }
        self.latest = generation;
        self.forget();
        true
    }

    // GPUI may observe the writer's replies and another window's notices
    // in either order. A late reply cannot restore an obsolete baseline.
    fn accept(
        &mut self,
        saved: Draft,
        command: Command,
        composing: bool,
    ) -> Result<Storage, DbError> {
        let generation = saved.revision().generation();
        if generation < self.latest {
            return Err(DbError::Conflict);
        }
        self.latest = generation;
        self.cached = if saved.text().is_some()
            && (command == Command::Retry
                || (composing && matches!(command, Command::ShowDraft | Command::Restore)))
        {
            Cached::Unseen
        } else {
            Cached::Exact(saved)
        };
        Ok(self.storage())
    }

    fn request(&self, command: Command, review: Option<&FeedbackPreview>) -> Option<Request> {
        use Command::*;
        if matches!(command, Retry | ShowDraft) {
            return Some(Request::Read(None));
        }
        let Cached::Exact(saved) = &self.cached else {
            return None;
        };
        let base = saved.revision();
        let present = saved.text().is_some();
        match (command, present) {
            (Restore, true) => Some(Request::Read(Some(base))),
            (Delete, true) => Some(Request::Replace(base, None)),
            (Save, false) | (Replace, true) => {
                Some(Request::Replace(base, Some(review?.author().to_owned())))
            }
            _ => None,
        }
    }
}

enum Request {
    Read(Option<Revision>),
    Replace(Revision, Option<String>),
}

// A previously saved line must also fit the editor's AccessKit character
// lengths. Do not offer destructive actions on a draft we cannot restore.
fn editable(text: &str) -> bool {
    FeedbackPreview::validate_draft(text).is_ok()
        && text
            .graphemes(true)
            .all(|g| g.len() <= usize::from(u8::MAX))
}

impl Request {
    fn run(
        self,
        db: &mut Database<'_>,
        profile: u64,
        session: u64,
        guard: &CancelToken,
        window_live: &WindowLive,
    ) -> Result<Draft, DbError> {
        let allowed = || !guard.is_cancelled() && window_live.live();
        if !allowed() || db.profile_id() != profile || db.session_id() != session {
            return Err(DbError::Stale);
        }
        match self {
            Self::Read(expected) => {
                let draft = feedback::load(db, profile, session)?;
                if !allowed() {
                    return Err(DbError::Stale);
                }
                if expected.is_some_and(|revision| draft.revision() != revision) {
                    return Err(DbError::Conflict);
                }
                if draft.text().is_some_and(|text| !editable(text)) {
                    return Err(DbError::Corrupt);
                }
                Ok(draft)
            }
            Self::Replace(base, body) => {
                if body.as_deref().is_some_and(|text| !editable(text)) {
                    return Err(DbError::Invalid);
                }
                feedback::replace(db, base, body.as_deref(), allowed)
            }
        }
    }
}

impl Feedback {
    fn start(&mut self, status: &'static str, command: Command) -> CancelToken {
        let token = CancelToken::new();
        self.status = status;
        self.work = Some(Job {
            token: token.clone(),
            command,
        });
        token
    }

    fn draft_result(
        &mut self,
        command: Command,
        result: Result<Draft, DbError>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let a = self.appearance;
        let composing = self.field.read(cx).draft.mark.is_some();
        let result = result.and_then(|saved| self.drafts.accept(saved, command, composing));
        match result {
            Ok(storage) => match command {
                Command::ShowDraft if storage == Storage::Empty => {
                    self.status = a.label(
                        "当前没有已保存的文字草稿。",
                        "There is no saved text draft.",
                    )
                }
                Command::ShowDraft | Command::Restore if composing => {
                    // A late IME update must not lose the editor or an
                    // attached screenshot while the writer checks a restore.
                    self.edit(window);
                    self.status = a.label(
                        "输入完成后，请再次选择查看文字草稿。",
                        "Finish typing, then choose View text draft again.",
                    );
                }
                Command::Restore => self.restore(cx, window),
                Command::ShowDraft => {
                    self.page = Page::Draft;
                    self.status = "";
                }
                Command::Retry if storage == Storage::Written => {
                    self.status = a.label(
                        "本机有已保存的文字草稿，可先查看再恢复。",
                        "A local text draft is available. View it before restoring.",
                    )
                }
                Command::Retry => self.status = "",
                Command::Delete => {
                    self.edit(window);
                    self.status = a.label("已删除本机文字草稿。", "Local text draft deleted.");
                }
                _ => {
                    self.status = a.label(
                        "已保存正文。补充信息、截图和错误摘要不会随草稿保存。",
                        "Message saved. Drafts exclude optional details, screenshots and error summaries.",
                    )
                }
            },
            Err(error) => {
                self.drafts.forget();
                if self.page == Page::Draft {
                    self.edit(window);
                }
                self.status = match error {
                    DbError::Conflict | DbError::Stale => {
                        a.label("草稿或资料已更换，请返回编辑后重新读取。", "The draft or profile changed. Reload the draft in the editor.")
                    }
                    DbError::Corrupt | DbError::Unsupported => {
                        a.label("草稿无法读取，已保留原件。仍可离线导出。", "Cannot read the draft. The original was preserved. Offline export is still available.")
                    }
                    _ => a.label("草稿状态未确认，请返回编辑后重新读取。仍可离线导出。", "Draft status unknown. Reload it in the editor or export offline."),
                };
            }
        }
        self.mount(window, cx);
    }
}

// Broadcast only the revision to windows sharing the exact profile session.
// A reader explicitly fetches the new text. Unsaved edits, documents unrelated
// to drafts and an authorized export in progress retain their own contents.
fn draft_changed(cx: &mut App, owner: (u64, u64), generation: u64) {
    for handle in cx
        .windows()
        .into_iter()
        .filter_map(|h| h.downcast::<Desktop>())
    {
        let _ = handle.update(cx, |view, window, cx| {
            if view.player.phase() == Phase::Closed || view.feedback_owner().profile != Some(owner)
            {
                return;
            }
            let Some(dialog) = view.feedback.as_mut() else {
                return;
            };
            if dialog.owner.profile != Some(owner) || !dialog.drafts.changed(generation) {
                return;
            }
            let notice = dialog.appearance.label(
                "草稿已更新。请在编辑页重新读取，当前文字未改变。",
                "Draft updated. Reload it in the editor. Your text is unchanged.",
            );
            if dialog.page == Page::Draft {
                dialog.work = None;
                dialog.edit(window);
                dialog.status = notice;
                dialog.mount(window, cx);
            } else if dialog.work.is_none() && matches!(dialog.page, Page::Edit | Page::Review) {
                // Retain the active input or document, including IME and
                // scroll state. Only a removed action needs a focus fallback.
                let previous = dialog
                    .buttons
                    .iter()
                    .find(|(_, f)| f.is_focused(window))
                    .map(|(cmd, _)| *cmd);
                dialog.status = notice;
                dialog.rebuild_actions(cx);
                if previous.is_some() {
                    let target = super::flow::return_target(&dialog.buttons, previous)
                        .unwrap_or_else(|| dialog.primary(cx))
                        .clone();
                    window.focus(&target, cx);
                }
                cx.notify();
            }
        });
    }
}

impl Desktop {
    fn feedback_live(&self, token: &CancelToken) -> bool {
        self.player.phase() != Phase::Closed
            && self.diagnostics.window_live().live()
            && !token.is_cancelled()
            && self.feedback.as_ref().is_some_and(|d| {
                d.owner == self.feedback_owner()
                    && d.work
                        .as_ref()
                        .is_some_and(|work| work.token.same_token(token))
            })
    }

    fn completed_feedback(&mut self, token: &CancelToken) -> Option<&mut Feedback> {
        if !self.feedback_live(token) {
            return None;
        }
        let dialog = self.feedback.as_mut()?;
        dialog.work = None;
        Some(dialog)
    }

    pub(super) fn draft_job(
        &self,
        dialog: &mut Feedback,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = &self.profile else {
            return;
        };
        let Some((profile, session)) = dialog.owner.profile else {
            return;
        };
        let review = dialog.review.as_ref().and_then(|r| r.feedback());
        let Some(request) = dialog.drafts.request(command, review) else {
            return;
        };
        let writing = matches!(&request, Request::Replace(..));
        let a = dialog.appearance;
        let status = if writing {
            a.label("正在更新本机文字草稿…", "Updating local text draft…")
        } else {
            a.label("正在检查本机草稿…", "Checking for a local draft…")
        };
        let window_live = self.diagnostics.window_live();
        if !window_live.live() {
            return;
        }
        let token = dialog.start(status, command);
        let guard = token.clone();
        let Ok(pending) =
            client.submit(move |db| request.run(db, profile, session, &guard, &window_live))
        else {
            dialog.work = None;
            dialog.status = a.label(
                "资料队列暂不可用，可稍后重试或离线导出。",
                "Profile temporarily unavailable. Retry later or export offline.",
            );
            return;
        };
        cx.spawn_in(window, async move |view, cx| {
            let result = pending.recv().await.unwrap_or(Err(DbError::Storage));
            let generation = result.as_ref().ok().map(|d| d.revision().generation());
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(dialog) = view.completed_feedback(&token) else {
                    return;
                };
                dialog.draft_result(command, result, window, cx);
            });
            // A cancelled or already closed origin can still have committed
            // before its cancellation was observed on the writer.
            if writing && let Some(generation) = generation {
                AsyncApp::update(cx, |cx| draft_changed(cx, (profile, session), generation));
            }
        })
        .detach();
    }

    pub(super) fn pick_picture(
        &self,
        dialog: &mut Feedback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if dialog.picture.is_some() {
            return;
        }
        let a = dialog.appearance;
        let token = dialog.start(
            a.label(
                "请选择一张不超过 2 MiB 的 PNG 截图。",
                "Choose one PNG screenshot up to 2 MiB.",
            ),
            Command::Pick,
        );
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(a.label("预览 PNG 截图", "Preview PNG screenshot").into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = match selected.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    if !view
                        .update(cx, |view, _| view.feedback_live(&token))
                        .unwrap_or(false)
                    {
                        return;
                    }
                    let guard = token.clone();
                    cx.background_executor()
                        .spawn(async move { picture::read(&paths[0], &guard) })
                        .await
                }
                Ok(Ok(None)) => Err(picture::SelectionError::Cancelled),
                _ => Err(picture::SelectionError::Picker),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(dialog) = view.completed_feedback(&token) else {
                    return;
                };
                let preferred = match result {
                    Ok(selection) => {
                        dialog.picture = Some(selection.mount());
                        dialog.pending_picture = true;
                        dialog.enlarged = false;
                        dialog.page = Page::Picture;
                        dialog.status = a.label(
                            "确认没有路径、隐私或凭据后再添加，Esc 放弃。",
                            "Check for paths, personal details and credentials before attaching. Esc discards the screenshot.",
                        );
                        None
                    }
                    Err(error) => {
                        dialog.status = error.message(a);
                        Some(Command::Pick)
                    }
                };
                dialog.mount_at(preferred, window, cx);
            });
        })
        .detach();
    }

    pub(super) fn export_feedback(
        &self,
        dialog: &mut Feedback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use export::SaveError;
        let Some(review) = &dialog.review else {
            return;
        };
        if dialog.pending_picture || !matches!(dialog.page, Page::Review | Page::Diagnostics) {
            return;
        }
        let Some(pending) = review.for_picker(&self.diagnostics) else {
            return;
        };
        let a = dialog.appearance;
        let prompt = review.prompt(a);
        let token = dialog.start(
            a.label("正在选择本机导出文件夹…", "Choosing a local export folder…"),
            Command::Export,
        );
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = match selected.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    if !view
                        .update(cx, |view, _| view.feedback_live(&token))
                        .unwrap_or(false)
                    {
                        return;
                    }
                    let guard = token.clone();
                    cx.background_executor()
                        .spawn(async move {
                            pending
                                .upgrade()
                                .ok_or(SaveError::Cancelled)?
                                .save(&paths[0], &guard)
                        })
                        .await
                }
                Ok(Ok(None)) => Err(SaveError::Dismissed),
                _ => Err(SaveError::Picker),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(dialog) = view.completed_feedback(&token) else {
                    return;
                };
                let expired = dialog.review.as_ref().is_none_or(|review| !review.live());
                if expired && dialog.page != Page::Diagnostics {
                    dialog.edit(window);
                    dialog.errors = None;
                }
                // A completed write can precede a later revocation. Keep its
                // success visible, but never focus an obsolete export action.
                dialog.status = match result {
                    Ok(()) => a.label(
                        "已导出到所选文件夹。未上传。",
                        "Exported to the selected folder. Nothing was uploaded.",
                    ),
                    Err(_) if expired => SaveError::Cancelled.message(a),
                    Err(error) => error.message(a),
                };
                let retry = if expired {
                    Some(Command::RefreshDiagnostics)
                } else {
                    result.is_err().then_some(Command::Export)
                };
                dialog.mount_at(retry, window, cx);
            });
        })
        .detach();
    }
}
