use super::{
    AppendTarget, Capability, Contribution, Desktop, Guard, Invocation, Mode, Outcome, Work,
    panel::{Button, Controls},
};
use gpui::{Context, RenderImage, Window};
use iris_plugin_host::highlights::{
    ErrorCode,
    delivery::Position,
    study::{Captured, Insertion},
};
use std::{
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

struct CaptureCtx(Rc<Contribution>, Capability, Guard, Insertion, AppendTarget);

fn until() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

impl Desktop {
    pub(super) fn study_action(
        &mut self,
        controls: &Rc<Controls>,
        action: Button,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use Button::*;
        let Some(panel) = self.study.panel.as_ref() else {
            return;
        };
        if self.choosing
            || !super::foreground(window)
            || !Rc::ptr_eq(controls, &panel.controls)
            || !controls.has(action)
            || panel
                .transcript_query()
                .is_some_and(|field| field.read(cx).draft.mark.is_some())
        {
            return;
        }
        if self
            .study
            .entry
            .as_ref()
            .is_some_and(|e| panel.editable(e.mode))
            && panel.field.read(cx).draft.mark.is_some()
        {
            return;
        }
        if action == Discard || (action == Close && panel.field.read(cx).draft.text.is_empty()) {
            self.close_study(window, cx);
            return;
        }
        if !self.study_live(cx) {
            self.revoke_study(window, cx);
            return;
        }
        let Some(entry) = self.study.entry.clone() else {
            return;
        };
        let row = panel.row();
        if action != Close && panel.pending.is_some() {
            return;
        }
        if matches!(action, New | Reload | Previous | Next | Save)
            && row.is_some()
            && entry.mode == Mode::Editor
            && !panel.field.read(cx).draft.text.is_empty()
        {
            self.study_done("输入框里还有文字，请先记入草稿或清空输入。", window, cx);
            return;
        }
        let status = match action {
            Discard => return,
            Close | Keep => {
                self.study.cancel_review();
                let Some(p) = &mut self.study.panel else {
                    return;
                };
                if let Some(stop) = p.pending.take() {
                    stop.cancel();
                }
                p.discard = action == Close;
                if p.discard {
                    "输入框里的文字还没有提交。关闭后会放弃这些文字。"
                } else {
                    "可以继续编辑，已保存的草稿不受影响。"
                }
            }
            Next | Previous => {
                let Some(p) = &mut self.study.panel else {
                    return;
                };
                if let Some(c) = &mut p.catalog {
                    c.step(action == Next);
                }
                p.receipt = None;
                "已选择目标。请核对笔记和修订。"
            }
            New | Reload | Save | Record => {
                let task = match (action, row) {
                    (New, _) => Work::New,
                    (Reload, _) => Work::Read,
                    (Save, Some(to)) => Work::Save(to),
                    (Record, Some(to)) => {
                        let draft = &panel.field.read(cx).draft;
                        if draft.text.trim().is_empty() || draft.error.is_some() {
                            return self.study_done("请先输入有效文字。", window, cx);
                        }
                        Work::Record(to, draft.text.clone())
                    }
                    _ => return,
                };
                return match self.study_guard(&entry, entry.primary, cx) {
                    Some(guard) => self.study_work(guard, task, None, window, cx),
                    None => self.revoke_study(window, cx),
                };
            }
            Review => return self.review_study(entry, window, cx),
            Reject => {
                if self.study.panel.is_none() {
                    return;
                }
                self.study.cancel_review();
                "已取消，没有写入。"
            }
            Confirm => return self.confirm_study(entry, window, cx),
            Transcript(a) => return self.transcript_action(entry, a, window, cx),
            Transcribe(a) => {
                if !entry.auth.contains(Capability::TranscribeAudio) {
                    "未授权本地转写，未启动任务。"
                } else {
                    let track = self.player.state().audio;
                    self.study.panel.as_mut().map_or("当前面板已关闭。", |p| {
                        p.transcription.apply(a, track)
                    })
                }
            }
            Subtitle | Frame => return self.capture_study(entry, action, window, cx),
            Analyze => return self.scan_audio(entry, window, cx),
            Play => {
                if let Mode::Highlight(cmd) = entry.mode
                    && self.study_allowed(cmd, cx)
                {
                    self.close_study(window, cx);
                    self.study_command(cmd, window, cx);
                }
                return;
            }
            Restore | Unbind => {
                let Some(p) = &mut self.study.panel else {
                    return;
                };
                if action == Unbind {
                    self.study.bindings.revoke(entry.auth.owner());
                    "已撤销本次快捷键恢复。"
                } else if let Some(review) = p.key.take() {
                    if self
                        .study
                        .bindings
                        .confirm(&self.keymap, review, entry.auth.owner())
                        .is_ok()
                    {
                        "快捷键已恢复，关闭面板后即可使用。"
                    } else {
                        "绑定或权限已更改，请重新审核。"
                    }
                } else {
                    return self.mount_study(window, cx);
                }
            }
        };
        self.study_done(status, window, cx);
    }

    fn review_study(
        &mut self,
        entry: Rc<Contribution>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(panel), Some(scene)) = (self.study.panel.as_ref(), self.study_scene(&entry))
        else {
            return;
        };
        let Some(to) = panel.row() else { return };
        let ms = self.player.state().position.as_millis() as u64;
        let text = panel.field.read(cx);
        if entry.mode == Mode::Minutes
            && (text.draft.error.is_some() || text.draft.text.trim().is_empty())
        {
            return self.study_done("请先输入本次要追加的纪要。", window, cx);
        }
        let (text, deadline) = (text.draft.text.clone(), until());
        let mut deliveries = std::mem::take(&mut self.study.deliveries);
        let result = entry.call(self, entry.primary, cx, |host, binding| {
            let event = Invocation::begin(host, binding, deadline)?;
            match entry.mode {
                Mode::Minutes => deliveries.review_minutes(host, event, to, text),
                Mode::Highlight(super::Command::NoteHighlight) => {
                    let (_, _, h) = self
                        .timeline
                        .highlights
                        .as_ref()
                        .ok_or(ErrorCode::Unsupported)?;
                    let digest = &panel.catalog.as_ref().ok_or(ErrorCode::BadState)?.digest;
                    deliveries.highlight(host, event, h, to, Position { scene, ms, digest })
                }
                _ => Err(ErrorCode::Denied),
            }
        });
        self.study.deliveries = deliveries;
        let panel = self.study.panel.as_mut().expect("live study");
        panel.receipt = None;
        panel.status = match result {
            Ok(review) => {
                let id = review.id;
                let timer = cx
                    .background_executor()
                    .timer(deadline.saturating_duration_since(Instant::now()));
                let alarm = cx.spawn_in(window, async move |weak, cx| {
                    timer.await;
                    let _ = weak.update_in(cx, |view, window, cx| {
                        let matches_id = view
                            .study
                            .panel
                            .as_ref()
                            .and_then(|p| p.review.as_ref())
                            .is_some_and(|a| a.request.id == id);
                        if matches_id {
                            view.study.cancel_review();
                            view.study_done("追加请求已过期，请重新核对目标与内容。", window, cx);
                        }
                    });
                });
                panel.review = Some(super::Approval {
                    request: review,
                    deadline,
                    _alarm: alarm,
                });
                "请核对发送方、目标和追加内容。60 秒内可确认一次。"
            }
            Err(_) => "无法验证请求或授权。没有写入。",
        };
        self.mount_study(window, cx);
    }

    fn confirm_study(
        &mut self,
        entry: Rc<Contribution>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut guard) = self.study_guard(&entry, entry.primary, cx) else {
            return self.revoke_study(window, cx);
        };
        let Some(panel) = self.study.panel.as_mut() else {
            return;
        };
        let Some(approval) = panel.review.take() else {
            return;
        };
        guard.limit(approval.deadline);
        let review = approval.request;
        let draft = &panel.field.read(cx).draft;
        if !guard.active()
            || (entry.mode == Mode::Minutes
                && (draft.error.is_some() || draft.mark.is_some() || draft.text != review.preview))
        {
            panel.receipt = self.study.deliveries.reject(review.id).ok();
            return self.study_done("追加请求已过期或输入已更改，请重新核对。", window, cx);
        }
        let (row, scene) = (panel.row(), self.study_scene(&entry));
        let mut item = None;
        let mut deliveries = std::mem::take(&mut self.study.deliveries);
        let receipt = entry.call(self, entry.primary, cx, |host, _| {
            deliveries.confirm_note(review.id, host, row, scene, |to, value| {
                item = Some(Work::Insert(to, value));
                Outcome::Unknown
            })
        });
        if receipt.is_err() {
            let _ = deliveries.reject(review.id);
        }
        self.study.deliveries = deliveries;
        match (receipt, item) {
            (Ok(receipt), Some(work)) => self.study_work(guard, work, Some(receipt), window, cx),
            (result, _) => {
                if let Some(panel) = &mut self.study.panel {
                    panel.receipt = result.ok();
                }
                self.study_done("请求已过期、目标或授权已更改。没有写入。", window, cx);
            }
        }
    }
}

