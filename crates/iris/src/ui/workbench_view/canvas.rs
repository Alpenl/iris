//! Vector `Canvas`, `Range` (`Arc` & `Bar`), `Button` (`Circle` & `Rect`), `SvgDecor`
//! (host-clock rotated via `window.paint_svg`), `Line`, and decorative `Region` (`DecorNode`)
//! renderer with GPUI 0.3.0 AccessKit semantics and shared `CanvasTransform` hit-testing.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AccessibleAction, AnyElement, Bounds, Entity, InteractiveElement, IntoElement, KeyDownEvent,
    LineCap, LineJoin, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement,
    PathBuilder, PathStyle, Pixels, Point, Rgba, Role, SharedString, StatefulInteractiveElement,
    StrokeOptions, Styled, TransformationMatrix, Window, canvas, div, point,
    prelude::FluentBuilder, px, radians, relative, rgba, svg,
};
use iris_api::v2::Id;
use iris_api::{
    ArcSpec, ButtonShape, Color, DecorClock, DecorNode, RangeShape, TextFormat, TextSpec,
    ViewAction, ViewNode,
};
use iris_app::{ButtonReleaseOutcome, format_workbench_numeric_binding};

use super::super::WindowShell;
use super::super::plugin_ui::overlay::{
    paint_circle_path, paint_polyline_path, paint_segment_path,
};
use super::super::views::model_listener;
use super::{
    DEFAULT_RANGE_FILL, DEFAULT_RANGE_TRACK, WorkbenchRenderCtx, compute_button_meaning,
    resolve_button_icon_uri, resolve_decor_color, resolve_decor_svg_uri, resolve_localized_text,
    resolve_view_color,
};
use crate::theme::ThemeTokens;

/// Aspect-fit centered transform shared by vector painting and inverse-transform pointer hit-testing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CanvasTransform {
    pub(super) origin_x: f32,
    pub(super) origin_y: f32,
    pub(super) scale: f32,
    pub(super) logical_size: [f32; 2],
}

impl CanvasTransform {
    pub(super) fn fit(bounds: Bounds<Pixels>, logical_size: [f32; 2]) -> Self {
        let origin_x = finite_or(f32::from(bounds.origin.x), 0.0);
        let origin_y = finite_or(f32::from(bounds.origin.y), 0.0);
        let bw = finite_or(f32::from(bounds.size.width), 0.0).max(0.0);
        let bh = finite_or(f32::from(bounds.size.height), 0.0).max(0.0);
        let lw = finite_or(logical_size[0], 1.0).max(1.0);
        let lh = finite_or(logical_size[1], 1.0).max(1.0);
        let scale = finite_or((bw / lw).min(bh / lh), 0.0).max(0.0);
        let fitted_w = lw * scale;
        let fitted_h = lh * scale;
        Self {
            origin_x: origin_x + (bw - fitted_w) * 0.5,
            origin_y: origin_y + (bh - fitted_h) * 0.5,
            scale,
            logical_size: [lw, lh],
        }
    }

    pub(super) fn to_screen(self, logical: [f32; 2]) -> Point<Pixels> {
        point(
            px(self.origin_x + logical[0] * self.scale),
            px(self.origin_y + logical[1] * self.scale),
        )
    }

    pub(super) fn to_logical(self, screen: Point<Pixels>) -> Option<[f32; 2]> {
        let screen_x = f32::from(screen.x);
        let screen_y = f32::from(screen.y);
        if !self.scale.is_finite()
            || self.scale <= 1e-6
            || !self.origin_x.is_finite()
            || !self.origin_y.is_finite()
            || !screen_x.is_finite()
            || !screen_y.is_finite()
        {
            return None;
        }
        Some([
            (screen_x - self.origin_x) / self.scale,
            (screen_y - self.origin_y) / self.scale,
        ])
    }
}

#[inline]
fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// Pre-extracted paint commands for a single `ViewNode::Canvas` frame.
#[derive(Clone)]
enum CanvasPaintOp {
    SvgDecor {
        uri: SharedString,
        bytes: Vec<u8>,
        center: [f32; 2],
        size: [f32; 2],
        tint: Rgba,
        angle_deg: f32,
        animate_next_frame: bool,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        width: f32,
        color: Rgba,
    },
    Arc {
        center: [f32; 2],
        radius: f32,
        start_deg: f32,
        sweep_deg: f32,
        width: f32,
        color: Rgba,
        round_cap: bool,
    },
    Circle {
        center: [f32; 2],
        radius: f32,
        fill: Option<Rgba>,
        stroke: Option<(Rgba, f32)>,
    },
    Polyline {
        points: Vec<[f32; 2]>,
        width: f32,
        color: Rgba,
        closed: bool,
    },
    BarRange {
        origin: [f32; 2],
        width: f32,
        height: f32,
        radius: f32,
        ratio: f64,
        track: Rgba,
        fill: Rgba,
    },
}

/// Declarative geometry & content inputs for [`render_canvas`].
pub(super) struct CanvasSpec<'a> {
    pub(super) node_id: Option<&'a str>,
    pub(super) logical_size: [f32; 2],
    pub(super) background: Option<&'a Color>,
    pub(super) children: &'a [ViewNode],
    pub(super) allocated_w: f32,
    pub(super) allocated_h: f32,
}

struct CanvasPlaybackFrame {
    display_secs: f64,
    display_ratio: f64,
    duration_secs: f64,
    seekable: bool,
    is_actively_playing: bool,
    effective_playback_secs: f64,
}

/// Shared collection context threaded through recursive canvas child traversal,
/// holding read-only frame metadata alongside output accumulators.
struct CanvasCollectCtx<'a> {
    model: &'a Entity<WindowShell>,
    shell: &'a WindowShell,
    rctx: &'a WorkbenchRenderCtx,
    shared_transform: &'a Rc<Cell<Option<CanvasTransform>>>,
    canvas_size: [f32; 2],
    playback: CanvasPlaybackFrame,
    next_child_id: usize,
    paint_ops: Vec<CanvasPaintOp>,
    overlay_elements: Vec<AnyElement>,
    arc_ranges: Vec<(String, ArcSpec)>,
}

