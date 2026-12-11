//! Renderers for container, chip, and media plugin widgets (`Row`, `Column`, `Card`,
//! `Badge`, `Image`) with depth-bounded recursion and recursive remote thumbnail collection.

use std::fmt::Write as _;

use gpui::{
    AnyElement, FontWeight, InteractiveElement, IntoElement, MouseButton, ObjectFit, ParentElement,
    StatefulInteractiveElement, Styled, StyledImage, div, img, prelude::FluentBuilder, px,
};
use iris_api::{Color, RemoteResource, Widget};

use super::super::super::views::model_listener;
use super::super::overlay::resolve_overlay_color;
use super::super::{
    InlineSvgLookup, InlineSvgRequest, MAX_INLINE_SVG_RASTER_DIM, custom_plugin_icon,
};
use super::{
    RowMode, WidgetCx, WidgetSurface, hstack, render_widget_node, trunc_txt, txt, vstack,
    widget_element_id,
};

const MAX_INLINE_SVG_BYTES: usize = 16 * 1024;
const MAX_INLINE_SVG_INTRINSIC_DIM: f32 = 1024.0;
const MAX_INLINE_SVG_TAG_COUNT: usize = 128;
const ALLOWED_SVG_TAGS: &[&str] = &[
    "svg", "g", "path", "circle", "ellipse", "rect", "line", "polyline", "polygon",
];

fn finite_clamp(value: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        min
    }
}

struct SvgAttr<'a> {
    name: &'a str,
    value: &'a str,
    abs_start: usize,
    abs_end: usize,
}

struct ParsedInlineSvg {
    open_tag_end: usize,
    width: Option<f32>,
    height: Option<f32>,
    view_box: Option<(f32, f32, f32, f32)>,
    width_span: Option<(usize, usize)>,
    height_span: Option<(usize, usize)>,
}

impl ParsedInlineSvg {
    fn intrinsic_size(&self) -> Option<(f32, f32)> {
        match (self.width, self.height, self.view_box) {
            (Some(w), Some(h), _) => Some((w, h)),
            (Some(w), None, Some((_, _, _, vh))) => Some((w, vh)),
            (None, Some(h), Some((_, _, vw, _))) => Some((vw, h)),
            (None, None, Some((_, _, vw, vh))) => Some((vw, vh)),
            _ => None,
        }
    }
}

struct PreparedInlineSvg {
    trimmed_svg: String,
    normalized_svg: String,
    #[cfg(test)]
    raster_w: u32,
    #[cfg(test)]
    raster_h: u32,
}

fn parse_svg_length_px(raw: &str) -> Option<f32> {
    let s = raw.trim();
    let num_str = s
        .strip_suffix("px")
        .or_else(|| s.strip_suffix("PX"))
        .or_else(|| s.strip_suffix("Px"))
        .or_else(|| s.strip_suffix("pX"))
        .unwrap_or(s);
    if num_str.is_empty() || num_str.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let val: f32 = num_str.parse().ok()?;
    (val.is_finite() && val > 0.0 && val <= MAX_INLINE_SVG_INTRINSIC_DIM).then_some(val)
}

fn parse_svg_viewbox(raw: &str) -> Option<(f32, f32, f32, f32)> {
    let mut nums = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|part| !part.is_empty());
    let x: f32 = nums.next()?.parse().ok()?;
    let y: f32 = nums.next()?.parse().ok()?;
    let w: f32 = nums.next()?.parse().ok()?;
    let h: f32 = nums.next()?.parse().ok()?;
    if nums.next().is_some() {
        return None;
    }
    if !x.is_finite()
        || !y.is_finite()
        || !w.is_finite()
        || !h.is_finite()
        || w <= 0.0
        || h <= 0.0
        || w > MAX_INLINE_SVG_INTRINSIC_DIM
        || h > MAX_INLINE_SVG_INTRINSIC_DIM
    {
        return None;
    }
    Some((x, y, w, h))
}

fn parse_tag_attrs(src: &str, base_offset: usize) -> Option<Vec<SvgAttr<'_>>> {
    let bytes = src.as_bytes();
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let attr_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'=' | b'/' | b'"' | b'\'')
        {
            pos += 1;
        }
        if pos == attr_start {
            return None;
        }
        let name = &src[attr_start..pos];
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if bytes.get(pos) != Some(&b'=') {
            return None;
        }
        pos += 1;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let quote = *bytes.get(pos)?;
        if !matches!(quote, b'"' | b'\'') {
            return None;
        }
        pos += 1;
        let val_start = pos;
        let rel_end = bytes[pos..].iter().position(|&b| b == quote)?;
        let val_end = pos + rel_end;
        let value = &src[val_start..val_end];
        if value.contains('<') || value.contains('>') {
            return None;
        }
        pos = val_end + 1;
        if pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
            return None;
        }
        out.push(SvgAttr {
            name,
            value,
            abs_start: base_offset + attr_start,
            abs_end: base_offset + pos,
        });
    }
    Some(out)
}

