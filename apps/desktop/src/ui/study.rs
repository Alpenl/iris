//! Native learning controls and confirmation. Only the selected contribution
//! is active. No note contents, filenames or captured pixels leave this process.
mod access;
mod actions;
mod audio;
mod marks;
mod panel;
mod playback;
#[cfg(test)]
mod tests;
mod transcript;
mod transcription;
pub(super) use transcript::Link as TranscriptLink;
mod work;

use super::{
    Desktop,
    input::{Purpose, SingleLine},
};
use access::Mode;
pub(super) use access::{Contribution, access};
use gpui::{AppContext, Context, Entity, FocusHandle, Subscription, Task, WeakFocusHandle, Window};
use iris_app::{
    resume::Target,
    shortcuts::{
        Command,
        extension::{ExtensionBindings, Review},
    },
};
use iris_base::rt::CancelToken;
use iris_data::db::DbError;
use iris_plugin_host::{
    highlights::{
        Addition, AppendTarget, Capability, DeliveryOutcome as Outcome, Invocation, NoteTarget,
        Scene,
        delivery::{Deliveries, Receipt, Review as AppendReview},
    },
    manifest::Registration,
};
use panel::Controls;
use std::{rc::Rc, sync::Arc, time::Instant};
use work::{Catalog, Guard, Work};

const DENIED: &str = "当前功能未获授权，或授权已失效。请在插件管理中重新选择。";
const BUSY: &str = "资料库暂时繁忙。尚未提交，请稍后重试。";
const CHANGED: &str = "作品、草稿或媒体已改变。请重新读取后再选择目标。";

#[derive(Default)]
pub(super) struct Study {
    entry: Option<Rc<Contribution>>,
    pub(super) bindings: ExtensionBindings<Registration>,
    panel: Option<Panel>,
    marks: marks::State,
    deliveries: Deliveries,
    pending_seek: Option<iris_app::Command>,
    seek: u64,
    own_action: Option<iris_app::Action>,
    audio_track: Option<iris_app::AudioTrack>,
}

impl Study {
    pub(super) fn is_open(&self) -> bool {
        self.panel.is_some() || self.marks.is_open()
    }

    pub(super) fn cancel_review(&mut self) -> bool {
        let Some(panel) = &mut self.panel else {
            return false;
        };
        let Some(review) = panel.review.take() else {
            return false;
        };
        panel.receipt = self.deliveries.reject(review.request.id).ok();
        true
    }
}

struct Panel {
    dialog: FocusHandle,
    prior: WeakFocusHandle,
    _watch: Subscription,
    _window: [Subscription; 2],
    _expiry: Task<()>,
    surface: Arc<Invocation>,
    linked: Vec<Arc<Invocation>>,
    controls: Rc<Controls>,
    field: Entity<SingleLine>,
    catalog: Option<Catalog>,
    status: &'static str,
    pending: Option<CancelToken>,
    review: Option<Approval>,
    receipt: Option<Receipt>,
    key: Option<Review<Registration>>,
    discard: bool,
    transcript: Option<transcript::Document>,
    transcription: transcription::Controller,
}

struct Approval {
    request: AppendReview,
    deadline: Instant,
    _alarm: Task<()>,
}

fn foreground(window: &Window) -> bool {
    window.is_window_active() && window.is_visible()
}

impl Panel {
    fn row(&self) -> Option<AppendTarget> {
        self.catalog.as_ref()?.row().map(|row| row.target)
    }
}
impl Drop for Panel {
    fn drop(&mut self) {
        self.surface.worker().cancel_token().cancel();
        if let Some(stop) = self.pending.take() {
            stop.cancel();
        }
    }
}

impl Desktop {
    fn watch_study_window(window: &mut Window, cx: &mut Context<Self>) -> [Subscription; 2] {
        [
            cx.observe_window_activation(window, |view, window, cx| {
                if !window.is_window_active() {
                    view.pause_study(window, cx);
                }
            }),
            cx.observe_window_visibility(window, |view, visibility, window, cx| {
                if !visibility.is_visible() {
                    view.pause_study(window, cx);
                }
            }),
        ]
    }

