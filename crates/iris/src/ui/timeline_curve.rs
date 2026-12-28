//! Window-local loudness/heat curve state and pre-rasterized GPU sprites for the timeline.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, RenderImage, Rgba, Task};
use iris_api::v2::enhance::HeatRange;
use iris_base::rt::CancelToken;
use iris_core::library::Kind;
use iris_core::player::{CURVE_POINTS, LoudnessKey, LoudnessScan, TrackKind, smooth_curve};
use iris_core::settings::TimelineVisibility;

use super::WindowShell;
use super::highlights::AudienceCurve;
use super::state::LiveImageSet;
use crate::theme::ThemeTokens;

/// The curve itself is the seek surface, including a continuous quiet floor.
pub(in crate::ui) const CURVE_BASE_H: f32 = 2.;
pub(in crate::ui) const CURVE_MAX_H: f32 = 22.;
const CREST_H: f32 = 1.25;
/// Four columns per sample keep steep crests smooth on wide timelines.
const CURVE_TEX_W: u32 = 1024;
/// Skipping through a playlist should not start a decode for every item.
const SETTLE_DELAY: Duration = Duration::from_millis(150);
/// Short cooperative breather between multi-step sparse probe batches so
/// background scans never compete with active 4K video decoding.
const STEP_PACING: Duration = Duration::from_millis(25);
const MAX_CACHED_CURVES: usize = 64;

#[derive(Clone)]
pub(in crate::ui) struct CurveSprites {
    pub(in crate::ui) played: Arc<RenderImage>,
    pub(in crate::ui) rest: Arc<RenderImage>,
}

#[derive(Default)]
struct CurveCache<T> {
    samples: Vec<T>,
    duration_bits: u64,
    curve: Option<AudienceCurve>,
}

impl<T: Copy + Eq> CurveCache<T> {
    fn resolve(
        &mut self,
        duration: f64,
        samples: impl Iterator<Item = T> + Clone,
        build: impl FnOnce() -> Option<AudienceCurve>,
    ) -> Option<AudienceCurve> {
        if self.duration_bits != duration.to_bits()
            || self.samples.iter().copied().ne(samples.clone())
        {
            self.duration_bits = duration.to_bits();
            self.samples.clear();
            self.samples.extend(samples);
            self.curve = if self.samples.is_empty() {
                None
            } else {
                build()
            };
        }
        self.curve.clone()
    }
}

struct MixedCurve {
    audience: Arc<[f32]>,
    audio: Arc<[f32]>,
    samples: Arc<[f32]>,
}

struct CachedCurveSprites {
    duration: f64,
    peaks: Vec<f64>,
    curve: Arc<[f32]>,
    phys_h: u32,
    played_bgra: [u8; 4],
    rest_bgra: [u8; 4],
    sprites: CurveSprites,
}

struct ScanJob {
    cancel: CancelToken,
    _task: Task<()>,
}

impl Drop for ScanJob {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CurveSource {
    Local(PathBuf, i64),
    Stream {
        generation: u64,
        track: i64,
        revision: u64,
    },
}

#[derive(Default)]
pub(in crate::ui) struct TimelineCurveState {
    source: Option<CurveSource>,
    curve: Option<Arc<[f32]>>,
    job: Option<ScanJob>,
    /// Most recent last. A silent track is remembered as `None`.
    finished: VecDeque<(LoudnessKey, Option<Arc<[f32]>>)>,
    heat_cache: CurveCache<(u64, u64, u8)>,
    activity_cache: CurveCache<(u64, u32, u32)>,
    stream_levels: Vec<f32>,
    stream: Option<Arc<[f32]>>,
    mixed: Option<MixedCurve>,
    thumbnails: VecDeque<(f64, Arc<RenderImage>)>,
    capture: Option<Task<()>>,
    last_capture: Option<std::time::Instant>,
    sprites: Option<CachedCurveSprites>,
    image_rev: u64,
}

impl TimelineCurveState {
    pub(super) fn peaks(&self) -> &[f64] {
        self.sprites
            .as_ref()
            .map_or(&[], |entry| entry.peaks.as_slice())
    }

    pub(super) fn analyzing_stream(&self) -> bool {
        matches!(self.source, Some(CurveSource::Stream { .. })) && self.job.is_some()
    }

    pub(super) fn needs_live_levels(&self) -> bool {
        matches!(self.source, Some(CurveSource::Stream { .. }))
            && self.curve.is_none()
            && self.job.is_none()
    }

    pub(super) fn record_stream_level(&mut self, i: usize, value: f32) {
        self.stream_levels.resize(CURVE_POINTS, 0.);
        if value > self.stream_levels[i] {
            self.stream_levels[i] = value;
            self.stream = Some(smooth_curve(&self.stream_levels).into());
        }
    }

