//! Renderers for container, chip, and media plugin widgets (`Row`, `Column`, `Card`,
//! `Badge`, `Image`) with depth-bounded recursion and recursive remote thumbnail collection.

use std::fmt::Write as _;

use gpui::{
    AnyElement, FontWeight, InteractiveElement, IntoElement, MouseButton, ObjectFit, ParentElement,
    StatefulInteractiveElement, Styled, StyledImage, div, img, prelude::FluentBuilder, px,
};
use iris_api::{Color, RemoteResource, Widget};

use super::super::super::views::model_listener;
use super::super::overlay::{finite_clamp, resolve_overlay_color};
use super::super::{
    InlineSvgLookup, InlineSvgRequest, MAX_INLINE_SVG_RASTER_DIM, custom_plugin_icon,
};
use super::{
    RowMode, WidgetCx, WidgetRenderCtx, WidgetSurface, hstack, render_widget_node, trunc_txt, txt,
    vstack, widget_element_id,
};

const BADGE_PAD_X: f32 = 6.;
const BADGE_PAD_Y: f32 = 2.;
const ACCENT_DOT_SIZE: f32 = 5.;

struct PreparedInlineSvg {
    trimmed_svg: String,
    normalized_svg: String,
    raster_w: u32,
    raster_h: u32,
}

/// Defense-in-depth check on inline `Widget::Image { svg }` payloads before feeding `resvg`.
#[cfg(test)]
pub(super) fn is_safe_inline_svg(svg: &str) -> bool {
    iris_api::svg::parse_safe_svg_str(svg).is_ok()
}

