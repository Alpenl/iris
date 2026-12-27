//! Viewport normalized `[0..1]` HUD renderer for all 9 `OverlayNode` variants
//! (`Box`, `Line`, `Grid`, `Crosshair`, `Text`, `Bars`, `Polyline`, `Circle`, `Button`).

use gpui::{
    AnyElement, App, Div, Entity, FontWeight, InteractiveElement, IntoElement, LineCap, LineJoin,
    MouseButton, ParentElement, PathBuilder, PathStyle, Pixels, Point, Rgba, SharedString,
    StatefulInteractiveElement, StrokeOptions, Styled, Window, canvas, div, point,
    prelude::FluentBuilder, px, relative,
};
use iris_api::{Color, OverlayNode, TextAlign};

use super::super::WindowShell;
use super::super::kit::tip;
use super::super::views::model_listener;
use super::custom_plugin_icon;
use crate::theme::{ThemeFonts, ThemeTokens, parse_hex_rgba};

/// Resolves a plugin [`Color`] against host [`ThemeTokens`] or `#RRGGBB[AA]`.
pub(in crate::ui) fn resolve_plugin_color(
    color: Option<&Color>,
    fallback: Rgba,
    t: ThemeTokens,
) -> Rgba {
    match color {
        Some(Color::White) => t.text,
        Some(Color::Muted) => t.text_muted,
        Some(Color::Dim) => t.text_dim,
        Some(Color::Dark) => t.window_bg,
        Some(Color::Accent) => t.accent,
        Some(Color::Hex(hex)) => parse_hex_rgba(hex).unwrap_or(fallback),
        None => fallback,
    }
}

/// Resolves a plugin [`Color`] scaled by `opacity` (`0.0..=1.0`, falling back to `default_opacity` if non-finite).
pub(in crate::ui) fn resolve_plugin_color_alpha(
    color: &Color,
    opacity: f32,
    default_opacity: f32,
    t: ThemeTokens,
) -> Rgba {
    let mut c = resolve_plugin_color(Some(color), t.accent, t);
    let op = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        default_opacity
    };
    c.a = (c.a * op).clamp(0.0, 1.0);
    c
}

pub(in crate::ui) fn resolve_overlay_color(color: &Color, opacity: f32, t: ThemeTokens) -> Rgba {
    resolve_plugin_color_alpha(color, opacity, 0.6, t)
}

pub(in crate::ui) fn finite_clamp(value: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        min
    }
}

pub(in crate::ui) fn render_plugin_overlay(
    model: &Entity<WindowShell>,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    render_overlay_nodes(model, m.plugins().window().overlay_nodes(), cx)
}

pub(in crate::ui) fn render_overlay_nodes<'a>(
    model: &Entity<WindowShell>,
    tagged: impl Iterator<Item = (&'a str, &'a OverlayNode)>,
    cx: &App,
) -> Option<impl IntoElement> {
    let mut tagged_nodes = tagged.peekable();
    tagged_nodes.peek()?;

    let t = ThemeTokens::of(cx);
    let fonts = ThemeFonts::of(cx);
    let mut elements: Vec<AnyElement> = Vec::new();

    for (idx, (pid, node)) in tagged_nodes.enumerate() {
        match node {
            OverlayNode::Box { .. } => elements.extend(box_node(node, t)),
            OverlayNode::Line { .. } => elements.extend(line_node(node, t)),
            OverlayNode::Grid { .. } => elements.extend(grid_node(node, t)),
            OverlayNode::Crosshair { .. } => elements.extend(crosshair_node(node, t)),
            OverlayNode::Text { .. } => elements.extend(text_node(node, t, &fonts)),
            OverlayNode::Bars { .. } => elements.extend(bars_node(node, t)),
            OverlayNode::Polyline { .. } => elements.extend(polyline_node(node, t)),
            OverlayNode::Circle { .. } => elements.extend(circle_node(node, t)),
            OverlayNode::Button { .. } => elements.extend(button_node(model, idx, pid, node, t)),
        }
    }
    Some(div().absolute().inset_0().children(elements))
}

