//! Scrubbable timeline: live stream indicator, buffered segment,
//! chapter tick marks, and hover timestamp/chapter preview bubble.

use std::sync::Arc;
use std::time::Instant;

use gpui::{
    AnyElement, App, Bounds, ContentMask, Context, Corners, Entity, HoverListenerMode,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels,
    StatefulInteractiveElement, Styled, StyledImage, Window, canvas, div, point,
    prelude::FluentBuilder, px, relative,
};
use iris_core::library::Kind;
use iris_core::player::format_time;
use iris_core::store::{AnnotationEdit, TimeMarker};

use super::super::WindowShell;
use super::super::actions::AddTimeMarker;
use super::super::kit::ellipsis_text;
use super::super::timeline_curve::{CURVE_MAX_H, CurveSprites};
use super::super::views::model_listener;
use crate::theme::{SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

/// Maximum logical dimensions of the timeline hover video preview thumbnail card.
const PREVIEW_MAX_W: f32 = 160.;
const PREVIEW_MAX_H: f32 = 90.;
const TIMELINE_HIT_H: f32 = 18.;
// Align the centre of the quietest part of the silhouette with the timestamps.
const CURVE_BASE_H: f32 = super::super::timeline_curve::CURVE_BASE_H;
const ACTIVE_RADIUS: f32 = 5.;
const TIMELINE_CURVE_HIT_H: f32 =
    ACTIVE_RADIUS + CURVE_MAX_H - CURVE_BASE_H * 0.5 + TIMELINE_HIT_H * 0.5;
const TIMELINE_MIN_W: f32 = 64.;
const TRACK_REST_H: f32 = 4.;
const TRACK_ACTIVE_H: f32 = 6.;
const SHARP_RADIUS_PX: f32 = 1.;
const PILL_RADIUS_PX: f32 = 99.;
const CHAPTER_TICK_W: f32 = 1.;
const MARKER_TICK_W: f32 = 2.;
const AB_TICK_W: f32 = 3.;
const HOVER_CURSOR_W: f32 = 2.;
const MARKER_DOT_SIZE: f32 = 5.;
const BUBBLE_PAD_X: f32 = 6.;

/// Computes aspect-fitted `(width, height)` for a hover preview thumbnail inside `(max_w, max_h)`.
fn preview_card_size(frame_w: i32, frame_h: i32, max_w: f32, max_h: f32) -> Option<(f32, f32)> {
    if frame_w <= 0
        || frame_h <= 0
        || !max_w.is_finite()
        || !max_h.is_finite()
        || max_w < 16.
        || max_h < 16.
    {
        return None;
    }
    let fw = frame_w as f32;
    let fh = frame_h as f32;
    let scale = (max_w / fw).min(max_h / fh);
    if !scale.is_finite() || scale <= 0. {
        return None;
    }
    let w = (fw * scale).round().clamp(16., max_w);
    let h = (fh * scale).round().clamp(16., max_h);
    Some((w, h))
}

/// Resolves track corner radius for integrated hover timelines so `0px`-radius Direction C
/// themes keep crisp `1px` ends while rounded themes use full pill caps.
fn pill_track_radius(t: ThemeTokens) -> Pixels {
    if f32::from(t.radius_sm) > 0. {
        px(PILL_RADIUS_PX)
    } else {
        px(SHARP_RADIUS_PX)
    }
}

/// Resolves `(width, height, radius)` for the integrated hover timeline scrub thumb, matching
/// circular pill knobs on rounded themes and slim Direction C modular handles on `0px` themes.
fn pill_thumb_geometry(t: ThemeTokens, active: bool) -> (f32, f32, Pixels) {
    if f32::from(t.radius_sm) > 0. {
        let sz = if active { 12. } else { 10. };
        (sz, sz, px(PILL_RADIUS_PX))
    } else if active {
        (6., 12., px(SHARP_RADIUS_PX))
    } else {
        (4., 10., px(SHARP_RADIUS_PX))
    }
}

fn timeline_ratios(
    preview_ratio: Option<f32>,
    time_pos: f64,
    cache_end: Option<f64>,
    duration: f64,
) -> (f32, f32) {
    let valid_dur = duration.is_finite() && duration > 0.;
    let pct = if let Some(r) = preview_ratio.filter(|r| r.is_finite()) {
        r.clamp(0., 1.)
    } else if valid_dur && time_pos.is_finite() {
        (time_pos / duration).clamp(0., 1.) as f32
    } else {
        0.
    };
    let buf_pct = if valid_dur && let Some(end) = cache_end.filter(|v| v.is_finite() && *v > 0.) {
        (end / duration).clamp(0., 1.) as f32
    } else {
        0.
    };
    (pct, buf_pct)
}

fn nearest_time_marker_label<'a>(
    markers: impl Iterator<Item = &'a TimeMarker>,
    hover_t: f64,
    duration: f64,
    width_px: f32,
    locale: iris_core::locale::UiLocale,
) -> Option<String> {
    if !hover_t.is_finite()
        || !duration.is_finite()
        || duration <= 0.
        || !width_px.is_finite()
        || width_px <= 0.
    {
        return None;
    }
    let tol = ((8.0 / width_px as f64) * duration).max(0.5);
    markers
        .filter_map(|m| {
            let pos = m.position_ms as f64 / 1000.;
            if pos > duration {
                return None;
            }
            let dist = (pos - hover_t).abs();
            (dist <= tol).then_some((dist, m))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, m)| {
            let trimmed = m.label.trim();
            if trimmed.is_empty() {
                locale.pick("标记", "Marker").to_string()
            } else {
                trimmed.to_string()
            }
        })
}

