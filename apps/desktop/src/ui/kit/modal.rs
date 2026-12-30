//! Direction C centered modal dialog shell (`t.scrim`, `t.line_strong` + elevation shadow,
//! crisp header with optional close button, scrollable body, separated footer) and anchored
//! popup/context-menu primitives.
//!
//! Strictly decoupled from any concrete window view so both `apps/desktop` and
//! `examples/ui_gallery` share the exact same modal framing and AccessKit `Role::Dialog` +
//! `set_modal()` semantics.
#![allow(dead_code)]

use gpui::{
    AnyElement, App, Div, ElementId, FocusHandle, FontWeight, Keystroke, MouseButton, Pixels, Rgba,
    Role, ScrollHandle, SharedString, Stateful, Window, div, prelude::*, px, relative,
};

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

/// Crisp Direction C modal header: `6px` accent marker, medium title, optional subtitle,
/// and optional trailing close button (`None` when a dialog forbids extra header buttons).
pub fn modal_header(
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    close_button: Option<AnyElement>,
    t: ThemeTokens,
) -> Div {
    let subtitle = subtitle.filter(|s| !s.is_empty());
    div()
        .w_full()
        .min_h(px((f32::from(t.control_h_md) + 12.).max(38.)))
        .flex_none()
        .px(px(14.))
        .py(t.sp_2)
        .flex()
        .items_center()
        .justify_between()
        .gap(t.sp_2)
        .bg(t.bg)
        .border_b_1()
        .border_color(t.line)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(t.sp_2)
                .child(div().size(px(6.)).flex_none().bg(t.accent))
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
                ),
        )
        .when_some(close_button, |d, el| d.child(el))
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
        .p(px(14.))
        .flex()
        .flex_col()
        .gap(t.sp_3)
}

/// Separated modal footer action strip (`t.bg` + `1px` top `t.line`, right-aligned actions).
pub fn modal_footer(t: ThemeTokens) -> Div {
    div()
        .w_full()
        .min_h(px(44.))
        .flex_none()
        .px(px(14.))
        .py(t.sp_2)
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(t.sp_2)
        .bg(t.bg)
        .border_t_1()
        .border_color(t.line)
}

/// Full-width danger strip pinned above the modal footer.
pub fn modal_error_banner(message: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .w_full()
        .flex_none()
        .px(px(14.))
        .py(t.sp_2)
        .bg(t.danger_tint)
        .border_t_1()
        .border_color(t.danger)
        .flex()
        .items_center()
        .gap(t.sp_2)
        .child(div().flex_none().size(px(6.)).bg(t.danger))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(t.text_sm)
                .text_color(t.danger)
                .child(message.into()),
        )
}

/// Subtle full-width status strip pinned above the modal footer.
pub fn modal_status_banner(
    message: impl Into<SharedString>,
    color: Option<Rgba>,
    t: ThemeTokens,
) -> Div {
    div()
        .w_full()
        .flex_none()
        .px(px(14.))
        .py(px(6.))
        .bg(t.bg)
        .border_t_1()
        .border_color(t.line)
        .text_size(t.text_xs)
        .text_color(color.unwrap_or(t.text_dim))
        .child(message.into())
}

type BackdropClick = Box<dyn Fn(&mut Window, &mut App) + 'static>;

/// Complete centered modal dialog builder combining scrim backdrop, crisp header,
/// scrollable body, optional error/status strip, and separated footer actions.
pub struct ModalShell {
    id_prefix: SharedString,
    dialog_id: Option<ElementId>,
    accessibility_id: Option<SharedString>,
    title: SharedString,
    subtitle: Option<SharedString>,
    scrim_top: Pixels,
    width: f32,
    max_height: f32,
    accent_border: bool,
    close_button: Option<AnyElement>,
    body: Option<AnyElement>,
    body_scroll: Option<ScrollHandle>,
    error: Option<SharedString>,
    status: Option<(SharedString, Option<Rgba>)>,
    footer_actions: Vec<AnyElement>,
    on_backdrop_click: Option<BackdropClick>,
    theme: ThemeTokens,
}

impl ModalShell {
    pub fn new(
        id_prefix: impl Into<SharedString>,
        title: impl Into<SharedString>,
        t: ThemeTokens,
    ) -> Self {
        Self {
            id_prefix: id_prefix.into(),
            dialog_id: None,
            accessibility_id: None,
            title: title.into(),
            subtitle: None,
            scrim_top: px(0.),
            width: 440.,
            max_height: 540.,
            accent_border: false,
            close_button: None,
            body: None,
            body_scroll: None,
            error: None,
            status: None,
            footer_actions: Vec::new(),
            on_backdrop_click: None,
            theme: t,
        }
    }

    pub fn dialog_id(mut self, id: impl Into<ElementId>) -> Self {
        self.dialog_id = Some(id.into());
        self
    }