/// Validates an inline SVG via the canonical `iris_api::svg::parse_safe_svg_str` parser
/// and rewrites its root `width`/`height` (plus `viewBox` if omitted) to resolved widget
/// pixel dimensions (`1..=1024`), preventing unclamped `resvg` allocations.
fn prepare_normalized_svg(
    svg: &str,
    target_box_w: u32,
    target_box_h: u32,
) -> Option<PreparedInlineSvg> {
    let trimmed = svg.trim();
    let parsed = iris_api::svg::parse_safe_svg_str(trimmed).ok()?;
    let (intrinsic_w, intrinsic_h) = (
        parsed.intrinsic_size.0 as f32,
        parsed.intrinsic_size.1 as f32,
    );
    let max_w = target_box_w.clamp(1, MAX_INLINE_SVG_RASTER_DIM) as f32;
    let max_h = target_box_h.clamp(1, MAX_INLINE_SVG_RASTER_DIM) as f32;
    let scale = (max_w / intrinsic_w).min(max_h / intrinsic_h);
    let raster_w = (intrinsic_w * scale)
        .round()
        .clamp(1.0, MAX_INLINE_SVG_RASTER_DIM as f32) as u32;
    let raster_h = (intrinsic_h * scale)
        .round()
        .clamp(1.0, MAX_INLINE_SVG_RASTER_DIM as f32) as u32;

    let mut remove_spans: Vec<(usize, usize)> = [parsed.width_attr_span, parsed.height_attr_span]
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
    normalized.push_str(&trimmed[cursor..parsed.root_open_tag_end]);
    let _ = write!(normalized, " width=\"{raster_w}\" height=\"{raster_h}\"");
    if parsed.view_box.is_none() {
        let _ = write!(
            normalized,
            " viewBox=\"0 0 {} {}\"",
            parsed.intrinsic_size.0, parsed.intrinsic_size.1
        );
    }
    normalized.push_str(&trimmed[parsed.root_open_tag_end..]);

    Some(PreparedInlineSvg {
        trimmed_svg: trimmed.to_owned(),
        normalized_svg: normalized,
        raster_w,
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

pub(super) struct CardSpec {
    pub(super) title: Option<String>,
    pub(super) children: Vec<Widget>,
    pub(super) bg: Option<Color>,
    pub(super) border: Option<Color>,
    pub(super) accent: bool,
}

pub(super) struct BadgeSpec {
    pub(super) text: String,
    pub(super) color: Option<Color>,
    pub(super) bg: Option<Color>,
    pub(super) icon_name: Option<String>,
    pub(super) action_id: Option<String>,
}

fn render_children(
    parent_scope: &str,
    rctx: &mut WidgetRenderCtx<'_>,
    depth: usize,
    children: Vec<Widget>,
    mode: RowMode,
) -> Vec<AnyElement> {
    children
        .into_iter()
        .enumerate()
        .map(|(index, child)| {
            let child_scope = format!("{parent_scope}.{}", super::widget_scope_id(&child, index));
            render_widget_node(rctx, child_scope, depth + 1, mode, child)
        })
        .collect()
}

pub(super) fn render_row(
    parent_scope: &str,
    rctx: &mut WidgetRenderCtx<'_>,
    depth: usize,
    children: Vec<Widget>,
    gap: Option<f32>,
    wrap: bool,
) -> AnyElement {
    let gap_px = gap.map_or(6., |g| finite_clamp(g, 0., 64.));
    let sidebar_w = match rctx.surface {
        WidgetSurface::Panel { width, .. }
        | WidgetSurface::Row {
            panel: Some((_, width)),
            ..
        } => Some(*width),
        WidgetSurface::Sidebar { window, .. } | WidgetSurface::Row { window, .. } => {
            let m = rctx.model.read(rctx.cx);
            Some(m.effective_sidebar_content_width(f32::from(window.viewport_size().width)))
        }
        WidgetSurface::Modal { .. } => None,
    };
    if let WidgetSurface::Panel { width, .. } = rctx.surface
        && !wrap
        && children.len() > 1
        && *width < children.len() as f32 * 158.
    {
        return vstack(gap_px)
            .w_full()
            .min_w_0()
            .children(render_children(
                parent_scope,
                rctx,
                depth,
                children,
                RowMode::Stacked,
            ))
            .into_any_element();
    }
    let has_poster_or_card = children.iter().any(widget_is_card_or_poster);
    if let Some(cols) =
        sidebar_w.and_then(|w| narrow_poster_row_columns(children.len(), has_poster_or_card, w))
    {
        let rendered = render_children(parent_scope, rctx, depth, children, RowMode::Stacked);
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
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(px(gap_px))
                    .children(
                        row_items
                            .into_iter()
                            .map(|el| div().flex_1().min_w_0().flex().flex_col().child(el)),
                    )
                    .children((0..pad).map(|_| div().flex_1().min_w_0())),
            );
        }
        return vstack(gap_px)
            .w_full()
            .min_w_0()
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
    let rendered = render_children(parent_scope, rctx, depth, children, child_mode);
    div()
        .w_full()
        .min_w_0()
        .flex()
        .when(has_block && !wrap, |d| d.items_start())
        .when(!has_block || wrap, |d| d.items_center())
        .when(wrap, |d| d.flex_wrap())
        .gap(px(gap_px))
        .children(rendered)
        .into_any_element()
}

pub(super) fn render_column(
    parent_scope: &str,
    rctx: &mut WidgetRenderCtx<'_>,
    depth: usize,
    children: Vec<Widget>,
    gap: Option<f32>,
) -> AnyElement {
    let gap_px = gap.map_or(6., |g| finite_clamp(g, 0., 64.));
    let rendered = render_children(parent_scope, rctx, depth, children, RowMode::Stacked);
    vstack(gap_px)
        .w_full()
        .min_w_0()
        .children(rendered)
        .into_any_element()
}

pub(super) fn render_card(
    parent_scope: &str,
    rctx: &mut WidgetRenderCtx<'_>,
    depth: usize,
    spec: CardSpec,
) -> AnyElement {
    let CardSpec {
        title,
        children,
        bg,
        border,
        accent,
    } = spec;
    let t = rctx.t;
    let bg_col = bg
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t))
        .unwrap_or(t.card_bg);
    let border_col = border
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t))
        .unwrap_or(if accent { t.accent } else { t.line });
    let rendered = render_children(parent_scope, rctx, depth, children, RowMode::Stacked);
    let narrow_sidebar = match rctx.surface {
        WidgetSurface::Panel { width, .. }
        | WidgetSurface::Row {
            panel: Some((_, width)),
            ..
        } => *width < 320.,
        WidgetSurface::Sidebar { window, .. } | WidgetSurface::Row { window, .. } => {
            let m = rctx.model.read(rctx.cx);
            m.sidebar_is_narrow_for(f32::from(window.viewport_size().width))
        }
        WidgetSurface::Modal { .. } => false,
    };
    let card_gap = if narrow_sidebar { 4. } else { 6. };
    let card_pad = if narrow_sidebar { 7. } else { 10. };
    vstack(card_gap)
        .w_full()
        .min_w_0()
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
                        r.child(div().flex_none().size(px(ACCENT_DOT_SIZE)).bg(t.accent))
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

