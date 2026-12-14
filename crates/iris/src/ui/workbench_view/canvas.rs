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
use super::super::views::model_listener;
use super::{
    DEFAULT_RANGE_FILL, DEFAULT_RANGE_TRACK, LinearRangeDragState, WorkbenchRenderCtx,
    compute_button_meaning, resolve_button_icon_uri, resolve_decor_color, resolve_decor_svg_uri,
    resolve_localized_text, resolve_view_color,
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
        let bw = f32::from(bounds.size.width).max(0.0);
        let bh = f32::from(bounds.size.height).max(0.0);
        let lw = logical_size[0].max(1.0);
        let lh = logical_size[1].max(1.0);
        let scale = (bw / lw).min(bh / lh).max(0.0);
        let fitted_w = lw * scale;
        let fitted_h = lh * scale;
        Self {
            origin_x: f32::from(bounds.origin.x) + (bw - fitted_w) * 0.5,
            origin_y: f32::from(bounds.origin.y) + (bh - fitted_h) * 0.5,
            scale,
            logical_size: [lw, lh],
        }
    }

    pub(super) fn to_screen(&self, logical: [f32; 2]) -> Point<Pixels> {
        point(
            px(self.origin_x + logical[0] * self.scale),
            px(self.origin_y + logical[1] * self.scale),
        )
    }

    pub(super) fn to_logical(&self, screen: Point<Pixels>) -> Option<[f32; 2]> {
        if !self.scale.is_finite() || self.scale <= 1e-6 {
            return None;
        }
        Some([
            (f32::from(screen.x) - self.origin_x) / self.scale,
            (f32::from(screen.y) - self.origin_y) / self.scale,
        ])
    }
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

