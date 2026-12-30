//! Isolated development preview. The devtools-only Cargo example mounts the
//! same button, command row, slider track, tokens, and kit primitives as the desktop.
#[path = "ui_gallery/check.rs"]
mod check;
#[path = "../src/ui/kit/mod.rs"]
mod kit;
#[cfg(target_os = "macos")]
#[path = "../src/platform/macos_probe.rs"]
mod macos_probe;
#[path = "ui_gallery/model.rs"]
mod model;

use accesskit::ActionData;
use gpui::{
    AccessibleAction, Application, Bounds, Context, Div, FocusHandle, FontWeight, KeyDownEvent,
    MouseButton, Orientation, Pixels, QuitMode, Role, ScrollHandle, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, relative, rgba, size,
};
use kit::{
    Appearance, BadgeTone, BannerTone, ButtonSize, ButtonStyle, ButtonVariant, Change, Glyph,
    IconSize, ListRowStyle, RowDensity, ThemeTokens, UiSize, badge, badge_pill, builtin_themes,
    check_indicator, command_button, divider_h, dock_sep, ellipsis_text, floating_dock, hbetween,
    hstack, icons, input_box, keycap, keycap_hint, panel_header, section_label, segmented_visual,
    status_banner, stepper_frame, stepper_value, style_button, style_icon_button, style_list_row,
    theme_swatch, toggle_indicator, vstack,
};
use model::{Control, Key, LENGTH, STEP, Sample};
use std::{cell::Cell, rc::Rc};

struct Gallery {
    sample: Sample,
    root: FocusHandle,
    controls: Vec<(Control, FocusHandle)>,
    scroll: ScrollHandle,
    unnamed_submit: bool,
}

impl Gallery {
    fn new(a: Appearance, cx: &Context<Self>) -> Self {
        let controls = Control::all()
            .into_iter()
            .map(|id| (id, cx.focus_handle()))
            .collect();
        Self {
            sample: Sample::new(a),
            root: cx.focus_handle(),
            controls,
            scroll: ScrollHandle::new(),
            unnamed_submit: false,
        }
    }

    fn handle(&self, control: Control) -> &FocusHandle {
        &self
            .controls
            .iter()
            .find(|(id, _)| *id == control)
            .expect("registered gallery control")
            .1
    }

    fn focused(&self, window: &Window) -> Option<Control> {
        self.controls
            .iter()
            .find(|(_, f)| f.is_focused(window))
            .map(|(c, _)| *c)
    }

    fn focus(&self, control: Control, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.rows().position(|(id, _)| *id == control) {
            self.scroll.scroll_to_item(index);
        }
        window.focus(self.handle(control), cx);
        cx.notify();
    }

    fn rows(&self) -> impl Iterator<Item = &(Control, FocusHandle)> {
        self.controls.iter().filter(|(control, _)| {
            !matches!(control, Control::Reset | Control::Position | Control::Mute)
        })
    }