fn parse_safe_inline_svg(svg: &str) -> Option<ParsedInlineSvg> {
    let trimmed = svg.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_INLINE_SVG_BYTES {
        return None;
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("<svg") || !lower.ends_with("</svg>") {
        return None;
    }
    for forbidden in [
        "<!",
        "<?",
        "<script",
        "<foreignobject",
        "<image",
        "<use",
        "<style",
        "javascript:",
        "vbscript:",
        "data:",
        "url(",
        "@import",
        "xlink:href",
        "xmlns:xlink",
    ] {
        if lower.contains(forbidden) {
            return None;
        }
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut tag_count = 0usize;
    let mut root_open_end: Option<usize> = None;
    let mut width: Option<f32> = None;
    let mut height: Option<f32> = None;
    let mut view_box: Option<(f32, f32, f32, f32)> = None;
    let mut width_span: Option<(usize, usize)> = None;
    let mut height_span: Option<(usize, usize)> = None;
    let mut closed_root = false;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let rel_end = bytes[i + 1..].iter().position(|&b| b == b'>')?;
            let gt_idx = i + 1 + rel_end;
            let raw_inner = &trimmed[i + 1..gt_idx];
            if raw_inner.contains('<') {
                return None;
            }
            let leading_ws = raw_inner
                .bytes()
                .take_while(|b| b.is_ascii_whitespace())
                .count();
            let trailing_ws = raw_inner
                .bytes()
                .rev()
                .take_while(|b| b.is_ascii_whitespace())
                .count();
            let inner_start = i + 1 + leading_ws;
            let inner_end = gt_idx.saturating_sub(trailing_ws);
            if inner_start >= inner_end {
                return None;
            }
            let inner = &trimmed[inner_start..inner_end];
            let is_closing = inner.starts_with('/');
            let is_self_closing = !is_closing && inner.ends_with('/');
            let body_start = if is_closing {
                inner_start + 1
            } else {
                inner_start
            };
            let body_end = if is_self_closing {
                inner_end - 1
            } else {
                inner_end
            };
            let raw_body = &trimmed[body_start..body_end];
            let body_lead = raw_body
                .bytes()
                .take_while(|b| b.is_ascii_whitespace())
                .count();
            let body_trail = raw_body
                .bytes()
                .rev()
                .take_while(|b| b.is_ascii_whitespace())
                .count();
            let body_abs_start = body_start + body_lead;
            let body_abs_end = body_end.saturating_sub(body_trail);
            if body_abs_start >= body_abs_end {
                return None;
            }
            let body = &trimmed[body_abs_start..body_abs_end];
            let tag_end = body
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(body.len());
            let tag_name = &body[..tag_end];
            if !ALLOWED_SVG_TAGS.contains(&tag_name) {
                return None;
            }
            tag_count += 1;
            if tag_count > MAX_INLINE_SVG_TAG_COUNT {
                return None;
            }
            if tag_count == 1 {
                if is_closing || is_self_closing || tag_name != "svg" {
                    return None;
                }
                root_open_end = Some(gt_idx);
            } else if tag_name == "svg" {
                if !is_closing || tag_end != body.len() || gt_idx + 1 != trimmed.len() {
                    return None;
                }
                closed_root = true;
            } else if is_closing && tag_end != body.len() {
                return None;
            }

            if !is_closing && tag_end < body.len() {
                let attrs = parse_tag_attrs(&body[tag_end..], body_abs_start + tag_end)?;
                for attr in attrs {
                    let attr_bytes = attr.name.as_bytes();
                    let starts_with_on =
                        attr_bytes.len() >= 2 && attr_bytes[..2].eq_ignore_ascii_case(b"on");
                    if starts_with_on
                        || attr.name.eq_ignore_ascii_case("href")
                        || attr.name.eq_ignore_ascii_case("style")
                        || attr.name.eq_ignore_ascii_case("filter")
                        || attr.name.eq_ignore_ascii_case("clip-path")
                        || attr.name.eq_ignore_ascii_case("mask")
                        || attr.name.eq_ignore_ascii_case("src")
                    {
                        return None;
                    }
                    if tag_count == 1 {
                        if attr.name.eq_ignore_ascii_case("width") {
                            if attr.name != "width" || width.is_some() {
                                return None;
                            }
                            width = Some(parse_svg_length_px(attr.value)?);
                            width_span = Some((attr.abs_start, attr.abs_end));
                        } else if attr.name.eq_ignore_ascii_case("height") {
                            if attr.name != "height" || height.is_some() {
                                return None;
                            }
                            height = Some(parse_svg_length_px(attr.value)?);
                            height_span = Some((attr.abs_start, attr.abs_end));
                        } else if attr.name.eq_ignore_ascii_case("viewbox") {
                            if attr.name != "viewBox" || view_box.is_some() {
                                return None;
                            }
                            view_box = Some(parse_svg_viewbox(attr.value)?);
                        }
                    }
                }
            }
            i = gt_idx + 1;
        } else {
            i += 1;
        }
    }
    if tag_count < 2 || !closed_root {
        return None;
    }
    let parsed = ParsedInlineSvg {
        open_tag_end: root_open_end?,
        width,
        height,
        view_box,
        width_span,
        height_span,
    };
    // Require explicit `viewBox` or both `width` and `height` so `usvg` never falls back to
    // unclamped child bounding-box sizing (`calculate_svg_bbox`).
    parsed.intrinsic_size()?;
    Some(parsed)
}