    /// Keep the shape used for painting, scrubbing and peak navigation identical.
    /// A comment lifts the local level into the remaining headroom. Empty
    /// stretches reproduce the measured audio exactly, without boosting noise.
    fn displayed_curve(&mut self, audience: Option<AudienceCurve>) -> Arc<[f32]> {
        static FLAT: std::sync::LazyLock<Arc<[f32]>> =
            std::sync::LazyLock::new(|| Arc::from([0., 0.]));
        let audio = self.curve.as_ref().or(self.stream.as_ref());
        let Some(audience) = audience else {
            self.mixed = None;
            return audio.cloned().unwrap_or_else(|| Arc::clone(&FLAT));
        };
        let Some(audio) = audio.filter(|_| !audience.complete) else {
            self.mixed = None;
            return audience.samples;
        };
        if let Some(mix) = &self.mixed
            && Arc::ptr_eq(&mix.audio, audio)
            && Arc::ptr_eq(&mix.audience, &audience.samples)
        {
            return mix.samples.clone();
        }
        let samples: Arc<[f32]> = audio
            .iter()
            .zip(audience.samples.iter())
            .map(|(&level, &heat)| level + (1. - level) * heat)
            .collect();
        self.mixed = Some(MixedCurve {
            audience: audience.samples,
            audio: audio.clone(),
            samples: samples.clone(),
        });
        samples
    }

    pub(super) fn reset_stream(&mut self) {
        self.clear_peak_frames();
        self.stream_levels.clear();
        self.stream = None;
        self.mixed = None;
        self.activity_cache = CurveCache::default();
        self.clear_sprites();
    }
    pub(super) fn clear_peak_frames(&mut self) {
        self.capture = None;
        self.last_capture = None;
        if !self.thumbnails.is_empty() {
            self.thumbnails.clear();
            self.image_rev = self.image_rev.wrapping_add(1);
        }
    }

    pub(super) fn peak_frame(&self, t: f64) -> Option<Arc<RenderImage>> {
        self.thumbnails
            .iter()
            .find(|(pos, _)| (*pos - t).abs() < 1.5)
            .map(|(_, img)| img.clone())
    }

    pub(in crate::ui) fn crest_height(&self, ratio: f32) -> Option<f32> {
        let samples = &self.sprites.as_ref()?.curve;
        Some(curve_height(samples, ratio) - CREST_H * 0.5)
    }

    pub(in crate::ui) fn sprites(&self) -> Option<CurveSprites> {
        self.sprites.as_ref().map(|entry| entry.sprites.clone())
    }

    /// Stops the scan and hides the curve. Finished curves stay available.
    pub(in crate::ui) fn stop(&mut self) {
        self.source = None;
        self.curve = None;
        self.job = None;
        self.reset_stream();
    }

    pub(in crate::ui) fn clear(&mut self) {
        self.stop();
        self.finished.clear();
        self.heat_cache = CurveCache::default();
    }

    fn clear_sprites(&mut self) {
        if self.sprites.take().is_some() {
            self.image_rev = self.image_rev.wrapping_add(1);
        }
    }

    fn memoized_heat_curve(&mut self, heat: &[HeatRange], duration: f64) -> Option<AudienceCurve> {
        self.heat_cache.resolve(
            duration,
            heat.iter().map(|h| (h.start_ms.0, h.end_ms.0, h.intensity)),
            || heat_curve(heat, duration),
        )
    }

    fn sync_sprites_for_curve(
        &mut self,
        curve: Arc<[f32]>,
        duration: f64,
        t: ThemeTokens,
        scale_factor: f32,
    ) {
        let scale = if scale_factor.is_finite() {
            scale_factor.clamp(1., 4.)
        } else {
            1.
        };
        let phys_h = (CURVE_MAX_H * scale).round().max(CURVE_MAX_H) as u32;
        let mut played = t.timeline_fill;
        played.a *= 0.98;
        let mut rest = t.text;
        rest.a *= 0.66;
        let played_bgra = rgba_to_bgra(played);
        let rest_bgra = rgba_to_bgra(rest);

        if let Some(cached) = &mut self.sprites
            && Arc::ptr_eq(&cached.curve, &curve)
            && cached.phys_h == phys_h
            && cached.played_bgra == played_bgra
            && cached.rest_bgra == rest_bgra
        {
            if cached.duration != duration {
                cached.duration = duration;
                cached.peaks = super::highlights::peaks(&curve, duration);
            }
            return;
        }

        let Some(sprites) =
            rasterize_curve_sprites(&curve, CURVE_TEX_W, phys_h, played_bgra, rest_bgra)
        else {
            self.clear_sprites();
            return;
        };
        self.sprites = Some(CachedCurveSprites {
            duration,
            peaks: super::highlights::peaks(&curve, duration),
            curve,
            phys_h,
            played_bgra,
            rest_bgra,
            sprites,
        });
        self.image_rev = self.image_rev.wrapping_add(1);
    }