impl Desktop {
    fn capture_study(
        &mut self,
        entry: Rc<Contribution>,
        action: Button,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(scene), Some(panel)) = (self.study_scene(&entry), self.study.panel.as_ref())
        else {
            return;
        };
        let (Some(target), Some(catalog)) = (panel.row(), panel.catalog.as_ref()) else {
            return;
        };
        let position = Position {
            scene,
            ms: self.player.state().position.as_millis() as u64,
            digest: &catalog.digest,
        };
        let cap = if action == Button::Frame {
            Capability::InsertVideoFrame
        } else {
            Capability::ReadSubtitleCue
        };
        let Some(mut guard) = self.study_guard(&entry, cap, cx) else {
            return self.revoke_study(window, cx);
        };
        let deadline = until();
        guard.limit(deadline);
        let Ok(insertion) = entry.call(self, cap, cx, |host, binding| {
            let ev = Invocation::begin(host, binding, deadline)?;
            Insertion::begin(host, ev, target, position)
        }) else {
            return self.study_done("本次操作未获授权。", window, cx);
        };
        let ctx = CaptureCtx(entry, cap, guard, insertion, target);
        if action == Button::Subtitle {
            let Some(text) = self.subtitles.shown_text() else {
                return self.study_done(
                    "当前没有显示文字字幕。请先选择文字字幕并定位到要摘录的句子。",
                    window,
                    cx,
                );
            };
            return self.finish_study_capture(ctx, Captured::Subtitle(text.to_owned()), window, cx);
        }
        let Some(frame) = self
            .video
            .bitmap()
            .filter(|_| self.player.state().can_step_frames && self.player.state().paused)
        else {
            return self.study_done(
                "请在软件画面暂停后插帧。当前画面不可读取，未写入。",
                window,
                cx,
            );
        };
        self.study_pending(&ctx.2, "正在处理暂停帧…", window, cx);
        let (image, worker) = (frame.clone(), ctx.2.clone());
        cx.spawn_in(window, async move |weak, cx| {
            let jpeg = cx
                .background_executor()
                .spawn(async move { jpeg(&image, &worker) })
                .await;
            let _ = weak.update_in(cx, |view, window, cx| {
                if !view.study_current(&ctx.2, window, cx) {
                    return;
                }
                let same = view.player.state().paused
                    && view
                        .video
                        .bitmap()
                        .is_some_and(|cur| Arc::ptr_eq(&frame, &cur));
                match jpeg.filter(|_| same) {
                    Some(b) => view.finish_study_capture(ctx, Captured::Frame(b), window, cx),
                    None => view.study_done("画面已改变或处理失败，请暂停后重试。", window, cx),
                }
            });
        })
        .detach();
    }

    fn finish_study_capture(
        &mut self,
        CaptureCtx(entry, cap, guard, insertion, target): CaptureCtx,
        content: Captured,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(panel), Some(scene)) = (self.study.panel.as_ref(), self.study_scene(&entry))
        else {
            return;
        };
        if !guard.active() || panel.row() != Some(target) {
            return self.study_done(super::CHANGED, window, cx);
        }
        let Some(catalog) = panel.catalog.as_ref() else {
            return;
        };
        let pos = Position {
            scene,
            ms: self.player.state().position.as_millis() as u64,
            digest: &catalog.digest,
        };
        let mut work = None;
        let answer = entry.call(self, cap, cx, |host, _| {
            insertion.finish(host, panel.row(), pos, content, |to, value| {
                work = Some(Work::Insert(to, value));
                Outcome::Unknown
            })
        });
        match (answer, work) {
            (Ok(_), Some(task)) => self.study_work(guard, task, None, window, cx),
            _ => self.study_done("播放位置或目标已经改变，未插入。", window, cx),
        }
    }
}

fn jpeg(image: &RenderImage, guard: &Guard) -> Option<Vec<u8>> {
    if !guard.active() {
        return None;
    }
    let size = image.size(0);
    let (width, height) = (
        u32::try_from(size.width.0).ok()?,
        u32::try_from(size.height.0).ok()?,
    );
    if width == 0 || height == 0 || width.checked_mul(height)? > 36_000_000 {
        return None;
    }
    let bgra = image.as_bytes(0)?;
    if bgra.len() != width as usize * height as usize * 4 {
        return None;
    }
    let mut rgb = Vec::new();
    rgb.try_reserve_exact(bgra.len() / 4 * 3).ok()?;
    for line in bgra.chunks_exact(width as usize * 4) {
        if !guard.active() {
            return None;
        }
        rgb.extend(
            line.as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[2], p[1], p[0]]),
        );
    }
    let image = image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(width, height, rgb)?);
    let image = if width > 1600 || height > 1000 {
        image.thumbnail(1600, 1000)
    } else {
        image
    };
    if !guard.active() {
        return None;
    }
    let mut output = std::io::Cursor::new(Vec::new());
    image.write_to(&mut output, image::ImageFormat::Jpeg).ok()?;
    guard.active().then(|| output.into_inner())
}
