//! Main-style list rows (`Compact` / `Standard` 28px / `Comfortable`), keyboard focus rings,
//! active accent bars, hover actions, filename middle-truncation, breadcrumb chips, and
//! virtual scrollbar geometry.
#![allow(dead_code)]

use gpui::{
    AnyElement, Div, ElementId, FontWeight, MouseButton, Pixels, Rgba, SharedString, Stateful, div,
    prelude::*, px, relative, rgba,
};

use super::icons::{self, Glyph, IconSize};
use super::tokens::ThemeTokens;
use super::{ellipsis_text, ellipsis_text_lines, hstack};

/// Shared GPUI hover group name for rows with reveal-on-hover trailing actions.
pub const LIST_ROW_GROUP: &str = "kit-list-row";

/// List row density presets scaled from [`ThemeTokens::row_h`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowDensity {
    Compact,
    #[default]
    Standard,
    Comfortable,
}

impl RowDensity {
    /// Logical row height in pixels derived from `t.row_h` (`28/28/32/36`).
    pub fn height(self, t: ThemeTokens) -> Pixels {
        let base = f32::from(t.row_h);
        match self {
            Self::Compact => px((base - 4.).max(24.)),
            Self::Standard => t.row_h,
            Self::Comfortable => {
                let title_h = (f32::from(t.text_md) * 1.25).ceil() * 2.;
                let meta_h = (f32::from(t.text_xs) * 1.6).round();
                px((base * 2.).max((title_h + 2. + meta_h + 10.).ceil()))
            }
        }
    }
}

/// Visual state options for [`style_list_row`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListRowStyle {
    pub density: RowDensity,
    pub selected: bool,
    pub current: bool,
    pub kb_focused: bool,
    pub disabled: bool,
}

impl ListRowStyle {
    pub const fn new(density: RowDensity) -> Self {
        Self {
            density,
            selected: false,
            current: false,
            kb_focused: false,
            disabled: false,
        }
    }

    pub const fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub const fn current(mut self, current: bool) -> Self {
        self.current = current;
        self
    }

