//! Shared GPUI component kit: icons, buttons, badges, cards, headers, tab strips,
//! separators, tooltips, text inputs, form controls, virtualized list rows, and modal shells.

mod button;
pub(super) mod copy;
pub(super) mod dock_panel;
pub(super) mod form;
pub(super) mod list_row;
pub(super) mod modal;
pub(super) mod text_buffer;
pub(super) mod text_field;

pub(in crate::ui) use button::{
    Button, ButtonSize, ButtonVariant, bordered_button, icon_on_ghost, text_button,
};

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Div, ElementId, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, Rgba, SharedString, Stateful, Styled,
    Svg, Window, div, prelude::FluentBuilder, px, svg,
};

use crate::assets::Icon;
use crate::theme::{SPACE_MD, SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

/// Builds a stable GPUI [`ElementId`] from a static prefix and any hashable key,
/// backed by a single process-wide `RandomState` hasher so dynamic rows never keep
/// raw paths/URLs in element IDs or inherit stale pointer state across reorderings.
pub(in crate::ui) fn stable_element_id(
    prefix: &'static str,
    key: impl std::hash::Hash,
) -> ElementId {
    (prefix, stable_ui_hash(key)).into()
}

/// Process-local identity for controls and their associated confirmations.
pub(in crate::ui) fn stable_ui_hash(key: impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::LazyLock;

    static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    HASHER.hash_one(key)
}

#[inline]
fn is_line_break_char(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\x0B' | '\x0C' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}

/// Flattens embedded line breaks into single spaces so external metadata labels
/// and titles never split onto unexpected lines or hit platform line-break quirks.
fn normalize_single_line(text: SharedString) -> SharedString {
    // Fast byte scan: almost all UI labels contain none of these lead bytes,
    // avoiding UTF-8 decoding and any heap allocation.
    let has_candidate = text
        .as_bytes()
        .iter()
        .any(|&b| matches!(b, b'\n' | b'\r' | 0x0B | 0x0C | 0xC2 | 0xE2));
    if !has_candidate || !text.contains(is_line_break_char) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            c if is_line_break_char(c) => out.push(' '),
            other => out.push(other),
        }
    }
    SharedString::from(out)
}

/// Returns a shrink-safe (`min_w(0)` + `overflow_hidden`) single-line text
/// container using native GPUI truncation (`"…"`).
///
/// Callers may chain layout and text styling (`.flex_1()`, `.w_full()`,
/// `.max_w(...)`, `.text_size(...)`, `.text_color(...)`, `.font_family(...)`,
/// `.text_right()`, etc.) directly on the returned [`Div`].
pub(in crate::ui) fn ellipsis_text(text: impl Into<SharedString>) -> Div {
    ellipsis_text_lines(text, 1)
}

/// Returns a shrink-safe (`min_w(0)` + `overflow_hidden`) single- or multi-line
/// text container using native GPUI truncation (`"…"`).
///
/// Single-line (`max_lines <= 1`) uses `.truncate()` (`whitespace_nowrap` +
/// `text_ellipsis`). Multi-line (`max_lines >= 2`) keeps default wrapping
/// (`WhiteSpace::Normal`) with `.text_ellipsis().line_clamp(max_lines)` — never
/// chaining `.truncate()`, which sets `whitespace_nowrap` and disables
/// `truncate_wrapped_line`.
pub(in crate::ui) fn ellipsis_text_lines(text: impl Into<SharedString>, max_lines: usize) -> Div {
    let text = normalize_single_line(text.into());
    if max_lines <= 1 {
        div().min_w(px(0.)).overflow_hidden().truncate().child(text)
    } else {
        div()
            .min_w(px(0.))
            .overflow_hidden()
            .text_ellipsis()
            .line_clamp(max_lines)
            .child(text)
    }
}

