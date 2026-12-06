//! Viewport normalized `[0..1]` HUD renderer for all 7 `OverlayNode` variants
//! (`Box`, `Line`, `Grid`, `Crosshair`, `Text`, `Bars`, `Button`).

use gpui::{
    AnyElement, App, Div, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    PathBuilder, Rgba, SharedString, StatefulInteractiveElement, Styled, canvas, div, point,
    prelude::FluentBuilder, px, relative,
};
use iris_api::{Color, OverlayNode, TextAlign};

use super::super::WindowShell;
use super::super::kit::icon;
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens, parse_hex_rgba};

pub(in crate::ui) fn resolve_overlay_color(color: &Color, opacity: f32, t: ThemeTokens) -> Rgba {
    let mut c = match color {
        Color::White => t.text,
        Color::Muted => t.text_muted,
        Color::Dim => t.text_dim,
        Color::Dark => t.window_bg,
        Color::Accent => t.accent,
        Color::Hex(hex) => parse_hex_rgba(hex).unwrap_or(t.accent),
    };
    let op = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        0.6
    };
    c.a = (c.a * op).clamp(0.0, 1.0);
    c
}

fn finite_clamp(value: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        min
    }
}

/// Caps fill opacity at `0.75` for large (`w * h > 0.65`) overlay boxes so a plugin
/// cannot black out the viewport.
pub(in crate::ui) fn clamp_overlay_box_opacity(w: f32, h: f32, opacity: f32) -> f32 {
    let op = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        0.6
    };
    let area = finite_clamp(w, 0., 1.) * finite_clamp(h, 0., 1.);
    if area > 0.65 { op.min(0.75) } else { op }
}

pub(in crate::ui) fn render_plugin_overlay(
    model: &Entity<WindowShell>,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    render_overlay_nodes(model, m.plugins().overlay_nodes(), cx)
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
            OverlayNode::Polyline { .. } | OverlayNode::Circle { .. } => {}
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
    let rad = if radius.is_finite() {
        radius.clamp(0., 32.)
    } else {
        0.
    };
    let bw = if border_width.is_finite() {
        border_width.clamp(0., 8.)
    } else {
        1.
    };
    let fill_opacity = clamp_overlay_box_opacity(w, h, opacity);
    Some(
        normalized_rect(x, y, w, h)
            .when_some(fill.as_ref(), |d, fc| {
                d.bg(resolve_overlay_color(fc, fill_opacity, t))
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
        width.clamp(1., 6.)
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
    let cols = cols.clamp(2, 16);
    let rows = rows.clamp(2, 16);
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
    let arm = finite_clamp(size, 0.01, 0.5);
    vec![
        div()
            .absolute()
            .left(relative((cx_pos - arm * 0.5).clamp(0., 1.)))
            .top(relative(cy_pos))
            .w(relative(arm))
            .h(px(1.))
            .bg(c)
            .into_any_element(),
        div()
            .absolute()
            .left(relative(cx_pos))
            .top(relative((cy_pos - arm * 0.5).clamp(0., 1.)))
            .w(px(1.))
            .h(relative(arm))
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
        ..
    } = *node
    else {
        return None;
    };
    let sz = if size.is_finite() {
        size.clamp(9., 64.)
    } else {
        12.
    };
    let fg = resolve_overlay_color(color, opacity, t);
    let x = finite_clamp(x, 0., 1.);
    let y_clamped = finite_clamp(y, 0., 0.98);
    let chip = div()
        .font_family(if mono {
            fonts.mono.clone()
        } else {
            fonts.ui.clone()
        })
        .text_size(px(sz))
        .text_color(fg)
        .when_some(bg.as_ref(), |d, bg_col| {
            d.px(px(6.))
                .py(px(2.))
                .rounded(t.radius_md)
                .bg(resolve_overlay_color(
                    bg_col,
                    (opacity * 0.92).clamp(0.15, 0.96),
                    t,
                ))
                .border_1()
                .border_color(t.line)
        })
        .child(content.clone());

    let positioned = match align {
        TextAlign::Left => div()
            .absolute()
            .left(relative(x.clamp(0., 0.98)))
            .top(relative(y_clamped))
            .child(chip),
        TextAlign::Right => div()
            .absolute()
            .right(relative((1.0 - x.clamp(0., 1.)).clamp(0., 0.98)))
            .top(relative(y_clamped))
            .text_right()
            .child(chip),
        TextAlign::Center => {
            let x_c = x.clamp(0., 1.);
            let half_span = x_c.min(1.0 - x_c).max(0.02);
            div()
                .absolute()
                .left(relative((x_c - half_span).clamp(0., 1.)))
                .w(relative((half_span * 2.0).clamp(0.04, 1.0)))
                .top(relative(y_clamped))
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
        ..
    } = *node
    else {
        return None;
    };
    if values.is_empty() {
        return None;
    }
    let c = resolve_overlay_color(color, opacity, t);
    Some(
        normalized_rect(x, y, w, h)
            .flex()
            .items_end()
            .gap(px(1.))
            .children(values.iter().copied().map(|v| {
                let ratio = if v.is_finite() { v.clamp(0., 1.) } else { 0. };
                div().flex_1().min_w(px(1.)).h(relative(ratio)).bg(c)
            }))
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
        ..
    } = *node
    else {
        return None;
    };
    let btn_id = SharedString::from(format!("hud-btn:{idx}:{pid}:{id}"));
    let glyph = icon_name.as_deref().and_then(Icon::from_name);
    let pid = pid.to_owned();
    let action_id = action_id.clone();
    Some(
        div()
            .id(btn_id)
            .absolute()
            .left(relative(finite_clamp(x, 0.02, 0.94)))
            .top(relative(finite_clamp(y, 0.02, 0.92)))
            .h(px((f32::from(t.text_sm) * 2.1).ceil()))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(t.radius_md)
            .cursor_pointer()
            .whitespace_nowrap()
            .bg(if hi { t.selected } else { t.overlay })
            .border_1()
            .border_color(if hi { t.accent } else { t.line_strong })
            .text_size(t.text_sm)
            .text_color(if hi { t.text } else { t.text_muted })
            .hover(|s| s.bg(t.hover).text_color(t.text).border_color(t.accent))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.invoke_plugin_action(&pid, &action_id, w, cx);
            }))
            .when_some(glyph, |d, g| {
                d.child(icon(g, 12., if hi { t.accent } else { t.text_dim }))
            })
            .when(glyph.is_none() && hi, |d| {
                d.child(div().size(px(5.)).bg(t.accent))
            })
            .when(!label.is_empty(), |d| d.child(label.clone()))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::{clamp_overlay_box_opacity, finite_clamp};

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
    fn large_overlay_boxes_cap_fill_opacity_at_075() {
        assert!((clamp_overlay_box_opacity(0.9, 0.9, 1.0) - 0.75).abs() < 1e-6);
        assert!((clamp_overlay_box_opacity(1.0, 1.0, 0.95) - 0.75).abs() < 1e-6);
        assert!((clamp_overlay_box_opacity(1.0, 1.0, 0.4) - 0.4).abs() < 1e-6);
        assert!((clamp_overlay_box_opacity(0.5, 0.5, 1.0) - 1.0).abs() < 1e-6);
        assert!((clamp_overlay_box_opacity(0.9, 0.9, f32::NAN) - 0.6).abs() < 1e-6);
    }
}
