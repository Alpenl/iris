use super::{Appearance, Command, Desktop, Feedback, Page, Picture, Storage, help, privacy};
use crate::ui::{ACCENT, HOVER, LINE, SECONDARY, controls::command_button};
use gpui::{
    AnyElement, Context, Div, FocusHandle, ObjectFit, Role, SharedString, div, img, prelude::*, px,
    relative, rgb, rgba,
};
use iris_app::diagnostics::Status;

fn button(d: &Feedback, cmd: Command, focus: &FocusHandle, cx: &Context<Desktop>) -> AnyElement {
    let (id, label) = cmd.label(d.appearance, d.page, d.pending_picture, d.enlarged);
    let origin = focus.clone();
    let primary = matches!(cmd, Command::Review | Command::Export | Command::Keep);
    let button = command_button(id, label, focus, cx, move |view, window, cx| {
        view.feedback_action(&origin, window, cx)
    })
    .when(cmd == Command::Help, |v| {
        v.aria_description(d.appearance.label(
            "查看键盘操作、截图、草稿、离线导出步骤和项目网址。",
            "Find keyboard controls, screenshot, draft and offline export instructions, and project links.",
        ))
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

pub(super) fn picture_name(a: Appearance, picture: &Picture, pending: bool) -> String {
    let what = if pending {
        a.label("待确认的 PNG 截图，尚未添加", "PNG preview, not attached")
    } else {
        a.label("已添加 PNG 截图", "Attached PNG screenshot")
    };
    let (w, h, kib) = (
        picture.width,
        picture.height,
        picture.png.len().div_ceil(1024),
    );
    if a.english() {
        format!("{what}, {w} × {h} pixels, {kib} KiB")
    } else {
        format!("{what}，{w} × {h} 像素，{kib} KiB")
    }
}

fn picture_description(a: Appearance, pending: bool, enlarged: bool) -> String {
    let zoom = if enlarged {
        a.label(
            "原始尺寸。用方向键平移。",
            "Actual size. Pan with the arrow keys.",
        )
    } else {
        a.label(
            "已适应窗口。选“原始尺寸”后可用方向键平移。",
            "Fit to window. Select Actual size to pan with the arrow keys.",
        )
    };
    let back = if pending {
        a.label(
            "选“添加这张截图”确认，按 Esc 放弃。",
            "Choose Attach screenshot to confirm. Esc discards it.",
        )
    } else {
        a.label(
            "按 Esc 返回编辑并保留截图。",
            "Esc returns to editing with the screenshot attached.",
        )
    };
    format!("{zoom} {back}")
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

fn status(state: Status, a: Appearance) -> &'static str {
    match state {
        Status::Unavailable => a.label("服务未启用", "unavailable"),
        Status::Off => a.label("已关闭", "off"),
        Status::On => a.label("已开启", "on"),
    }
}

// No verified service in this build. Expose each state without registering
// a focus target or an action that could grant a future permission.
fn service(
    id: &'static str,
    label: &'static str,
    state: Status,
    a: Appearance,
) -> impl IntoElement {
    let reason = match state {
        Status::Unavailable => a.label("已关闭，服务未启用", "Off, service unavailable"),
        _ => status(state, a),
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
        let a = d.appearance;
        let content = div().flex().flex_col().gap(px(7.));
        match d.page {
            Page::Edit => {
                let hint = help::retention(d.storage(), a);
                (
                    a.label("帮助与离线反馈", "Help and offline feedback"),
                    content
                        .child(note("feedback-local", help::local(a)))
                        .child(d.field.clone())
                        .child(
                            div()
                                .text_color(rgb(SECONDARY))
                                .child(note("feedback-retention", hint)),
                        )
                        .when_some(d.picture.as_ref(), |v, p| {
                            v.child(note("feedback-selected-picture", picture_name(a,p,false)))
                        })
                        .when(d.errors.is_some(), |v| {
                            v.child(note(
                                "feedback-selected-summary",
                                a.label("已选本机错误摘要，预览后可返回移除。", "Local error summary attached. Return here after previewing to remove it."),
                            ))
                        }),
                )
            }
            Page::Help => {
                let help = help::document(
                    d.storage(),
                    a,
                    crate::ui::account::local_status(self.mode, &self.diagnostics).is_some(),
                );
                (
                    a.label("关于与报告渠道", "Help and reporting"),
                    content
                        .child(self.feedback_document(d, a.label("项目与安全报告地址", "Project and security report links"), help))
                        .child(note(
                            "feedback-link-note",
                            a.label("用方向键或翻页键阅读。网址按钮只复制，不打开网页或转交反馈。", "Use arrow keys or Page Up and Page Down to read. Link buttons only copy addresses. They never open a site or send feedback."),
                        )),
                )
            }
            Page::Draft => {
                let body = d.drafts.shown().unwrap_or_default().to_owned();
                (
                    a.label("本机文字草稿", "Local text draft"),
                    content
                        .child(self.feedback_document(d, a.label("已保存的原文", "Saved text"), body))
                        .child(note(
                            "feedback-draft-note",
                            a.label("恢复会替换文字并移除已选截图和错误摘要。删除只移除已保存的草稿。", "Restoring replaces the text and removes attachments. Deleting only removes the saved draft."),
                        )),
                )
            }
            Page::Picture => {
                let Some(p) = &d.picture else {
                    return (a.label("截图不可用", "Screenshot unavailable"), content);
                };
                let label = picture_name(a, p, d.pending_picture);
                let image = img(p.image.clone())
                    .object_fit(ObjectFit::Contain)
                    .when(d.enlarged, |v| {
                        v.flex_none().w(px(p.width as f32)).h(px(p.height as f32))
                    })
                    .when(!d.enlarged, |v| v.size_full());
                (
                    a.label("截图预览", "Screenshot preview"),
                    content
                        .child(
                            div()
                                .id(&d.document)
                                .role(Role::Image)
                                .track_focus(&d.document)
                                .aria_label(label.clone())
                                .accessibility_id("feedback-picture")
                                .aria_description(picture_description(a,d.pending_picture,d.enlarged))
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
                        .child(note("feedback-picture-info", a.label("仅导出预览像素。已去除元数据，透明区域以白色显示。", "Only the pixels shown are exported. Metadata is removed. Transparent areas are white."))),
                )
            }
            Page::Errors(recording) => {
                let counts = if d.counts.is_empty() {
                    a.label(
                        "本窗口没有可附加的错误计数。",
                        "This window has no error counts to attach.",
                    )
                } else {
                    &d.counts
                };
                let [usage, errors] =
                    privacy::services(self.mode, &self.diagnostics).map(|state| status(state, a));
                (
                    a.label("本机诊断", "Local diagnostics"),
                    content
                        .child(note(
                            "feedback-recording",
                            privacy::recording_note(recording, a),
                        ))
                        .child(note(
                            "feedback-services",
                            if a.english() {
                                format!(
                                    "Usage statistics {usage}. Automatic error reports {errors}."
                                )
                            } else {
                                format!("使用统计{usage}。自动错误摘要{errors}。")
                            },
                        ))
                        .child(note(
                            "feedback-services-note",
                            a.label(
                                "只有下方的类别、代码和次数可由你手动附加。",
                                "You can attach only the categories, codes and counts below.",
                            ),
                        ))
                        .child(self.feedback_document(
                            d,
                            a.label("本机错误计数", "Local error counts"),
                            counts.to_owned(),
                        )),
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
                    a.label("自动上报与隐私", "Automatic reports and privacy"),
                    content
                        .child(service(
                            "feedback-usage",
                            a.label("使用统计", "Usage statistics"),
                            services[0],
                            a,
                        ))
                        .child(service(
                            "feedback-automatic-errors",
                            a.label("自动错误摘要", "Automatic error reports"),
                            services[1],
                            a,
                        ))
                        .child(self.feedback_document(
                            d,
                            a.label(
                                "接收方、留存与字段示例",
                                "Recipient, retention and sample fields",
                            ),
                            privacy::document(services, a),
                        )),
                )
            }
            Page::Review => {
                let body = d
                    .review
                    .as_ref()
                    .map_or_else(String::new, |review| review.report.text().to_owned());
                let hint = if d.picture.is_some() {
                    a.label(
                        "导出 iris-feedback.zip，内含以上文字和截图。",
                        "iris-feedback.zip will contain the text and screenshot shown here.",
                    )
                } else {
                    a.label(
                        "仅导出以上文字到 iris-feedback.txt。",
                        "Only the text shown here will be exported to iris-feedback.txt.",
                    )
                };
                (
                    a.label("反馈预览", "Feedback preview"),
                    content
                        .child(self.feedback_document(d, a.label("导出文字", "Text to export"), body))
                        .when_some(d.picture.as_ref(), |v, p| {
                            v.child(
                                div()
                                    .id("feedback-included-image")
                                    .accessibility_id("feedback-included-image")
                                    .aria_description(a.label("按 Esc 返回编辑，可查看或移除截图。","Press Esc to return to editing and inspect or remove the screenshot."))
                                    .role(Role::Image)
                                    .aria_label(picture_name(a,p,false))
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
                                a.label("已存在文字草稿。请先查看，返回预览后可选择替换。", "View the existing draft first. Return to this preview to replace it."),
                            ))
                        })
                        .when(
                            matches!(d.storage(), Storage::Empty | Storage::Reviewed),
                            |v| {
                                v.child(note(
                                    "feedback-save-note",
                                    a.label("草稿只保存填写的文字。临时资料退出时清除，截图和错误摘要仅随导出保存。", "Drafts keep only your text. Temporary profiles are cleared on exit. Screenshots and error summaries are saved only on export."),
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
        let a = d.appearance;
        let current = d.owner == self.feedback_owner();
        #[cfg(feature = "devtools")]
        let current = current && (d.rehearsal.is_none() || self.is_dev_profile(cx));
        let (title, body) = if current {
            self.feedback_body(d)
        } else {
            (
                a.label("反馈已失效", "Feedback expired"),
                div().child(a.label(
                    "资料已切换，按 Esc 关闭反馈。",
                    "Profile changed. Press Esc to close feedback.",
                )),
            )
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
                                .accessibility_id("feedback-status")
                                .role(Role::Status)
                                .a11y_synthetic_children(|tree| {
                                    tree.parent_node().set_live(accesskit::Live::Polite)
                                })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_and_escape_instructions_follow_attachment_consent() {
        let mut en = Appearance::default();
        en.apply(crate::ui::kit::Change::Language);
        for a in [Appearance::default(), en] {
            for enlarged in [true, false] {
                let pending = picture_description(a, true, enlarged);
                let included = picture_description(a, false, enlarged);
                assert!(pending.contains(a.label("按 Esc 放弃", "Esc discards")));
                assert!(pending.contains(Command::Keep.label(a, Page::Picture, true, enlarged).1));
                assert!(included.contains(a.label("保留截图", "screenshot attached")));
                for description in [pending, included] {
                    assert!(description.contains(a.label("方向键", "arrow keys")));
                    assert_eq!(
                        description.contains(a.label("已适应窗口", "Fit to window")),
                        !enlarged
                    );
                }
            }
        }
    }
}
