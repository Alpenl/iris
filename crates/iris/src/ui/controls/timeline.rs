//! Scrubbable timeline: a thin bar or the loudness curve, split at chapters, with markers,
//! the A-B range and a hover preview card.

use crate::ui::strings::feedback;
use std::time::Instant;

use gpui::{
    AnyElement, App, Bounds, ContentMask, Context, Corners, Entity, HoverListenerMode,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, Rgba,
    StatefulInteractiveElement, Styled, StyledImage, canvas, div, point, prelude::FluentBuilder,
    px, relative,
};
use iris_core::library::Kind;
use iris_core::player::format_time;
use iris_core::store::{AnnotationEdit, TimeMarker};

use super::super::WindowShell;
use super::super::kit::ellipsis_text;
use super::super::timeline_curve::{CURVE_ACTIVE_H, CURVE_BASE_H, CURVE_REST_H, CurveSprites};
use super::super::views::model_listener;
use crate::theme::{SPACE_SM, ThemeFonts, ThemeTokens};

const PREVIEW_CARD_W: f32 = 176.;
const PREVIEW_IMAGE_H: f32 = 98.;
const PREVIEW_CAPTION_H: f32 = 28.;
/// The bar stays level with the middle of the 20 px time labels beside it.
const TRACK_CENTER_FROM_BOTTOM: f32 = 10.;
const TIMELINE_MIN_W: f32 = 64.;
const TRACK_REST_H: f32 = 4.;
const TRACK_ACTIVE_H: f32 = 6.;
const CHAPTER_GAP_W: f32 = 2.;
const MARKER_SIZE: f32 = 3.;
const PLAYHEAD_W: f32 = 3.;
const PLAYHEAD_H: f32 = 12.;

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

/// Left edge and width of a hover card that follows `x` without leaving the timeline.
fn hover_card_span(x: f32, width: f32, wanted: f32) -> Option<(f32, f32)> {
    if !x.is_finite() || !width.is_finite() || width <= 0. {
        return None;
    }
    let w = wanted.min(width);
    Some(((x - w * 0.5).clamp(0., width - w), w))
}

fn pick_adjacent_marker<'a>(
    markers: impl Iterator<Item = &'a TimeMarker>,
    cur_pos: f64,
    next: bool,
) -> Option<(f64, String)> {
    let times = markers.map(|m| (m.position_ms as f64 / 1000., &m.label));
    // At equal times the first marker wins forward, the last backward.
    let (target, label) = if next {
        times
            .filter(|(time, _)| *time > cur_pos + 0.5)
            .min_by(|a, b| a.0.total_cmp(&b.0))
    } else {
        times
            .filter(|(time, _)| *time < cur_pos - 0.8)
            .max_by(|a, b| a.0.total_cmp(&b.0))
    }?;
    Some((target, label.clone()))
}