    pub fn accessibility_id(mut self, id: impl Into<SharedString>) -> Self {
        self.accessibility_id = Some(id.into());
        self
    }

    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        let sub = subtitle.into();
        if !sub.is_empty() {
            self.subtitle = Some(sub);
        }
        self
    }

    pub fn scrim_top(mut self, top: Pixels) -> Self {
        self.scrim_top = top;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    pub fn max_height(mut self, max_height: f32) -> Self {
        self.max_height = max_height;
        self
    }

    pub fn accent_border(mut self, accent: bool) -> Self {
        self.accent_border = accent;
        self
    }

    pub fn close_button(mut self, el: impl IntoElement) -> Self {
        self.close_button = Some(el.into_any_element());
        self
    }

    pub fn body(mut self, el: impl IntoElement) -> Self {
        self.body = Some(el.into_any_element());
        self
    }

    pub fn body_scroll(mut self, scroll: ScrollHandle) -> Self {
        self.body_scroll = Some(scroll);
        self
    }

    pub fn error(mut self, error: Option<SharedString>) -> Self {
        self.error = error.filter(|e| !e.trim().is_empty());
        self
    }

    pub fn status(mut self, status: Option<(SharedString, Option<Rgba>)>) -> Self {
        self.status = status.filter(|(m, _)| !m.trim().is_empty());
        self
    }

    pub fn footer_actions(mut self, actions: Vec<AnyElement>) -> Self {
        self.footer_actions = actions;
        self
    }

    pub fn on_backdrop_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_backdrop_click = Some(Box::new(handler));
        self
    }

    pub fn render(self) -> Stateful<Div> {
        let t = self.theme;
        let backdrop_id = SharedString::from(format!("{}-backdrop", self.id_prefix));
        let body_id = SharedString::from(format!("{}-body", self.id_prefix));
        let dialog_id = self
            .dialog_id
            .unwrap_or_else(|| SharedString::from(format!("{}-dialog", self.id_prefix)).into());

        let header = modal_header(self.title.clone(), self.subtitle, self.close_button, t);
        let body = modal_body(body_id, self.body_scroll.as_ref(), t)
            .when_some(self.body, |d, el| d.child(el));
        let error_banner = self.error.map(|msg| modal_error_banner(msg, t));
        let status_banner = if error_banner.is_none() {
            self.status
                .map(|(msg, color)| modal_status_banner(msg, color, t))
        } else {
            None
        };
        let footer = (!self.footer_actions.is_empty())
            .then(|| modal_footer(t).children(self.footer_actions));

        let card = modal_card(
            dialog_id,
            self.title,
            self.width,
            self.max_height,
            self.accent_border,
            t,
        )
        .when_some(self.accessibility_id, |d, id| d.accessibility_id(id))
        .child(header)
        .child(body)
        .children(error_banner)
        .children(status_banner)
        .children(footer);

        modal_backdrop(backdrop_id, self.scrim_top, t)
            .when_some(self.on_backdrop_click, |d, dismiss| {
                d.on_mouse_down(MouseButton::Left, move |_, w, cx| {
                    dismiss(w, cx);
                    cx.stop_propagation();
                })
            })
            .child(card)
    }
}

/// Full-window transparent click/scroll backdrop for anchored popovers and context menus.
pub fn menu_backdrop(
    id: impl Into<ElementId>,
    on_dismiss: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let left = on_dismiss.clone();
    let right = on_dismiss;
    div()
        .id(id)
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
}

/// Anchored scrollable menu/popover panel with crisp `1px` `t.line_strong` border and shadow.
pub fn menu_panel(
    id: impl Into<ElementId>,
    width: f32,
    max_height: f32,
    scroll: &ScrollHandle,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .absolute()
        .w(px(width))
        .max_h(px(max_height))
        .overflow_y_scroll()
        .track_scroll(scroll)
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
}

/// Row chrome shared by every popover menu. Callers supply the live control.
pub fn menu_line(el: Stateful<Div>, t: ThemeTokens) -> Stateful<Div> {
    el.h(t.row_h)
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
        .hover(move |s| s.bg(t.hover))
        .focus_visible(move |s| s.border_color(t.accent))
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
    use super::{ModalShell, menu_divider, modal_backdrop, modal_card, modal_footer};

    #[test]
    fn modal_shell_uses_theme_scrim_border_and_surface_across_all_themes() {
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
            assert_eq!(footer.style().background, Some(t.bg.into()));
            assert_eq!(footer.style().border_color, Some(t.line.into()));

            let mut div_line = menu_divider(t);
            assert_eq!(div_line.style().background, Some(t.line.into()));

            let mut shell = ModalShell::new("sample", "Sample modal", t)
                .subtitle("Subtitle")
                .width(420.)
                .max_height(480.)
                .render();
            assert_eq!(shell.style().background, Some(t.scrim.into()));
        }
    }
}
