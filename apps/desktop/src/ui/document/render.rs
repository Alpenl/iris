use super::{Action, Desktop, Pane, policy};
use crate::{
    platform::{DRAWS_CAPTION, TITLE_HEIGHT, TITLE_INSET},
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
    AccessibleAction, Context, Div, FocusHandle, FontWeight, MouseButton, MouseDownEvent,
    ObjectFit, Role, ScrollEvent, Stateful, TouchPhase, Window, div, img, prelude::*, px, relative,
    rgba,
};
use iris_app::document::PageTarget;

struct ActionButtonSpec {
    id: String,
    label: String,
    glyph: Option<Glyph>,
    trailing_glyph: Option<Glyph>,
    style: ButtonStyle,
    mono: bool,
}

fn action_button(
    spec: ActionButtonSpec,
    t: ThemeTokens,
    focus: &FocusHandle,
    cx: &Context<Desktop>,
    invoke: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + Clone + 'static,
) -> Stateful<Div> {
    let icon_color = match spec.style.variant {
        ButtonVariant::Primary => t.on_accent,
        ButtonVariant::Danger => t.danger,
        ButtonVariant::Chip if spec.style.selected => t.text,
        ButtonVariant::Secondary if spec.style.selected && spec.style.accent_when_selected => {
            t.accent
        }
        ButtonVariant::Secondary if spec.style.selected => t.text,
        _ => t.text_dim,
    };
    let icon_size = match spec.style.size {
        ButtonSize::Xs | ButtonSize::Sm => IconSize::Sm,
        ButtonSize::Md => IconSize::Md,
    };
    kit::style_button(
        command_button(spec.id, spec.label.clone(), focus, cx, invoke),
        spec.style,
        t,
    )
    .when(spec.mono, |d| d.font_family(t.font_mono))
    .when_some(spec.glyph, |d, g| {
        d.child(icons::render(g, icon_size, icon_color, t))
    })
    .child(spec.label)
    .when_some(spec.trailing_glyph, |d, g| {
        d.child(icons::render(g, icon_size, icon_color, t))
    })
}

struct ControlSpec<'a> {
    id: &'a str,
    label: String,
    glyph: Option<Glyph>,
    trailing_glyph: Option<Glyph>,
    variant: ButtonVariant,
    mono: bool,
    focus: &'a FocusHandle,
    command: Action,
    enabled: bool,
}

