//! Shared GPUI component kit: icons, buttons, badges, cards, headers, tab strips,
//! separators, tooltips, text inputs, form controls, virtualized list rows, and modal shells.

mod button;
pub(super) mod copy;
mod ellipsis;
pub(super) mod form;
pub(super) mod list_row;
pub(super) mod modal;
pub(super) mod text_buffer;
pub(super) mod text_field;

pub(in crate::ui) use button::{
    Button, ButtonSize, ButtonVariant, bordered_button, icon_on_ghost, text_button,
};
pub(in crate::ui) use ellipsis::{ellipsis_text, ellipsis_text_lines};

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Div, ElementId, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, Rgba, SharedString, Stateful, Styled,
    Svg, Window, div, prelude::FluentBuilder, px, svg,
};

use crate::assets::Icon;
use crate::theme::{SPACE_MD, SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

#[derive(Clone, Copy)]
pub(in crate::ui) enum IconSize {
    Sm,
    Md,
    Lg,
}
impl IconSize {
    pub(in crate::ui) fn pixels(self, t: ThemeTokens) -> gpui::Pixels {
        match self {
            Self::Sm => t.icon_sm,
            Self::Md => t.icon_md,
            Self::Lg => t.icon_lg,
        }
    }
}
pub(super) fn icon(glyph: Icon, size: IconSize, color: Rgba, t: ThemeTokens) -> Svg {
    icon_px(glyph, size.pixels(t), color)
}

pub(super) fn icon_px(glyph: Icon, size: gpui::Pixels, color: Rgba) -> Svg {
    svg()
        .path(crate::assets::icon_path(glyph))
        .size(size)
        .flex_none()
        .text_color(color)
}

/// Signature Direction C panel/modal header with 6px accent marker, truncated title,
/// optional mono shortcut hint, and optional trailing action.
pub(in crate::ui) fn panel_header(
    title: impl Into<SharedString>,
    hint: Option<SharedString>,
    trailing: Option<AnyElement>,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let mono_font = ThemeFonts::of(cx).mono;
    let hint = hint.filter(|h| !h.is_empty());
    let title_el = ellipsis_text(title)
        .when(hint.is_none(), |d| d.flex_1())
        .font_weight(FontWeight::MEDIUM)
        .text_size(t.text_lg)
        .text_color(t.text);
    div()
        .w_full()
        .min_h(px((f32::from(t.control_h_md) + 10.).max(34.)))
        .flex_none()
        .px(px(SPACE_MD))
        .py(px(SPACE_XS))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(SPACE_SM))
        .bg(t.window_bg)
        .border_b_1()
        .border_color(t.line)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(SPACE_SM))
                .child(div().size(px(6.)).flex_none().bg(t.accent))
                .child(title_el)
                .when_some(hint, |d, hint| {
                    d.child(
                        div()
                            .flex_none()
                            .font_family(mono_font)
                            .text_size(t.text_sm)
                            .text_color(t.text_faint)
                            .whitespace_nowrap()
                            .child(hint),
                    )
                }),
        )
        .when_some(trailing, |d, el| d.child(el))
}

/// Standard Direction C bordered card surface (`t.card_bg` + 1px `t.line`).
pub(in crate::ui) fn surface_card(gap: f32, t: ThemeTokens) -> Div {
    vstack(gap)
        .w_full()
        .p(px(10.))
        .rounded(t.radius_md)
        .bg(t.card_bg)
        .border_1()
        .border_color(t.line)
}

/// Dim section heading label used above card groups and setting sections.
pub(in crate::ui) fn section_label(text: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .child(text.into())
}

/// Shrink-safe truncated tab item inside sub-view strips.
pub(in crate::ui) fn tab_strip_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    badge: Option<SharedString>,
    active: bool,
    t: ThemeTokens,
    cx: &App,
) -> Stateful<Div> {
    let badge = badge.filter(|b| !b.is_empty());
    let label_el = if badge.is_some() {
        ellipsis_text(label)
    } else {
        ellipsis_text(label).flex_1().text_center()
    };
    div()
        .id(id)
        .flex_1()
        .min_w(px(0.))
        .h(t.control_h_sm)
        .px(px(SPACE_XS))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(SPACE_XS))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .text_size(t.text_sm)
        .when(active, |d| d.bg(t.selected).text_color(t.text))
        .when(!active, |d| {
            d.text_color(t.text_dim)
                .hover(|s| s.bg(t.hover).text_color(t.text))
        })
        .child(label_el)
        .when_some(badge, |d, b| d.child(badge_pill(b, active, t, cx)))
}

/// Compact monospace badge pill (`LIVE`, count, or theme status).
pub(super) fn badge_pill(
    label: impl Into<SharedString>,
    accent: bool,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(t.radius_sm)
        .border_1()
        .border_color(if accent { t.accent } else { t.line })
        .bg(if accent { t.selected } else { t.window_bg })
        .font_family(ThemeFonts::of(cx).mono)
        .text_size(t.text_xs)
        .text_color(if accent { t.accent } else { t.text_dim })
        .whitespace_nowrap()
        .child(label.into())
}

/// 1px vertical divider between button groups.
pub(super) fn separator(t: ThemeTokens) -> Div {
    div().flex_none().w(px(1.)).h(px(16.)).mx(px(6.)).bg(t.line)
}

/// Horizontal centered flex row with `gap` in logical pixels.
pub(super) fn hstack(gap: f32) -> Div {
    div().flex().items_center().gap(px(gap))
}

/// Vertical flex column with `gap` in logical pixels.
pub(super) fn vstack(gap: f32) -> Div {
    div().flex().flex_col().gap(px(gap))
}

/// Space-between horizontal flex row with `gap` in logical pixels.
pub(super) fn hbetween(gap: f32) -> Div {
    div().flex().items_center().justify_between().gap(px(gap))
}

struct Tip {
    theme: Option<ThemeTokens>,
    label: SharedString,
    key: Option<SharedString>,
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme.unwrap_or_else(|| ThemeTokens::of(cx));
        let fonts = ThemeFonts::of(cx);
        div().pt(px(SPACE_SM)).px(px(SPACE_SM)).pb(px(28.)).child(
            div()
                .h(t.control_h_sm)
                .px(px(SPACE_SM))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(t.radius_sm)
                .bg(t.panel)
                .border_1()
                .border_color(t.line_strong)
                .font_family(fonts.ui)
                .text_size(t.text_md)
                .text_color(t.text)
                .whitespace_nowrap()
                .child(self.label.clone())
                .when_some(self.key.clone(), |d, key| {
                    d.child(
                        div()
                            .font_family(fonts.mono)
                            .text_size(t.text_sm)
                            .text_color(t.text_dim)
                            .child(key),
                    )
                }),
        )
    }
}

pub(super) fn tip(
    label: impl Into<SharedString>,
    key_hint: Option<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    build_tip(|| None, label.into(), key_hint)
}

/// A surface with its own theme must keep its hints in the same palette and scale.
pub(super) fn tip_in(
    t: ThemeTokens,
    label: impl Into<SharedString>,
    key_hint: Option<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    build_tip(move || Some(t), label.into(), key_hint)
}

// A zero-capture provider keeps the full theme out of global tooltip closures.
fn build_tip(
    theme: impl Fn() -> Option<ThemeTokens> + 'static,
    label: SharedString,
    key_hint: Option<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| {
        cx.new(|_| Tip {
            theme: theme(),
            label: label.clone(),
            key: key_hint.clone(),
        })
        .into()
    }
}
