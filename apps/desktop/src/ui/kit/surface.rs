//! Direction C modular surfaces: panel cards, floating translucent overlay/dock surfaces,
//! popovers, badges, monospace keycaps, dividers, headers, empty-state hero cards, and banners.
#![allow(dead_code)]

use gpui::{
    AnyElement, AnyView, App, Context, Div, FontWeight, Render, Role, SharedString, Stateful,
    Window, div, prelude::*, px, rgba,
};

use super::icons::{self, Glyph, IconSize};
use super::tokens::{ThemeTokens, rgb_opaque};
use super::{ellipsis_text, hbetween, hstack, vstack};

/// Standard Direction C bordered panel card (`t.surface` + `1px` `t.line`).
pub fn panel_card(gap: f32, t: ThemeTokens) -> Div {
    vstack(gap)
        .w_full()
        .p(t.sp_3)
        .rounded(t.r_md)
        .bg(t.surface)
        .border_1()
        .border_color(t.line)
}

/// Recessed inner card placed inside a panel or modal (`t.bg` + `1px` `t.line`).
pub fn inset_card(gap: f32, t: ThemeTokens) -> Div {
    vstack(gap)
        .w_full()
        .p(px(10.))
        .rounded(t.r_md)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
}

/// Elevated card surface (`t.surface_raised` + `1px` `t.line_strong` + compact shadow).
pub fn raised_card(gap: f32, t: ThemeTokens) -> Div {
    vstack(gap)
        .w_full()
        .p(t.sp_3)
        .rounded(t.r_md)
        .bg(t.surface_raised)
        .border_1()
        .border_color(t.line_strong)
        .shadow(t.popover_shadow())
}

/// Floating translucent overlay container (`t.overlay` + `1px` `t.line_strong` + elevation shadow).
pub fn floating_surface(t: ThemeTokens) -> Div {
    div()
        .rounded(t.r_lg)
        .bg(t.overlay)
        .border_1()
        .border_color(t.line_strong)
        .shadow(t.elevation_shadow())
        .overflow_hidden()
        .occlude()
}

/// Floating translucent playback dock capsule matching `floating-zh.webp`.
pub fn floating_dock(t: ThemeTokens) -> Div {
    floating_surface(t)
        .flex()
        .flex_none()
        .items_center()
        .min_h(t.dock_h)
        .px(px(10.))
        .gap(t.sp_2)
}

/// Anchored popover surface (`t.surface_raised` + `1px` `t.line_strong` + popover shadow).
pub fn popover_surface(t: ThemeTokens) -> Div {
    div()
        .rounded(t.r_lg)
        .bg(t.surface_raised)
        .border_1()
        .border_color(t.line_strong)
        .shadow(t.popover_shadow())
        .overflow_hidden()
        .occlude()
}

/// Click-through translucent monospace HUD surface (e.g. pinned playback stats HUD).
pub fn stats_hud_surface(t: ThemeTokens) -> Div {
    div()
        .px(px(10.))
        .py(px(8.))
        .rounded(t.r_md)
        .bg(rgba(0x090a_0d99))
        .border_1()
        .border_color(rgba(0xffff_ff24))
        .font_family(t.font_mono)
        .text_size(t.text_xs)
        .text_color(rgba(0xf5f7_faff))
}

/// Signature Direction C panel/modal header with `6px` accent square, truncated medium title,
/// optional monospace hint, and optional trailing action element.
pub fn panel_header(
    title: impl Into<SharedString>,
    hint: Option<SharedString>,
    trailing: Option<AnyElement>,
    t: ThemeTokens,
) -> Div {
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
        .px(t.sp_3)
        .py(t.sp_1)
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
                .child(title_el)
                .when_some(hint, |d, hint| {
                    d.child(
                        div()
                            .flex_none()
                            .font_family(t.font_mono)
                            .text_size(t.text_sm)
                            .text_color(t.text_faint)
                            .whitespace_nowrap()
                            .child(hint),
                    )
                }),
        )
        .when_some(trailing, |d, el| d.child(el))
}

/// Dim section heading label used above card groups and setting sections.
pub fn section_label(text: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .text_size(t.text_sm)
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.text_dim)
        .child(text.into())
}

/// Section header row pairing a dim heading label with an optional trailing pill or action.
pub fn section_header(
    title: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    t: ThemeTokens,
) -> Div {
    hbetween(8.)
        .w_full()
        .child(section_label(title, t))
        .when_some(trailing, |d, el| d.child(el))
}

/// Crisp 1px horizontal hairline divider.
#[inline]
pub fn divider_h(t: ThemeTokens) -> Div {
    div().w_full().flex_none().h(px(1.)).bg(t.line)
}

/// Crisp 1px vertical hairline divider (`16px` tall) between toolbar/dock control groups.
#[inline]
pub fn dock_sep(t: ThemeTokens) -> Div {
    div().flex_none().w(px(1.)).h(px(16.)).mx(px(4.)).bg(t.line)
}

/// Semantic tone for status badges and pills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    Neutral,
    Accent,
    Danger,
    Muted,
}

