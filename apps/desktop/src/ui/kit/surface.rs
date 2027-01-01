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

pub fn floating_dock(t: ThemeTokens) -> Div {
    floating_surface(t)
        .flex()
        .flex_none()
        .items_center()
        .min_h(t.dock_h)
        .px(px(10.))
        .gap(t.sp_2)
}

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
    let left = hstack(f32::from(t.sp_2))
        .flex_1()
        .min_w(px(0.))
        .child(title_el)
        .when_some(hint, |d, h| {
            d.child(
                div()
                    .flex_none()
                    .font_family(t.font_mono)
                    .text_size(t.text_sm)
                    .text_color(t.text_faint)
                    .whitespace_nowrap()
                    .child(h),
            )
        });
    hbetween(f32::from(t.sp_2))
        .w_full()
        .min_h(px((f32::from(t.control_h_md) + 10.).max(34.)))
        .flex_none()
        .px(t.sp_3)
        .py(t.sp_1)
        .child(left)
        .children(trailing)
}

pub fn section_label(text: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .text_size(t.text_sm)
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.text_dim)
        .child(text.into())
}

pub fn facts(parts: Vec<(SharedString, bool)>, t: ThemeTokens) -> Div {
    let last = parts.len().saturating_sub(1);
    hstack(5.)
        .min_w_0()
        .flex_wrap()
        .text_size(t.text_xs)
        .text_color(t.text_dim)
        .children(parts.into_iter().enumerate().map(|(i, (text, problem))| {
            hstack(5.)
                .flex_none()
                .child(div().when(problem, |v| v.text_color(t.danger)).child(text))
                .when(i < last, |v| v.child("·"))
        }))
}

#[inline]
pub fn divider_h(t: ThemeTokens) -> Div {
    div().w_full().flex_none().h(px(1.)).bg(t.line)
}

#[inline]
pub fn dock_sep(t: ThemeTokens) -> Div {
    div().flex_none().w(px(1.)).h(px(16.)).mx(px(4.)).bg(t.line)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    Neutral,
    Accent,
    Danger,
    Muted,
}

fn mono_chip(label: SharedString, bg: gpui::Rgba, fg: gpui::Rgba, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(t.r_xs)
        .bg(bg)
        .font_family(t.font_mono)
        .text_size(t.text_xs)
        .text_color(fg)
        .whitespace_nowrap()
        .child(label)
}

pub fn badge(label: impl Into<SharedString>, tone: BadgeTone, t: ThemeTokens) -> Div {
    let (bg, fg) = match tone {
        BadgeTone::Neutral => (t.badge_bg, t.text_dim),
        BadgeTone::Accent => (t.accent_tint, t.accent),
        BadgeTone::Danger => (t.danger_tint, t.danger),
        BadgeTone::Muted => (t.badge_bg, t.text_faint),
    };
    mono_chip(label.into(), bg, fg, t)
}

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

pub fn keycap(keys: impl Into<SharedString>, t: ThemeTokens) -> Div {
    mono_chip(keys.into(), t.selected, t.text_dim, t)
}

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

pub fn color_dot(hex_rgb: u32, diameter: f32, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .size(px(diameter))
        .rounded(t.r_pill)
        .bg(rgb_opaque(hex_rgb))
        .border_1()
        .border_color(t.line_strong)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerTone {
    Info,
    Accent,
    Danger,
}

pub fn status_banner(
    id: impl Into<SharedString>,
    message: impl Into<SharedString>,
    tone: BannerTone,
    t: ThemeTokens,
) -> Stateful<Div> {
    let (id, message) = (id.into(), message.into());
    let fg = match tone {
        BannerTone::Info => t.text_dim,
        BannerTone::Accent => t.text,
        BannerTone::Danger => t.danger,
    };
    hstack(f32::from(t.sp_2))
        .id(id.clone())
        .accessibility_id(id)
        .role(Role::Status)
        .aria_label(message.clone())
        .w_full()
        .flex_none()
        .text_size(t.text_sm)
        .text_color(fg)
        .when(tone == BannerTone::Danger, |v| {
            v.child(
                div()
                    .flex_none()
                    .size(px(6.))
                    .rounded(t.r_pill)
                    .bg(t.danger),
            )
        })
        .child(div().flex_1().min_w(px(0.)).child(message))
}

pub fn toast_pill(message: impl Into<SharedString>, tone: BannerTone, t: ThemeTokens) -> Div {
    let (border, dot, fg) = match tone {
        BannerTone::Info => (t.line_strong, t.text_dim, t.text),
        BannerTone::Accent => (t.accent, t.accent, t.text),
        BannerTone::Danger => (t.danger, t.danger, t.danger),
    };
    hstack(f32::from(t.sp_2))
        .flex_none()
        .px(px(12.))
        .py(px(6.))
        .rounded(t.r_md)
        .bg(t.overlay)
        .border_1()
        .border_color(border)
        .shadow(t.popover_shadow())
        .child(div().flex_none().size(px(6.)).rounded(t.r_pill).bg(dot))
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(fg)
                .whitespace_nowrap()
                .child(message.into()),
        )
}

pub fn empty_state_card(
    glyph: Option<Glyph>,
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    actions: Vec<AnyElement>,
    t: ThemeTokens,
) -> Div {
    let tile_sz = px((44. * t.ui_scale).round());
    vstack(f32::from(t.sp_3))
        .w(px(420.))
        .max_w(gpui::relative(0.92))
        .p(px(20.))
        .rounded(t.r_lg)
        .bg(t.surface)
        .border_1()
        .border_color(t.line_strong)
        .shadow(t.popover_shadow())
        .items_center()
        .when_some(glyph, |d, g| {
            let tile = hstack(0.)
                .size(tile_sz)
                .rounded(t.r_md)
                .bg(t.bg)
                .border_1()
                .border_color(t.line)
                .justify_center();
            d.child(tile.child(icons::render(g, IconSize::Lg, t.accent, t)))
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
                hstack(f32::from(t.sp_2))
                    .pt(px(2.))
                    .flex_wrap()
                    .justify_center()
                    .children(actions),
            )
        })
}

pub fn tab_strip(t: ThemeTokens) -> Div {
    hstack(2.).w_full().p(px(2.)).rounded(t.r_md).bg(t.bg)
}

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
            hstack(8.)
                .h(t.control_h_sm)
                .px(t.sp_2)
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
        BadgeTone, BannerTone, badge, floating_dock, floating_surface, keycap, status_banner,
    };

    #[test]
    fn surfaces_badges_and_banners_use_theme_tokens_without_hardcoding() {
        for id in ["graphite", "oled", "studio", "glacier", "daylight", "paper"] {
            let t = ThemeTokens::for_theme(id);
            let mut floating = floating_surface(t);
            assert_eq!(floating.style().background, Some(t.overlay.into()));
            assert_eq!(floating.style().border_color, Some(t.line_strong.into()));

            let mut dock = floating_dock(t);
            assert_eq!(dock.style().background, Some(t.overlay.into()));

            let mut cap = keycap("⌘P", t);
            assert_eq!(cap.style().background, Some(t.selected.into()));

            let mut acc_badge = badge("LIVE", BadgeTone::Accent, t);
            assert_eq!(acc_badge.style().background, Some(t.accent_tint.into()));

            for (tone, ink) in [
                (BannerTone::Info, t.text_dim),
                (BannerTone::Accent, t.text),
                (BannerTone::Danger, t.danger),
            ] {
                let mut line = status_banner("line", "Status", tone, t);
                assert_eq!(line.style().text.color, Some(ink.into()));
            }
        }
    }
}
