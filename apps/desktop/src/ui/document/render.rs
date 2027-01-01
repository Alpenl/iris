use super::{Action, Desktop, Pane, policy};
use crate::{
    platform::{DRAWS_CAPTION, TITLE_INSET},
    ui::{
        kit::{
            self, BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, ThemeTokens,
            command_button, icons,
        },
        titlebar::drag_region,
    },
};
use accesskit::ActionData;
use gpui::{
    AccessibleAction, AnyElement, Context, Div, FocusHandle, FontWeight, MouseButton,
    MouseDownEvent, ObjectFit, Pixels, Rgba, Role, ScrollEvent, SharedString, Stateful, TouchPhase,
    Window, div, img, prelude::*, px, relative, rgba,
};
use iris_app::document::PageTarget;

fn status_strip(
    id: &'static str,
    a11y_id: Option<String>,
    text: SharedString,
    [bg, border, dot, fg]: [Rgba; 4],
    (top_border, mono): (bool, bool),
    [px_pad, py_pad, text_size]: [Pixels; 3],
    t: ThemeTokens,
) -> Stateful<Div> {
    let text_el = div()
        .flex_1()
        .min_w_0()
        .text_size(text_size)
        .when(mono, |d| d.font_family(t.font_mono))
        .text_color(fg)
        .child(text.clone());
    let el = kit::hstack(8.)
        .id(id)
        .role(Role::Status)
        .when_some(a11y_id, |d, aid| d.accessibility_id(aid))
        .aria_label(text)
        .w_full()
        .flex_none()
        .px(px_pad)
        .py(py_pad)
        .bg(bg)
        .border_color(border)
        .child(div().flex_none().size(px(6.)).bg(dot))
        .child(text_el);
    if top_border {
        el.border_t_1()
    } else {
        el.border_b_1()
    }
}

fn doc_button(
    (id, label): (impl Into<SharedString>, impl Into<SharedString>),
    (glyph, trailing_glyph): (Option<Glyph>, Option<Glyph>),
    (style, mono): (ButtonStyle, bool),
    t: ThemeTokens,
    focus: &FocusHandle,
    cx: &Context<Desktop>,
    invoke: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + Clone + 'static,
) -> Stateful<Div> {
    let label = label.into();
    let icon_color = match style.variant {
        ButtonVariant::Primary => t.on_accent,
        ButtonVariant::Danger => t.danger,
        _ if style.selected => t.text,
        _ => t.text_dim,
    };
    let icon_size = match style.size {
        ButtonSize::Xs | ButtonSize::Sm => IconSize::Sm,
        ButtonSize::Md => IconSize::Md,
    };
    kit::style_button(
        command_button(id, label.clone(), focus, cx, invoke),
        style,
        t,
    )
    .when(mono, |d| d.font_family(t.font_mono))
    .when_some(glyph, |d, g| {
        d.child(icons::render(g, icon_size, icon_color, t))
    })
    .child(label)
    .when_some(trailing_glyph, |d, g| {
        d.child(icons::render(g, icon_size, icon_color, t))
    })
}