/// Renders a `ViewNode::Canvas` using a shared aspect-fit `CanvasTransform` for both vector
/// painting (`SvgDecor`, `Line`, `Region`, `Range` arcs/bars) and interactive AccessKit overlays.
pub(super) fn render_canvas(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    spec: &CanvasSpec<'_>,
    cx: &gpui::App,
) -> AnyElement {
    let t = rctx.tokens;
    let shell = model.read(cx);
    let view = shell.playback_view();
    let st = view.state();
    let now = Instant::now();

    let loaded = view.is_loaded();
    let seekable = loaded && !st.is_live && st.duration.is_finite() && st.duration > 0.0;
    let is_actively_playing = loaded && !st.paused && !st.ended && !st.buffering;
    let effective_playback_secs =
        shell
            .workbench_ui
            .sample_effective_playback_secs(is_actively_playing, st.speed, now);
    let (display_secs, display_ratio) = super::resolve_displayed_playback(shell, now);

    let lw = spec.logical_size[0].max(1.0);
    let lh = spec.logical_size[1].max(1.0);
    let fit_scale = (spec.allocated_w / lw)
        .min(spec.allocated_h / lh)
        .clamp(0.25, 2.0);
    let display_w = (lw * fit_scale).max(1.0);
    let display_h = (lh * fit_scale).max(1.0);

    let shared_transform: Rc<Cell<Option<CanvasTransform>>> = Rc::new(Cell::new(None));
    let mut collect = CanvasCollectCtx {
        model,
        shell,
        rctx,
        shared_transform: &shared_transform,
        canvas_size: spec.logical_size,
        playback: CanvasPlaybackFrame {
            display_secs,
            display_ratio,
            duration_secs: st.duration,
            seekable,
            is_actively_playing,
            effective_playback_secs,
        },
        next_child_id: 0,
        paint_ops: Vec::new(),
        overlay_elements: Vec::new(),
        arc_ranges: Vec::new(),
    };

    for child in spec.children {
        collect_canvas_child(&mut collect, child);
    }

    let paint_ops = collect.paint_ops;
    let overlay_elements = collect.overlay_elements;
    let arc_ranges = collect.arc_ranges;

    let tx_prepaint = shared_transform;
    let bg_color = spec
        .background
        .map(|c| resolve_view_color(Some(c), t.window_bg, t));
    let model_weak = model.downgrade();
    let wb_id = rctx.workbench_instance_id;

    #[cfg(any(debug_assertions, feature = "devtools"))]
    let probe = arc_ranges
        .last()
        .map(|(_, arc)| (shell.workbench_ui.arc_geometry.clone(), *arc));
    let vector_canvas = canvas(
        move |bounds, _, _| {
            let tx = CanvasTransform::fit(bounds, [lw, lh]);
            #[cfg(any(debug_assertions, feature = "devtools"))]
            if let Some((output, arc)) = &probe {
                let center = tx.to_screen(arc.center);
                output.set(Some([
                    center.x.into(),
                    center.y.into(),
                    arc.radius * tx.scale,
                    arc.start_deg,
                    arc.sweep_deg,
                ]));
            }
            tx_prepaint.set(Some(tx));
            tx
        },
        move |bounds, tx, window, cx| {
            let visible = bounds.size.width > px(0.) && bounds.size.height > px(0.);
            let mut needs_anim_frame = false;

            for op in &paint_ops {
                match op {
                    CanvasPaintOp::SvgDecor {
                        uri,
                        bytes,
                        center,
                        size,
                        tint,
                        angle_deg,
                        animate_next_frame,
                    } => {
                        if !visible {
                            continue;
                        }
                        let w = size[0] * tx.scale;
                        let h = size[1] * tx.scale;
                        if w <= 0.5 || h <= 0.5 {
                            continue;
                        }
                        let c = tx.to_screen(*center);
                        let svg_bounds = Bounds::new(
                            point(c.x - px(w * 0.5), c.y - px(h * 0.5)),
                            gpui::size(px(w), px(h)),
                        );
                        let sf = window.scale_factor();
                        let matrix = if angle_deg.abs() > 1e-4 {
                            let rot_center = svg_bounds.center();
                            TransformationMatrix::unit()
                                .translate(rot_center.scale(sf))
                                .rotate(radians(angle_deg.to_radians()))
                                .translate(rot_center.scale(-sf))
                        } else {
                            TransformationMatrix::unit()
                        };
                        let _ = window.paint_svg(
                            svg_bounds,
                            uri.clone(),
                            Some(bytes.as_slice()),
                            matrix,
                            (*tint).into(),
                            cx,
                        );
                        if *animate_next_frame {
                            needs_anim_frame = true;
                        }
                    }
                    CanvasPaintOp::Line {
                        x1,
                        y1,
                        x2,
                        y2,
                        width,
                        color,
                    } => {
                        paint_segment_path(
                            window,
                            tx.to_screen([*x1, *y1]),
                            tx.to_screen([*x2, *y2]),
                            (*width * tx.scale).max(0.75),
                            *color,
                            LineCap::Butt,
                        );
                    }
                    CanvasPaintOp::Arc {
                        center,
                        radius,
                        start_deg,
                        sweep_deg,
                        width,
                        color,
                        round_cap,
                    } => {
                        paint_arc(
                            window,
                            ArcPaintSpec {
                                center: tx.to_screen(*center),
                                radius: *radius * tx.scale,
                                start_deg: *start_deg,
                                sweep_deg: *sweep_deg,
                                stroke_width: (*width * tx.scale).max(1.0),
                                color: *color,
                                round_cap: *round_cap,
                            },
                        );
                    }
                    CanvasPaintOp::Circle {
                        center,
                        radius,
                        fill,
                        stroke,
                    } => {
                        paint_circle_path(
                            window,
                            tx.to_screen(*center),
                            *radius * tx.scale,
                            *fill,
                            stroke.map(|(c, w)| (c, (w * tx.scale).max(0.75))),
                        );
                    }
                    CanvasPaintOp::Polyline {
                        points,
                        width,
                        color,
                        closed,
                    } => {
                        let screen_pts: Vec<Point<Pixels>> =
                            points.iter().map(|p| tx.to_screen(*p)).collect();
                        paint_polyline_path(
                            window,
                            &screen_pts,
                            None,
                            Some((*color, (*width * tx.scale).max(0.75), LineCap::Round)),
                            *closed,
                        );
                    }
                    CanvasPaintOp::BarRange {
                        origin,
                        width,
                        height,
                        radius,
                        ratio,
                        track,
                        fill,
                    } => {
                        let mid_y = origin[1] + *height * 0.5;
                        let p0 = tx.to_screen([origin[0], mid_y]);
                        let p1 = tx.to_screen([origin[0] + *width, mid_y]);
                        let stroke_h = (*height * tx.scale).max(2.0);
                        let cap = if *radius > 0.0 {
                            LineCap::Round
                        } else {
                            LineCap::Butt
                        };
                        paint_segment_path(window, p0, p1, stroke_h, *track, cap);
                        if *ratio > 0.001 {
                            let fill_end =
                                tx.to_screen([origin[0] + *width * (*ratio as f32), mid_y]);
                            paint_segment_path(window, p0, fill_end, stroke_h, *fill, cap);
                        }
                    }
                }
            }

            // Request next frame ONLY while playing & visible (0 frames when paused or hidden!).
            if visible && needs_anim_frame {
                window.request_animation_frame();
            }

            // Capture pointer move & mouse up globally while dragging a canvas Arc Range so
            // dragging outside the dial band never drops the gesture or emits extra seeks.
            for (range_id, _) in arc_ranges {
                let weak_move = model_weak.clone();
                let id_move = range_id.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if !phase.capture() {
                        return;
                    }
                    let _ = weak_move.update(cx, |shell, cx| {
                        let dragging_this = shell
                            .app
                            .active_custom_workbench()
                            .filter(|wb| wb.workbench_instance_id == wb_id)
                            .and_then(|wb| wb.range.dragging())
                            .is_some_and(|d| d.is_arc() && d.target_id == id_move);
                        if !dragging_this {
                            return;
                        }
                        if ev.pressed_button == Some(MouseButton::Left) {
                            if let Some(logical_pt) = tx.to_logical(ev.position)
                                && let Some(wb) = shell.app.active_custom_workbench_mut()
                            {
                                // Preview ONLY — ZERO seeks emitted during move!
                                let _ = wb.range.move_arc_pointer(logical_pt);
                                shell.notify_ui(cx);
                            }
                        } else {
                            shell.cancel_workbench_interactions(
                                iris_app::DialCancelReason::FocusLost,
                                cx,
                            );
                        }
                    });
                });

                let weak_up = model_weak.clone();
                let id_up = range_id;
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                    if !phase.capture() || ev.button != MouseButton::Left {
                        return;
                    }
                    let _ = weak_up.update(cx, |shell, cx| {
                        shell.release_workbench_dial(wb_id, &id_up, tx.to_logical(ev.position), cx);
                    });
                });
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full();

    let elem_id = SharedString::from(format!(
        "wb-canvas-{}-{}",
        wb_id.0,
        spec.node_id.unwrap_or("root")
    ));

    div()
        .id(elem_id)
        .relative()
        .flex_none()
        .w(px(display_w))
        .h(px(display_h))
        .when_some(bg_color, |d, bg| d.bg(bg))
        .child(vector_canvas)
        .children(overlay_elements)
        .into_any_element()
}