/// Renders a `ViewNode::Canvas` using a shared aspect-fit `CanvasTransform` for both vector
/// painting (`SvgDecor`, `Line`, `Region`, `Range` arcs/bars) and interactive AccessKit overlays.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_canvas(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    node_id: Option<&str>,
    logical_size: [f32; 2],
    background: Option<&Color>,
    children: &[ViewNode],
    allocated_w: f32,
    allocated_h: f32,
    cx: &gpui::App,
) -> AnyElement {
    let t = rctx.tokens;
    let shell = model.read(cx);
    let view = shell.playback_view();
    let st = view.state();
    let media_gen = shell.plugins().generation().media;
    let now = Instant::now();

    let seekable = st.loaded && !st.is_live && st.duration.is_finite() && st.duration > 0.0;
    let is_actively_playing = st.loaded && !st.paused && !st.ended && !st.buffering;
    let effective_playback_secs =
        shell
            .workbench_ui
            .sample_effective_playback_secs(is_actively_playing, st.speed, now);

    let (display_secs, display_ratio) = if let Some(bar) = shell
        .workbench_ui
        .bar_drag
        .as_ref()
        .filter(|b| b.media_generation == media_gen)
    {
        let secs = (bar.preview_ratio * bar.duration_secs).clamp(0.0, bar.duration_secs);
        (secs, bar.preview_ratio.clamp(0.0, 1.0))
    } else if let Some(wb) = shell.app.active_custom_workbench() {
        wb.dial
            .displayed_position(st.time_pos, st.duration, media_gen, now)
    } else if seekable {
        let pos = st.time_pos.clamp(0.0, st.duration);
        (pos, (pos / st.duration).clamp(0.0, 1.0))
    } else {
        (0.0, 0.0)
    };

    let lw = logical_size[0].max(1.0);
    let lh = logical_size[1].max(1.0);
    let fit_scale = (allocated_w / lw).min(allocated_h / lh).clamp(0.25, 2.0);
    let display_w = (lw * fit_scale).max(1.0);
    let display_h = (lh * fit_scale).max(1.0);

    let shared_transform: Rc<Cell<Option<CanvasTransform>>> = Rc::new(Cell::new(None));
    let mut paint_ops = Vec::new();
    let mut overlay_elements: Vec<AnyElement> = Vec::new();
    let mut active_arc_range: Option<(String, ArcSpec, f32)> = None;

    for (idx, child) in children.iter().enumerate() {
        collect_canvas_child(
            model,
            shell,
            rctx,
            &shared_transform,
            child,
            idx,
            logical_size,
            display_secs,
            display_ratio,
            st.duration,
            seekable,
            is_actively_playing,
            effective_playback_secs,
            &mut paint_ops,
            &mut overlay_elements,
            &mut active_arc_range,
        );
    }

    let tx_prepaint = shared_transform.clone();
    let tx_mouse = shared_transform;
    let bg_color = background.map(|c| resolve_view_color(Some(c), t.window_bg, t));
    let model_weak = model.downgrade();
    let wb_id = rctx.workbench_instance_id;
    let arc_for_events = active_arc_range.clone();

    let vector_canvas = canvas(
        move |bounds, _, _| {
            let tx = CanvasTransform::fit(bounds, [lw, lh]);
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
                        paint_line(
                            window,
                            tx.to_screen([*x1, *y1]),
                            tx.to_screen([*x2, *y2]),
                            (*width * tx.scale).max(0.75),
                            *color,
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
                            tx.to_screen(*center),
                            *radius * tx.scale,
                            *start_deg,
                            *sweep_deg,
                            (*width * tx.scale).max(1.0),
                            *color,
                            *round_cap,
                        );
                    }
                    CanvasPaintOp::Circle {
                        center,
                        radius,
                        fill,
                        stroke,
                    } => {
                        paint_circle(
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
                        paint_polyline(
                            window,
                            &screen_pts,
                            (*width * tx.scale).max(0.75),
                            *color,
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
                        paint_segment_with_cap(window, p0, p1, stroke_h, *track, cap);
                        if *ratio > 0.001 {
                            let fill_end =
                                tx.to_screen([origin[0] + *width * (*ratio as f32), mid_y]);
                            paint_segment_with_cap(window, p0, fill_end, stroke_h, *fill, cap);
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
            if let Some((range_id, _, _)) = arc_for_events.clone() {
                let weak_move = model_weak.clone();
                let tx_move = tx_mouse.clone();
                let id_move = range_id.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if !phase.capture() {
                        return;
                    }
                    let Some(live_tx) = tx_move.get() else {
                        return;
                    };
                    let _ = weak_move.update(cx, |shell, cx| {
                        let dragging_this = shell
                            .app
                            .active_custom_workbench()
                            .and_then(|wb| wb.dial.dragging())
                            .is_some_and(|d| d.target_id == id_move);
                        if !dragging_this {
                            return;
                        }
                        if ev.pressed_button == Some(MouseButton::Left) {
                            if let Some(logical_pt) = live_tx.to_logical(ev.position)
                                && let Some(wb) = shell.app.active_custom_workbench_mut()
                            {
                                // Preview ONLY — ZERO seeks emitted during move!
                                let _ = wb.dial.move_pointer(logical_pt);
                                shell.notify_ui(cx);
                            }
                        } else {
                            shell.release_workbench_dial(wb_id, &id_move, cx);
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
                        let dragging_this = shell
                            .app
                            .active_custom_workbench()
                            .and_then(|wb| wb.dial.dragging())
                            .is_some_and(|d| d.target_id == id_up);
                        if dragging_this {
                            shell.release_workbench_dial(wb_id, &id_up, cx);
                        }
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
        node_id.unwrap_or("root")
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

#[allow(clippy::too_many_arguments)]
fn collect_canvas_child(
    model: &Entity<WindowShell>,
    shell: &WindowShell,
    rctx: &WorkbenchRenderCtx,
    shared_transform: &Rc<Cell<Option<CanvasTransform>>>,
    node: &ViewNode,
    idx: usize,
    canvas_size: [f32; 2],
    display_secs: f64,
    display_ratio: f64,
    duration_secs: f64,
    seekable: bool,
    is_actively_playing: bool,
    effective_playback_secs: f64,
    paint_ops: &mut Vec<CanvasPaintOp>,
    overlay_elements: &mut Vec<AnyElement>,
    active_arc_range: &mut Option<(String, ArcSpec, f32)>,
) {
    let t = rctx.tokens;
    let [lw, lh] = canvas_size;

    match node {
        ViewNode::SvgDecor {
            asset,
            center,
            size,
            tint,
            rotate_clock,
            ..
        } => {
            if let Some(svg_str) = rctx.bundle.decor_svgs.get(asset)
                && let Some(uri) = resolve_decor_svg_uri(shell, rctx, asset)
            {
                let clock = rotate_clock.as_ref().unwrap_or(&DecorClock::Static);
                let angle_deg = clock.angle_deg(effective_playback_secs, display_ratio);
                let animate_next_frame = is_actively_playing
                    && matches!(clock, DecorClock::EffectivePlaybackTime { .. });
                let sz = size.unwrap_or([lw * 0.5, lh * 0.5]);
                let ctr = center.unwrap_or([lw * 0.5, lh * 0.5]);
                let color = resolve_view_color(tint.as_ref(), t.accent, t);
                paint_ops.push(CanvasPaintOp::SvgDecor {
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
            paint_ops.push(CanvasPaintOp::Line {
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
            let live_nodes = shell.app.workbench_region_nodes(&rctx.plugin_id, id);
            if !live_nodes.is_empty() {
                for decor in live_nodes {
                    push_decor_node_paint_op(decor, t, paint_ops);
                }
            } else {
                for (fb_idx, fb) in fallback.iter().enumerate() {
                    collect_canvas_child(
                        model,
                        shell,
                        rctx,
                        shared_transform,
                        fb,
                        idx * 100 + fb_idx,
                        canvas_size,
                        display_secs,
                        display_ratio,
                        duration_secs,
                        seekable,
                        is_actively_playing,
                        effective_playback_secs,
                        paint_ops,
                        overlay_elements,
                        active_arc_range,
                    );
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
                .map(|spec| resolve_localized_text(shell, rctx, spec, None, None))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    shell
                        .ui_locale()
                        .pick("播放进度", "Playback Position")
                        .to_owned()
                });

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
                    *active_arc_range = Some((id.clone(), arc, eff_hit));

                    // Track arc + active/preview progress sweep + thumb dot
                    paint_ops.push(CanvasPaintOp::Arc {
                        center: *center,
                        radius: *radius,
                        start_deg: *start_deg,
                        sweep_deg: *sweep_deg,
                        width: *width,
                        color: track_color,
                        round_cap: true,
                    });
                    if display_ratio > 0.001 {
                        let active_sweep = *sweep_deg * (display_ratio as f32);
                        paint_ops.push(CanvasPaintOp::Arc {
                            center: *center,
                            radius: *radius,
                            start_deg: *start_deg,
                            sweep_deg: active_sweep,
                            width: *width,
                            color: fill_color,
                            round_cap: true,
                        });
                    }
                    if seekable {
                        let tip_deg = arc.ratio_to_deg(display_ratio).to_radians();
                        let tip = [
                            center[0] + radius * tip_deg.cos(),
                            center[1] + radius * tip_deg.sin(),
                        ];
                        paint_ops.push(CanvasPaintOp::Circle {
                            center: tip,
                            radius: (*width * 0.9).max(4.0),
                            fill: Some(fill_color),
                            stroke: None,
                        });
                    }

                    overlay_elements.push(render_canvas_arc_range_overlay(
                        model,
                        shared_transform.clone(),
                        rctx.workbench_instance_id,
                        id,
                        arc,
                        eff_hit,
                        *step,
                        display_secs,
                        duration_secs,
                        aria_label,
                        canvas_size,
                    ));
                }
                RangeShape::Bar {
                    width,
                    height,
                    radius,
                } => {
                    let origin = [(lw - *width) * 0.5, (lh - *height) * 0.5];
                    paint_ops.push(CanvasPaintOp::BarRange {
                        origin,
                        width: *width,
                        height: *height,
                        radius: radius.unwrap_or(*height * 0.5),
                        ratio: display_ratio,
                        track: track_color,
                        fill: fill_color,
                    });
                    overlay_elements.push(render_canvas_bar_range_overlay(
                        model,
                        rctx.workbench_instance_id,
                        id,
                        origin,
                        *width,
                        *height,
                        *step,
                        display_secs,
                        duration_secs,
                        aria_label,
                        canvas_size,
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
            overlay_elements.push(render_canvas_button(
                model,
                shell,
                rctx,
                shared_transform.clone(),
                id,
                *action,
                target.as_deref(),
                label.as_ref(),
                shape.as_ref(),
                fill.as_ref(),
                foreground.as_ref(),
                icon.as_deref(),
                canvas_size,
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
            let text = resolve_localized_text(shell, rctx, &spec, None, *format);
            let fg = resolve_view_color(foreground.as_ref(), t.text, t);
            let sz = font_size.unwrap_or(13.0);
            let [cx_l, cy_l] = center.unwrap_or([lw * 0.5, lh * 0.5]);
            let left_rel = ((cx_l - lw * 0.4) / lw).clamp(0.0, 0.9);
            let top_rel = ((cy_l - sz * 0.7) / lh).clamp(0.0, 0.95);
            overlay_elements.push(
                div()
                    .id(SharedString::from(format!(
                        "wb-canvas-text-{}-{}-{idx}",
                        rctx.workbench_instance_id.0,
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

/// Interactive + GPUI 0.3.0 AccessKit overlay for `ViewNode::Range` (`RangeShape::Arc`).
#[allow(clippy::too_many_arguments)]
fn render_canvas_arc_range_overlay(
    model: &Entity<WindowShell>,
    shared_tx: Rc<Cell<Option<CanvasTransform>>>,
    wb_id: Id,
    node_id: &str,
    arc: ArcSpec,
    hit_width: f32,
    step: f64,
    display_secs: f64,
    duration_secs: f64,
    aria_label: String,
    canvas_size: [f32; 2],
) -> AnyElement {
    let [lw, lh] = canvas_size;
    let outer = arc.radius + hit_width * 0.5;
    let left_rel = ((arc.center[0] - outer) / lw).clamp(0.0, 1.0);
    let top_rel = ((arc.center[1] - outer) / lh).clamp(0.0, 1.0);
    let w_rel = ((outer * 2.0) / lw).min(1.0 - left_rel).max(0.01);
    let h_rel = ((outer * 2.0) / lh).min(1.0 - top_rel).max(0.01);

    let max_val = if duration_secs.is_finite() && duration_secs > 0.0 {
        duration_secs
    } else {
        0.0
    };
    let elem_id = SharedString::from(format!("wb-range-{}-{node_id}", wb_id.0));
    let id_down = node_id.to_owned();
    let id_key = node_id.to_owned();
    let id_inc = node_id.to_owned();
    let id_dec = node_id.to_owned();
    let weak_inc = model.downgrade();
    let weak_dec = model.downgrade();

    div()
        .id(elem_id)
        .absolute()
        .left(relative(left_rel))
        .top(relative(top_rel))
        .w(relative(w_rel))
        .h(relative(h_rel))
        .focusable()
        .role(Role::Slider)
        .aria_label(aria_label)
        .aria_numeric_value(display_secs)
        .aria_min_numeric_value(0.0)
        .aria_max_numeric_value(max_val)
        .aria_numeric_value_step(step)
        .aria_value(format_workbench_numeric_binding(
            TextFormat::Time,
            display_secs,
        ))
        .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
            let _ = weak_inc.update(cx, |shell, cx| {
                shell.step_workbench_range(wb_id, &id_inc, 1, step, cx);
            });
        })
        .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
            let _ = weak_dec.update(cx, |shell, cx| {
                shell.step_workbench_range(wb_id, &id_dec, -1, step, cx);
            });
        })
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, move |shell, ev: &MouseDownEvent, _, cx| {
                if shell.has_active_modal() {
                    return;
                }
                let Some(tx) = shared_tx.get() else {
                    return;
                };
                let Some(logical_pt) = tx.to_logical(ev.position) else {
                    return;
                };
                let (pos, duration, seekable, media_gen) = {
                    let st = shell.playback_view().state();
                    let seekable =
                        st.loaded && !st.is_live && st.duration.is_finite() && st.duration > 0.0;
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
                        wb.dial.press(
                            &id_down, arc, hit_width, logical_pt, pos, duration, seekable,
                            media_gen,
                        )
                    });
                if started {
                    cx.stop_propagation();
                    shell.notify_ui(cx);
                }
            }),
        )
        .on_key_down(model_listener(
            model,
            move |shell, ev: &KeyDownEvent, _, cx| {
                if shell.has_active_modal() {
                    return;
                }
                let mods = ev.keystroke.modifiers;
                if mods.alt || mods.control || mods.platform {
                    return;
                }
                match ev.keystroke.key.as_str() {
                    "left" | "down" => {
                        shell.step_workbench_range(wb_id, &id_key, -1, step, cx);
                        cx.stop_propagation();
                    }
                    "right" | "up" => {
                        shell.step_workbench_range(wb_id, &id_key, 1, step, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            },
        ))
        .into_any_element()
}

/// Interactive + GPUI 0.3.0 AccessKit overlay for `ViewNode::Range` (`RangeShape::Bar`).
#[allow(clippy::too_many_arguments)]
fn render_canvas_bar_range_overlay(
    model: &Entity<WindowShell>,
    wb_id: Id,
    node_id: &str,
    origin: [f32; 2],
    width: f32,
    height: f32,
    step: f64,
    display_secs: f64,
    duration_secs: f64,
    aria_label: String,
    canvas_size: [f32; 2],
) -> AnyElement {
    let [lw, lh] = canvas_size;
    let hit_h = height.max(20.0);
    let left_rel = (origin[0] / lw).clamp(0.0, 1.0);
    let top_rel = ((origin[1] - (hit_h - height) * 0.5) / lh).clamp(0.0, 1.0);
    let w_rel = (width / lw).min(1.0 - left_rel).max(0.01);
    let h_rel = (hit_h / lh).min(1.0 - top_rel).max(0.01);

    let max_val = if duration_secs.is_finite() && duration_secs > 0.0 {
        duration_secs
    } else {
        0.0
    };
    let elem_id = SharedString::from(format!("wb-range-{}-{node_id}", wb_id.0));
    let id_down = node_id.to_owned();
    let id_move = node_id.to_owned();
    let id_up = node_id.to_owned();
    let id_key = node_id.to_owned();
    let id_inc = node_id.to_owned();
    let id_dec = node_id.to_owned();
    let weak_inc = model.downgrade();
    let weak_dec = model.downgrade();

    let bar_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
    let b_probe = bar_bounds.clone();
    let b_down = bar_bounds.clone();
    let b_move = bar_bounds;
    let weak_bar_capture = model.downgrade();

    div()
        .id(elem_id)
        .absolute()
        .left(relative(left_rel))
        .top(relative(top_rel))
        .w(relative(w_rel))
        .h(relative(h_rel))
        .cursor_pointer()
        .focusable()
        .role(Role::Slider)
        .aria_label(aria_label)
        .aria_numeric_value(display_secs)
        .aria_min_numeric_value(0.0)
        .aria_max_numeric_value(max_val)
        .aria_numeric_value_step(step)
        .aria_value(format_workbench_numeric_binding(
            TextFormat::Time,
            display_secs,
        ))
        .child(
            canvas(
                move |bounds, _, _| {
                    b_probe.set(Some(bounds));
                    bounds
                },
                move |_, _, window, _| {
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
                            let matches_this = shell
                                .workbench_ui
                                .bar_drag
                                .as_ref()
                                .is_some_and(|d| d.target_id == id_cap_move);
                            if !matches_this {
                                return;
                            }
                            if ev.pressed_button == Some(MouseButton::Left) {
                                if let Some(drag) = shell.workbench_ui.bar_drag.as_mut() {
                                    drag.preview_ratio =
                                        (f64::from(f32::from(ev.position.x - bounds.origin.x))
                                            / f64::from(bw))
                                        .clamp(0.0, 1.0);
                                    shell.notify_ui(cx);
                                }
                            } else if let Some(drag) = shell.workbench_ui.bar_drag.take() {
                                commit_bar_drag_release(shell, wb_id, drag, cx);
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
                            let matches_this = shell
                                .workbench_ui
                                .bar_drag
                                .as_ref()
                                .is_some_and(|d| d.target_id == id_cap_up);
                            if matches_this && let Some(drag) = shell.workbench_ui.bar_drag.take() {
                                commit_bar_drag_release(shell, wb_id, drag, cx);
                            }
                        });
                    });
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
        .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| {
            let _ = weak_inc.update(cx, |shell, cx| {
                shell.step_workbench_range(wb_id, &id_inc, 1, step, cx);
            });
        })
        .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| {
            let _ = weak_dec.update(cx, |shell, cx| {
                shell.step_workbench_range(wb_id, &id_dec, -1, step, cx);
            });
        })
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, move |shell, ev: &MouseDownEvent, _, cx| {
                if shell.has_active_modal() {
                    return;
                }
                let Some(bounds) = b_down.get() else { return };
                let bw = f32::from(bounds.size.width);
                if bw <= 0.0 {
                    return;
                }
                let st = shell.playback_view().state();
                if !st.loaded || st.is_live || !st.duration.is_finite() || st.duration <= 0.0 {
                    return;
                }
                let ratio = (f64::from(f32::from(ev.position.x - bounds.origin.x)) / f64::from(bw))
                    .clamp(0.0, 1.0);
                shell.workbench_ui.bar_drag = Some(LinearRangeDragState {
                    target_id: id_down.clone(),
                    media_generation: shell.plugins().generation().media,
                    duration_secs: st.duration,
                    preview_ratio: ratio,
                });
                cx.stop_propagation();
                shell.notify_ui(cx);
            }),
        )
        .on_key_down(model_listener(
            model,
            move |shell, ev: &KeyDownEvent, _, cx| {
                if shell.has_active_modal() {
                    return;
                }
                let mods = ev.keystroke.modifiers;
                if mods.alt || mods.control || mods.platform {
                    return;
                }
                match ev.keystroke.key.as_str() {
                    "left" | "down" => {
                        shell.step_workbench_range(wb_id, &id_key, -1, step, cx);
                        cx.stop_propagation();
                    }
                    "right" | "up" => {
                        shell.step_workbench_range(wb_id, &id_key, 1, step, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            },
        ))
        .into_any_element()
}

/// Renders a standalone `ViewNode::Range` outside of a `Canvas` (inside a `Flow` container).
pub(super) fn render_flow_range(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    node_id: &str,
    step: f64,
    shape: &RangeShape,
    hit_width: Option<f32>,
    track: Option<&Color>,
    fill: Option<&Color>,
    label: Option<&TextSpec>,
    allocated_w: f32,
    cx: &gpui::App,
) -> AnyElement {
    let synthetic_size = match shape {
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
    };
    let single = [ViewNode::Range {
        id: node_id.to_owned(),
        bind: iris_api::ViewBinding::PlaybackPosition,
        action: ViewAction::SeekAbsolute,
        step,
        shape: shape.clone(),
        hit_width,
        track: track.cloned(),
        fill: fill.cloned(),
        label: label.cloned(),
    }];
    render_canvas(
        model,
        rctx,
        Some(node_id),
        synthetic_size,
        None,
        &single,
        allocated_w,
        synthetic_size[1],
        cx,
    )
}

fn commit_bar_drag_release(
    shell: &mut WindowShell,
    wb_id: Id,
    drag: LinearRangeDragState,
    cx: &mut gpui::Context<WindowShell>,
) {
    let st = shell.playback_view().state();
    let media_gen = shell.plugins().generation().media;
    let live_wb = shell
        .app
        .active_custom_workbench()
        .is_some_and(|wb| wb.workbench_instance_id == wb_id);
    if live_wb
        && drag.media_generation == media_gen
        && st.loaded
        && !st.is_live
        && st.duration.is_finite()
        && st.duration > 0.0
    {
        let target_secs = (drag.preview_ratio * st.duration).clamp(0.0, st.duration);
        shell.commit_workbench_seek(target_secs, cx);
    } else {
        shell.notify_ui(cx);
    }
}

/// Renders a positioned `ViewNode::Button` (`Circle` or `Rect`) inside a `Canvas` with
/// `WorkbenchButtonState` press/release meaning verification and GPUI 0.3.0 AccessKit.
#[allow(clippy::too_many_arguments)]
fn render_canvas_button(
    model: &Entity<WindowShell>,
    shell: &WindowShell,
    rctx: &WorkbenchRenderCtx,
    shared_tx: Rc<Cell<Option<CanvasTransform>>>,
    node_id: &str,
    action: ViewAction,
    target: Option<&str>,
    label: Option<&TextSpec>,
    shape: Option<&ButtonShape>,
    fill: Option<&Color>,
    foreground: Option<&Color>,
    icon: Option<&str>,
    canvas_size: [f32; 2],
) -> AnyElement {
    let t = rctx.tokens;
    let [lw, lh] = canvas_size;
    let wb_id = rctx.workbench_instance_id;

    let label_text = label
        .map(|spec| resolve_localized_text(shell, rctx, spec, None, None))
        .unwrap_or_default();
    let aria_label = if !label_text.trim().is_empty() {
        label_text.clone()
    } else {
        node_id.to_owned()
    };
    let bg = resolve_view_color(fill, t.accent, t);
    let fg = resolve_view_color(foreground, t.accent_text, t);
    let icon_uri = icon.and_then(|ic| resolve_button_icon_uri(shell, rctx, ic, action));

    let (left_rel, top_rel, w_rel, h_rel, is_circle, corner_radius, circle_geom) = match shape {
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

    let elem_id = SharedString::from(format!("wb-btn-{}-{node_id}", wb_id.0));
    let id_down = node_id.to_owned();
    let id_up = node_id.to_owned();
    let id_key = node_id.to_owned();
    let target_down = target.map(str::to_owned);
    let target_up = target.map(str::to_owned);
    let target_key = target.map(str::to_owned);
    let target_a11y = target.map(str::to_owned);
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
                    cx.stop_propagation();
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

/// Renders a standalone `ViewNode::SvgDecor` outside of a `Canvas`.
pub(super) fn render_flow_svg_decor(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    node_id: Option<&str>,
    asset: &str,
    size: Option<[f32; 2]>,
    tint: Option<&Color>,
    rotate_clock: Option<&DecorClock>,
    cx: &gpui::App,
) -> AnyElement {
    let sz = size.unwrap_or([48.0, 48.0]);
    let single = [ViewNode::SvgDecor {
        id: node_id.map(str::to_owned),
        asset: asset.to_owned(),
        center: Some([sz[0] * 0.5, sz[1] * 0.5]),
        size: Some(sz),
        tint: tint.cloned(),
        rotate_clock: rotate_clock.cloned(),
    }];
    render_canvas(model, rctx, node_id, sz, None, &single, sz[0], sz[1], cx)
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
    render_canvas(model, rctx, Some(id), sz, None, &single, sz[0], sz[1], cx)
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
            paint_line(window, p1, p2, width.max(1.0), c);
        },
    )
    .w(px(max_x))
    .h(px(max_y))
    .into_any_element()
}

fn paint_line(window: &mut Window, p1: Point<Pixels>, p2: Point<Pixels>, width: f32, color: Rgba) {
    paint_segment_with_cap(window, p1, p2, width, color, LineCap::Butt);
}

fn paint_segment_with_cap(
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

/// Paints a smooth circular arc using `PathBuilder::arc_to` split into `<= 120°` segments
/// (preventing 360° endpoint degeneracy and maintaining smooth curvature on all sweep angles).
#[allow(clippy::too_many_arguments)]
fn paint_arc(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    start_deg: f32,
    sweep_deg: f32,
    stroke_width: f32,
    color: Rgba,
    round_cap: bool,
) {
    if !radius.is_finite() || radius <= 0.5 || !sweep_deg.is_finite() || sweep_deg.abs() < 0.01 {
        return;
    }
    let clamped_sweep = sweep_deg.clamp(-360.0, 360.0);
    let segments = (clamped_sweep.abs() / 120.0).ceil().max(1.0) as usize;
    let mut builder = PathBuilder::fill().with_style(PathStyle::Stroke(StrokeOptions {
        line_width: stroke_width.max(0.5),
        line_cap: if round_cap {
            LineCap::Round
        } else {
            LineCap::Butt
        },
        line_join: LineJoin::Round,
        miter_limit: 4.0,
    }));
    let start_rad = start_deg.to_radians();
    let p0 = point(
        center.x + px(radius * start_rad.cos()),
        center.y + px(radius * start_rad.sin()),
    );
    builder.move_to(p0);
    let radii = point(px(radius), px(radius));
    let cw = clamped_sweep > 0.0;
    for seg in 1..=segments {
        let deg = start_deg + clamped_sweep * (seg as f32 / segments as f32);
        let rad = deg.to_radians();
        let to = point(
            center.x + px(radius * rad.cos()),
            center.y + px(radius * rad.sin()),
        );
        builder.arc_to(radii, px(0.0), false, cw, to);
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn paint_circle(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    fill: Option<Rgba>,
    stroke: Option<(Rgba, f32)>,
) {
    if !radius.is_finite() || radius <= 0.5 {
        return;
    }
    let build_circle = |mut builder: PathBuilder| -> Option<gpui::Path> {
        let radii = point(px(radius), px(radius));
        builder.move_to(point(center.x + px(radius), center.y));
        for deg in [120.0_f32, 240.0, 360.0] {
            let rad = deg.to_radians();
            builder.arc_to(
                radii,
                px(0.0),
                false,
                true,
                point(
                    center.x + px(radius * rad.cos()),
                    center.y + px(radius * rad.sin()),
                ),
            );
        }
        builder.close();
        builder.build().ok()
    };

    if let Some(fill_color) = fill
        && let Some(path) = build_circle(PathBuilder::fill())
    {
        window.paint_path(path, fill_color);
    }
    if let Some((stroke_color, width)) = stroke
        && let Some(path) = build_circle(PathBuilder::stroke(px(width.max(0.5))))
    {
        window.paint_path(path, stroke_color);
    }
}

fn paint_polyline(
    window: &mut Window,
    points: &[Point<Pixels>],
    width: f32,
    color: Rgba,
    closed: bool,
) {
    let Some((first, rest)) = points.split_first() else {
        return;
    };
    if rest.is_empty() {
        return;
    }
    let mut builder = PathBuilder::fill().with_style(PathStyle::Stroke(StrokeOptions {
        line_width: width.max(0.5),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        miter_limit: 4.0,
    }));
    builder.move_to(*first);
    for pt in rest {
        builder.line_to(*pt);
    }
    if closed {
        builder.close();
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}