    fn action(
        &self,
        control: Control,
    ) -> impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + use<> {
        let origin = self.handle(control).downgrade();
        move |view, window, cx| {
            if origin.upgrade().as_ref() != Some(view.handle(control))
                || !view.sample.activate(control)
            {
                return;
            }
            if matches!(control, Control::Width | Control::Reset) {
                window.resize(size(
                    px(view.sample.width().into()),
                    window.viewport_size().height,
                ));
            }
            if control == Control::Reset {
                *view = Self::new(view.sample.appearance, cx);
                view.focus(Control::Setting(Change::Theme), window, cx);
            } else if let Some(active) = view.focused(window) {
                if !view.sample.state(active).enabled() {
                    view.focus(control, window, cx);
                } else if let Some(index) = view.rows().position(|(id, _)| *id == active) {
                    view.scroll.scroll_to_item(index);
                }
            }
            cx.notify();
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let name = stroke.key.as_str();
        let mods = stroke.modifiers;
        if mods == gpui::Modifiers::secondary_key(cx) && matches!(name, "-" | "=" | "0") {
            if !event.is_held {
                self.sample.appearance.scale(match name {
                    "-" => -1,
                    "=" => 1,
                    _ => 0,
                });
                cx.notify();
            }
        } else {
            if mods.platform || mods.control || mods.alt {
                return;
            }
            let active = self.focused(window).unwrap_or(Control::Reset);
            match self.sample.key(active, name, mods.shift) {
                Some(Key::Focus(control)) => self.focus(control, window, cx),
                Some(Key::Position(seconds)) => {
                    self.sample.set_seconds(seconds.into());
                    cx.notify();
                }
                Some(Key::Close) => window.remove_window(),
                None => return,
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn option(
        &self,
        control: Control,
        focus: &FocusHandle,
        width: f32,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        use Control::*;
        let a = self.sample.appearance;
        let t = a.tokens();
        let state = self.sample.state(control);
        let toggle_label = if state.selected == Some(true) {
            a.label("开启", "On")
        } else {
            a.label("关闭", "Off")
        };
        let (name, hint) = match control {
            Setting(change) => (a.title(change), a.value(change).to_owned()),
            Width => (
                a.label("窗口宽度", "Window width"),
                format!("{width:.0} px"),
            ),
            Floating => (
                a.label("悬浮控制栏", "Floating controls"),
                toggle_label.into(),
            ),
            Account => (a.label("模拟账号", "Mock sign-in"), toggle_label.into()),
            Granted => (a.label("模拟授权", "Mock permission"), toggle_label.into()),
            Busy => (a.label("模拟忙碌", "Mock busy state"), toggle_label.into()),
            Submit => (
                a.label("提交样例", "Submit sample"),
                a.label("仅计数", "Count only").into(),
            ),
            _ => unreachable!("toolbar controls have separate slots"),
        };
        kit::row(
            a,
            kit::Row {
                id: control.id().into(),
                name: name.into(),
                hint: hint.into(),
                state,
            },
            focus,
            cx,
            self.action(control),
        )
        .when(self.unnamed_submit && control == Submit, |v| {
            v.aria_label("")
        })
        .when(control == Control::Width, |v| {
            v.border_t_1().border_color(t.line)
        })
    }

    fn slider(&self, clock: String, cx: &Context<Self>) -> impl IntoElement + use<> {
        let a = self.sample.appearance;
        let t = a.tokens();
        let focus = self.handle(Control::Position);
        let id = Control::Position.id();
        let progress = f32::from(self.sample.seconds) / f32::from(LENGTH);
        let (thumb_w, thumb_h, thumb_r) = t.timeline_thumb_geometry(false);
        let measured = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let hit = measured.clone();
        let origin = focus.clone();
        let mut element = div()
            .on_children_prepainted(move |children, _, _| {
                if let Some(bounds) = children.first() {
                    measured.set(*bounds);
                }
            })
            .id(focus)
            .group(id)
            .accessibility_id(id)
            .track_focus(focus)
            .role(Role::Slider)
            .aria_label(a.label("样例时间轴", "Sample timeline"))
            .aria_description(clock)
            .aria_numeric_value(self.sample.seconds.into())
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(LENGTH.into())
            .aria_numeric_value_step(STEP.into())
            .aria_orientation(Orientation::Horizontal)
            .flex_1()
            .min_w(px(64.))
            .h(t.timeline_hit)
            .flex()
            .items_center()
            .cursor_pointer()
            .border_1()
            .border_color(rgba(0))
            .focus_visible(move |v| v.border_color(t.accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    let bounds = hit.get();
                    let width = f32::from(bounds.size.width);
                    if origin != *view.handle(Control::Position)
                        || !width.is_finite()
                        || width <= 0.
                    {
                        return;
                    }
                    let offset = f32::from(event.position.x - bounds.origin.x);
                    view.sample
                        .set_seconds(f64::from(offset / width) * f64::from(LENGTH));
                    view.focus(Control::Position, window, cx);
                }),
            )
            .child(
                kit::track(a, id, progress, true).child(
                    div()
                        .absolute()
                        .left(relative(progress.clamp(0., 1.)))
                        .ml(px(-thumb_w * 0.5))
                        .top(px(-(thumb_h - f32::from(t.timeline_idle)) * 0.5))
                        .w(px(thumb_w))
                        .h(px(thumb_h))
                        .rounded(thumb_r)
                        .bg(t.timeline_fill),
                ),
            );
        for action in [
            AccessibleAction::SetValue,
            AccessibleAction::Increment,
            AccessibleAction::Decrement,
        ] {
            let weak = cx.weak_entity();
            let origin = focus.clone();
            element = element.on_a11y_action(action, move |data, _, cx| {
                let _ = weak.update(cx, |view, cx| {
                    if origin != *view.handle(Control::Position) {
                        return;
                    }
                    let current = f64::from(view.sample.seconds);
                    let seconds = match (action, data) {
                        (AccessibleAction::SetValue, Some(ActionData::NumericValue(value))) => {
                            *value
                        }
                        (AccessibleAction::Increment, _) => current + f64::from(STEP),
                        (AccessibleAction::Decrement, _) => current - f64::from(STEP),
                        _ => return,
                    };
                    view.sample.set_seconds(seconds);
                    cx.notify();
                });
            });
        }
        element
    }

    /// Non-focusable live visual showcase of the restored Direction C design system.
    /// Reflects live Theme, UiSize, Language, Floating, Granted, Account, and Busy state
    /// without altering focus order or AccessKit control counts.
    fn specimen_panel(&self, a: Appearance, t: ThemeTokens) -> Div {
        let submit_blocked = !self.sample.state(Control::Submit).enabled();
        let active_theme = a.theme_id();
        let active_size = a.ui_size();
        let clock = format!(
            "{:02}:{:02}",
            self.sample.seconds / 60,
            self.sample.seconds % 60
        );

        let swatch_strip = hstack(6.)
            .flex_wrap()
            .children(builtin_themes().into_iter().map(|info| {
                let selected = info.id == active_theme;
                hstack(5.)
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(t.r_sm)
                    .bg(if selected { t.selected } else { t.bg })
                    .border_1()
                    .border_color(if selected { t.accent } else { t.line })
                    .child(theme_swatch(info.window, info.accent, selected, t))
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(if selected { t.text } else { t.text_dim })
                            .whitespace_nowrap()
                            .child(info.display_name(a.english())),
                    )
            }));

        let buttons_row = hstack(6.)
            .flex_wrap()
            .child(
                style_button(
                    div().id("spec-btn-primary"),
                    ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Sm)
                        .disabled(submit_blocked),
                    t,
                )
                .child(a.label("主操作", "Primary")),
            )
            .child(
                style_button(
                    div().id("spec-btn-secondary"),
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                    t,
                )
                .child(a.label("次操作", "Secondary")),
            )
            .child(
                style_button(
                    div().id("spec-btn-ghost"),
                    ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Sm),
                    t,
                )
                .child(a.label("幽灵", "Ghost")),
            )
            .child(
                style_button(
                    div().id("spec-btn-danger"),
                    ButtonStyle::new(ButtonVariant::Danger, ButtonSize::Sm),
                    t,
                )
                .child(a.label("危险", "Danger")),
            )
            .child(
                style_button(
                    div().id("spec-btn-chip"),
                    ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm).selected(true),
                    t,
                )
                .child(a.label("筛选", "Chip")),
            )
            .child(
                style_button(
                    div().id("spec-btn-pill"),
                    ButtonStyle::new(ButtonVariant::Pill, ButtonSize::Sm)
                        .selected(self.sample.floating),
                    t,
                )
                .child(a.label("胶囊", "Pill")),
            )
            .child(style_icon_button(
                div().id("spec-btn-icon"),
                Glyph::Play,
                true,
                true,
                true,
                false,
                t,
            ));

