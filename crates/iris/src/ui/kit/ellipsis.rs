//! Safe single-line ellipsized text primitive (`ellipsis_text`).
//!
//! Works around a `gpui 0.2.2` `TextLayout` bug (`elements/text.rs`): GPUI's
//! built-in `.text_ellipsis()` captures `let mut runs` outside the
//! `request_measured_layout` closure and mutates `runs` in place via
//! `LineWrapper::truncate_line`. When Taffy measures a flex item narrow/zero
//! first and wider on a subsequent pass, the mutated `runs[0].len` (e.g. `3`
//! from `"…"`) stays shorter than the freshly cloned original text and can land
//! inside a multi-byte UTF-8 character, causing Windows DirectWrite to panic
//! with `end byte index N is not a char boundary`.
//!
//! `EllipsisText` always allocates a fresh `TextRun` matching the truncated
//! output length on every shaping pass.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, AvailableSpace, Bounds, Div, Element, ElementId, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, LineWrapper, ParentElement, Pixels, SharedString, Size, Styled,
    TextStyle, Window, WrappedLine, div, px,
};
use unicode_segmentation::UnicodeSegmentation;

const ELLIPSIS: &str = "…";
const RESHAPE_TOLERANCE_PX: f32 = 0.5;

/// Returns a shrink-safe (`min_w(0)` + `overflow_hidden`) single-line text
/// container that truncates overflow with `"…"` without mutating `TextRun`
/// lengths across Taffy re-measurement passes.
///
/// Callers may chain layout and text styling (`.flex_1()`, `.w_full()`,
/// `.max_w(...)`, `.text_size(...)`, `.text_color(...)`, `.font_family(...)`,
/// `.text_right()`, etc.) directly on the returned [`Div`]; `Div::request_layout`
/// applies those styles before laying out the inner [`EllipsisText`] leaf.
pub(in crate::ui) fn ellipsis_text(text: impl Into<SharedString>) -> Div {
    div()
        .min_w(px(0.))
        .overflow_hidden()
        .child(EllipsisText::new(text.into()))
}

