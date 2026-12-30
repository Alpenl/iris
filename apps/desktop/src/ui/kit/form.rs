//! Theme-driven Direction C form primitives: toggle switch, checkbox, segmented control,
//! bounded stepper, crisp text-input box wrapper, field headers, and setting cards/rows.
#![allow(dead_code)]

use gpui::{
    AccessibleAction, AnyElement, App, ClickEvent, Context, Div, ElementId, Entity, FocusHandle,
    FontWeight, MouseButton, Role, SharedString, Stateful, Window, div, prelude::*, px,
};

use super::button::{Button, bind_in_row, resolve_action};
use super::icons::{self, Glyph, IconSize};
use super::surface::{section_label, tooltip_view};
use super::tokens::ThemeTokens;
use super::{hbetween, hstack, vstack};

/// Pure visual toggle pill indicator (`on` fills `t.accent`; off uses `t.bg` + `t.line_strong`).
/// Safe to embed inside a single-focus `command_button` row without introducing nested buttons.
pub fn toggle_indicator(on: bool, disabled: bool, t: ThemeTokens) -> Div {
    let track_h = (f32::from(t.control_h_sm) - 4.).max(18.);
    let track_w = (track_h * (38. / 20.)).round();
    let thumb = (track_h - 6.).max(10.);
    div()
        .w(px(track_w))
        .h(px(track_h))
        .p(px(2.))
        .flex_none()
        .flex()
        .items_center()
        .rounded(t.r_md)
        .border_1()
        .when(on, |d| d.justify_end().bg(t.accent).border_color(t.accent))
        .when(!on, |d| {
            d.justify_start().bg(t.bg).border_color(t.line_strong)
        })
        .when(disabled, |d| d.opacity(0.45))
        .child(
            div()
                .size(px(thumb))
                .rounded(t.r_sm)
                .bg(if on { t.on_accent } else { t.text_dim }),
        )
}

fn check_request(
    row: Stateful<Div>,
    t: ThemeTokens,
    checked: bool,
    disabled_reason: Option<SharedString>,
) -> (Stateful<Div>, Option<bool>) {
    let enabled = disabled_reason.is_none();
    let row = row.when_some(disabled_reason, |d, reason| {
        d.aria_description(reason.clone())
            .tooltip(tooltip_view(t, reason, None))
            .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
    });
    resolve_action(row, enabled, !checked)
}

