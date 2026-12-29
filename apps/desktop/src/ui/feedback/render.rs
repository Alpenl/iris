use super::{Command, Desktop, Feedback, Page, Picture, Storage, help, privacy};
use crate::ui::{ACCENT, HOVER, LINE, SECONDARY, controls::command_button};
use gpui::{
    AnyElement, Context, Div, FocusHandle, ObjectFit, Role, SharedString, div, img, prelude::*, px,
    relative, rgb, rgba,
};
use iris_app::diagnostics::Status;

impl Command {
    fn label(self, d: &Feedback) -> (&'static str, &'static str) {
        use Command::*;
        match self {
            Help => ("feedback-help", "关于与报告渠道"),
            Source => ("feedback-source", "复制源码网址"),
            Release => ("feedback-releases", "复制发行说明网址"),
            Security => ("feedback-security", "复制私密安全报告网址"),
            Plugins => ("feedback-plugin-source", "复制插件组织网址"),
            Back if d.page == Page::Edit => ("feedback-cancel", "关闭"),
            Back if d.pending_picture => ("feedback-discard", "放弃截图"),
            Back if d.page == Page::Review => ("feedback-edit", "返回修改"),
            Back => ("feedback-back", "返回"),
            Cancel => ("feedback-stop", "取消操作"),
            Retry => ("feedback-retry", "重新读取草稿"),
            ShowDraft => ("feedback-draft", "查看文字草稿"),
            Restore => ("feedback-restore", "用草稿替换当前文字"),
            Delete => ("feedback-delete", "删除已存草稿"),
            Save => ("feedback-save", "保存文字草稿"),
            Replace => ("feedback-replace", "替换已存文字草稿"),
            Review => ("feedback-preview", "预览反馈"),
            Copy => ("feedback-copy", "复制文字"),
            Export => ("feedback-export", "选择文件夹并导出"),
            Pick => ("feedback-pick", "选择截图…"),
            Inspect => ("feedback-inspect", "查看截图"),
            Remove => ("feedback-remove", "移除截图"),
            Zoom if d.enlarged => ("feedback-fit", "适应窗口"),
            Zoom => ("feedback-zoom", "原始尺寸"),
            Keep if d.pending_picture => ("feedback-keep", "添加这张截图"),
            Keep => ("feedback-done", "完成"),
            InspectErrors => ("feedback-errors", "本机诊断"),
            Recording(false) => ("feedback-pause-errors", "暂停本窗口的错误计数"),
            Recording(true) => ("feedback-resume-errors", "恢复本窗口的错误计数"),
            Privacy => ("feedback-privacy", "自动上报与隐私"),
            #[cfg(feature = "devtools")]
            Rehearse(action) => action.label(),
            IncludeErrors => ("feedback-include-errors", "附上以上错误摘要"),
            DetachErrors => ("feedback-detach-errors", "移除错误摘要"),
            ClearErrors => ("feedback-clear-errors", "清空错误计数"),
            CopyErrors => ("feedback-copy-errors", "复制错误计数"),
        }
    }
}

fn button(d: &Feedback, cmd: Command, focus: &FocusHandle, cx: &Context<Desktop>) -> AnyElement {
    let (id, label) = cmd.label(d);
    let origin = focus.clone();
    let primary = matches!(cmd, Command::Review | Command::Export | Command::Keep);
    let button = command_button(id, label, focus, cx, move |view, window, cx| {
        view.feedback_action(&origin, window, cx)
    })
    .border_1()
    .border_color(rgb(LINE))
    .px(px(9.))
    .py(px(5.))
    .when(primary, |v| v.bg(rgb(ACCENT)).text_color(rgb(0x121212)))
    .cursor_pointer()
    .hover(|s| s.bg(rgb(HOVER)).text_color(rgb(0xffffff)))
    .focus_visible(|v| v.border_color(rgb(0xffffff)))
    .child(label);
    #[cfg(feature = "devtools")]
    let button = match cmd {
        Command::Rehearse(action) => button.when_some(action.toggled(), |v, on| {
            v.role(Role::Switch)
                .aria_toggled(on.into())
                .aria_description("仅限本机合成数据，关闭立即清除该项待发内容。")
                .child(if on { " 已开启" } else { " 已关闭" })
        }),
        _ => button,
    };
    button.into_any_element()
}

fn picture_name(picture: &Picture) -> String {
    format!(
        "已选 PNG 截图，{} × {} 像素，{} KiB",
        picture.width,
        picture.height,
        picture.png.len().div_ceil(1024)
    )
}

