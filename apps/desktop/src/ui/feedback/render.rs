use super::{Appearance, Command, Desktop, Feedback, Page, Picture, Storage, help, privacy};
use crate::ui::kit::{
    self, BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, ThemeTokens,
    command_button, icons,
};
use gpui::{
    AnyElement, Context, Div, FocusHandle, FontWeight, ObjectFit, Role, SharedString, div, img,
    prelude::*, px, relative,
};
use iris_app::diagnostics::Status;

fn command_visual(cmd: Command, enlarged: bool) -> (ButtonVariant, Option<Glyph>, bool) {
    use Command::*;
    match cmd {
        Review => (ButtonVariant::Primary, Some(Glyph::Preview), false),
        Export => (ButtonVariant::Primary, Some(Glyph::FolderOpen), false),
        Keep => (ButtonVariant::Primary, Some(Glyph::Check), false),
        IncludeErrors => (ButtonVariant::Primary, Some(Glyph::Plus), false),
        Restore => (ButtonVariant::Primary, Some(Glyph::Restore), false),
        Delete | Remove | ClearErrors => (ButtonVariant::Danger, Some(Glyph::DeleteImage), false),
        Help => (ButtonVariant::Secondary, Some(Glyph::Info), false),
        Source | Release | Security | Plugins => {
            (ButtonVariant::Secondary, Some(Glyph::Link), false)
        }
        Copy | CopyErrors => (ButtonVariant::Secondary, Some(Glyph::CopyImage), false),
        Save | Replace => (ButtonVariant::Secondary, Some(Glyph::Bookmark), false),
        ShowDraft => (ButtonVariant::Secondary, Some(Glyph::FilePath), false),
        Retry => (ButtonVariant::Secondary, Some(Glyph::Refresh), false),
        Pick => (ButtonVariant::Secondary, Some(Glyph::Photo), false),
        Inspect => (ButtonVariant::Secondary, Some(Glyph::Preview), false),
        Zoom => (
            ButtonVariant::Secondary,
            Some(if enlarged { Glyph::Fit } else { Glyph::Expand }),
            false,
        ),
        InspectErrors => (ButtonVariant::Secondary, Some(Glyph::Sliders), false),
        DetachErrors => (ButtonVariant::Secondary, Some(Glyph::Close), false),
        Recording(resume) => (
            ButtonVariant::Secondary,
            Some(if resume { Glyph::Play } else { Glyph::Pause }),
            false,
        ),
        Privacy => (ButtonVariant::Secondary, Some(Glyph::Info), false),
        Back | Cancel => (ButtonVariant::Secondary, None, false),
        #[cfg(feature = "devtools")]
        Rehearse(action) => match action.toggled() {
            Some(on) => (ButtonVariant::Chip, None, on),
            None => (ButtonVariant::Primary, Some(Glyph::Play), false),
        },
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
    let (variant, glyph, selected) = command_visual(cmd, d.enlarged);
    let icon_color = match variant {
        ButtonVariant::Primary => t.on_accent,
        ButtonVariant::Danger => t.danger,
        ButtonVariant::Chip if selected => t.accent,
        _ => t.text_dim,
    };
    let button = kit::style_button(
        command_button(id, label, focus, cx, move |view, window, cx| {
            view.feedback_action(&origin, window, cx)
        })
        .when(cmd == Command::Help, |v| {
            v.aria_description(d.appearance.label(
                "查看键盘操作、截图、草稿、离线导出步骤和项目网址。",
                "Find keyboard controls, screenshot, draft and offline export instructions, and project links.",
            ))
        }),
        ButtonStyle::new(variant, ButtonSize::Sm).selected(selected),
        t,
    )
    .when(variant == ButtonVariant::Danger, |v| {
        v.group("feedback-danger")
    })
    .when_some(glyph, |v, g| {
        v.child(
            icons::render(g, IconSize::Sm, icon_color, t).when(
                variant == ButtonVariant::Danger,
                |s| s.group_hover("feedback-danger", move |st| st.text_color(t.bg)),
            ),
        )
    })
    .child(label);
    #[cfg(feature = "devtools")]
    let button = match cmd {
        Command::Rehearse(action) => button.when_some(action.toggled(), |v, on| {
            v.role(Role::Switch)
                .aria_toggled(on.into())
                .aria_description("仅限本机合成数据，关闭立即清除该项待发内容。")
                .child(kit::toggle_indicator(on, false, t))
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
        .px(px(12.))
        .py(px(9.))
        .rounded(t.r_sm)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
        .flex()
        .items_center()
        .justify_between()
        .gap(t.sp_3)
        .child(
            kit::vstack(2.)
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(t.text_md)
                        .text_color(t.text)
                        .child(label),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(reason),
                ),
        )
        .child(
            kit::hstack(8.)
                .flex_none()
                .child(kit::badge(status(state, a), BadgeTone::Muted, t))
                .child(kit::toggle_indicator(on, true, t)),
        )
}

#[derive(Debug, PartialEq, Eq)]
struct ErrorCountRow<'a> {
    category: &'a str,
    code: &'a str,
    count: &'a str,
}

fn parse_error_count_row(line: &str) -> Option<ErrorCountRow<'_>> {
    let mut parts = line.split_whitespace();
    let category = parts.next()?;
    let code = parts.next()?;
    let count = parts.next()?;
    if parts.next().is_some() || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(ErrorCountRow {
        category,
        code,
        count,
    })
}

fn render_error_counts_table(counts: &str, a: Appearance, t: ThemeTokens) -> Div {
    let lines: Vec<&str> = counts
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    kit::vstack(4.)
        .w_full()
        .child(
            kit::hbetween(8.)
                .w_full()
                .pb(px(5.))
                .border_b_1()
                .border_color(t.line)
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child(
                    kit::hstack(10.)
                        .child(div().w(px(76.)).child(a.label("类别", "Category")))
                        .child(div().child(a.label("代码", "Code"))),
                )
                .child(div().child(a.label("次数", "Count"))),
        )
        .children(lines.into_iter().enumerate().map(|(ix, line)| {
            if let Some(row) = parse_error_count_row(line) {
                kit::hbetween(8.)
                    .w_full()
                    .py(px(4.))
                    .when(ix > 0, |r| r.border_t_1().border_color(t.line))
                    .child(
                        kit::hstack(10.)
                            .flex_1()
                            .min_w_0()
                            .child(div().w(px(76.)).flex_none().child(kit::badge(
                                row.category.to_owned(),
                                BadgeTone::Neutral,
                                t,
                            )))
                            .child(
                                kit::ellipsis_text(row.code.to_owned())
                                    .flex_1()
                                    .font_family(t.font_mono)
                                    .text_size(t.text_sm)
                                    .text_color(t.text),
                            ),
                    )
                    .child(kit::badge(row.count.to_owned(), BadgeTone::Accent, t))
            } else {
                div()
                    .w_full()
                    .py(px(3.))
                    .font_family(t.font_mono)
                    .text_size(t.text_sm)
                    .text_color(t.text)
                    .child(line.to_owned())
            }
        }))
}

fn render_review_document(body: &str, a: Appearance, t: ThemeTokens) -> Div {
    let marker = a.label("\n\n本机错误摘要\n", "\n\nLocal error summary\n");
    if let Some((author, summary)) = body.split_once(marker) {
        kit::vstack(10.)
            .w_full()
            .child(
                div()
                    .w_full()
                    .text_size(t.text_md)
                    .line_height(relative(1.45))
                    .text_color(t.text)
                    .child(author.to_owned()),
            )
            .child(kit::divider_h(t))
            .child(
                kit::vstack(6.)
                    .w_full()
                    .child(
                        kit::hstack(6.)
                            .child(div().size(px(5.)).flex_none().bg(t.accent))
                            .child(
                                div()
                                    .text_size(t.text_xs)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text_dim)
                                    .child(a.label("本机错误摘要", "Local error summary")),
                            ),
                    )
                    .child(render_error_counts_table(summary, a, t)),
            )
    } else {
        div()
            .w_full()
            .text_size(t.text_md)
            .line_height(relative(1.45))
            .text_color(t.text)
            .child(body.to_owned())
    }
}