impl WindowShell {
    pub(in crate::ui) fn add_time_marker(&mut self, cx: &mut Context<Self>) {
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
            self.show_toast(feedback::cannot_mark_time(loc), cx);
            return;
        }
        if !can_share || !has_uri {
            self.show_toast(feedback::session_link_marker_unavailable(loc), cx);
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
        let loc = self.ui_locale();
        let Some(annotations) = uri
            .and_then(|u| self.catalog().store().annotations(&u))
            .filter(|a| !a.markers.is_empty())
        else {
            self.show_osd(
                loc.pick("当前媒体没有时间标记", "No time markers for this media"),
                cx,
            );
            return;
        };
        let Some((target, label)) =
            pick_adjacent_marker(annotations.markers.values(), cur_pos, next)
        else {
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
    /// Bottom edge of the bar or of the curve's base strip.
    bottom: f32,
    /// Height of the bar, or of the whole curve where it is loudest.
    height: f32,
    curve_h: Option<f32>,
    duration: f64,
}

impl TimelineGeometry {
    fn new(hit_h: f32, scale: f32, curve: bool, active: bool, duration: f64) -> Self {
        let center = hit_h - (TRACK_CENTER_FROM_BOTTOM * scale).round();
        let curve_h = curve.then_some(if active { CURVE_ACTIVE_H } else { CURVE_REST_H });
        // Growing under the pointer must not move the baseline of the curve.
        let (bottom, height) = match curve_h {
            Some(h) => (
                center + ((CURVE_BASE_H + CURVE_REST_H) * 0.5).floor(),
                CURVE_BASE_H + h,
            ),
            None => {
                let h = if active { TRACK_ACTIVE_H } else { TRACK_REST_H };
                (center + h * 0.5, h)
            }
        };
        Self {
            hit_h,
            bottom,
            height,
            curve_h,
            duration,
        }
    }

    fn seekable(self) -> bool {
        self.duration.is_finite() && self.duration > 0.
    }

    fn top(self) -> f32 {
        self.bottom - self.height
    }

    fn ratio(self, time: f64) -> Option<f32> {
        (self.seekable() && (0. ..=self.duration).contains(&time))
            .then(|| (time / self.duration) as f32)
    }
}

/// Paints the part left of `pct` in the played colour and the rest in the quiet one.
fn render_curve(
    sprites: CurveSprites,
    pct: f32,
    curve_h: f32,
    geom: TimelineGeometry,
    t: ThemeTokens,
) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            if bounds.size.width <= px(0.) {
                return;
            }
            let split = bounds.left() + bounds.size.width * pct;
            let floor = bounds.bottom() - px(CURVE_BASE_H);
            let shape = Bounds::from_corners(bounds.origin, point(bounds.right(), floor));
            for (image, color, left, right) in [
                (sprites.played, t.timeline_fill, bounds.left(), split),
                (sprites.rest, t.timeline_buffer, split, bounds.right()),
            ] {
                if right <= left {
                    continue;
                }
                let part =
                    Bounds::from_corners(point(left, bounds.top()), point(right, bounds.bottom()));
                window.with_content_mask(Some(ContentMask { bounds: part }), |window| {
                    let _ = window.paint_image(shape, shape, Corners::default(), image, 0, false);
                });
                window.paint_quad(gpui::fill(
                    Bounds::from_corners(point(left, floor), point(right, bounds.bottom())),
                    color,
                ));
            }
        },
    )
    .absolute()
    .left_0()
    .w_full()
    .top(px(geom.bottom - CURVE_BASE_H - curve_h))
    .h(px(CURVE_BASE_H + curve_h))
    .into_any_element()
}

fn timeline_shell(
    id: &'static str,
    hit_h: f32,
    slot: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .flex_1()
        .min_w(px(TIMELINE_MIN_W))
        .h(px(hit_h))
        .child(
            canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        )
}

fn bar(geom: TimelineGeometry) -> gpui::Div {
    div()
        .absolute()
        .left_0()
        .top(px(geom.top()))
        .h(px(geom.height))
}

/// Cuts the bar at every chapter start. `surface` is what shows through the gap.
fn render_chapter_gaps(
    times: impl Iterator<Item = f64>,
    geom: TimelineGeometry,
    surface: gpui::Rgba,
) -> Option<AnyElement> {
    let mut ratios = times
        .filter(|&time| time > 0.5 && time < geom.duration - 0.5)
        .filter_map(|time| geom.ratio(time))
        .peekable();
    ratios.peek()?;
    let ratios: Vec<f32> = ratios.collect();
    Some(
        canvas(
            |_, _, _| (),
            move |track, _, window, _| {
                let scale = window.scale_factor();
                for &ratio in &ratios {
                    window.paint_quad(gpui::fill(gap_bounds(track, scale, ratio), surface));
                }
            },
        )
        .absolute()
        .left_0()
        .w_full()
        .top(px(geom.top()))
        .h(px(geom.height))
        .into_any_element(),
    )
}

/// The gap ends at the chapter start and keeps whole device pixels, so every cut looks alike.
fn gap_bounds(track: Bounds<Pixels>, scale: f32, ratio: f32) -> Bounds<Pixels> {
    let end = (f32::from(track.left() + track.size.width * ratio) * scale).round();
    let width = (CHAPTER_GAP_W * scale).round();
    Bounds::from_corners(
        point(px((end - width) / scale), track.top()),
        point(px(end / scale), track.bottom()),
    )
}

