use super::{Appearance, Command, Desktop, Feedback, Owner, Page, Picture, Storage, help, privacy};
use crate::ui::kit::{
    self, ButtonSize, ButtonStyle, ButtonVariant, Glyph, ThemeTokens, command_button,
};
use gpui::{
    AnyElement, Context, Div, FocusHandle, ObjectFit, Role, SharedString, Stateful, div, img,
    prelude::*, px, relative, rgba,
};
use iris_app::{
    FeedbackPreview, Phase,
    diagnostics::{Diagnostics, ErrorCounts, Status},
};

/// Where the dialog shows a command. `flow::choices` lists them in the same
/// order, so the keyboard walks the dialog from top to bottom.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Header,
    Attachment,
    Aside,
    Action,
}

fn place(cmd: Command, d: &Feedback) -> Place {
    use Command::*;
    match cmd {
        Back if !d.pending_picture => Place::Header,
        Inspect | Remove | DetachErrors => Place::Attachment,
        Recording(_) | Privacy | Help | Retry | Pick | InspectErrors | Details => Place::Aside,
        ShowDraft if d.page == Page::Edit => Place::Aside,
        #[cfg(feature = "devtools")]
        Rehearse(action) if action.toggled().is_some() => Place::Aside,
        _ => Place::Action,
    }
}

fn variant(cmd: Command) -> ButtonVariant {
    use Command::*;
    match cmd {
        Review | Export | Keep | IncludeErrors | Restore | AttachEmail => ButtonVariant::Primary,
        Delete => ButtonVariant::Danger,
        Inspect | Remove | DetachErrors => ButtonVariant::Ghost,
        #[cfg(feature = "devtools")]
        Rehearse(action) if action.toggled().is_none() => ButtonVariant::Primary,
        _ => ButtonVariant::Secondary,
    }
}

fn button(
    d: &Feedback,
    cmd: Command,
    focus: &FocusHandle,
    t: ThemeTokens,
    cx: &Context<Desktop>,
) -> AnyElement {
    let (id, label) = cmd.label(d.appearance, d.page, d.pending_picture, d.enlarged);
    let origin = focus.clone();
    let el = command_button(id, label, focus, cx, move |view, window, cx| {
        view.feedback_action(&origin, window, cx)
    });
    if place(cmd, d) == Place::Header {
        return if matches!(d.page, Page::Edit | Page::Diagnostics) {
            kit::style_icon_button(el, Glyph::Close, false, false, false, t)
        } else {
            kit::style_back_button(el, t)
        }
        .into_any_element();
    }
    let el = kit::style_button(el, ButtonStyle::new(variant(cmd), ButtonSize::Sm), t)
        .when(cmd == Command::Help, |v| {
            v.aria_description(d.appearance.label(
                "查看键盘操作、截图、草稿、离线导出步骤和项目网址。",
                "Find keyboard controls, screenshot, draft and offline export instructions, and project links.",
            ))
        })
        .child(label);
    #[cfg(feature = "devtools")]
    let el = match cmd {
        Command::Rehearse(action) => el.when_some(action.toggled(), |v, on| {
            v.role(Role::Switch)
                .aria_toggled(on.into())
                .aria_description("仅限本机合成数据，关闭立即清除该项待发内容。")
                .child(kit::toggle_indicator(on, false, t))
        }),
        _ => el,
    };
    el.into_any_element()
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
    t: ThemeTokens,
) -> impl IntoElement {
    let reason = match state {
        Status::Unavailable => a.label("已关闭，服务未启用", "Off, service unavailable"),
        _ => status(state, a),
    };
    let on = state == Status::On;
    div()
        .id(id)
        .accessibility_id(id)
        .role(Role::Switch)
        .aria_label(label)
        .aria_description(reason)
        .aria_toggled(on.into())
        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap(t.sp_3)
        .child(
            kit::vstack(2.)
                .flex_1()
                .min_w_0()
                .child(div().text_color(t.text).child(label))
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(reason),
                ),
        )
        .child(kit::toggle_indicator(on, true, t))
}

