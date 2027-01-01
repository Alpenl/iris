//! Batch the visible marks on one canvas instead of mounting thousands of
//! controls. Data and hit tests use the same timestamps at both scales.
use super::{
    Desktop,
    curve::{CURVE_BASELINE_Y, Curve},
    scale::watched_span,
    scrub::Scale,
};
use crate::ui::kit::tokens::{TIMELINE_HIT_H, ThemeTokens, rgb_opaque, with_alpha};
use gpui::{
    Bounds, ContentMask, Context, PathBuilder, Pixels, Rgba, Window, canvas, fill, point,
    prelude::*, px, relative, size,
};
use iris_app::{
    AbLoop, State,
    resume::{ColorLabel, Markers, Watched},
};
use iris_media::TimelineInfo;
use std::{rc::Rc, sync::Arc, time::Duration};

const AB_TICK_W: f32 = 3.;
const MARKER_TICK_W: f32 = 2.;
const NOTE_TICK_W: f32 = 2.;
const NOTE_TICK_H: f32 = 8.;
const CHAPTER_TICK_W: f32 = 1.;
const RAIL_CENTER_Y: f32 = TIMELINE_HIT_H * 0.5;
const CURVE_SAMPLES: usize = 256;

#[derive(Clone)]
pub(super) struct Rail {
    pub curve: Option<Curve>,
    tokens: ThemeTokens,
    duration: Duration,
    ab_loop: AbLoop,
    info: Option<Arc<TimelineInfo>>,
    current: Option<usize>,
    chapters_valid: bool,
    watched: Option<Watched>,
    pub notes: Option<Rc<Markers>>,
    /// Moments that the open note points at.
    moments: Vec<Duration>,
}

impl Desktop {
    fn timeline_curve(&self, state: State, cx: &Context<Self>) -> Option<Curve> {
        if !self.appearance.timeline_curve() || state.still_image {
            return None;
        }
        let (load, scene, highlights) = self.timeline.highlights.as_ref()?;
        let target = self.current_media()?;
        if target.load != *load
            || target.media != scene.key
            || scene.live
            || self.media.as_ref()?.id() != *load
            || state.duration?.as_millis() != u128::from(scene.duration_ms)
        {
            return None;
        }
        self.plugin_center.read(cx).inspect(|index, sessions| {
            let samples = highlights.samples_if_current(index, sessions, *scene)?;
            Curve::checked(samples)
        })?
    }

    pub(super) fn rail(&self, state: State, cx: &Context<Self>) -> Rail {
        let watched = self
            .current_progress()
            .and_then(|target| self.tracking.as_ref()?.progress(&self.player, target))
            .filter(|progress| Some(progress.duration) == state.duration)
            .map(|progress| progress.watched);
        let info = self.timeline.info.clone();
        let chapters_valid = info.as_ref().is_some_and(|info| {
            !info.chapters.is_empty()
                && state.chapter.is_none_or(|c| c.count == info.chapters.len())
        });
        Rail {
            curve: self.timeline_curve(state, cx),
            tokens: self.workspace_appearance(cx).tokens(),
            duration: state.duration.unwrap_or_default(),
            ab_loop: state.ab_loop,
            info,
            current: state.chapter.map(|c| c.ordinal),
            chapters_valid,
            watched,
            notes: self.timeline_notes(),
            moments: self.notes.moments().to_vec(),
        }
    }
}

/// Theme-adaptive marker color that stays crisp on both dark and light tracks
/// as well as over the orange progress fill.
pub(super) fn marker_color(label: Option<ColorLabel>, t: ThemeTokens) -> Rgba {
    let hex = if t.is_light {
        match label {
            Some(ColorLabel::Red) => 0xd93842,
            Some(ColorLabel::Orange) => 0xd45b00,
            Some(ColorLabel::Blue) => 0x1d72cc,
            Some(ColorLabel::Green) => 0x1d8f56,
            Some(ColorLabel::Purple) => 0x7a4fd4,
            Some(ColorLabel::Gray) => 0x646d7a,
            Some(ColorLabel::Yellow) | None => 0xc48a00,
        }
    } else {
        match label {
            Some(ColorLabel::Red) => 0xf17278,
            Some(ColorLabel::Orange) => 0xff9349,
            Some(ColorLabel::Blue) => 0x65b9ff,
            Some(ColorLabel::Green) => 0x5dd998,
            Some(ColorLabel::Purple) => 0xb493ff,
            Some(ColorLabel::Gray) => 0xb4bdca,
            Some(ColorLabel::Yellow) | None => 0xf3c95a,
        }
    };
    rgb_opaque(hex)
}