    // A task queued before a window switch must never become valid again
    // when focus returns. Keep the text, invalidate the old controls.
    fn pause_study(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.study.marks.pause(window, cx) {
            return;
        }
        let cancelled = self.study.cancel_review();
        let Some(panel) = self.study.panel.as_mut() else {
            return;
        };
        if let Some(doc) = &mut panel.transcript {
            doc.sent = None;
        }
        if cancelled {
            panel.status = "已切换窗口。请重新核对内容与目标。";
        }
        if let Some(stop) = panel.pending.take() {
            stop.cancel();
            panel.status = "窗口已切换，已取消排队中的操作。请先重新读取并核对结果。";
        }
        self.mount_study(window, cx);
    }

    pub(super) fn bind_study(&mut self, entry: Contribution, cx: &mut Context<Self>) -> bool {
        if self.study.is_open() || !entry.live(self, cx) || self.study_scene(&entry).is_none() {
            self.message = Some("请在普通窗口打开资料库内有确定时长的影音，并确认本次授权。");
            cx.notify();
            return false;
        }
        self.retire_study();
        self.study.entry = Some(Rc::new(entry));
        cx.notify();
        true
    }

    fn deny_study(&mut self, cx: &mut Context<Self>) -> bool {
        self.message = Some(DENIED);
        cx.notify();
        false
    }

