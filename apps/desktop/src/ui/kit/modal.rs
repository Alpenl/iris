//! Direction C centered modal dialog shell (`t.scrim`, `t.line_strong` + elevation shadow,
//! crisp header with optional close button, scrollable body, separated footer) and anchored
//! popup/context-menu primitives.
//!
//! Strictly decoupled from any concrete window view so both `apps/desktop` and
//! `examples/ui_gallery` share the exact same modal framing and AccessKit `Role::Dialog` +
//! `set_modal()` semantics.
#![allow(dead_code)]

use gpui::{
    AnyElement, App, Div, ElementId, FocusHandle, FontWeight, Keystroke, MouseButton, Pixels, Role,
    ScrollHandle, SharedString, Stateful, Window, div, prelude::*, px, relative,
};
use std::cell::Cell;

use super::button::{ButtonSize, ButtonStyle, ButtonVariant, style_button, style_icon_button};
use super::form::{stepper_frame, stepper_value, toggle_indicator};
use super::icons::{self, Glyph, IconSize};
use super::tokens::ThemeTokens;
use super::{ellipsis_text, hstack, vstack};

/// Full-window scrim backdrop anchoring a centered modal dialog.
/// Stops right-click and scroll propagation so background surfaces stay stationary.
pub fn modal_backdrop(
    id: impl Into<ElementId>,
    scrim_top: Pixels,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .top(scrim_top)
        .left_0()
        .right_0()
        .bottom_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .bg(t.scrim)
        .p(t.sp_3)
        .occlude()
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
}

/// Centered Direction C modal dialog surface with `Role::Dialog` + `set_modal()`.
///
/// Callers pass a per-mount `id` (for instance `("jump", entity_id)`) so reopening
/// never retargets retained system actions from an earlier dialog instance.
pub fn modal_card(
    id: impl Into<ElementId>,
    aria_label: impl Into<SharedString>,
    width: f32,
    max_height: f32,
    accent_border: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Dialog)
        .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
        .aria_label(aria_label)
        .w(px(width))
        .max_w(relative(1.))
        .flex_shrink_1()
        .min_h(px(0.))
        .max_h(px(max_height))
        .flex()
        .flex_col()
        .rounded(t.r_lg)
        .bg(t.surface)
        .border_1()
        .border_color(if accent_border {
            t.accent
        } else {
            t.line_strong
        })
        .shadow(t.elevation_shadow())
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

/// Modal header: an optional button back to the page before, a title with an
/// optional subtitle, and the actions on the whole dialog with closing last.
pub fn modal_header(
    back: Option<AnyElement>,
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    actions: Option<AnyElement>,
    t: ThemeTokens,
) -> Div {
    let subtitle = subtitle.filter(|s| !s.is_empty());
    div()
        .w_full()
        .min_h(px((f32::from(t.control_h_md) + 20.).round()))
        .flex_none()
        .pl(px(if back.is_some() { 8. } else { 16. }))
        .pr(px(if actions.is_some() { 8. } else { 16. }))
        .py(t.sp_2)
        .flex()
        .items_center()
        .justify_between()
        .gap(t.sp_2)
        .border_b_1()
        .border_color(t.line)
        .children(back)
        .child(
            vstack(2.)
                .flex_1()
                .min_w(px(0.))
                .child(
                    ellipsis_text(title)
                        .w_full()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(t.text_lg)
                        .text_color(t.text),
                )
                .when_some(subtitle, |d, sub| {
                    d.child(
                        ellipsis_text(sub)
                            .w_full()
                            .text_size(t.text_xs)
                            .text_color(t.text_dim),
                    )
                }),
        )
        .children(actions)
}

/// Scrollable modal body container (`flex_1` + `min_h(0)` + `overflow_y_scroll`).
pub fn modal_body(
    id: impl Into<ElementId>,
    scroll: Option<&ScrollHandle>,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .when_some(scroll, |d, h| d.track_scroll(h))
        .p(px(16.))
        .flex()
        .flex_col()
        .gap(t.sp_3)
}

/// Modal actions under a hairline, right-aligned with the primary one last.
pub fn modal_footer(t: ThemeTokens) -> Div {
    div()
        .w_full()
        .flex_none()
        .px(px(16.))
        .py(px(10.))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(t.sp_2)
        .border_t_1()
        .border_color(t.line)
}

