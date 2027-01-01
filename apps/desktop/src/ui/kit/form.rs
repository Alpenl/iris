//! Theme-driven Direction C form primitives: toggle switch, checkbox, segmented control,
//! bounded stepper, crisp text-input box wrapper, and setting cards/rows.
#![allow(dead_code)]

use gpui::{
    AccessibleAction, AnyElement, App, ClickEvent, Context, Div, ElementId, Entity, FocusHandle,
    FontWeight, MouseButton, Role, SharedString, Stateful, Window, div, prelude::*, px, rgba,
};

use super::button::{Button, bind_in_row, resolve_action};
use super::icons::{self, Glyph, IconSize};
use super::surface::{section_label, tooltip_view};
use super::tokens::ThemeTokens;
use super::{hbetween, hstack, vstack};

const FRAME_PAD: f32 = 2.;

fn style_toggle_track<E: Styled + ParentElement + FluentBuilder>(
    el: E,
    track_h: f32,
    ratio: f32,
    pad: f32,
    on: bool,
    t: ThemeTokens,
) -> E {
    let (track_w, thumb) = ((track_h * ratio).round(), (track_h - 6.).max(10.));
    el.w(px(track_w))
        .h(px(track_h))
        .p(px(pad))
        .flex_none()
        .rounded(t.r_md)
        .justify_start()
        .when(on, |d| d.justify_end().bg(t.accent))
        .when(!on, |d| d.bg(t.selected))
        .child(
            div()
                .size(px(thumb))
                .rounded(t.r_xs)
                .bg(if on { t.on_accent } else { t.text_dim }),
        )
}

pub fn toggle_indicator(on: bool, disabled: bool, t: ThemeTokens) -> Div {
    let track_h = (f32::from(t.control_h_sm) - 4.).max(18.);
    style_toggle_track(hstack(0.), track_h, 38. / 20., 3., on, t)
        .when(disabled, |d| d.opacity(0.45))
}

