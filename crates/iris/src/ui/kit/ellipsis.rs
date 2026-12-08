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
//! output length on every measurement pass.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, AvailableSpace, Bounds, Div, Element, ElementId, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, ParentElement, Pixels, SharedString, Size, Styled, TextStyle, Window,
    WrappedLine, div, px,
};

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

/// Normalize embedded line breaks into single spaces so single-line shaping
/// never emits extra lines or hits newline assertions.
fn normalize_single_line(text: SharedString) -> SharedString {
    if !text.as_bytes().iter().any(|&b| b == b'\n' || b == b'\r') {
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
            '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    SharedString::from(out)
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

struct EllipsisLayoutInner {
    line: Option<WrappedLine>,
    line_height: Pixels,
    truncate_width: Option<Pixels>,
    truncated: bool,
    size: Size<Pixels>,
    bounds: Option<Bounds<Pixels>>,
}

fn should_reshape_for_bounds(
    truncated: bool,
    truncate_width: Option<Pixels>,
    measured_width: Pixels,
    target_w: Pixels,
) -> bool {
    let tol = px(RESHAPE_TOLERANCE_PX);
    let grew_past_truncation = truncated && truncate_width.is_some_and(|w| target_w > w + tol);
    let overflows_bounds = measured_width > target_w + tol;
    grew_past_truncation || overflows_bounds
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
    let (shaped_text, truncated) = if let Some(max_width) = truncate_width {
        let mut line_wrapper = cx.text_system().line_wrapper(text_style.font(), font_size);
        let mut scratch_runs = vec![text_style.to_run(text.len())];
        let out = line_wrapper.truncate_line(text.clone(), max_width, ELLIPSIS, &mut scratch_runs);
        let did_truncate = out.as_ref() != text.as_ref();
        (out, did_truncate)
    } else {
        (text.clone(), false)
    };

    // Always build a fresh run matching `shaped_text.len()` so platform shaping
    // (especially Windows DirectWrite) never slices inside a UTF-8 char.
    let runs = [text_style.to_run(shaped_text.len())];
    let line = window
        .text_system()
        .shape_text(shaped_text, font_size, &runs, truncate_width, Some(1))
        .ok()
        .and_then(|mut lines| lines.drain(..).next());

    let size = line.as_ref().map_or_else(
        || Size {
            width: px(0.),
            height: line_height,
        },
        |line| {
            let ls = line.size(line_height);
            Size {
                width: ls.width.ceil(),
                height: ls.height,
            }
        },
    );

    EllipsisLayoutInner {
        line,
        line_height,
        truncate_width,
        truncated,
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

struct EllipsisLayoutState {
    text: SharedString,
    text_style: TextStyle,
    font_size: Pixels,
    line_height: Pixels,
    layout: Rc<RefCell<Option<EllipsisLayoutInner>>>,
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
        let text = self.text.clone();
        let layout = Rc::new(RefCell::new(None::<EllipsisLayoutInner>));

        let layout_id = window.request_measured_layout(Default::default(), {
            let text = text.clone();
            let text_style = text_style.clone();
            let layout = Rc::clone(&layout);
            move |known_dimensions, available_space, window, cx| {
                let truncate_width =
                    resolve_truncate_width(known_dimensions.width, available_space.width);
                if let Some(cached) = layout.borrow().as_ref()
                    && cached.truncate_width == truncate_width
                {
                    return cached.size;
                }
                let measured = shape_single_line(
                    &text,
                    &text_style,
                    font_size,
                    line_height,
                    truncate_width,
                    window,
                    cx,
                );
                let size = measured.size;
                layout.borrow_mut().replace(measured);
                size
            }
        });

        (
            layout_id,
            EllipsisLayoutState {
                text,
                text_style,
                font_size,
                line_height,
                layout,
            },
        )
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
        let target_w = if f32::from(bounds.size.width).is_finite() {
            bounds.size.width.max(px(0.))
        } else {
            px(0.)
        };
        let needs_reshape = {
            let layout = state.layout.borrow();
            match layout.as_ref() {
                None => true,
                Some(inner) => should_reshape_for_bounds(
                    inner.truncated,
                    inner.truncate_width,
                    inner.size.width,
                    target_w,
                ),
            }
        };
        if needs_reshape {
            let reshaped = shape_single_line(
                &state.text,
                &state.text_style,
                state.font_size,
                state.line_height,
                Some(target_w),
                window,
                cx,
            );
            state.layout.borrow_mut().replace(reshaped);
        }
        if let Some(inner) = state.layout.borrow_mut().as_mut() {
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
        let layout = state.layout.borrow();
        let Some(inner) = layout.as_ref() else {
            return;
        };
        let Some(bounds) = inner.bounds else {
            return;
        };
        let Some(line) = inner.line.as_ref() else {
            return;
        };
        let text_align = window.text_style().text_align;
        let _ = line.paint_background(
            bounds.origin,
            inner.line_height,
            text_align,
            Some(bounds),
            window,
            cx,
        );
        let _ = line.paint(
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
    fn normalize_single_line_flattens_crlf_lf_cr_and_borrows_clean_text() {
        let clean = SharedString::from("3 秒精细快退快进、1.15× 字幕缩放");
        assert_eq!(normalize_single_line(clean.clone()), clean);
        assert_eq!(
            normalize_single_line(SharedString::from("a\nb\r\nc\rd")).as_ref(),
            "a b c d"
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
    }

    #[test]
    fn should_reshape_handles_growth_overflow_and_shrink_to_fit() {
        // Probe at 0px truncated to "…", then final bounds expanded to 240px -> must reshape.
        assert!(should_reshape_for_bounds(
            true,
            Some(px(0.)),
            px(0.),
            px(240.)
        ));
        // Shrink-to-fit max_w(88) truncated to 81px -> bounds shrunk to 81px, must NOT double-truncate.
        assert!(!should_reshape_for_bounds(
            true,
            Some(px(88.)),
            px(81.),
            px(81.)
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
}