fn page_badge(page: Page, a: Appearance) -> &'static str {
    match page {
        Page::Edit => a.label("离线", "OFFLINE"),
        Page::Review => a.label("预览", "PREVIEW"),
        Page::Draft => a.label("草稿", "DRAFT"),
        Page::Picture => "PNG",
        Page::Errors(_) => a.label("诊断", "LOCAL"),
        Page::Privacy => a.label("隐私", "PRIVACY"),
        Page::Help => a.label("帮助", "HELP"),
    }
}

impl Desktop {
    fn feedback_document(
        &self,
        d: &Feedback,
        title: &'static str,
        body: String,
        content: AnyElement,
        mono: bool,
        t: ThemeTokens,
    ) -> AnyElement {
        let base_h = if matches!(d.page, Page::Help | Page::Privacy) {
            210.
        } else {
            148.
        };
        let height = (base_h * t.ui_scale.max(1.)).round();
        div()
            .id(&d.document)
            .track_focus(&d.document)
            .role(Role::Document)
            .accessibility_id("feedback-body")
            .aria_label(title)
            .aria_value(body)
            .track_scroll(&d.scroll)
            .overflow_scroll()
            .w_full()
            .h(px(height))
            .p(px(12.))
            .rounded(t.r_sm)
            .bg(t.bg)
            .border_1()
            .border_color(t.line)
            .when(mono, |v| v.font_family(t.font_mono))
            .text_size(if mono { t.text_sm } else { t.text_md })
            .line_height(relative(1.45))
            .text_color(t.text)
            .focus_visible(move |s| s.border_color(t.accent))
            .child(content)
            .into_any_element()
    }