    pub const fn kb_focused(mut self, kb_focused: bool) -> Self {
        self.kb_focused = kb_focused;
        self
    }

    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Non-shifting 1px accent outline overlaid on keyboard-focused list/menu/palette rows.
pub fn kb_focus_ring_overlay(t: ThemeTokens) -> Div {
    div()
        .absolute()
        .inset_0()
        .rounded(t.r_sm)
        .border_1()
        .border_color(t.accent)
}

/// Applies the unified Direction C keyboard focus ring to an interactive row.
pub fn with_kb_focus_ring<B: Styled + ParentElement + FluentBuilder>(
    row: B,
    kb_focused: bool,
    t: ThemeTokens,
) -> B {
    row.when(kb_focused, |d| {
        d.relative().bg(t.hover).child(kb_focus_ring_overlay(t))
    })
}

/// Signature 2px left accent bar identifying the currently playing or active list row.
pub fn active_accent_bar(t: ThemeTokens) -> Div {
    div()
        .absolute()
        .left_0()
        .top(px(4.))
        .bottom(px(4.))
        .w(px(2.))
        .bg(t.accent)
}

/// Decorates an existing `Stateful<Div>` (such as `command_button` or `Role::ListBoxOption`)
/// with main's Direction C row height, subtle hover/selected pill background, left accent bar,
/// keyboard focus ring, and `LIST_ROW_GROUP` hover tracking.
pub fn style_list_row(el: Stateful<Div>, style: ListRowStyle, t: ThemeTokens) -> Stateful<Div> {
    let enabled = !style.disabled;
    let highlight = style.selected || style.current;
    let row_h = style.density.height(t);

    el.group(LIST_ROW_GROUP)
        .relative()
        .w_full()
        .flex_none()
        .h(row_h)
        .min_h(row_h)
        .px(px(10.))
        .flex()
        .items_center()
        .gap(t.sp_2)
        .rounded(t.r_sm)
        .border_1()
        .border_color(rgba(0))
        .text_size(t.text_md)
        .when(style.current, |d| d.child(active_accent_bar(t)))
        .when(style.kb_focused, |d| {
            d.bg(if highlight { t.selected } else { t.hover })
                .text_color(t.text)
                .child(kb_focus_ring_overlay(t))
        })
        .when(highlight && !style.kb_focused, |d| {
            d.bg(t.selected).text_color(t.text)
        })
        .when(!highlight && !style.kb_focused, |d| {
            d.text_color(if enabled { t.text_muted } else { t.text_dim })
                .when(enabled, |d| {
                    d.hover(move |s| s.bg(t.hover).text_color(t.text))
                })
        })
        .when(enabled, |d| {
            d.cursor_pointer()
                .active(move |s| s.bg(t.selected))
                .focus_visible(move |s| s.border_color(t.accent))
        })
        .when(!enabled, |d| d.opacity(0.45).cursor_default())
}

/// Decorates an existing `Stateful<Div>` as a single-line selectable row with a trailing
/// monospace metadata readout and an accent checkmark when `active`.
#[allow(clippy::too_many_arguments)]
pub fn style_select_row(
    el: Stateful<Div>,
    label: impl Into<SharedString>,
    trailing_meta: Option<SharedString>,
    active: bool,
    kb_focused: bool,
    mono: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    let meta = trailing_meta.filter(|s| !s.is_empty());
    style_list_row(
        el,
        ListRowStyle::new(RowDensity::Standard)
            .selected(active)
            .kb_focused(kb_focused),
        t,
    )
    .justify_between()
    .when(mono, |d| d.font_family(t.font_mono))
    .child(ellipsis_text(label).flex_1())
    .child(
        hstack(6.)
            .flex_none()
            .when_some(meta, |d, m| {
                d.child(
                    div()
                        .whitespace_nowrap()
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(m),
                )
            })
            .when(active, |d| {
                d.child(icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
            }),
    )
}

/// Standard interior content layout for a media, command, or file list row.
#[allow(clippy::too_many_arguments)]
pub fn list_row_body(
    leading_icon: Option<Glyph>,
    icon_color: Option<Rgba>,
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    trailing_meta: Option<SharedString>,
    trailing: Option<AnyElement>,
    density: RowDensity,
    active: bool,
    t: ThemeTokens,
) -> Div {
    let sub = subtitle.filter(|s| !s.is_empty());
    let meta = trailing_meta.filter(|m| !m.is_empty());
    let glyph_color = icon_color.unwrap_or(if active { t.accent } else { t.text_dim });
    let title_str = title.into();

    let title_block = if density == RowDensity::Comfortable {
        let title_lines = if sub.is_some() { 1 } else { 2 };
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .child(
                ellipsis_text_lines(title_str, title_lines)
                    .w_full()
                    .text_size(t.text_md)
                    .line_height(relative(1.25)),
            )
            .when_some(sub, |d, s| {
                d.child(
                    ellipsis_text(s)
                        .w_full()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim),
                )
            })
    } else {
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_center()
            .child(middle_ellipsis_title(title_str, t.text_md))
    };

    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap(t.sp_2)
        .when_some(leading_icon, |d, g| {
            let sz = if density == RowDensity::Comfortable {
                IconSize::Md
            } else {
                IconSize::Sm
            };
            d.child(icons::render(g, sz, glyph_color, t))
        })
        .child(title_block)
        .when_some(meta, |d, m| {
            d.child(
                ellipsis_text(m)
                    .flex_shrink_1()
                    .max_w(px(120.))
                    .font_family(t.font_mono)
                    .text_size(t.text_xs)
                    .text_color(t.text_faint),
            )
        })
        .when_some(trailing, |d, el| d.child(el))
}

/// Zero-layout-shift hover action overlay matching main's `with_hover_actions`.
///
/// Resting line paints `title + metadata`; hovering swaps cleanly to `title + actions`
/// using GPUI's `invisible()`/`visible()` so hidden controls never intercept clicks.
pub fn with_hover_actions(
    row: Stateful<Div>,
    gap: f32,
    title: impl Fn() -> Div,
    metadata: Option<Div>,
    actions: impl IntoElement,
) -> Stateful<Div> {
    let line = || hstack(gap).w_full().child(title());
    row.group(LIST_ROW_GROUP).child(
        div()
            .relative()
            .flex_1()
            .min_w(px(0.))
            .child(
                line()
                    .children(metadata)
                    .group_hover(LIST_ROW_GROUP, |s| s.invisible()),
            )
            .child(
                line()
                    .absolute()
                    .inset_0()
                    .invisible()
                    .group_hover(LIST_ROW_GROUP, |s| s.visible())
                    .child(actions),
            ),
    )
}

/// Compact trailing icon button inside a list row, optionally revealed only on row hover.
pub fn row_action_icon(
    id: impl Into<ElementId>,
    glyph: Glyph,
    active_accent: bool,
    always_visible: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(t.icon_sm + px(6.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.r_sm)
        .cursor_pointer()
        .when(!always_visible && !active_accent, |d| {
            d.invisible().group_hover(LIST_ROW_GROUP, |s| s.visible())
        })
        .hover(move |s| s.bg(t.surface))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(icons::render(
            glyph,
            IconSize::Sm,
            if active_accent { t.accent } else { t.text_dim },
            t,
        ))
}

/// Splits a long media filename into `(truncatable_prefix, fixed_tail)` so narrow sidebars
/// middle-truncate `prefix` with `…` while keeping the distinguishing suffix and extension.
pub fn split_filename_tail(title: &str) -> (&str, Option<&str>) {
    let Some(dot_idx) = title.rfind('.').filter(|&idx| idx > 0) else {
        return (title, None);
    };
    let ext = &title[dot_idx + 1..];
    if ext.is_empty() || ext.len() > 5 || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return (title, None);
    }
    let stem = &title[..dot_idx];
    if stem.chars().count() <= 10 {
        return (title, None);
    }
    let Some((split_at, _)) = stem.char_indices().rev().nth(2) else {
        return (title, None);
    };
    if split_at == 0 {
        return (title, None);
    }
    (&title[..split_at], Some(&title[split_at..]))
}

/// Single-line title that preserves trailing suffix + `.ext` when truncated.
pub fn middle_ellipsis_title(title: SharedString, text_size: Pixels) -> Div {
    let raw = title.as_ref();
    if let (prefix, Some(tail)) = split_filename_tail(raw) {
        let prefix_str = SharedString::from(prefix.to_owned());
        let tail_str = SharedString::from(tail.to_owned());
        div()
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .flex()
            .items_center()
            .text_size(text_size)
            .child(ellipsis_text(prefix_str).flex_shrink_1())
            .child(div().flex_none().whitespace_nowrap().child(tail_str))
    } else {
        ellipsis_text(title).flex_1().text_size(text_size)
    }
}

/// Horizontal breadcrumb bar container for directory/source path navigation.
pub fn breadcrumb_bar(t: ThemeTokens) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .overflow_hidden()
        .flex()
        .items_center()
        .gap(t.sp_1)
}