        let size_options = [
            ("S", active_size == UiSize::Small),
            ("M", active_size == UiSize::Standard),
            ("L", active_size == UiSize::Large),
            ("XL", active_size == UiSize::XLarge),
        ];

        let form_strip = vstack(8.)
            .child(
                hstack(10.)
                    .flex_wrap()
                    .child(
                        hstack(6.)
                            .child(toggle_indicator(self.sample.floating, self.sample.busy, t))
                            .child(
                                div()
                                    .text_size(t.text_xs)
                                    .text_color(t.text_muted)
                                    .child(a.label("悬浮", "Float")),
                            ),
                    )
                    .child(
                        hstack(6.)
                            .child(check_indicator(self.sample.granted, t))
                            .child(
                                div()
                                    .text_size(t.text_xs)
                                    .text_color(t.text_muted)
                                    .child(a.label("授权", "Grant")),
                            ),
                    )
                    .child(segmented_visual(&size_options, t))
                    .child(
                        stepper_frame(t)
                            .child(
                                div()
                                    .h(t.control_h_sm)
                                    .px(px(6.))
                                    .border_r_1()
                                    .border_color(t.line)
                                    .flex()
                                    .items_center()
                                    .child(icons::muted(Glyph::Minus, IconSize::Sm, t)),
                            )
                            .child(stepper_value(clock, t))
                            .child(
                                div()
                                    .h(t.control_h_sm)
                                    .px(px(6.))
                                    .border_l_1()
                                    .border_color(t.line)
                                    .flex()
                                    .items_center()
                                    .child(icons::muted(Glyph::Plus, IconSize::Sm, t)),
                            ),
                    ),
            )
            .child(input_box(
                true,
                false,
                false,
                Some(Glyph::Command),
                ellipsis_text(a.label(
                    "输入命令、主题或媒体名称…",
                    "Type a command, theme, or media…",
                ))
                .text_size(t.text_sm)
                .text_color(t.text_dim),
                Some(keycap("⌘P", t).into_any_element()),
                t,
            ));