fn alloc_canvas_child_id(next_child_id: &mut usize) -> usize {
    let id = *next_child_id;
    *next_child_id = id.saturating_add(1);
    id
}

fn collect_canvas_child(ctx: &mut CanvasCollectCtx<'_>, node: &ViewNode) {
    let idx = alloc_canvas_child_id(&mut ctx.next_child_id);
    let t = ctx.rctx.tokens;
    let [lw, lh] = ctx.canvas_size;

    match node {
        ViewNode::SvgDecor {
            asset,
            center,
            size,
            tint,
            rotate_clock,
            ..
        } => {
            if let Some(svg_str) = ctx.rctx.bundle.decor_svgs.get(asset)
                && let Some(uri) = resolve_decor_svg_uri(ctx.shell, ctx.rctx, asset)
            {
                let clock = rotate_clock.as_ref().unwrap_or(&DecorClock::Static);
                let angle_deg = clock.angle_deg(
                    ctx.playback.effective_playback_secs,
                    ctx.playback.display_ratio,
                );
                let animate_next_frame = ctx.playback.is_actively_playing
                    && matches!(clock, DecorClock::EffectivePlaybackTime { .. });
                let sz = size.unwrap_or([lw * 0.5, lh * 0.5]);
                let ctr = center.unwrap_or([lw * 0.5, lh * 0.5]);
                let color = resolve_view_color(tint.as_ref(), t.accent, t);
                ctx.paint_ops.push(CanvasPaintOp::SvgDecor {
                    uri,
                    bytes: svg_str.as_bytes().to_vec(),
                    center: ctr,
                    size: sz,
                    tint: color,
                    angle_deg,
                    animate_next_frame,
                });
            }
        }
        ViewNode::Line {
            x1,
            y1,
            x2,
            y2,
            width,
            color,
        } => {
            ctx.paint_ops.push(CanvasPaintOp::Line {
                x1: *x1,
                y1: *y1,
                x2: *x2,
                y2: *y2,
                width: *width,
                color: resolve_view_color(Some(color), t.line_strong, t),
            });
        }
        ViewNode::Region { id, fallback } => {
            // Strictly decorative: non-focusable, non-interactive!
            let live_nodes = ctx
                .shell
                .app
                .workbench_region_nodes(&ctx.rctx.plugin_id, id);
            if !live_nodes.is_empty() {
                for decor in live_nodes {
                    push_decor_node_paint_op(decor, t, &mut ctx.paint_ops);
                }
            } else {
                for fb in fallback {
                    collect_canvas_child(ctx, fb);
                }
            }
        }
        ViewNode::Range {
            id,
            step,
            shape,
            hit_width,
            track,
            fill,
            label,
            ..
        } => {
            let track_color = resolve_view_color(track.as_ref(), rgba(DEFAULT_RANGE_TRACK), t);
            let fill_color = resolve_view_color(fill.as_ref(), rgba(DEFAULT_RANGE_FILL), t);
            let aria_label = label
                .as_ref()
                .map(|spec| resolve_localized_text(ctx.shell, ctx.rctx, spec, None, None))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    ctx.shell
                        .ui_locale()
                        .pick("播放进度", "Playback Position")
                        .to_owned()
                });
            let range_ctx = RangeOverlayCtx {
                wb_id: ctx.rctx.workbench_instance_id,
                media: ctx.shell.plugins().generation().media,
                node_id: id,
                step: *step,
                display_secs: ctx.playback.display_secs,
                duration_secs: ctx.playback.duration_secs,
                aria_label,
                focus_color: t.accent,
                canvas_size: ctx.canvas_size,
            };

            match shape {
                RangeShape::Arc {
                    center,
                    radius,
                    start_deg,
                    sweep_deg,
                    width,
                } => {
                    let arc = ArcSpec {
                        center: *center,
                        radius: *radius,
                        start_deg: *start_deg,
                        sweep_deg: *sweep_deg,
                        width: *width,
                    };
                    let eff_hit = hit_width.unwrap_or(*width * 3.0).max(*width);
                    ctx.arc_ranges.push((id.clone(), arc));

                    // Track arc + active/preview progress sweep + thumb dot
                    ctx.paint_ops.push(CanvasPaintOp::Arc {
                        center: *center,
                        radius: *radius,
                        start_deg: *start_deg,
                        sweep_deg: *sweep_deg,
                        width: *width,
                        color: track_color,
                        round_cap: true,
                    });
                    if ctx.playback.display_ratio > 0.001 {
                        let active_sweep = *sweep_deg * (ctx.playback.display_ratio as f32);
                        ctx.paint_ops.push(CanvasPaintOp::Arc {
                            center: *center,
                            radius: *radius,
                            start_deg: *start_deg,
                            sweep_deg: active_sweep,
                            width: *width,
                            color: fill_color,
                            round_cap: true,
                        });
                    }
                    if ctx.playback.seekable {
                        let tip_deg = arc.ratio_to_deg(ctx.playback.display_ratio).to_radians();
                        let tip = [
                            center[0] + radius * tip_deg.cos(),
                            center[1] + radius * tip_deg.sin(),
                        ];
                        ctx.paint_ops.push(CanvasPaintOp::Circle {
                            center: tip,
                            radius: (*width * 0.9).max(4.0),
                            fill: Some(fill_color),
                            stroke: None,
                        });
                    }

                    ctx.overlay_elements.push(render_canvas_arc_range_overlay(
                        ctx.model,
                        ctx.shared_transform.clone(),
                        range_ctx,
                        arc,
                        eff_hit,
                    ));
                }
                RangeShape::Bar {
                    width,
                    height,
                    radius,
                } => {
                    let origin = [(lw - *width) * 0.5, (lh - *height) * 0.5];
                    ctx.paint_ops.push(CanvasPaintOp::BarRange {
                        origin,
                        width: *width,
                        height: *height,
                        radius: radius.unwrap_or(*height * 0.5),
                        ratio: ctx.playback.display_ratio,
                        track: track_color,
                        fill: fill_color,
                    });
                    ctx.overlay_elements.push(render_canvas_bar_range_overlay(
                        ctx.model,
                        range_ctx,
                        origin,
                        [*width, *height],
                    ));
                }
            }
        }
        ViewNode::Button {
            id,
            action,
            target,
            label,
            shape,
            fill,
            foreground,
            icon,
            ..
        } => {
            ctx.overlay_elements.push(render_canvas_button(
                ctx,
                &CanvasButtonSpec {
                    node_id: id,
                    action: *action,
                    target: target.as_deref(),
                    label: label.as_ref(),
                    shape: shape.as_ref(),
                    fill: fill.as_ref(),
                    foreground: foreground.as_ref(),
                    icon: icon.as_deref(),
                },
            ));
        }
        ViewNode::Text {
            id,
            bind,
            value,
            message_key,
            format,
            center,
            foreground,
            font_size,
        } => {
            let spec = TextSpec {
                bind: *bind,
                value: value.clone(),
                message_key: message_key.clone(),
            };
            let text = resolve_localized_text(ctx.shell, ctx.rctx, &spec, None, *format);
            let fg = resolve_view_color(foreground.as_ref(), t.text, t);
            let sz = font_size.unwrap_or(13.0);
            let [cx_l, cy_l] = center.unwrap_or([lw * 0.5, lh * 0.5]);
            let left_rel = ((cx_l - lw * 0.4) / lw).clamp(0.0, 0.9);
            let top_rel = ((cy_l - sz * 0.7) / lh).clamp(0.0, 0.95);
            ctx.overlay_elements.push(
                div()
                    .id(SharedString::from(format!(
                        "wb-canvas-text-{}-{}-{idx}",
                        ctx.rctx.workbench_instance_id.0,
                        id.as_deref().unwrap_or("t")
                    )))
                    .absolute()
                    .left(relative(left_rel))
                    .top(relative(top_rel))
                    .w(relative(0.8))
                    .flex()
                    .justify_center()
                    .text_size(px(sz))
                    .text_color(fg)
                    .child(text)
                    .into_any_element(),
            );
        }
        _ => {}
    }
}