/// Subtle `/` separator between breadcrumb chips.
pub fn breadcrumb_sep(t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .text_size(t.text_xs)
        .text_color(t.text_faint)
        .child("/")
}

/// Compact breadcrumb chip (`current = true` emphasizes active location; ancestors show hover).
pub fn breadcrumb_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    current: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .min_w(px(0.))
        .max_w(px(180.))
        .h(px((f32::from(t.control_h_sm) - 2.).max(20.)))
        .px(px(6.))
        .flex()
        .items_center()
        .rounded(t.r_sm)
        .border_1()
        .border_color(if current { t.line } else { rgba(0) })
        .text_size(t.text_sm)
        .when(current, |d| {
            d.bg(t.surface)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
        })
        .when(!current, |d| {
            d.cursor_pointer()
                .text_color(t.text_muted)
                .hover(move |s| s.bg(t.hover).text_color(t.text))
                .active(move |s| s.bg(t.selected))
                .focus_visible(move |s| s.border_color(t.accent))
        })
        .child(ellipsis_text(label))
}

/// Computes `(thumb_top, thumb_height)` for a vertical virtual scrollbar track.
pub fn scrollbar_geometry(view_h: f32, max_y: f32, offset: f32) -> Option<(f32, f32)> {
    if !view_h.is_finite()
        || !max_y.is_finite()
        || !offset.is_finite()
        || max_y <= 1.
        || view_h <= 20.
    {
        return None;
    }
    let max_thumb = view_h * 0.8;
    let thumb_h = (view_h * (view_h / (view_h + max_y))).clamp(24.0_f32.min(max_thumb), max_thumb);
    let top = (-offset).clamp(0., max_y) / max_y * (view_h - thumb_h);
    Some((top, thumb_h))
}