        let list_and_badges = vstack(6.)
            .child(
                style_list_row(
                    div().id("spec-list-current"),
                    ListRowStyle::new(RowDensity::Standard).current(true),
                    t,
                )
                .child(icons::accent(Glyph::Play, IconSize::Sm, t))
                .child(
                    ellipsis_text("S01E02_DirectorCut_v2.mkv")
                        .flex_1()
                        .text_size(t.text_sm),
                )
                .child(badge_pill("LIVE", true, t)),
            )
            .child(
                hstack(6.)
                    .flex_wrap()
                    .child(badge("4K HDR", BadgeTone::Neutral, t))
                    .child(badge("WCAG AA", BadgeTone::Accent, t))
                    .child(badge(
                        if self.sample.busy { "BUSY" } else { "READY" },
                        if self.sample.busy {
                            BadgeTone::Danger
                        } else {
                            BadgeTone::Muted
                        },
                        t,
                    ))
                    .child(keycap("Space", t))
                    .child(keycap("⇧⌘O", t)),
            );

        let mini_modal = div()
            .w_full()
            .rounded(t.r_md)
            .bg(t.bg)
            .border_1()
            .border_color(t.line_strong)
            .overflow_hidden()
            .child(
                hbetween(8.)
                    .px(px(10.))
                    .py(px(6.))
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        hstack(6.).child(div().size(px(6.)).bg(t.accent)).child(
                            div()
                                .text_size(t.text_xs)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(a.label("弹窗壳预览", "Modal Shell")),
                        ),
                    )
                    .child(icons::muted(Glyph::Close, IconSize::Sm, t)),
            )
            .child(
                hbetween(8.)
                    .px(px(10.))
                    .py(px(6.))
                    .bg(t.surface)
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(a.label("1px 细边与分层表面", "1px hairline & layered surface")),
                    )
                    .child(
                        hstack(4.)
                            .child(
                                style_button(
                                    div().id("spec-modal-cancel"),
                                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Xs),
                                    t,
                                )
                                .child(a.label("取消", "Cancel")),
                            )
                            .child(
                                style_button(
                                    div().id("spec-modal-ok"),
                                    ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Xs),
                                    t,
                                )
                                .child(a.label("确认", "Confirm")),
                            ),
                    ),
            );

        div()
            .w_full()
            .rounded(t.r_md)
            .bg(t.surface)
            .border_1()
            .border_color(t.line_strong)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(panel_header(
                a.label("Direction C 控件样本", "Direction C Kit"),
                Some(a.theme_info().id.into()),
                Some(badge_pill(a.value(Change::Size), true, t).into_any_element()),
                t,
            ))
            .child(
                vstack(10.)
                    .p(t.sp_3)
                    .child(section_label(a.label("内置主题", "Built-in Themes"), t))
                    .child(swatch_strip)
                    .child(divider_h(t))
                    .child(section_label(a.label("按钮与图标", "Buttons & Icons"), t))
                    .child(buttons_row)
                    .child(divider_h(t))
                    .child(section_label(a.label("表单与输入", "Form & Input"), t))
                    .child(form_strip)
                    .child(divider_h(t))
                    .child(section_label(a.label("列表与表面", "Rows & Surfaces"), t))
                    .child(list_and_badges)
                    .child(mini_modal),
            )
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let a = self.sample.appearance;
        let t = a.tokens();
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let height = f32::from(viewport.height);
        let bounds = kit::panel_bounds(width, height);
        let narrow = kit::compact(width, a);
        let show_specimen = !narrow && width >= 760. && height >= 460.;

        let reset_label = a.label("重置样例", "Reset demo");
        let reset = style_button(
            command_button(
                Control::Reset.id(),
                reset_label,
                self.handle(Control::Reset),
                cx,
                self.action(Control::Reset),
            ),
            ButtonStyle::new(
                if narrow {
                    ButtonVariant::Ghost
                } else {
                    ButtonVariant::Secondary
                },
                ButtonSize::Sm,
            ),
            t,
        )
        .child(icons::primary(Glyph::Refresh, IconSize::Sm, t))
        .child(reset_label);

        let (mute_label, mute_glyph) = if self.sample.muted {
            (a.label("取消静音", "Unmute"), Glyph::VolumeMute)
        } else {
            (a.label("静音", "Mute"), Glyph::Volume)
        };
        let mute = style_icon_button(
            command_button(
                Control::Mute.id(),
                mute_label,
                self.handle(Control::Mute),
                cx,
                self.action(Control::Mute),
            ),
            mute_glyph,
            false,
            self.sample.muted,
            true,
            false,
            t,
        );

        let count = self.sample.submissions;
        let status = if a.english() {
            format!("Submissions  {count}")
        } else {
            format!("已提交 {count} 次")
        };
        let status_tone = if self.sample.busy || count > 0 {
            BannerTone::Accent
        } else {
            BannerTone::Info
        };
        let time = self.sample.seconds;
        let clock = format!("{:02}:{:02} / 05:00", time / 60, time % 60);

        let dock_inner = |base: Div| {
            base.child(
                div()
                    .font_family(t.font_mono)
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .whitespace_nowrap()
                    .child(clock.clone()),
            )
            .child(self.slider(clock.clone(), cx))
            .child(dock_sep(t))
            .child(mute)
        };
        let dock = if self.sample.floating {
            div()
                .w_full()
                .flex_none()
                .px(t.sp_4)
                .pb(t.sp_3)
                .flex()
                .justify_center()
                .child(dock_inner(floating_dock(t).w_full().max_w(px(760.))))
        } else {
            dock_inner(
                div()
                    .w_full()
                    .flex_none()
                    .h(t.dock_h)
                    .px(t.sp_3)
                    .bg(t.surface)
                    .border_t_1()
                    .border_color(t.line)
                    .flex()
                    .items_center()
                    .gap(t.sp_3),
            )
        };

        let rows_list = div()
            .id("gallery-rows")
            .role(Role::Group)
            .aria_label(a.label("外观与操作样例", "Appearance and sample actions"))
            .w_full()
            .max_h(px(bounds.height))
            .flex_shrink_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .bg(t.surface)
            .rounded(t.r_md)
            .border_1()
            .border_color(t.line_strong)
            .children(
                self.rows()
                    .map(|(control, handle)| self.option(*control, handle, width, cx)),
            );

        let hint_strip = hstack(10.)
            .w_full()
            .overflow_hidden()
            .child(keycap_hint("Tab", a.label("遍历控件", "Focus"), t))
            .child(keycap_hint("F6", a.label("切换区域", "Regions"), t))
            .child(keycap_hint("Esc", a.label("关闭", "Close"), t));

        let status_el = status_banner("gallery-status", status, status_tone, t);

        let body = if show_specimen {
            let gap = 12.;
            let avail = (width - 32. - gap).max(600.);
            let left_w = (avail * 0.48).clamp(340., 500.);
            let right_w = (avail - left_w).clamp(300., 520.);
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px(t.sp_4)
                .py(t.sp_3)
                .flex()
                .items_start()
                .justify_center()
                .gap(px(gap))
                .child(
                    div()
                        .w(px(left_w))
                        .h_full()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .gap(t.sp_2)
                        .child(hint_strip)
                        .child(rows_list)
                        .child(status_el),
                )
                .child(
                    div()
                        .id("gallery-specimen-scroll")
                        .w(px(right_w))
                        .h_full()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(self.specimen_panel(a, t)),
                )
        } else {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .pt(px(bounds.top.min(12.)))
                .pb(px(8.))
                .gap(t.sp_2)
                .child(div().w(px(bounds.width)).child(hint_strip))
                .child(
                    div()
                        .w(px(bounds.width))
                        .flex_shrink_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(rows_list),
                )
                .child(div().w(px(bounds.width)).child(status_el))
        };

        let theme_info = a.theme_info();
        let header = div()
            .flex()
            .flex_none()
            .h(t.titlebar_h)
            .px(t.sp_3)
            .items_center()
            .gap(t.sp_2)
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .child(div().size(px(6.)).flex_none().bg(t.accent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(t.sp_2)
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child("IRIS"),
                    )
                    .child(div().flex_none().text_color(t.text_faint).child("/"))
                    .child(
                        ellipsis_text("UI Gallery")
                            .flex_1()
                            .text_color(t.text_muted),
                    ),
            )
            .when(!narrow, |v| {
                v.child(theme_swatch(theme_info.window, theme_info.accent, true, t))
                    .child(badge_pill(theme_info.display_name(a.english()), false, t))
                    .child(badge(
                        format!("{width:.0} × {height:.0}"),
                        BadgeTone::Muted,
                        t,
                    ))
            })
            .child(reset);

        div()
            .id(&self.root)
            .track_focus(&self.root)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .font_family(t.font_ui)
            .text_size(t.text_md)
            .bg(t.bg)
            .text_color(t.text)
            .on_key_down(cx.listener(Self::key))
            .child(header)
            .child(body)
            .child(dock)
    }
}