/// Interactive accessible toggle switch (`Role::Switch`, `aria_toggled`, `focus_visible`).
/// Reports the next desired boolean value to `on_change`; disabled switches drop all listeners.
pub fn toggle(
    id: impl Into<SharedString>,
    aria_label: impl Into<SharedString>,
    on: bool,
    disabled_reason: Option<SharedString>,
    focus: Option<&FocusHandle>,
    t: ThemeTokens,
    on_change: impl Fn(&bool, &mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let id = id.into();
    let aria_label = aria_label.into();
    let enabled = disabled_reason.is_none();
    let base = match focus {
        Some(handle) => div().id(handle),
        None => div().id(id.clone()),
    };
    let track_h = (f32::from(t.control_h_sm) - 2.).max(20.);
    let track_w = (track_h * (40. / 22.)).round();
    let thumb = (track_h - 8.).max(10.);
    let row =
        base.accessibility_id(id)
            .role(Role::Switch)
            .aria_label(aria_label)
            .aria_toggled(on.into())
            .when(enabled, |d| {
                d.when_some(focus, |d, h| d.track_focus(h))
                    .focus_visible(move |s| s.border_color(t.text))
            })
            .w(px(track_w))
            .h(px(track_h))
            .p(px(3.))
            .flex_none()
            .flex()
            .items_center()
            .rounded(t.r_md)
            .border_1()
            .when(on, |d| d.justify_end().bg(t.accent).border_color(t.accent))
            .when(!on, |d| {
                d.justify_start().bg(t.bg).border_color(t.line_strong)
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().size(px(thumb)).rounded(t.r_sm).bg(if on {
                t.on_accent
            } else {
                t.text_dim
            }));
    let (row, next) = check_request(row, t, on, disabled_reason);
    let ax_change = next.map(|next| {
        let on_change = on_change.clone();
        move |w: &mut Window, cx: &mut App| on_change(&next, w, cx)
    });
    let click = next
        .map(|next| move |_: &ClickEvent, w: &mut Window, cx: &mut App| on_change(&next, w, cx));
    bind_in_row(row, click).when_some(ax_change, |d, ax| {
        d.on_a11y_action(AccessibleAction::Click, move |_, w, cx| ax(w, cx))
    })
}

/// Pure visual Direction C checkbox square (`t.accent` + `Glyph::Check` when checked).
pub fn check_indicator(checked: bool, t: ThemeTokens) -> Div {
    div()
        .size(t.icon_sm + px(4.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.r_sm)
        .border_1()
        .border_color(if checked { t.accent } else { t.line_strong })
        .bg(if checked { t.accent } else { t.bg })
        .when(checked, |d| {
            d.child(icons::render(Glyph::Check, IconSize::Sm, t.on_accent, t))
        })
}

/// Interactive accessible checkbox (`Role::CheckBox`, `aria_toggled`, `focus_visible`).
pub fn checkbox(
    id: impl Into<SharedString>,
    checked: bool,
    label: impl Into<SharedString>,
    disabled_reason: Option<SharedString>,
    focus: Option<&FocusHandle>,
    t: ThemeTokens,
    on_change: impl Fn(&bool, &mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let id = id.into();
    let label = label.into();
    let enabled = disabled_reason.is_none();
    let base = match focus {
        Some(handle) => div().id(handle),
        None => div().id(id.clone()),
    };
    let row = base
        .accessibility_id(id)
        .role(Role::CheckBox)
        .aria_label(label.clone())
        .aria_toggled(checked.into())
        .when(enabled, |d| {
            d.when_some(focus, |d, h| d.track_focus(h))
                .focus_visible(move |s| s.border_color(t.accent))
        })
        .w_full()
        .px(px(4.))
        .py(px(3.))
        .rounded(t.r_sm)
        .border_1()
        .border_color(gpui::rgba(0))
        .flex()
        .items_center()
        .gap(t.sp_2)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(check_indicator(checked, t))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(t.text_md)
                .text_color(if checked { t.text } else { t.text_muted })
                .child(label),
        );
    let (row, next) = check_request(row, t, checked, disabled_reason);
    let ax_change = next.map(|next| {
        let on_change = on_change.clone();
        move |w: &mut Window, cx: &mut App| on_change(&next, w, cx)
    });
    let click = next
        .map(|next| move |_: &ClickEvent, w: &mut Window, cx: &mut App| on_change(&next, w, cx));
    bind_in_row(row, click).when_some(ax_change, |d, ax| {
        d.on_a11y_action(AccessibleAction::Click, move |_, w, cx| ax(w, cx))
    })
}

/// Appends a trailing visual check indicator to an existing interactive row (`command_button`).
pub fn with_check_indicator(row: Stateful<Div>, checked: bool, t: ThemeTokens) -> Stateful<Div> {
    row.child(check_indicator(checked, t))
}

/// Framed outer container for a horizontal segmented option control.
pub fn segmented_bar(t: ThemeTokens) -> Div {
    div()
        .max_w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .rounded(t.r_md)
        .overflow_hidden()
        .border_1()
        .border_color(t.line_strong)
        .bg(t.bg)
}

/// Decorates an individual segment `Stateful<Div>` inside [`segmented_bar`].
pub fn style_segment(
    el: Stateful<Div>,
    index: usize,
    active: bool,
    disabled: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    let enabled = !disabled;
    el.flex_1()
        .h(t.control_h_sm)
        .px(px(10.))
        .flex()
        .items_center()
        .justify_center()
        .text_size(t.text_sm)
        .whitespace_nowrap()
        .when(index > 0, |d| d.border_l_1().border_color(t.line))
        .when(active, |d| {
            d.bg(t.selected)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
        })
        .when(!active, |d| d.text_color(t.text_dim))
        .when(enabled, |d| {
            d.cursor_pointer()
                .when(!active, |d| {
                    d.hover(move |s| s.bg(t.hover).text_color(t.text))
                })
                .focus_visible(move |s| s.border_1().border_color(t.accent))
        })
        .when(!enabled, |d| d.opacity(0.45).cursor_default())
}

/// Non-interactive visual segmented strip for embedding inside a single-focus cycle button.
pub fn segmented_visual(options: &[(&str, bool)], t: ThemeTokens) -> Div {
    segmented_bar(t).children(options.iter().enumerate().map(|(i, &(label, active))| {
        div()
            .h(px((f32::from(t.control_h_sm) - 2.).max(20.)))
            .px(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .text_size(t.text_xs)
            .whitespace_nowrap()
            .when(i > 0, |d| d.border_l_1().border_color(t.line))
            .when(active, |d| {
                d.bg(t.selected)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
            })
            .when(!active, |d| d.text_color(t.text_faint))
            .child(label.to_owned())
    }))
}

/// Interactive mutually-exclusive segmented control (`Role::Button` + `aria_selected`).
/// Clicking the already-selected option does not dispatch a redundant update.
pub fn segmented<V: 'static, T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(&'static str, T)],
    current: T,
    t: ThemeTokens,
    entity: &Entity<V>,
    on_select: impl Fn(&mut V, T, &mut Window, &mut Context<V>) + Copy + 'static,
) -> Div {
    let weak = entity.downgrade();
    segmented_bar(t).children(options.iter().enumerate().map(|(i, &(label, value))| {
        let active = value == current;
        let weak_click = weak.clone();
        let weak_ax = weak.clone();
        let seg_id = SharedString::from(format!("{id}-{i}"));
        let el = div()
            .id((id, i))
            .accessibility_id(seg_id)
            .role(Role::Button)
            .aria_label(label)
            .aria_selected(active)
            .child(label)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, w, cx| {
                if value != current {
                    let _ = weak_click.update(cx, |this, cx| on_select(this, value, w, cx));
                }
            })
            .on_a11y_action(AccessibleAction::Click, move |_, w, cx| {
                if value != current {
                    let _ = weak_ax.update(cx, |this, cx| on_select(this, value, w, cx));
                }
            });
        style_segment(el, i, active, false, t)
    }))
}