fn ab_tick_left(ratio: f32, width: f32) -> f32 {
    if !ratio.is_finite() || !width.is_finite() || width <= AB_TICK_W {
        return 0.;
    }
    (ratio.clamp(0., 1.) * width - AB_TICK_W * 0.5).clamp(0., width - AB_TICK_W)
}

fn ab_endpoints(ab_loop: AbLoop) -> [Option<Duration>; 2] {
    match ab_loop {
        AbLoop::Off => [None, None],
        AbLoop::Start(start) => [Some(start), None],
        AbLoop::Range { start, end } => [Some(start), Some(end)],
    }
}

impl Rail {
    fn build_curve_paths(
        curve: &Curve,
        bounds: Bounds<Pixels>,
        slice: std::ops::RangeInclusive<usize>,
    ) -> (Option<gpui::Path>, Option<gpui::Path>) {
        let width = f32::from(bounds.size.width);
        let lo = *slice.start();
        let hi = (*slice.end()).min(CURVE_SAMPLES - 1);
        if lo >= hi {
            return (None, None);
        }
        let inv = 1. / (CURVE_SAMPLES - 1) as f32;
        let at = |index: usize| {
            point(
                bounds.origin.x + px(width * (index as f32 * inv)),
                bounds.origin.y + px(curve.crest_at(index)),
            )
        };
        let baseline_y = bounds.origin.y + px(CURVE_BASELINE_Y);

        let mut crest = PathBuilder::stroke(px(1.5));
        let mut silhouette = PathBuilder::fill();
        let first = at(lo);
        crest.move_to(first);
        silhouette.move_to(point(first.x, baseline_y));
        silhouette.line_to(first);
        for i in (lo + 1)..=hi {
            let pt = at(i);
            crest.line_to(pt);
            silhouette.line_to(pt);
        }
        let last_x = bounds.origin.x + px(width * (hi as f32 * inv));
        silhouette.line_to(point(last_x, baseline_y));
        silhouette.close();
        (silhouette.build().ok(), crest.build().ok())
    }