impl Pane {
    fn position(
        &self,
        side: &str,
        page: u32,
        count: u32,
        a: kit::Appearance,
        t: ThemeTokens,
        cx: &Context<Desktop>,
    ) -> impl IntoElement + use<> {
        let focus = self.position.clone();
        let ratio = if count > 0 {
            (page as f32 / count as f32).clamp(0., 1.)
        } else {
            0.
        };
        let desc = if a.english() {
            format!("Page {page} of {count}. Enter a page number and press Enter.")
        } else {
            format!("第 {page} 页，共 {count} 页。输入页码后按回车。")
        };
        let progress = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(px(2.))
            .bg(t.timeline_track)
            .child(div().h_full().w(relative(ratio)).bg(t.accent));
        let mut position = div()
            .id(&self.position)
            .track_focus(&self.position)
            .accessibility_id(format!("pdf-{side}-position"))
            .role(Role::Slider)
            .aria_label(a.label("页码", "Page"))
            .aria_description(desc)
            .aria_numeric_value(f64::from(page))
            .aria_min_numeric_value(1.)
            .aria_max_numeric_value(f64::from(count))
            .aria_numeric_value_step(1.)
            .relative()
            .flex_none()
            .h(t.control_h_sm)
            .min_w(px(80.))
            .px(px(10.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.r_sm)
            .overflow_hidden()
            .bg(t.bg)
            .border_1()
            .border_color(t.line_strong)
            .font_family(t.font_mono)
            .text_size(t.text_sm)
            .text_color(t.text)
            .cursor_pointer()
            .hover(move |s| s.bg(t.hover))
            .focus_visible(move |s| s.border_color(t.accent))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.focus(&focus, cx)
            })
            .child(format!("{page} / {count}"))
            .child(progress);
        for kind in [
            AccessibleAction::Increment,
            AccessibleAction::Decrement,
            AccessibleAction::SetValue,
        ] {
            let (owner, target) = (cx.weak_entity(), self.body.clone());
            position = position.on_a11y_action(kind, move |data, window, cx| {
                let to = match (kind, data) {
                    (AccessibleAction::Increment, _) => PageTarget::Next,
                    (AccessibleAction::Decrement, _) => PageTarget::Previous,
                    (_, Some(ActionData::NumericValue(v))) => {
                        let Some(n) = policy::page_value(*v, count) else {
                            return;
                        };
                        PageTarget::Number(n)
                    }
                    _ => return,
                };
                let _ = owner.update(cx, |host, cx| {
                    host.document_action(&target, Action::Go(to), window, cx)
                });
            });
        }
        position
    }

    fn panel(
        &self,
        index: usize,
        total: usize,
        a: kit::Appearance,
        t: ThemeTokens,
        cx: &Context<Desktop>,
    ) -> impl IntoElement + use<> {
        let (side, name) = if index == 0 {
            ("left", "左侧")
        } else {
            ("right", "右侧")
        };
        let page = self.view.page();
        let control = |id: &str,
                       label: SharedString,
                       icons: (Option<Glyph>, Option<Glyph>),
                       (variant, mono, enabled): (ButtonVariant, bool, bool),
                       focus: &FocusHandle,
                       command: Action| {
            let body = self.body.clone();
            let enabled = enabled && self.work.is_none();
            doc_button(
                (format!("pdf-{side}-{id}"), label),
                icons,
                (
                    ButtonStyle::new(variant, ButtonSize::Sm).disabled(!enabled),
                    mono,
                ),
                t,
                focus,
                cx,
                move |host, window, cx| {
                    if enabled {
                        host.document_action(&body, command, window, cx);
                    }
                },
            )
            .when(!enabled, |b| {
                b.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
        };
        let base_label = page.map_or_else(
            || "PDF".to_owned(),
            |p| format!("第 {} 页，共 {} 页", p.page, p.count),
        );
        let label = if total == 2 {
            format!("{name}，{base_label}")
        } else {
            base_label
        };
        let status: Option<([Rgba; 4], bool, SharedString)> = if self.work.is_some() {
            Some((
                [t.surface, t.line, t.accent, t.text_muted],
                false,
                "正在显示页面…".into(),
            ))
        } else if self.digits.pending()
            && let Some(p) = page
        {
            Some((
                [t.accent_tint, t.accent, t.accent, t.text],
                true,
                self.digits.hint(p.count).into(),
            ))
        } else if let Some((num, reason)) = self.failure {
            Some((
                [t.danger_tint, t.danger, t.danger, t.danger],
                false,
                format!("第 {num} 页 · {reason}").into(),
            ))
        } else {
            (page.is_some() && self.text.is_none()).then(|| {
                (
                    [t.bg, t.line, t.text_faint, t.text_dim],
                    false,
                    "本页无可读文本，未启用 OCR。".into(),
                )
            })
        };
        let (body, wheel) = (self.body.clone(), self.body.clone());
        let pane_bar = (total == 2).then(|| {
            let dot =
                div()
                    .size(px(6.))
                    .flex_none()
                    .bg(if index == 0 { t.accent } else { t.text_faint });
            let side_lbl = div()
                .text_size(t.text_xs)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_muted)
                .child(name);
            kit::hbetween(8.)
                .w_full()
                .flex_none()
                .px(t.sp_3)
                .py(px(5.))
                .bg(t.bg)
                .border_b_1()
                .border_color(t.line)
                .child(kit::hstack(6.).child(dot).child(side_lbl))
                .when_some(page, |bar, p| {
                    bar.child(kit::badge(
                        format!("{} / {}", p.page, p.count),
                        BadgeTone::Neutral,
                        t,
                    ))
                })
        });
        let stage = div()
            .id(&self.body)
            .track_focus(&self.body)
            .role(Role::Document)
            .accessibility_id(format!("pdf-{side}-page"))
            .aria_label(label)
            .aria_description(
                "左右键翻页，Home 到首页，End 到末页。输入页码后按回车，空格切换演示。",
            )
            .when_some(page.and(self.text.clone()), |area, text| {
                area.aria_value(text)
            })
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .px(t.sp_4)
            .py(t.sp_3)
            .bg(t.bg)
            .border_1()
            .border_color(rgba(0))
            .focus_visible(move |s| s.border_color(t.accent))
            .when_some(page.and(self.image.clone()), |s, image| {
                s.child(img(image).size_full().object_fit(ObjectFit::Contain))
            })
            .when(self.work.is_some() && self.image.is_none(), |s| {
                s.child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child("正在显示页面…"),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |host, event: &MouseDownEvent, window, cx| {
                    if !host
                        .document
                        .as_ref()
                        .is_some_and(|d| d.panes.iter().any(|p| p.body == body))
                    {
                        return;
                    }
                    let focused = body.is_focused(window);
                    window.focus(&body, cx);
                    if focused && event.click_count == 1 {
                        let w = f32::from(window.viewport_size().width) / total as f32;
                        let turn = if f32::from(event.position.x) < w * (index as f32 + 0.5) {
                            PageTarget::Previous
                        } else {
                            PageTarget::Next
                        };
                        host.document_action(&body, Action::Go(turn), window, cx);
                    }
                }),
            )
            .on_scroll(cx.listener(move |host, event: &ScrollEvent, window, cx| {
                let delta = f32::from(event.delta.pixel_delta(px(20.)).y);
                if event.touch_phase == TouchPhase::Cancelled
                    || event.control
                    || event.platform
                    || event.shift
                    || !delta.is_finite()
                    || delta.abs() < 10.
                {
                    return;
                }
                let turn = if delta > 0. {
                    PageTarget::Previous
                } else {
                    PageTarget::Next
                };
                host.document_action(&wheel, Action::Go(turn), window, cx);
                cx.stop_propagation();
            }));

        let mut toolbar = div()
            .w_full()
            .min_h(t.dock_h)
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .px(t.sp_3)
            .py(px(6.))
            .bg(t.surface)
            .border_t_1()
            .border_color(t.line);
        if let Some(p) = page {
            let (play_lbl, play_glyph) = if self.view.playing() {
                ("暂停", Glyph::Pause)
            } else {
                ("演示", Glyph::Play)
            };
            let multi = p.count > 1;
            let interval_btn = control(
                "interval",
                format!("{} 秒", self.view.interval().as_secs()).into(),
                (None, None),
                (ButtonVariant::Chip, true, multi),
                &self.delay,
                Action::Interval,
            )
            .aria_description("切换自动翻页间隔");
            toolbar = toolbar
                .child(control(
                    "previous",
                    "上页".into(),
                    (Some(Glyph::Prev), None),
                    (ButtonVariant::Secondary, false, p.page > 1),
                    &self.previous,
                    Action::Go(PageTarget::Previous),
                ))
                .child(self.position(side, p.page, p.count, a, t, cx))
                .child(control(
                    "next",
                    "下页".into(),
                    (None, Some(Glyph::Next)),
                    (ButtonVariant::Secondary, false, p.page < p.count),
                    &self.next,
                    Action::Go(PageTarget::Next),
                ))
                .child(kit::dock_sep(t))
                .child(control(
                    "play",
                    play_lbl.into(),
                    (Some(play_glyph), None),
                    (ButtonVariant::Primary, false, multi),
                    &self.play,
                    Action::Play,
                ))
                .child(interval_btn);
        }
        if let Some((num, _)) = self.failure {
            toolbar = toolbar
                .when(page.is_some(), |b| b.child(kit::dock_sep(t)))
                .child(control(
                    "retry",
                    "重试".into(),
                    (Some(Glyph::Refresh), None),
                    (ButtonVariant::Primary, false, true),
                    &self.retry,
                    Action::Go(PageTarget::Number(num)),
                ));
        }
        kit::vstack(0.)
            .id(if index == 0 { "pdf-left" } else { "pdf-right" })
            .role(Role::Group)
            .aria_label(if total == 2 { name } else { "PDF" })
            .flex_1()
            .min_w_0()
            .when(index > 0, |v| v.border_l_1().border_color(t.line_strong))
            .children(pane_bar)
            .child(stage)
            .when_some(status, |v, (colors, mono, text)| {
                v.child(status_strip(
                    if index == 0 {
                        "pdf-left-status"
                    } else {
                        "pdf-right-status"
                    },
                    Some(format!("pdf-{side}-status")),
                    text,
                    colors,
                    (true, mono),
                    [t.sp_3, px(6.), t.text_xs],
                    t,
                ))
            })
            .child(toolbar)
    }
}