fn render_error_counts_table(counts: &ErrorCounts, a: Appearance, t: ThemeTokens) -> Div {
    let category = || div().w(px((76. * t.ui_scale.max(1.)).round())).flex_none();
    kit::vstack(4.)
        .w_full()
        .child(
            kit::hstack(10.)
                .w_full()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child(category().child(a.label("类别", "Category")))
                .child(div().flex_1().child(a.label("代码", "Code")))
                .child(a.label("次数", "Count")),
        )
        .children(counts.iter().map(|(fault, count)| {
            let row = kit::hstack(10.)
                .w_full()
                .py(px(3.))
                .font_family(t.font_mono)
                .text_size(t.text_sm)
                .text_color(t.text);
            row.child(category().text_color(t.text_dim).child(fault.category()))
                .child(kit::ellipsis_text(fault.code()).flex_1())
                .child(count.to_string())
        }))
}

fn render_review_document(
    report: &FeedbackPreview,
    owner: &Diagnostics,
    a: Appearance,
    t: ThemeTokens,
) -> Div {
    let author = div().w_full().child(report.before_counts().to_owned());
    let Some(counts) = report
        .errors()
        .and_then(|ticket| owner.reviewed_counts(ticket))
    else {
        return author;
    };
    kit::vstack(10.)
        .w_full()
        .child(author)
        .child(kit::divider_h(t))
        .child(kit::section_label(
            a.label("本机错误摘要", "Local error summary"),
            t,
        ))
        .child(render_error_counts_table(counts, a, t))
}

/// The document a page is about. Text that leaves the window is framed like
fn text_document(
    d: &Feedback,
    title: &'static str,
    body: String,
    framed: bool,
    t: ThemeTokens,
) -> AnyElement {
    let content = body.clone();
    document(d, title, body, content, framed, t)
}
/// the field it came from, anything else reads as part of the dialog.
fn document(
    d: &Feedback,
    title: &'static str,
    body: String,
    content: impl IntoElement,
    framed: bool,
    t: ThemeTokens,
) -> AnyElement {
    div()
        .id(&d.document)
        .track_focus(&d.document)
        .role(Role::Document)
        .accessibility_id("feedback-body")
        .aria_label(title)
        .aria_value(body)
        .track_scroll(&d.scroll)
        .overflow_scroll()
        .flex_shrink_1()
        .min_h_0()
        .rounded(t.r_sm)
        .border_1()
        .line_height(relative(1.5))
        .map(|v| {
            if framed {
                v.min_h(px((72. * t.ui_scale.max(1.)).round()))
                    .p(px(12.))
                    .bg(t.bg)
                    .border_color(t.line)
                    .focus_visible(move |s| s.border_color(t.accent))
            } else {
                v.mx(px(-9.))
                    .px(px(8.))
                    .py(px(4.))
                    .text_size(t.text_sm)
                    .border_color(rgba(0))
                    .focus_visible(move |s| s.border_color(t.line_strong))
            }
        })
        .child(content)
        .into_any_element()
}