/// Full-window transparent click/scroll backdrop for anchored popovers and context menus.
/// It covers what is behind, so a button under the pointer neither lights up
/// nor shows its tooltip over the menu it just opened.
pub fn menu_backdrop(
    id: impl Into<ElementId>,
    on_dismiss: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let left = on_dismiss.clone();
    let right = on_dismiss;
    div()
        .id(id)
        .occlude()
        .absolute()
        .inset_0()
        .on_mouse_down(MouseButton::Left, move |_, w, cx| {
            left(w, cx);
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, move |_, w, cx| {
            right(w, cx);
            cx.stop_propagation();
        })
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .on_pinch(|_, _, cx| cx.stop_propagation())
}

/// One line of a popover menu, and whether the keyboard focus is in it.
pub type MenuLine = (bool, AnyElement);

/// Where an open menu is scrolled to.
#[derive(Default)]
pub struct MenuScroll {
    handle: ScrollHandle,
    shown: Cell<Option<usize>>,
}

impl MenuScroll {
    /// A short window scrolls its menu. Bring the line that has just taken the
    /// focus into view, and otherwise leave the position to the pointer.
    fn reveal(&self, line: Option<usize>) {
        if self.shown.replace(line) != line
            && let Some(line) = line
        {
            self.handle.scroll_to_item(line);
        }
    }
}

/// Anchored scrollable menu/popover panel with crisp `1px` `t.line_strong` border and shadow.
pub fn menu_panel(
    id: impl Into<ElementId>,
    width: f32,
    max_height: f32,
    scroll: &MenuScroll,
    lines: Vec<MenuLine>,
    t: ThemeTokens,
) -> Stateful<Div> {
    scroll.reveal(lines.iter().position(|(focused, _)| *focused));
    div()
        .id(id)
        .occlude()
        .absolute()
        .w(px(width))
        .max_h(px(max_height))
        .overflow_y_scroll()
        .track_scroll(&scroll.handle)
        .p(t.sp_1)
        .flex()
        .flex_col()
        .rounded(t.r_md)
        .bg(t.surface_raised)
        .border_1()
        .border_color(t.line_strong)
        .shadow(t.popover_shadow())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .children(lines.into_iter().map(|(_, line)| line))
}

fn menu_frame<E: Styled>(el: E, t: ThemeTokens) -> E {
    el.min_h(t.row_h)
        .w_full()
        .flex_none()
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(t.r_sm)
        .border_1()
        .border_color(gpui::rgba(0))
        .text_size(t.text_md)
}

/// Row chrome shared by every popover menu. Callers supply the live control.
pub fn menu_line(el: Stateful<Div>, t: ThemeTokens) -> Stateful<Div> {
    menu_frame(el, t)
        .hover(move |s| s.bg(t.hover))
        .focus_visible(move |s| s.border_color(t.accent))
}

/// A line that holds controls of its own, so it does not light up as a whole.
pub fn menu_group(t: ThemeTokens) -> Div {
    menu_frame(div(), t)
}

/// One of several values, of which exactly one is current.
pub fn menu_choice(
    el: Stateful<Div>,
    label: impl Into<SharedString>,
    chosen: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    menu_line(el, t)
        .aria_selected(chosen)
        .text_color(if chosen { t.text } else { t.text_muted })
        .when(chosen, |el| el.bg(t.selected))
        .child(ellipsis_text(label).flex_1())
        .when(chosen, |el| {
            el.child(icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
        })
}

/// A setting that is on or off.
pub fn menu_switch(
    el: Stateful<Div>,
    title: impl Into<SharedString>,
    remark: Option<&'static str>,
    on: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    menu_line(el, t)
        .when(remark.is_some(), |el| el.py(px(5.)))
        .child(
            vstack(1.)
                .flex_1()
                .min_w(px(0.))
                .child(ellipsis_text(title))
                .when_some(remark, |el, remark| {
                    el.child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(remark),
                    )
                }),
        )
        .child(toggle_indicator(on, false, t))
}

pub fn menu_label(glyph: Glyph, label: &'static str, t: ThemeTokens) -> Div {
    hstack(8.)
        .flex_1()
        .min_w(px(0.))
        .child(icons::muted(glyph, IconSize::Sm, t))
        .child(ellipsis_text(label))
}

pub fn menu_value(value: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .font_family(t.font_mono)
        .text_size(t.text_xs)
        .text_color(t.text_dim)
        .whitespace_nowrap()
        .child(value.into())
}

/// Marks a line that leads on. It points down while its content is unfolded.
pub fn menu_arrow(open: bool, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .w(px(8.))
        .text_color(t.text_faint)
        .child(if open { "⌄" } else { "›" })
}

/// A line that unfolds the ones below it. `value` sums them up.
pub fn menu_fold(
    el: Stateful<Div>,
    title: &'static str,
    open: bool,
    value: Option<Div>,
    t: ThemeTokens,
) -> Stateful<Div> {
    menu_line(el, t)
        .aria_expanded(open)
        .child(ellipsis_text(title).flex_1())
        .children(value)
        .child(menu_arrow(open, t))
}

/// Puts the value of a line back. Shown only once it has been changed.
pub fn menu_reset(el: Stateful<Div>, label: &'static str, t: ThemeTokens) -> Stateful<Div> {
    style_button(
        el,
        ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Sm),
        t,
    )
    .child(label)
}

