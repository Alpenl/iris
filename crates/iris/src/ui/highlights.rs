//! Timeline navigation uses the same samples as the rendered curve.
use super::WindowShell;
use gpui::Context;
use iris_api::v2::enhance::ActivitySample;
use iris_core::player::{CURVE_POINTS, smooth_curve};

#[derive(Clone)]
pub(super) struct AudienceCurve {
    pub samples: std::sync::Arc<[f32]>,
    pub complete: bool,
}

impl AudienceCurve {
    pub(super) fn new(samples: Vec<f32>, covered: f64) -> Self {
        // Ignore rounding gaps and small holes totalling less than 1/32
        // of the timeline. A burst at the start can't cover the ending.
        Self {
            complete: covered > CURVE_POINTS as f64 * 31. / 32.,
            samples: samples.into(),
        }
    }
}

pub(super) fn density(activity: &[ActivitySample], duration: f64) -> Option<AudienceCurve> {
    if activity.is_empty() || !duration.is_finite() || duration <= 0. {
        return None;
    }
    // A comment is a discrete event. Pad both edges of the five-tap filter
    // with zeros so the same comment carries the same weight at 00:00.
    let mut levels = [0_f32; CURVE_POINTS + 4];
    for s in activity {
        let bin = (s.start_ms.0 as f64 / (1000. * duration) * CURVE_POINTS as f64) as usize;
        if bin < CURVE_POINTS {
            levels[bin + 2] += s.count as f32 + (s.likes as f32).ln_1p();
        }
    }
    let mut levels = smooth_curve(&levels)[2..CURVE_POINTS + 2].to_vec();
    let max = levels.iter().copied().fold(0., f32::max);
    if max <= 0. {
        return None;
    }
    // Don't promote a single comment to the strongest possible highlight.
    // Above three weighted events per smoothed bin keep relative contrast.
    let scale = max.max(3.);
    // A single event spread over five bins by the filter still contributes
    // only one bin of coverage. Cap dense bursts before summing in time.
    let mut covered = 0.;
    for v in &mut levels {
        covered += f64::from(v.min(1.));
        *v = (*v / scale).sqrt();
    }
    Some(AudienceCurve::new(levels, covered))
}

pub(super) fn peaks(curve: &[f32], duration: f64) -> Vec<f64> {
    if curve.len() < 3 || !duration.is_finite() || duration <= 0. {
        return Vec::new();
    }
    let max = curve.iter().copied().fold(0., f32::max);
    let min = curve.iter().copied().fold(max, f32::min);
    if max - min < 0.02 {
        return Vec::new();
    }
    let mut candidates: Vec<_> = curve
        .iter()
        .enumerate()
        .filter(|&(i, &v)| {
            v >= min + 0.45 * (max - min)
                && (i == 0 || v > curve[i - 1])
                && (i + 1 == curve.len() || v >= curve[i + 1])
        })
        .collect();
    candidates.sort_by(|a, b| b.1.total_cmp(a.1));
    let mut result = Vec::new();
    for (i, _) in candidates {
        let t = (i as f64 + 0.5) * duration / curve.len() as f64;
        if result
            .iter()
            .all(|p: &f64| (t - p).abs() >= (duration / 8.).clamp(2., 24.))
        {
            result.push(t);
            if result.len() == 10 {
                break;
            }
        }
    }
    result.sort_by(f64::total_cmp);
    result
}

#[derive(Default)]
pub(super) struct Highlights {
    pub generation: u64,
    clips: std::collections::VecDeque<(f64, f64)>,
    waiting: bool,
}

impl WindowShell {
    pub(super) fn wants_stream_levels(&self) -> bool {
        self.settings().timeline_curve
            && self.workbench_seekable()
            && !self.settings().privacy_mode
            && self.playback_view().current().is_none()
            && self.timeline_curve.needs_live_levels()
            && self.settings().timeline_visibility != iris_core::settings::TimelineVisibility::Never
    }

    pub(super) fn sample_stream_levels(&mut self) {
        if !self.wants_stream_levels() {
            return;
        }
        let view = self.playback_view();
        let st = view.state();
        if st.buffering || st.paused || st.ended {
            return;
        }
        let Some(frame) = view.audio_analysis_frame() else {
            return;
        };
        let v = frame.levels.iter().map(|v| v.rms_db).fold(-72., f32::max);
        let i = (st.time_pos / st.duration * CURVE_POINTS as f64) as usize;
        if v > -72. && i < CURVE_POINTS {
            let value = ((v + 72.) / 72.).clamp(0., 1.);
            self.timeline_curve.record_stream_level(i, value);
        }
    }

    pub(super) fn highlight_preview(&self, time: f64) -> Option<String> {
        if !self.settings().timeline_curve {
            return None;
        }
        let duration = self.playback_view().state().duration;
        let peak = *self
            .timeline_curve
            .peaks()
            .iter()
            .min_by(|a, b| (**a - time).abs().total_cmp(&(**b - time).abs()))?;
        if (peak - time).abs() > (duration / 128.).max(1.) {
            return None;
        }
        let sample = self
            .plugins()
            .window()
            .timeline_activity()
            .iter()
            .filter(|v| {
                !v.preview.is_empty()
                    && ((v.start_ms.0 as f64) / 1000. - peak).abs() <= (duration / 64.).max(3.)
            })
            .max_by_key(|v| (v.likes, v.count));
        let label = self.ui_locale().pick("高能", "Highlight");
        Some(sample.map_or_else(|| label.to_string(), |v| format!("{label} · {}", v.preview)))
    }

    fn go_highlight(&mut self, time: f64, cx: &mut Context<Self>) -> bool {
        let out = self.app.seek_absolute(time);
        let ok = out.error.is_none();
        self.apply_playback_action(out, cx);
        ok
    }