/// Compact monospace badge pill (`LIVE`, count, category, or status tag).
pub fn badge(label: impl Into<SharedString>, tone: BadgeTone, t: ThemeTokens) -> Div {
    let (bg, border, fg) = match tone {
        BadgeTone::Neutral => (t.badge_bg, t.badge_border, t.text_dim),
        BadgeTone::Accent => (t.accent_tint, t.accent, t.accent),
        BadgeTone::Danger => (t.danger_tint, t.danger, t.danger),
        BadgeTone::Muted => (t.surface, t.line, t.text_faint),
    };
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(t.r_sm)
        .border_1()
        .border_color(border)
        .bg(bg)
        .font_family(t.font_mono)
        .text_size(t.text_xs)
        .text_color(fg)
        .whitespace_nowrap()
        .child(label.into())
}

/// Compact monospace badge pill matching main's `kit::badge_pill(label, accent, t)`.
#[inline]
pub fn badge_pill(label: impl Into<SharedString>, accent: bool, t: ThemeTokens) -> Div {
    badge(
        label,
        if accent {
            BadgeTone::Accent
        } else {
            BadgeTone::Neutral
        },
        t,
    )
}

/// Monospace bordered keyboard shortcut keycap chip (`⌘P`, `⇧⌘O`, `Esc`, `Space`).
pub fn keycap(keys: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(t.r_xs)
        .border_1()
        .border_color(t.line_strong)
        .bg(t.bg)
        .font_family(t.font_mono)
        .text_size(t.text_xs)
        .text_color(t.text_dim)
        .whitespace_nowrap()
        .child(keys.into())
}

/// Compact keycap + muted caption pair for palette/modal footer hint strips.
pub fn keycap_hint(
    keys: impl Into<SharedString>,
    label: impl Into<SharedString>,
    t: ThemeTokens,
) -> Div {
    hstack(4.).flex_none().child(keycap(keys, t)).child(
        div()
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .whitespace_nowrap()
            .child(label.into()),
    )
}

/// Compact `18×12` built-in theme preview swatch with a corner accent chip.
pub fn theme_swatch(window_rgb: u32, accent_rgb: u32, selected: bool, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .w(px(18.))
        .h(px(12.))
        .rounded(t.r_xs)
        .bg(rgb_opaque(window_rgb))
        .border_1()
        .border_color(if selected { t.accent } else { t.line_strong })
        .flex()
        .items_end()
        .justify_end()
        .p(px(2.))
        .child(div().size(px(4.)).bg(rgb_opaque(accent_rgb)))
}

/// Crisp circular color-label swatch dot (theme-independent tag indicator).
pub fn color_dot(hex_rgb: u32, diameter: f32, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .size(px(diameter))
        .rounded(t.r_pill)
        .bg(rgb_opaque(hex_rgb))
        .border_1()
        .border_color(t.line_strong)
}

/// Semantic tone for inline status banners and floating toast notifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerTone {
    Info,
    Accent,
    Danger,
}

/// Accessible inline status banner (`Role::Status`, `accessibility_id`, `aria_label`).
pub fn status_banner(
    id: impl Into<SharedString>,
    message: impl Into<SharedString>,
    tone: BannerTone,
    t: ThemeTokens,
) -> Stateful<Div> {
    let id = id.into();
    let message = message.into();
    let (bg, border, dot, fg) = match tone {
        BannerTone::Info => (t.bg, t.line, t.text_dim, t.text_muted),
        BannerTone::Accent => (t.accent_tint, t.accent, t.accent, t.text),
        BannerTone::Danger => (t.danger_tint, t.danger, t.danger, t.danger),
    };
    div()
        .id(id.clone())
        .accessibility_id(id)
        .role(Role::Status)
        .aria_label(message.clone())
        .w_full()
        .flex_none()
        .px(px(10.))
        .py(px(6.))
        .rounded(t.r_sm)
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .gap(t.sp_2)
        .child(div().flex_none().size(px(6.)).bg(dot))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(t.text_sm)
                .text_color(fg)
                .child(message),
        )
}

/// Floating compact toast notification surface (`t.overlay` + tone border + shadow).
pub fn toast_pill(message: impl Into<SharedString>, tone: BannerTone, t: ThemeTokens) -> Div {
    let (border, dot, fg) = match tone {
        BannerTone::Info => (t.line_strong, t.text_dim, t.text),
        BannerTone::Accent => (t.accent, t.accent, t.text),
        BannerTone::Danger => (t.danger, t.danger, t.danger),
    };
    div()
        .flex_none()
        .px(px(12.))
        .py(px(6.))
        .rounded(t.r_md)
        .bg(t.overlay)
        .border_1()
        .border_color(border)
        .shadow(t.popover_shadow())
        .flex()
        .items_center()
        .gap(t.sp_2)
        .child(div().flex_none().size(px(6.)).bg(dot))
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(fg)
                .whitespace_nowrap()
                .child(message.into()),
        )
}