/// A line whose value moves in steps. `id` names the value for readers.
pub fn menu_stepper(
    id: &'static str,
    title: &'static str,
    value: String,
    reset: Option<Stateful<Div>>,
    [less, more]: [Stateful<Div>; 2],
    t: ThemeTokens,
) -> Div {
    let nudge = |el, glyph| style_icon_button(el, glyph, true, false, false, t);
    menu_group(t)
        .py(px(3.))
        .child(ellipsis_text(title).flex_1())
        .children(reset)
        .child(
            stepper_frame(t)
                .child(nudge(less, Glyph::Minus).rounded_none())
                .child(
                    div()
                        .id(id)
                        .role(Role::Status)
                        .aria_label(format!("{title} {value}"))
                        .child(stepper_value(value, t)),
                )
                .child(nudge(more, Glyph::Plus).rounded_none()),
        )
}

/// Moves focus through the visible rows and wraps. Returns false for a key
/// that does not navigate a menu.
pub fn menu_step(
    rows: &[&FocusHandle],
    key: &Keystroke,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let back = match key.key.as_str() {
        "tab" => key.modifiers.shift,
        "up" | "left" => true,
        "down" | "right" => false,
        _ => return false,
    };
    let n = rows.len();
    if n > 0 {
        let next = match rows.iter().position(|focus| focus.is_focused(window)) {
            Some(at) => (at + if back { n - 1 } else { 1 }) % n,
            None if back => n - 1,
            None => 0,
        };
        window.focus(rows[next], cx);
    }
    true
}

/// 1px hairline menu section divider.
pub fn menu_divider(t: ThemeTokens) -> Div {
    div().w_full().flex_none().h(px(1.)).my(t.sp_1).bg(t.line)
}

#[cfg(test)]
mod tests {
    use gpui::{Styled, px};

    use super::super::tokens::ThemeTokens;
    use super::{menu_divider, modal_backdrop, modal_card, modal_footer};

    #[test]
    fn modal_parts_use_theme_scrim_border_and_surface_across_all_themes() {
        for id in ["graphite", "oled", "studio", "glacier", "daylight", "paper"] {
            let t = ThemeTokens::for_theme(id);
            let mut backdrop = modal_backdrop("bd", px(36.), t);
            assert_eq!(backdrop.style().background, Some(t.scrim.into()));

            let mut card = modal_card("dlg", "Jump to time", 360., 400., false, t);
            assert_eq!(card.style().background, Some(t.surface.into()));
            assert_eq!(card.style().border_color, Some(t.line_strong.into()));

            let mut accent_card = modal_card("dlg2", "Confirm", 360., 400., true, t);
            assert_eq!(accent_card.style().border_color, Some(t.accent.into()));

            let mut footer = modal_footer(t);
            assert_eq!(footer.style().border_color, Some(t.line.into()));

            let mut div_line = menu_divider(t);
            assert_eq!(div_line.style().background, Some(t.line.into()));
        }
    }
}