    /// Returns whether this job should stop. Keep partial data visible on error,
    /// but only cache a successful final step (including a silent track).
    fn apply_scan_step(
        &mut self,
        key: &LoudnessKey,
        step: anyhow::Result<bool>,
        curve: Option<Arc<[f32]>>,
    ) -> bool {
        self.curve = curve;
        match step {
            Ok(false) => false,
            Ok(true) => {
                self.remember(key.clone(), self.curve.clone());
                true
            }
            Err(err) => {
                // Keep the source bound so only a new selection retries a failed scan.
                log::debug!("timeline curve scan stopped: {err:#}");
                true
            }
        }
    }

    fn recall(&mut self, key: &LoudnessKey) -> Option<Option<Arc<[f32]>>> {
        let index = self.finished.iter().position(|(known, _)| known == key)?;
        let entry = self.finished.remove(index)?;
        let curve = entry.1.clone();
        self.finished.push_back(entry);
        Some(curve)
    }

    fn remember(&mut self, key: LoudnessKey, curve: Option<Arc<[f32]>>) {
        self.finished.retain(|(known, _)| *known != key);
        self.finished.push_back((key, curve));
        while self.finished.len() > MAX_CACHED_CURVES {
            self.finished.pop_front();
        }
    }
}

impl LiveImageSet for TimelineCurveState {
    fn live_image_revision(&self) -> u64 {
        self.image_rev
    }

    fn for_each_live_image<'a>(&'a self, f: &mut dyn FnMut(&'a Arc<RenderImage>)) {
        if let Some(entry) = &self.sprites {
            f(&entry.sprites.played);
            f(&entry.sprites.rest);
        }
        for (_, frame) in &self.thumbnails {
            f(frame);
        }
    }
}

impl WindowShell {
    /// Stream URLs and credentials stay inside the active player. Keep only
    /// small previews of peaks actually reached, scoped to this open media.
    pub(super) fn capture_stream_peak(&mut self, cx: &mut Context<Self>) {
        let view = self.playback_view();
        let pos = view.state().time_pos;
        if self.settings().privacy_mode
            || !self.settings().timeline_curve
            || self.media_load_pending()
            || view.kind() != Some(Kind::Video)
            || view.current().is_some()
            || view.state().paused
            || self.timeline_curve.capture.is_some()
            || self
                .timeline_curve
                .last_capture
                .is_some_and(|at| at.elapsed() < Duration::from_millis(800))
            || !self
                .timeline_curve
                .peaks()
                .iter()
                .any(|p| (*p - pos).abs() < 0.8)
            || self.timeline_curve.peak_frame(pos).is_some()
        {
            return;
        }
        let generation = self.playback().committed_generation();
        let capture = self.playback().frame_capture();
        self.timeline_curve.last_capture = Some(std::time::Instant::now());
        self.timeline_curve.capture = Some(cx.spawn(async move |this, cx| {
            let frame = cx
                .background_executor()
                .spawn(async move {
                    let frame = capture.capture().ok()?;
                    if (frame.pts - pos).abs() > 1. {
                        return None;
                    }
                    let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba)?;
                    let thumb = image::DynamicImage::ImageRgba8(image)
                        .thumbnail(240, 136)
                        .into_rgba8();
                    let (w, h) = thumb.dimensions();
                    let mut pixels = thumb.into_raw();
                    for pixel in pixels.as_chunks_mut::<4>().0 {
                        pixel.swap(0, 2);
                    }
                    Some((frame.pts, w, h, pixels))
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.timeline_curve.capture = None;
                if shell.settings().privacy_mode
                    || shell.media_load_pending()
                    || shell.playback().committed_generation() != generation
                {
                    return;
                }
                if let Some((pts, w, h, pixels)) = frame
                    && let Some(img) = crate::platform::render_image_from_bgra(w, h, pixels)
                {
                    let cache = &mut shell.timeline_curve;
                    if cache.thumbnails.len() >= 12 {
                        cache.thumbnails.pop_front();
                    }
                    cache.thumbnails.push_back((pts, img));
                    cache.image_rev = cache.image_rev.wrapping_add(1);
                    shell.notify_ui(cx);
                }
            });
        }));
    }

    fn timeline_curve_source(&mut self) -> Option<CurveSource> {
        if !self.settings().timeline_curve
            || self.settings().timeline_visibility == TimelineVisibility::Never
        {
            return None;
        }
        let view = self.playback_view();
        let state = view.state();
        if !view.is_loaded()
            || view.is_failed()
            || !matches!(view.kind(), Some(Kind::Audio | Kind::Video))
            || state.is_live
            || !state.duration.is_finite()
            || state.duration <= 0.
        {
            return None;
        }
        let duration = state.duration;
        let track = view.selected_track(TrackKind::Audio)?;
        let source = if let Some(path) = view.current() {
            (!track.external).then(|| CurveSource::Local(path.to_path_buf(), track.id))?
        } else {
            (!self.settings().privacy_mode && self.workbench_seekable()).then(|| {
                CurveSource::Stream {
                    generation: self.playback().committed_generation(),
                    track: track.id,
                    revision: state.audio_track_revision,
                }
            })?
        };
        if self
            .plugin_timeline_curve(duration)
            .is_some_and(|c| c.complete)
        {
            return None;
        }
        Some(source)
    }