pub(super) fn render_badge(ctx: &WidgetCx<'_>, row_mode: RowMode, spec: BadgeSpec) -> AnyElement {
    let BadgeSpec {
        text,
        color,
        bg,
        icon_name,
        action_id,
    } = spec;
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
    let pid_owned = ctx.target.clone();
    let pill = hstack(4.)
        .id(widget_element_id("pl-badge", &ctx.scope, None))
        .flex_none()
        .px(px(BADGE_PAD_X))
        .py(px(BADGE_PAD_Y))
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
                pid_owned.button(this, &act, w, cx);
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

fn resolve_remote_image_content(
    rctx: &mut WidgetRenderCtx<'_>,
    resource: RemoteResource,
) -> Option<AnyElement> {
    super::resolve_widget_thumbnail(rctx, Some(&resource)).map(|render_img| {
        img(render_img)
            .size_full()
            .object_fit(ObjectFit::Contain)
            .into_any_element()
    })
}

fn resolve_inline_svg_content(
    rctx: &WidgetRenderCtx<'_>,
    svg_doc: &str,
    target_w: u32,
    target_h: u32,
) -> Option<AnyElement> {
    let trimmed = svg_doc.trim();
    let lookup = rctx
        .model
        .read(rctx.cx)
        .plugin_ui
        .inline_svgs
        .lookup(rctx.pid, trimmed, target_w, target_h);
    match lookup {
        Some(InlineSvgLookup::Ready(render_img)) => Some(
            img(render_img)
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
        ),
        Some(InlineSvgLookup::Failed | InlineSvgLookup::InFlight) => None,
        None => {
            schedule_missing_inline_svg(rctx, trimmed, target_w, target_h);
            None
        }
    }
}

fn schedule_missing_inline_svg(
    rctx: &WidgetRenderCtx<'_>,
    trimmed: &str,
    target_w: u32,
    target_h: u32,
) {
    if rctx
        .model
        .read(rctx.cx)
        .plugin_ui
        .inline_svgs
        .is_scheduled_this_frame(rctx.pid, trimmed, target_w, target_h)
    {
        return;
    }
    let Some(prep) = prepare_normalized_svg(trimmed, target_w, target_h) else {
        return;
    };
    let can_schedule = rctx
        .model
        .read(rctx.cx)
        .plugin_ui
        .inline_svgs
        .try_reserve_frame_slot_for(rctx.pid, &prep.trimmed_svg, target_w, target_h);
    if !can_schedule {
        return;
    }
    let window = match rctx.surface {
        WidgetSurface::Sidebar { window, .. }
        | WidgetSurface::Panel { window, .. }
        | WidgetSurface::Row { window, .. }
        | WidgetSurface::Modal { window, .. } => *window,
    };
    let weak = rctx.model.downgrade();
    let req = InlineSvgRequest {
        owner: rctx.pid.to_string(),
        svg: prep.trimmed_svg,
        normalized_svg: prep.normalized_svg,
        width: target_w,
        height: target_h,
        raster_w: prep.raster_w,
        raster_h: prep.raster_h,
    };
    window.on_next_frame(move |_window, cx| {
        let _ = weak.update(cx, |this, cx| {
            this.schedule_inline_svg_raster(req, cx);
        });
    });
}

pub(super) fn render_image(
    scope: &str,
    rctx: &mut WidgetRenderCtx<'_>,
    spec: ImageSpec,
) -> AnyElement {
    let t = rctx.t;
    let (default_w, narrow_sidebar) = match rctx.surface {
        WidgetSurface::Panel { width, .. }
        | WidgetSurface::Row {
            panel: Some((_, width)),
            ..
        } => (*width, *width < 320.),
        WidgetSurface::Modal { modal_w, .. } => ((*modal_w - 28.).max(120.), false),
        WidgetSurface::Sidebar { window, .. } | WidgetSurface::Row { window, .. } => {
            let m = rctx.model.read(rctx.cx);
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
        resolve_remote_image_content(rctx, resource)
    } else if let Some(svg_doc) = spec.svg {
        let window = match rctx.surface {
            WidgetSurface::Sidebar { window, .. }
            | WidgetSurface::Panel { window, .. }
            | WidgetSurface::Row { window, .. }
            | WidgetSurface::Modal { window, .. } => *window,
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
        resolve_inline_svg_content(rctx, &svg_doc, target_w, target_h)
    } else {
        None
    };

    let action = spec.action_id.filter(|a| !a.is_empty());
    let clickable = action.is_some();
    let pid_owned = rctx.target();
    let frame = div()
        .id(widget_element_id("pl-img", scope, None))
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
            d.on_click(model_listener(rctx.model, move |this, _, w, cx| {
                pid_owned.button(this, &act, w, cx);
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
            "<svg width=\"11in\" height=\"11in\"><path d=\"M0 0\"/></svg>",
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
    fn prepare_normalized_svg_preserves_single_axis_viewbox_ratio_and_css_physical_units() {
        // Single-axis width with square viewBox must scale height proportionally (not 200x16).
        let square = prepare_normalized_svg(
            r#"<svg width="200" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6"/></svg>"#,
            400,
            400,
        )
        .expect("single-axis width with viewBox");
        assert_eq!((square.raster_w, square.raster_h), (400, 400));
        let (open_tag, _) = square.normalized_svg.split_once('>').expect("open tag");
        assert!(open_tag.contains("width=\"400\" height=\"400\""));
        assert!(open_tag.contains("viewBox=\"0 0 16 16\""));
        assert!(!open_tag.contains("width=\"200\""));

        // Single-axis width with 2:1 viewBox -> 200x100 intrinsic -> 400x200 raster.
        let rect = prepare_normalized_svg(
            r#"<svg width="200" viewBox="0 0 16 8"><rect width="16" height="8"/></svg>"#,
            400,
            400,
        )
        .expect("single-axis width with 2:1 viewBox");
        assert_eq!((rect.raster_w, rect.raster_h), (400, 200));

        // Single-axis height with 2:1 viewBox -> 400x200 intrinsic -> 400x200 raster.
        let by_h = prepare_normalized_svg(
            r#"<svg height="200" viewBox="0 0 16 8"><rect width="16" height="8"/></svg>"#,
            400,
            400,
        )
        .expect("single-axis height with 2:1 viewBox");
        assert_eq!((by_h.raster_w, by_h.raster_h), (400, 200));

        // CSS physical units accepted by iris_api::svg (72pt = 96px, 10in = 960px).
        let pt = prepare_normalized_svg(
            r#"<svg width="72pt" height="72pt"><rect width="96" height="96"/></svg>"#,
            192,
            192,
        )
        .expect("72pt physical units");
        assert_eq!((pt.raster_w, pt.raster_h), (192, 192));
        assert!(pt.normalized_svg.contains("viewBox=\"0 0 96 96\""));

        let inches = prepare_normalized_svg(
            r#"<svg width="10in" height="5in"><rect width="960" height="480"/></svg>"#,
            480,
            480,
        )
        .expect("10in x 5in physical units");
        assert_eq!((inches.raster_w, inches.raster_h), (480, 240));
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
        let stored = cache.finish_raster(key, g, Some((img, 4)), true);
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
