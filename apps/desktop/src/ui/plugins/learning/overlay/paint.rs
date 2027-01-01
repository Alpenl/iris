//! Paint the validated v2 layer inside the stage mask. There are no guest
//! callbacks, focus targets, hit handlers or per-frame plugin invocations.
use crate::ui::kit::{Appearance, ThemeTokens};
use gpui::{
    App, Bounds, ContentMask, PathBuilder, Pixels, Point, Rgba, TextRun, Window, fill, font, point,
    px, rgba, size,
};
use iris_plugin_host::runner::{Color, OverlayNode, TextAlign};

fn ink(color: &Color, opacity: f32, t: ThemeTokens) -> Rgba {
    let mut c = match color {
        Color::White => t.text,
        Color::Muted => t.text_muted,
        Color::Dim => t.text_dim,
        Color::Dark => t.bg,
        Color::Accent => t.accent,
        Color::Hex(hex) => {
            let Some(value) = hex
                .strip_prefix('#')
                .and_then(|s| u32::from_str_radix(s, 16).ok())
            else {
                return rgba(0);
            };
            rgba(if hex.len() == 7 {
                value << 8 | 255
            } else {
                value
            })
        }
    };
    c.a *= opacity;
    c
}

#[derive(Clone, Copy)]
struct Viewport(Bounds<Pixels>);

impl Viewport {
    fn at(self, x: f32, y: f32) -> Point<Pixels> {
        point(
            self.0.left() + self.0.size.width * x,
            self.0.top() + self.0.size.height * y,
        )
    }

    fn rect(self, x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(
            self.at(x, y),
            size(self.0.size.width * w, self.0.size.height * h),
        )
    }

    fn circle(self, x: f32, y: f32, r: f32) -> Bounds<Pixels> {
        let radius = self.0.size.width.min(self.0.size.height) * r;
        Bounds::new(
            self.at(x, y) - point(radius, radius),
            size(radius * 2., radius * 2.),
        )
    }

    fn grid(self, cols: u8, rows: u8) -> impl Iterator<Item = Bounds<Pixels>> {
        let verticals = (1..cols).map(move |i| {
            let origin = self.at(f32::from(i) / f32::from(cols), 0.);
            Bounds::new(origin, size(px(1.), self.0.size.height))
        });
        let horizontals = (1..rows).map(move |i| {
            let origin = self.at(0., f32::from(i) / f32::from(rows));
            Bounds::new(origin, size(self.0.size.width, px(1.)))
        });
        verticals.chain(horizontals)
    }
}

fn path(
    window: &mut Window,
    points: &[Point<Pixels>],
    closed: bool,
    width: f32,
    color: Rgba,
    background: Option<Rgba>,
) {
    if points.len() < 2 {
        return;
    }
    let mut paint = |mut builder: PathBuilder, color| {
        builder.move_to(points[0]);
        for &p in &points[1..] {
            builder.line_to(p);
        }
        if closed {
            builder.close();
        }
        if let Ok(path) = builder.build() {
            window.paint_path(path, color);
        }
    };
    if closed
        && points.len() >= 3
        && let Some(color) = background
    {
        paint(PathBuilder::fill(), color);
    }
    paint(PathBuilder::stroke(px(width)), color);
}