fn ab_tick_left_px(ratio: f32, track_w: f32) -> f32 {
    if !ratio.is_finite() || !track_w.is_finite() || track_w <= 3. {
        return 0.;
    }
    (ratio.clamp(0., 1.) * track_w - 1.5).clamp(0., track_w - 3.)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BubbleAlign {
    Start,
    Center,
    End,
}

fn timeline_bubble_layout(x: f32, width: f32, max_box: f32) -> Option<(f32, f32, BubbleAlign)> {
    if !x.is_finite() || !width.is_finite() || width <= 0. || !max_box.is_finite() || max_box <= 0.
    {
        return None;
    }
    let box_w = max_box.min((width - 8.).max(0.));
    if box_w <= 0. {
        return None;
    }
    let half = box_w * 0.5;
    let clamped_x = x.clamp(0., width);
    let left = (clamped_x - half).clamp(0., (width - box_w).max(0.));
    let align = if width <= box_w + 1. {
        BubbleAlign::Center
    } else if clamped_x <= half {
        BubbleAlign::Start
    } else if clamped_x >= width - half {
        BubbleAlign::End
    } else {
        BubbleAlign::Center
    };
    Some((left, box_w, align))
}

fn pick_adjacent_marker(
    markers: &[(f64, String)],
    cur_pos: f64,
    next: bool,
) -> Option<(f64, String)> {
    if next {
        markers.iter().find(|(t, _)| *t > cur_pos + 0.5).cloned()
    } else {
        markers.iter().rfind(|(t, _)| *t < cur_pos - 0.8).cloned()
    }
}

impl WindowShell {
    pub(in crate::ui) fn add_time_marker(
        &mut self,
        _: &AddTimeMarker,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_app_menu();
        let (kind, loaded, is_live, can_share, has_uri, time_pos) = {
            let view = self.playback_view();
            let st = view.state();
            (
                view.kind(),
                view.is_loaded(),
                st.is_live,
                view.may_share_current_identity(),
                view.current_media_uri().is_some(),
                st.time_pos,
            )
        };
        let loc = self.ui_locale();
        if !matches!(kind, Some(Kind::Video | Kind::Audio)) || !loaded || is_live {
            self.show_toast(
                loc.pick(
                    "当前媒体不支持添加时间标记",
                    "Time markers are unavailable for this media",
                ),
                cx,
            );
            return;
        }
        if !can_share || !has_uri {
            self.show_toast(
                loc.pick(
                    "此链接仅用于本次播放，无法保存标记",
                    "This session-only link cannot save markers",
                ),
                cx,
            );
            return;
        }
        let secs = time_pos.max(0.);
        let position_ms = (secs * 1000.).round() as u64;
        let label = format_time(secs);
        let id = self.next_quick_marker_id(position_ms);
        let edit = AnnotationEdit::UpsertMarker {
            marker: TimeMarker {
                id,
                position_ms,
                label: label.clone(),
                color: None,
            },
        };
        let osd = format!("{} · {label}", loc.pick("已添加标记", "Marker Added"));
        let job = self.app.begin_host_annotation(Some(edit));
        self.run_host_annotation(job, Some(osd), cx);
    }

    pub(in crate::ui) fn step_time_marker(&mut self, next: bool, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_app_menu();
        let (uri, cur_pos) = {
            let view = self.playback_view();
            let st = view.state();
            if !matches!(view.kind(), Some(Kind::Video | Kind::Audio))
                || !view.is_loaded()
                || st.is_live
            {
                return;
            }
            let uri = view
                .may_share_current_identity()
                .then(|| view.current_media_uri())
                .flatten();
            (uri, st.time_pos)
        };
        let mut markers: Vec<(f64, String)> = uri
            .and_then(|u| self.catalog().store().annotations(&u))
            .into_iter()
            .flat_map(|a| a.markers.values())
            .map(|m| (m.position_ms as f64 / 1000., m.label.clone()))
            .collect();
        let loc = self.ui_locale();
        if markers.is_empty() {
            self.show_osd(
                loc.pick("当前媒体没有时间标记", "No time markers for this media"),
                cx,
            );
            return;
        }
        markers.sort_by(|a, b| a.0.total_cmp(&b.0));
        let Some((target, label)) = pick_adjacent_marker(&markers, cur_pos, next) else {
            self.show_osd(
                if next {
                    loc.pick("已是最后一个时间标记", "Already at last marker")
                } else {
                    loc.pick("已是第一个时间标记", "Already at first marker")
                },
                cx,
            );
            return;
        };
        let out = self.app.seek_absolute(target);
        let ok = out.error.is_none();
        self.apply_playback_action(out, cx);
        if ok {
            let ts = format_time(target);
            let trimmed = label.trim();
            let prefix = loc.pick("标记", "Marker");
            let osd = if trimmed.is_empty() || trimmed == ts {
                format!("{prefix} · {ts}")
            } else {
                format!("{prefix} · {ts} · {trimmed}")
            };
            self.show_osd(osd, cx);
        }
    }
}

#[derive(Clone, Copy)]
struct TimelineGeometry {
    hit_h: f32,
    curve_bottom: f32,
    track: f32,
    track_top: f32,
    track_radius: Pixels,
    track_w: Option<f32>,
    duration: f64,
    valid_dur: bool,
    active: bool,
}

/// Every seekable or live medium reserves the same height, with or without data.
pub(super) const fn timeline_hit_height(curve: bool) -> f32 {
    if curve {
        TIMELINE_CURVE_HIT_H
    } else {
        TIMELINE_HIT_H
    }
}

/// The curve only adds space on top: the track stays centered in the bottom strip,
/// level with the time labels beside it.
const fn track_center(curve: bool) -> f32 {
    timeline_hit_height(curve) - TIMELINE_HIT_H * 0.5
}

fn render_curve(
    sprites: CurveSprites,
    watched: Option<iris_core::store::Watched>,
    geom: TimelineGeometry,
) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
                return;
            }
            let _ = window.paint_image(bounds, bounds, Corners::default(), sprites.rest, 0, false);
            if let Some(watched) = watched {
                for (start, end) in watched.ranges() {
                    let mask = Some(ContentMask {
                        bounds: Bounds::from_corners(
                            point(bounds.left() + bounds.size.width * start, bounds.top()),
                            point(bounds.left() + bounds.size.width * end, bounds.bottom()),
                        ),
                    });
                    window.with_content_mask(mask, |window| {
                        let _ = window.paint_image(
                            bounds,
                            bounds,
                            Corners::default(),
                            Arc::clone(&sprites.played),
                            0,
                            false,
                        );
                    });
                }
            }
        },
    )
    .absolute()
    .left_0()
    .w_full()
    .top(px(geom.curve_bottom - CURVE_MAX_H))
    .h(px(CURVE_MAX_H))
    .into_any_element()
}