#[inline]
fn is_line_break_char(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\x0B' | '\x0C' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}

/// Normalize embedded line breaks into single spaces so single-line shaping
/// never emits extra lines, hits newline assertions, or overflows DirectWrite's
/// fixed 4-line metrics buffer.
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

#[inline]
fn is_standalone_grapheme_char(ch: char) -> bool {
    // ASCII (line breaks are already normalized to spaces) and CJK Unified
    // Ideographs (U+4E00..=U+9FFF) are always standalone `Other` graphemes,
    // so two adjacent ones never belong to the same extended grapheme cluster.
    ch.is_ascii() || matches!(ch, '\u{4E00}'..='\u{9FFF}')
}

/// Snap a truncation prefix byte offset backward so it never splits a
/// multi-codepoint grapheme cluster (e.g. ZWJ emoji `👨‍👩‍👧‍👦`, flag `🇺🇸`,
/// skin-tone modifier, or combining mark `e\u{0301}`).
fn snap_prefix_to_grapheme_boundary(text: &str, prefix_len: usize) -> usize {
    if prefix_len == 0 || prefix_len >= text.len() {
        return prefix_len.min(text.len());
    }
    let bytes = text.as_bytes();
    if bytes[prefix_len - 1] < 0x80 && bytes[prefix_len] < 0x80 {
        return prefix_len;
    }
    if text.is_char_boundary(prefix_len)
        && let (Some(prev), Some(next)) = (
            text[..prefix_len].chars().next_back(),
            text[prefix_len..].chars().next(),
        )
        && is_standalone_grapheme_char(prev)
        && is_standalone_grapheme_char(next)
    {
        return prefix_len;
    }
    let mut last_boundary = 0;
    for (idx, _) in UnicodeSegmentation::grapheme_indices(text, true) {
        if idx > prefix_len {
            break;
        }
        last_boundary = idx;
    }
    last_boundary
}

fn truncate_with_grapheme_safety(
    line_wrapper: &mut LineWrapper,
    text: &SharedString,
    max_width: Pixels,
) -> (SharedString, bool) {
    // Pass an empty Vec so `update_runs_after_truncation` is a zero-allocation
    // no-op; we always build a fresh TextRun matching `shaped_text.len()` below.
    let mut empty_runs = Vec::new();
    let out = line_wrapper.truncate_line(text.clone(), max_width, ELLIPSIS, &mut empty_runs);
    if std::ptr::eq(out.as_ptr(), text.as_ptr()) && out.len() == text.len() {
        return (out, false);
    }
    let did_truncate = out.as_ref() != text.as_ref();
    if !did_truncate {
        return (out, false);
    }
    let Some(prefix_len) = out.len().checked_sub(ELLIPSIS.len()) else {
        return (out, true);
    };
    let snapped = snap_prefix_to_grapheme_boundary(text.as_ref(), prefix_len);
    if snapped == prefix_len {
        return (out, true);
    }
    let mut fixed = String::with_capacity(snapped + ELLIPSIS.len());
    fixed.push_str(&text[..snapped]);
    fixed.push_str(ELLIPSIS);
    let fixed = SharedString::from(fixed);
    let still_truncated = fixed.as_ref() != text.as_ref();
    (fixed, still_truncated)
}

#[inline]
fn finite_non_negative_width(width: Pixels) -> Pixels {
    if f32::from(width).is_finite() {
        width.max(px(0.))
    } else {
        px(0.)
    }
}

fn resolve_truncate_width(
    known_width: Option<Pixels>,
    available_width: AvailableSpace,
) -> Option<Pixels> {
    let raw = known_width.or(match available_width {
        AvailableSpace::Definite(x) => Some(x),
        AvailableSpace::MinContent | AvailableSpace::MaxContent => None,
    })?;
    f32::from(raw).is_finite().then(|| raw.max(px(0.)))
}

fn reported_measure_width(content_width: Pixels, truncate_width: Option<Pixels>) -> Pixels {
    let ceiled = finite_non_negative_width(content_width).ceil();
    match truncate_width {
        Some(max_w) => ceiled.min(max_w),
        None => ceiled,
    }
}

fn can_reuse_measurement(
    truncated: bool,
    truncate_width: Option<Pixels>,
    content_width: Pixels,
    requested_width: Option<Pixels>,
) -> bool {
    if truncate_width == requested_width {
        return true;
    }
    if !truncated {
        return match requested_width {
            None => true,
            Some(req_w) => content_width <= req_w,
        };
    }
    false
}

fn should_reshape_for_bounds(
    truncated: bool,
    truncate_width: Option<Pixels>,
    content_width: Pixels,
    target_w: Pixels,
) -> bool {
    let tol = px(RESHAPE_TOLERANCE_PX);
    if truncate_width.is_some_and(|w| (target_w - w).abs() <= tol) {
        return false;
    }
    let grew_past_truncation = truncated && truncate_width.is_some_and(|w| target_w > w + tol);
    let overflows_bounds = content_width > target_w + tol;
    grew_past_truncation || overflows_bounds
}

fn same_font_fields(a: &TextStyle, b: &TextStyle) -> bool {
    a.font_family == b.font_family
        && a.font_weight == b.font_weight
        && a.font_style == b.font_style
        && a.font_features == b.font_features
        && a.font_fallbacks == b.font_fallbacks
}

fn same_decoration_fields(a: &TextStyle, b: &TextStyle) -> bool {
    a.color == b.color
        && a.background_color == b.background_color
        && a.underline == b.underline
        && a.strikethrough == b.strikethrough
}

fn shape_line_unwrapped(
    shaped_text: SharedString,
    text_style: &TextStyle,
    font_size: Pixels,
    window: &mut Window,
) -> Option<WrappedLine> {
    // Always build a fresh run matching `shaped_text.len()` so platform shaping
    // (especially Windows DirectWrite) never slices inside a UTF-8 char.
    // Pass `wrap_width = None` so `LineLayoutCache` shares entries across
    // container widths / resize frames and exposes the true unwrapped width.
    let runs = [text_style.to_run(shaped_text.len())];
    window
        .text_system()
        .shape_text(shaped_text, font_size, &runs, None, None)
        .ok()
        .and_then(|mut lines| lines.drain(..).next())
}

struct EllipsisLayoutInner {
    line: Option<WrappedLine>,
    line_height: Pixels,
    truncate_width: Option<Pixels>,
    truncated: bool,
    content_width: Pixels,
    size: Size<Pixels>,
    bounds: Option<Bounds<Pixels>>,
}

fn shape_single_line(
    text: &SharedString,
    text_style: &TextStyle,
    font_size: Pixels,
    line_height: Pixels,
    truncate_width: Option<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> EllipsisLayoutInner {
    if text.is_empty() {
        return EllipsisLayoutInner {
            line: None,
            line_height,
            truncate_width,
            truncated: false,
            content_width: px(0.),
            size: Size {
                width: px(0.),
                height: line_height,
            },
            bounds: None,
        };
    }

    let (shaped_text, mut truncated) = if let Some(max_width) = truncate_width {
        let mut line_wrapper = cx.text_system().line_wrapper(text_style.font(), font_size);
        truncate_with_grapheme_safety(&mut line_wrapper, text, max_width)
    } else {
        (text.clone(), false)
    };

    let mut line = shape_line_unwrapped(shaped_text, text_style, font_size, window);
    let mut content_width = line.as_ref().map_or(px(0.), |l| l.unwrapped_layout.width);

    // `LineWrapper::truncate_line` sums isolated char widths and uses `.floor()`,
    // so kerning, fallback fonts, or subpixel rounding can leave the shaped line
    // slightly wider than `max_width`. Run at most one bounded corrective pass
    // so overflowing text gets an ellipsis instead of hard-clipping mid-glyph.
    if let Some(max_width) = truncate_width
        && f32::from(content_width).is_finite()
        && content_width > max_width + px(RESHAPE_TOLERANCE_PX)
        && line.as_ref().is_some_and(|l| l.text.as_ref() != ELLIPSIS)
    {
        let excess = content_width - max_width;
        let corrected_max = (max_width - excess - px(1.)).max(px(0.));
        let mut line_wrapper = cx.text_system().line_wrapper(text_style.font(), font_size);
        let (retry_text, retry_truncated) =
            truncate_with_grapheme_safety(&mut line_wrapper, text, corrected_max);
        if line
            .as_ref()
            .is_none_or(|l| l.text.as_ref() != retry_text.as_ref())
        {
            truncated = retry_truncated;
            line = shape_line_unwrapped(retry_text, text_style, font_size, window);
            content_width = line.as_ref().map_or(px(0.), |l| l.unwrapped_layout.width);
        }
    }

    let size = Size {
        width: reported_measure_width(content_width, truncate_width),
        height: line_height,
    };

    EllipsisLayoutInner {
        line,
        line_height,
        truncate_width,
        truncated,
        content_width,
        size,
        bounds: None,
    }
}

struct EllipsisText {
    text: SharedString,
}

impl EllipsisText {
    fn new(text: SharedString) -> Self {
        Self {
            text: normalize_single_line(text),
        }
    }
}

struct EllipsisLayoutCell {
    text: SharedString,
    text_style: TextStyle,
    font_size: Pixels,
    line_height: Pixels,
    inner: Option<EllipsisLayoutInner>,
}

struct EllipsisLayoutState {
    cell: Rc<RefCell<EllipsisLayoutCell>>,
}

impl IntoElement for EllipsisText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for EllipsisText {
    type RequestLayoutState = EllipsisLayoutState;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let text_style = window.text_style();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let line_height = text_style
            .line_height
            .to_pixels(font_size.into(), window.rem_size());
        let text = std::mem::take(&mut self.text);
        let cell = Rc::new(RefCell::new(EllipsisLayoutCell {
            text,
            text_style,
            font_size,
            line_height,
            inner: None,
        }));

        let layout_id = window.request_measured_layout(Default::default(), {
            let cell = Rc::clone(&cell);
            move |known_dimensions, available_space, window, cx| {
                let truncate_width =
                    resolve_truncate_width(known_dimensions.width, available_space.width);
                let measured = {
                    let state = cell.borrow();
                    if let Some(cached) = state.inner.as_ref()
                        && can_reuse_measurement(
                            cached.truncated,
                            cached.truncate_width,
                            cached.content_width,
                            truncate_width,
                        )
                    {
                        return Size {
                            width: reported_measure_width(cached.content_width, truncate_width),
                            height: cached.size.height,
                        };
                    }
                    shape_single_line(
                        &state.text,
                        &state.text_style,
                        state.font_size,
                        state.line_height,
                        truncate_width,
                        window,
                        cx,
                    )
                };
                let size = measured.size;
                cell.borrow_mut().inner = Some(measured);
                size
            }
        });

        (layout_id, EllipsisLayoutState { cell })
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let target_w = finite_non_negative_width(bounds.size.width);
        let reshaped = {
            let cell = state.cell.borrow();
            let needs_reshape = match cell.inner.as_ref() {
                None => true,
                Some(_) if cell.text.is_empty() => false,
                Some(inner) => should_reshape_for_bounds(
                    inner.truncated,
                    inner.truncate_width,
                    inner.content_width,
                    target_w,
                ),
            };
            needs_reshape.then(|| {
                shape_single_line(
                    &cell.text,
                    &cell.text_style,
                    cell.font_size,
                    cell.line_height,
                    Some(target_w),
                    window,
                    cx,
                )
            })
        };
        let mut cell = state.cell.borrow_mut();
        if let Some(reshaped) = reshaped {
            cell.inner = Some(reshaped);
        }
        if let Some(inner) = cell.inner.as_mut() {
            inner.bounds = Some(bounds);
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let cell = state.cell.borrow();
        let Some(inner) = cell.inner.as_ref() else {
            return;
        };
        let Some(bounds) = inner.bounds else {
            return;
        };
        let Some(line) = inner.line.as_ref() else {
            return;
        };
        let paint_style = window.text_style();
        let text_align = paint_style.text_align;

        // `Div` resolves `.hover()` / `.active()` / `.group_hover()` styles in
        // `paint()` (after `request_layout` and `prepaint`). Re-decorate via
        // `LineLayoutCache` when paint-time styling diverges from layout time.
        let paint_font_size = paint_style.font_size.to_pixels(window.rem_size());
        let font_changed =
            paint_font_size != cell.font_size || !same_font_fields(&paint_style, &cell.text_style);
        let decoration_changed = !same_decoration_fields(&paint_style, &cell.text_style);

        let redecorated;
        let active_line = if font_changed {
            let target_w = finite_non_negative_width(bounds.size.width);
            redecorated = shape_single_line(
                &cell.text,
                &paint_style,
                paint_font_size,
                inner.line_height,
                Some(target_w),
                window,
                cx,
            )
            .line;
            match redecorated.as_ref() {
                Some(l) => l,
                None => return,
            }
        } else if decoration_changed {
            redecorated =
                shape_line_unwrapped(line.text.clone(), &paint_style, cell.font_size, window);
            redecorated.as_ref().unwrap_or(line)
        } else {
            line
        };

        let _ = active_line.paint_background(
            bounds.origin,
            inner.line_height,
            text_align,
            Some(bounds),
            window,
            cx,
        );
        let _ = active_line.paint(
            bounds.origin,
            inner.line_height,
            text_align,
            Some(bounds),
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn snap_prefix_to_grapheme_boundary_preserves_zwj_flags_and_combining_marks() {
        // ASCII fast path
        assert_eq!(snap_prefix_to_grapheme_boundary("hello world", 5), 5);
        assert_eq!(snap_prefix_to_grapheme_boundary("hello", 0), 0);
        assert_eq!(snap_prefix_to_grapheme_boundary("hello", 99), 5);

        // CJK standalone fast path
        let cjk = "3 秒精细快退快进";
        assert_eq!(snap_prefix_to_grapheme_boundary(cjk, 5), 5); // after "3 秒"
        assert_eq!(snap_prefix_to_grapheme_boundary(cjk, 8), 8); // after "3 秒精"

        // Combining mark: "e\u{0301}x" (bytes: 0='e', 1..3='\u{0301}', 3='x')
        let combining = "e\u{0301}x";
        assert_eq!(snap_prefix_to_grapheme_boundary(combining, 1), 0);
        assert_eq!(snap_prefix_to_grapheme_boundary(combining, 3), 3);

        // Japanese combining voiced sound mark: "か\u{3099}き"
        let kana = "か\u{3099}き";
        assert_eq!(snap_prefix_to_grapheme_boundary(kana, 3), 0);
        assert_eq!(snap_prefix_to_grapheme_boundary(kana, 6), 6);

        // Regional indicator flag: "🇺🇸🇨🇳" (8 bytes per flag)
        let flags = "🇺🇸🇨🇳";
        assert_eq!(snap_prefix_to_grapheme_boundary(flags, 4), 0);
        assert_eq!(snap_prefix_to_grapheme_boundary(flags, 8), 8);
        assert_eq!(snap_prefix_to_grapheme_boundary(flags, 12), 8);

        // ZWJ family emoji: "🎬👨‍👩‍👧‍👦中"
        let zwj = "🎬👨‍👩‍👧‍👦中";
        let film_len = "🎬".len();
        let family_end = "🎬👨‍👩‍👧‍👦".len();
        assert_eq!(snap_prefix_to_grapheme_boundary(zwj, film_len), film_len);
        // Cutting mid-family snaps cleanly back to right after "🎬"
        assert_eq!(
            snap_prefix_to_grapheme_boundary(zwj, film_len + "👨".len()),
            film_len
        );
        assert_eq!(
            snap_prefix_to_grapheme_boundary(zwj, film_len + "👨\u{200D}".len()),
            film_len
        );
        assert_eq!(
            snap_prefix_to_grapheme_boundary(zwj, family_end),
            family_end
        );
    }

    #[test]
    fn resolve_truncate_width_clamps_negative_and_ignores_non_finite() {
        assert_eq!(
            resolve_truncate_width(Some(px(-12.)), AvailableSpace::MaxContent),
            Some(px(0.))
        );
        assert_eq!(
            resolve_truncate_width(None, AvailableSpace::Definite(px(240.))),
            Some(px(240.))
        );
        assert_eq!(
            resolve_truncate_width(None, AvailableSpace::MinContent),
            None
        );
        assert_eq!(
            resolve_truncate_width(None, AvailableSpace::MaxContent),
            None
        );
        assert_eq!(
            resolve_truncate_width(Some(px(f32::NAN)), AvailableSpace::Definite(px(100.))),
            None
        );
        assert_eq!(
            resolve_truncate_width(None, AvailableSpace::Definite(px(f32::INFINITY))),
            None
        );
    }

    #[test]
    fn reported_measure_width_clamps_to_truncate_width_and_handles_non_finite() {
        assert_eq!(reported_measure_width(px(12.), Some(px(0.))), px(0.));
        assert_eq!(reported_measure_width(px(81.0), Some(px(88.))), px(81.));
        assert_eq!(
            reported_measure_width(px(140.1), Some(px(140.2))),
            px(140.2)
        );
        assert_eq!(reported_measure_width(px(35.2), None), px(36.));
        assert_eq!(reported_measure_width(px(f32::NAN), None), px(0.));
    }

    #[test]
    fn can_reuse_measurement_skips_redundant_pass_for_fitting_text() {
        // Exact match always reuses.
        assert!(can_reuse_measurement(
            true,
            Some(px(120.)),
            px(116.),
            Some(px(120.))
        ));
        // Unconstrained short text (42px) fits inside Definite(180px) -> reuse.
        assert!(can_reuse_measurement(false, None, px(42.), Some(px(180.))));
        // Unconstrained long text (300px) overflows Definite(180px) -> must re-measure.
        assert!(!can_reuse_measurement(
            false,
            None,
            px(300.),
            Some(px(180.))
        ));
        // Definite(200px) fitting text (42px) reused for MaxContent or Definite(100px).
        assert!(can_reuse_measurement(false, Some(px(200.)), px(42.), None));
        assert!(can_reuse_measurement(
            false,
            Some(px(200.)),
            px(42.),
            Some(px(100.))
        ));
        // Truncated text at 0px must NOT reuse when expanded to 200px.
        assert!(!can_reuse_measurement(
            true,
            Some(px(0.)),
            px(12.),
            Some(px(200.))
        ));
    }

    #[test]
    fn should_reshape_handles_growth_overflow_shrink_to_fit_and_fractional_widths() {
        // Probe at 0px truncated to "…", then final bounds expanded to 240px -> must reshape.
        assert!(should_reshape_for_bounds(
            true,
            Some(px(0.)),
            px(12.),
            px(240.)
        ));
        // Probe at 0px truncated to "…" (12px wide), final bounds STILL 0px -> do NOT reshape again.
        assert!(!should_reshape_for_bounds(
            true,
            Some(px(0.)),
            px(12.),
            px(0.)
        ));
        // Fractional flex_1 width 140.2px already shaped at 140.2px -> must NOT reshape every frame.
        assert!(!should_reshape_for_bounds(
            true,
            Some(px(140.2)),
            px(140.1),
            px(140.2)
        ));
        // Shrink-to-fit max_w(88) truncated to 81px -> bounds shrunk to 81px, must NOT double-truncate.
        assert!(!should_reshape_for_bounds(
            true,
            Some(px(88.)),
            px(81.),
            px(81.)
        ));
        // Measured at 100px truncated to 96px, then clamped to 80px -> must reshape.
        assert!(should_reshape_for_bounds(
            true,
            Some(px(100.)),
            px(96.),
            px(80.)
        ));
        // Measured unconstrained at 300px, then clamped to 148px -> must reshape.
        assert!(should_reshape_for_bounds(false, None, px(300.), px(148.)));
        // Short text measured unconstrained at 60px inside 148px -> no reshape.
        assert!(!should_reshape_for_bounds(false, None, px(60.), px(148.)));
        // DPI rounding within 0.5px tolerance -> no spurious reshape.
        assert!(!should_reshape_for_bounds(
            true,
            Some(px(240.)),
            px(240.),
            px(240.3)
        ));
    }

    #[test]
    fn style_field_comparators_detect_hover_color_and_font_changes() {
        let base = TextStyle::default();
        let mut hovered = base.clone();
        hovered.color = gpui::white();
        assert!(same_font_fields(&base, &hovered));
        assert!(!same_decoration_fields(&base, &hovered));

        let mut bold = base.clone();
        bold.font_weight = gpui::FontWeight::BOLD;
        assert!(!same_font_fields(&base, &bold));
        assert!(same_decoration_fields(&base, &bold));
    }
}