/// Defense-in-depth check on inline `Widget::Image { svg }` payloads before feeding `resvg`.
#[cfg(test)]
pub(super) fn is_safe_inline_svg(svg: &str) -> bool {
    parse_safe_inline_svg(svg).is_some()
}

/// Validates an inline SVG and rewrites its root `width`/`height` (plus `viewBox` if omitted)
/// to resolved widget pixel dimensions (`1..=1024`), preventing unclamped `resvg` allocations.
fn prepare_normalized_svg(
    svg: &str,
    target_box_w: u32,
    target_box_h: u32,
) -> Option<PreparedInlineSvg> {
    let trimmed = svg.trim();
    let parsed = parse_safe_inline_svg(trimmed)?;
    let (intrinsic_w, intrinsic_h) = parsed.intrinsic_size()?;
    let max_w = target_box_w.clamp(1, MAX_INLINE_SVG_RASTER_DIM) as f32;
    let max_h = target_box_h.clamp(1, MAX_INLINE_SVG_RASTER_DIM) as f32;
    let scale = (max_w / intrinsic_w).min(max_h / intrinsic_h);
    let raster_w = (intrinsic_w * scale)
        .round()
        .clamp(1.0, MAX_INLINE_SVG_RASTER_DIM as f32) as u32;
    let raster_h = (intrinsic_h * scale)
        .round()
        .clamp(1.0, MAX_INLINE_SVG_RASTER_DIM as f32) as u32;

    let mut remove_spans: Vec<(usize, usize)> = [parsed.width_span, parsed.height_span]
        .into_iter()
        .flatten()
        .collect();
    remove_spans.sort_unstable_by_key(|&(start, _)| start);
    let mut normalized = String::with_capacity(trimmed.len() + 64);
    let mut cursor = 0usize;
    for (start, end) in remove_spans {
        normalized.push_str(&trimmed[cursor..start]);
        cursor = end;
    }
    normalized.push_str(&trimmed[cursor..parsed.open_tag_end]);
    let _ = write!(normalized, " width=\"{raster_w}\" height=\"{raster_h}\"");
    if parsed.view_box.is_none() {
        let _ = write!(normalized, " viewBox=\"0 0 {intrinsic_w} {intrinsic_h}\"");
    }
    normalized.push_str(&trimmed[parsed.open_tag_end..]);

    Some(PreparedInlineSvg {
        trimmed_svg: trimmed.to_owned(),
        normalized_svg: normalized,
        #[cfg(test)]
        raster_w,
        #[cfg(test)]
        raster_h,
    })
}