fn push_decor_node_paint_op(decor: &DecorNode, t: ThemeTokens, out: &mut Vec<CanvasPaintOp>) {
    match decor {
        DecorNode::Line {
            x1,
            y1,
            x2,
            y2,
            width,
            color,
            opacity,
        } => out.push(CanvasPaintOp::Line {
            x1: *x1,
            y1: *y1,
            x2: *x2,
            y2: *y2,
            width: *width,
            color: resolve_decor_color(color, *opacity, t),
        }),
        DecorNode::Arc {
            center,
            radius,
            start_deg,
            sweep_deg,
            width,
            color,
            opacity,
        } => out.push(CanvasPaintOp::Arc {
            center: *center,
            radius: *radius,
            start_deg: *start_deg,
            sweep_deg: *sweep_deg,
            width: *width,
            color: resolve_decor_color(color, *opacity, t),
            round_cap: true,
        }),
        DecorNode::Circle {
            center,
            radius,
            fill,
            stroke,
            width,
            opacity,
        } => out.push(CanvasPaintOp::Circle {
            center: *center,
            radius: *radius,
            fill: fill.as_ref().map(|c| resolve_decor_color(c, *opacity, t)),
            stroke: stroke
                .as_ref()
                .map(|c| (resolve_decor_color(c, *opacity, t), *width)),
        }),
        DecorNode::Polyline {
            points,
            width,
            color,
            closed,
            opacity,
        } => out.push(CanvasPaintOp::Polyline {
            points: points.clone(),
            width: *width,
            color: resolve_decor_color(color, *opacity, t),
            closed: *closed,
        }),
    }
}

