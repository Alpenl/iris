//! Renderers for container, chip, and media plugin widgets (`Row`, `Column`, `Card`,
//! `Badge`, `Image`) with depth-bounded recursion and recursive remote thumbnail collection.

use std::sync::Arc;

use gpui::{
    AnyElement, FontWeight, Image, ImageFormat, InteractiveElement, IntoElement, MouseButton,
    ObjectFit, ParentElement, StatefulInteractiveElement, Styled, StyledImage, div, img,
    prelude::FluentBuilder, px,
};
use iris_api::{Color, RemoteResource, Widget};

use super::super::super::views::model_listener;
use super::super::custom_plugin_icon;
use super::super::overlay::resolve_overlay_color;
use super::{
    RowMode, WidgetCx, WidgetSurface, hstack, render_widget_node, trunc_txt, txt, vstack,
    widget_element_id,
};

const MAX_INLINE_SVG_BYTES: usize = 16 * 1024;

fn finite_clamp(value: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        min
    }
}

/// Defense-in-depth check on inline `Widget::Image { svg }` payloads before feeding `resvg`.
pub(super) fn is_safe_inline_svg(svg: &str) -> bool {
    let trimmed = svg.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_INLINE_SVG_BYTES {
        return false;
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("<svg") || !lower.ends_with("</svg>") {
        return false;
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
            return false;
        }
    }
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'>') else {
                return false;
            };
            let inner = lower[i + 1..i + 1 + rel_end].trim();
            if !inner.starts_with('/')
                && let Some(attr_start) = inner.find(|c: char| c.is_ascii_whitespace())
                && let Some((attrs, _)) = inner[attr_start..].rsplit_once('=')
            {
                for part in attrs.split('=') {
                    let attr = part
                        .split_ascii_whitespace()
                        .next_back()
                        .unwrap_or("")
                        .trim();
                    if attr.starts_with("on")
                        || matches!(
                            attr,
                            "href" | "style" | "filter" | "clip-path" | "mask" | "src"
                        )
                    {
                        return false;
                    }
                }
            }
            i = i + 1 + rel_end + 1;
        } else {
            i += 1;
        }
    }
    true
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
    vstack(6.)
        .w_full()
        .min_w(px(0.))
        .p(px(10.))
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
        .and_then(|name| custom_plugin_icon(name, 11., fg_col));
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
    let default_w = match surface {
        WidgetSurface::Modal { modal_w, .. } => (*modal_w - 28.).max(120.),
        WidgetSurface::Sidebar { .. } => {
            (ctx.model.read(ctx.cx).settings().directory_width - 40.).clamp(120., 480.)
        }
    };
    let (resolved_w, resolved_h) =
        resolve_image_dimensions(spec.width, spec.height, spec.aspect_ratio, default_w);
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
    } else if let Some(svg_doc) = spec.svg.filter(|s| is_safe_inline_svg(s)) {
        let image = Arc::new(Image::from_bytes(
            ImageFormat::Svg,
            svg_doc.trim().as_bytes().to_vec(),
        ));
        Some(
            img(image)
                .size_full()
                .object_fit(ObjectFit::Contain)
                .with_fallback(|| div().into_any_element())
                .into_any_element(),
        )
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
    use super::{is_safe_inline_svg, resolve_image_dimensions};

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
    fn inline_svg_defense_accepts_static_vector_and_rejects_active_content() {
        assert!(is_safe_inline_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="8" fill="#3B82F6"/></svg>"##
        ));
        for bad in [
            "",
            "not svg",
            "<svg><script>alert(1)</script></svg>",
            "<svg onload=\"evil()\"><path d=\"M0 0\"/></svg>",
            "<svg><image href=\"https://evil.example/x.png\"/></svg>",
            "<svg><path style=\"fill:url(http://evil)\" d=\"M0 0\"/></svg>",
            "<!DOCTYPE svg><svg><path d=\"M0 0\"/></svg>",
        ] {
            assert!(!is_safe_inline_svg(bad), "should reject {bad:?}");
        }
    }
}