fn bind_toggle_control(
    row: Stateful<Div>,
    t: ThemeTokens,
    checked: bool,
    disabled_reason: Option<SharedString>,
    on_change: impl Fn(&bool, &mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let enabled = disabled_reason.is_none();
    let row = row
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when_some(disabled_reason, |d, r| {
            d.aria_description(r.clone())
                .tooltip(tooltip_view(t, r, None))
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        });
    let (row, next) = resolve_action(row, enabled, !checked);
    let ax_fn = next.map(|n| {
        let cb = on_change.clone();
        move |w: &mut Window, cx: &mut App| cb(&n, w, cx)
    });
    let click =
        next.map(|n| move |_: &ClickEvent, w: &mut Window, cx: &mut App| on_change(&n, w, cx));
    bind_in_row(row, click).when_some(ax_fn, |d, ax| {
        d.on_a11y_action(AccessibleAction::Click, move |_, w, cx| ax(w, cx))
    })
}

fn focusable_role_base(
    id: SharedString,
    role: Role,
    aria_label: SharedString,
    checked: bool,
    enabled: bool,
    focus: Option<&FocusHandle>,
    ring: gpui::Rgba,
) -> Stateful<Div> {
    let base = focus.map_or_else(|| div().id(id.clone()), |h| div().id(h));
    base.accessibility_id(id)
        .role(role)
        .aria_label(aria_label)
        .aria_toggled(checked.into())
        .when(enabled, |d| {
            let d = match focus {
                Some(h) => d.track_focus(h),
                None => d.tab_index(0),
            };
            d.focus_visible(move |s| s.border_color(ring))
        })
}

pub fn toggle(
    id: impl Into<SharedString>,
    aria_label: impl Into<SharedString>,
    on: bool,
    disabled_reason: Option<SharedString>,
    focus: Option<&FocusHandle>,
    t: ThemeTokens,
    on_change: impl Fn(&bool, &mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let track_h = (f32::from(t.control_h_sm) - 2.).max(20.);
    let base = focusable_role_base(
        id.into(),
        Role::Switch,
        aria_label.into(),
        on,
        disabled_reason.is_none(),
        focus,
        t.text,
    )
    .flex()
    .items_center()
    .border_1()
    .border_color(rgba(0));
    let row = style_toggle_track(base, track_h, 40. / 22., 2., on, t);
    bind_toggle_control(row, t, on, disabled_reason, on_change)
}

pub fn check_indicator(checked: bool, t: ThemeTokens) -> Div {
    hstack(0.)
        .size(t.icon_sm + px(4.))
        .flex_none()
        .justify_center()
        .rounded(t.r_xs)
        .border_1()
        .border_color(if checked { t.accent } else { t.line_strong })
        .bg(if checked { t.accent } else { t.bg })
        .when(checked, |d| {
            d.child(icons::render(Glyph::Check, IconSize::Sm, t.on_accent, t))
        })
}

pub fn checkbox(
    id: impl Into<SharedString>,
    checked: bool,
    label: impl Into<SharedString>,
    disabled_reason: Option<SharedString>,
    focus: Option<&FocusHandle>,
    t: ThemeTokens,
    on_change: impl Fn(&bool, &mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let label = label.into();
    let row = focusable_role_base(
        id.into(),
        Role::CheckBox,
        label.clone(),
        checked,
        disabled_reason.is_none(),
        focus,
        t.accent,
    )
    .w_full()
    .px(px(4.))
    .py(px(3.))
    .rounded(t.r_sm)
    .border_1()
    .border_color(rgba(0))
    .flex()
    .items_center()
    .gap(t.sp_2)
    .child(check_indicator(checked, t))
    .child(
        div()
            .flex_1()
            .min_w(px(0.))
            .text_size(t.text_md)
            .text_color(if checked { t.text } else { t.text_muted })
            .child(label),
    );
    bind_toggle_control(row, t, checked, disabled_reason, on_change)
}

pub fn with_check_indicator(row: Stateful<Div>, checked: bool, t: ThemeTokens) -> Stateful<Div> {
    row.child(check_indicator(checked, t))
}

pub fn segmented_bar(t: ThemeTokens) -> Div {
    hstack(0.)
        .max_w_full()
        .flex_wrap()
        .p(px(FRAME_PAD))
        .rounded(t.r_md)
        .bg(t.bg)
}

fn apply_segment_tone<E: Styled + FluentBuilder>(
    el: E,
    active: bool,
    off_ink: gpui::Rgba,
    t: ThemeTokens,
) -> E {
    el.rounded(t.r_sm)
        .justify_center()
        .whitespace_nowrap()
        .when(active, |d| {
            d.bg(t.selected)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
        })
        .when(!active, |d| d.text_color(off_ink))
}

pub fn style_segment(
    el: Stateful<Div>,
    active: bool,
    disabled: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    let base = apply_segment_tone(
        el.flex_1()
            .h(t.control_h_sm - px(2.))
            .px(px(10.))
            .border_1()
            .border_color(rgba(0))
            .flex()
            .items_center()
            .text_size(t.text_sm),
        active,
        t.text_dim,
        t,
    );
    if !disabled {
        base.cursor_pointer()
            .when(!active, |d| {
                d.hover(move |s| s.bg(t.hover).text_color(t.text))
            })
            .focus_visible(move |s| s.border_color(t.accent))
    } else {
        base.opacity(0.45).cursor_default()
    }
}

fn segment_cell(label: &str, active: bool, t: ThemeTokens) -> Div {
    let h = px((f32::from(t.control_h_sm) - 4.).max(18.));
    apply_segment_tone(
        hstack(0.).h(h).px(px(8.)).text_size(t.text_xs),
        active,
        t.text_faint,
        t,
    )
    .child(label.to_owned())
}

pub fn segmented_pick(
    options: &[(&str, bool)],
    t: ThemeTokens,
    pick: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    segmented_bar(t).children(options.iter().enumerate().map(|(i, &(label, active))| {
        let pick = pick.clone();
        segment_cell(label, active, t)
            .id(("segment", i))
            .px(px(6.))
            .when(!active, |d| {
                d.hover(move |s| s.bg(t.hover).text_color(t.text))
            })
            .on_click(move |_, window, cx| {
                pick(i, window, cx);
                cx.stop_propagation();
            })
    }))
}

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
        let (weak_click, weak_ax) = (weak.clone(), weak.clone());
        let el = div()
            .id((id, i))
            .tab_index(0)
            .accessibility_id(SharedString::from(format!("{id}-{i}")))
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
        style_segment(el, active, false, t)
    }))
}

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

pub fn stepper_frame(t: ThemeTokens) -> Div {
    hstack(0.)
        .flex_none()
        .p(px(FRAME_PAD))
        .rounded(t.r_md)
        .bg(t.bg)
}

pub fn stepper_value(display: impl Into<SharedString>, t: ThemeTokens) -> Div {
    hstack(0.)
        .min_w(px(56.))
        .px(px(7.))
        .justify_center()
        .font_family(t.font_mono)
        .text_size(t.text_sm)
        .text_color(t.text)
        .whitespace_nowrap()
        .child(display.into())
}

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
        .disabled(!steps.decrease)
        .stop_mouse_down(MouseButton::Left)
        .on_press_in_row(on_dec);
    let inc = Button::compact_icon(inc_id, Glyph::Plus, inc_label, t)
        .disabled(!steps.increase)
        .stop_mouse_down(MouseButton::Left)
        .on_press_in_row(on_inc);
    stepper_frame(t)
        .child(dec)
        .child(stepper_value(display, t))
        .child(inc)
}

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