    fn revoke_if_stale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.study.panel.is_some() && !self.study_live(cx) {
            self.revoke_study(window, cx);
        }
    }

    pub(super) fn begin_study(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.modal_open() || self.choosing || !foreground(window) {
            return false;
        }
        let Some(entry) = self
            .study
            .entry
            .clone()
            .filter(|e| e.live(self, cx) && self.study_scene(e).is_some())
        else {
            return self.deny_study(cx);
        };
        let Some(surface) = entry.lease(self, entry.primary, cx) else {
            return self.deny_study(cx);
        };
        let mut linked = Vec::new();
        use Capability::*;
        for cap in [
            UiDockPanel,
            ReadState,
            ReadMediaAudio,
            ReadSubtitleCue,
            InsertVideoFrame,
            TranscribeAudio,
        ] {
            if cap == entry.primary || !entry.auth.contains(cap) {
                continue;
            }
            let surf_tok = surface.worker().cancel_token();
            let Some(lease) = entry
                .lease(self, cap, cx)
                .filter(|l| l.worker().cancel_token().link(surf_tok).is_ok())
            else {
                return self.deny_study(cx);
            };
            linked.push(lease);
        }
        let prior = window
            .focused(cx)
            .unwrap_or_else(|| self.focus.clone())
            .downgrade();
        self.cancel_preview(cx);
        self.cancel_speed(cx);
        self.shortcut_keys.clear();
        let watch = cx.observe_in(&self.plugin_center, window, |v, _, w, cx| {
            v.revoke_if_stale(w, cx)
        });
        let deadline = entry.auth.expires().unwrap_or_else(Instant::now);
        let timer = cx
            .background_executor()
            .timer(deadline.saturating_duration_since(Instant::now()));
        let expiry = cx.spawn_in(window, async move |view, cx| {
            timer.await;
            let _ = view.update_in(cx, |v, w, cx| v.revoke_if_stale(w, cx));
        });
        self.study.panel = Some(Panel {
            dialog: cx.focus_handle(),
            prior,
            _watch: watch,
            _window: Self::watch_study_window(window, cx),
            _expiry: expiry,
            surface,
            linked,
            controls: Controls::new([panel::Button::Close], cx),
            field: cx.new(|cx| SingleLine::new(Purpose::Study, cx)),
            catalog: None,
            status: "请选择操作。",
            pending: None,
            review: None,
            receipt: None,
            key: None,
            discard: false,
            transcript: None,
            transcription: transcription::Controller::new(self.player.state().audio),
        });
        if matches!(
            entry.mode,
            Mode::Highlight(Command::PlayHighlights | Command::NextHighlight)
        ) {
            self.mount_study(window, cx);
        } else if let Some(guard) = self.study_guard(&entry, entry.primary, cx) {
            self.study_work(guard, Work::Read, None, window, cx);
        } else {
            self.revoke_study(window, cx);
            return false;
        }
        true
    }

    pub(super) fn close_study(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.study.cancel_review();
        if let Some(panel) = self.study.panel.take() {
            let focus = panel.prior.upgrade().unwrap_or_else(|| self.focus.clone());
            drop(panel);
            window.focus(&focus, cx);
            cx.notify();
        }
    }

    pub(super) fn retire_study(&mut self) {
        if let Some(entry) = self.study.entry.take() {
            self.study.bindings.revoke(entry.auth.owner());
        }
        let marks = if self.photo_marks_current() {
            std::mem::take(&mut self.study.marks)
        } else {
            marks::State::default()
        };
        self.study = Study {
            bindings: std::mem::take(&mut self.study.bindings),
            marks,
            ..Study::default()
        };
        self.timeline.highlights = None;
    }

    pub(super) fn revoke_study(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.study.panel.is_some();
        let unsent = self
            .study
            .panel
            .as_ref()
            .zip(self.study.entry.as_ref())
            .and_then(|(p, entry)| {
                let text = &p.field.read(cx).draft.text;
                (!text.is_empty()).then(|| (entry.target, text.clone()))
            });
        self.close_study(window, cx);
        self.retire_study();
        // Keep only the text the user typed. The former target, plugin and
        // receipt never decide where it goes.
        if let Some((target, text)) = unsent {
            let owner = (target.media.profile.0, target.session);
            self.keep_note_text(owner, text, window, cx);
        }
        if visible {
            self.message = Some(DENIED);
            cx.notify();
        }
    }

    fn study_live(&self, cx: &Context<Self>) -> bool {
        self.study
            .panel
            .as_ref()
            .is_some_and(|p| p.surface.active() && p.linked.iter().all(|s| s.active()))
            && self
                .study
                .entry
                .as_ref()
                .is_some_and(|e| e.live(self, cx) && self.study_scene(e).is_some())
    }

    fn study_guard(
        &self,
        entry: &Contribution,
        cap: Capability,
        cx: &mut Context<Self>,
    ) -> Option<Guard> {
        let panel = self.study.panel.as_ref()?;
        let same_entry = self
            .study
            .entry
            .as_deref()
            .is_some_and(|m| std::ptr::eq(m, entry));
        if panel.pending.is_some() || !self.study_live(cx) || !same_entry {
            return None;
        }
        let guard = Guard::new(
            entry,
            cap,
            panel.surface.clone(),
            entry.lease(self, cap, cx)?,
        )?;
        if matches!(
            cap,
            Capability::ReadSubtitleCue | Capability::ReadMediaAudio | Capability::TranscribeAudio
        ) && !panel.transcription.bind_operation(&guard.stop)
        {
            return None;
        }
        Some(guard)
    }

    fn study_window_live(
        &mut self,
        guard: &Guard,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let same = self
            .study
            .panel
            .as_ref()
            .and_then(|p| p.pending.as_ref())
            .is_some_and(|p| p.same_token(&guard.stop));
        if !same {
            return false;
        }
        if !foreground(window) {
            self.pause_study(window, cx);
            return false;
        }
        if !self.study_live(cx) {
            self.revoke_study(window, cx);
            return false;
        }
        true
    }

    fn study_current(
        &mut self,
        guard: &Guard,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.study_window_live(guard, window, cx) {
            return false;
        }
        if !guard.active() {
            self.study_done(
                "请求已过期。请重新读取并核对结果，避免重复写入。",
                window,
                cx,
            );
            return false;
        }
        true
    }

    fn study_pending(
        &mut self,
        guard: &Guard,
        status: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(p) = &mut self.study.panel {
            (p.pending, p.receipt, p.status) = (Some(guard.stop.clone()), None, status);
        }
        self.mount_study(w, cx);
    }

    fn study_done(&mut self, status: &'static str, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.study.panel {
            if let Some(old) = p.pending.take() {
                old.cancel();
            }
            p.status = status;
        }
        self.mount_study(w, cx);
    }
}