/// Absolutely positioned div covering the normalized rect `x, y, w, h`.
fn normalized_rect(x: f32, y: f32, w: f32, h: f32) -> Div {
    div()
        .absolute()
        .left(relative(finite_clamp(x, 0., 1.)))
        .top(relative(finite_clamp(y, 0., 1.)))
        .w(relative(finite_clamp(w, 0., 1.)))
        .h(relative(finite_clamp(h, 0., 1.)))
}

fn box_node(node: &OverlayNode, t: ThemeTokens) -> Option<AnyElement> {
    let OverlayNode::Box {
        x,
        y,
        w,
        h,
        ref fill,
        ref border,
        border_width,
        radius,
        opacity,
    } = *node
    else {
        return None;
    };
    let rad = finite_clamp(radius, 0., 64.);
    let bw = if border_width.is_finite() {
        border_width.clamp(0., 16.)
    } else {
        1.
    };
    Some(
        normalized_rect(x, y, w, h)
            .when_some(fill.as_ref(), |d, fc| {
                d.bg(resolve_overlay_color(fc, opacity, t))
            })
            .when(rad > 0., |d| d.rounded(px(rad)))
            .when_some(border.as_ref().filter(|_| bw > 0.), |d, bc| {
                d.border(px(bw))
                    .border_color(resolve_overlay_color(bc, opacity, t))
            })
            .into_any_element(),
    )
}

fn line_node(node: &OverlayNode, t: ThemeTokens) -> Option<AnyElement> {
    let OverlayNode::Line {
        x1,
        y1,
        x2,
        y2,
        ref color,
        width,
        opacity,
    } = *node
    else {
        return None;
    };
    let c = resolve_overlay_color(color, opacity, t);
    let lw = if width.is_finite() {
        width.clamp(0.5, 16.)
    } else {
        1.
    };
    let [x1, y1, x2, y2] = [x1, y1, x2, y2].map(|v| finite_clamp(v, 0., 1.));
    Some(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
                    return;
                }
                let p1 = point(
                    bounds.origin.x + bounds.size.width * x1,
                    bounds.origin.y + bounds.size.height * y1,
                );
                let p2 = point(
                    bounds.origin.x + bounds.size.width * x2,
                    bounds.origin.y + bounds.size.height * y2,
                );
                if (p2.x - p1.x).abs() < px(0.01) && (p2.y - p1.y).abs() < px(0.01) {
                    return;
                }
                let mut builder = PathBuilder::stroke(px(lw));
                builder.move_to(p1);
                builder.line_to(p2);
                if let Ok(path) = builder.build() {
                    window.paint_path(path, c);
                }
            },
        )
        .absolute()
        .inset_0()
        .into_any_element(),
    )
}

fn grid_node(node: &OverlayNode, t: ThemeTokens) -> Vec<AnyElement> {
    let OverlayNode::Grid {
        cols,
        rows,
        ref color,
        opacity,
    } = *node
    else {
        return Vec::new();
    };
    let c = resolve_overlay_color(color, opacity, t);
    let cols = cols.clamp(1, 32);
    let rows = rows.clamp(1, 32);
    let verticals = (1..cols).map(|i| {
        div()
            .absolute()
            .left(relative(i as f32 / cols as f32))
            .top_0()
            .bottom_0()
            .w(px(1.))
            .bg(c)
            .into_any_element()
    });
    let horizontals = (1..rows).map(|j| {
        div()
            .absolute()
            .top(relative(j as f32 / rows as f32))
            .left_0()
            .right_0()
            .h(px(1.))
            .bg(c)
            .into_any_element()
    });
    verticals.chain(horizontals).collect()
}

fn crosshair_node(node: &OverlayNode, t: ThemeTokens) -> Vec<AnyElement> {
    let OverlayNode::Crosshair {
        x,
        y,
        size,
        ref color,
        opacity,
    } = *node
    else {
        return Vec::new();
    };
    let c = resolve_overlay_color(color, opacity, t);
    let cx_pos = finite_clamp(x, 0., 1.);
    let cy_pos = finite_clamp(y, 0., 1.);
    let arm = finite_clamp(size, 0.005, 1.0);
    let h_left = (cx_pos - arm * 0.5).clamp(0., 1.);
    let h_right = (cx_pos + arm * 0.5).clamp(0., 1.);
    let v_top = (cy_pos - arm * 0.5).clamp(0., 1.);
    let v_bottom = (cy_pos + arm * 0.5).clamp(0., 1.);
    vec![
        div()
            .absolute()
            .left(relative(h_left))
            .top(relative(cy_pos))
            .w(relative((h_right - h_left).max(0.)))
            .h(px(1.))
            .bg(c)
            .into_any_element(),
        div()
            .absolute()
            .left(relative(cx_pos))
            .top(relative(v_top))
            .w(px(1.))
            .h(relative((v_bottom - v_top).max(0.)))
            .bg(c)
            .into_any_element(),
    ]
}