/// Resolves optional `(width, height, aspect_ratio)` into `(Option<width_px>, height_px)`.
pub(super) fn resolve_image_dimensions(
    width: Option<f32>,
    height: Option<f32>,
    aspect_ratio: Option<f32>,
    default_w: f32,
) -> (Option<f32>, f32) {
    let w = width.filter(|v| v.is_finite()).map(|v| v.clamp(8., 1024.));
    let h = height.filter(|v| v.is_finite()).map(|v| v.clamp(8., 1024.));
    let ar = aspect_ratio
        .filter(|v| v.is_finite() && *v > 0.)
        .map(|v| v.clamp(0.1, 10.));
    let container_w = if default_w.is_finite() {
        default_w.clamp(64., 1024.)
    } else {
        220.
    };
    match (w, h) {
        (Some(w), Some(h)) => (Some(w), h),
        (Some(w), None) => {
            let resolved_h = ar.map_or(w, |ratio| (w / ratio).clamp(8., 1024.));
            (Some(w), resolved_h)
        }
        (None, Some(h)) => {
            let resolved_w = ar.map(|ratio| (h * ratio).clamp(8., 1024.));
            (resolved_w, h)
        }
        (None, None) => {
            let resolved_h = ar.map_or(120., |ratio| (container_w / ratio).clamp(32., 480.));
            (None, resolved_h)
        }
    }
}

pub(super) struct ImageSpec {
    pub(super) remote: Option<RemoteResource>,
    pub(super) svg: Option<String>,
    pub(super) width: Option<f32>,
    pub(super) height: Option<f32>,
    pub(super) aspect_ratio: Option<f32>,
    pub(super) radius: Option<f32>,
    pub(super) caption: Option<String>,
    pub(super) action_id: Option<String>,
}

/// In narrow sidebars (`< 272px`), 3+ column plugin card/poster rows collapse to a 2-column grid
/// so posters and cards remain legible instead of clipping horizontally.
pub(super) fn narrow_poster_row_columns(
    child_count: usize,
    has_poster_or_card: bool,
    sidebar_w: f32,
) -> Option<usize> {
    (iris_app::sidebar_is_narrow_at(sidebar_w) && has_poster_or_card && child_count >= 3)
        .then_some(2)
}

fn widget_is_card_or_poster(widget: &Widget) -> bool {
    match widget {
        Widget::Card { .. } | Widget::Image { .. } => true,
        Widget::Column { children, .. } => children
            .iter()
            .any(|c| matches!(c, Widget::Image { .. } | Widget::Card { .. })),
        _ => false,
    }
}

pub(super) fn render_row(
    ctx: &WidgetCx<'_>,
    surface: &WidgetSurface<'_>,
    depth: usize,
    children: Vec<Widget>,
    gap: Option<f32>,
    wrap: bool,
    missing_thumbs: &mut Vec<(String, RemoteResource)>,
) -> AnyElement {
    let gap_px = gap.map_or(6., |g| finite_clamp(g, 0., 64.));
    let sidebar_w = match surface {
        WidgetSurface::Sidebar { window, .. } => {
            let m = ctx.model.read(ctx.cx);
            Some(m.effective_sidebar_content_width(f32::from(window.viewport_size().width)))
        }
        WidgetSurface::Modal { .. } => None,
    };
    let has_poster_or_card = children.iter().any(widget_is_card_or_poster);
    if let Some(cols) =
        sidebar_w.and_then(|w| narrow_poster_row_columns(children.len(), has_poster_or_card, w))
    {
        let mut rendered = Vec::with_capacity(children.len());
        for (ci, child) in children.into_iter().enumerate() {
            let child_scope = format!("{}.{ci}", ctx.scope);
            rendered.push(render_widget_node(
                ctx.model,
                ctx.pid,
                child_scope,
                depth + 1,
                RowMode::Stacked,
                child,
                surface,
                missing_thumbs,
                ctx.t,
                ctx.cx,
            ));
        }
        let mut grid_rows = Vec::new();
        let mut iter = rendered.into_iter();
        loop {
            let mut row_items = Vec::with_capacity(cols);
            for _ in 0..cols {
                if let Some(el) = iter.next() {
                    row_items.push(el);
                }
            }
            if row_items.is_empty() {
                break;
            }
            let pad = cols - row_items.len();
            grid_rows.push(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .flex()
                    .items_start()
                    .gap(px(gap_px))
                    .children(
                        row_items
                            .into_iter()
                            .map(|el| div().flex_1().min_w(px(0.)).flex().flex_col().child(el)),
                    )
                    .children((0..pad).map(|_| div().flex_1().min_w(px(0.)))),
            );
        }
        return vstack(gap_px)
            .w_full()
            .min_w(px(0.))
            .children(grid_rows)
            .into_any_element();
    }
    let has_block = children.iter().any(|c| {
        matches!(
            c,
            Widget::Column { .. }
                | Widget::Card { .. }
                | Widget::Row { .. }
                | Widget::PixelGrid { .. }
        )
    });
    let child_mode = if wrap {
        RowMode::Wrapped
    } else {
        RowMode::Inline
    };
    let mut rendered = Vec::with_capacity(children.len());
    for (ci, child) in children.into_iter().enumerate() {
        let child_scope = format!("{}.{ci}", ctx.scope);
        rendered.push(render_widget_node(
            ctx.model,
            ctx.pid,
            child_scope,
            depth + 1,
            child_mode,
            child,
            surface,
            missing_thumbs,
            ctx.t,
            ctx.cx,
        ));
    }
    div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .when(has_block && !wrap, |d| d.items_start())
        .when(!has_block || wrap, |d| d.items_center())
        .when(wrap, |d| d.flex_wrap())
        .gap(px(gap_px))
        .children(rendered)
        .into_any_element()
}