impl Pane {
    fn position(
        &self,
        side: &str,
        page: u32,
        count: u32,
        t: ThemeTokens,
        cx: &Context<Desktop>,
    ) -> impl IntoElement + use<> {
        let focus = self.position.clone();
        let ratio = if count > 0 {
            (page as f32 / count as f32).clamp(0., 1.)
        } else {
            0.
        };
        let mut position = div()
            .id(&self.position)
            .track_focus(&self.position)
            .accessibility_id(format!("pdf-{side}-position"))
            .role(Role::Slider)
            .aria_label("页码")
            .aria_description(format!("第 {page} 页，共 {count} 页。输入页码后按回车。"))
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
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(2.))
                    .bg(t.timeline_track)
                    .child(div().h_full().w(relative(ratio)).bg(t.accent)),
            );
        for kind in [
            AccessibleAction::Increment,
            AccessibleAction::Decrement,
            AccessibleAction::SetValue,
        ] {
            let owner = cx.weak_entity();
            let target = self.body.clone();
            position = position.on_a11y_action(kind, move |data, window, cx| {
                let page = match (kind, data) {
                    (AccessibleAction::Increment, _) => PageTarget::Next,
                    (AccessibleAction::Decrement, _) => PageTarget::Previous,
                    (_, Some(ActionData::NumericValue(value))) => {
                        let Some(number) = policy::page_value(*value, count) else {
                            return;
                        };
                        PageTarget::Number(number)
                    }
                    _ => return,
                };
                let _ = owner.update(cx, |host, cx| {
                    host.document_action(&target, Action::Go(page), window, cx)
                });
            });
        }
        position
    }

    fn panel(
        &self,
        index: usize,
        total: usize,
        t: ThemeTokens,
        cx: &Context<Desktop>,
    ) -> impl IntoElement + use<> {
        let (side, name) = if index == 0 {
            ("left", "左侧")
        } else {
            ("right", "右侧")
        };
        let page = self.view.page();
        let control = |spec: ControlSpec<'_>| {
            let body = self.body.clone();
            let enabled = spec.enabled && self.work.is_none();
            let command = spec.command;
            action_button(
                ActionButtonSpec {
                    id: format!("pdf-{side}-{}", spec.id),
                    label: spec.label,
                    glyph: spec.glyph,
                    trailing_glyph: spec.trailing_glyph,
                    style: ButtonStyle::new(spec.variant, ButtonSize::Sm).disabled(!enabled),
                    mono: spec.mono,
                },
                t,
                spec.focus,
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
        let label = page.map_or_else(
            || "PDF".to_owned(),
            |page| format!("第 {} 页，共 {} 页", page.page, page.count),
        );
        let label = if total == 2 {
            format!("{name}，{label}")
        } else {
            label
        };
        enum StatusTone {
            Loading,
            Digits,
            Error,
            Info,
        }
        let status = if self.work.is_some() {
            Some((StatusTone::Loading, "正在显示页面…".into()))
        } else if self.digits.pending()
            && let Some(page) = page
        {
            Some((StatusTone::Digits, self.digits.hint(page.count)))
        } else if let Some((number, reason)) = self.failure {
            Some((StatusTone::Error, format!("第 {number} 页 · {reason}")))
        } else {
            (page.is_some() && self.text.is_none())
                .then(|| (StatusTone::Info, "本页无可读文本，未启用 OCR。".to_owned()))
        };
        let body = self.body.clone();
        let wheel = body.clone();
        let pane_bar = (total == 2).then(|| {
            kit::hbetween(8.)
                .w_full()
                .flex_none()
                .px(t.sp_3)
                .py(px(5.))
                .bg(t.bg)
                .border_b_1()
                .border_color(t.line)
                .child(
                    kit::hstack(6.)
                        .child(div().size(px(6.)).flex_none().bg(if index == 0 {
                            t.accent
                        } else {
                            t.text_faint
                        }))
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text_muted)
                                .child(name),
                        ),
                )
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
            .when_some(page.and(self.image.clone()), |stage, image| {
                stage.child(img(image).size_full().object_fit(ObjectFit::Contain))
            })
            .when(self.work.is_some() && self.image.is_none(), |stage| {
                stage.child(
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
                        .is_some_and(|doc| doc.panes.iter().any(|p| p.body == body))
                    {
                        return;
                    }
                    let focused = body.is_focused(window);
                    window.focus(&body, cx);
                    if focused && event.click_count == 1 {
                        let width = f32::from(window.viewport_size().width) / total as f32;
                        let previous = f32::from(event.position.x) < width * (index as f32 + 0.5);
                        let turn = if previous {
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
        let toolbar = div()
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
            .border_color(t.line)
            .when_some(page, |bar, page| {
                let playing = self.view.playing();
                let (play_label, play_glyph) = if playing {
                    ("暂停", Glyph::Pause)
                } else {
                    ("演示", Glyph::Play)
                };
                let interval = format!("{} 秒", self.view.interval().as_secs());
                bar.child(control(ControlSpec {
                    id: "previous",
                    label: "上页".into(),
                    glyph: Some(Glyph::Prev),
                    trailing_glyph: None,
                    variant: ButtonVariant::Secondary,
                    mono: false,
                    focus: &self.previous,
                    command: Action::Go(PageTarget::Previous),
                    enabled: page.page > 1,
                }))
                .child(self.position(side, page.page, page.count, t, cx))
                .child(control(ControlSpec {
                    id: "next",
                    label: "下页".into(),
                    glyph: None,
                    trailing_glyph: Some(Glyph::Next),
                    variant: ButtonVariant::Secondary,
                    mono: false,
                    focus: &self.next,
                    command: Action::Go(PageTarget::Next),
                    enabled: page.page < page.count,
                }))
                .child(kit::dock_sep(t))
                .child(control(ControlSpec {
                    id: "play",
                    label: play_label.into(),
                    glyph: Some(play_glyph),
                    trailing_glyph: None,
                    variant: ButtonVariant::Primary,
                    mono: false,
                    focus: &self.play,
                    command: Action::Play,
                    enabled: page.count > 1,
                }))
                .child(
                    control(ControlSpec {
                        id: "interval",
                        label: interval,
                        glyph: None,
                        trailing_glyph: None,
                        variant: ButtonVariant::Chip,
                        mono: true,
                        focus: &self.delay,
                        command: Action::Interval,
                        enabled: page.count > 1,
                    })
                    .aria_description("切换自动翻页间隔"),
                )
            })
            .when_some(self.failure, |bar, (number, _)| {
                bar.when(page.is_some(), |b| b.child(kit::dock_sep(t)))
                    .child(control(ControlSpec {
                        id: "retry",
                        label: "重试".into(),
                        glyph: Some(Glyph::Refresh),
                        trailing_glyph: None,
                        variant: ButtonVariant::Primary,
                        mono: false,
                        focus: &self.retry,
                        command: Action::Go(PageTarget::Number(number)),
                        enabled: true,
                    }))
            });
        div()
            .id(if index == 0 { "pdf-left" } else { "pdf-right" })
            .role(Role::Group)
            .aria_label(if total == 2 { name } else { "PDF" })
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .when(index > 0, |v| v.border_l_1().border_color(t.line_strong))
            .children(pane_bar)
            .child(stage)
            .when_some(status, |v, (tone, text)| {
                let (bg, border, dot, fg) = match tone {
                    StatusTone::Error => (t.danger_tint, t.danger, t.danger, t.danger),
                    StatusTone::Digits => (t.accent_tint, t.accent, t.accent, t.text),
                    StatusTone::Loading => (t.surface, t.line, t.accent, t.text_muted),
                    StatusTone::Info => (t.bg, t.line, t.text_faint, t.text_dim),
                };
                v.child(
                    div()
                        .id(if index == 0 {
                            "pdf-left-status"
                        } else {
                            "pdf-right-status"
                        })
                        .role(Role::Status)
                        .accessibility_id(format!("pdf-{side}-status"))
                        .aria_label(text.clone())
                        .w_full()
                        .flex_none()
                        .px(t.sp_3)
                        .py(px(6.))
                        .bg(bg)
                        .border_t_1()
                        .border_color(border)
                        .flex()
                        .items_center()
                        .gap(t.sp_2)
                        .child(div().flex_none().size(px(6.)).bg(dot))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(t.text_xs)
                                .when(matches!(tone, StatusTone::Digits), |d| {
                                    d.font_family(t.font_mono)
                                })
                                .text_color(fg)
                                .child(text),
                        ),
                )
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
        let t = self.appearance.tokens_for_titlebar(TITLE_HEIGHT);
        let action =
            |id: &str,
             label: &str,
             glyph: Glyph,
             selected: bool,
             accent_when_selected: bool,
             focus: &FocusHandle,
             invoke: fn(&mut Desktop, &mut Window, &mut Context<Desktop>)| {
                let owner = doc.owner.clone();
                action_button(
                    ActionButtonSpec {
                        id: id.to_owned(),
                        label: label.to_owned(),
                        glyph: Some(glyph),
                        trailing_glyph: None,
                        style: ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm)
                            .selected(selected)
                            .accent_when_selected(accent_when_selected),
                        mono: false,
                    },
                    t,
                    focus,
                    cx,
                    move |host, window, cx| {
                        if host
                            .document
                            .as_ref()
                            .is_some_and(|doc| doc.owner.same_token(&owner))
                        {
                            invoke(host, window, cx);
                        }
                    },
                )
            };
        let split_open = doc.panes.len() == 2;
        let fullscreen = window.is_fullscreen();
        let header = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(t.sp_2)
            .pl(px(TITLE_INSET))
            .when(!DRAWS_CAPTION, |v| v.pr(px(10.)))
            .h(t.titlebar_h)
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .id("pdf-title")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(t.sp_2)
                    .map(|v| drag_region(v, window))
                    .child(div().size(px(6.)).flex_none().bg(t.accent))
                    .child(icons::render(Glyph::FilePath, IconSize::Sm, t.text_dim, t))
                    .child(
                        kit::ellipsis_text(doc.title.clone())
                            .flex_1()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(t.text_md)
                            .text_color(t.text),
                    )
                    .child(kit::badge("PDF", BadgeTone::Neutral, t))
                    .when(split_open, |d| {
                        d.child(kit::badge("双视图", BadgeTone::Accent, t))
                    }),
            )
            .when(doc.input.is_some(), |v| {
                let split = if split_open { "单视图" } else { "双视图" };
                let (screen, screen_glyph) = if fullscreen {
                    ("退出全屏", Glyph::FullscreenExit)
                } else {
                    ("全屏", Glyph::Fullscreen)
                };
                v.child(action(
                    "pdf-split",
                    split,
                    Glyph::Layers,
                    split_open,
                    true,
                    &doc.split,
                    Self::split_document,
                ))
                .child(action(
                    "pdf-screen",
                    screen,
                    screen_glyph,
                    fullscreen,
                    false,
                    &doc.screen,
                    |_, window, _| window.toggle_fullscreen(),
                ))
            })
            .child(action(
                "pdf-close",
                "关闭",
                Glyph::Close,
                false,
                false,
                &doc.close,
                Self::close_document,
            ))
            .when(DRAWS_CAPTION, |v| {
                v.child(self.window_caption(t, window, cx))
            });
        let opening = doc.opening.is_some();
        let notice = if opening {
            Some("正在打开文档…".into())
        } else {
            doc.message.clone()
        };
        let empty_stage = doc.panes.is_empty();
        Some(
            div()
                .id(&doc.close)
                .role(Role::Dialog)
                .accessibility_id("document-viewer")
                .aria_label(format!("文档查看器，{}", doc.title))
                .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .flex_col()
                .font_family(t.font_ui)
                .text_size(t.text_md)
                .bg(t.bg)
                .text_color(t.text)
                .child(header)
                .when(!empty_stage, |v| {
                    v.when_some(notice.clone(), |v, text| {
                        let (bg, border, dot, fg) = if opening {
                            (t.surface, t.line, t.accent, t.text_muted)
                        } else {
                            (t.danger_tint, t.danger, t.danger, t.danger)
                        };
                        v.child(
                            div()
                                .id("document-message")
                                .role(Role::Status)
                                .aria_label(text.clone())
                                .w_full()
                                .flex_none()
                                .px(px(14.))
                                .py(t.sp_2)
                                .bg(bg)
                                .border_b_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .gap(t.sp_2)
                                .child(div().flex_none().size(px(6.)).bg(dot))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(t.text_sm)
                                        .text_color(fg)
                                        .child(text),
                                ),
                        )
                    })
                    .child(
                        div().flex().flex_1().min_h_0().children(
                            doc.panes
                                .iter()
                                .enumerate()
                                .map(|(i, pane)| pane.panel(i, doc.panes.len(), t, cx)),
                        ),
                    )
                })
                .when(empty_stage, |v| {
                    v.child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .p(t.sp_4)
                            .when_some(notice, |stage, text| {
                                let (border, dot, fg) = if opening {
                                    (t.line_strong, t.accent, t.text_muted)
                                } else {
                                    (t.danger, t.danger, t.text)
                                };
                                stage.child(
                                    div()
                                        .id("document-message")
                                        .role(Role::Status)
                                        .aria_label(text.clone())
                                        .w(px(520.))
                                        .max_w(relative(0.94))
                                        .p(t.sp_4)
                                        .rounded(t.r_lg)
                                        .bg(t.surface)
                                        .border_1()
                                        .border_color(border)
                                        .shadow(t.popover_shadow())
                                        .flex()
                                        .flex_col()
                                        .gap(t.sp_2)
                                        .child(
                                            kit::hstack(8.)
                                                .child(div().flex_none().size(px(6.)).bg(dot))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_size(t.text_md)
                                                        .text_color(fg)
                                                        .child(text),
                                                ),
                                        )
                                        .child(
                                            kit::hstack(6.)
                                                .pt(px(2.))
                                                .child(kit::keycap("Esc", t))
                                                .child(
                                                    div()
                                                        .text_size(t.text_xs)
                                                        .text_color(t.text_faint)
                                                        .child("关闭查看器"),
                                                ),
                                        ),
                                )
                            }),
                    )
                }),
        )
    }
}
