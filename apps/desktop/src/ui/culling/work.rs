use super::{
    Action, Context, Desktop, Job, MarkSnapshot, Plan, STOPPED, Use, Window, copy, reference,
};
use gpui::{PathPromptOptions, RenderImage};
use iris_plugin_host::culling::Candidate;
use std::sync::Arc;

enum Reply {
    Loaded(reference::Ready),
    Saved(MarkSnapshot, Option<Box<reference::Rating>>),
    Replayed(Box<reference::Rating>),
    Selected(copy::Review),
    Preview(Plan),
    Copied(copy::Publication),
}

impl Desktop {
    pub(super) fn load_candidate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.culling_work(Action::Reload, window, cx);
    }

    pub(super) fn culling_work(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.profile.clone() else {
            return;
        };
        let Some(panel) = self.culling.panel.as_ref() else {
            return;
        };
        if panel.pending.is_some() || !self.culling_live(cx) {
            return;
        }
        let marks = if panel.can_mark {
            let Some(permit) = self.culling_permit(Use::Marks, cx) else {
                self.revoke_culling(window, cx);
                return;
            };
            Some(permit)
        } else if action == Action::Reload {
            None
        } else {
            return;
        };
        let Some(job) = Job::new(panel.display.clone(), marks) else {
            self.revoke_culling(window, cx);
            return;
        };
        let panel = self.culling.panel.as_mut().expect("active panel");
        let row = panel.album.right();
        let seen = panel.stamp.zip(panel.marks);
        let filter = panel.filter;
        let photos = panel.album.photos();
        let mut plan = None;
        let mut retry = None;
        let mut replay = None;
        panel.status = match action {
            Action::Reload => {
                panel.marks = None;
                panel.stamp = None;
                if let Some(old) = panel.image.take() {
                    let _ = window.drop_image(old);
                }
                "正在读取右图…"
            }
            Action::Rate(0..=5) if seen.is_some() => "正在保存评分…",
            Action::Replay(redo) if panel.last_rating.as_ref().is_some_and(|r| r.redo == redo) => {
                replay = panel.last_rating.take();
                self.appearance
                    .label("正在核对并恢复评分…", "Checking and restoring the rating…")
            }
            Action::Pick => "正在筛选目录中的照片…",
            Action::Retry if panel.retry.is_some() => {
                retry = panel.retry.take();
                "正在核对剩余照片和目标文件夹…"
            }
            Action::Commit if panel.plan.is_some() => {
                // A cancelled or revoked write must never display a previous
                // batch as the outcome of the current confirmation.
                panel.receipt = None;
                panel.page = 0;
                plan = panel.plan.take();
                "正在复制。关闭将停止剩余操作，已完成的副本会保留。"
            }
            _ => return,
        }
        .to_owned();
        panel.pending = Some(job.stop.clone());
        self.mount_culling(window, cx);
        // A native directory picker can take focus during selection. Only
        // an actual write is bound to the uninterrupted foreground action.
        let watching = matches!(
            action,
            Action::Rate(_) | Action::Replay(_) | Action::Retry | Action::Commit
        )
        .then(|| Self::watch_culling_job(&job.stop, window, cx));
        let session = profile.session_id();
        cx.spawn_in(window, async move |view, cx| {
            let worker = job.clone();
            let candidate = row.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    worker.check()?;
                    match action {
                        Action::Reload => reference::load(profile, candidate, worker)
                            .await
                            .map(Reply::Loaded),
                        Action::Rate(value) => {
                            let (stamp, snapshot) = seen.ok_or(STOPPED)?;
                            reference::Rating::set(
                                profile, candidate, stamp, snapshot, value, worker,
                            )
                            .await
                            .map(|(snapshot, record)| Reply::Saved(snapshot, record))
                        }
                        Action::Replay(_) => replay
                            .ok_or(STOPPED)?
                            .replay(profile, worker)
                            .await
                            .map(Reply::Replayed),
                        Action::Pick => copy::Review::selected(profile, photos, filter, worker)
                            .await
                            .map(Reply::Selected),
                        Action::Retry => retry
                            .ok_or(STOPPED)?
                            .review(profile, photos, filter, worker)
                            .await
                            .map(Reply::Preview),
                        Action::Commit => plan
                            .ok_or(STOPPED)?
                            .publish(profile, photos, filter, worker)
                            .await
                            .map(Reply::Copied),
                        _ => Err(STOPPED),
                    }
                })
                .await;
            drop(watching);
            // Invalidate active gallery mark filters across windows whenever a
            // rating edit or undo/redo commits, even if this panel closed first.
            if let Some(media) = match &result {
                Ok(Reply::Saved(snapshot, _)) => Some(snapshot.media()),
                Ok(Reply::Replayed(record)) => Some(record.snapshot.media()),
                _ => None,
            } {
                gpui::AsyncApp::update(cx, |cx| {
                    Desktop::gallery_marks_changed(cx, session, media);
                });
            }
            let _ = view.update_in(cx, |view, window, cx| {
                view.finish_culling(job, row, action, result, window, cx);
            });
        })
        .detach();
    }

    fn finish_culling(
        &mut self,
        job: Job,
        row: Candidate,
        action: Action,
        result: Result<Reply, &'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.culling.panel.as_ref().is_some_and(|p| {
            p.album.current(&row)
                && p.pending
                    .as_ref()
                    .is_some_and(|stop| stop.same_token(&job.stop))
        }) {
            return;
        }
        if !self.culling_live(cx) {
            self.revoke_culling(window, cx);
            return;
        }
        let panel = self.culling.panel.as_mut().expect("current reference");
        if job.check().is_err() {
            // A file or a rating may have committed just before cancellation.
            // Require a new snapshot before another edit.
            panel.pending = None;
            panel.stamp = None;
            panel.marks = None;
            panel.last_rating = None;
            panel.status = "操作已停止。请核对已完成的副本并重新读取评分。".into();
            self.mount_culling(window, cx);
            return;
        }
        match result {
            Ok(Reply::Selected(_)) if !window.is_window_active() || !window.is_visible() => {
                panel.status = "窗口已切换。请重新选择复制目标。".into();
            }
            Ok(Reply::Selected(review)) => {
                panel.status = "请选择复制目标，下一步确认文件列表。".into();
                let picker = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some("选择复制目标，下一步确认文件列表".into()),
                });
                cx.notify();
                cx.spawn_in(window, async move |view, cx| {
                    let result = match picker.await {
                        Ok(Ok(Some(paths))) if paths.len() == 1 => {
                            let worker = job.clone();
                            cx.background_executor()
                                .spawn(async move {
                                    review
                                        .prepare(paths.into_iter().next().ok_or(STOPPED)?, worker)
                                        .map(Reply::Preview)
                                })
                                .await
                        }
                        Ok(Ok(None)) => Err("未选择目标，未复制照片。"),
                        _ => Err("无法选择目标，请重试。"),
                    };
                    let _ = view.update_in(cx, |view, window, cx| {
                        view.finish_culling(job, row, action, result, window, cx);
                    });
                })
                .detach();
                return;
            }
            Ok(Reply::Loaded(ready)) => {
                let image = ready.image;
                if let Some(pixels) =
                    image::RgbaImage::from_raw(image.width, image.height, image.bgra)
                {
                    panel.stamp = Some(image.revision);
                    panel.image = Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])));
                    panel.marks = ready.marks;
                    panel.status = if panel.marks.is_some() {
                        "左右键换右图，数字 0 至 5 评分并前进。"
                    } else {
                        "只读比较。授权管理标注后可评分与筛选。"
                    }
                    .to_owned();
                } else {
                    panel.status = "右图无法显示，请换一张。".to_owned();
                }
            }
            Ok(Reply::Replayed(record)) => {
                // A correction on the previous photo never advances or changes
                // the current candidate's rating, color, or reject flag.
                if record.matches(&row) && panel.marks.is_some() {
                    panel.marks = Some(record.snapshot);
                }
                let action = if record.redo {
                    self.appearance.label("已撤销评分", "Rating undone")
                } else {
                    self.appearance.label("已重做评分", "Rating redone")
                };
                panel.status = format!(
                    "{action} · {} · {} / 5",
                    record.title(),
                    record.snapshot.value().rating()
                );
                panel.last_rating = Some(record);
            }
            Ok(Reply::Saved(snapshot, record)) => {
                if record.is_some() {
                    panel.last_rating = record;
                }
                match panel.album.saved(&row, snapshot.media()) {
                    Some(true) => {
                        panel.pending = None;
                        self.load_candidate(window, cx);
                        return;
                    }
                    Some(false) => {
                        panel.marks = Some(snapshot);
                        panel.status = "评分已保存，已到最后一张。".to_owned();
                    }
                    None => panel.status = STOPPED.to_owned(),
                }
            }
            Ok(Reply::Preview(plan)) => {
                panel.status = plan.review();
                panel.plan = Some(plan);
                panel.page = 0;
            }
            Ok(Reply::Copied(result)) => {
                panel.status = result.status;
                panel.receipt = Some(result.receipt);
                panel.retry = result.retry;
                panel.page = 0;
            }
            Err(error) => {
                if matches!(action, Action::Rate(_) | Action::Replay(_)) {
                    panel.stamp = None;
                    panel.marks = None;
                }
                panel.status = error.to_owned();
            }
        }
        panel.pending = None;
        self.mount_culling(window, cx);
    }
}

#[cfg(test)]
mod tests;