// GPUI hashes the element path into the AccessKit node id. Reusing it after
// a media change would route an old native slider to the new seek handler.
fn range_element_id(wb_id: Id, media: Id, node_id: &str) -> SharedString {
    format!("wb-range-{}-{}-{node_id}", wb_id.0, media.0).into()
}

/// AccessKit's Windows RangeValue provider sends absolute seconds. macOS
/// sliders and the keyboard use relative actions. Both must recheck the
/// currently displayed page and media before touching playback.
fn range_input(
    mut element: gpui::Stateful<gpui::Div>,
    model: &Entity<WindowShell>,
    wb_id: Id,
    media: Id,
    node_id: &str,
    step: f64,
) -> gpui::Stateful<gpui::Div> {
    use iris_app::DialAdjustment::{By, To};
    for action in [
        AccessibleAction::Increment,
        AccessibleAction::Decrement,
        AccessibleAction::SetValue,
    ] {
        let weak = model.downgrade();
        let id = node_id.to_owned();
        element = element.on_a11y_action(action, move |data, _, cx| {
            let adjustment = match (action, data) {
                (AccessibleAction::Increment, _) => By(step),
                (AccessibleAction::Decrement, _) => By(-step),
                (AccessibleAction::SetValue, Some(accesskit::ActionData::NumericValue(value))) => {
                    To(*value)
                }
                _ => return,
            };
            let _ = weak.update(cx, |shell, cx| {
                shell.adjust_workbench_range(wb_id, media, &id, adjustment, cx);
            });
        });
    }
    let id = node_id.to_owned();
    element.on_key_down(model_listener(
        model,
        move |shell, ev: &KeyDownEvent, _, cx| {
            let mods = ev.keystroke.modifiers;
            if mods.alt || mods.control || mods.platform || shell.has_active_modal() {
                return;
            }
            let delta = match ev.keystroke.key.as_str() {
                "left" | "down" => -step,
                "right" | "up" => step,
                _ => return,
            };
            shell.adjust_workbench_range(wb_id, media, &id, By(delta), cx);
            cx.stop_propagation();
        },
    ))
}

struct RangeOverlayCtx<'a> {
    wb_id: Id,
    media: Id,
    node_id: &'a str,
    step: f64,
    display_secs: f64,
    duration_secs: f64,
    aria_label: String,
    focus_color: Rgba,
    canvas_size: [f32; 2],
}

/// Interactive + GPUI 0.3.0 AccessKit overlay for `ViewNode::Range` (`RangeShape::Arc`).
fn render_canvas_arc_range_overlay(
    model: &Entity<WindowShell>,
    shared_tx: Rc<Cell<Option<CanvasTransform>>>,
    range: RangeOverlayCtx<'_>,
    arc: ArcSpec,
    hit_width: f32,
) -> AnyElement {
    let [lw, lh] = range.canvas_size;
    let outer = arc.radius + hit_width * 0.5;
    let left_rel = ((arc.center[0] - outer) / lw).clamp(0.0, 1.0);
    let top_rel = ((arc.center[1] - outer) / lh).clamp(0.0, 1.0);
    let w_rel = ((outer * 2.0) / lw).min(1.0 - left_rel).max(0.01);
    let h_rel = ((outer * 2.0) / lh).min(1.0 - top_rel).max(0.01);

    let max_val = if range.duration_secs.is_finite() && range.duration_secs > 0.0 {
        range.duration_secs
    } else {
        0.0
    };
    let wb_id = range.wb_id;
    let media = range.media;
    let id_down = range.node_id.to_owned();

    div()
        .id(range_element_id(wb_id, media, range.node_id))
        .absolute()
        .left(relative(left_rel))
        .top(relative(top_rel))
        .w(relative(w_rel))
        .h(relative(h_rel))
        .focusable()
        .tab_stop(true)
        .key_context("WorkbenchRange")
        .focus_visible(|s| s.border_1().border_color(range.focus_color))
        .role(Role::Slider)
        .aria_label(range.aria_label)
        .aria_numeric_value(range.display_secs)
        .aria_min_numeric_value(0.0)
        .aria_max_numeric_value(max_val)
        .aria_numeric_value_step(range.step)
        .aria_value(format_workbench_numeric_binding(
            TextFormat::Time,
            range.display_secs,
        ))
        .map(|element| range_input(element, model, wb_id, media, range.node_id, range.step))
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, move |shell, ev: &MouseDownEvent, _, cx| {
                if !shell.accepts_range_input(wb_id, media, &id_down) {
                    return;
                }
                let Some(tx) = shared_tx.get() else {
                    return;
                };
                let Some(logical_pt) = tx.to_logical(ev.position) else {
                    return;
                };
                let (pos, duration, seekable, media_gen) = {
                    let view = shell.playback_view();
                    let st = view.state();
                    let seekable = view.is_loaded()
                        && !st.is_live
                        && st.duration.is_finite()
                        && st.duration > 0.0;
                    (
                        st.time_pos,
                        st.duration,
                        seekable,
                        shell.plugins().generation().media,
                    )
                };
                let started = shell
                    .app
                    .active_custom_workbench_mut()
                    .filter(|wb| wb.workbench_instance_id == wb_id)
                    .is_some_and(|wb| {
                        wb.range.press_arc(
                            &id_down, arc, hit_width, logical_pt, pos, duration, seekable,
                            media_gen,
                        )
                    });
                if started {
                    shell.notify_ui(cx);
                }
            }),
        )
        .into_any_element()
}

