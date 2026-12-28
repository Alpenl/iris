//! Reusable form controls (`setting_row`, `toggle`, `checkbox`, `segmented`, `stepper_for`)
//! backed by [`ThemeTokens`] radii and colors, decoupled from any concrete root view.

use gpui::{
    App, ClickEvent, Context, Div, ElementId, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Rgba, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_core::locale::UiLocale;

use super::button::{bind_in_row, resolve_action};
use super::{Button, ButtonSize, ButtonVariant, icon, text_label};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

pub(in crate::ui) fn setting_row(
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
        .gap_x(px(16.))
        .gap_y(px(8.))
        .pb(px(12.))
        .border_b_1()
        .border_color(t.line)
        .child(
            div()
                .flex_1()
                .min_w(px(160.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(text_label(title.into(), t.text_md, t.text))
                .when(!desc.is_empty(), |d| {
                    d.child(text_label(desc, t.text_sm, t.text_faint))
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

/// Compact framed action/chip button (`active = true` highlights `t.accent` border).
pub(in crate::ui) fn chip_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    t: ThemeTokens,
) -> Button {
    Button::text(id, label, ButtonVariant::Chip, ButtonSize::Sm, t).selected(active)
}

/// The displayed value belongs to the caller. A click requests one change; the
/// next render may still show the same value if the model rejected it.
fn check_request(
    mut row: Stateful<Div>,
    t: ThemeTokens,
    checked: bool,
    disabled_reason: Option<SharedString>,
) -> (Stateful<Div>, Option<bool>) {
    let enabled = disabled_reason.is_none();
    // GPUI keeps a pending press in the element state. A new value or a
    // newly enabled control must not receive the previous control's release.
    if let Some(id) = row.interactivity().element_id.as_mut() {
        *id = super::stable_element_id("check", (&*id, checked, enabled));
    }
    let row = row.when_some(disabled_reason, |d, reason| {
        d.tooltip(super::tip_in(t, reason, None))
    });
    resolve_action(row, enabled, !checked)
}

fn check_control(
    row: Stateful<Div>,
    t: ThemeTokens,
    checked: bool,
    disabled_reason: Option<SharedString>,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let (row, next) = check_request(row, t, checked, disabled_reason);
    let click = next
        .map(|next| move |_: &ClickEvent, w: &mut Window, cx: &mut App| on_change(&next, w, cx));
    bind_in_row(row, click)
}

/// Expose layout and children for the photo button's bounds probe, but keep
/// click handling inside the control.
pub(in crate::ui) fn toggle(
    id: impl Into<ElementId>,
    on: bool,
    t: ThemeTokens,
    disabled_reason: Option<SharedString>,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement + ParentElement + Styled {
    let row = div()
        .id(id)
        .w(px(((f32::from(t.control_h_sm) - 2.) * (40. / 22.)).round()))
        .h(t.control_h_sm - px(2.))
        .p(px(3.))
        .flex_none()
        .flex()
        .items_center()
        .rounded(t.radius_md)
        .border_1()
        .when(on, |d| d.justify_end().bg(t.accent).border_color(t.accent))
        .when(!on, |d| {
            d.justify_start()
                .bg(t.window_bg)
                .border_color(t.line_strong)
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .size(t.control_h_sm - px(10.))
                .rounded(t.radius_sm)
                .bg(if on { t.accent_text } else { t.text_dim }),
        );
    check_control(row, t, on, disabled_reason, on_change)
}

fn check_indicator(checked: bool, t: ThemeTokens) -> Div {
    div()
        .size(t.icon_sm + px(4.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.radius_sm)
        .border_1()
        .border_color(if checked { t.accent } else { t.line_strong })
        .bg(if checked { t.accent } else { t.window_bg })
        .when(checked, |d| {
            d.child(icon(Icon::Check, super::IconSize::Sm, t.accent_text, t))
        })
}

pub(in crate::ui) fn checkbox(
    id: impl Into<ElementId>,
    checked: bool,
    label: impl Into<SharedString>,
    t: ThemeTokens,
    disabled_reason: Option<SharedString>,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let row = div()
        .id(id)
        .w_full()
        .flex()
        .items_center()
        .gap(px(8.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(check_indicator(checked, t))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(t.text_md)
                .text_color(if checked { t.text } else { t.text_muted })
                .child(label.into()),
        );
    check_control(row, t, checked, disabled_reason, on_change)
}

/// A styled row owns the hit area, including its label and trailing indicator.
pub(in crate::ui) fn checkbox_row(
    row: Stateful<Div>,
    checked: bool,
    t: ThemeTokens,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    check_control(
        row.child(check_indicator(checked, t)),
        t,
        checked,
        None,
        on_change,
    )
}

pub(in crate::ui) fn segmented<V: 'static, T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(&'static str, T)],
    current: T,
    t: ThemeTokens,
    entity: &Entity<V>,
    on_select: impl Fn(&mut V, T, &mut Window, &mut Context<V>) + Copy + 'static,
) -> Div {
    let weak = entity.downgrade();
    div()
        .max_w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .rounded(t.radius_md)
        .overflow_hidden()
        .border_1()
        .border_color(t.line_strong)
        .bg(t.window_bg)
        .children(options.iter().enumerate().map(|(i, &(label, value))| {
            let active = value == current;
            let weak = weak.clone();
            div()
                .id((id, i))
                .flex_1()
                .h(t.control_h_sm)
                .px(px(10.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(t.text_sm)
                .whitespace_nowrap()
                .when(i > 0, |d| d.border_l_1().border_color(t.line))
                .when(active, |d| d.bg(t.selected).text_color(t.text))
                .when(!active, |d| {
                    d.text_color(t.text_dim)
                        .hover(|s| s.bg(t.hover).text_color(t.text))
                })
                .child(label)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, w, cx| {
                    if value != current {
                        let _ = weak.update(cx, |this, cx| on_select(this, value, w, cx));
                    }
                })
        }))
}

#[derive(Clone, Copy)]
pub(in crate::ui) struct StepAvailability {
    pub(in crate::ui) decrease: bool,
    pub(in crate::ui) increase: bool,
}

impl StepAvailability {
    pub(in crate::ui) fn between<T: PartialOrd>(value: T, min: T, max: T) -> Self {
        Self {
            decrease: value > min,
            increase: value < max,
        }
    }

    pub(in crate::ui) fn button(
        self,
        id: impl Into<ElementId>,
        increment: bool,
        t: ThemeTokens,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> gpui::AnyElement {
        let (icon, enabled) = if increment {
            (Icon::Plus, self.increase)
        } else {
            (Icon::Minus, self.decrease)
        };
        Button::compact_icon(id, icon, t)
            .rounded_none()
            .when(increment, |b| b.border_l_1().border_color(t.line))
            .when(!increment, |b| b.border_r_1().border_color(t.line))
            .disabled(!enabled)
            .stop_mouse_down(MouseButton::Left)
            .on_click_in_row(click)
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::ui) fn stepper_box(
    dec_id: impl Into<ElementId>,
    inc_id: impl Into<ElementId>,
    display: impl Into<SharedString>,
    steps: StepAvailability,
    bg: Rgba,
    t: ThemeTokens,
    cx: &App,
    on_dec: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_inc: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let mono_font = ThemeFonts::of(cx).mono;
    div()
        .flex_none()
        .flex()
        .items_center()
        .rounded(t.radius_md)
        .overflow_hidden()
        .border_1()
        .border_color(t.line_strong)
        .bg(bg)
        .child(steps.button(dec_id, false, t, on_dec))
        .child(
            div()
                .min_w(px(56.))
                .px(px(7.))
                .flex()
                .items_center()
                .justify_center()
                .font_family(mono_font)
                .text_size(t.text_sm)
                .text_color(t.text)
                .whitespace_nowrap()
                .child(display.into()),
        )
        .child(steps.button(inc_id, true, t, on_inc))
}

/// The quiet "back to default" action beside a control that has been changed.
pub(in crate::ui) fn reset_link(
    id: impl Into<ElementId>,
    label: &'static str,
    t: ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .h(t.control_h_sm)
        .px(px(8.))
        .flex_none()
        .flex()
        .items_center()
        .rounded(t.radius_sm)
        .cursor_pointer()
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .whitespace_nowrap()
        .hover(move |s| s.bg(t.hover).text_color(t.text))
        .child(label)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::ui) fn stepper_for(
    id: &'static str,
    display: impl Into<SharedString>,
    steps: StepAvailability,
    can_reset: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
    on_dec: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_inc: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_reset: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .when(can_reset, |d| {
            d.child(reset_link(
                (id, 99usize),
                loc.pick("还原", "Reset"),
                t,
                on_reset,
            ))
        })
        .child(stepper_box(
            (id, 0usize),
            (id, 1usize),
            display,
            steps,
            t.window_bg,
            t,
            cx,
            on_dec,
            on_inc,
        ))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::{StepAvailability, check_request, toggle};
    use crate::theme::ThemeTokens;
    use gpui::{CursorStyle, InteractiveElement, Styled, div};

    #[test]
    fn a_row_activation_requests_one_value_from_the_rendered_state() {
        let mut model = false;
        let mut activate = |reason, accept| {
            let (_, next) = check_request(div().id("row"), Default::default(), model, reason);
            if accept {
                model = next.unwrap_or(model);
            }
            next
        };
        // A rejected change must still be offered once the row is enabled again.
        assert_eq!(activate(None, false), Some(true));
        assert_eq!(activate(Some("Submitting…".into()), true), None);
        assert_eq!(activate(None, true), Some(true));
        assert_eq!(activate(None, true), Some(false));
    }

    #[test]
    fn a_pending_press_belongs_to_the_displayed_check_state() {
        let check = |value, enabled: bool| {
            let reason = (!enabled).then(|| "Busy".into());
            let (mut row, request) =
                check_request(div().id("row"), Default::default(), value, reason);
            (row.interactivity().element_id.clone().unwrap(), request)
        };
        for checked in [false, true] {
            let (down, next) = check(checked, true);
            assert_eq!(next, Some(!checked));
            assert_eq!(down, check(checked, true).0);
            assert_ne!(down, check(!checked, true).0);
            assert_ne!(down, check(checked, false).0);
        }
    }

    #[test]
    fn bounded_steppers_attach_only_handlers_that_can_change_the_value() {
        let t = ThemeTokens::default();
        for (current, dec, inc) in [(0, false, true), (50, true, true), (100, true, false)] {
            let steps = StepAvailability::between(current, 0, 100);
            for (increment, enabled) in [(false, dec), (true, inc)] {
                let listener = Rc::new(Cell::new(0));
                let calls = listener.clone();
                let _button = steps.button("step", increment, t, move |_, _, _| {
                    calls.set(calls.get() + 1)
                });
                assert_eq!(Rc::strong_count(&listener), 1 + usize::from(enabled));
            }
        }
    }

    #[test]
    fn disabled_checks_neither_signal_a_change_nor_advertise_a_click() {
        let t = ThemeTokens::default();
        for (checked, background) in [(false, t.window_bg), (true, t.accent)] {
            let calls = Rc::new(Cell::new(0));
            let render = |reason| {
                let calls = calls.clone();
                toggle("row", checked, t, reason, move |_, _, _| {
                    calls.set(calls.get() + 1)
                })
            };
            let mut disabled = render(Some("Submitting…".into()));
            assert_eq!(Rc::strong_count(&calls), 1);
            assert_eq!(calls.get(), 0);
            assert_eq!(disabled.style().mouse_cursor, Some(CursorStyle::Arrow));
            assert_eq!(disabled.style().opacity, Some(0.45));
            assert_eq!(disabled.style().background, Some(background.into()));

            let mut active = render(None);
            assert_eq!(Rc::strong_count(&calls), 2);
            assert_eq!(active.style().mouse_cursor, Some(CursorStyle::PointingHand));
            assert!(active.style().opacity.is_none());
        }
    }
}