/// Letters above both ends and a hairline between them. Point A alone shows its letter.
fn render_ab_range(
    start: Option<f64>,
    end: Option<f64>,
    geom: TimelineGeometry,
    t: ThemeTokens,
    cx: &App,
) -> Vec<AnyElement> {
    let (a, b) = (
        start.and_then(|v| geom.ratio(v)),
        end.and_then(|v| geom.ratio(v)),
    );
    let letter_bottom = geom.bottom - geom.curve_h.map_or(geom.height, |_| CURVE_BASE_H) - 2.;
    let mut out: Vec<AnyElement> = [("A", a), ("B", b)]
        .into_iter()
        .filter_map(|(letter, ratio)| {
            Some(
                div()
                    .absolute()
                    .left(relative(ratio?))
                    .ml(px(-4.))
                    .top(px(letter_bottom - 12.))
                    .font_family(ThemeFonts::of(cx).mono)
                    .text_size(t.text_xs)
                    .line_height(px(12.))
                    .text_color(t.timeline_ab)
                    .child(letter)
                    .into_any_element(),
            )
        })
        .collect();
    if let (Some(a), Some(b)) = (a, b)
        && a != b
    {
        out.push(
            div()
                .absolute()
                .left(relative(a.min(b)))
                .w(relative((a - b).abs()))
                .top(px(geom.bottom + 3.))
                .h(px(1.))
                .bg(t.timeline_ab)
                .into_any_element(),
        );
    }
    out
}

fn hover_position(m: &WindowShell, active: bool) -> Option<(f32, f32)> {
    if !active {
        return None;
    }
    let bounds = m.chrome.probes.progress_bounds.get()?;
    let width = f32::from(bounds.size.width);
    if !width.is_finite() || width <= 0. {
        return None;
    }
    let x = f32::from(m.chrome.mouse_pos?.x - bounds.origin.x).clamp(0., width);
    Some((x, width))
}

fn render_hover_preview_bubble(
    m: &WindowShell,
    (x, width): (f32, f32),
    annotations: Option<&iris_core::store::Annotations>,
    geom: TimelineGeometry,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    let session = m.playback_view();
    let hover_t = x as f64 / width as f64 * geom.duration;
    let loc = m.ui_locale();
    let chapter_title = session
        .chapter_index_at(hover_t)
        .map(|(ix, c)| super::super::strings::chrome::chapter_title(loc, ix, &c.title));
    let chapter_title = match (m.highlight_preview(hover_t), chapter_title) {
        (Some(peak), Some(chapter)) => Some(format!("{chapter} · {peak}")),
        (peak, chapter) => peak.or(chapter),
    };
    let marker_label = annotations.and_then(|a| {
        nearest_time_marker_label(a.markers.values(), hover_t, geom.duration, width, loc)
    });
    let preview_image = (session.kind() == Some(Kind::Video))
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
    let caption = match (chapter_title, marker_label) {
        (Some(chapter), Some(marker)) => Some(format!("{marker} · {chapter}")),
        (chapter, marker) => chapter.or(marker),
    };
    let wanted = if preview_image.is_some() || caption.is_some() {
        PREVIEW_CARD_W
    } else {
        // Room for `00:00:00` between the two side paddings.
        f32::from(t.text_sm) * 5. + 18.
    };
    let (left, card_w) = hover_card_span(x, width, wanted)?;
    let image = preview_image.map(|image| {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let sample = m
            .video_preview
            .debug_hover_bucket(image.id)
            .map(|sec| (image.id, sec));
        let frame = div()
            .w_full()
            .h(px(PREVIEW_IMAGE_H))
            .overflow_hidden()
            .bg(t.window_bg)
            .child(
                gpui::img(image)
                    .size_full()
                    .object_fit(gpui::ObjectFit::Contain),
            );
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let frame = {
            let painted = m.chrome.probes.preview_painted.clone();
            frame.relative().child(
                canvas(|_, _, _| (), move |_, _, _, _| painted.set(sample))
                    .absolute()
                    .inset_0()
                    .size_full(),
            )
        };
        frame
    });
    let fonts = ThemeFonts::of(cx);
    Some(
        div()
            .absolute()
            .left(px(left))
            .w(px(card_w))
            .bottom(px(geom.hit_h - geom.top() + 7.))
            .overflow_hidden()
            .rounded(t.radius_md)
            .bg(t.panel)
            .border_1()
            .border_color(t.line_strong)
            .children(image)
            .child(
                div()
                    .h(px((PREVIEW_CAPTION_H * t.ui_scale).round()))
                    .px(px(SPACE_SM))
                    .flex()
                    .items_center()
                    .gap(px(SPACE_SM))
                    .text_size(t.text_sm)
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .font_family(fonts.mono)
                            .text_color(t.text)
                            .child(format_time(hover_t)),
                    )
                    .when_some(caption, |d, caption| {
                        d.child(
                            ellipsis_text(caption)
                                .font_family(fonts.ui)
                                .text_color(t.text_muted),
                        )
                    }),
            )
            .into_any_element(),
    )
}

