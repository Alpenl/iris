//! One local feedback window. Only an explicit reviewed command can write
//! a text draft or export a snapshot. Connectivity is never observed here.
mod export;
mod flow;
mod help;
mod jobs;
mod picture;
pub(in crate::ui) mod pixels;
mod privacy;
mod render;
#[cfg(feature = "devtools")]
mod trial;

use super::{
    Desktop,
    input::{Purpose, SingleLine},
    kit::Appearance,
};
use crate::startup::Mode;
use flow::{Command, Page, Storage};
use gpui::{
    ClipboardItem, Context, Entity, FocusHandle, KeyDownEvent, ScrollHandle, Window, prelude::*, px,
};
use iris_app::{
    FeedbackError, FeedbackPreview, Phase,
    diagnostics::{Diagnostics, LocalPreview, Scope},
    feedback::FeedbackDetails,
};
use iris_base::rt::CancelToken;
use picture::Picture;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct HelpLink {
    pub id: &'static str,
    pub label_zh: &'static str,
    pub label_en: &'static str,
    pub desc_zh: &'static str,
    pub desc_en: &'static str,
    pub url: &'static str,
}

pub(in crate::ui) fn help_links() -> [HelpLink; 5] {
    macro_rules! links {
        ($($id:literal => ($zh:literal, $en:literal, $dzh:literal, $den:literal, $url:expr);)+) => {
            [$(HelpLink { id: $id, label_zh: $zh, label_en: $en, desc_zh: $dzh, desc_en: $den, url: $url }),+]
        };
    }
    links! {
        "releases" => ("更新日志", "Release notes", "查看已发布版本的变动说明", "Read published release notes", help::RELEASES);
        "issues" => ("公开问题反馈", "Public issues", "在 GitHub 查看或提交问题", "Browse or report issues on GitHub", help::ISSUES);
        "security" => ("报告安全漏洞", "Report security issue", "私密通道，仅维护者可见", "Private channel visible to maintainers only", help::SECURITY);
        "source" => ("源代码", "Source code", "GitHub 主仓库", "GitHub repository", help::SOURCE);
        "plugins" => ("社区插件组织", "Plugin repositories", "官方与社区插件源码仓库", "Official and community plugin repositories", help::PLUGINS);
    }
}

pub(in crate::ui) struct LocalDiagnosticsSummary {
    pub recording: Option<bool>,
    pub count: usize,
    pub preview: Option<LocalPreview>,
}

pub(in crate::ui) fn inspect_local_diagnostics(
    mode: Mode,
    diagnostics: &Diagnostics,
) -> LocalDiagnosticsSummary {
    let (recording, preview) = privacy::inspect(mode, diagnostics, |_| {});
    let count = super::account::local_status(mode, diagnostics)
        .map_or(0, |s| usize::try_from(s.count).unwrap_or(usize::MAX));
    LocalDiagnosticsSummary {
        recording,
        count,
        preview,
    }
}

pub(in crate::ui) fn set_local_diagnostics_recording(
    mode: Mode,
    diagnostics: &mut Diagnostics,
    enabled: bool,
    a: Appearance,
) -> &'static str {
    privacy::change_recording(mode, diagnostics, enabled, a)
}

pub(in crate::ui) fn clear_local_diagnostics(
    mode: Mode,
    diagnostics: &mut Diagnostics,
    reviewed: Option<LocalPreview>,
    a: Appearance,
) -> &'static str {
    privacy::clear_reviewed(mode, diagnostics, reviewed, a)
}

fn scope(mode: Mode) -> Scope {
    match mode {
        Mode::Normal => Scope::Normal,
        Mode::Safe => Scope::Safe,
        Mode::Private => Scope::Private,
        #[cfg(feature = "devtools")]
        Mode::Probe => Scope::Private,
    }
}

pub(super) fn diagnostics(mode: Mode) -> Diagnostics {
    Diagnostics::new(scope(mode))
}