    fn plugin_timeline_curve(&mut self, duration: f64) -> Option<AudienceCurve> {
        let plugins = self.app.plugins();
        let timeline = &mut self.timeline_curve;
        let heat = plugins.timeline_ranges().map_or(&[][..], |(heat, _)| heat);
        if let Some(curve) = timeline.memoized_heat_curve(heat, duration) {
            timeline.activity_cache = CurveCache::default();
            return Some(curve);
        }
        // Highlight text is read live by the tooltip and never affects density.
        let activity = plugins.window().timeline_activity();
        timeline.activity_cache.resolve(
            duration,
            activity.iter().map(|s| (s.start_ms.0, s.count, s.likes)),
            || super::highlights::density(activity, duration),
        )
    }

    /// Synchronizes the pre-rasterized timeline curve sprites for the current
    /// frame before [`super::state::PresentedImages::take_retired`] collects
    /// retired GPU textures. Reuses sprites while samples, theme and DPI match.
    pub(in crate::ui) fn sync_timeline_curve_sprites(&mut self, t: ThemeTokens, scale_factor: f32) {
        if !self.settings().timeline_curve
            || self.settings().timeline_visibility == TimelineVisibility::Never
        {
            self.timeline_curve.clear_sprites();
            return;
        }
        let state = self.playback_view().state();
        let duration = state.duration;
        if state.is_live || !duration.is_finite() || duration <= 0. {
            self.timeline_curve.clear_sprites();
            return;
        }
        let plugin_curve = self.plugin_timeline_curve(duration);
        let curve = self.timeline_curve.displayed_curve(plugin_curve);
        self.timeline_curve
            .sync_sprites_for_curve(curve, duration, t, scale_factor);
    }

    fn start_stream_curve(&mut self, source: CurveSource, cx: &mut Context<Self>) {
        let cancel = CancelToken::default();
        let signal = cancel.clone();
        let task = cx.spawn(async move |this, cx| {
            // Give native metadata a chance to arrive before spending extra bandwidth.
            cx.background_executor().timer(SETTLE_DELAY).await;
            let probe = this.update(cx, |shell, _| {
                let duration = shell.playback_view().state().duration;
                if signal.is_cancelled() || shell.timeline_curve_source().as_ref() != Some(&source)
                {
                    return None;
                }
                let track = shell.playback_view().selected_track(TrackKind::Audio)?;
                shell
                    .plugins()
                    .window()
                    .stream_loudness_probe(track, duration, signal.clone())
            });
            let curve = match probe {
                Ok(Some(probe)) => cx.background_executor().spawn(async move { probe() }).await,
                _ => None,
            };
            let _ = this.update(cx, |shell, cx| {
                if signal.is_cancelled() || shell.timeline_curve.source.as_ref() != Some(&source) {
                    return;
                }
                shell.timeline_curve.job = None;
                if shell.timeline_curve_source().as_ref() == Some(&source) {
                    shell.timeline_curve.curve = curve.map(Into::into);
                    shell.sync_media_views(cx);
                    shell.notify_ui(cx);
                }
            });
        });
        self.timeline_curve.job = Some(ScanJob {
            cancel,
            _task: task,
        });
    }