impl Desktop {
    fn study_work(
        &mut self,
        guard: Guard,
        task: Work,
        receipt: Option<Receipt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.study.entry.clone() else {
            return;
        };
        let Some(profile) = self.profile.as_ref() else {
            return self.study_done(CHANGED, window, cx);
        };
        let Some(panel) = self.study.panel.as_ref() else {
            return;
        };
        if !foreground(window) || !guard.active() || !self.study_live(cx) {
            return self.study_done("窗口、授权或请求已改变，没有提交。", window, cx);
        }
        let (target, mode, reading) = (entry.target, entry.mode, matches!(task, Work::Read));
        let saving = if let Work::Save(row) = &task {
            Some(row.note)
        } else {
            None
        };
        let clear = matches!(task, Work::Record(..))
            || (mode == Mode::Minutes && matches!(task, Work::Insert(..)));
        let submitted_text = clear.then(|| panel.field.read(cx).draft.text.clone());
        let digest = panel.catalog.as_ref().map(|c| c.digest.clone());
        let writer = guard.clone();
        let Ok(submitted) =
            profile.submit(move |db| work::run(db, &writer, target, mode, digest.as_deref(), task))
        else {
            return self.study_done(BUSY, window, cx);
        };
        let msg = if reading {
            "正在读取可选笔记…"
        } else {
            "正在保存，请等待资料库回执…"
        };
        self.study_pending(&guard, msg, window, cx);
        cx.spawn_in(window, async move |weak, cx| {
            let reply = submitted.recv().await;
            let _ = weak.update_in(cx, |view, window, cx| {
                if !view.study_window_live(&guard, window, cx) {
                    return;
                }
                let (outcome, result) = match reply {
                    Ok(reply) => (reply.outcome, reply.result),
                    Err(_) => (Outcome::Unknown, Err(DbError::Storage)),
                };
                let expired = !guard.active() && outcome != Outcome::Completed;
                if outcome == Outcome::Completed && !reading {
                    view.refresh_note_history(cx);
                }
                let panel = view.study.panel.as_mut().expect("active study");
                panel.receipt = receipt.map(|mut r| {
                    r.outcome = outcome;
                    r
                });
                if outcome == Outcome::Completed
                    && submitted_text.as_ref().is_some_and(|text| {
                        let draft = &panel.field.read(cx).draft;
                        draft.mark.is_none() && &draft.text == text
                    })
                {
                    panel.field = cx.new(|cx| SingleLine::new(Purpose::Study, cx));
                }
                let status = if expired {
                    "请求已过期。请重新读取并核对结果，避免重复写入。"
                } else {
                    match result {
                        Ok(cat) => {
                            let msg = if reading {
                                if cat.rows.is_empty() {
                                    "没有可选笔记，请先新建。"
                                } else {
                                    "请选择本次写入的笔记。"
                                }
                            } else if saving
                                .is_some_and(|id| cat.row().is_some_and(|r| r.target.note != id))
                            {
                                "另一窗口已保存较新版本。已保留原作，并将本次修改保存为副本。"
                            } else if cat.row().is_some_and(|r| r.target.draft.is_some()) {
                                "草稿已更新。保存作品后才会更新正式笔记。"
                            } else {
                                "已保存到所选笔记。"
                            };
                            if panel
                                .catalog
                                .as_ref()
                                .is_some_and(|old| old.digest != cat.digest)
                            {
                                panel.transcript = None;
                            }
                            panel.catalog = Some(cat);
                            msg
                        }
                        Err(e) => {
                            (panel.transcript, panel.catalog) = (None, None);
                            if outcome == Outcome::Completed && !reading {
                                "已保存，列表刷新失败，请重新读取。"
                            } else if outcome == Outcome::Unknown {
                                "未收到明确回执，请先重新读取，避免重复追加。"
                            } else if matches!(e, DbError::Conflict | DbError::Stale) {
                                CHANGED
                            } else {
                                "无法读取或保存笔记，请检查资料状态后重新读取。"
                            }
                        }
                    }
                };
                view.study_done(status, window, cx);
            });
        })
        .detach();
    }
}