/// Interactive + GPUI 0.3.0 AccessKit overlay for `ViewNode::Range` (`RangeShape::Bar`).
fn render_canvas_bar_range_overlay(
    model: &Entity<WindowShell>,
    range: RangeOverlayCtx<'_>,
    origin: [f32; 2],
    size_px: [f32; 2],
) -> AnyElement {
    let [lw, lh] = range.canvas_size;
    let [width, height] = size_px;
    let hit_h = height.max(20.0);
    let left_rel = (origin[0] / lw).clamp(0.0, 1.0);
    let top_rel = ((origin[1] - (hit_h - height) * 0.5) / lh).clamp(0.0, 1.0);
    let w_rel = (width / lw).min(1.0 - left_rel).max(0.01);
    let h_rel = (hit_h / lh).min(1.0 - top_rel).max(0.01);

    let max_val = if range.duration_secs.is_finite() && range.duration_secs > 0.0 {
        range.duration_secs
    } else {
        0.0
    };
    let wb_id = range.wb_id;
    let media = range.media;
    let id_down = range.node_id.to_owned();
    let id_move = range.node_id.to_owned();
    let id_up = range.node_id.to_owned();

    let bar_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
    let b_probe = bar_bounds.clone();
    let b_down = bar_bounds.clone();
    let b_move = bar_bounds;
    let weak_bar_capture = model.downgrade();

    div()
        .id(range_element_id(wb_id, media, range.node_id))
        .absolute()
        .left(relative(left_rel))
        .top(relative(top_rel))
        .w(relative(w_rel))
        .h(relative(h_rel))
        .cursor_pointer()
        .focusable()
        .tab_stop(true)
        .key_context("WorkbenchRange")
        .focus_visible(|s| s.border_1().border_color(range.focus_color))
        .role(Role::Slider)
        .aria_label(range.aria_label)
        .aria_numeric_value(range.display_secs)
        .aria_min_numeric_value(0.0)
        .aria_max_numeric_value(max_val)
        .aria_numeric_value_step(range.step)
        .aria_value(format_workbench_numeric_binding(
            TextFormat::Time,
            range.display_secs,
        ))
        .child(
            canvas(
                move |bounds, _, _| {
                    b_probe.set(Some(bounds));
                    bounds
                },
                move |bounds, _, window, _| {
                    let weak_move = weak_bar_capture.clone();
                    let b_cap = b_move.clone();
                    let id_cap_move = id_move.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                        if !phase.capture() {
                            return;
                        }
                        let Some(bounds) = b_cap.get() else { return };
                        let bw = f32::from(bounds.size.width);
                        if bw <= 0.0 {
                            return;
                        }
                        let _ = weak_move.update(cx, |shell, cx| {
                            let matches_this =
                                shell.app.active_custom_workbench().is_some_and(|wb| {
                                    wb.range.is_dragging_bar()
                                        && wb.range.is_dragging_target(&id_cap_move)
                                });
                            if !matches_this {
                                return;
                            }
                            if ev.pressed_button == Some(MouseButton::Left) {
                                let ratio = f64::from(f32::from(ev.position.x - bounds.origin.x))
                                    / f64::from(bw);
                                if let Some(wb) = shell.app.active_custom_workbench_mut()
                                    && wb.range.update_bar_ratio(&id_cap_move, ratio).is_some()
                                {
                                    shell.notify_ui(cx);
                                }
                            } else {
                                shell.cancel_workbench_interactions(
                                    iris_app::DialCancelReason::FocusLost,
                                    cx,
                                );
                            }
                        });
                    });

                    let weak_up = weak_bar_capture.clone();
                    let id_cap_up = id_up.clone();
                    window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                        if !phase.capture() || ev.button != MouseButton::Left {
                            return;
                        }
                        let _ = weak_up.update(cx, |shell, cx| {
                            let matches_this =
                                shell.app.active_custom_workbench().is_some_and(|wb| {
                                    wb.range.is_dragging_bar()
                                        && wb.range.is_dragging_target(&id_cap_up)
                                });
                            if matches_this {
                                commit_bar_drag_release(
                                    shell,
                                    wb_id,
                                    &id_cap_up,
                                    bounds,
                                    ev.position.x,
                                    cx,
                                );
                            }
                        });
                    });
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
        .map(|element| range_input(element, model, wb_id, media, range.node_id, range.step))
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, move |shell, ev: &MouseDownEvent, _, cx| {
                if !shell.accepts_range_input(wb_id, media, &id_down) {
                    return;
                }
                let Some(bounds) = b_down.get() else { return };
                let bw = f32::from(bounds.size.width);
                if bw <= 0.0 {
                    return;
                }
                let (duration, seekable) = {
                    let view = shell.playback_view();
                    let st = view.state();
                    let seekable = view.is_loaded()
                        && !st.is_live
                        && st.duration.is_finite()
                        && st.duration > 0.0;
                    (st.duration, seekable)
                };
                if !seekable {
                    return;
                }
                let ratio = (f64::from(f32::from(ev.position.x - bounds.origin.x)) / f64::from(bw))
                    .clamp(0.0, 1.0);
                let media_gen = shell.plugins().generation().media;
                if let Some(wb) = shell.app.active_custom_workbench_mut()
                    && wb
                        .range
                        .press_bar(&id_down, ratio, duration, seekable, media_gen)
                {
                    shell.notify_ui(cx);
                }
            }),
        )
        .into_any_element()
}

/// Logical extent of a range laid out directly in a flow.
pub(super) fn flow_range_size(
    shape: &RangeShape,
    hit_width: Option<f32>,
    allocated_w: f32,
) -> [f32; 2] {
    match shape {
        RangeShape::Arc {
            center,
            radius,
            width,
            ..
        } => {
            let ext = (*radius + hit_width.unwrap_or(*width * 2.0)).max(24.0);
            [
                (center[0] + ext).max(ext * 2.0),
                (center[1] + ext).max(ext * 2.0),
            ]
        }
        RangeShape::Bar { width, height, .. } => {
            [width.min(allocated_w.max(80.0)), height.max(24.0)]
        }
    }
}