fn text_node(node: &OverlayNode, t: ThemeTokens, fonts: &ThemeFonts) -> Option<AnyElement> {
    let OverlayNode::Text {
        x,
        y,
        text: ref content,
        size,
        ref color,
        ref bg,
        mono,
        align,
        opacity,
        bold,
        ref border,
        bg_radius,
        padding,
        max_width,
    } = *node
    else {
        return None;
    };
    let sz = if size.is_finite() {
        size.clamp(8., 160.)
    } else {
        12.
    };
    let fg = resolve_overlay_color(color, opacity, t);
    let x = finite_clamp(x, 0., 1.);
    let y = finite_clamp(y, 0., 1.);
    let mw = max_width
        .filter(|w| w.is_finite() && *w > 0.)
        .map(|w| w.clamp(0.01, 4096.));
    let chip_radius = bg_radius
        .filter(|r| r.is_finite())
        .map(|r| px(r.clamp(0., 64.)))
        .or_else(|| (bg.is_some() || border.is_some()).then_some(t.radius_md));

    let pad = padding.filter(|p| p.is_finite()).map(|p| p.clamp(0., 64.));
    let chip = div()
        .font_family(if mono {
            fonts.mono.clone()
        } else {
            fonts.ui.clone()
        })
        .text_size(px(sz))
        .when(bold, |d| d.font_weight(FontWeight::BOLD))
        .text_color(fg)
        .when_some(bg.as_ref(), |d, bg_col| {
            d.bg(resolve_overlay_color(bg_col, opacity, t))
        })
        .when_some(border.as_ref(), |d, bc| {
            d.border_1()
                .border_color(resolve_overlay_color(bc, opacity, t))
        })
        .when_some(chip_radius, |d, r| d.rounded(r))
        .when_some(pad, |d, p| d.p(px(p)))
        .when(pad.is_none() && (bg.is_some() || border.is_some()), |d| {
            d.px(px(6.)).py(px(2.))
        })
        .when_some(mw.filter(|w| *w > 1.0), |d, w| d.max_w(px(w)))
        .child(content.clone());

    let rel_mw = mw.filter(|w| *w <= 1.0);
    let positioned = match align {
        TextAlign::Left => div()
            .absolute()
            .left(relative(x))
            .top(relative(y))
            .when_some(rel_mw, |d, w| d.max_w(relative(w)))
            .child(chip),
        TextAlign::Right => div()
            .absolute()
            .right(relative((1.0 - x).clamp(0., 1.)))
            .top(relative(y))
            .when_some(rel_mw, |d, w| d.max_w(relative(w)))
            .text_right()
            .child(chip),
        TextAlign::Center => {
            let mut half_span = x.min(1.0 - x).max(0.02);
            if let Some(w) = rel_mw {
                half_span = half_span.min(w * 0.5).max(0.005);
            }
            div()
                .absolute()
                .left(relative((x - half_span).clamp(0., 1.)))
                .w(relative((half_span * 2.0).clamp(0.01, 1.0)))
                .top(relative(y))
                .flex()
                .justify_center()
                .text_center()
                .child(chip)
        }
    };
    Some(positioned.into_any_element())
}