fn timeline_shell(id: &'static str, hit_h: f32) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .flex_1()
        .min_w(px(TIMELINE_MIN_W))
        .h(px(hit_h))
}

fn render_live_timeline(
    slot: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<Pixels>>>>,
    track_radius: Pixels,
    curve_enabled: bool,
    t: ThemeTokens,
) -> AnyElement {
    let live_track_top = track_center(curve_enabled) - TRACK_REST_H * 0.5;
    let mut live_tint = t.accent;
    live_tint.a = 0.45;
    timeline_shell("timeline-live", timeline_hit_height(curve_enabled))
        .child(
            canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        )
        .child(
            div()
                .absolute()
                .top(px(live_track_top))
                .left_0()
                .right_0()
                .h(px(TRACK_REST_H))
                .rounded(track_radius)
                .bg(t.timeline_track),
        )
        .child(
            div()
                .absolute()
                .top(px(live_track_top))
                .left_0()
                .right_0()
                .h(px(TRACK_REST_H))
                .rounded(track_radius)
                .bg(live_tint),
        )
        .child(
            div()
                .absolute()
                .top(px(live_track_top))
                .right_0()
                .w(px(SPACE_SM))
                .h(px(TRACK_REST_H))
                .rounded(track_radius)
                .bg(t.accent),
        )
        .into_any_element()
}