pub(super) fn render_column(
    ctx: &WidgetCx<'_>,
    surface: &WidgetSurface<'_>,
    depth: usize,
    children: Vec<Widget>,
    gap: Option<f32>,
    missing_thumbs: &mut Vec<(String, RemoteResource)>,
) -> AnyElement {
    let gap_px = gap.map_or(6., |g| finite_clamp(g, 0., 64.));
    let mut rendered = Vec::with_capacity(children.len());
    for (ci, child) in children.into_iter().enumerate() {
        let child_scope = format!("{}.{ci}", ctx.scope);
        rendered.push(render_widget_node(
            ctx.model,
            ctx.pid,
            child_scope,
            depth + 1,
            RowMode::Stacked,
            child,
            surface,
            missing_thumbs,
            ctx.t,
            ctx.cx,
        ));
    }
    vstack(gap_px)
        .w_full()
        .min_w(px(0.))
        .children(rendered)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_card(
    ctx: &WidgetCx<'_>,
    surface: &WidgetSurface<'_>,
    depth: usize,
    title: Option<String>,
    children: Vec<Widget>,
    bg: Option<Color>,
    border: Option<Color>,
    accent: bool,
    missing_thumbs: &mut Vec<(String, RemoteResource)>,
) -> AnyElement {
    let t = ctx.t;
    let bg_col = bg
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t))
        .unwrap_or(t.card_bg);
    let border_col = border
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t))
        .unwrap_or(if accent { t.accent } else { t.line });
    let mut rendered = Vec::with_capacity(children.len());
    for (ci, child) in children.into_iter().enumerate() {
        let child_scope = format!("{}.{ci}", ctx.scope);
        rendered.push(render_widget_node(
            ctx.model,
            ctx.pid,
            child_scope,
            depth + 1,
            RowMode::Stacked,
            child,
            surface,
            missing_thumbs,
            t,
            ctx.cx,
        ));
    }
    let narrow_sidebar = match surface {
        WidgetSurface::Sidebar { window, .. } => {
            let m = ctx.model.read(ctx.cx);
            m.sidebar_is_narrow_for(f32::from(window.viewport_size().width))
        }
        WidgetSurface::Modal { .. } => false,
    };
    let card_gap = if narrow_sidebar { 4. } else { 6. };
    let card_pad = if narrow_sidebar { 7. } else { 10. };
    vstack(card_gap)
        .w_full()
        .min_w(px(0.))
        .p(px(card_pad))
        .rounded(t.radius_md)
        .bg(bg_col)
        .border_1()
        .border_color(border_col)
        .when_some(title.filter(|s| !s.trim().is_empty()), |d, heading| {
            d.child(
                hstack(6.)
                    .w_full()
                    .when(accent, |r| {
                        r.child(div().flex_none().size(px(5.)).bg(t.accent))
                    })
                    .child(
                        trunc_txt(heading, t.text_sm, t.text)
                            .flex_1()
                            .font_weight(FontWeight::MEDIUM),
                    ),
            )
        })
        .children(rendered)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_badge(
    ctx: &WidgetCx<'_>,
    row_mode: RowMode,
    text: String,
    color: Option<Color>,
    bg: Option<Color>,
    icon_name: Option<String>,
    action_id: Option<String>,
) -> AnyElement {
    let t = ctx.t;
    let fg_col = color
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t))
        .unwrap_or(t.text);
    let bg_col = bg
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t))
        .unwrap_or(ctx.rest_bg);
    let border_col = if color.is_some() {
        fg_col
    } else {
        t.line_strong
    };
    let icon_el = icon_name
        .as_deref()
        .and_then(|name| custom_plugin_icon(name, t.icon_sm, fg_col));
    let action = action_id.filter(|a| !a.is_empty());
    let clickable = action.is_some();
    let pid_owned = ctx.pid.to_string();
    let pill = hstack(4.)
        .id(widget_element_id("pl-badge", &ctx.scope, None))
        .flex_none()
        .px(px(6.))
        .py(px(2.))
        .rounded(t.radius_sm)
        .bg(bg_col)
        .border_1()
        .border_color(border_col)
        .text_size(t.text_xs)
        .text_color(fg_col)
        .whitespace_nowrap()
        .when(clickable, |d| {
            d.cursor_pointer()
                .hover(|s| s.opacity(0.85))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        })
        .when_some(action, |d, act| {
            d.on_click(model_listener(ctx.model, move |this, _, w, cx| {
                this.invoke_plugin_action(&pid_owned, &act, w, cx);
            }))
        })
        .children(icon_el)
        .child(text);
    if row_mode == RowMode::Stacked {
        hstack(0.).w_full().child(pill).into_any_element()
    } else {
        pill.into_any_element()
    }
}