pub(super) fn render_timeline(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> AnyElement {
    let m = model.read(cx);
    let session = m.playback_view();
    let state = session.state();
    let slot = m.chrome.probes.progress_bounds.clone();
    let hit_h = super::timeline_row_height(t.ui_scale);

    if state.is_live {
        let geom = TimelineGeometry::new(hit_h, t.ui_scale, false, false, 0.);
        return timeline_shell("timeline-live", hit_h, slot)
            .child(bar(geom).right_0().bg(t.timeline_fill))
            .into_any_element();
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
    let sprites = (m.settings().timeline_curve && valid_dur)
        .then(|| m.timeline_curve.sprites())
        .flatten();
    let geom = TimelineGeometry::new(hit_h, t.ui_scale, sprites.is_some(), active, duration);
    let curve = sprites
        .zip(geom.curve_h)
        .map(|(sprites, curve_h)| render_curve(sprites, pct, curve_h, geom, t));

    let surface = Rgba {
        a: 1.,
        ..if t.dock_bg.a < 0.99 {
            t.panel
        } else {
            t.dock_bg
        }
    };
    let chapter_gaps = render_chapter_gaps(state.chapters.iter().map(|c| c.time), geom, surface);
    let annotations = session
        .current_media_uri()
        .filter(|_| session.may_share_current_identity() && valid_dur)
        .and_then(|uri| m.catalog().store().annotations(&uri));
    let markers: Vec<AnyElement> = annotations
        .iter()
        .flat_map(|a| a.markers.values())
        .filter_map(|marker| {
            let ratio = geom.ratio(marker.position_ms as f64 / 1000.)?;
            let height = match (geom.curve_h, m.timeline_curve.level(ratio)) {
                (Some(curve_h), Some(level)) => CURVE_BASE_H + curve_h * level,
                _ => geom.height,
            };
            Some(
                div()
                    .absolute()
                    .left(relative(ratio))
                    .ml(px(-1.))
                    .top(px((geom.bottom - height - 3. - MARKER_SIZE).max(0.)))
                    .size(px(MARKER_SIZE))
                    .bg(t.timeline_marker)
                    .into_any_element(),
            )
        })
        .collect();
    let ab_range = render_ab_range(state.ab_start, state.ab_end, geom, t, cx);
    let hover = hover_position(m, active);
    let hover_x = hover.filter(|(_, w)| *w > 2.).map(|(x, _)| x);
    let label =
        hover.and_then(|point| render_hover_preview_bubble(m, point, annotations, geom, t, cx));
    // Vertical extent shared by the playhead and the line under the pointer.
    let (head_top, head_h) = if curve.is_some() {
        (geom.top(), geom.height + 2.)
    } else {
        (geom.bottom - (geom.height + PLAYHEAD_H) * 0.5, PLAYHEAD_H)
    };
    let plugin_ranges = super::super::plugin_runtime::timeline::plugin_timeline_ranges(
        model,
        duration,
        geom.bottom,
        geom.hit_h,
        t,
        cx,
    );

    timeline_shell("timeline", geom.hit_h, slot)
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
        .map(|shell| match curve {
            Some(shape) => shell.child(shape),
            None => shell
                .child(bar(geom).right_0().bg(t.timeline_track))
                .when(buf_pct > 0., |d| {
                    d.child(bar(geom).w(relative(buf_pct)).bg(t.timeline_buffer))
                })
                .child(bar(geom).w(relative(pct)).bg(t.timeline_fill)),
        })
        .children(chapter_gaps)
        .children(plugin_ranges)
        .children(markers)
        .children(ab_range)
        .when_some(hover_x, |d, x| {
            d.child(
                div()
                    .absolute()
                    .top(px(head_top))
                    .left(px(x))
                    .w(px(1.))
                    .h(px(head_h))
                    .bg(t.text),
            )
        })
        .when(valid_dur, |d| {
            d.child(
                div()
                    .absolute()
                    .left(relative(pct))
                    .ml(px(-1.))
                    .top(px(head_top))
                    .w(px(PLAYHEAD_W))
                    .h(px(head_h))
                    .bg(t.timeline_fill),
            )
        })
        .children(label)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::px;
    use iris_core::store::TimeMarker;

    use super::{
        CURVE_ACTIVE_H, CURVE_BASE_H, TimelineGeometry, gap_bounds, hover_card_span,
        nearest_time_marker_label, pick_adjacent_marker, timeline_ratios,
    };

    #[test]
    fn the_bar_and_the_curve_grow_without_moving_and_stay_inside_the_row() {
        for scale in [1., 13. / 12., 15. / 12., 17. / 12.] {
            let hit_h = crate::ui::controls::timeline_row_height(scale);
            let geom = |curve, active| TimelineGeometry::new(hit_h, scale, curve, active, 60.);
            let (rest, active) = (geom(true, false), geom(true, true));
            assert_eq!(rest.bottom, active.bottom);
            assert_eq!(active.height, CURVE_BASE_H + CURVE_ACTIVE_H);
            assert!(active.top() >= 0. && active.bottom + 2. <= hit_h);
            let (rest, active) = (geom(false, false), geom(false, true));
            assert_eq!(
                rest.top() + rest.height * 0.5,
                active.top() + active.height * 0.5
            );
        }
        let geom = TimelineGeometry::new(26., 1., false, false, 60.);
        assert_eq!(geom.ratio(30.), Some(0.5));
        assert_eq!(geom.ratio(61.), None);
        assert_eq!(geom.ratio(f64::NAN), None);
        assert_eq!(
            TimelineGeometry::new(26., 1., false, false, f64::INFINITY).ratio(1.),
            None
        );
    }

    #[test]
    fn chapter_gaps_keep_whole_device_pixels() {
        use gpui::{Bounds, point, size};
        let track = Bounds::new(point(px(5.), px(5.)), size(px(407.5), px(4.)));
        for scale in [1., 1.25, 1.5, 2.] {
            for ratio in [0.1, 0.25, 0.333, 0.9] {
                let gap = gap_bounds(track, scale, ratio);
                let width = f32::from(gap.size.width) * scale;
                assert!((width - (2. * scale).round()).abs() < 1e-2);
            }
        }
    }

    #[test]
    fn the_hover_card_follows_the_pointer_inside_the_timeline() {
        assert_eq!(hover_card_span(400., 800., 176.), Some((312., 176.)));
        assert_eq!(hover_card_span(4., 800., 176.), Some((0., 176.)));
        assert_eq!(hover_card_span(796., 800., 176.), Some((624., 176.)));
        assert_eq!(hover_card_span(30., 64., 176.), Some((0., 64.)));
        assert_eq!(hover_card_span(f32::NAN, 800., 176.), None);
        assert_eq!(hover_card_span(4., 0., 176.), None);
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

        let unordered =
            [(60, "C"), (30, "B"), (10, "A"), (30, "D")].map(|(time, label)| TimeMarker {
                id: label.into(),
                position_ms: time * 1000,
                label: label.into(),
                color: None,
            });
        let step = |pos, next| pick_adjacent_marker(unordered.iter(), pos, next);
        assert_eq!(step(30.8, false), Some((10., "A".into())));
        assert_eq!(step(30.9, false), Some((30., "D".into())));
        assert_eq!(step(29.5, true), Some((60., "C".into())));
        assert_eq!(step(5.0, true), Some((10.0, "A".into())));
        assert_eq!(step(10.2, true), Some((30.0, "B".into())));
        assert_eq!(step(60.0, true), None);
        assert_eq!(step(30.2, false), Some((10.0, "A".into())));
        assert_eq!(step(10.2, false), None);
    }
}