fn render_ab_overlay(
    ab_start: Option<f64>,
    ab_end: Option<f64>,
    geom: TimelineGeometry,
    t: ThemeTokens,
) -> (Option<AnyElement>, Vec<AnyElement>) {
    let range_fill = match (ab_start, ab_end) {
        (Some(a), Some(b))
            if geom.valid_dur && a.is_finite() && b.is_finite() && a >= 0. && b >= 0. =>
        {
            let lo = (a.min(b) / geom.duration).clamp(0., 1.) as f32;
            let hi = (a.max(b) / geom.duration).clamp(0., 1.) as f32;
            (hi > lo).then(|| {
                let mut fill = t.timeline_ab;
                fill.a = 0.28;
                div()
                    .absolute()
                    .top(px(geom.track_top))
                    .left(relative(lo))
                    .w(relative(hi - lo))
                    .h(px(geom.track))
                    .rounded(geom.track_radius)
                    .bg(fill)
                    .into_any_element()
            })
        }
        _ => None,
    };

    let marks = [ab_start, ab_end]
        .into_iter()
        .flatten()
        .filter(|time| geom.valid_dur && time.is_finite() && *time >= 0. && *time <= geom.duration)
        .map(|time| {
            let ratio = (time / geom.duration).clamp(0., 1.) as f32;
            let tick = div()
                .absolute()
                .top(px(geom.track_top - 3.))
                .w(px(AB_TICK_W))
                .h(px(geom.track + 6.))
                .bg(t.timeline_ab);
            match geom.track_w {
                Some(w) => tick.left(px(ab_tick_left_px(ratio, w))).into_any_element(),
                None => {
                    let shift = if ratio <= 0.001 {
                        0.
                    } else if ratio >= 0.999 {
                        -AB_TICK_W
                    } else {
                        -AB_TICK_W * 0.5
                    };
                    tick.left(relative(ratio)).ml(px(shift)).into_any_element()
                }
            }
        })
        .collect();

    (range_fill, marks)
}

fn render_chapter_marks(
    chapters: &[iris_core::player::Chapter],
    geom: TimelineGeometry,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    if !geom.valid_dur {
        return Vec::new();
    }
    chapters
        .iter()
        .filter(|c| c.time.is_finite() && c.time > 0.5 && c.time < geom.duration - 0.5)
        .map(|c| {
            let ratio = (c.time / geom.duration).clamp(0., 1.) as f32;
            div()
                .absolute()
                .top(px(geom.track_top - 1.))
                .left(relative(ratio))
                .w(px(CHAPTER_TICK_W))
                .h(px(geom.track + 2.))
                .bg(t.window_bg)
                .into_any_element()
        })
        .collect()
}

fn render_annotation_marks(
    annotations: Option<&iris_core::store::Annotations>,
    geom: TimelineGeometry,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    annotations
        .into_iter()
        .flat_map(|a| a.markers.values())
        .filter(|marker| marker.position_ms as f64 / 1000. <= geom.duration)
        .map(|marker| {
            div()
                .absolute()
                .top(px(geom.track_top - 2.))
                .left(relative(
                    (marker.position_ms as f64 / 1000. / geom.duration) as f32,
                ))
                .w(px(MARKER_TICK_W))
                .h(px(geom.track + 4.))
                .bg(t.timeline_marker)
                .into_any_element()
        })
        .collect()
}