pub(super) fn render_image(
    ctx: &WidgetCx<'_>,
    surface: &WidgetSurface<'_>,
    spec: ImageSpec,
    missing_thumbs: &mut Vec<(String, RemoteResource)>,
) -> AnyElement {
    let t = ctx.t;
    let (default_w, narrow_sidebar) = match surface {
        WidgetSurface::Modal { modal_w, .. } => ((*modal_w - 28.).max(120.), false),
        WidgetSurface::Sidebar { window, .. } => {
            let m = ctx.model.read(ctx.cx);
            let sb_w = m.effective_sidebar_content_width(f32::from(window.viewport_size().width));
            let narrow = iris_app::sidebar_is_narrow_at(sb_w);
            let max_w = if narrow {
                (sb_w - 28.).clamp(80., 244.)
            } else {
                (sb_w - 40.).clamp(120., 480.)
            };
            (max_w, narrow)
        }
    };
    let clamped_width = if narrow_sidebar {
        spec.width.map(|w| w.min(default_w))
    } else {
        spec.width
    };
    let (resolved_w, resolved_h) =
        resolve_image_dimensions(clamped_width, spec.height, spec.aspect_ratio, default_w);
    let rad = spec
        .radius
        .filter(|r| r.is_finite())
        .map_or(t.radius_md, |r| px(r.clamp(0., 64.)));

    let content: Option<AnyElement> = if let Some(resource) = spec.remote {
        let cached = {
            let shell = ctx.model.read(ctx.cx);
            let hit = shell.cached_widget_thumbnail(ctx.pid, &resource);
            if hit.is_none()
                && missing_thumbs.len() < 8
                && shell.needs_widget_thumbnail(ctx.pid, &resource)
                && !missing_thumbs
                    .iter()
                    .any(|(p, r)| p == ctx.pid && r == &resource)
            {
                missing_thumbs.push((ctx.pid.to_string(), resource.clone()));
            }
            hit
        };
        cached.map(|render_img| {
            img(render_img)
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        })
    } else if let Some(svg_doc) = spec.svg {
        let window = match surface {
            WidgetSurface::Sidebar { window, .. } | WidgetSurface::Modal { window, .. } => *window,
        };
        let scale = window.scale_factor();
        let scale = if scale.is_finite() && scale > 0. {
            scale.clamp(1.0, 2.0)
        } else {
            1.0
        };
        let target_w = (resolved_w.unwrap_or(default_w) * scale)
            .ceil()
            .clamp(1.0, MAX_INLINE_SVG_RASTER_DIM as f32) as u32;
        let target_h = (resolved_h * scale)
            .ceil()
            .clamp(1.0, MAX_INLINE_SVG_RASTER_DIM as f32) as u32;
        let trimmed = svg_doc.trim();
        let lookup = ctx
            .model
            .read(ctx.cx)
            .plugin_ui
            .inline_svgs
            .lookup(ctx.pid, trimmed, target_w, target_h);
        match lookup {
            Some(InlineSvgLookup::Ready(render_img)) => Some(
                img(render_img)
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
            ),
            Some(InlineSvgLookup::Failed | InlineSvgLookup::InFlight) => None,
            None => {
                if let Some(prep) = prepare_normalized_svg(trimmed, target_w, target_h) {
                    let can_schedule = ctx
                        .model
                        .read(ctx.cx)
                        .plugin_ui
                        .inline_svgs
                        .try_reserve_frame_slot(ctx.pid);
                    if can_schedule {
                        let weak = ctx.model.downgrade();
                        let req = InlineSvgRequest {
                            owner: ctx.pid.to_string(),
                            svg: prep.trimmed_svg,
                            normalized_svg: prep.normalized_svg,
                            width: target_w,
                            height: target_h,
                        };
                        window.on_next_frame(move |_window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.schedule_inline_svg_raster(req, cx);
                            });
                        });
                    }
                }
                None
            }
        }
    } else {
        None
    };

    let action = spec.action_id.filter(|a| !a.is_empty());
    let clickable = action.is_some();
    let pid_owned = ctx.pid.to_string();
    let frame = div()
        .id(widget_element_id("pl-img", &ctx.scope, None))
        .when_some(resolved_w, |d, w| d.w(px(w)).max_w_full())
        .when(resolved_w.is_none(), |d| d.w_full())
        .h(px(resolved_h))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(rad)
        .overflow_hidden()
        .bg(t.window_bg)
        .border_1()
        .border_color(t.line)
        .when(clickable, |d| {
            d.cursor_pointer()
                .hover(|s| s.border_color(t.accent))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        })
        .when_some(action, |d, act| {
            d.on_click(model_listener(ctx.model, move |this, _, w, cx| {
                this.invoke_plugin_action(&pid_owned, &act, w, cx);
            }))
        })
        .children(content);

    if let Some(cap) = spec.caption.filter(|s| !s.trim().is_empty()) {
        vstack(4.)
            .flex_none()
            .when_some(resolved_w, |d, w| d.w(px(w)).max_w_full())
            .when(resolved_w.is_none(), |d| d.w_full())
            .child(frame)
            .child(txt(cap, t.text_xs, t.text_dim))
            .into_any_element()
    } else {
        frame.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{is_safe_inline_svg, prepare_normalized_svg, resolve_image_dimensions};

    #[test]
    fn image_dimension_resolver_clamps_bounds_and_computes_aspect_ratios() {
        assert_eq!(
            resolve_image_dimensions(Some(120.), Some(80.), None, 300.),
            (Some(120.), 80.)
        );
        assert_eq!(
            resolve_image_dimensions(Some(160.), None, Some(2.0), 300.),
            (Some(160.), 80.)
        );
        assert_eq!(
            resolve_image_dimensions(Some(64.), None, None, 300.),
            (Some(64.), 64.)
        );
        assert_eq!(
            resolve_image_dimensions(None, Some(100.), Some(1.5), 300.),
            (Some(150.), 100.)
        );
        assert_eq!(
            resolve_image_dimensions(None, Some(90.), None, 300.),
            (None, 90.)
        );
        assert_eq!(
            resolve_image_dimensions(None, None, Some(2.0), 320.),
            (None, 160.)
        );
        assert_eq!(
            resolve_image_dimensions(Some(f32::NAN), Some(5000.), Some(f32::INFINITY), 300.),
            (None, 1024.)
        );
    }

    #[test]
    fn inline_svg_defense_accepts_static_vector_and_rejects_active_or_oversized_content() {
        assert!(is_safe_inline_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8" fill="#3B82F6"/></svg>"##
        ));
        assert!(is_safe_inline_svg(
            r#"<svg width="24px" height="24px"><rect width="24" height="24"/></svg>"#
        ));
        assert!(is_safe_inline_svg(
            r#"<svg width="1024" height="1024" viewBox="0 0 1024 1024"><path d="M0 0"/></svg>"#
        ));
        for bad in [
            "",
            "not svg",
            "<svg><script>alert(1)</script></svg>",
            "<svg viewBox=\"0 0 24 24\" onload=\"evil()\"><path d=\"M0 0\"/></svg>",
            "<svg viewBox=\"0 0 24 24\"><image href=\"https://evil.example/x.png\"/></svg>",
            "<svg viewBox=\"0 0 24 24\"><path style=\"fill:url(http://evil)\" d=\"M0 0\"/></svg>",
            "<!DOCTYPE svg><svg viewBox=\"0 0 24 24\"><path d=\"M0 0\"/></svg>",
            // OOM & unclamped dimension vectors
            "<svg width=\"32768\" height=\"32768\"><path d=\"M0 0\"/></svg>",
            "<svg width=\"1025\" height=\"16\"><path d=\"M0 0\"/></svg>",
            "<svg width=\"16\" height=\"1025\"><path d=\"M0 0\"/></svg>",
            "<svg viewBox=\"0 0 32768 32768\"><path d=\"M0 0\"/></svg>",
            "<svg width=\"10in\" height=\"10in\"><path d=\"M0 0\"/></svg>",
            "<svg width=\"100%\" height=\"100%\"><path d=\"M0 0\"/></svg>",
            "<svg width=\"NaN\" height=\"24\"><path d=\"M0 0\"/></svg>",
            "<svg width=\"inf\" height=\"24\"><path d=\"M0 0\"/></svg>",
            "<svg width=\"0\" height=\"24\"><path d=\"M0 0\"/></svg>",
            "<svg width=\"-16\" height=\"24\"><path d=\"M0 0\"/></svg>",
            "<svg><rect width=\"32768\" height=\"32768\"/></svg>",
            "<svg viewbox=\"0 0 24 24\"><rect width=\"32768\" height=\"32768\"/></svg>",
            "<svg width=\"24\" width=\"32768\" height=\"24\"><path d=\"M0 0\"/></svg>",
            "<svg viewBox=\"0 0 24 24\"><svg width=\"32768\" height=\"32768\"/></svg>",
        ] {
            assert!(!is_safe_inline_svg(bad), "should reject {bad:?}");
        }
    }

    #[test]
    fn prepare_normalized_svg_caps_target_pixels_and_synthesizes_viewbox() {
        let prep = prepare_normalized_svg(
            r#"<svg width="200" height="100"><rect width="200" height="100"/></svg>"#,
            640,
            640,
        )
        .expect("valid svg");
        assert_eq!((prep.raster_w, prep.raster_h), (640, 320));
        let (open_tag, _) = prep.normalized_svg.split_once('>').expect("open svg tag");
        assert!(open_tag.contains("width=\"640\" height=\"320\""));
        assert!(open_tag.contains("viewBox=\"0 0 200 100\""));
        assert!(!open_tag.contains("width=\"200\""));
        assert!(!open_tag.contains("height=\"100\""));

        let capped = prepare_normalized_svg(
            r#"<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="8"/></svg>"#,
            2048,
            2048,
        )
        .expect("valid svg");
        assert_eq!((capped.raster_w, capped.raster_h), (1024, 1024));
        assert!(
            capped
                .normalized_svg
                .contains("width=\"1024\" height=\"1024\"")
        );
        assert!(capped.normalized_svg.contains("viewBox=\"0 0 24 24\""));
    }

    #[test]
    fn inline_svg_cache_first_lookup_hits_valid_and_never_caches_unsafe_svg() {
        use super::super::super::{InlineSvgCache, InlineSvgLookup};
        use std::sync::Arc;

        let mut cache = InlineSvgCache::default();
        let valid = r#"  <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="8"/></svg>  "#;
        let trimmed = valid.trim();
        assert!(cache.lookup("demo.p", trimmed, 200, 200).is_none());
        let prep = prepare_normalized_svg(trimmed, 200, 200).expect("valid svg");
        let (key, g) = cache
            .begin_raster("demo.p", &prep.trimmed_svg, 200, 200)
            .expect("begin raster");
        let img = Arc::new(gpui::RenderImage::new([image::Frame::new(
            image::RgbaImage::new(1, 1),
        )]));
        let (stored, _) = cache.finish_raster(key, g, Some((img, 4)), true);
        assert!(stored);
        assert!(matches!(
            cache.lookup("demo.p", valid.trim(), 200, 200),
            Some(InlineSvgLookup::Ready(_))
        ));
        // Unsafe SVG fails prepare_normalized_svg and never hits cache.
        let bad =
            r#"<svg viewBox="0 0 24 24" onload="alert(1)"><circle cx="12" cy="12" r="8"/></svg>"#;
        assert!(cache.lookup("demo.p", bad.trim(), 200, 200).is_none());
        assert!(prepare_normalized_svg(bad.trim(), 200, 200).is_none());
    }

    #[test]
    fn narrow_sidebar_adapts_three_or_more_poster_cards_into_two_columns() {
        assert_eq!(super::narrow_poster_row_columns(3, true, 271.9), Some(2));
        assert_eq!(super::narrow_poster_row_columns(6, true, 240.0), Some(2));
        assert_eq!(super::narrow_poster_row_columns(2, true, 240.0), None);
        assert_eq!(super::narrow_poster_row_columns(3, false, 240.0), None);
        assert_eq!(super::narrow_poster_row_columns(3, true, 272.0), None);
    }
}
