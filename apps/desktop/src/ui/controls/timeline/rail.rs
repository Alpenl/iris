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
    AbLoop, LoadId, State,
    resume::{ColorLabel, Markers, TimeMarker, Watched},
};
use iris_media::TimelineInfo;
use iris_plugin_host::highlights::Scene;
use std::{ops::Range, rc::Rc, sync::Arc, time::Duration};

const AB_TICK_W: f32 = 3.;
const MARKER_TICK_W: f32 = 2.;
const NOTE_TICK_W: f32 = 2.;
const NOTE_TICK_H: f32 = 8.;
const CHAPTER_TICK_W: f32 = 1.;
const RAIL_CENTER_Y: f32 = TIMELINE_HIT_H * 0.5;
const CURVE_SAMPLES: usize = 256;

pub(super) struct CachedCurve {
    load: LoadId,
    scene: Scene,
    bits: [u32; CURVE_SAMPLES],
    curve: Option<Curve>,
}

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
    /// Moments that the open note points at (shared zero-copy across frame clones).
    moments: Rc<[Duration]>,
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
            let bits = samples.map(f32::to_bits);
            let mut cache = self.timeline.curve_cache.borrow_mut();
            if let Some(entry) = cache.as_ref()
                && entry.load == *load
                && entry.scene == *scene
                && entry.bits == bits
            {
                return entry.curve.clone();
            }
            let curve = Curve::checked(samples);
            *cache = Some(CachedCurve {
                load: *load,
                scene: *scene,
                bits,
                curve: curve.clone(),
            });
            curve
        })?
    }

    fn cached_moments(&self) -> Rc<[Duration]> {
        let live = self.notes.moments();
        let mut cache = self.timeline.moments_cache.borrow_mut();
        if &**cache != live {
            *cache = Rc::from(live);
        }
        Rc::clone(&cache)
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
            moments: self.cached_moments(),
        }
    }
}