/// Independent enablement of decrease/increase stepper bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepAvailability {
    pub decrease: bool,
    pub increase: bool,
}

impl StepAvailability {
    pub fn between<T: PartialOrd>(value: T, min: T, max: T) -> Self {
        Self {
            decrease: value > min,
            increase: value < max,
        }
    }
}

/// Outer bordered frame for custom or composed steppers (`t.bg` + `1px` `t.line_strong`).
pub fn stepper_frame(t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .rounded(t.r_md)
        .overflow_hidden()
        .border_1()
        .border_color(t.line_strong)
        .bg(t.bg)
}

/// Centered monospace value readout inside [`stepper_frame`].
pub fn stepper_value(display: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .min_w(px(56.))
        .px(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .font_family(t.font_mono)
        .text_size(t.text_sm)
        .text_color(t.text)
        .whitespace_nowrap()
        .child(display.into())
}

/// Bounded numeric stepper with accessible `−` / `+` compact icon buttons (`on_click` +
/// `AccessibleAction::Click`) and monospace value readout.
#[allow(clippy::too_many_arguments)]
pub fn stepper(
    dec_id: impl Into<ElementId>,
    inc_id: impl Into<ElementId>,
    dec_label: impl Into<SharedString>,
    inc_label: impl Into<SharedString>,
    display: impl Into<SharedString>,
    steps: StepAvailability,
    t: ThemeTokens,
    on_dec: impl Fn(&mut Window, &mut App) + Clone + 'static,
    on_inc: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> Div {
    let dec = Button::compact_icon(dec_id, Glyph::Minus, dec_label, t)
        .rounded_none()
        .border_0()
        .border_r_1()
        .border_color(t.line)
        .disabled(!steps.decrease)
        .stop_mouse_down(MouseButton::Left)
        .on_press_in_row(on_dec);
    let inc = Button::compact_icon(inc_id, Glyph::Plus, inc_label, t)
        .rounded_none()
        .border_0()
        .border_l_1()
        .border_color(t.line)
        .disabled(!steps.increase)
        .stop_mouse_down(MouseButton::Left)
        .on_press_in_row(on_inc);
    stepper_frame(t)
        .child(dec)
        .child(stepper_value(display, t))
        .child(inc)
}

/// Bounded stepper paired with an optional leading Reset ghost button (`on_click` +
/// `AccessibleAction::Click`).
#[allow(clippy::too_many_arguments)]
pub fn stepper_with_reset(
    id: &'static str,
    dec_label: impl Into<SharedString>,
    inc_label: impl Into<SharedString>,
    reset_label: impl Into<SharedString>,
    display: impl Into<SharedString>,
    steps: StepAvailability,
    can_reset: bool,
    t: ThemeTokens,
    on_dec: impl Fn(&mut Window, &mut App) + Clone + 'static,
    on_inc: impl Fn(&mut Window, &mut App) + Clone + 'static,
    on_reset: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> Div {
    hstack(6.)
        .when(can_reset, |d| {
            d.child(
                Button::ghost((id, 99usize), reset_label, t)
                    .stop_mouse_down(MouseButton::Left)
                    .on_press(on_reset),
            )
        })
        .child(stepper(
            (id, 0usize),
            (id, 1usize),
            dec_label,
            inc_label,
            display,
            steps,
            t,
            on_dec,
            on_inc,
        ))
}

/// Crisp Direction C empty text-input box frame (`t.bg` + `1px` focus/error/strong border).
/// Callers compose leading icon, input entity (`SingleLine`/`AuthField`), and trailing controls.
pub fn input_frame(focused: bool, has_error: bool, disabled: bool, t: ThemeTokens) -> Div {
    let border = if has_error {
        t.danger
    } else if focused {
        t.accent
    } else {
        t.line_strong
    };
    div()
        .w_full()
        .min_h(t.control_h_md)
        .px(t.sp_2)
        .py(px(4.))
        .flex()
        .items_center()
        .gap(t.sp_2)
        .rounded(t.r_sm)
        .bg(t.bg)
        .border_1()
        .border_color(border)
        .when(disabled, |d| d.opacity(0.45))
}

/// Crisp Direction C text input box wrapper (`leading_icon` -> `content` -> `trailing`).
/// Wraps Iris Next's `SingleLine` or `AuthField` without interfering with IME or AccessKit.
pub fn input_box(
    focused: bool,
    has_error: bool,
    disabled: bool,
    leading_icon: Option<Glyph>,
    content: impl IntoElement,
    trailing: Option<AnyElement>,
    t: ThemeTokens,
) -> Div {
    let icon_color = if has_error {
        t.danger
    } else if focused {
        t.accent
    } else {
        t.text_dim
    };
    input_frame(focused, has_error, disabled, t)
        .when_some(leading_icon, |d, g| {
            d.child(icons::render(g, IconSize::Sm, icon_color, t))
        })
        .child(div().flex_1().min_w(px(0.)).child(content))
        .when_some(trailing, |d, el| d.child(el))
}

/// Field label + optional dim description + optional right-aligned monospace hint.
pub fn field_label_row(
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    hint: Option<SharedString>,
    t: ThemeTokens,
) -> Div {
    let description = description.filter(|d| !d.is_empty());
    let hint = hint.filter(|h| !h.is_empty());
    vstack(2.)
        .w_full()
        .child(
            hbetween(8.)
                .w_full()
                .child(
                    div()
                        .text_size(t.text_md)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(label.into()),
                )
                .when_some(hint, |d, h| {
                    d.child(
                        div()
                            .flex_none()
                            .font_family(t.font_mono)
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .whitespace_nowrap()
                            .child(h),
                    )
                }),
        )
        .when_some(description, |d, desc| {
            d.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(desc),
            )
        })
}

/// Responsive wrapping setting row (`title` + dim `desc` on left, control on right).
pub fn setting_row(
    title: impl Into<SharedString>,
    desc: impl Into<SharedString>,
    control: impl IntoElement,
    t: ThemeTokens,
) -> Div {
    let desc = desc.into();
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(t.sp_4)
        .gap_y(t.sp_2)
        .pb(t.sp_3)
        .border_b_1()
        .border_color(t.line)
        .child(
            div()
                .flex_1()
                .min_w(px(160.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(t.text_md)
                        .text_color(t.text)
                        .child(title.into()),
                )
                .when(!desc.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(t.text_sm)
                            .text_color(t.text_faint)
                            .child(desc),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .max_w_full()
                .child(control),
        )
}

/// Bordered settings section card grouping related setting rows under an optional title.
pub fn setting_card(heading: Option<SharedString>, rows: Vec<AnyElement>, t: ThemeTokens) -> Div {
    vstack(8.)
        .w_full()
        .when_some(heading.filter(|h| !h.is_empty()), |d, h| {
            d.child(section_label(h, t))
        })
        .child(
            vstack(10.)
                .w_full()
                .p(t.sp_3)
                .rounded(t.r_md)
                .bg(t.surface)
                .border_1()
                .border_color(t.line)
                .children(rows),
        )
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui::{CursorStyle, Styled};

    use super::super::tokens::ThemeTokens;
    use super::{StepAvailability, checkbox, input_box, stepper, toggle};

    #[test]
    fn disabled_toggle_and_checkbox_drop_listeners_and_dim_cleanly() {
        let t = ThemeTokens::default();
        for checked in [false, true] {
            let calls = Rc::new(Cell::new(0));
            let c1 = calls.clone();
            let c2 = calls.clone();
            let mut disabled_toggle = toggle(
                "t",
                "Toggle",
                checked,
                Some("Busy".into()),
                None,
                t,
                move |_, _, _| c1.set(c1.get() + 1),
            );
            let mut disabled_cb = checkbox(
                "c",
                checked,
                "Check",
                Some("Locked".into()),
                None,
                t,
                move |_, _, _| c2.set(c2.get() + 1),
            );
            assert_eq!(Rc::strong_count(&calls), 1);
            assert_eq!(disabled_toggle.style().opacity, Some(0.45));
            assert_eq!(
                disabled_toggle.style().mouse_cursor,
                Some(CursorStyle::Arrow)
            );
            assert_eq!(disabled_cb.style().opacity, Some(0.45));
            assert_eq!(disabled_cb.style().mouse_cursor, Some(CursorStyle::Arrow));

            let c3 = calls.clone();
            let mut active_toggle =
                toggle("t2", "Toggle", checked, None, None, t, move |_, _, _| {
                    c3.set(c3.get() + 1)
                });
            // Enabled toggle retains two clones: one for on_click, one for AccessibleAction::Click.
            assert_eq!(Rc::strong_count(&calls), 3);
            assert_eq!(
                active_toggle.style().mouse_cursor,
                Some(CursorStyle::PointingHand)
            );
            assert!(active_toggle.style().opacity.is_none());
        }
    }

    #[test]
    fn stepper_bounds_only_attach_enabled_directions() {
        let t = ThemeTokens::default();
        for (value, dec_ok, inc_ok) in [(0, false, true), (50, true, true), (100, true, false)] {
            let steps = StepAvailability::between(value, 0, 100);
            assert_eq!((steps.decrease, steps.increase), (dec_ok, inc_ok));
            let dec_calls = Rc::new(Cell::new(0));
            let inc_calls = Rc::new(Cell::new(0));
            let d = dec_calls.clone();
            let i = inc_calls.clone();
            let _ = stepper(
                "dec",
                "inc",
                "Decrease",
                "Increase",
                format!("{value}%"),
                steps,
                t,
                move |_, _| d.set(d.get() + 1),
                move |_, _| i.set(i.get() + 1),
            );
            // Each enabled direction retains two clones: on_click + AccessibleAction::Click.
            assert_eq!(Rc::strong_count(&dec_calls), 1 + 2 * usize::from(dec_ok));
            assert_eq!(Rc::strong_count(&inc_calls), 1 + 2 * usize::from(inc_ok));
        }
    }

    #[test]
    fn input_box_switches_border_for_idle_focus_and_error() {
        let t = ThemeTokens::for_theme("daylight");
        let mut idle = input_box(false, false, false, None, "placeholder", None, t);
        let mut focused = input_box(true, false, false, None, "placeholder", None, t);
        let mut errored = input_box(true, true, false, None, "placeholder", None, t);
        assert_eq!(idle.style().border_color, Some(t.line_strong.into()));
        assert_eq!(focused.style().border_color, Some(t.accent.into()));
        assert_eq!(errored.style().border_color, Some(t.danger.into()));
    }
}