pub(super) fn draw(
    nodes: &[OverlayNode],
    appearance: Appearance,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
        return;
    }
    let viewport = Viewport(bounds);
    let t = appearance.tokens();
    let optional = |c: &Option<Color>, a| c.as_ref().map_or(rgba(0), |c| ink(c, a, t));
    for node in nodes {
        match node {
            OverlayNode::Grid {
                cols,
                rows,
                color,
                opacity,
            } => {
                let color = ink(color, *opacity, t);
                for bar in viewport.grid(*cols, *rows) {
                    window.paint_quad(fill(bar, color));
                }
            }
            OverlayNode::Crosshair {
                x,
                y,
                size: arm,
                color,
                opacity,
            } => {
                let color = ink(color, *opacity, t);
                let horizontal = viewport.at(x - arm * 0.5, *y);
                let vertical = viewport.at(*x, y - arm * 0.5);
                window.paint_quad(fill(
                    Bounds::new(horizontal, size(bounds.size.width * *arm, px(1.))),
                    color,
                ));
                window.paint_quad(fill(
                    Bounds::new(vertical, size(px(1.), bounds.size.height * *arm)),
                    color,
                ));
            }
            OverlayNode::Box {
                x,
                y,
                w,
                h,
                fill: bg,
                border,
                border_width,
                radius,
                opacity,
            } => {
                let rect = viewport.rect(*x, *y, *w, *h);
                window.paint_quad(
                    fill(rect, optional(bg, *opacity))
                        .corner_radii(px(*radius))
                        .border_color(optional(border, *opacity))
                        .border_widths(px(if border.is_some() { *border_width } else { 0. })),
                );
            }
            OverlayNode::Circle {
                x,
                y,
                r,
                fill: bg,
                border,
                border_width,
                opacity,
            } => {
                let rect = viewport.circle(*x, *y, *r);
                window.paint_quad(
                    fill(rect, optional(bg, *opacity))
                        .corner_radii(rect.size.width * 0.5)
                        .border_color(optional(border, *opacity))
                        .border_widths(px(if border.is_some() { *border_width } else { 0. })),
                );
            }
            OverlayNode::Line {
                x1,
                y1,
                x2,
                y2,
                color,
                width,
                opacity,
            } => {
                let points = [viewport.at(*x1, *y1), viewport.at(*x2, *y2)];
                path(
                    window,
                    &points,
                    false,
                    *width,
                    ink(color, *opacity, t),
                    None,
                );
            }
            OverlayNode::Polyline {
                points,
                closed,
                width,
                color,
                opacity,
                fill: bg,
            } => {
                let points: Vec<_> = points.iter().map(|&(x, y)| viewport.at(x, y)).collect();
                path(
                    window,
                    &points,
                    *closed,
                    *width,
                    ink(color, *opacity, t),
                    bg.as_ref().map(|c| ink(c, *opacity, t)),
                );
            }
            OverlayNode::Bars {
                x,
                y,
                w,
                h,
                values,
                color,
                opacity,
                gap,
                radius,
                bg,
            } => {
                if values.is_empty() {
                    continue;
                }
                let rect = viewport.rect(*x, *y, *w, *h);
                let radius = px(radius.unwrap_or(0.));
                if let Some(bg) = bg {
                    window.paint_quad(fill(rect, ink(bg, *opacity, t)).corner_radii(radius));
                }
                let gap = px(gap.unwrap_or(1.)).min(rect.size.width / values.len() as f32);
                let stride = (rect.size.width + gap) / values.len() as f32;
                let color = ink(color, *opacity, t);
                for (idx, value) in values.iter().enumerate() {
                    let height = rect.size.height * *value;
                    let origin = point(rect.left() + stride * idx as f32, rect.bottom() - height);
                    window.paint_quad(
                        fill(Bounds::new(origin, size(stride - gap, height)), color)
                            .corner_radii(radius),
                    );
                }
            }
            OverlayNode::Text {
                x,
                y,
                text,
                size: font_size,
                color,
                bg,
                mono,
                align,
                opacity,
                bold,
                border,
                bg_radius,
                padding,
                max_width,
            } => {
                let family = if *mono {
                    appearance.mono_font_name()
                } else {
                    appearance.ui_font_name()
                };
                let face = font(family.to_owned());
                let run = TextRun {
                    len: text.len(),
                    font: if *bold { face.bold() } else { face },
                    color: ink(color, *opacity, t).into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(
                    text.clone().into(),
                    px(*font_size),
                    &[run],
                    None,
                );
                let decorated = bg.is_some() || border.is_some();
                let dx = px(padding.unwrap_or(if decorated { 6. } else { 0. }));
                let dy = px(padding.unwrap_or(if decorated { 2. } else { 0. }));
                let width = max_width
                    .map_or(bounds.size.width, |w| {
                        if w <= 1. {
                            bounds.size.width * w
                        } else {
                            px(w)
                        }
                    })
                    .min(line.width + dx * 2.);
                let left = match align {
                    TextAlign::Left => px(0.),
                    TextAlign::Center => width * 0.5,
                    TextAlign::Right => width,
                };
                let origin = viewport.at(*x, *y) - point(left, px(0.));
                let height = px(font_size * 1.25);
                let rect = Bounds::new(origin, size(width, height + dy * 2.));
                if decorated {
                    window.paint_quad(
                        fill(rect, optional(bg, *opacity))
                            .corner_radii(bg_radius.map_or(t.r_md, px))
                            .border_color(optional(border, *opacity))
                            .border_widths(px(if border.is_some() { 1. } else { 0. })),
                    );
                }
                window.with_content_mask(Some(ContentMask { bounds: rect }), |window| {
                    let _ = line.paint(
                        origin + point(dx, dy),
                        height,
                        gpui::TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                });
            }
            // The host rejects interactive nodes before handing a layer to the UI.
            OverlayNode::Button { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_geometry_uses_the_stage_origin_and_tracks_resizing() {
        let v = Viewport(Bounds::new(
            point(px(7.), px(11.)),
            size(px(900.), px(600.)),
        ));
        let thirds: Vec<_> = v.grid(3, 3).collect();
        assert_eq!(thirds.len(), 4);
        assert_eq!(thirds[0].origin, point(px(307.), px(11.)));
        assert_eq!(thirds[1].origin, point(px(607.), px(11.)));
        assert_eq!(thirds[2].origin, point(px(7.), px(211.)));
        assert_eq!(thirds[3].origin, point(px(7.), px(411.)));
        assert_eq!(v.circle(0.5, 0.5, 0.1).size, size(px(120.), px(120.)));
        let portrait = Viewport(Bounds::new(point(px(4.), px(8.)), size(px(300.), px(600.))));
        assert_eq!(portrait.circle(0.5, 0.5, 0.1).size, size(px(60.), px(60.)));
        assert_eq!(portrait.grid(3, 3).next().unwrap().origin.x, px(104.));
    }

    #[test]
    fn overlay_uses_the_stage_accent_and_multiplies_author_alpha_once() {
        let t = Appearance::new(None).tokens();
        assert_eq!(ink(&Color::Accent, 1., t), t.accent);
        let color = ink(&Color::Hex("#10203080".into()), 0.5, t);
        assert_eq!(color, rgba(0x10203040));
        assert_eq!(ink(&Color::Hex("#102030".into()), 1., t), rgba(0x102030ff));
    }
}