    /// Keeps the scan bound to the current file and audio track.
    pub(in crate::ui) fn sync_timeline_curve(&mut self, cx: &mut Context<Self>) {
        let source = self.timeline_curve_source();
        if self.timeline_curve.source == source {
            return;
        }
        self.timeline_curve.stop();
        self.timeline_curve.source.clone_from(&source);
        let (path, track) = match source {
            Some(CurveSource::Local(path, track)) => (path, track),
            Some(stream @ CurveSource::Stream { .. }) => {
                self.start_stream_curve(stream, cx);
                return;
            }
            None => return,
        };
        let cancel = CancelToken::default();
        let signal = cancel.clone();
        let task = cx.spawn(async move |this, cx| {
            let key = cx
                .background_executor()
                .spawn(async move { LoudnessKey::read(&path, track) })
                .await;
            let Some(key) = key else {
                return;
            };
            let known = this.update(cx, |shell, cx| {
                let known = shell.timeline_curve.recall(&key);
                if let Some(curve) = &known {
                    shell.timeline_curve.curve.clone_from(curve);
                    shell.notify_ui(cx);
                }
                known.is_some()
            });
            if known.unwrap_or(true) {
                return;
            }
            cx.background_executor().timer(SETTLE_DELAY).await;
            let Ok(duration) = this.update(cx, |shell, _| shell.playback_view().state().duration)
            else {
                return;
            };
            let Some(mut scan) = LoudnessScan::new(key.clone(), duration) else {
                return;
            };
            loop {
                let token = signal.clone();
                let (next, step) = cx
                    .background_executor()
                    .spawn(async move {
                        let step = scan.step(&token);
                        (scan, step)
                    })
                    .await;
                scan = next;
                if signal.is_cancelled() {
                    return;
                }
                let curve = scan.curve().map(Into::into);
                let stopped = this.update(cx, |shell, cx| {
                    let stopped = shell.timeline_curve.apply_scan_step(&key, step, curve);
                    shell.notify_ui(cx);
                    stopped
                });
                if stopped.unwrap_or(true) {
                    return;
                }
                cx.background_executor().timer(STEP_PACING).await;
            }
        });
        self.timeline_curve.job = Some(ScanJob {
            cancel,
            _task: task,
        });
    }
}

/// Samples plugin heat onto the shared curve. Gaps between ranges stay at zero.
fn heat_curve(heat: &[HeatRange], duration: f64) -> Option<AudienceCurve> {
    // The host validates non-overlapping intervals. An explicit zero is
    // measured heat too, even when it covers a long quiet passage.
    let mut covered = 0.;
    let mut samples = vec![0_f32; CURVE_POINTS];
    let slot = |ms: u64| (ms as f64 / 1000. / duration).clamp(0., 1.) * CURVE_POINTS as f64;
    for range in heat {
        let (start, end) = (slot(range.start_ms.0), slot(range.end_ms.0));
        if end <= start {
            continue;
        }
        covered += end - start;
        let level = f32::from(range.intensity) / 100.;
        for sample in &mut samples[start.floor() as usize..end.ceil() as usize] {
            *sample = sample.max(level);
        }
    }
    samples
        .iter()
        .any(|sample| *sample > 0.)
        .then(|| AudienceCurve::new(smooth_curve(&samples), covered))
}

fn rgba_to_bgra(rgba: Rgba) -> [u8; 4] {
    let to_u8 = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    [to_u8(rgba.b), to_u8(rgba.g), to_u8(rgba.r), to_u8(rgba.a)]
}

/// Evaluates the exact midpoint quadratic spline through `curve` at sample coordinate
/// `u ∈ [0, curve.len() - 1]` (matching the filled Bezier curve geometry).
fn eval_curve_spline(curve: &[f32], u: f32) -> f32 {
    let n = curve.len();
    debug_assert!(n >= 2);
    let y = |idx: usize| curve[idx].clamp(0., 1.);
    if n == 2 {
        let t = u.clamp(0., 1.);
        return y(0) + (y(1) - y(0)) * t;
    }
    let last = (n - 1) as f32;
    let x = u.clamp(0., last);
    if x < 1.5 {
        // First quadratic segment: P0=(0,y0), ctrl=(1,y1), end=(1.5,(y1+y2)/2).
        // x(t) = 2t - 0.5 t^2 => t = 2 - sqrt(4 - 2x).
        let t = (2. - (4. - 2. * x).max(0.).sqrt()).clamp(0., 1.);
        let omt = 1. - t;
        let end_y = 0.5 * (y(1) + y(2));
        return omt * omt * y(0) + 2. * omt * t * y(1) + t * t * end_y;
    }
    if x >= last - 0.5 {
        // Closing line segment from midpoint M_{n-2} at (n - 1.5) to P_{n-1} at (n - 1).
        let t = ((x - (last - 0.5)) * 2.).clamp(0., 1.);
        let start_y = 0.5 * (y(n - 2) + y(n - 1));
        return start_y + (y(n - 1) - start_y) * t;
    }
    // Interior quadratic segments: start=(i-0.5), ctrl=i, end=(i+0.5) => x(t) = (i-0.5) + t.
    let i = (x + 0.5).floor() as usize;
    let i = i.clamp(2, n - 2);
    let t = (x - (i as f32 - 0.5)).clamp(0., 1.);
    let omt = 1. - t;
    0.5 * omt * omt * y(i - 1) + (0.5 + t - t * t) * y(i) + 0.5 * t * t * y(i + 1)
}

/// Share the display transform between the thumb and the rasterized silhouette.
fn curve_height(curve: &[f32], ratio: f32) -> f32 {
    // RMS, activity and navigation all refer to the centre of each time bin.
    let u = ratio.clamp(0., 1.) * curve.len() as f32 - 0.5;
    let amp = eval_curve_spline(curve, u).clamp(0., 1.);
    CURVE_BASE_H + (CURVE_MAX_H - CURVE_BASE_H) * amp.powf(0.8)
}