fn bars_node(node: &OverlayNode, t: ThemeTokens) -> Option<AnyElement> {
    let OverlayNode::Bars {
        x,
        y,
        w,
        h,
        ref values,
        ref color,
        opacity,
        gap,
        radius,
        ref bg,
    } = *node
    else {
        return None;
    };
    if values.is_empty() {
        return None;
    }
    let c = resolve_overlay_color(color, opacity, t);
    let gap_px = gap
        .filter(|g| g.is_finite())
        .map_or(1., |g| g.clamp(0., 32.));
    let bar_rad = radius
        .filter(|r| r.is_finite())
        .map_or(0., |r| r.clamp(0., 32.));
    Some(
        normalized_rect(x, y, w, h)
            .flex()
            .items_end()
            .gap(px(gap_px))
            .when_some(bg.as_ref(), |d, bg_col| {
                d.bg(resolve_overlay_color(bg_col, opacity, t))
                    .when(bar_rad > 0., |d| d.rounded(px(bar_rad)).overflow_hidden())
            })
            .children(values.iter().copied().map(|v| {
                let ratio = if v.is_finite() { v.clamp(0., 1.) } else { 0. };
                div()
                    .flex_1()
                    .min_w(px(1.))
                    .h(relative(ratio))
                    .bg(c)
                    .when(bar_rad > 0., |d| d.rounded(px(bar_rad)))
            }))
            .into_any_element(),
    )
}

fn dedup_screen_points(raw: impl Iterator<Item = Point<Pixels>>) -> Vec<Point<Pixels>> {
    let mut out: Vec<Point<Pixels>> = Vec::new();
    for p in raw {
        if let Some(&prev) = out.last()
            && (p.x - prev.x).abs() < px(0.01)
            && (p.y - prev.y).abs() < px(0.01)
        {
            continue;
        }
        out.push(p);
    }
    out
}

/// Paints a stroked line segment between `p1` and `p2`.
pub(in crate::ui) fn paint_segment_path(
    window: &mut Window,
    p1: Point<Pixels>,
    p2: Point<Pixels>,
    width: f32,
    color: Rgba,
    cap: LineCap,
) {
    if (p2.x - p1.x).abs() < px(0.05) && (p2.y - p1.y).abs() < px(0.05) {
        return;
    }
    let mut builder = PathBuilder::fill().with_style(PathStyle::Stroke(StrokeOptions {
        line_width: width.max(0.5),
        line_cap: cap,
        line_join: LineJoin::Round,
        miter_limit: 4.0,
    }));
    builder.move_to(p1);
    builder.line_to(p2);
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Paints an optionally filled and/or stroked polyline path across `points`.
pub(in crate::ui) fn paint_polyline_path(
    window: &mut Window,
    points: &[Point<Pixels>],
    fill: Option<Rgba>,
    stroke: Option<(Rgba, f32, LineCap)>,
    closed: bool,
) {
    let Some((&first, rest)) = points.split_first() else {
        return;
    };
    if rest.is_empty() {
        return;
    }
    if let Some(fc) = fill.filter(|c| c.a > 0.)
        && points.len() >= 3
    {
        let mut builder = PathBuilder::fill();
        builder.move_to(first);
        for &p in rest {
            builder.line_to(p);
        }
        builder.close();
        if let Ok(path) = builder.build() {
            window.paint_path(path, fc);
        }
    }
    if let Some((sc, width, cap)) = stroke.filter(|(c, _, _)| c.a > 0.) {
        let mut builder = PathBuilder::fill().with_style(PathStyle::Stroke(StrokeOptions {
            line_width: width.max(0.5),
            line_cap: cap,
            line_join: LineJoin::Round,
            miter_limit: 4.0,
        }));
        builder.move_to(first);
        for &p in rest {
            builder.line_to(p);
        }
        if closed {
            builder.close();
        }
        if let Ok(path) = builder.build() {
            window.paint_path(path, sc);
        }
    }
}

/// Paints an optionally filled and/or stroked circle at `center` with pixel `radius`.
pub(in crate::ui) fn paint_circle_path(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    fill: Option<Rgba>,
    stroke: Option<(Rgba, f32)>,
) {
    if !radius.is_finite() || radius < 0.25 {
        return;
    }
    let rad_px = px(radius);
    let build_circle = |mut builder: PathBuilder| -> Option<gpui::Path> {
        let p_right = point(center.x + rad_px, center.y);
        let p_left = point(center.x - rad_px, center.y);
        let radii = point(rad_px, rad_px);
        builder.move_to(p_right);
        builder.arc_to(radii, px(0.), false, true, p_left);
        builder.arc_to(radii, px(0.), false, true, p_right);
        builder.close();
        builder.build().ok()
    };
    if let Some(fc) = fill.filter(|c| c.a > 0.)
        && let Some(path) = build_circle(PathBuilder::fill())
    {
        window.paint_path(path, fc);
    }
    if let Some((sc, width)) = stroke.filter(|(c, _)| c.a > 0.)
        && let Some(path) = build_circle(PathBuilder::stroke(px(width.max(0.5))))
    {
        window.paint_path(path, sc);
    }
}

fn polyline_node(node: &OverlayNode, t: ThemeTokens) -> Option<AnyElement> {
    let OverlayNode::Polyline {
        ref points,
        ref color,
        ref fill,
        width,
        closed,
        opacity,
    } = *node
    else {
        return None;
    };
    if points.len() < 2 {
        return None;
    }
    let pts: Vec<(f32, f32)> = points
        .iter()
        .take(256)
        .map(|&(px_n, py_n)| (finite_clamp(px_n, 0., 1.), finite_clamp(py_n, 0., 1.)))
        .collect();
    let stroke_col = resolve_overlay_color(color, opacity, t);
    let fill_col = fill
        .as_ref()
        .map(|fc| resolve_overlay_color(fc, opacity, t));
    let lw = if width.is_finite() {
        width.clamp(0.5, 16.)
    } else {
        1.
    };
    Some(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
                    return;
                }
                let screen_pts = dedup_screen_points(pts.iter().map(|&(nx, ny)| {
                    point(
                        bounds.origin.x + bounds.size.width * nx,
                        bounds.origin.y + bounds.size.height * ny,
                    )
                }));
                paint_polyline_path(
                    window,
                    &screen_pts,
                    fill_col,
                    Some((stroke_col, lw, LineCap::Butt)),
                    closed,
                );
            },
        )
        .absolute()
        .inset_0()
        .into_any_element(),
    )
}