impl Desktop {
    fn feedback_body(
        &self,
        d: &Feedback,
        t: ThemeTokens,
        cx: &Context<Self>,
    ) -> (&'static str, Vec<AnyElement>) {
        let a = d.appearance;
        // Explanations stay quiet, facts to check read like any other text.
        let quiet = |id: &'static str, text: &'static str| {
            div()
                .flex_none()
                .text_size(t.text_sm)
                .line_height(relative(1.5))
                .text_color(t.text_dim)
                .child(note(id, text))
                .into_any_element()
        };
        let attached = |id: &'static str, text: SharedString, commands: &[Command]| {
            kit::hbetween(12.)
                .w_full()
                .flex_none()
                .min_h(t.control_h_sm)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(t.text_sm)
                        .child(note(id, text)),
                )
                .child(
                    kit::hstack(2.).flex_none().mr(px(-10.)).children(
                        d.buttons
                            .iter()
                            .filter(|(cmd, _)| commands.contains(cmd))
                            .map(|(cmd, focus)| button(d, *cmd, focus, t, cx)),
                    ),
                )
                .into_any_element()
        };
        match d.page {
            Page::Edit => {
                let mut parts = vec![
                    kit::vstack(2.)
                        .flex_none()
                        .child(quiet("feedback-local", help::local(a)))
                        .child(quiet("feedback-retention", help::retention(d.storage(), a)))
                        .into_any_element(),
                    d.field.clone().into_any_element(),
                ];
                if let Some(picture) = &d.picture {
                    parts.push(attached(
                        "feedback-selected-picture",
                        picture_name(a, picture, false).into(),
                        &[Command::Inspect, Command::Remove],
                    ));
                }
                if d.errors.is_some() {
                    parts.push(attached(
                        "feedback-selected-summary",
                        a.label(
                            "已选本机错误摘要，预览后可返回移除。",
                            "Local error summary attached. Return here after previewing to remove it.",
                        )
                        .into(),
                        &[Command::DetachErrors],
                    ));
                }
                if let Some(selected) = help::selected_details(&d.details, a) {
                    parts.push(quiet("feedback-selected-details", selected));
                }
                (
                    a.label("帮助与离线反馈", "Help and offline feedback"),
                    parts,
                )
            }
            Page::Details => (
                a.label("补充信息", "Optional details"),
                vec![
                    text_document(
                        d,
                        a.label("联系邮箱与运行环境", "Contact email and environment"),
                        help::details(&d.details, a),
                        true,
                        t,
                    ),
                    quiet("feedback-details-note", a.label(
                        "两项都可以不选。已添加的信息会出现在预览、复制和导出的文字中，不写入草稿。关闭反馈或恢复草稿会清除两项。",
                        "Both are optional. Selected details appear in the preview, copies and exports. Drafts exclude them. Closing feedback or restoring a draft clears both.",
                    )),
                ],
            ),
            Page::Email => (
                a.label("添加联系邮箱", "Add contact email"),
                d.email_field.iter().map(|field| field.clone().into_any_element()).collect(),
            ),
            Page::Help => {
                let help = help::document(
                    d.storage(),
                    a,
                    crate::ui::account::local_status(self.mode, &self.diagnostics).is_some(),
                );
                (
                    a.label("关于与报告渠道", "Help and reporting"),
                    vec![
                        text_document(
                            d,
                            a.label("项目与安全报告地址", "Project and security report links"),
                            help,
                            false,
                            t,
                        ),
                        quiet(
                            "feedback-link-note",
                            a.label(
                                "用方向键或翻页键阅读。网址按钮只复制，不打开网页或转交反馈。",
                                "Use arrow keys or Page Up and Page Down to read. Link buttons only copy addresses. They never open a site or send feedback.",
                            ),
                        ),
                    ],
                )
            }
            Page::Draft => {
                let body = d.drafts.shown().unwrap_or_default().to_owned();
                (
                    a.label("本机文字草稿", "Local text draft"),
                    vec![
                        text_document(d, a.label("已保存的原文", "Saved text"), body, true, t),
                        quiet(
                            "feedback-draft-note",
                            a.label(
                                "恢复会替换文字并移除补充信息、截图和错误摘要。删除只移除已保存的草稿。",
                                "Restoring replaces the text and removes optional details, screenshots and error summaries. Deleting only removes the saved draft.",
                            ),
                        ),
                    ],
                )
            }
            Page::Picture => {
                let Some(p) = &d.picture else {
                    return (a.label("截图不可用", "Screenshot unavailable"), Vec::new());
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
                    vec![
                        div()
                            .id(&d.document)
                            .role(Role::Image)
                            .track_focus(&d.document)
                            .aria_label(label.clone())
                            .accessibility_id("feedback-picture")
                            .aria_description(picture_description(
                                a,
                                d.pending_picture,
                                d.enlarged,
                            ))
                            .track_scroll(&d.scroll)
                            .overflow_scroll()
                            .w_full()
                            .flex_none()
                            .h(px((280. * t.ui_scale.max(1.)).round()))
                            .rounded(t.r_sm)
                            .bg(t.bg)
                            .border_1()
                            .border_color(t.line)
                            .focus_visible(move |s| s.border_color(t.accent))
                            .child(image)
                            .into_any_element(),
                        kit::vstack(2.)
                            .flex_none()
                            .child(div().text_size(t.text_sm).child(label))
                            .child(quiet(
                                "feedback-picture-info",
                                a.label(
                                    "仅导出预览像素。已去除元数据，透明区域以白色显示。",
                                    "Only the pixels shown are exported. Metadata is removed. Transparent areas are white.",
                                ),
                            ))
                            .into_any_element(),
                    ],
                )
            }
            Page::Errors(recording) => {
                let (counts, visual) = if let Some(rows) = d
                    .inspected
                    .as_ref()
                    .and_then(|ticket| self.diagnostics.reviewed_counts(ticket))
                {
                    (d.counts.clone(), render_error_counts_table(rows, a, t))
                } else {
                    let empty = if d.inspected.is_some() {
                        a.label(
                            "错误计数已变更，返回后请重新查看。",
                            "Counts changed. Go back and review them again.",
                        )
                    } else {
                        a.label(
                            "本窗口没有可附加的错误计数。",
                            "This window has no error counts to attach.",
                        )
                    };
                    (empty.to_owned(), div().child(empty))
                };
                let [usage, errors] =
                    privacy::services(self.mode, &self.diagnostics).map(|state| status(state, a));
                let services = if a.english() {
                    format!("Usage statistics {usage}. Automatic error reports {errors}.")
                } else {
                    format!("使用统计{usage}。自动错误摘要{errors}。")
                };
                (
                    a.label("本机诊断", "Local diagnostics"),
                    vec![
                        kit::vstack(4.)
                            .flex_none()
                            .child(note(
                                "feedback-recording",
                                privacy::recording_note(recording, a),
                            ))
                            .child(
                                div()
                                    .text_size(t.text_sm)
                                    .line_height(relative(1.5))
                                    .text_color(t.text_dim)
                                    .child(note("feedback-services", services))
                                    .child(note(
                                        "feedback-services-note",
                                        a.label(
                                            "只有下方的类别、代码和次数可由你手动附加。",
                                            "You can attach only the categories, codes and counts below.",
                                        ),
                                    )),
                            )
                            .into_any_element(),
                        kit::divider_h(t).into_any_element(),
                        document(
                            d,
                            a.label("本机错误计数", "Local error counts"),
                            counts,
                            visual,
                            false,
                            t,
                        ),
                    ],
                )
            }
            Page::Privacy => {
                #[cfg(feature = "devtools")]
                if let Some(trial) = &d.rehearsal {
                    let body = trial.document();
                    return (
                        "自动上报演练（仅内存）",
                        vec![document(
                            d,
                            "本机模拟接收方",
                            body.clone(),
                            div()
                                .font_family(t.font_mono)
                                .text_size(t.text_xs)
                                .child(body),
                            true,
                            t,
                        )],
                    );
                }
                let services = privacy::services(self.mode, &self.diagnostics);
                let body = privacy::document(services, a);
                let [u_el, e_el] = [
                    (
                        "feedback-usage",
                        a.label("使用统计", "Usage statistics"),
                        services[0],
                    ),
                    (
                        "feedback-automatic-errors",
                        a.label("自动错误摘要", "Automatic error reports"),
                        services[1],
                    ),
                ]
                .map(|(id, label, st)| service(id, label, st, a, t).into_any_element());
                (
                    a.label("自动上报与隐私", "Automatic reports and privacy"),
                    vec![
                        u_el,
                        e_el,
                        kit::divider_h(t).into_any_element(),
                        text_document(
                            d,
                            a.label(
                                "接收方、留存与字段示例",
                                "Recipient, retention and sample fields",
                            ),
                            body,
                            false,
                            t,
                        ),
                    ],
                )
            }
            Page::Diagnostics => {
                let body = d
                    .review
                    .as_ref()
                    .filter(|r| r.current(&self.diagnostics))
                    .map_or_else(
                        || {
                            a.label(
                                "错误计数已变化，请重新预览。",
                                "Error counts changed. Refresh the preview.",
                            )
                            .to_owned()
                        },
                        |r| r.text().to_owned(),
                    );
                (
                    a.label("离线诊断预览", "Offline diagnostics preview"),
                    vec![
                        text_document(d, a.label("导出文字", "Text to export"), body, true, t),
                        quiet("feedback-output", a.label(
                            "导出到 iris-diagnostics.txt。仅含版本、平台和本窗口错误计数，不读取反馈草稿、截图或日志。不会上传。",
                            "iris-diagnostics.txt includes only the version, platform and error counts for this window. No drafts, screenshots or logs are read. Nothing is uploaded.",
                        )),
                    ],
                )
            }
            Page::Review => {
                let (body, visual) = if let Some(report) = d
                    .review
                    .as_ref()
                    .and_then(|review| review.feedback())
                    .filter(|report| report.current(&self.diagnostics))
                {
                    (
                        report.text().to_owned(),
                        render_review_document(report, &self.diagnostics, a, t),
                    )
                } else {
                    let expired = a.label(
                        "错误摘要已失效，请返回修改后重新预览。",
                        "Error summary expired. Go back and preview again.",
                    );
                    (expired.to_owned(), div().child(expired))
                };
                let mut parts = vec![document(
                    d,
                    a.label("导出文字", "Text to export"),
                    body,
                    visual,
                    true,
                    t,
                )];
                if let Some(p) = &d.picture {
                    parts.push(
                        kit::hstack(12.)
                            .w_full()
                            .flex_none()
                            .child(
                                div()
                                    .id("feedback-included-image")
                                    .accessibility_id("feedback-included-image")
                                    .aria_description(a.label(
                                        "按 Esc 返回编辑，可查看或移除截图。",
                                        "Press Esc to return to editing and inspect or remove the screenshot.",
                                    ))
                                    .role(Role::Image)
                                    .aria_label(picture_name(a, p, false))
                                    .flex_none()
                                    .w(px((128. * t.ui_scale.max(1.)).round()))
                                    .h(px((80. * t.ui_scale.max(1.)).round()))
                                    .rounded(t.r_sm)
                                    .bg(t.bg)
                                    .border_1()
                                    .border_color(t.line)
                                    .child(
                                        img(p.image.clone())
                                            .size_full()
                                            .object_fit(ObjectFit::Contain),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(t.text_sm)
                                    .child(picture_name(a, p, false)),
                            )
                            .into_any_element(),
                    );
                }
                let output = if d.picture.is_some() {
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
                parts.push(
                    kit::vstack(2.)
                        .flex_none()
                        .child(quiet("feedback-output", output))
                        .when(d.storage() == Storage::Written, |v| {
                            v.child(div().text_size(t.text_sm).line_height(relative(1.5)).child(
                                note(
                                    "feedback-revision",
                                    a.label(
                                        "已存在文字草稿。请先查看，返回预览后可选择替换。",
                                        "View the existing draft first. Return to this preview to replace it.",
                                    ),
                                ),
                            ))
                        })
                        .when(
                            matches!(d.storage(), Storage::Empty | Storage::Reviewed),
                            |v| {
                                v.child(quiet(
                                    "feedback-save-note",
                                    a.label(
                                        "草稿只保存正文。补充信息、截图和错误摘要不会写入草稿。",
                                        "Drafts keep only your message. They exclude optional details, screenshots and error summaries.",
                                    ),
                                ))
                            },
                        )
                        .into_any_element(),
                );
                #[cfg(feature = "devtools")]
                if let Some(trial) = &d.trial {
                    parts.push(
                        div()
                            .flex_none()
                            .text_size(t.text_sm)
                            .line_height(relative(1.5))
                            .child(note("feedback-private-trial", trial.description(a)))
                            .into_any_element(),
                    );
                }
                (a.label("反馈预览", "Feedback preview"), parts)
            }
        }
    }

    fn failure_feedback_target(&self) -> Option<(Owner, &FocusHandle)> {
        let focus = self.failure_feedback_focus.as_ref()?;
        (self.player.phase() == Phase::Failed
            && self.message.is_some()
            && !self.modal_open()
            && !self.choosing)
            .then(|| (self.feedback_owner(), focus))
    }

    pub(in crate::ui) fn failure_feedback_button(
        &self,
        t: ThemeTokens,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let (owner, focus) = self.failure_feedback_target()?;
        let label = self.appearance.label("离线反馈", "Offline feedback");
        let origin = focus.clone();
        let button = command_button(
            "media-feedback",
            label,
            focus,
            cx,
            move |view, window, cx| {
                if view.failure_feedback_target() == Some((owner, &origin)) {
                    view.begin_feedback(window, cx);
                }
            },
        );
        Some(
            kit::style_button(
                button,
                ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                t,
            )
            .aria_description(self.appearance.label(
                "无需登录。打开空白反馈，不自动附加文件或错误摘要。",
                "Open a blank report without signing in. No files or errors are attached.",
            ))
            .child(label),
        )
    }

    pub(in crate::ui) fn feedback_overlay(
        &self,
        d: &Feedback,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let a = d.appearance;
        let t = a.tokens();
        let scale = t.ui_scale.max(1.);
        let current = d.owner == self.feedback_owner();
        #[cfg(feature = "devtools")]
        let current =
            current && ((d.rehearsal.is_none() && d.trial.is_none()) || self.is_dev_profile(cx));
        let (title, body) = if current {
            self.feedback_body(d, t, cx)
        } else {
            (
                a.label("反馈已失效", "Feedback expired"),
                vec![
                    div()
                        .text_color(t.danger)
                        .child(a.label(
                            "资料已切换，按 Esc 关闭反馈。",
                            "Profile changed. Press Esc to close feedback.",
                        ))
                        .into_any_element(),
                ],
            )
        };
        let buttons = |at: Place| {
            d.buttons
                .iter()
                .filter(|(cmd, _)| current || matches!(cmd, Command::Back | Command::Cancel))
                .filter(|(cmd, _)| place(*cmd, d) == at)
                .map(|(cmd, focus)| button(d, *cmd, focus, t, cx))
                .collect::<Vec<_>>()
        };
        let mut header = buttons(Place::Header).into_iter();
        let (back, close) = if matches!(d.page, Page::Edit | Page::Diagnostics) {
            (None, header.next())
        } else {
            (header.next(), None)
        };
        let status = (current && !d.status.is_empty()).then(|| {
            div()
                .id("feedback-status")
                .accessibility_id("feedback-status")
                .role(Role::Status)
                .a11y_synthetic_children(|tree| {
                    tree.parent_node().set_live(accesskit::Live::Polite)
                })
                .aria_label(d.status)
                .w_full()
                .text_size(t.text_sm)
                .line_height(relative(1.5))
                .child(d.status)
        });
        let (aside, actions) = (buttons(Place::Aside), buttons(Place::Action));
        // Copying one address or another are equals, so they share an even grid.
        let grid = d.page == Page::Help && d.work.is_none();
        let group = || div().flex().flex_wrap().min_w_0().gap(t.sp_2);
        let footer = (status.is_some() || !aside.is_empty() || !actions.is_empty()).then(|| {
            kit::modal_footer(t)
                .children(status)
                .when(!aside.is_empty(), |v| {
                    v.child(group().mr_auto().children(aside))
                })
                .when(!actions.is_empty(), |v| {
                    v.child(if grid {
                        div()
                            .grid()
                            .grid_cols(2)
                            .w_full()
                            .gap(t.sp_2)
                            .children(actions)
                    } else {
                        group().justify_end().children(actions)
                    })
                })
        });

        kit::modal_backdrop("feedback-backdrop", px(0.), t)
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                kit::modal_card(
                    ("feedback", d.field.entity_id()),
                    title,
                    (560. * scale).round(),
                    (600. * scale).round(),
                    false,
                    t,
                )
                .accessibility_id("feedback-dialog")
                .font_family(t.font_ui)
                .text_size(t.text_md)
                .text_color(t.text)
                .child(kit::modal_header(back, title, None, close, t))
                .child(
                    div()
                        .id("feedback-scroll-body")
                        .flex_shrink_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(px(16.))
                        .flex()
                        .flex_col()
                        .gap(t.sp_3)
                        .children(body),
                )
                .children(footer),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_and_escape_instructions_follow_attachment_consent() {
        let en = Appearance::default().with_english(true);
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

    #[test]
    fn review_rows_use_the_selected_codes_and_counts_without_parsing_prose() {
        use iris_app::diagnostics::{Fault, Scope};
        let mut d = Diagnostics::new(Scope::Normal);
        d.record_error(Fault::Open);
        for _ in 0..12 {
            d.record_error(Fault::Surface);
        }
        for english in [false, true] {
            let author = "本机错误摘要 Local error summary player open abc extra";
            let mut report = FeedbackPreview::new(author, &d).unwrap();
            assert!(report.errors().is_none());
            assert!(report.include_errors_localized(&d, english));
            assert_eq!(report.author(), author);
            let ticket = report.errors().unwrap();
            assert_eq!(
                d.reviewed_counts(ticket),
                Some(&[(Fault::Open, 1), (Fault::Surface, 12)].into())
            );
            assert!(report.text().ends_with("player open 1\nvideo surface 12\n"));
        }
    }
}