    fn feedback_body(&self, d: &Feedback, t: ThemeTokens) -> (&'static str, Div) {
        let a = d.appearance;
        let content = div().w_full().flex().flex_col().gap(px(10.));
        match d.page {
            Page::Edit => {
                let hint = help::retention(d.storage(), a);
                (
                    a.label("帮助与离线反馈", "Help and offline feedback"),
                    content
                        .child(
                            div()
                                .w_full()
                                .px(px(10.))
                                .py(px(8.))
                                .rounded(t.r_sm)
                                .bg(t.bg)
                                .border_1()
                                .border_color(t.line)
                                .flex()
                                .items_center()
                                .gap(t.sp_2)
                                .child(icons::render(Glyph::Info, IconSize::Sm, t.accent, t))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(t.text_sm)
                                        .text_color(t.text_muted)
                                        .child(note("feedback-local", help::local(a))),
                                ),
                        )
                        .child(d.field.clone())
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .child(note("feedback-retention", hint)),
                        )
                        .when_some(d.picture.as_ref(), |v, p| {
                            v.child(
                                div()
                                    .w_full()
                                    .px(px(10.))
                                    .py(px(7.))
                                    .rounded(t.r_sm)
                                    .bg(t.bg)
                                    .border_1()
                                    .border_color(t.line_strong)
                                    .flex()
                                    .items_center()
                                    .gap(t.sp_2)
                                    .child(icons::render(Glyph::Photo, IconSize::Sm, t.accent, t))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(t.text_sm)
                                            .text_color(t.text)
                                            .child(note(
                                                "feedback-selected-picture",
                                                picture_name(a, p, false),
                                            )),
                                    ),
                            )
                        })
                        .when(d.errors.is_some(), |v| {
                            v.child(
                                div()
                                    .w_full()
                                    .px(px(10.))
                                    .py(px(7.))
                                    .rounded(t.r_sm)
                                    .bg(t.bg)
                                    .border_1()
                                    .border_color(t.line_strong)
                                    .flex()
                                    .items_center()
                                    .gap(t.sp_2)
                                    .child(icons::render(
                                        Glyph::Sliders,
                                        IconSize::Sm,
                                        t.accent,
                                        t,
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(t.text_sm)
                                            .text_color(t.text)
                                            .child(note(
                                                "feedback-selected-summary",
                                                a.label(
                                                    "已选本机错误摘要，预览后可返回移除。",
                                                    "Local error summary attached. Return here after previewing to remove it.",
                                                ),
                                            )),
                                    ),
                            )
                        }),
                )
            }
            Page::Help => {
                let help = help::document(
                    d.storage(),
                    a,
                    crate::ui::account::local_status(self.mode, &self.diagnostics).is_some(),
                );
                let visual = div()
                    .w_full()
                    .text_size(t.text_sm)
                    .line_height(relative(1.48))
                    .text_color(t.text)
                    .child(help.clone())
                    .into_any_element();
                (
                    a.label("关于与报告渠道", "Help and reporting"),
                    content
                        .child(self.feedback_document(
                            d,
                            a.label("项目与安全报告地址", "Project and security report links"),
                            help,
                            visual,
                            false,
                            t,
                        ))
                        .child(
                            div()
                                .w_full()
                                .px(px(10.))
                                .py(px(7.))
                                .rounded(t.r_sm)
                                .bg(t.bg)
                                .border_1()
                                .border_color(t.line)
                                .flex()
                                .items_center()
                                .gap(t.sp_2)
                                .child(icons::render(Glyph::Link, IconSize::Sm, t.text_dim, t))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(t.text_xs)
                                        .text_color(t.text_dim)
                                        .child(note(
                                            "feedback-link-note",
                                            a.label(
                                                "用方向键或翻页键阅读。网址按钮只复制，不打开网页或转交反馈。",
                                                "Use arrow keys or Page Up and Page Down to read. Link buttons only copy addresses. They never open a site or send feedback.",
                                            ),
                                        )),
                                ),
                        ),
                )
            }
            Page::Draft => {
                let body = d.drafts.shown().unwrap_or_default().to_owned();
                let visual = div()
                    .w_full()
                    .text_size(t.text_md)
                    .line_height(relative(1.45))
                    .text_color(t.text)
                    .child(body.clone())
                    .into_any_element();
                (
                    a.label("本机文字草稿", "Local text draft"),
                    content
                        .child(self.feedback_document(
                            d,
                            a.label("已保存的原文", "Saved text"),
                            body,
                            visual,
                            false,
                            t,
                        ))
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .child(note(
                                    "feedback-draft-note",
                                    a.label(
                                        "恢复会替换文字并移除已选截图和错误摘要。删除只移除已保存的草稿。",
                                        "Restoring replaces the text and removes attachments. Deleting only removes the saved draft.",
                                    ),
                                )),
                        ),
                )
            }
            Page::Picture => {
                let Some(p) = &d.picture else {
                    return (a.label("截图不可用", "Screenshot unavailable"), content);
                };
                let label = picture_name(a, p, d.pending_picture);
                let kib = p.png.len().div_ceil(1024);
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
                                .aria_description(picture_description(
                                    a,
                                    d.pending_picture,
                                    d.enlarged,
                                ))
                                .track_scroll(&d.scroll)
                                .overflow_scroll()
                                .w_full()
                                .h(px((212. * t.ui_scale.max(1.)).round()))
                                .rounded(t.r_sm)
                                .bg(t.bg)
                                .border_1()
                                .border_color(t.line_strong)
                                .focus_visible(move |s| s.border_color(t.accent))
                                .child(image),
                        )
                        .child(
                            kit::hbetween(8.)
                                .w_full()
                                .flex_wrap()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(t.text_sm)
                                        .text_color(t.text)
                                        .child(label),
                                )
                                .child(
                                    kit::hstack(4.)
                                        .flex_none()
                                        .child(kit::badge(
                                            format!("{} × {}", p.width, p.height),
                                            BadgeTone::Neutral,
                                            t,
                                        ))
                                        .child(kit::badge(
                                            format!("{kib} KiB"),
                                            BadgeTone::Neutral,
                                            t,
                                        ))
                                        .child(kit::badge(
                                            if d.enlarged {
                                                "1:1"
                                            } else {
                                                a.label("适窗", "FIT")
                                            },
                                            BadgeTone::Accent,
                                            t,
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .child(note(
                                    "feedback-picture-info",
                                    a.label(
                                        "仅导出预览像素。已去除元数据，透明区域以白色显示。",
                                        "Only the pixels shown are exported. Metadata is removed. Transparent areas are white.",
                                    ),
                                )),
                        ),
                )
            }
            Page::Errors(recording) => {
                let empty = d.counts.is_empty();
                let counts = if empty {
                    a.label(
                        "本窗口没有可附加的错误计数。",
                        "This window has no error counts to attach.",
                    )
                } else {
                    &d.counts
                };
                let [usage, errors] =
                    privacy::services(self.mode, &self.diagnostics).map(|state| status(state, a));
                let (rec_dot, rec_badge, rec_tone) = match recording {
                    Some(true) => (t.accent, a.label("记录中", "RECORDING"), BadgeTone::Accent),
                    Some(false) => (t.text_dim, a.label("已暂停", "PAUSED"), BadgeTone::Neutral),
                    None => (t.text_faint, a.label("未记录", "OFF"), BadgeTone::Muted),
                };
                let visual = if empty {
                    div()
                        .w_full()
                        .py(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(counts.to_owned())
                        .into_any_element()
                } else {
                    render_error_counts_table(counts, a, t).into_any_element()
                };
                (
                    a.label("本机诊断", "Local diagnostics"),
                    content
                        .child(
                            kit::inset_card(6., t)
                                .child(
                                    kit::hbetween(8.)
                                        .w_full()
                                        .child(
                                            kit::hstack(6.)
                                                .flex_1()
                                                .min_w_0()
                                                .child(
                                                    div().flex_none().size(px(6.)).bg(rec_dot),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_size(t.text_sm)
                                                        .text_color(t.text)
                                                        .child(note(
                                                            "feedback-recording",
                                                            privacy::recording_note(recording, a),
                                                        )),
                                                ),
                                        )
                                        .child(kit::badge(rec_badge, rec_tone, t)),
                                )
                                .child(
                                    div()
                                        .text_size(t.text_xs)
                                        .text_color(t.text_dim)
                                        .child(note(
                                            "feedback-services",
                                            if a.english() {
                                                format!(
                                                    "Usage statistics {usage}. Automatic error reports {errors}."
                                                )
                                            } else {
                                                format!(
                                                    "使用统计{usage}。自动错误摘要{errors}。"
                                                )
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(t.text_xs)
                                        .text_color(t.text_faint)
                                        .child(note(
                                            "feedback-services-note",
                                            a.label(
                                                "只有下方的类别、代码和次数可由你手动附加。",
                                                "You can attach only the categories, codes and counts below.",
                                            ),
                                        )),
                                ),
                        )
                        .child(self.feedback_document(
                            d,
                            a.label("本机错误计数", "Local error counts"),
                            counts.to_owned(),
                            visual,
                            false,
                            t,
                        )),
                )
            }
            Page::Privacy => {
                #[cfg(feature = "devtools")]
                if let Some(trial) = &d.rehearsal {
                    let body = trial.document();
                    let visual = div()
                        .w_full()
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .line_height(relative(1.5))
                        .text_color(t.text)
                        .child(body.clone())
                        .into_any_element();
                    return (
                        "自动上报演练（仅内存）",
                        content.child(self.feedback_document(
                            d,
                            "本机模拟接收方",
                            body,
                            visual,
                            true,
                            t,
                        )),
                    );
                }
                let services = privacy::services(self.mode, &self.diagnostics);
                let body = privacy::document(services, a);
                let visual = div()
                    .w_full()
                    .text_size(t.text_sm)
                    .line_height(relative(1.48))
                    .text_color(t.text)
                    .child(body.clone())
                    .into_any_element();
                (
                    a.label("自动上报与隐私", "Automatic reports and privacy"),
                    content
                        .child(
                            kit::vstack(6.)
                                .w_full()
                                .child(service(
                                    "feedback-usage",
                                    a.label("使用统计", "Usage statistics"),
                                    services[0],
                                    a,
                                    t,
                                ))
                                .child(service(
                                    "feedback-automatic-errors",
                                    a.label("自动错误摘要", "Automatic error reports"),
                                    services[1],
                                    a,
                                    t,
                                )),
                        )
                        .child(self.feedback_document(
                            d,
                            a.label(
                                "接收方、留存与字段示例",
                                "Recipient, retention and sample fields",
                            ),
                            body,
                            visual,
                            false,
                            t,
                        )),
                )
            }
            Page::Review => {
                let body = d
                    .review
                    .as_ref()
                    .map_or_else(String::new, |review| review.report.text().to_owned());
                let (hint, format_tag) = if d.picture.is_some() {
                    (
                        a.label(
                            "导出 iris-feedback.zip，内含以上文字和截图。",
                            "iris-feedback.zip will contain the text and screenshot shown here.",
                        ),
                        "iris-feedback.zip",
                    )
                } else {
                    (
                        a.label(
                            "仅导出以上文字到 iris-feedback.txt。",
                            "Only the text shown here will be exported to iris-feedback.txt.",
                        ),
                        "iris-feedback.txt",
                    )
                };
                let visual = render_review_document(&body, a, t).into_any_element();
                (
                    a.label("反馈预览", "Feedback preview"),
                    content
                        .child(kit::section_header(
                            a.label("核对将导出的内容", "Review export contents"),
                            Some(kit::badge(format_tag, BadgeTone::Accent, t).into_any_element()),
                            t,
                        ))
                        .child(self.feedback_document(
                            d,
                            a.label("导出文字", "Text to export"),
                            body,
                            visual,
                            false,
                            t,
                        ))
                        .when_some(d.picture.as_ref(), |v, p| {
                            let kib = p.png.len().div_ceil(1024);
                            v.child(
                                kit::inset_card(6., t)
                                    .child(
                                        kit::hbetween(8.)
                                            .w_full()
                                            .child(
                                                kit::hstack(6.)
                                                    .child(icons::render(
                                                        Glyph::Photo,
                                                        IconSize::Sm,
                                                        t.accent,
                                                        t,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(t.text_xs)
                                                            .text_color(t.text_muted)
                                                            .child(a.label(
                                                                "已附 PNG 截图",
                                                                "Attached PNG screenshot",
                                                            )),
                                                    ),
                                            )
                                            .child(kit::badge(
                                                format!("{} × {} · {kib} KiB", p.width, p.height),
                                                BadgeTone::Neutral,
                                                t,
                                            )),
                                    )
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
                                            .w_full()
                                            .h(px(88.))
                                            .rounded(t.r_sm)
                                            .bg(t.surface)
                                            .border_1()
                                            .border_color(t.line)
                                            .child(
                                                img(p.image.clone())
                                                    .size_full()
                                                    .object_fit(ObjectFit::Contain),
                                            ),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_muted)
                                .child(note("feedback-output", hint)),
                        )
                        .when(d.storage() == Storage::Written, |v| {
                            v.child(
                                div()
                                    .w_full()
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded(t.r_sm)
                                    .bg(t.accent_tint)
                                    .border_1()
                                    .border_color(t.accent)
                                    .text_size(t.text_xs)
                                    .text_color(t.text)
                                    .child(note(
                                        "feedback-revision",
                                        a.label(
                                            "已存在文字草稿。请先查看，返回预览后可选择替换。",
                                            "View the existing draft first. Return to this preview to replace it.",
                                        ),
                                    )),
                            )
                        })
                        .when(
                            matches!(d.storage(), Storage::Empty | Storage::Reviewed),
                            |v| {
                                v.child(
                                    div()
                                        .text_size(t.text_xs)
                                        .text_color(t.text_dim)
                                        .child(note(
                                            "feedback-save-note",
                                            a.label(
                                                "草稿只保存填写的文字。截图和错误摘要仅随导出保存。",
                                                "Drafts keep only your text. Screenshots and error summaries are saved only on export.",
                                            ),
                                        )),
                                )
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
        let t = a.tokens();
        let scale = t.ui_scale.max(1.);
        let current = d.owner == self.feedback_owner();
        #[cfg(feature = "devtools")]
        let current = current && (d.rehearsal.is_none() || self.is_dev_profile(cx));
        let (title, body) = if current {
            self.feedback_body(d, t)
        } else {
            (
                a.label("反馈已失效", "Feedback expired"),
                div()
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(t.r_sm)
                    .bg(t.danger_tint)
                    .border_1()
                    .border_color(t.danger)
                    .text_size(t.text_sm)
                    .text_color(t.danger)
                    .child(a.label(
                        "资料已切换，按 Esc 关闭反馈。",
                        "Profile changed. Press Esc to close feedback.",
                    )),
            )
        };
        let header_trailing = kit::hstack(6.)
            .flex_none()
            .when(current, |h| {
                h.child(kit::badge(page_badge(d.page, a), BadgeTone::Neutral, t))
            })
            .child(kit::keycap("Esc", t))
            .into_any_element();

        kit::modal_backdrop("feedback-backdrop", px(0.), t)
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                kit::modal_card(
                    ("feedback", d.field.entity_id()),
                    title,
                    (560. * scale).round(),
                    (620. * scale).round(),
                    false,
                    t,
                )
                .max_h(relative(0.96))
                .accessibility_id("feedback-dialog")
                .font_family(t.font_ui)
                .text_size(t.text_md)
                .text_color(t.text)
                .child(kit::modal_header(title, None, Some(header_trailing), t))
                .child(
                    div()
                        .id("feedback-scroll-body")
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(px(14.))
                        .flex()
                        .flex_col()
                        .gap(t.sp_2)
                        .child(body),
                )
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
                            .w_full()
                            .flex_none()
                            .px(px(14.))
                            .py(px(8.))
                            .bg(t.bg)
                            .border_t_1()
                            .border_color(t.line)
                            .flex()
                            .items_center()
                            .gap(t.sp_2)
                            .child(div().flex_none().size(px(6.)).bg(t.accent))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(t.text_sm)
                                    .text_color(t.text_muted)
                                    .child(d.status),
                            ),
                    )
                })
                .child(
                    kit::modal_footer(t).children(
                        d.buttons
                            .iter()
                            .filter(|(cmd, _)| {
                                current || matches!(cmd, Command::Back | Command::Cancel)
                            })
                            .map(|(cmd, focus)| button(d, *cmd, focus, t, cx)),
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

    #[test]
    fn error_count_rows_parse_three_column_diagnostics_and_reject_malformed_lines() {
        assert_eq!(
            parse_error_count_row("player open 1"),
            Some(ErrorCountRow {
                category: "player",
                code: "open",
                count: "1",
            })
        );
        assert_eq!(
            parse_error_count_row("video surface 12"),
            Some(ErrorCountRow {
                category: "video",
                code: "surface",
                count: "12",
            })
        );
        assert_eq!(parse_error_count_row("player open"), None);
        assert_eq!(parse_error_count_row("player open abc"), None);
        assert_eq!(parse_error_count_row("player open 1 extra"), None);
    }
}