    pub(super) fn highlight_action(&mut self, action: HighlightAction, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_app_menu();
        let loc = self.ui_locale();
        let playing = !self.highlights.clips.is_empty();
        self.highlights.clips.clear();
        if playing && matches!(action, HighlightAction::Play) {
            return self.show_osd(loc.pick("已退出精彩片段连播", "Highlights off"), cx);
        }
        if !self.workbench_seekable()
            || self.highlights.generation != self.playback().committed_generation()
        {
            return;
        }
        let st = self.playback_view().state();
        let (now, duration, paused) = (st.time_pos, st.duration, st.paused);
        let points = self.timeline_curve.peaks();
        if points.is_empty() {
            return self.show_osd(loc.pick("暂无高能点", "No highlights yet"), cx);
        }
        match action {
            HighlightAction::Next => {
                if let Some(&point) = points.iter().find(|&&p| p > now + 0.5) {
                    self.go_highlight(point, cx);
                } else {
                    self.show_osd(loc.pick("已是最后一个高能点", "No more highlights"), cx)
                }
            }
            HighlightAction::Note => {
                if let Some(&point) = points
                    .iter()
                    .min_by(|a, b| (**a - now).abs().total_cmp(&(**b - now).abs()))
                {
                    self.note_highlight(point, cx);
                }
            }
            HighlightAction::Play => {
                let half = (duration / 24.).clamp(1., 7.);
                self.highlights.clips = points
                    .iter()
                    .map(|&t| ((t - half).max(0.), (t + half).min(duration)))
                    .collect();
                if self.begin_highlight_clip(cx) && paused {
                    let out = self.app.playback_mut().toggle_pause();
                    self.apply_playback_action(out, cx);
                }
            }
        }
    }

    fn begin_highlight_clip(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(&(start, _)) = self.highlights.clips.front() else {
            return false;
        };
        if !self.go_highlight(start, cx) {
            self.highlights.clips.clear();
            return false;
        }
        self.highlights.waiting = true;
        self.show_osd(
            self.ui_locale().pick("精彩片段连播", "Playing highlights"),
            cx,
        );
        true
    }

    pub(super) fn step_highlights(&mut self, seeked: bool, settled: bool, cx: &mut Context<Self>) {
        let generation = self.playback().committed_generation();
        if self.highlights.generation != generation
            || !self.workbench_seekable()
            || !self.settings().timeline_curve
        {
            self.highlights = Highlights {
                generation,
                ..Default::default()
            };
            self.timeline_curve.reset_stream();
            return;
        }
        let Some(&(start, end)) = self.highlights.clips.front() else {
            return;
        };
        let st = self.playback_view().state();
        if self.chrome.scrub.seeking || (seeked && !self.highlights.waiting) {
            self.highlights.clips.clear();
            return;
        }
        if self.highlights.waiting {
            if settled || (st.time_pos >= start - 0.25 && st.time_pos < end && !seeked) {
                self.highlights.waiting = false;
            }
            return;
        }
        if !st.paused && st.time_pos >= end {
            self.highlights.clips.pop_front();
            if self.highlights.clips.is_empty() {
                let out = self.app.playback_mut().toggle_pause();
                self.apply_playback_action(out, cx);
                self.show_osd(
                    self.ui_locale()
                        .pick("精彩片段播放完毕", "Highlights finished"),
                    cx,
                );
            } else {
                self.begin_highlight_clip(cx);
            }
        }
    }
}

pub(super) enum HighlightAction {
    Next,
    Play,
    Note,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_isolated_comment_is_subtle_and_has_equal_weight_at_both_edges() {
        let comment = |bin: u64| ActivitySample {
            start_ms: iris_api::v2::WireU64(bin * 1000),
            count: 1,
            likes: 0,
            preview: String::new(),
        };
        let levels = density(&[comment(0), comment(128), comment(255)], 256.)
            .unwrap()
            .samples;
        assert_eq!(levels[0], levels[128]);
        assert_eq!(levels[0], levels[255]);
        assert!(levels[0] > 0. && levels[0] < 0.4);
        assert_eq!(levels[3], 0.);
        assert!(density(&[comment(256)], 256.).is_none());
    }

    #[test]
    fn evenly_spaced_isolated_comments_still_need_audio_but_dense_activity_does_not() {
        let mut samples: Vec<_> = (0..128_u64)
            .map(|i| ActivitySample {
                start_ms: iris_api::v2::WireU64(i * 2000),
                count: 1,
                likes: 0,
                preview: String::new(),
            })
            .collect();
        let sparse = density(&samples, 256.).unwrap();
        assert!(sparse.samples.iter().all(|&v| v > 0.));
        assert!(!sparse.complete);
        for s in &mut samples {
            s.count = 12;
        }
        assert!(density(&samples, 256.).unwrap().complete);
        samples.truncate(30);
        assert!(!density(&samples, 256.).unwrap().complete);
    }

    #[test]
    fn distinct_peaks_respect_likes_and_skip_flat_curves() {
        let sample = |ms, likes| ActivitySample {
            start_ms: iris_api::v2::WireU64(ms),
            count: 2,
            likes,
            preview: String::new(),
        };
        let curve = density(&[sample(25000, 0), sample(75000, 10)], 100.)
            .unwrap()
            .samples;
        assert!(curve[192] > curve[64]);
        let peaks = peaks(&curve, 100.);
        assert_eq!(peaks.len(), 2);
        assert!((peaks[0] - 25.).abs() < 1.);
        assert!(super::peaks(&[0.5; 256], 100.).is_empty());
    }
}