pub(super) fn marker_color(label: Option<ColorLabel>, t: ThemeTokens) -> Rgba {
    let [dark, light] = match label {
        Some(ColorLabel::Red) => [0xf17278, 0xd93842],
        Some(ColorLabel::Orange) => [0xff9349, 0xd45b00],
        Some(ColorLabel::Blue) => [0x65b9ff, 0x1d72cc],
        Some(ColorLabel::Green) => [0x5dd998, 0x1d8f56],
        Some(ColorLabel::Purple) => [0xb493ff, 0x7a4fd4],
        Some(ColorLabel::Gray) => [0xb4bdca, 0x646d7a],
        Some(ColorLabel::Yellow) | None => [0xf3c95a, 0xc48a00],
    };
    rgb_opaque(if t.is_light { light } else { dark })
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

fn emit_coalesced_buffered(
    buffered: &[Range<Duration>],
    scale: Scale,
    width: f32,
    mut emit: impl FnMut(f32, f32),
) {
    if buffered.is_empty() || scale.start >= scale.end {
        return;
    }
    let sorted = buffered
        .windows(2)
        .take(4)
        .all(|p| p[0].start <= p[1].start && p[0].end <= p[1].end);
    let start_idx = if sorted {
        buffered.partition_point(|r| r.end <= scale.start)
    } else {
        0
    };
    let mut pending: Option<(f32, f32)> = None;
    let mut prev_start = Duration::ZERO;
    let mut ordered = sorted;
    for range in &buffered[start_idx..] {
        if ordered && range.start < prev_start {
            ordered = false;
        }
        prev_start = range.start;
        if ordered && range.start >= scale.end {
            break;
        }
        let Some(span) = scale.span(range) else {
            continue;
        };
        let left = (span.start * width).clamp(0., width);
        let right = (left + ((span.end - span.start) * width).max(1.)).min(width);
        if right <= left {
            continue;
        }
        match &mut pending {
            Some((cur_left, cur_right)) if right >= *cur_left - 0.5 && left <= *cur_right + 0.5 => {
                *cur_left = cur_left.min(left);
                *cur_right = cur_right.max(right);
            }
            Some((cur_left, cur_right)) => {
                emit(*cur_left, (*cur_right - *cur_left).max(1.));
                pending = Some((left, right));
            }
            None => pending = Some((left, right)),
        }
    }
    if let Some((left, right)) = pending {
        emit(left, (right - left).max(1.).min(width - left));
    }
}

#[inline]
fn sorted_window<T>(
    items: &[T],
    min: Duration,
    max: Duration,
    at: impl Fn(&T) -> Duration,
) -> &[T] {
    if items.is_empty() || min > max {
        return &[];
    }
    let lo = items.partition_point(|x| at(x) < min);
    let hi = items.partition_point(|x| at(x) <= max);
    &items[lo..hi]
}

fn emit_visible_chapters(
    chapters: &[Duration],
    duration: Duration,
    scale: Scale,
    full_scale: bool,
    current: Option<usize>,
    width: f32,
    mut emit: impl FnMut(f32, bool),
) {
    if chapters.is_empty() || scale.start >= scale.end {
        return;
    }
    let pad = Duration::from_millis(500);
    let (min_t, max_t) = if full_scale {
        (
            scale.start.max(pad),
            scale.end.min(duration.saturating_sub(pad)),
        )
    } else {
        (scale.start, scale.end)
    };
    if min_t > max_t {
        return;
    }
    let lo = chapters.partition_point(|&t| t < min_t);
    let hi = chapters.partition_point(|&t| t <= max_t);
    let mut last = -4.0_f32;
    for (offset, &time) in chapters[lo..hi].iter().enumerate() {
        if full_scale && (time <= pad || time >= duration.saturating_sub(pad)) {
            continue;
        }
        let is_current = current == Some(lo + offset + 1);
        if let Some(x) = scale.position(time).map(|pos| pos * width)
            && (x - last >= 3. || is_current)
        {
            emit(x, is_current);
            last = x;
        }
    }
}

fn emit_visible_markers(
    markers: &[TimeMarker],
    scale: Scale,
    width: f32,
    mut emit: impl FnMut(f32, Option<ColorLabel>),
) {
    if scale.start >= scale.end {
        return;
    }
    let mut last = -4.0_f32;
    for m in sorted_window(markers, scale.start, scale.end, |m| {
        Duration::from_millis(m.position_ms)
    }) {
        if let Some(x) = scale
            .position(Duration::from_millis(m.position_ms))
            .map(|p| p * width)
            && x - last >= 2.
        {
            emit(x, m.color);
            last = x;
        }
    }
}

fn emit_visible_moments(moments: &[Duration], scale: Scale, width: f32, mut emit: impl FnMut(f32)) {
    if scale.start >= scale.end {
        return;
    }
    let (max_left, mut last) = ((width - NOTE_TICK_W).max(0.), -4.0_f32);
    for &at in sorted_window(moments, scale.start, scale.end, |&t| t) {
        if let Some(ratio) = scale.position(at) {
            let left = (ratio * width - NOTE_TICK_W * 0.5).clamp(0., max_left);
            if left - last >= 1. {
                emit(left);
                last = left;
            }
        }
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
        let paint_pair =
            |win: &mut Window, fill_p: Option<gpui::Path>, crest_p: Option<gpui::Path>, fc, cc| {
                if let Some(path) = fill_p {
                    win.paint_path(path, fc);
                }
                if let Some(path) = crest_p {
                    win.paint_path(path, cc);
                }
            };
        let (rest_fill, rest_crest) = Self::build_curve_paths(curve, bounds, 0..=CURVE_SAMPLES - 1);
        if rest_fill.is_none() && rest_crest.is_none() {
            let origin = point(bounds.origin.x, bounds.origin.y + px(CURVE_BASELINE_Y - 2.));
            window.paint_quad(fill(
                Bounds::new(origin, size(bounds.size.width, px(2.))),
                t.timeline_track,
            ));
            return;
        }
        let base_fc = with_alpha(t.text, if t.is_light { 0.14 } else { 0.16 });
        let base_cc = with_alpha(t.text, if t.is_light { 0.56 } else { 0.64 });
        paint_pair(window, rest_fill, rest_crest, base_fc, base_cc);

        if let Some(watched) = self.watched {
            let played_fc = with_alpha(t.timeline_fill, if t.is_light { 0.24 } else { 0.30 });
            let played_cc = with_alpha(t.timeline_fill, 0.96);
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
                let lo = ((first * last_idx as f32).floor() as usize).saturating_sub(1);
                let hi = ((end * last_idx as f32).ceil() as usize + 1).min(last_idx);
                let (pf, pc) = Self::build_curve_paths(curve, bounds, lo..=hi);
                window.with_content_mask(mask, |win| paint_pair(win, pf, pc, played_fc, played_cc));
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
        emit_coalesced_buffered(&info.buffered, scale, width, |left, w| {
            window.paint_quad(fill(
                Bounds::new(
                    bounds.origin + point(px(left), px(0.)),
                    size(px(w), bounds.size.height),
                ),
                color,
            ));
        });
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
            emit_visible_chapters(
                &info.chapters,
                self.duration,
                scale,
                full_scale,
                self.current,
                width,
                |x, current| {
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
                },
            );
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
            emit_visible_markers(notes.playable(), scale, width, |x, color| {
                stroke(
                    x - MARKER_TICK_W * 0.5,
                    y,
                    MARKER_TICK_W,
                    h,
                    marker_color(color, t),
                );
            });
        }

        // 5. Moments of the open note: short and neutral, unlike the
        // colored marks that the user put on the timeline itself.
        let moment_y = if curved.is_some() {
            CURVE_BASELINE_Y - NOTE_TICK_H
        } else {
            track_top + track_h * 0.5 - NOTE_TICK_H * 0.5
        };
        emit_visible_moments(&self.moments, scale, width, |left| {
            stroke(left, moment_y, NOTE_TICK_W, NOTE_TICK_H, t.text);
        });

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

    #[test]
    fn zoomed_projection_clips_ranges_and_preserves_the_current_chapter() {
        let time = Duration::from_millis;
        let scale = Scale {
            start: time(1000),
            end: time(2000),
        };
        let marks = [999, 1000, 1001, 1500, 1501, 2000, 2001].map(time);
        let mut notes = Vec::new();
        emit_visible_moments(&marks, scale, 100., |left| notes.push(left));
        assert_eq!(notes, [0., 49., 98.]);
        let mut chapters = Vec::new();
        emit_visible_chapters(
            &marks,
            time(3000),
            scale,
            false,
            Some(3),
            100.,
            |left, current| {
                chapters.push((left.round(), current));
            },
        );
        assert_eq!(
            chapters,
            [(0., false), (0., true), (50., false), (100., false)]
        );
        let ranges = [
            time(800)..time(1250),
            time(1250)..time(1500),
            time(1750)..time(2200),
        ];
        let mut spans = Vec::new();
        emit_coalesced_buffered(&ranges, scale, 100., |left, width| {
            spans.push((left, width))
        });
        assert_eq!(spans, [(0., 50.), (75., 25.)]);
    }

    #[test]
    fn timeline_projection_and_curve_cache_benchmark_100k_points() {
        use super::super::curve::downsample_series;
        use std::{hint::black_box, time::Instant};
        const N: usize = 100_000;
        const FRAMES: usize = 250;
        const W: f32 = 800.0;
        let total = Duration::from_secs(10_000);
        let zoomed = Scale {
            start: Duration::from_secs(4_985),
            end: Duration::from_secs(5_015),
        };
        let raw_curve: Vec<f32> = (0..N)
            .map(|i| (((i * 17) % 1000) as f32 / 1000.0).clamp(0.01, 1.0))
            .collect();
        let moments: Vec<Duration> = (0..N)
            .map(|i| Duration::from_millis(i as u64 * 100))
            .collect();
        let buffered: Vec<Range<Duration>> = moments
            .iter()
            .map(|&s| s..(s + Duration::from_millis(95)))
            .collect();
        let samples_256 = downsample_series(&raw_curve).unwrap();

        let t0 = Instant::now();
        let (mut b_quads, mut b_sum) = (0usize, 0.0_f32);
        for f in 0..FRAMES {
            let ratio = (f as f32) / (FRAMES as f32);
            b_sum += Curve::checked(black_box(&samples_256))
                .unwrap()
                .crest_y(ratio);
            for &at in &black_box(&moments).to_vec() {
                if let Some(r) = zoomed.position(at) {
                    (b_sum, b_quads) = (b_sum + r, b_quads + 1);
                }
            }
            let mut last = -4.0_f32;
            for (idx, &t) in moments.iter().enumerate() {
                if let Some(x) = zoomed.position(t).map(|p| p * W)
                    && (x - last >= 3. || idx == 50_000)
                {
                    (b_sum, b_quads, last) = (b_sum + x, b_quads + 1, x);
                }
            }
            for range in &buffered {
                if let Some(span) = zoomed.span(range) {
                    (b_sum, b_quads) = (b_sum + span.end - span.start, b_quads + 1);
                }
            }
        }
        let before_elapsed = t0.elapsed();

        let t1 = Instant::now();
        let ds = downsample_series(black_box(&raw_curve)).unwrap();
        let (cached_bits, cached_curve) = (ds.map(f32::to_bits), Curve::checked(&ds));
        let cached_moments: Rc<[Duration]> = Rc::from(moments.as_slice());
        let (mut a_quads, mut a_sum) = (0usize, 0.0_f32);
        for f in 0..FRAMES {
            let curve = if black_box(&ds).map(f32::to_bits) == cached_bits {
                cached_curve.clone().unwrap()
            } else {
                Curve::checked(&ds).unwrap()
            };
            a_sum += curve.crest_y((f as f32) / (FRAMES as f32));
            let shared_moments = Rc::clone(&cached_moments);
            emit_visible_moments(&shared_moments, zoomed, W, |l| {
                (a_sum, a_quads) = (a_sum + l, a_quads + 1)
            });
            emit_visible_chapters(&moments, total, zoomed, false, Some(50_001), W, |x, _| {
                (a_sum, a_quads) = (a_sum + x, a_quads + 1);
            });
            emit_coalesced_buffered(&buffered, zoomed, W, |l, w| {
                (a_sum, a_quads) = (a_sum + l + w, a_quads + 1);
            });
        }
        let after_elapsed = t1.elapsed();

        assert!(b_sum.is_finite() && a_sum.is_finite() && a_quads > 0 && a_quads < b_quads);
        let speedup = before_elapsed.as_secs_f64() / after_elapsed.as_secs_f64().max(1e-9);
        println!(
            "[BENCH timeline/curve 100k points x {FRAMES} frames] BEFORE={before_elapsed:?} AFTER={after_elapsed:?} SPEEDUP={speedup:.1}x (quads {b_quads} -> {a_quads})"
        );
    }
}
