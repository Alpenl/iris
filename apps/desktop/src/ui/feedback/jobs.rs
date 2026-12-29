//! Only this ordinary profile's serialized queue can read or publish drafts.
//! Native pickers and image work hold one cancelable dialog operation each.
use super::{Command, Desktop, Feedback, Job, Page, export, picture};
use gpui::{Context, PathPromptOptions, Window};
use iris_app::{FeedbackPreview, Phase};
use iris_base::rt::CancelToken;
use iris_data::{
    db::DbError,
    feedback::{self, Revision},
};

enum Request {
    Read,
    Replace(Revision, Option<String>),
}

impl Feedback {
    fn start(&mut self, status: &'static str, writing: bool) -> CancelToken {
        let token = CancelToken::new();
        self.status = status;
        self.work = Some(Job {
            token: token.clone(),
            writing,
        });
        token
    }
}

impl Desktop {
    fn feedback_live(&self, token: &CancelToken) -> bool {
        self.player.phase() != Phase::Closed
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
        let request = match command {
            Command::Retry => Request::Read,
            Command::Save | Command::Replace => {
                let (Some(saved), Some(review)) = (&dialog.saved, &dialog.review) else {
                    return;
                };
                Request::Replace(saved.revision(), Some(review.author().to_owned()))
            }
            Command::Delete => {
                let Some(saved) = &dialog.saved else {
                    return;
                };
                Request::Replace(saved.revision(), None)
            }
            _ => return,
        };
        let writing = command != Command::Retry;
        let status = if writing {
            "正在更新本机文字草稿…"
        } else {
            "正在检查本机草稿…"
        };
        let token = dialog.start(status, writing);
        let guard = token.clone();
        let Ok(pending) = client.submit(move |db| {
            if guard.is_cancelled() || db.profile_id() != profile || db.session_id() != session {
                return Err(DbError::Stale);
            }
            match request {
                Request::Read => {
                    let draft = feedback::load(db, profile, session)?;
                    if draft
                        .text()
                        .is_some_and(|text| FeedbackPreview::new(text).is_err())
                    {
                        return Err(DbError::Corrupt);
                    }
                    Ok(draft)
                }
                Request::Replace(base, body) => {
                    feedback::replace(db, base, body.as_deref(), || !guard.is_cancelled())
                }
            }
        }) else {
            dialog.work = None;
            dialog.status = "资料队列暂不可用，可稍后重试或离线导出。";
            return;
        };
        cx.spawn_in(window, async move |view, cx| {
            let result = pending.recv().await.unwrap_or(Err(DbError::Storage));
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(dialog) = view.completed_feedback(&token) else {
                    return;
                };
                match result {
                    Ok(saved) => {
                        dialog.status = match command {
                            Command::Retry if saved.text().is_some() => {
                                "本机有已保存的文字草稿，可先查看再恢复。"
                            }
                            Command::Retry => "",
                            Command::Delete => {
                                dialog.edit(window);
                                "已删除本机文字草稿。"
                            }
                            _ => "已保存填写的文字。截图与错误摘要不会随草稿保存。",
                        };
                        dialog.saved = Some(saved);
                    }
                    Err(error) => {
                        dialog.saved = None;
                        if dialog.page == Page::Draft {
                            dialog.edit(window);
                        }
                        dialog.status = match error {
                            DbError::Conflict | DbError::Stale => {
                                "草稿或资料已更换，请返回编辑后重新读取。"
                            }
                            DbError::Corrupt | DbError::Unsupported => {
                                "草稿无法读取，已保留原件。仍可离线导出。"
                            }
                            _ => "草稿状态未确认，请返回编辑后重新读取。仍可离线导出。",
                        };
                    }
                }
                dialog.mount(window, cx);
            });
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
        let token = dialog.start("请选择一张不超过 2 MiB 的 PNG 截图。", false);
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("预览 PNG 截图".into()),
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
                Ok(Ok(None)) => Err("已取消截图选择。"),
                _ => Err("无法选择截图。"),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(dialog) = view.completed_feedback(&token) else {
                    return;
                };
                match result {
                    Ok(selection) => {
                        dialog.picture = Some(selection.mount());
                        dialog.pending_picture = true;
                        dialog.enlarged = false;
                        dialog.page = Page::Picture;
                        dialog.status = "确认没有路径、隐私或凭据后再添加，Esc 放弃。";
                    }
                    Err(message) => dialog.status = message,
                }
                dialog.mount(window, cx);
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
        let Some(preview) = dialog.review.clone() else {
            return;
        };
        if dialog.pending_picture || !preview.current(&self.diagnostics) {
            return;
        }
        let screenshot = dialog.picture.as_ref().map(|picture| picture.png.clone());
        let prompt = if screenshot.is_some() {
            "新建 iris-feedback.zip"
        } else {
            "新建 iris-feedback.txt"
        };
        let token = dialog.start("正在选择本机导出文件夹…", false);
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let message = match selected.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    if !view
                        .update(cx, |view, _| view.feedback_live(&token))
                        .unwrap_or(false)
                    {
                        return;
                    }
                    let guard = token.clone();
                    match cx
                        .background_executor()
                        .spawn(async move {
                            export::save(&paths[0], &preview, screenshot.as_deref(), &guard)
                        })
                        .await
                    {
                        Ok(()) => "已导出到所选文件夹。未上传。",
                        Err(SaveError::Exists) => "目标已存在或已更换，请选择其他文件夹。",
                        Err(SaveError::Unavailable) => "无法安全导出，请选择可写的本机文件夹。",
                        Err(SaveError::Cancelled) => "授权或预览已失效，请返回编辑后重新选择。",
                    }
                }
                Ok(Ok(None)) => "已取消导出。",
                _ => "无法选择导出文件夹。",
            };
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(dialog) = view.completed_feedback(&token) else {
                    return;
                };
                dialog.status = message;
                dialog.mount(window, cx);
            });
        })
        .detach();
    }
}