fn render_hover_preview_bubble(
    m: &WindowShell,
    annotations: Option<&iris_core::store::Annotations>,
    geom: TimelineGeometry,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    if !geom.active || !geom.valid_dur {
        return None;
    }
    let b = m.chrome.probes.progress_bounds.get()?;
    let p = m.chrome.mouse_pos?;
    let width = f32::from(b.size.width);
    if !width.is_finite() || width <= 0. {
        return None;
    }
    let session = m.playback_view();
    let state = session.state();
    let x = f32::from(p.x - b.origin.x).clamp(0., width);
    let hover_t = x as f64 / width as f64 * geom.duration;
    let loc = m.ui_locale();
    let chapter_title = session
        .chapter_index_at(hover_t)
        .map(|(ix, c)| super::super::strings::chrome::chapter_title(loc, ix, &c.title));
    let chapter_title = match (m.highlight_preview(hover_t), chapter_title) {
        (Some(peak), Some(chapter)) => Some(format!("{peak} · {chapter}")),
        (peak, chapter) => peak.or(chapter),
    };
    let marker_label = annotations.and_then(|a| {
        nearest_time_marker_label(a.markers.values(), hover_t, geom.duration, width, loc)
    });
    let preview_image = (session.kind() == Some(Kind::Video) && !state.is_live)
        .then(|| session.current())
        .flatten()
        .and_then(|path| {
            let bucket = iris_core::player::quantize_preview_secs(hover_t, geom.duration);
            m.cached_timeline_preview(path, bucket)
        })
        .or_else(|| {
            if session.current().is_none()
                && !m.settings().privacy_mode
                && m.settings().timeline_curve
            {
                m.timeline_curve.peak_frame(hover_t)
            } else {
                None
            }
        });
    let preview_card = preview_image.and_then(|image| {
        let sz = image.size(0);
        let avail_w = PREVIEW_MAX_W.min((width - 12.).max(0.));
        let (card_w, card_h) = preview_card_size(
            i32::from(sz.width),
            i32::from(sz.height),
            avail_w,
            PREVIEW_MAX_H,
        )?;
        Some((image, card_w, card_h))
    });
    let base_max_box: f32 = match (marker_label.is_some(), chapter_title.is_some()) {
        (true, true) => 280.,
        (true, false) | (false, true) => 220.,
        (false, false) => (72. * t.ui_scale).ceil().max(64.),
    };
    let max_box = base_max_box.max(preview_card.as_ref().map_or(0., |(_, w, _)| w + 4.));
    let (left, box_w, align) = timeline_bubble_layout(x, width, max_box)?;
    let fonts = ThemeFonts::of(cx);
    let bubble_wrap = div().absolute().left(px(left)).w(px(box_w)).flex();
    let bubble_wrap = match align {
        BubbleAlign::Start => bubble_wrap.justify_start(),
        BubbleAlign::Center => bubble_wrap.justify_center(),
        BubbleAlign::End => bubble_wrap.justify_end(),
    };
    let has_both_labels = marker_label.is_some() && chapter_title.is_some();
    let marker_max_w = if has_both_labels {
        (box_w * 0.42).max(48.)
    } else {
        (box_w - 64.).max(48.)
    };
    let pill = div()
        .min_h(t.control_h_sm)
        .max_w(px(box_w))
        .px(px(BUBBLE_PAD_X))
        .overflow_hidden()
        .flex()
        .items_center()
        .gap(px(BUBBLE_PAD_X))
        .rounded(t.radius_md)
        .bg(t.panel)
        .border_1()
        .border_color(t.line_strong)
        .font_family(fonts.mono)
        .text_size(t.text_sm)
        .text_color(t.text)
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .child(format_time(hover_t)),
        )
        .when_some(marker_label, |d, lbl| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(SPACE_XS))
                    .min_w_0()
                    .max_w(px(marker_max_w))
                    .overflow_hidden()
                    .child(
                        div()
                            .size(px(MARKER_DOT_SIZE))
                            .flex_none()
                            .rounded_full()
                            .bg(t.timeline_marker),
                    )
                    .child(
                        ellipsis_text(lbl)
                            .font_family(fonts.ui.clone())
                            .text_size(t.text_xs)
                            .text_color(t.timeline_marker),
                    ),
            )
        })
        .when_some(chapter_title, |d, ch| {
            d.child(
                ellipsis_text(ch)
                    .font_family(fonts.ui)
                    .text_size(t.text_xs)
                    .text_color(t.text_dim),
            )
        });
    let content = if let Some((image, card_w, card_h)) = preview_card {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let sample = m
            .video_preview
            .debug_hover_bucket(image.id)
            .map(|sec| (image.id, sec));
        let thumb_box = div()
            .w(px(card_w.min(box_w)))
            .h(px(card_h))
            .rounded(t.radius_md)
            .overflow_hidden()
            .bg(t.window_bg)
            .border_1()
            .border_color(t.line_strong)
            .child(
                gpui::img(image)
                    .size_full()
                    .object_fit(gpui::ObjectFit::Contain),
            );
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let thumb_box = {
            let painted = m.chrome.probes.preview_painted.clone();
            thumb_box.relative().child(
                canvas(|_, _, _| (), move |_, _, _, _| painted.set(sample))
                    .absolute()
                    .inset_0()
                    .size_full(),
            )
        };
        let col = div().max_w(px(box_w)).flex().flex_col().gap(px(SPACE_XS));
        let col = match align {
            BubbleAlign::Start => col.items_start(),
            BubbleAlign::Center => col.items_center(),
            BubbleAlign::End => col.items_end(),
        };
        col.child(thumb_box).child(pill).into_any_element()
    } else {
        pill.into_any_element()
    };
    Some(
        bubble_wrap
            .child(content)
            .bottom(px(geom.hit_h + SPACE_XS))
            .into_any_element(),
    )
}

fn render_curve_playhead(
    pct: f32,
    height: f32,
    geom: TimelineGeometry,
    t: ThemeTokens,
) -> impl IntoElement {
    let radius = if geom.active { ACTIVE_RADIUS } else { 3.75 };
    div()
        .absolute()
        .left(relative(pct))
        .ml(px(-radius))
        .top(px(geom.curve_bottom - height - radius))
        .size(px(radius * 2.))
        .rounded_full()
        .border_2()
        .border_color(t.timeline_fill)
        .bg(gpui::white())
}

fn render_playhead(pct: f32, geom: TimelineGeometry, t: ThemeTokens) -> AnyElement {
    let (thumb_w, thumb_h, thumb_r) = pill_thumb_geometry(t, geom.active);
    div()
        .absolute()
        .top(px(geom.track_top + geom.track * 0.5 - thumb_h * 0.5))
        .left(relative(pct))
        .ml(px(-thumb_w * 0.5))
        .w(px(thumb_w))
        .h(px(thumb_h))
        .rounded(thumb_r)
        .bg(t.timeline_fill)
        .into_any_element()
}