fn application() -> Result<Application, &'static str> {
    #[cfg(target_os = "macos")]
    let platform = Rc::new(gpui_platform_macos::MacPlatform::new(false));
    #[cfg(target_os = "windows")]
    let platform = Rc::new(
        gpui_platform_windows::WindowsPlatform::new(false)
            .map_err(|_| "could not start Windows graphics")?,
    );
    #[cfg(target_os = "linux")]
    let platform = {
        use std::env::var_os;
        if var_os("GPUI_HEADLESS").is_some()
            || ["WAYLAND_DISPLAY", "DISPLAY"]
                .iter()
                .all(|k| var_os(k).is_none_or(|v| v.is_empty()))
        {
            return Err("UI Gallery needs a Wayland or X11 display");
        }
        gpui_platform_linux::current_platform(false)
    };
    Ok(Application::with_platform(platform))
}

fn main() -> Result<(), &'static str> {
    const USAGE: &str = "usage: ui_gallery [--check | --check-a11y | --check-faults | --help]";
    let (check, require_tree) = match std::env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
        [] => (false, false),
        [v] if v == "--check" => (true, false),
        [v] if v == "--check-a11y" => (true, true),
        [v] if v == "--check-faults" => return check::faults::run(),
        [v] if v == "--help" || v == "-h" => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => return Err(USAGE),
    };
    let complete = Rc::new(Cell::new(false));
    let finished = complete.clone();
    application()?
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            let a = kit::install_fonts(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(824.), px(650.)), cx)),
                app_id: Some("io.github.alpenl.iris.next.gallery".into()),
                window_min_size: Some(size(px(430.), px(320.))),
                ..Default::default()
            };
            let opened = cx.open_window(options, move |window, cx| {
                let view = cx.new(|cx| Gallery::new(a, cx));
                let first = view
                    .read(cx)
                    .handle(Control::Setting(Change::Theme))
                    .clone();
                window.focus(&first, cx);
                if check {
                    check::run(view.clone(), finished, require_tree, window);
                } else {
                    finished.set(true);
                }
                view
            });
            cx.spawn(async move |cx| {
                if opened.await.is_err() {
                    if check {
                        eprintln!("iris-ui-gallery failed: window could not open");
                    }
                    cx.update(|cx| cx.quit());
                } else {
                    cx.update(|cx| cx.activate(true));
                }
            })
            .detach();
        });
    if complete.get() {
        Ok(())
    } else {
        Err("UI Gallery did not finish")
    }
}