/// Centered Direction C empty-state / welcome hero card.
pub fn empty_state_card(
    glyph: Option<Glyph>,
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    actions: Vec<AnyElement>,
    t: ThemeTokens,
) -> Div {
    let tile_size = px((44. * t.ui_scale).round());
    div()
        .w(px(420.))
        .max_w(gpui::relative(0.92))
        .p(px(20.))
        .rounded(t.r_lg)
        .bg(t.surface)
        .border_1()
        .border_color(t.line_strong)
        .shadow(t.popover_shadow())
        .flex()
        .flex_col()
        .items_center()
        .gap(t.sp_3)
        .when_some(glyph, |d, g| {
            d.child(
                div()
                    .size(tile_size)
                    .rounded(t.r_md)
                    .bg(t.bg)
                    .border_1()
                    .border_color(t.line)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icons::render(g, IconSize::Lg, t.accent, t)),
            )
        })
        .child(
            div()
                .text_size(t.text_lg)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
                .text_center()
                .child(title.into()),
        )
        .when_some(subtitle.filter(|s| !s.is_empty()), |d, sub| {
            d.child(
                div()
                    .w_full()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .text_center()
                    .child(sub),
            )
        })
        .when(!actions.is_empty(), |d| {
            d.child(
                div()
                    .pt(px(2.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap(t.sp_2)
                    .children(actions),
            )
        })
}

/// Framed container for horizontal sub-view tab strips (`播放列表 | 浏览`).
pub fn tab_strip(t: ThemeTokens) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(t.r_sm)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
}

/// Decorates an existing `Stateful<Div>` tab button with Direction C active/hover/focus styling.
pub fn style_tab_item(el: Stateful<Div>, active: bool, t: ThemeTokens) -> Stateful<Div> {
    el.flex_1()
        .min_w(px(0.))
        .h(t.control_h_sm)
        .px(t.sp_1)
        .flex()
        .items_center()
        .justify_center()
        .gap(t.sp_1)
        .rounded(t.r_sm)
        .border_1()
        .border_color(rgba(0))
        .cursor_pointer()
        .text_size(t.text_sm)
        .focus_visible(move |s| s.border_color(t.accent))
        .when(active, |d| {
            d.bg(t.selected)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
        })
        .when(!active, |d| {
            d.text_color(t.text_dim)
                .hover(move |s| s.bg(t.hover).text_color(t.text))
        })
}

struct TooltipSurface {
    theme: ThemeTokens,
    label: SharedString,
    key: Option<SharedString>,
}

impl Render for TooltipSurface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        div().pt(t.sp_2).px(t.sp_2).pb(px(28.)).child(
            div()
                .h(t.control_h_sm)
                .px(t.sp_2)
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(t.r_sm)
                .bg(t.surface_raised)
                .border_1()
                .border_color(t.line_strong)
                .shadow(t.popover_shadow())
                .font_family(t.font_ui)
                .text_size(t.text_sm)
                .text_color(t.text)
                .whitespace_nowrap()
                .child(self.label.clone())
                .when_some(self.key.clone().filter(|k| !k.is_empty()), |d, key| {
                    d.child(keycap(key, t))
                }),
        )
    }
}

/// Builds a GPUI tooltip closure styled in the caller's exact [`ThemeTokens`].
pub fn tooltip_view(
    t: ThemeTokens,
    label: impl Into<SharedString>,
    key_hint: Option<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label = label.into();
    move |_, cx| {
        cx.new(|_| TooltipSurface {
            theme: t,
            label: label.clone(),
            key: key_hint.clone(),
        })
        .into()
    }
}

#[cfg(test)]
mod tests {
    use gpui::Styled;

    use super::super::tokens::ThemeTokens;
    use super::{
        BadgeTone, BannerTone, badge, floating_dock, floating_surface, keycap, panel_card,
        popover_surface, status_banner,
    };

    #[test]
    fn surfaces_badges_and_banners_use_theme_tokens_without_hardcoding() {
        for id in ["graphite", "oled", "studio", "glacier", "daylight", "paper"] {
            let t = ThemeTokens::for_theme(id);
            let mut card = panel_card(8., t);
            assert_eq!(card.style().background, Some(t.surface.into()));
            assert_eq!(card.style().border_color, Some(t.line.into()));

            let mut floating = floating_surface(t);
            assert_eq!(floating.style().background, Some(t.overlay.into()));
            assert_eq!(floating.style().border_color, Some(t.line_strong.into()));

            let mut dock = floating_dock(t);
            assert_eq!(dock.style().background, Some(t.overlay.into()));

            let mut pop = popover_surface(t);
            assert_eq!(pop.style().background, Some(t.surface_raised.into()));

            let mut cap = keycap("⌘P", t);
            assert_eq!(cap.style().background, Some(t.bg.into()));
            assert_eq!(cap.style().border_color, Some(t.line_strong.into()));

            let mut acc_badge = badge("LIVE", BadgeTone::Accent, t);
            assert_eq!(acc_badge.style().border_color, Some(t.accent.into()));

            let mut err = status_banner("err", "Failed", BannerTone::Danger, t);
            assert_eq!(err.style().border_color, Some(t.danger.into()));
            assert_eq!(err.style().background, Some(t.danger_tint.into()));
        }
    }
}