/// Single-line truncated title whose glyph ink sweeps horizontally from `played_color`
/// (`0.0..ratio`) to `unplayed_color` (`ratio..1.0`) across the actual shaped glyph width.
///
/// Falls back to zero-canvas [`ellipsis_text`] whenever `ratio` is absent/`< 0.01`
/// (`unplayed_color`) or `>= 0.98` (`played_color`).
pub(in crate::ui) fn progressive_gray_title(
    text: impl Into<SharedString>,
    ratio: Option<f32>,
    font_size: gpui::Pixels,
    played_color: Rgba,
    unplayed_color: Rgba,
) -> Div {
    let text = normalize_single_line(text.into());
    let Some(r) = ratio.filter(|r| r.is_finite() && *r > 0.0) else {
        return ellipsis_text(text)
            .flex_1()
            .text_size(font_size)
            .text_color(unplayed_color);
    };
    let clamped = r.clamp(0.0, 1.0);
    if clamped < 0.01 {
        return ellipsis_text(text)
            .flex_1()
            .text_size(font_size)
            .text_color(unplayed_color);
    }
    if clamped >= 0.98 || played_color == unplayed_color {
        return ellipsis_text(text)
            .flex_1()
            .text_size(font_size)
            .text_color(played_color);
    }
    let line_h = px((f32::from(font_size) * 1.35).ceil());
    div()
        .flex_1()
        .min_w(px(0.))
        .h(line_h)
        .overflow_hidden()
        .child(
            gpui::canvas(
                move |bounds, w, _| {
                    let avail_w = bounds.size.width;
                    let font = w.text_style().font();
                    if text.is_empty() || f32::from(avail_w) <= 1.0 {
                        let empty = w.text_system().shape_line(
                            SharedString::new_static(""),
                            font_size,
                            &[],
                            None,
                        );
                        return (empty.clone(), empty);
                    }
                    let probe_run = gpui::TextRun {
                        len: text.len(),
                        font: font.clone(),
                        color: unplayed_color.into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let (shown, _) = w
                        .text_system()
                        .line_wrapper(font.clone(), font_size)
                        .truncate_line(
                            text.clone(),
                            avail_w,
                            "…",
                            std::slice::from_ref(&probe_run),
                            gpui::TruncateFrom::End,
                        );
                    let played_run = gpui::TextRun {
                        len: shown.len(),
                        font: font.clone(),
                        color: played_color.into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let unplayed_run = gpui::TextRun {
                        len: shown.len(),
                        font,
                        color: unplayed_color.into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let played_line =
                        w.text_system()
                            .shape_line(shown.clone(), font_size, &[played_run], None);
                    let unplayed_line =
                        w.text_system()
                            .shape_line(shown, font_size, &[unplayed_run], None);
                    (played_line, unplayed_line)
                },
                move |bounds, (played_line, unplayed_line), w, cx| {
                    let text_w = f32::from(played_line.width)
                        .min(f32::from(bounds.size.width))
                        .max(0.0);
                    if text_w <= 0.0 {
                        return;
                    }
                    let origin = gpui::point(
                        bounds.origin.x,
                        bounds.origin.y + (bounds.size.height - line_h) * 0.5,
                    );
                    let split_w = (text_w * clamped).clamp(0.0, f32::from(bounds.size.width));
                    let split_x = bounds.origin.x + px(split_w);
                    let parent_mask = w.content_mask().bounds;

                    let left_bounds = gpui::Bounds::new(
                        bounds.origin,
                        gpui::size(px(split_w), bounds.size.height),
                    )
                    .intersect(&parent_mask);
                    if f32::from(left_bounds.size.width) > 0.0
                        && f32::from(left_bounds.size.height) > 0.0
                    {
                        w.with_content_mask(
                            Some(gpui::ContentMask {
                                bounds: left_bounds,
                            }),
                            |w| {
                                let _ = played_line.paint(
                                    origin,
                                    line_h,
                                    gpui::TextAlign::Left,
                                    None,
                                    w,
                                    cx,
                                );
                            },
                        );
                    }

                    let right_w = (f32::from(bounds.size.width) - split_w).max(0.0);
                    let right_bounds = gpui::Bounds::new(
                        gpui::point(split_x, bounds.origin.y),
                        gpui::size(px(right_w), bounds.size.height),
                    )
                    .intersect(&parent_mask);
                    if f32::from(right_bounds.size.width) > 0.0
                        && f32::from(right_bounds.size.height) > 0.0
                    {
                        w.with_content_mask(
                            Some(gpui::ContentMask {
                                bounds: right_bounds,
                            }),
                            |w| {
                                let _ = unplayed_line.paint(
                                    origin,
                                    line_h,
                                    gpui::TextAlign::Left,
                                    None,
                                    w,
                                    cx,
                                );
                            },
                        );
                    }
                },
            )
            .size_full(),
        )
}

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

fn tip_label_wraps(label: &str) -> bool {
    label.chars().count() > 36 || label.contains('\n') || label.contains('\r')
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme.unwrap_or_else(|| ThemeTokens::of(cx));
        let fonts = ThemeFonts::of(cx);
        let wrap_label = tip_label_wraps(&self.label);
        let label = if wrap_label {
            div().min_w(px(0.)).flex_1().child(self.label.clone())
        } else {
            div().whitespace_nowrap().child(self.label.clone())
        };
        div().pt(px(SPACE_SM)).px(px(SPACE_SM)).pb(px(28.)).child(
            div()
                // Wrapped labels need a width-constrained surface; otherwise
                // the flex row can shrink-wrap the first line while text wraps
                // beyond the painted background.
                .when(wrap_label, |d| d.w_full())
                .min_h(t.control_h_sm)
                .max_w(px(420.))
                .px(px(SPACE_SM))
                .flex()
                .when(wrap_label, |d| d.items_start())
                .when(!wrap_label, |d| d.items_center())
                .gap(px(10.))
                .rounded(t.radius_sm)
                .bg(t.panel)
                .border_1()
                .border_color(t.line_strong)
                .font_family(fonts.ui)
                .text_size(t.text_md)
                .text_color(t.text)
                .child(label)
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

#[cfg(test)]
mod tests {
    use gpui::{Overflow, SharedString, Styled, TextOverflow, WhiteSpace, px};

    use super::{
        ellipsis_text, ellipsis_text_lines, normalize_single_line, progressive_gray_title,
        tip_label_wraps,
    };

    #[test]
    fn tooltip_long_comment_previews_use_wrapping_layout() {
        assert!(!tip_label_wraps("评论"));
        assert!(tip_label_wraps("评论：这是一条包含多行内容的较长评论预览".repeat(3).as_str()));
        assert!(tip_label_wraps("第一行\n第二行"));
    }

    #[test]
    fn normalize_single_line_flattens_crlf_lf_cr_unicode_breaks_and_borrows_clean_text() {
        let clean = SharedString::from("3 秒精细快退快进、1.15× 字幕缩放");
        let clean_out = normalize_single_line(clean.clone());
        assert_eq!(clean_out, clean);
        assert!(std::ptr::eq(clean_out.as_ptr(), clean.as_ptr()));

        let clean_with_ellipsis = SharedString::from("管理与发现插件…");
        let clean_ellipsis_out = normalize_single_line(clean_with_ellipsis.clone());
        assert_eq!(clean_ellipsis_out, clean_with_ellipsis);
        assert!(std::ptr::eq(
            clean_ellipsis_out.as_ptr(),
            clean_with_ellipsis.as_ptr()
        ));

        let empty = SharedString::from("");
        assert_eq!(normalize_single_line(empty.clone()), empty);

        assert_eq!(
            normalize_single_line(SharedString::from("a\nb\r\nc\rd")).as_ref(),
            "a b c d"
        );
        assert_eq!(
            normalize_single_line(SharedString::from("a\x0Bb\x0Cc\u{0085}d\u{2028}e\u{2029}f"))
                .as_ref(),
            "a b c d e f"
        );
        assert_eq!(
            normalize_single_line(SharedString::from("\r\n\r\n")).as_ref(),
            "  "
        );
    }

    #[test]
    fn ellipsis_helpers_configure_native_single_and_multi_line_truncation() {
        for mut single in [
            ellipsis_text("title"),
            ellipsis_text_lines("title", 0),
            ellipsis_text_lines("title", 1),
        ] {
            let style = single.style();
            assert_eq!(style.min_size.width, Some(px(0.).into()));
            assert_eq!(style.overflow.x, Some(Overflow::Hidden));
            assert_eq!(style.overflow.y, Some(Overflow::Hidden));
            assert_eq!(style.text.white_space, Some(WhiteSpace::Nowrap));
            assert_eq!(
                style.text.text_overflow,
                Some(TextOverflow::Truncate(SharedString::new_static("…")))
            );
            assert_eq!(style.text.line_clamp, None);
        }

        let mut two_line = ellipsis_text_lines("line 1\nline 2", 2);
        let style = two_line.style();
        assert_eq!(style.min_size.width, Some(px(0.).into()));
        assert_eq!(style.overflow.x, Some(Overflow::Hidden));
        assert_eq!(style.overflow.y, Some(Overflow::Hidden));
        // Multi-line clamp must keep default WhiteSpace::Normal so GPUI runs truncate_wrapped_line.
        assert_eq!(style.text.white_space, None);
        assert_eq!(
            style.text.text_overflow,
            Some(TextOverflow::Truncate(SharedString::new_static("…")))
        );
        assert_eq!(style.text.line_clamp, Some(2));
    }

    #[test]
    fn progressive_gray_title_uses_native_fast_path_at_endpoints_and_canvas_for_partial_ratios() {
        let t = crate::theme::ThemeTokens::resolve_scaled(
            "graphite",
            None,
            iris_core::settings::UiSize::Standard,
        );
        for (ratio, expected_color) in [
            (None, t.text_muted),
            (Some(0.0), t.text_muted),
            (Some(0.005), t.text_muted),
            (Some(f32::NAN), t.text_muted),
            (Some(0.98), t.text_faint),
            (Some(1.0), t.text_faint),
        ] {
            let mut el = progressive_gray_title(
                "P1 · 课程导学",
                ratio,
                t.text_sm,
                t.text_faint,
                t.text_muted,
            );
            let style = el.style();
            assert_eq!(style.text.color, Some(expected_color.into()));
            assert_eq!(style.text.white_space, Some(WhiteSpace::Nowrap));
        }

        let mut partial = progressive_gray_title(
            "P2 · 核心概念讲解",
            Some(0.45),
            t.text_sm,
            t.text_faint,
            t.text_muted,
        );
        let partial_style = partial.style();
        assert_eq!(partial_style.min_size.width, Some(px(0.).into()));
        assert_eq!(partial_style.overflow.x, Some(Overflow::Hidden));
        assert_eq!(partial_style.text.white_space, None);
    }
}