impl Desktop {
    pub(in crate::ui) fn document_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let doc = self.document.as_ref()?;
        let a = self.appearance;
        let t = a.tokens();
        let action =
            |id: &'static str,
             label: &'static str,
             glyph: Glyph,
             selected: bool,
             focus: &FocusHandle,
             invoke: fn(&mut Desktop, &mut Window, &mut Context<Desktop>)| {
                let owner = doc.owner.clone();
                doc_button(
                    (id, label),
                    (Some(glyph), None),
                    (
                        ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm)
                            .selected(selected),
                        false,
                    ),
                    t,
                    focus,
                    cx,
                    move |host, window, cx| {
                        if host
                            .document
                            .as_ref()
                            .is_some_and(|d| d.owner.same_token(&owner))
                        {
                            invoke(host, window, cx);
                        }
                    },
                )
            };
        let (split_open, fullscreen) = (doc.panes.len() == 2, window.is_fullscreen());
        let title_drag = drag_region(
            kit::hstack(8.).id("pdf-title").flex_1().min_w_0().h_full(),
            window,
        )
        .child(
            kit::ellipsis_text(doc.title.clone())
                .flex_1()
                .font_weight(FontWeight::MEDIUM)
                .text_size(t.text_md)
                .text_color(t.text),
        );
        let mut header = kit::hstack(8.)
            .flex_none()
            .pl(px(TITLE_INSET))
            .when(!DRAWS_CAPTION, |v| v.pr(px(10.)))
            .h(t.titlebar_h)
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .child(title_drag);
        if doc.input.is_some() {
            let (scr_lbl, scr_glyph) = if fullscreen {
                ("退出全屏", Glyph::FullscreenExit)
            } else {
                ("全屏", Glyph::Fullscreen)
            };
            header = header
                .child(action(
                    "pdf-split",
                    if split_open { "单视图" } else { "双视图" },
                    Glyph::Layers,
                    split_open,
                    &doc.split,
                    Self::split_document,
                ))
                .child(action(
                    "pdf-screen",
                    scr_lbl,
                    scr_glyph,
                    fullscreen,
                    &doc.screen,
                    |_, window, _| window.toggle_fullscreen(),
                ));
        }
        header = header
            .child(action(
                "pdf-close",
                "关闭",
                Glyph::Close,
                false,
                &doc.close,
                Self::close_document,
            ))
            .when(DRAWS_CAPTION, |v| {
                v.child(self.window_caption(t, window, cx))
            });

        let opening = doc.opening.is_some();
        let notice: Option<SharedString> = if opening {
            Some("正在打开文档…".into())
        } else {
            doc.message.clone()
        };
        let stage_body: AnyElement = if doc.panes.is_empty() {
            let card = notice.map(|text| {
                kit::vstack(8.)
                    .id("document-message")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .w(px(520.))
                    .max_w(relative(0.94))
                    .p(t.sp_4)
                    .rounded(t.r_lg)
                    .bg(t.surface)
                    .border_1()
                    .border_color(t.line_strong)
                    .shadow(t.popover_shadow())
                    .child(
                        div()
                            .text_size(t.text_md)
                            .text_color(if opening { t.text_muted } else { t.text })
                            .child(text),
                    )
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child("按 Esc 关闭查看器。"),
                    )
            });
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .p(t.sp_4)
                .children(card)
                .into_any_element()
        } else {
            let colors = if opening {
                [t.surface, t.line, t.accent, t.text_muted]
            } else {
                [t.danger_tint, t.danger, t.danger, t.danger]
            };
            kit::vstack(0.)
                .flex_1()
                .min_h_0()
                .when_some(notice, |v, text| {
                    v.child(status_strip(
                        "document-message",
                        None,
                        text,
                        colors,
                        (false, false),
                        [px(14.), t.sp_2, t.text_sm],
                        t,
                    ))
                })
                .child(
                    div().flex().flex_1().min_h_0().children(
                        doc.panes
                            .iter()
                            .enumerate()
                            .map(|(i, p)| p.panel(i, doc.panes.len(), a, t, cx)),
                    ),
                )
                .into_any_element()
        };

        Some(
            kit::vstack(0.)
                .id(&doc.close)
                .role(Role::Dialog)
                .accessibility_id("document-viewer")
                .aria_label(format!("文档查看器，{}", doc.title))
                .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                .absolute()
                .inset_0()
                .occlude()
                .font_family(t.font_ui)
                .text_size(t.text_md)
                .bg(t.bg)
                .text_color(t.text)
                .child(header)
                .child(stage_body),
        )
    }
}