fn circle_node(node: &OverlayNode, t: ThemeTokens) -> Option<AnyElement> {
    let OverlayNode::Circle {
        x,
        y,
        r,
        ref fill,
        ref border,
        border_width,
        opacity,
    } = *node
    else {
        return None;
    };
    let cx_n = finite_clamp(x, 0., 1.);
    let cy_n = finite_clamp(y, 0., 1.);
    let r_n = finite_clamp(r, 0., 1.);
    if r_n <= 0. {
        return None;
    }
    let bw = if border_width.is_finite() {
        border_width.clamp(0., 16.)
    } else {
        1.
    };
    let fill_col = fill
        .as_ref()
        .map(|fc| resolve_overlay_color(fc, opacity, t));
    let border_col = border
        .as_ref()
        .filter(|_| bw > 0.)
        .map(|bc| resolve_overlay_color(bc, opacity, t));
    if fill_col.is_none() && border_col.is_none() {
        return None;
    }
    Some(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if !(bounds.size.width > px(0.) && bounds.size.height > px(0.)) {
                    return;
                }
                let min_dim = bounds.size.width.min(bounds.size.height);
                let rad_px = f32::from(min_dim * r_n);
                let center = point(
                    bounds.origin.x + bounds.size.width * cx_n,
                    bounds.origin.y + bounds.size.height * cy_n,
                );
                paint_circle_path(
                    window,
                    center,
                    rad_px,
                    fill_col,
                    border_col.map(|bc| (bc, bw)),
                );
            },
        )
        .absolute()
        .inset_0()
        .into_any_element(),
    )
}