fn commit_bar_drag_release(
    shell: &mut WindowShell,
    wb_id: Id,
    target_id: &str,
    bounds: Bounds<Pixels>,
    release_x: Pixels,
    cx: &mut gpui::Context<WindowShell>,
) {
    let (duration, seekable, media_gen) = {
        let view = shell.playback_view();
        let st = view.state();
        let seekable =
            view.is_loaded() && !st.is_live && st.duration.is_finite() && st.duration > 0.0;
        (st.duration, seekable, shell.plugins().generation().media)
    };
    let release_ratio = (bounds.size.width > px(0.)).then(|| {
        f64::from(f32::from(release_x - bounds.origin.x)) / f64::from(f32::from(bounds.size.width))
    });
    let can_accept = release_ratio.is_some()
        && seekable
        && shell.accepts_range_input(wb_id, media_gen, target_id);
    let outcome = {
        let Some(wb) = shell.app.active_custom_workbench_mut() else {
            return;
        };
        if wb.workbench_instance_id != wb_id {
            return;
        }
        wb.range.release_bar(
            media_gen,
            target_id,
            release_ratio,
            can_accept,
            duration,
            Instant::now(),
        )
    };
    match outcome {
        iris_app::DialReleaseOutcome::SeekAbsolute(target_secs) => {
            shell.commit_workbench_seek(target_secs, cx);
        }
        iris_app::DialReleaseOutcome::Cancelled | iris_app::DialReleaseOutcome::Idle => {
            shell.notify_ui(cx);
        }
    }
}

struct CanvasButtonSpec<'a> {
    node_id: &'a str,
    action: ViewAction,
    target: Option<&'a str>,
    label: Option<&'a TextSpec>,
    shape: Option<&'a ButtonShape>,
    fill: Option<&'a Color>,
    foreground: Option<&'a Color>,
    icon: Option<&'a str>,
}

/// Renders a positioned `ViewNode::Button` (`Circle` or `Rect`) inside a `Canvas` with
/// `WorkbenchButtonState` press/release meaning verification and GPUI 0.3.0 AccessKit.
fn render_canvas_button(ctx: &CanvasCollectCtx<'_>, spec: &CanvasButtonSpec<'_>) -> AnyElement {
    let model = ctx.model;
    let shell = ctx.shell;
    let rctx = ctx.rctx;
    let shared_tx = ctx.shared_transform.clone();
    let t = rctx.tokens;
    let [lw, lh] = ctx.canvas_size;
    let wb_id = rctx.workbench_instance_id;
    let action = spec.action;

    let label_text = spec
        .label
        .map(|label_spec| resolve_localized_text(shell, rctx, label_spec, None, None))
        .unwrap_or_default();
    let aria_label = if !label_text.trim().is_empty() {
        label_text.clone()
    } else {
        spec.node_id.to_owned()
    };
    let bg = resolve_view_color(spec.fill, t.accent, t);
    let fg = resolve_view_color(spec.foreground, t.accent_text, t);
    let icon_uri = spec
        .icon
        .and_then(|ic| resolve_button_icon_uri(shell, rctx, ic, action));

    let (left_rel, top_rel, w_rel, h_rel, is_circle, corner_radius, circle_geom) = match spec.shape
    {
        Some(ButtonShape::Circle { center, radius }) => {
            let d = *radius * 2.0;
            (
                ((center[0] - *radius) / lw).clamp(0.0, 1.0),
                ((center[1] - *radius) / lh).clamp(0.0, 1.0),
                (d / lw).clamp(0.01, 1.0),
                (d / lh).clamp(0.01, 1.0),
                true,
                999.0,
                Some((*center, *radius)),
            )
        }
        Some(ButtonShape::Rect {
            width,
            height,
            radius,
        }) => (
            ((lw - *width) * 0.5 / lw).clamp(0.0, 1.0),
            ((lh - *height) * 0.5 / lh).clamp(0.0, 1.0),
            (*width / lw).clamp(0.01, 1.0),
            (*height / lh).clamp(0.01, 1.0),
            false,
            radius.unwrap_or(6.0),
            None,
        ),
        None => (0.35, 0.35, 0.3, 0.3, false, 6.0, None),
    };

    let elem_id = SharedString::from(format!("wb-btn-{}-{}", wb_id.0, spec.node_id));
    let id_down = spec.node_id.to_owned();
    let id_up = spec.node_id.to_owned();
    let id_key = spec.node_id.to_owned();
    let target_down = spec.target.map(str::to_owned);
    let target_up = spec.target.map(str::to_owned);
    let target_key = spec.target.map(str::to_owned);
    let target_a11y = spec.target.map(str::to_owned);
    let tx_down = shared_tx.clone();
    let tx_up = shared_tx;
    let weak_a11y = model.downgrade();

    let mut btn = div()
        .id(elem_id)
        .absolute()
        .left(relative(left_rel))
        .top(relative(top_rel))
        .w(relative(w_rel))
        .h(relative(h_rel))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .bg(bg)
        .text_color(fg)
        .cursor_pointer()
        .focusable()
        .tab_stop(true)
        .key_context("WorkbenchButton")
        .focus_visible(|s| s.border_1().border_color(t.accent))
        .role(Role::Button)
        .aria_label(aria_label)
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            let target_ref = target_a11y.as_deref();
            let _ = weak_a11y.update(cx, |shell, cx| {
                shell.execute_workbench_action(wb_id, action, target_ref, None, window, cx);
            });
        })
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, move |shell, ev: &MouseDownEvent, _, cx| {
                if shell.has_active_modal() {
                    return;
                }
                if let Some((center, radius)) = circle_geom
                    && let Some(tx) = tx_down.get()
                    && let Some(pt) = tx.to_logical(ev.position)
                {
                    let dx = pt[0] - center[0];
                    let dy = pt[1] - center[1];
                    if dx * dx + dy * dy > radius * radius {
                        return;
                    }
                }
                let meaning =
                    compute_button_meaning(shell, &id_down, action, target_down.as_deref(), None);
                if let Some(wb) = shell.app.active_custom_workbench_mut()
                    && wb.workbench_instance_id == wb_id
                {
                    wb.button.press(meaning);
                    shell.notify_ui(cx);
                }
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            model_listener(model, move |shell, ev: &MouseUpEvent, window, cx| {
                let inside = if let Some((center, radius)) = circle_geom
                    && let Some(tx) = tx_up.get()
                    && let Some(pt) = tx.to_logical(ev.position)
                {
                    let dx = pt[0] - center[0];
                    let dy = pt[1] - center[1];
                    dx * dx + dy * dy <= radius * radius
                } else {
                    true
                };
                let current_meaning =
                    compute_button_meaning(shell, &id_up, action, target_up.as_deref(), None);
                let outcome = shell
                    .app
                    .active_custom_workbench_mut()
                    .filter(|wb| wb.workbench_instance_id == wb_id)
                    .map(|wb| wb.button.release(&current_meaning, inside))
                    .unwrap_or(ButtonReleaseOutcome::Idle);
                if let ButtonReleaseOutcome::Execute(meaning) = outcome {
                    cx.stop_propagation();
                    shell.execute_workbench_action(
                        wb_id,
                        meaning.action,
                        meaning.target.as_deref(),
                        None,
                        window,
                        cx,
                    );
                }
            }),
        )
        .on_key_down(model_listener(
            model,
            move |shell, ev: &KeyDownEvent, window, cx| {
                if shell.has_active_modal() {
                    return;
                }
                let mods = ev.keystroke.modifiers;
                if mods.alt || mods.control || mods.platform {
                    return;
                }
                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                    let _ = &id_key;
                    cx.stop_propagation();
                    shell.execute_workbench_action(
                        wb_id,
                        action,
                        target_key.as_deref(),
                        None,
                        window,
                        cx,
                    );
                }
            },
        ));

    if is_circle {
        btn = btn.rounded_full();
    } else if corner_radius > 0.0 {
        btn = btn.rounded(px(corner_radius));
    }

    if let Some(uri) = icon_uri {
        btn = btn.child(svg().path(uri).size(px(22.)).text_color(fg));
    } else if !label_text.is_empty() {
        btn = btn.child(div().text_size(t.text_sm).text_color(fg).child(label_text));
    }

    btn.into_any_element()
}