// A Label's accessible name comes from its value. Keep these static hints
// out of both the tab order and the live status announcements.
fn note(id: &'static str, text: impl Into<SharedString>) -> impl IntoElement {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Label)
        .accessibility_id(id)
        .aria_value(text.clone())
        .child(text)
}

fn status(state: Status) -> &'static str {
    match state {
        Status::Unavailable => "服务未启用",
        Status::Off => "已关闭",
        Status::On => "已开启",
    }
}

// No verified service in this build. Expose each state without registering
// a focus target or an action that could grant a future permission.
fn service(id: &'static str, label: &'static str, state: Status) -> impl IntoElement {
    let reason = match state {
        Status::Unavailable => "已关闭，服务未启用",
        _ => status(state),
    };
    div()
        .id(id)
        .accessibility_id(id)
        .role(Role::Switch)
        .aria_label(label)
        .aria_description(reason)
        .aria_toggled((state == Status::On).into())
        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        .flex()
        .justify_between()
        .child(label)
        .child(div().text_color(rgb(SECONDARY)).child(reason))
}

impl Desktop {
    fn feedback_document(&self, d: &Feedback, title: &'static str, body: String) -> AnyElement {
        div()
            .id(&d.document)
            .track_focus(&d.document)
            .role(Role::Document)
            .accessibility_id("feedback-body")
            .aria_label(title)
            .aria_value(body.clone())
            .track_scroll(&d.scroll)
            .overflow_scroll()
            .h(px(if matches!(d.page, Page::Help | Page::Privacy) {
                192.
            } else {
                120.
            }))
            .p(px(7.))
            .bg(rgb(0x101113))
            .border_1()
            .border_color(rgb(LINE))
            .focus_visible(|s| s.border_color(rgb(ACCENT)))
            .child(body)
            .into_any_element()
    }