/// Ordinary-build verification helper: exercises local diagnostics toggle,
/// inspection, document copy, and reviewed clear while asserting both online
/// telemetry channels remain strictly `Unavailable`.
#[cfg(test)]
pub(super) fn check_ordinary_offline_closure(
    mode: Mode,
    diagnostics: &mut Diagnostics,
    a: Appearance,
) {
    use iris_app::diagnostics::Status;

    assert_eq!(
        privacy::services(mode, diagnostics),
        [Status::Unavailable; 2]
    );
    let doc = privacy::document([Status::Unavailable; 2], a);
    assert!(doc.contains("未启用") || doc.contains("unavailable"));

    let mut inspected = String::new();
    let (recording, preview) = privacy::inspect(mode, diagnostics, |text| {
        inspected.push_str(text);
    });
    if mode == Mode::Private {
        assert_eq!(recording, None);
        assert!(preview.is_none());
        assert!(inspected.is_empty());
        return;
    }

    assert_eq!(recording, Some(true));
    assert!(preview.is_some());
    assert!(!inspected.is_empty());

    // Toggle local recording off -> on, then clear reviewed counts.
    let _ = privacy::change_recording(mode, diagnostics, false, a);
    let _ = privacy::change_recording(mode, diagnostics, true, a);
    let (_, fresh) = privacy::inspect(mode, diagnostics, |_| {});
    let _ = privacy::clear_reviewed(mode, diagnostics, fresh, a);
    assert_eq!(
        privacy::services(mode, diagnostics),
        [Status::Unavailable; 2]
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    mode: Mode,
    profile: Option<(u64, u64)>,
}

struct Job {
    token: CancelToken,
    command: Command,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

pub(super) struct Feedback {
    owner: Owner,
    appearance: Appearance,
    prior: gpui::WeakFocusHandle,
    prior_load: Option<iris_app::LoadId>,
    field: Entity<SingleLine>,
    details: FeedbackDetails,
    email_field: Option<Entity<SingleLine>>,
    drafts: jobs::Drafts,
    review: Option<Arc<export::Review>>,
    picture: Option<Picture>,
    pending_picture: bool,
    enlarged: bool,
    errors: Option<LocalPreview>,
    inspected: Option<LocalPreview>,
    counts: String,
    #[cfg(feature = "devtools")]
    rehearsal: Option<privacy::rehearsal::Rehearsal>,
    #[cfg(feature = "devtools")]
    trial: Option<trial::Trial>,
    page: Page,
    status: &'static str,
    work: Option<Job>,
    scroll: ScrollHandle,
    document: FocusHandle,
    buttons: Vec<(Command, FocusHandle)>,
}

impl Drop for Feedback {
    fn drop(&mut self) {
        self.work = None;
        self.review = None;
        #[cfg(feature = "devtools")]
        {
            self.trial = None;
            self.rehearsal = None;
        }
    }
}

impl Feedback {
    fn storage(&self) -> Storage {
        if self.owner.profile.is_none() {
            return Storage::Off;
        }
        self.drafts.storage()
    }

    fn mount(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        self.mount_at(None, window, cx);
    }

    fn mount_at(
        &mut self,
        preferred: Option<Command>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.document = cx.focus_handle();
        self.scroll = ScrollHandle::new();
        self.rebuild_actions(cx);
        // A late IME update can arrive while the native picker is closing.
        // Only the editor can finish that composition and resume navigation.
        let preferred = preferred.filter(|_| !self.composing(cx));
        let focus = flow::return_target(&self.buttons, preferred)
            .unwrap_or_else(|| self.primary(cx))
            .clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    fn rebuild_actions(&mut self, cx: &mut Context<Desktop>) {
        self.buttons = flow::choices(
            self.page,
            self.storage(),
            self.picture.is_some(),
            self.errors.is_some(),
            self.inspected.is_some(),
            self.work.is_some(),
            &self.details,
        )
        .into_iter()
        .map(|cmd| (cmd, cx.focus_handle()))
        .collect();
        #[cfg(feature = "devtools")]
        if self.page == Page::Privacy
            && self.work.is_none()
            && let Some(trial) = &self.rehearsal
        {
            self.buttons.extend(
                trial
                    .actions()
                    .map(|a| (Command::Rehearse(a), cx.focus_handle())),
            );
        }
        #[cfg(feature = "devtools")]
        if self.page == Page::Review
            && self.work.is_none()
            && let Some(trial) = &self.trial
            && let Some(export::Review::Feedback(report)) = self.review.as_deref()
        {
            self.buttons.extend(
                trial
                    .actions(report)
                    .into_iter()
                    .map(|a| (Command::Guest(a), cx.focus_handle())),
            );
        }
    }

    fn editor(&self) -> Option<&Entity<SingleLine>> {
        match self.page {
            Page::Edit => Some(&self.field),
            Page::Email => self.email_field.as_ref(),
            _ => None,
        }
    }

    fn composing(&self, cx: &gpui::App) -> bool {
        self.editor()
            .is_some_and(|field| field.read(cx).draft.mark.is_some())
    }

    fn primary<'a>(&'a self, cx: &'a gpui::App) -> &'a FocusHandle {
        self.editor()
            .map_or(&self.document, |field| &field.read(cx).focus)
    }

    fn remove_picture(&mut self, window: &mut Window) {
        if let Some(picture) = self.picture.take() {
            let _ = window.drop_image(picture.image);
        }
        self.pending_picture = false;
        self.enlarged = false;
    }

    fn edit(&mut self, window: &mut Window) {
        #[cfg(feature = "devtools")]
        {
            self.trial = None;
        }
        self.review = None;
        self.inspected = None;
        self.counts.clear();
        if self.pending_picture {
            self.remove_picture(window);
        }
        self.page = Page::Edit;
    }

    fn inspect_errors(&mut self, diagnostics: &Diagnostics) {
        self.counts.clear();
        let (recording, ticket) = privacy::inspect(self.owner.mode, diagnostics, |counts| {
            self.counts.push_str(counts);
        });
        self.inspected = ticket;
        self.page = Page::Errors(recording);
    }

    fn prepare_review(&mut self, diagnostics: &Diagnostics, cx: &mut Context<Desktop>) {
        let a = self.appearance;
        let field = self.field.read(cx);
        if field.draft.mark.is_some() || field.draft.error.is_some() {
            return;
        }
        let mut report = match FeedbackPreview::with_details(
            &field.draft.text,
            &self.details,
            diagnostics,
            a.english(),
        ) {
            Ok(report) => report,
            Err(error) => {
                self.status = match error {
                    FeedbackError::Empty => {
                        a.label("请先填写反馈内容。", "Enter your feedback first.")
                    }
                    FeedbackError::TooLong => {
                        a.label("反馈最多 4,000 字。", "Use up to 4,000 characters.")
                    }
                    FeedbackError::PrivateDetails => a.label(
                        "请移除正文中的路径、网址、联系方式或凭据。联系邮箱可在“补充信息”中单独添加。",
                        "Remove paths, links, contact details and credentials from the text. Add a contact email separately in Optional details.",
                    ),
                };
                return;
            }
        };
        if !report.live() {
            return;
        }
        if let Some(ticket) = &self.errors
            && (!diagnostics.current_local(ticket)
                || !report.include_errors_localized(diagnostics, a.english()))
        {
            self.errors = None;
            self.status = a.label(
                "错误摘要已变化，请重新查看并选择。",
                "The error counts changed. Review them again before attaching.",
            );
            return;
        }
        let png = self.picture.as_ref().map(|p| p.png.clone());
        self.review = Some(Arc::new(export::Review::new(report, png)));
        self.page = Page::Review;
    }

    fn restore(&mut self, cx: &mut Context<Desktop>, window: &mut Window) {
        let a = self.appearance;
        let Some(body) = self.drafts.shown() else {
            return;
        };
        let field = cx.new(|cx| {
            let mut input = SingleLine::new(
                Purpose::Feedback {
                    english: a.english(),
                },
                cx,
            );
            input.draft.edit(None, body, false, None);
            input
        });
        if field.read(cx).draft.error.is_some() || FeedbackPreview::validate_draft(body).is_err() {
            self.status = a.label(
                "无法恢复此草稿，当前文字未改变。",
                "Cannot restore this draft. Your text is unchanged.",
            );
            return;
        }
        self.field = field;
        self.details = FeedbackDetails::default();
        self.remove_picture(window);
        self.errors = None;
        self.edit(window);
        self.status = a.label(
            "已恢复文字。此前选择的补充信息、截图和错误摘要均已移除。",
            "Text restored. Optional details, screenshots and error summaries were removed.",
        );
    }
}

impl Desktop {
    fn feedback_owner(&self) -> Owner {
        let profile = self
            .profile
            .as_ref()
            .filter(|_| self.mode == Mode::Normal)
            .map(|profile| (profile.profile_id(), profile.session_id()));
        Owner {
            mode: self.mode,
            profile,
        }
    }

    pub(super) fn begin_feedback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_feedback(None, window, cx);
    }

    pub(super) fn begin_diagnostics_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(review) = export::Review::diagnostics(self.mode, &self.diagnostics) {
            self.show_feedback(Some(review), window, cx);
        }
    }

    fn show_feedback(
        &mut self,
        diagnostics: Option<export::Review>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        self.photo.release(cx);
        let mut dialog = Feedback {
            owner: self.feedback_owner(),
            appearance: self.appearance,
            prior: window
                .focused(cx)
                .unwrap_or_else(|| self.entry_focus().clone())
                .downgrade(),
            prior_load: self.command_owner(),
            field: cx.new(|cx| {
                SingleLine::new(
                    Purpose::Feedback {
                        english: self.appearance.english(),
                    },
                    cx,
                )
            }),
            drafts: jobs::Drafts::default(),
            details: FeedbackDetails::default(),
            email_field: None,
            page: if diagnostics.is_some() {
                Page::Diagnostics
            } else {
                Page::Edit
            },
            review: diagnostics.map(Arc::new),
            picture: None,
            pending_picture: false,
            enlarged: false,
            errors: None,
            inspected: None,
            counts: String::new(),
            #[cfg(feature = "devtools")]
            rehearsal: None,
            #[cfg(feature = "devtools")]
            trial: None,
            status: "",
            work: None,
            scroll: ScrollHandle::new(),
            document: cx.focus_handle(),
            buttons: Vec::new(),
        };
        if dialog.page == Page::Edit && dialog.owner.profile.is_some() {
            self.draft_job(&mut dialog, Command::Retry, window, cx);
        }
        dialog.mount(window, cx);
        self.feedback = Some(dialog);
    }

    fn close_feedback(
        &mut self,
        mut dialog: Feedback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        dialog.work = None;
        dialog.remove_picture(window);
        let prior = dialog.prior.upgrade().filter(|_| {
            dialog.prior_load == self.command_owner() && dialog.owner == self.feedback_owner()
        });
        window.focus(prior.as_ref().unwrap_or(self.entry_focus()), cx);
        cx.notify();
    }

    fn feedback_action(
        &mut self,
        origin: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use Command::*;
        let Some(dialog) = self.feedback.as_ref() else {
            return;
        };
        let Some(&(command, _)) = dialog.buttons.iter().find(|(_, focus)| focus == origin) else {
            return;
        };
        if self.player.phase() == Phase::Closed
            || (dialog.owner == self.feedback_owner() && dialog.composing(cx))
        {
            return;
        }
        let Some(mut dialog) = self.feedback.take() else {
            return;
        };
        if dialog.owner != self.feedback_owner()
            || (command == Back && matches!(dialog.page, Page::Edit | Page::Diagnostics))
        {
            self.close_feedback(dialog, window, cx);
            return;
        }
        dialog.status = "";
        let a = dialog.appearance;
        let mut preferred = None;
        match command {
            Back if dialog.page == Page::Email => {
                dialog.email_field = None;
                dialog.page = Page::Details;
            }
            Details => dialog.page = Page::Details,
            EnterEmail => {
                dialog.email_field = Some(cx.new(|cx| {
                    SingleLine::new(
                        Purpose::FeedbackEmail {
                            english: a.english(),
                        },
                        cx,
                    )
                }));
                dialog.page = Page::Email;
            }
            AttachEmail => {
                let added = dialog.email_field.as_ref().is_some_and(|field| {
                    let draft = &field.read(cx).draft;
                    draft.error.is_none() && dialog.details.attach_email(&draft.text)
                });
                if added {
                    dialog.email_field = None;
                    dialog.page = Page::Details;
                } else {
                    dialog.status = a.label(
                        "未添加。请填写一个普通邮箱地址，例如 name@example.org。",
                        "No email attached. Use one plain email address, such as name@example.org.",
                    );
                }
            }
            RemoveEmail => dialog.details.remove_email(),
            Environment(enabled) => dialog.details.environment = enabled,
            Back if dialog.page == Page::Picture => {
                preferred = Some(flow::picture_return(command, dialog.pending_picture));
                if dialog.pending_picture {
                    dialog.status = a.label(
                        "已放弃截图，未添加到反馈。",
                        "Screenshot discarded. Nothing was attached.",
                    );
                }
                dialog.edit(window);
            }
            Back if dialog.page == Page::Draft && dialog.review.is_some() => {
                dialog.page = Page::Review;
            }
            Back if dialog.page == Page::Privacy => {
                #[cfg(feature = "devtools")]
                {
                    dialog.rehearsal = None;
                }
                dialog.inspect_errors(&self.diagnostics);
            }
            Back => dialog.edit(window),
            Help => dialog.page = Page::Help,
            Source | Release | Security | Plugins => {
                if let Some(url) = command.url() {
                    cx.write_to_clipboard(ClipboardItem::new_string(url.to_owned()));
                    dialog.status = a.label(
                        "已复制网址，未访问网站。",
                        "Link copied. No website was opened.",
                    );
                }
            }
            Cancel => {
                let cancelled = dialog.work.take().map(|job| job.command);
                preferred = cancelled.filter(|cmd| matches!(cmd, Pick | Export));
                dialog.status = match cancelled {
                    Some(Save | Replace | Delete) => {
                        dialog.drafts.forget();
                        dialog.edit(window);
                        a.label(
                            "已请求停止写入，请重新读取草稿以核对结果。",
                            "Requested cancellation. Reload the draft to check what was saved.",
                        )
                    }
                    Some(Export) => a.label(
                        "已请求取消导出，请核对所选文件夹。",
                        "Requested cancellation. Check the selected folder for the export.",
                    ),
                    _ => a.label("已取消。", "Cancelled."),
                };
            }
            Save | Replace | Copy | Export
                if dialog
                    .review
                    .as_ref()
                    .is_none_or(|r| !r.current(&self.diagnostics)) =>
            {
                if dialog.page == Page::Diagnostics {
                    preferred = Some(RefreshDiagnostics);
                } else {
                    dialog.edit(window);
                    dialog.errors = None;
                }
                dialog.status = a.label(
                    "错误摘要已失效，请重新预览。",
                    "The error summary expired. Preview your feedback again.",
                );
            }
            Retry | ShowDraft | Restore | Save | Replace | Delete => {
                self.draft_job(&mut dialog, command, window, cx);
            }
            Pick => self.pick_picture(&mut dialog, window, cx),
            Inspect => {
                dialog.enlarged = false;
                dialog.page = Page::Picture;
            }
            Remove => {
                preferred = Some(flow::picture_return(command, dialog.pending_picture));
                dialog.remove_picture(window);
                dialog.status = a.label("截图已移除。", "Screenshot removed.");
            }
            Zoom => dialog.enlarged = !dialog.enlarged,
            Keep => {
                preferred = Some(flow::picture_return(command, dialog.pending_picture));
                if dialog.pending_picture {
                    dialog.status = a.label(
                        "截图已添加，可查看或移除。",
                        "Screenshot attached. You can inspect or remove it.",
                    );
                }
                dialog.pending_picture = false;
                dialog.edit(window);
            }
            InspectErrors => dialog.inspect_errors(&self.diagnostics),
            Recording(enabled) => {
                dialog.status =
                    privacy::change_recording(self.mode, &mut self.diagnostics, enabled, a);
                dialog.inspect_errors(&self.diagnostics);
            }
            Privacy => {
                dialog.inspected = None;
                dialog.counts.clear();
                dialog.page = Page::Privacy;
                #[cfg(feature = "devtools")]
                {
                    dialog.rehearsal = privacy::rehearsal::Rehearsal::open(
                        self.mode,
                        self.is_dev_profile(cx),
                        || std::env::var_os("IRIS_DEV_DIAGNOSTICS"),
                    );
                }
            }
            #[cfg(feature = "devtools")]
            Rehearse(action) => {
                let result = dialog
                    .rehearsal
                    .as_mut()
                    .filter(|_| dialog.page == Page::Privacy && self.is_dev_profile(cx))
                    .and_then(|trial| trial.perform(action));
                if let Some(status) = result {
                    dialog.status = status;
                } else {
                    dialog.rehearsal = None;
                    dialog.status = "本机模拟接收方已关闭，未保留待发内容。";
                }
            }
            IncludeErrors => {
                dialog.errors = dialog
                    .inspected
                    .take()
                    .filter(|p| self.diagnostics.current_local(p));
                if dialog.errors.is_none() {
                    dialog.status = a.label(
                        "错误摘要已变化，请重新查看。",
                        "The error counts changed. Review them again.",
                    );
                }
                dialog.edit(window);
            }
            DetachErrors => {
                dialog.errors = None;
                dialog.status = a.label("已移除错误摘要。", "Error summary removed.");
            }
            CopyErrors => {
                let copied = dialog
                    .inspected
                    .take()
                    .and_then(|ticket| self.diagnostics.export_local(ticket, str::to_owned));
                if let Some(text) = copied {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    dialog.inspected = self.diagnostics.preview_local(|_| {});
                    dialog.status = a.label(
                        "已复制所示错误计数，未添加到反馈。",
                        "Error counts copied. They were left out of your feedback.",
                    );
                } else {
                    dialog.edit(window);
                    dialog.status = a.label(
                        "错误摘要已变化，未复制。请重新查看。",
                        "The error counts changed. Nothing was copied. Review them again.",
                    );
                }
            }
            ClearErrors => {
                dialog.status = privacy::clear_reviewed(
                    self.mode,
                    &mut self.diagnostics,
                    dialog.inspected.take(),
                    a,
                );
                dialog.errors = None;
                dialog.inspect_errors(&self.diagnostics);
            }
            Review => {
                dialog.prepare_review(&self.diagnostics, cx);
                #[cfg(feature = "devtools")]
                if let Some(export::Review::Feedback(report)) = dialog.review.as_deref() {
                    dialog.trial = trial::Trial::open(
                        self.mode,
                        self.is_dev_profile(cx),
                        || std::env::var_os("IRIS_DEV_FEEDBACK"),
                        report,
                        &self.diagnostics,
                    );
                }
            }
            #[cfg(feature = "devtools")]
            Guest(action) => {
                let status = match (dialog.trial.as_mut(), dialog.review.as_deref()) {
                    (Some(trial), Some(export::Review::Feedback(report)))
                        if dialog.page == Page::Review && self.is_dev_profile(cx) =>
                    {
                        trial.perform(
                            action,
                            report,
                            &self.diagnostics,
                            std::time::Instant::now(),
                            a,
                        )
                    }
                    _ => None,
                };
                if let Some(status) = status {
                    dialog.status = status;
                    if let Some(trial) = &mut dialog.trial {
                        trial.schedule(window, cx);
                    }
                } else {
                    dialog.trial = None;
                    dialog.status = a.label(
                        "本机模拟收件箱已清空。请重新预览。",
                        "Local mock inbox cleared. Review again.",
                    );
                }
            }
            RefreshDiagnostics => {
                dialog.review =
                    export::Review::diagnostics(self.mode, &self.diagnostics).map(Arc::new);
            }
            Copy => {
                if let Some(review) = &dialog.review {
                    cx.write_to_clipboard(ClipboardItem::new_string(review.text().to_owned()));
                    dialog.status = a.label("已复制预览中的文字。", "Preview text copied.");
                }
            }
            Export => self.export_feedback(&mut dialog, window, cx),
        }
        dialog.mount_at(preferred, window, cx);
        self.feedback = Some(dialog);
    }

    pub(super) fn feedback_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &self.feedback else {
            return;
        };
        if dialog.owner != self.feedback_owner() {
            if let Some(dialog) = self.feedback.take() {
                self.close_feedback(dialog, window, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if dialog.composing(cx) {
            return;
        }
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        let primary = dialog.primary(cx);
        let current = primary.is_focused(window);
        let plain = !modifiers.alt && !modifiers.platform && !modifiers.control;
        let action = match key.key.as_str() {
            "tab" | "f6" if plain => {
                let at = dialog
                    .buttons
                    .iter()
                    .position(|(_, focus)| focus.is_focused(window))
                    .map_or(0, |index| index + 1);
                let next = flow::next(
                    at,
                    dialog.buttons.len() + 1,
                    modifiers.shift,
                    key.key == "f6",
                );
                let target = if next == 0 {
                    primary
                } else {
                    &dialog.buttons[next - 1].1
                };
                window.focus(&target.clone(), cx);
                None
            }
            "escape" if plain && !event.is_held => Some(if dialog.work.is_some() {
                Command::Cancel
            } else {
                Command::Back
            }),
            "enter" if current && plain && !event.is_held && dialog.page == Page::Edit => {
                Some(Command::Review)
            }
            "enter" if current && plain && !event.is_held && dialog.page == Page::Email => {
                Some(Command::AttachEmail)
            }
            "c" if current
                && (modifiers.platform || modifiers.control)
                && matches!(
                    dialog.page,
                    Page::Review | Page::Diagnostics | Page::Errors(_)
                ) =>
            {
                Some(if matches!(dialog.page, Page::Errors(_)) {
                    Command::CopyErrors
                } else {
                    Command::Copy
                })
            }
            name if current && plain && dialog.editor().is_none() => {
                let mut offset = dialog.scroll.offset();
                match name {
                    "up" => offset.y += px(32.),
                    "down" => offset.y -= px(32.),
                    "left" => offset.x += px(32.),
                    "right" => offset.x -= px(32.),
                    "pageup" => offset.y += px(112.),
                    "pagedown" => offset.y -= px(112.),
                    "home" => offset = Default::default(),
                    "end" => offset.y = -dialog.scroll.max_offset().y,
                    _ => return,
                }
                dialog.scroll.set_offset(offset);
                cx.notify();
                None
            }
            _ => return,
        };
        if let Some(cmd) = action
            && let Some((_, origin)) = dialog.buttons.iter().find(|(item, _)| *item == cmd)
        {
            self.feedback_action(&origin.clone(), window, cx);
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}