pub(super) fn render_timeline(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> AnyElement {
    let m = model.read(cx);
    let session = m.playback_view();
    let state = session.state();
    let slot = m.chrome.probes.progress_bounds.clone();
    let track_radius = pill_track_radius(t);

    let curve_enabled = m.settings().timeline_curve;

    if state.is_live {
        return render_live_timeline(slot, track_radius, curve_enabled, t);
    }

    let duration = state.duration;
    let valid_dur = duration.is_finite() && duration > 0.;
    let (pct, buf_pct) = timeline_ratios(
        m.chrome.scrub.seek_preview_ratio,
        state.time_pos,
        state.cache_end,
        duration,
    );
    let active = valid_dur && (m.chrome.scrub.timeline_hover || m.chrome.scrub.seeking);
    let sprites = (curve_enabled && valid_dur)
        .then(|| m.timeline_curve.sprites())
        .flatten();
    let track = if sprites.is_some() {
        CURVE_BASE_H
    } else if active {
        TRACK_ACTIVE_H
    } else {
        TRACK_REST_H
    };
    let geom = TimelineGeometry {
        hit_h: timeline_hit_height(curve_enabled),
        curve_bottom: track_center(curve_enabled) + CURVE_BASE_H * 0.5,
        track,
        track_top: track_center(curve_enabled) - track * 0.5,
        track_radius,
        track_w: m
            .chrome
            .probes
            .progress_bounds
            .get()
            .map(|b| f32::from(b.size.width))
            .filter(|w| w.is_finite() && *w > AB_TICK_W),
        duration,
        valid_dur,
        active,
    };

    let (ab_range_fill, ab_marks) = render_ab_overlay(state.ab_start, state.ab_end, geom, t);
    let chapter_marks = render_chapter_marks(&state.chapters, geom, t);
    let annotations = session
        .current_media_uri()
        .filter(|_| session.may_share_current_identity() && valid_dur)
        .and_then(|uri| m.catalog().store().annotations(&uri));
    let annotation_marks = render_annotation_marks(annotations, geom, t);
    let watched = m.catalog().store().watched().filter(|_| {
        valid_dur
            && !m.settings().privacy_mode
            && m.settings().resume_playback
            && !m.media_load_pending()
    });
    let hover_cursor_x = active
        .then(|| {
            let b = m.chrome.probes.progress_bounds.get()?;
            let p = m.chrome.mouse_pos?;
            let width = f32::from(b.size.width);
            if !width.is_finite() || width <= 2. {
                return None;
            }
            Some(f32::from(p.x - b.origin.x).clamp(0., width))
        })
        .flatten();
    let label = render_hover_preview_bubble(m, annotations, geom, t, cx);
    let cursor_bottom = geom.track_top + geom.track + 2.;
    let curve = sprites.map(|sprites| render_curve(sprites, watched.copied(), geom));
    // The hover line crosses the curve so a peak can be aimed at directly.
    let crest = curve
        .as_ref()
        .and_then(|_| m.timeline_curve.crest_height(pct));
    let cursor_top = if curve.is_some() {
        geom.curve_bottom - CURVE_MAX_H
    } else {
        geom.track_top - 2.
    };
    let plugin_ranges = super::super::plugin_runtime::timeline::plugin_timeline_ranges(
        model,
        duration,
        geom.track_top + geom.track,
        geom.hit_h,
        t,
        cx,
    );

    timeline_shell("timeline", geom.hit_h)
        .when(valid_dur, |d| d.cursor_pointer())
        .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
        .on_hover(model_listener(model, |this, hovered: &bool, _, cx| {
            let dur = this.playback_view().state().duration;
            let next = *hovered && dur.is_finite() && dur > 0.;
            if this.chrome.scrub.timeline_hover != next {
                this.chrome.scrub.timeline_hover = next;
                if next && let Some(pos) = this.chrome.mouse_pos {
                    this.request_timeline_preview_at(pos.x, cx);
                }
                this.notify_ui(cx);
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, ev: &MouseDownEvent, _, cx| {
                let duration = this.playback_view().state().duration;
                if !duration.is_finite() || duration <= 0. {
                    return;
                }
                this.chrome.scrub.seek_preview_timeout = None;
                this.chrome.scrub.seeking = true;
                this.chrome.scrub.seek_dragged = false;
                this.chrome.scrub.last_seek_drag = Instant::now();
                this.reveal_dock(cx);
                let ratio = this.update_seek_preview(ev.position.x);
                this.request_timeline_preview_at(ev.position.x, cx);
                // Video commits exactly on release. Starting an accurate
                // decode on press would race the first keyframe drag move.
                if this.playback_view().kind() != Some(Kind::Video)
                    && let Some(ratio) = ratio
                {
                    this.seek_to_ratio(ratio, true);
                }
                cx.stop_propagation();
                this.notify_ui(cx);
            }),
        )
        .child(
            canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        )
        .map(|shell| match curve {
            Some(shape) => shell.child(shape),
            None => {
                let watched_marks =
                    watched
                        .into_iter()
                        .flat_map(|bits| bits.ranges())
                        .map(|(start, end)| {
                            div()
                                .absolute()
                                .top(px(track_center(curve_enabled) + 4.))
                                .left(relative(start))
                                .w(relative(end - start))
                                .h(px(1.))
                                .rounded_full()
                                .bg(t.timeline_marker)
                        });
                shell
                    .child(
                        div()
                            .absolute()
                            .top(px(geom.track_top))
                            .left_0()
                            .right_0()
                            .h(px(geom.track))
                            .rounded(geom.track_radius)
                            .bg(t.timeline_track),
                    )
                    .when(buf_pct > 0., |d| {
                        d.child(
                            div()
                                .absolute()
                                .top(px(geom.track_top))
                                .left_0()
                                .w(relative(buf_pct))
                                .h(px(geom.track))
                                .rounded(geom.track_radius)
                                .bg(t.timeline_buffer),
                        )
                    })
                    .child(
                        div()
                            .absolute()
                            .top(px(geom.track_top))
                            .left_0()
                            .w(relative(pct))
                            .h(px(geom.track))
                            .rounded(geom.track_radius)
                            .bg(t.timeline_fill),
                    )
                    .children(watched_marks)
            }
        })
        .children(chapter_marks)
        .children(plugin_ranges)
        .children(annotation_marks)
        .children(ab_range_fill)
        .children(ab_marks)
        .when_some(hover_cursor_x, |d, hx| {
            d.child(
                div()
                    .absolute()
                    .top(px(cursor_top))
                    .left(px((hx - 1.).max(0.)))
                    .w(px(HOVER_CURSOR_W))
                    .h(px(cursor_bottom - cursor_top))
                    .bg(t.text_muted),
            )
        })
        .when(valid_dur, |d| {
            if let Some(height) = crest {
                d.child(render_curve_playhead(pct, height, geom, t))
            } else {
                d.child(render_playhead(pct, geom, t))
            }
        })
        .children(label)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::px;
    use iris_api::UiThemeSpec;
    use iris_core::store::TimeMarker;

    use super::{
        BubbleAlign, CURVE_MAX_H, TRACK_ACTIVE_H, TRACK_REST_H, ab_tick_left_px,
        nearest_time_marker_label, pick_adjacent_marker, pill_thumb_geometry, pill_track_radius,
        preview_card_size, timeline_bubble_layout, timeline_hit_height, timeline_ratios,
        track_center,
    };
    use crate::theme::ThemeTokens;

    #[test]
    fn pill_timeline_rounding_respects_sharp_direction_c_and_rounded_plugin_themes() {
        let sharp = ThemeTokens::resolve("graphite", None);
        assert_eq!(pill_track_radius(sharp), px(1.));
        assert_eq!(pill_thumb_geometry(sharp, false), (4., 10., px(1.)));
        assert_eq!(pill_thumb_geometry(sharp, true), (6., 12., px(1.)));

        let rounded_spec = UiThemeSpec {
            corner_radius: Some(12.),
            ..Default::default()
        };
        let rounded = ThemeTokens::resolve("graphite", Some(&rounded_spec));
        assert_eq!(pill_track_radius(rounded), px(99.));
        assert_eq!(pill_thumb_geometry(rounded, false), (10., 10., px(99.)));
        assert_eq!(pill_thumb_geometry(rounded, true), (12., 12., px(99.)));
    }

    #[test]
    fn curve_and_playhead_fit_within_the_seek_target() {
        let baseline = track_center(true) + super::CURVE_BASE_H * 0.5;
        assert_eq!(baseline - CURVE_MAX_H, super::ACTIVE_RADIUS);
        assert!(track_center(true) + 5. <= timeline_hit_height(true));
        for h in [TRACK_REST_H, TRACK_ACTIVE_H] {
            assert!(track_center(false) + h * 0.5 + 4. <= timeline_hit_height(false));
        }
        assert_eq!(track_center(false), 9.);
    }

    #[test]
    fn ab_ticks_and_bubble_layout_stay_centered_and_clamped_within_track_bounds() {
        assert_eq!(ab_tick_left_px(0.0, 400.), 0.0);
        assert_eq!(ab_tick_left_px(0.5, 400.), 198.5);
        assert_eq!(ab_tick_left_px(1.0, 400.), 397.0);
        assert_eq!(ab_tick_left_px(f32::NAN, 400.), 0.0);
        assert_eq!(ab_tick_left_px(0.5, 2.0), 0.0);

        // Narrow 64px timeline clamps box_w to width - 8 = 56px without overflowing.
        let (left, box_w, align) = timeline_bubble_layout(32., 64., 72.).unwrap();
        assert_eq!(box_w, 56.);
        assert_eq!(left, 4.);
        assert_eq!(align, BubbleAlign::Center);

        // Wide timeline aligns near left/right edges so short timestamps aren't pushed inward.
        let (l_edge, bw_edge, a_edge) = timeline_bubble_layout(4., 800., 72.).unwrap();
        assert_eq!((l_edge, bw_edge, a_edge), (0., 72., BubbleAlign::Start));
        let (r_edge, bw_r, a_r) = timeline_bubble_layout(796., 800., 72.).unwrap();
        assert_eq!((r_edge, bw_r, a_r), (728., 72., BubbleAlign::End));
        let (mid, bw_m, a_m) = timeline_bubble_layout(400., 800., 72.).unwrap();
        assert_eq!((mid, bw_m, a_m), (364., 72., BubbleAlign::Center));
        assert!(timeline_bubble_layout(10., 4., 72.).is_none());
    }

    #[test]
    fn timeline_ratios_guard_non_finite_inputs_and_decouple_cache_end_from_time_pos() {
        assert_eq!(
            timeline_ratios(Some(f32::NAN), 10., Some(15.), 100.),
            (0.1, 0.15)
        );
        // Absolute `cache_end` stays rock-steady as `time_pos` ticks independently (no jitter).
        assert_eq!(timeline_ratios(None, 10., Some(30.), 100.), (0.1, 0.3));
        assert_eq!(timeline_ratios(None, 10.4, Some(30.), 100.), (0.104, 0.3));
        assert_eq!(timeline_ratios(None, 29.9, Some(30.), 100.), (0.299, 0.3));
        // Non-finite `time_pos` does not wipe a valid buffered bar; invalid `cache_end` yields 0.
        assert_eq!(timeline_ratios(None, f64::NAN, Some(15.), 100.), (0., 0.15));
        assert_eq!(timeline_ratios(None, 10., None, 100.), (0.1, 0.));
        assert_eq!(timeline_ratios(None, 10., Some(0.), 100.), (0.1, 0.));
        assert_eq!(timeline_ratios(None, 10., Some(-5.), 100.), (0.1, 0.));
        assert_eq!(
            timeline_ratios(None, 10., Some(f64::INFINITY), 100.),
            (0.1, 0.)
        );
        assert_eq!(timeline_ratios(None, 10., Some(f64::NAN), 100.), (0.1, 0.));
        assert_eq!(
            timeline_ratios(None, 10., Some(15.), f64::INFINITY),
            (0., 0.)
        );
        assert_eq!(timeline_ratios(None, 10., Some(15.), f64::NAN), (0., 0.));
        assert_eq!(timeline_ratios(Some(1.5), 10., Some(150.), 100.), (1., 1.));
    }

    #[test]
    fn nearest_time_marker_and_adjacent_stepping_handle_tolerances() {
        let markers = [
            TimeMarker {
                id: "m1".into(),
                position_ms: 10_000,
                label: "开场重点".into(),
                color: None,
            },
            TimeMarker {
                id: "m2".into(),
                position_ms: 45_000,
                label: "  ".into(),
                color: None,
            },
        ];
        use iris_core::locale::UiLocale;
        assert_eq!(
            nearest_time_marker_label(markers.iter(), 10.4, 100., 800., UiLocale::ZhHans)
                .as_deref(),
            Some("开场重点")
        );
        assert_eq!(
            nearest_time_marker_label(markers.iter(), 45.2, 100., 800., UiLocale::ZhHans)
                .as_deref(),
            Some("标记")
        );
        assert_eq!(
            nearest_time_marker_label(markers.iter(), 45.2, 100., 800., UiLocale::En).as_deref(),
            Some("Marker")
        );
        assert_eq!(
            nearest_time_marker_label(markers.iter(), 25.0, 100., 800., UiLocale::ZhHans),
            None
        );

        let sorted = [(10.0, "A".into()), (30.0, "B".into()), (60.0, "C".into())];
        assert_eq!(
            pick_adjacent_marker(&sorted, 5.0, true),
            Some((10.0, "A".into()))
        );
        assert_eq!(
            pick_adjacent_marker(&sorted, 10.2, true),
            Some((30.0, "B".into()))
        );
        assert_eq!(pick_adjacent_marker(&sorted, 60.0, true), None);
        assert_eq!(
            pick_adjacent_marker(&sorted, 30.2, false),
            Some((10.0, "A".into()))
        );
        assert_eq!(pick_adjacent_marker(&sorted, 10.2, false), None);
    }

    #[test]
    fn preview_card_size_fits_aspect_ratio_and_clamps_narrow_windows() {
        assert_eq!(preview_card_size(240, 135, 160., 90.), Some((160., 90.)));
        assert_eq!(preview_card_size(240, 120, 160., 90.), Some((160., 80.)));
        assert_eq!(preview_card_size(240, 426, 160., 90.), Some((51., 90.)));
        assert_eq!(preview_card_size(240, 135, 112., 90.), Some((112., 63.)));
        assert_eq!(preview_card_size(0, 135, 160., 90.), None);
        assert_eq!(preview_card_size(240, -1, 160., 90.), None);
        assert_eq!(preview_card_size(240, 135, 10., 90.), None);
        assert_eq!(preview_card_size(240, 135, f32::NAN, 90.), None);
    }
}