/// Renders a standalone `ViewNode::Region` outside of a `Canvas` (decorative only).
pub(super) fn render_flow_region(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    id: &str,
    fallback: &[ViewNode],
    allocated_w: f32,
    cx: &gpui::App,
) -> AnyElement {
    let sz = [allocated_w.clamp(64.0, 480.0), 48.0];
    let single = [ViewNode::Region {
        id: id.to_owned(),
        fallback: fallback.to_vec(),
    }];
    render_canvas(
        model,
        rctx,
        &CanvasSpec {
            node_id: Some(id),
            logical_size: sz,
            background: None,
            children: &single,
            allocated_w: sz[0],
            allocated_h: sz[1],
        },
        cx,
    )
}

/// Renders a standalone `ViewNode::Line` outside of a `Canvas`.
pub(super) fn render_flow_line(
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    width: f32,
    color: &Color,
    t: ThemeTokens,
) -> AnyElement {
    let c = resolve_view_color(Some(color), t.line_strong, t);
    let max_x = x1.max(x2).max(1.0);
    let max_y = y1.max(y2).max(width.max(1.0));
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let p1 = point(bounds.origin.x + px(x1), bounds.origin.y + px(y1));
            let p2 = point(bounds.origin.x + px(x2), bounds.origin.y + px(y2));
            paint_segment_path(window, p1, p2, width.max(1.0), c, LineCap::Butt);
        },
    )
    .w(px(max_x))
    .h(px(max_y))
    .into_any_element()
}

struct ArcPaintSpec {
    center: Point<Pixels>,
    radius: f32,
    start_deg: f32,
    sweep_deg: f32,
    stroke_width: f32,
    color: Rgba,
    round_cap: bool,
}

/// Paints a smooth circular arc using `PathBuilder::arc_to` split into `<= 120°` segments
/// (preventing 360° endpoint degeneracy and maintaining smooth curvature on all sweep angles).
fn paint_arc(window: &mut Window, arc: ArcPaintSpec) {
    if !arc.radius.is_finite()
        || arc.radius <= 0.5
        || !arc.sweep_deg.is_finite()
        || arc.sweep_deg.abs() < 0.01
    {
        return;
    }
    let clamped_sweep = arc.sweep_deg.clamp(-360.0, 360.0);
    let segments = (clamped_sweep.abs() / 120.0).ceil().max(1.0) as usize;
    let mut builder = PathBuilder::fill().with_style(PathStyle::Stroke(StrokeOptions {
        line_width: arc.stroke_width.max(0.5),
        line_cap: if arc.round_cap {
            LineCap::Round
        } else {
            LineCap::Butt
        },
        line_join: LineJoin::Round,
        miter_limit: 4.0,
    }));
    let start_rad = arc.start_deg.to_radians();
    let p0 = point(
        arc.center.x + px(arc.radius * start_rad.cos()),
        arc.center.y + px(arc.radius * start_rad.sin()),
    );
    builder.move_to(p0);
    let radii = point(px(arc.radius), px(arc.radius));
    let cw = clamped_sweep > 0.0;
    for seg in 1..=segments {
        let deg = arc.start_deg + clamped_sweep * (seg as f32 / segments as f32);
        let rad = deg.to_radians();
        let to = point(
            arc.center.x + px(arc.radius * rad.cos()),
            arc.center.y + px(arc.radius * rad.sin()),
        );
        builder.arc_to(radii, px(0.0), false, cw, to);
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, arc.color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_fallback_child_ids(nodes: &[ViewNode], next_id: &mut usize, out: &mut Vec<usize>) {
        for node in nodes {
            let idx = alloc_canvas_child_id(next_id);
            match node {
                ViewNode::Region { fallback, .. } => {
                    collect_fallback_child_ids(fallback, next_id, out);
                }
                ViewNode::Text { .. } => out.push(idx),
                _ => {}
            }
        }
    }

    #[test]
    fn deeply_nested_region_fallbacks_assign_monotonic_ids_without_overflow() {
        // Depth 16 would overflow `idx * 100 + fb_idx` (`100^10 > u64::MAX`) starting from child #1.
        let mut nested = ViewNode::Text {
            id: Some("leaf".into()),
            bind: None,
            value: Some("ok".into()),
            message_key: None,
            format: None,
            center: None,
            foreground: None,
            font_size: None,
        };
        for depth in 0..16 {
            nested = ViewNode::Region {
                id: format!("r{depth}"),
                fallback: vec![nested],
            };
        }
        let children = vec![
            ViewNode::Text {
                id: Some("first".into()),
                bind: None,
                value: Some("0".into()),
                message_key: None,
                format: None,
                center: None,
                foreground: None,
                font_size: None,
            },
            nested,
        ];
        let mut next_id = 0usize;
        let mut leaf_ids = Vec::new();
        collect_fallback_child_ids(&children, &mut next_id, &mut leaf_ids);
        assert_eq!(leaf_ids, vec![0, 17]);
        assert_eq!(next_id, 18);
    }
}