/// Rasterizes `(played, rest)` straight-BGRA [`RenderImage`] sprites with 4-tap
/// horizontal supersampling and exact analytical vertical edge coverage.
///
/// Every pixel stores the constant `(b, g, r)` color and varies only `a` so
/// GPU bilinear magnification never blends dark RGB fringes along the curve edge.
fn rasterize_curve_sprites(
    curve: &[f32],
    width: u32,
    height: u32,
    played_bgra: [u8; 4],
    rest_bgra: [u8; 4],
) -> Option<CurveSprites> {
    if curve.len() < 2 || width == 0 || height == 0 {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let h_f = height as f32;
    let scale = h_f / CURVE_MAX_H;
    let inv_w = 1. / width as f32;
    const SUB_OFFSETS: [f32; 4] = [0.125, 0.375, 0.625, 0.875];

    // Precompute the 4 sub-column top-edge Y coordinates once per pixel column.
    let mut col_tops = Vec::with_capacity(w);
    for px in 0..w {
        let mut tops = [h_f; 4];
        for (k, &off) in SUB_OFFSETS.iter().enumerate() {
            let ratio = (px as f32 + off) * inv_w;
            tops[k] = h_f - curve_height(curve, ratio) * scale;
        }
        col_tops.push(tops);
    }

    let len = w.checked_mul(h)?.checked_mul(4)?;
    let mut played_buf = vec![0u8; len];
    let mut rest_buf = vec![0u8; len];
    let played_a = f32::from(played_bgra[3]);
    let rest_a = f32::from(rest_bgra[3]);

    for py in 0..h {
        let row_bottom = (py + 1) as f32;
        let row_offset = py * w * 4;
        for (px, tops) in col_tops.iter().enumerate() {
            // Keep a crisp contour and fade its fill toward the baseline.
            let mut cov = 0.;
            for top in tops {
                let depth = row_bottom - top;
                let area = depth.clamp(0., 1.);
                let interior = (depth - CREST_H * scale).clamp(0., 1.);
                let fade = (h_f - row_bottom + 0.5) / (h_f - top);
                cov += (area - interior + interior * (0.035 + 0.38 * fade)) * 0.25;
            }
            let idx = row_offset + px * 4;
            played_buf[idx] = played_bgra[0];
            played_buf[idx + 1] = played_bgra[1];
            played_buf[idx + 2] = played_bgra[2];
            played_buf[idx + 3] = (cov * played_a).round() as u8;

            rest_buf[idx] = rest_bgra[0];
            rest_buf[idx + 1] = rest_bgra[1];
            rest_buf[idx + 2] = rest_bgra[2];
            rest_buf[idx + 3] = (cov * rest_a).round() as u8;
        }
    }

    let played = crate::platform::render_image_from_bgra(width, height, played_buf)?;
    let rest = crate::platform::render_image_from_bgra(width, height, rest_buf)?;
    Some(CurveSprites { played, rest })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::state::{AudioCoverState, PresentedImages, ThumbCache, VideoPreviewUiState};
    use iris_api::v2::WireU64;

    #[test]
    fn heat_maps_onto_the_curve_by_time() {
        let range = |start, end, intensity| HeatRange {
            start_ms: WireU64(start),
            end_ms: WireU64(end),
            intensity,
        };
        let curve = heat_curve(&[range(0, 50_000, 40), range(50_000, 75_000, 100)], 100.).unwrap();
        assert!(!curve.complete);
        let curve = curve.samples;
        assert_eq!(curve.len(), CURVE_POINTS);
        assert!((curve[60] - 0.4).abs() < 1e-3);
        assert!((curve[160] - 1.).abs() < 1e-3);
        assert_eq!(curve[230], 0.);
        // A range shorter than one sample still shows, and one past the end is ignored.
        assert!(heat_curve(&[range(10_000, 10_010, 80)], 100.).is_some());
        assert!(heat_curve(&[range(200_000, 300_000, 80)], 100.).is_none());
        assert!(heat_curve(&[], 100.).is_none());
    }

    #[test]
    fn sparse_comments_leave_audio_visible_through_the_end_and_peaks_use_the_same_bins() {
        use iris_api::v2::enhance::ActivitySample;
        let duration = 1643.;
        let comments = [(0, 10), (4, 1), (5, 1), (32, 2)].map(|(i, count)| ActivitySample {
            start_ms: WireU64(i * 12836),
            count,
            likes: 0,
            preview: String::new(),
        });
        let heat = super::super::highlights::density(&comments, duration).unwrap();
        assert!(!heat.complete);
        let mut audio = vec![0.15; CURVE_POINTS];
        audio[128] = 0.8;
        audio[245] = 0.95;
        let mut state = TimelineCurveState::default();
        // Late audio augments the existing comments even when paused.
        assert!(Arc::ptr_eq(
            &state.displayed_curve(Some(heat.clone())),
            &heat.samples
        ));
        state.curve = Some(audio.clone().into());
        let mixed = state.displayed_curve(Some(heat.clone()));
        assert_eq!(mixed[0], 1.);
        assert!(mixed[8] > audio[8] && mixed[8] < mixed[0]);
        assert_eq!(&mixed[80..], &audio[80..]);
        assert!(Arc::ptr_eq(&state.displayed_curve(Some(heat)), &mixed));
        state.sync_sprites_for_curve(mixed, duration, ThemeTokens::default(), 2.);
        for bin in [128, 245] {
            let time = (bin as f64 + 0.5) * duration / CURVE_POINTS as f64;
            assert!(state.peaks().contains(&time));
            let crest = |offset: f32| {
                state
                    .crest_height((bin as f32 + 0.5 + offset) / CURVE_POINTS as f32)
                    .unwrap()
            };
            assert!(crest(0.) > crest(-0.25) && crest(0.) > crest(0.25));
        }
        // Disabling the mode or changing track must drop old live and mixed samples.
        state.stop();
        assert!(state.peaks().is_empty());
        assert!(state.displayed_curve(None).iter().all(|&v| v == 0.));
    }

    #[test]
    fn complete_platform_heat_including_quiet_ranges_supersedes_audio() {
        let range = |start, end, intensity| HeatRange {
            start_ms: WireU64(start),
            end_ms: WireU64(end),
            intensity,
        };
        let mut state = TimelineCurveState {
            source: Some(CurveSource::Stream {
                generation: 1,
                track: 2,
                revision: 1,
            }),
            ..Default::default()
        };
        assert!(state.needs_live_levels());
        state.record_stream_level(200, 1.);
        let heat = [range(0, 30_000, 80), range(30_000, 100_000, 0)];
        let sparse = state.memoized_heat_curve(&heat[..1], 100.).unwrap();
        let mixed = state.displayed_curve(Some(sparse));
        assert!((mixed[15] - 0.8).abs() < 1e-3);
        assert!(mixed[200] > 0.);
        let full = state.memoized_heat_curve(&heat, 100.).unwrap();
        assert!(full.complete);
        let displayed = state.displayed_curve(Some(full.clone()));
        assert!(Arc::ptr_eq(&displayed, &full.samples));
        assert_eq!(displayed[200], 0.);
        assert!(state.mixed.is_none());
        state.stop();
        assert!(!state.needs_live_levels());
        assert!(state.stream_levels.is_empty());
        assert!(state.displayed_curve(None).iter().all(|&v| v == 0.));
    }

    #[test]
    fn finished_curves_are_bounded_and_survive_a_media_change() {
        // Any regular file has a key.
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let key = |track| LoudnessKey::read(&path, track).unwrap();
        let mut state = TimelineCurveState::default();
        for track in 1..=MAX_CACHED_CURVES as i64 {
            state.remember(key(track), Some(vec![0.5].into()));
        }
        // Recalling the oldest entry protects it from the next eviction.
        assert!(state.recall(&key(1)).is_some());
        state.remember(key(1000), None);
        assert_eq!(state.finished.len(), MAX_CACHED_CURVES);
        assert!(state.recall(&key(2)).is_none());
        assert_eq!(state.recall(&key(1000)), Some(None));
        state.stop();
        assert!(state.recall(&key(1)).is_some());
        state.clear();
        assert!(state.recall(&key(1)).is_none());
    }

    #[test]
    fn failed_scans_stay_visible_without_poisoning_reselection_or_retrying_in_place() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let key = LoudnessKey::read(&path, 1).unwrap();
        let source = Some(CurveSource::Local(path, 1));
        let mut state = TimelineCurveState {
            source: source.clone(),
            ..Default::default()
        };
        for curve in [None, Some(Arc::<[f32]>::from([0.5, 0.]))] {
            assert!(state.apply_scan_step(&key, Err(anyhow::anyhow!("timeout")), curve.clone()));
            assert_eq!(state.curve, curve);
            assert_eq!(state.source, source);
            state.stop();
            assert!(state.recall(&key).is_none());
            state.source.clone_from(&source);
        }
        assert!(!state.apply_scan_step(&key, Ok(false), None));
        assert!(state.recall(&key).is_none());
        assert!(state.apply_scan_step(&key, Ok(true), None));
        state.stop();
        assert_eq!(state.recall(&key), Some(None));
    }

    #[test]
    fn spline_evaluator_matches_endpoints_flats_and_linear_ramps() {
        let flat = [0.6_f32; 16];
        for i in 0..=30 {
            let u = i as f32 * 0.5;
            assert!((eval_curve_spline(&flat, u) - 0.6).abs() < 1e-5);
        }
        let ramp = [0.0, 0.25, 0.5, 0.75, 1.0];
        assert!((eval_curve_spline(&ramp, 0.) - 0.).abs() < 1e-5);
        assert!((eval_curve_spline(&ramp, 2.) - 0.5).abs() < 1e-5);
        assert!((eval_curve_spline(&ramp, 4.) - 1.).abs() < 1e-5);
        assert!((eval_curve_spline(&[0.2, 0.8], 0.5) - 0.5).abs() < 1e-5);
    }

    #[test]
    fn rasterizer_preserves_straight_bgra_rgb_and_rejects_degenerate_inputs() {
        assert!(
            rasterize_curve_sprites(&[1.], 64, 20, [10, 20, 30, 128], [1, 2, 3, 100]).is_none()
        );
        assert!(
            rasterize_curve_sprites(&[0., 1.], 0, 20, [10, 20, 30, 128], [1, 2, 3, 100]).is_none()
        );

        let played_bgra = [200, 150, 100, 128];
        let rest_bgra = [40, 50, 60, 153];
        let sprites =
            rasterize_curve_sprites(&[0., 0., 1., 1.], 16, 20, played_bgra, rest_bgra).unwrap();
        let bytes = sprites.played.as_bytes(0).unwrap();
        // Every pixel must carry constant RGB (even where alpha is 0) to prevent dark fringes.
        for chunk in bytes.as_chunks::<4>().0 {
            assert_eq!(&chunk[..3], &played_bgra[..3]);
        }
        // Top-left is above the quiet floor -> alpha 0; the full-height crest is brighter than its interior.
        assert_eq!(bytes[3], 0);
        let bottom_right = ((19 * 16) + 15) * 4;
        let crest = bytes[15 * 4 + 3];
        let fill = bytes[bottom_right + 3];
        assert!(crest > fill && fill > 0 && crest <= played_bgra[3]);
        let middle = bytes[(10 * 16 + 15) * 4 + 3];
        assert!(crest > middle && middle > fill);
        assert_eq!(curve_height(&[0., 1.], 0.), CURVE_BASE_H);
        assert_eq!(curve_height(&[0., 1.], 1.), CURVE_MAX_H);
        let flat = rasterize_curve_sprites(&[0., 0.], 16, 22, played_bgra, rest_bgra).unwrap();
        let pixels = flat.rest.as_bytes(0).unwrap();
        assert_eq!(pixels[19 * 16 * 4 + 3], 0);
        assert!(pixels[20 * 16 * 4 + 3] > 0);
    }

    #[test]
    fn heat_cache_and_sprite_cache_reuse_identities_and_retire_old_textures() {
        let mut state = TimelineCurveState::default();
        let range = [HeatRange {
            start_ms: WireU64(0),
            end_ms: WireU64(50_000),
            intensity: 80,
        }];
        let first = state.memoized_heat_curve(&range, 100.).unwrap().samples;
        let second = state.memoized_heat_curve(&range, 100.).unwrap().samples;
        assert!(Arc::ptr_eq(&first, &second));

        let t = ThemeTokens::default();
        state.sync_sprites_for_curve(Arc::clone(&first), 100., t, 2.);
        let rev_after_create = state.live_image_revision();
        let sp1 = state.sprites().unwrap();

        // Repeated steady frames with identical curve, theme, and DPI must not re-rasterize.
        state.sync_sprites_for_curve(Arc::clone(&second), 100., t, 2.);
        assert_eq!(state.live_image_revision(), rev_after_create);
        assert_eq!(state.sprites().unwrap().played.id, sp1.played.id);

        // Register in PresentedImages, then replace on DPI change and verify both old textures retire.
        let mut presented = PresentedImages::default();
        let video = VideoPreviewUiState::default();
        let photos = ThumbCache::default();
        let svgs = AudioCoverState::default();
        let audio = AudioCoverState::default();
        assert!(
            presented
                .take_retired(&video, &photos, &svgs, &audio, &state, [None; 3])
                .is_empty()
        );

        state.sync_sprites_for_curve(first, 100., t, 1.);
        assert!(state.live_image_revision() > rev_after_create);
        let retired = presented.take_retired(&video, &photos, &svgs, &audio, &state, [None; 3]);
        assert_eq!(retired.len(), 2);
        assert!(retired.iter().any(|img| img.id == sp1.played.id));
        assert!(retired.iter().any(|img| img.id == sp1.rest.id));

        // Stopping clears the sprites and retires the replacement textures cleanly.
        let sp2 = state.sprites().unwrap();
        state.stop();
        assert!(state.sprites().is_none());
        let retired = presented.take_retired(&video, &photos, &svgs, &audio, &state, [None; 3]);
        assert_eq!(retired.len(), 2);
        assert!(retired.iter().any(|img| img.id == sp2.played.id));
        assert!(retired.iter().any(|img| img.id == sp2.rest.id));
    }
}