pub fn input_frame(focused: bool, has_error: bool, disabled: bool, t: ThemeTokens) -> Div {
    let border = match (has_error, focused) {
        (true, _) => t.danger,
        (_, true) => t.accent,
        _ => t.line_strong,
    };
    hstack(f32::from(t.sp_2))
        .w_full()
        .min_h(t.control_h_md)
        .px(t.sp_2)
        .py(px(4.))
        .rounded(t.r_sm)
        .bg(t.bg)
        .border_1()
        .border_color(border)
        .when(disabled, |d| d.opacity(0.45))
}

pub fn input_box(
    focused: bool,
    has_error: bool,
    disabled: bool,
    leading_icon: Option<Glyph>,
    content: impl IntoElement,
    trailing: Option<AnyElement>,
    t: ThemeTokens,
) -> Div {
    let icon_color = match (has_error, focused) {
        (true, _) => t.danger,
        (_, true) => t.accent,
        _ => t.text_dim,
    };
    input_frame(focused, has_error, disabled, t)
        .when_some(leading_icon, |d, g| {
            d.child(icons::render(g, IconSize::Sm, icon_color, t))
        })
        .child(div().flex_1().min_w(px(0.)).child(content))
        .children(trailing)
}

pub fn setting_row(
    title: impl Into<SharedString>,
    desc: impl Into<SharedString>,
    control: impl IntoElement,
    t: ThemeTokens,
) -> Div {
    let desc = desc.into();
    let label_col = vstack(2.)
        .flex_1()
        .min_w(px(160.))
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
        });
    hbetween(0.)
        .w_full()
        .flex_wrap()
        .gap_x(t.sp_4)
        .gap_y(t.sp_2)
        .py(t.sp_1)
        .child(label_col)
        .child(hstack(0.).flex_shrink_0().max_w_full().child(control))
}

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
                .bg(t.bg)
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
            let (c1, c2) = (calls.clone(), calls.clone());
            let mut dis_tog = toggle(
                "t",
                "Toggle",
                checked,
                Some("Busy".into()),
                None,
                t,
                move |_, _, _| c1.set(c1.get() + 1),
            );
            let mut dis_cb = checkbox(
                "c",
                checked,
                "Check",
                Some("Locked".into()),
                None,
                t,
                move |_, _, _| c2.set(c2.get() + 1),
            );
            assert_eq!(Rc::strong_count(&calls), 1);
            for s in [dis_tog.style(), dis_cb.style()] {
                assert_eq!(
                    (s.opacity, s.mouse_cursor),
                    (Some(0.45), Some(CursorStyle::Arrow))
                );
            }
            let c3 = calls.clone();
            let mut act_tog = toggle("t2", "Toggle", checked, None, None, t, move |_, _, _| {
                c3.set(c3.get() + 1)
            });
            assert_eq!(Rc::strong_count(&calls), 3);
            assert_eq!(
                act_tog.style().mouse_cursor,
                Some(CursorStyle::PointingHand)
            );
            assert!(act_tog.style().opacity.is_none());
        }
    }

    #[test]
    fn stepper_bounds_only_attach_enabled_directions() {
        let t = ThemeTokens::default();
        for (val, dec_ok, inc_ok) in [(0, false, true), (50, true, true), (100, true, false)] {
            let steps = StepAvailability::between(val, 0, 100);
            assert_eq!((steps.decrease, steps.increase), (dec_ok, inc_ok));
            let (dec_c, inc_c) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
            let (d, i) = (dec_c.clone(), inc_c.clone());
            let _ = stepper(
                "dec",
                "inc",
                "Decrease",
                "Increase",
                format!("{val}%"),
                steps,
                t,
                move |_, _| d.set(d.get() + 1),
                move |_, _| i.set(i.get() + 1),
            );
            assert_eq!(Rc::strong_count(&dec_c), 1 + 2 * usize::from(dec_ok));
            assert_eq!(Rc::strong_count(&inc_c), 1 + 2 * usize::from(inc_ok));
        }
    }

    #[test]
    fn input_box_switches_border_for_idle_focus_and_error() {
        let t = ThemeTokens::for_theme("daylight");
        for (foc, err, exp) in [
            (false, false, t.line_strong),
            (true, false, t.accent),
            (true, true, t.danger),
        ] {
            let mut el = input_box(foc, err, false, None, "placeholder", None, t);
            assert_eq!(el.style().border_color, Some(exp.into()));
        }
    }
}