    fn feedback_body(&self, d: &Feedback) -> (&'static str, Div) {
        let content = div().flex().flex_col().gap(px(7.));
        match d.page {
            Page::Edit => {
                let hint = help::retention(d.storage());
                (
                    "帮助与离线反馈",
                    content
                        .child(note("feedback-local", help::LOCAL))
                        .child(d.field.clone())
                        .child(
                            div()
                                .text_color(rgb(SECONDARY))
                                .child(note("feedback-retention", hint)),
                        )
                        .when_some(d.picture.as_ref(), |v, p| {
                            v.child(note("feedback-selected-picture", picture_name(p)))
                        })
                        .when(d.errors.is_some(), |v| {
                            v.child(note(
                                "feedback-selected-summary",
                                "已选本机错误摘要，预览后可返回移除。",
                            ))
                        }),
                )
            }
            Page::Help => {
                let help = help::document(d.storage());
                (
                    "关于与报告渠道",
                    content
                        .child(self.feedback_document(d, "项目与安全报告地址", help))
                        .child(note(
                            "feedback-link-note",
                            "用方向键或翻页键阅读。网址按钮只复制，不打开网页或转交反馈。",
                        )),
                )
            }
            Page::Draft => {
                let body = d.drafts.shown().unwrap_or_default().to_owned();
                (
                    "本机文字草稿",
                    content
                        .child(self.feedback_document(d, "已保存的原文", body))
                        .child(note(
                            "feedback-draft-note",
                            "恢复会替换文字并移除已选截图和错误摘要。删除只移除已保存的草稿。",
                        )),
                )
            }
            Page::Picture => {
                let Some(p) = &d.picture else {
                    return ("截图不可用", content);
                };
                let label = picture_name(p);
                let image = img(p.image.clone())
                    .object_fit(ObjectFit::Contain)
                    .when(d.enlarged, |v| {
                        v.flex_none().w(px(p.width as f32)).h(px(p.height as f32))
                    })
                    .when(!d.enlarged, |v| v.size_full());
                (
                    "截图预览",
                    content
                        .child(
                            div()
                                .id(&d.document)
                                .role(Role::Image)
                                .track_focus(&d.document)
                                .aria_label(label.clone())
                                .accessibility_id("feedback-picture")
                                .aria_description("查看原始尺寸时可用方向键平移。")
                                .track_scroll(&d.scroll)
                                .overflow_scroll()
                                .h(px(198.))
                                .bg(rgb(0x101113))
                                .border_1()
                                .border_color(rgb(LINE))
                                .focus_visible(|s| s.border_color(rgb(ACCENT)))
                                .child(image),
                        )
                        .child(label)
                        .child("仅导出预览像素。已去除元数据，透明区域以白色显示。"),
                )
            }
            Page::Errors(recording) => {
                let counts = if d.counts.is_empty() {
                    "本窗口没有可附加的错误计数。"
                } else {
                    &d.counts
                };
                let [usage, errors] = privacy::services(self.mode, &self.diagnostics).map(status);
                (
                    "本机诊断",
                    content
                        .child(note(
                            "feedback-recording",
                            privacy::recording_note(recording),
                        ))
                        .child(note(
                            "feedback-services",
                            format!("使用统计{usage}。自动错误摘要{errors}。"),
                        ))
                        .child(note(
                            "feedback-services-note",
                            "只有下方的类别、代码和次数可由你手动附加。",
                        ))
                        .child(self.feedback_document(d, "本机错误计数", counts.to_owned())),
                )
            }
            Page::Privacy => {
                #[cfg(feature = "devtools")]
                if let Some(trial) = &d.rehearsal {
                    return (
                        "自动上报演练（仅内存）",
                        content.child(self.feedback_document(
                            d,
                            "本机模拟接收方",
                            trial.document(),
                        )),
                    );
                }
                let services = privacy::services(self.mode, &self.diagnostics);
                (
                    "自动上报与隐私",
                    content
                        .child(service("feedback-usage", "使用统计", services[0]))
                        .child(service(
                            "feedback-automatic-errors",
                            "自动错误摘要",
                            services[1],
                        ))
                        .child(self.feedback_document(
                            d,
                            "接收方、留存与字段示例",
                            privacy::document(services),
                        )),
                )
            }
            Page::Review => {
                let body = d
                    .review
                    .as_ref()
                    .map_or_else(String::new, |review| review.report.text().to_owned());
                let hint = if d.picture.is_some() {
                    "导出 iris-feedback.zip，内含以上文字和截图。"
                } else {
                    "仅导出以上文字到 iris-feedback.txt。"
                };
                (
                    "反馈预览",
                    content
                        .child(self.feedback_document(d, "导出文字", body))
                        .when_some(d.picture.as_ref(), |v, p| {
                            v.child(
                                div()
                                    .id("feedback-included-image")
                                    .role(Role::Image)
                                    .aria_label(picture_name(p))
                                    .h(px(80.))
                                    .child(
                                        img(p.image.clone())
                                            .size_full()
                                            .object_fit(ObjectFit::Contain),
                                    ),
                            )
                        })
                        .child(note("feedback-output", hint))
                        .when(d.storage() == Storage::Written, |v| {
                            v.child(note(
                                "feedback-revision",
                                "已存在文字草稿。请先查看，返回预览后可选择替换。",
                            ))
                        })
                        .when(
                            matches!(d.storage(), Storage::Empty | Storage::Reviewed),
                            |v| {
                                v.child(note(
                                    "feedback-save-note",
                                    "草稿只保存填写的文字。临时资料退出时清除，截图和错误摘要仅随导出保存。",
                                ))
                            },
                        ),
                )
            }
        }
    }

    pub(in crate::ui) fn feedback_overlay(
        &self,
        d: &Feedback,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let current = d.owner == self.feedback_owner();
        #[cfg(feature = "devtools")]
        let current = current && (d.rehearsal.is_none() || self.is_dev_profile(cx));
        let (title, body) = if current {
            self.feedback_body(d)
        } else {
            ("反馈已失效", div().child("资料已切换，按 Esc 关闭反馈。"))
        };
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .bg(rgba(0x00000066))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id(("feedback", d.field.entity_id()))
                    .role(Role::Dialog)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                    .aria_label(title)
                    .accessibility_id("feedback-dialog")
                    .w(px(534.))
                    .max_w(relative(0.96))
                    .max_h(relative(0.96))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .p(px(14.))
                    .gap(px(9.))
                    .border_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(0x191a1d))
                    .child(title)
                    .child(body)
                    .when(current && !d.status.is_empty(), |v| {
                        v.child(
                            div()
                                .id("feedback-status")
                                .role(Role::Status)
                                .aria_label(d.status)
                                .text_color(rgb(SECONDARY))
                                .child(d.status),
                        )
                    })
                    .child(
                        div().flex().flex_wrap().justify_end().gap(px(6.)).children(
                            d.buttons
                                .iter()
                                .filter(|(cmd, _)| {
                                    current || matches!(cmd, Command::Back | Command::Cancel)
                                })
                                .map(|(cmd, focus)| button(d, *cmd, focus, cx)),
                        ),
                    ),
            )
    }
}