    fn paint_curve(&self, curve: &Curve, bounds: Bounds<Pixels>, window: &mut Window) {
        let t = self.tokens;
        let (rest_fill, rest_crest) = Self::build_curve_paths(curve, bounds, 0..=CURVE_SAMPLES - 1);
        if rest_fill.is_none() && rest_crest.is_none() {
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.origin.x, bounds.origin.y + px(CURVE_BASELINE_Y - 2.)),
                    size(bounds.size.width, px(2.)),
                ),
                t.timeline_track,
            ));
            return;
        }
        let base_fill_color = with_alpha(t.text, if t.is_light { 0.14 } else { 0.16 });
        let base_crest_color = with_alpha(t.text, if t.is_light { 0.56 } else { 0.64 });
        if let Some(path) = rest_fill {
            window.paint_path(path, base_fill_color);
        }
        if let Some(path) = rest_crest {
            window.paint_path(path, base_crest_color);
        }

        if let Some(watched) = self.watched {
            let played_fill_color =
                with_alpha(t.timeline_fill, if t.is_light { 0.24 } else { 0.30 });
            let played_crest_color = with_alpha(t.timeline_fill, 0.96);
            let last_idx = CURVE_SAMPLES - 1;
            for range in watched.ranges() {
                let first = (range.start as f32 / Watched::BINS as f32).clamp(0., 1.);
                let end = (range.end as f32 / Watched::BINS as f32).clamp(0., 1.);
                if end <= first {
                    continue;
                }
                let mask = Some(ContentMask {
                    bounds: Bounds::from_corners(
                        point(bounds.left() + bounds.size.width * first, bounds.top()),
                        point(bounds.left() + bounds.size.width * end, bounds.bottom()),
                    ),
                });
                // Pad by one knot on each side so the stroke join matches identically across the mask edge.
                let lo = ((first * last_idx as f32).floor() as usize).saturating_sub(1);
                let hi = ((end * last_idx as f32).ceil() as usize + 1).min(last_idx);
                let (played_fill, played_crest) = Self::build_curve_paths(curve, bounds, lo..=hi);
                window.with_content_mask(mask, |window| {
                    if let Some(path) = played_fill {
                        window.paint_path(path, played_fill_color);
                    }
                    if let Some(path) = played_crest {
                        window.paint_path(path, played_crest_color);
                    }
                });
            }
        }
    }

    pub(super) fn chapter(&self, at: Duration) -> Option<(usize, usize)> {
        let info = self.info.as_ref().filter(|_| self.chapters_valid)?;
        let chapter = info.chapters.partition_point(|t| *t <= at);
        (chapter != 0).then_some((chapter, info.chapters.len()))
    }

    /// Integrated buffered ranges rendered inside the track behind the orange progress fill.
    pub(super) fn buffered_canvas(self, scale: Scale) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| self.paint_buffered(scale, bounds, window),
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    fn paint_buffered(&self, scale: Scale, bounds: Bounds<Pixels>, window: &mut Window) {
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        if width < 2. || height <= 0. || !width.is_finite() || !height.is_finite() {
            return;
        }
        let Some(info) = &self.info else { return };
        let color = self.tokens.timeline_buffer;
        for span in info.buffered.iter().filter_map(|range| scale.span(range)) {
            let left = (span.start * width).clamp(0., width);
            let w = ((span.end - span.start) * width).max(1.).min(width - left);
            if w > 0. {
                window.paint_quad(fill(
                    Bounds::new(
                        bounds.origin + point(px(left), px(0.)),
                        size(px(w), bounds.size.height),
                    ),
                    color,
                ));
            }
        }
    }

    /// Foreground track overlays (highlight curve, A-B loop range & endpoints,
    /// chapter notches, watched lane, and user time markers) batched on one 18px canvas.
    pub(super) fn marks_canvas(self, scale: Scale, track_h: f32) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| self.paint_marks(scale, track_h, bounds, window),
        )
        .absolute()
        .left_0()
        .top(relative(0.5))
        .mt(px(-RAIL_CENTER_Y))
        .w_full()
        .h(px(TIMELINE_HIT_H))
    }

    fn paint_marks(&self, scale: Scale, track_h: f32, bounds: Bounds<Pixels>, window: &mut Window) {
        let width = f32::from(bounds.size.width);
        if width < 3. || !width.is_finite() {
            return;
        }
        let t = self.tokens;
        let full_scale = scale == Scale::full(self.duration);
        let curved = self.curve.as_ref().filter(|_| full_scale);
        let track_top = RAIL_CENTER_Y - track_h * 0.5;

        if let Some(curve) = curved {
            self.paint_curve(curve, bounds, window);
        }

        let mut stroke = |x: f32, y: f32, w: f32, h: f32, ink: Rgba| {
            let left = x.clamp(0., (width - 1.).max(0.));
            let clamped_w = w.max(1.).min(width - left);
            if clamped_w <= 0. || h <= 0. {
                return;
            }
            let origin = bounds.origin + point(px(left), px(y));
            window.paint_quad(fill(Bounds::new(origin, size(px(clamped_w), px(h))), ink));
        };

        // 1. A-B loop range highlight band along the track (behind ticks).
        if curved.is_none()
            && let AbLoop::Range { start, end } = self.ab_loop
        {
            let (lo, hi) = (start.min(end), start.max(end));
            if let Some(span) = scale.span(&(lo..hi)) {
                stroke(
                    span.start * width,
                    track_top,
                    (span.end - span.start) * width,
                    track_h,
                    with_alpha(t.timeline_ab, 0.28),
                );
            }
        }

        // 2. Crisp chapter notches cutting across the bar (matching player-zh/light-zh).
        if let Some(info) = &self.info
            && self.chapters_valid
        {
            let edge_pad = Duration::from_millis(500);
            let mut last = -4.;
            for (index, &time) in info.chapters.iter().enumerate() {
                if full_scale
                    && (time <= edge_pad || time >= self.duration.saturating_sub(edge_pad))
                {
                    continue;
                }
                let Some(x) = scale.position(time).map(|pos| pos * width) else {
                    continue;
                };
                let current = self.current == Some(index + 1);
                if x - last >= 3. || current {
                    let tick_w = if current { 1.5 } else { CHAPTER_TICK_W };
                    let (y, h, ink) = if curved.is_some() {
                        (
                            CURVE_BASELINE_Y - 6.,
                            8.,
                            if current { t.text } else { t.text_dim },
                        )
                    } else {
                        (track_top - 1., track_h + 2., t.bg)
                    };
                    stroke(x, y, tick_w, h, ink);
                    last = x;
                }
            }
        }

        // 3. Recorded watched segments live on a distinct hairline lane below the bar,
        // keeping buffered cache and recorded viewing visually independent.
        if let Some(watched) = self.watched.filter(|_| curved.is_none()) {
            let watched_y = (track_top + track_h + 2.).min(TIMELINE_HIT_H - 1.5);
            let ink = with_alpha(t.timeline_marker, if t.is_light { 0.72 } else { 0.80 });
            for bins in watched.ranges() {
                if let Some(span) = scale.span(&watched_span(self.duration, bins)) {
                    stroke(
                        span.start * width,
                        watched_y,
                        (span.end - span.start) * width,
                        1.5,
                        ink,
                    );
                }
            }
        }

        // 4. User time markers with theme-adaptive color labels.
        if let Some(notes) = &self.notes {
            let (y, h) = if curved.is_some() {
                (2., CURVE_BASELINE_Y - 1.)
            } else {
                (track_top - 2., track_h + 4.)
            };
            let mut last = -4.;
            for marker in notes.playable() {
                let at = Duration::from_millis(marker.position_ms);
                let Some(x) = scale.position(at).map(|pos| pos * width) else {
                    continue;
                };
                if x - last >= 2. {
                    stroke(
                        x - MARKER_TICK_W * 0.5,
                        y,
                        MARKER_TICK_W,
                        h,
                        marker_color(marker.color, t),
                    );
                    last = x;
                }
            }
        }

        // 5. Moments of the open note: short and neutral, unlike the
        // colored marks that the user put on the timeline itself.
        let moment_y = if curved.is_some() {
            CURVE_BASELINE_Y - NOTE_TICK_H
        } else {
            track_top + track_h * 0.5 - NOTE_TICK_H * 0.5
        };
        for at in &self.moments {
            if let Some(ratio) = scale.position(*at) {
                let left =
                    (ratio * width - NOTE_TICK_W * 0.5).clamp(0., (width - NOTE_TICK_W).max(0.));
                stroke(left, moment_y, NOTE_TICK_W, NOTE_TICK_H, t.text);
            }
        }

        // 6. A-B loop endpoint ticks (3px clamped inside track bounds).
        let ab_y = if curved.is_some() {
            2.
        } else {
            (track_top - 3.).max(0.)
        };
        let ab_h = if curved.is_some() {
            CURVE_BASELINE_Y
        } else {
            (track_h + 6.).min(TIMELINE_HIT_H - ab_y)
        };
        for at in ab_endpoints(self.ab_loop).into_iter().flatten() {
            if let Some(ratio) = scale.position(at) {
                let left = ab_tick_left(ratio, width);
                stroke(left, ab_y, AB_TICK_W, ab_h, t.timeline_ab);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ab_ticks_clamp_inside_track_bounds_and_guard_degenerate_inputs() {
        assert_eq!(ab_tick_left(0.0, 400.), 0.0);
        assert_eq!(ab_tick_left(0.5, 400.), 198.5);
        assert_eq!(ab_tick_left(1.0, 400.), 397.0);
        assert_eq!(ab_tick_left(f32::NAN, 400.), 0.0);
        assert_eq!(ab_tick_left(0.5, 2.0), 0.0);
    }

    #[test]
    fn marker_colors_adapt_across_dark_and_light_themes() {
        let dark = ThemeTokens::for_theme("graphite");
        let light = ThemeTokens::for_theme("daylight");
        assert_ne!(marker_color(None, dark), marker_color(None, light));
        assert_ne!(
            marker_color(Some(ColorLabel::Blue), dark),
            marker_color(Some(ColorLabel::Blue), light)
        );
    }
}