fn button_node(
    model: &Entity<WindowShell>,
    idx: usize,
    pid: &str,
    node: &OverlayNode,
    t: ThemeTokens,
) -> Option<AnyElement> {
    let OverlayNode::Button {
        ref id,
        x,
        y,
        ref label,
        icon: ref icon_name,
        accent: hi,
        ref action_id,
        ref color,
        ref bg,
        ref border,
        opacity,
        radius,
        ref tooltip,
        align,
    } = *node
    else {
        return None;
    };
    let btn_id = SharedString::from(format!("hud-btn:{idx}:{pid}:{id}"));
    let fg_custom = color.as_ref().map(|c| resolve_overlay_color(c, 1.0, t));
    let bg_col = bg
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t))
        .unwrap_or(if hi { t.selected } else { t.overlay });
    let border_col = border
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t))
        .unwrap_or(if hi { t.accent } else { t.line_strong });
    let text_col = fg_custom.unwrap_or(if hi { t.text } else { t.text_muted });
    let icon_col = fg_custom.unwrap_or(if hi { t.accent } else { t.text_dim });
    let btn_radius = radius
        .filter(|r| r.is_finite())
        .map_or(t.radius_md, |r| px(r.clamp(0., 64.)));
    let glyph = icon_name
        .as_deref()
        .and_then(|name| custom_plugin_icon(name, px(12.), icon_col));
    let has_glyph = glyph.is_some();
    let pid = pid.to_owned();
    let action_id = action_id.clone();
    let x_n = finite_clamp(x, 0., 1.);
    let y_n = finite_clamp(y, 0., 1.);

    let btn = div()
        .id(btn_id)
        .h(px(24.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded(btn_radius)
        .cursor_pointer()
        .whitespace_nowrap()
        .bg(bg_col)
        .border_1()
        .border_color(border_col)
        .text_size(px(11.))
        .text_color(text_col)
        .when_some(opacity.filter(|o| o.is_finite()), |d, o| {
            d.opacity(o.clamp(0., 1.))
        })
        .hover(|s| s.bg(t.hover).text_color(t.text).border_color(t.accent))
        .when_some(tooltip.clone().filter(|s| !s.is_empty()), |d, tip_str| {
            d.tooltip(tip(tip_str, None))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.invoke_plugin_action(&pid, &action_id, w, cx);
        }))
        .children(glyph)
        .when(!has_glyph && hi, |d| {
            d.child(div().size(px(5.)).bg(fg_custom.unwrap_or(t.accent)))
        })
        .when(!label.is_empty(), |d| d.child(label.clone()));

    let positioned = match align {
        TextAlign::Left => btn
            .absolute()
            .left(relative(x_n))
            .top(relative(y_n))
            .into_any_element(),
        TextAlign::Right => btn
            .absolute()
            .right(relative((1.0 - x_n).clamp(0., 1.)))
            .top(relative(y_n))
            .into_any_element(),
        TextAlign::Center => {
            let half_span = x_n.min(1.0 - x_n).max(0.02);
            div()
                .absolute()
                .left(relative((x_n - half_span).clamp(0., 1.)))
                .w(relative((half_span * 2.0).clamp(0.04, 1.0)))
                .top(relative(y_n))
                .flex()
                .justify_center()
                .child(btn)
                .into_any_element()
        }
    };
    Some(positioned)
}

#[cfg(test)]
mod tests {
    use gpui::{point, px};
    use iris_api::Color;

    use super::{dedup_screen_points, finite_clamp, resolve_overlay_color};
    use crate::theme::ThemeTokens;

    #[test]
    fn overlay_geometry_is_finite_before_arithmetic() {
        for value in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            -f32::MAX,
        ] {
            assert!((0. ..=1.).contains(&finite_clamp(value, 0., 1.)));
        }
    }

    #[test]
    fn overlay_colors_honor_full_zero_to_one_opacity_and_polyline_dedup() {
        let t =
            ThemeTokens::resolve_scaled("graphite", None, iris_core::settings::UiSize::Standard);
        let full = resolve_overlay_color(&Color::Hex("#FF0000".into()), 1.0, t);
        assert!((full.a - 1.0).abs() < 1e-6);
        let transparent = resolve_overlay_color(&Color::Hex("#FF0000".into()), 0.0, t);
        assert!((transparent.a - 0.0).abs() < 1e-6);
        let fallback = resolve_overlay_color(&Color::White, f32::NAN, t);
        assert!((fallback.a - 0.6 * t.text.a).abs() < 1e-5);

        let deduped = dedup_screen_points(
            [
                point(px(10.), px(20.)),
                point(px(10.005), px(20.005)),
                point(px(30.), px(40.)),
            ]
            .into_iter(),
        );
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0], point(px(10.), px(20.)));
        assert_eq!(deduped[1], point(px(30.), px(40.)));
    }
}