#[cfg(test)]
mod tests {
    use gpui::{CursorStyle, InteractiveElement, Styled, Visibility, div, px};

    use super::super::icons::Glyph;
    use super::super::model::{Appearance, UiSize};
    use super::super::tokens::ThemeTokens;
    use super::{
        ListRowStyle, RowDensity, breadcrumb_chip, row_action_icon, scrollbar_geometry,
        split_filename_tail, style_list_row,
    };

    #[test]
    fn row_densities_scale_cleanly_across_ui_sizes() {
        for size in UiSize::ALL {
            let t = Appearance::default().with_size(size).tokens();
            let compact = f32::from(RowDensity::Compact.height(t));
            let standard = f32::from(RowDensity::Standard.height(t));
            let comfortable = f32::from(RowDensity::Comfortable.height(t));
            assert_eq!(standard, f32::from(t.row_h));
            assert!(compact >= 24. && compact <= standard);
            assert!(comfortable >= standard * 2.);
        }
        let std_t = ThemeTokens::default();
        assert_eq!(RowDensity::Standard.height(std_t), px(28.));
    }

    #[test]
    fn list_row_styling_handles_current_selected_kb_and_disabled() {
        let t = ThemeTokens::for_theme("graphite");
        let mut current = style_list_row(
            div().id("cur"),
            ListRowStyle::new(RowDensity::Standard).current(true),
            t,
        );
        assert_eq!(current.style().background, Some(t.selected.into()));
        assert_eq!(
            current.style().mouse_cursor,
            Some(CursorStyle::PointingHand)
        );

        let mut disabled = style_list_row(
            div().id("dis"),
            ListRowStyle::new(RowDensity::Standard).disabled(true),
            t,
        );
        assert_eq!(disabled.style().opacity, Some(0.45));
        assert_eq!(disabled.style().mouse_cursor, Some(CursorStyle::Arrow));

        let mut hidden = row_action_icon("act", Glyph::Star, false, false, t);
        assert_eq!(
            hidden.style().visibility.unwrap_or_default(),
            Visibility::Hidden
        );
        let mut pinned = row_action_icon("act2", Glyph::StarFill, true, false, t);
        assert_eq!(
            pinned.style().visibility.unwrap_or_default(),
            Visibility::Visible
        );

        let mut crumb = breadcrumb_chip("bc", "Movies", false, t);
        assert_eq!(crumb.style().mouse_cursor, Some(CursorStyle::PointingHand));
    }

    #[test]
    fn split_filename_tail_and_scrollbar_math_stay_safe() {
        assert_eq!(
            split_filename_tail("2026年春季旅行纪录片最终调色母版第02集.mkv"),
            ("2026年春季旅行纪录片最终调色母版第", Some("02集.mkv"))
        );
        assert_eq!(split_filename_tail("short.mp4"), ("short.mp4", None));
        let (top, h) = scrollbar_geometry(200., 600., 0.).unwrap();
        assert_eq!(top, 0.);
        assert!((h - 50.).abs() < 1e-4);
        assert!(scrollbar_geometry(f32::NAN, 100., 0.).is_none());
    }
}
