use super::super::{WindowShell, kit::stable_element_id, views::model_listener};
use crate::theme::ThemeTokens;
use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, div, px, relative,
};
use iris_api::v2::enhance::HeatRange;
use iris_app::can_seek_skip_range;
use iris_core::player::{CURVE_POINTS, smooth_curve};
use std::sync::Arc;

// Plugin timeline ranges may be replaced while the track remains mounted.
// Keep the hit target tied to the range identity instead of its current index.
fn skip_range_id(start_ms: u64, end_ms: u64, label: &str) -> gpui::ElementId {
    stable_element_id("plugin-skip", (start_ms, end_ms, label))
}

/// Samples plugin heat onto the shared curve. Gaps between ranges stay at zero.
fn heat_curve(heat: &[HeatRange], duration: f64) -> Option<Arc<[f32]>> {
    let mut samples = vec![0_f32; CURVE_POINTS];
    let slot = |ms: u64| (ms as f64 / 1000. / duration).clamp(0., 1.) * CURVE_POINTS as f64;
    for range in heat {
        let (start, end) = (slot(range.start_ms.0), slot(range.end_ms.0));
        if end <= start {
            continue;
        }
        let level = f32::from(range.intensity) / 100.;
        for sample in &mut samples[start.floor() as usize..end.ceil() as usize] {
            *sample = sample.max(level);
        }
    }
    samples
        .iter()
        .any(|sample| *sample > 0.)
        .then(|| smooth_curve(&samples).into())
}

impl WindowShell {
    /// Plugin heat describes the media better than its volume, so it wins.
    pub(in crate::ui) fn active_timeline_curve(&self, duration: f64) -> Option<Arc<[f32]>> {
        self.plugins()
            .timeline_ranges()
            .and_then(|(heat, _)| heat_curve(heat, duration))
            .or_else(|| self.timeline_curve.curve().cloned())
    }
}

pub(in crate::ui) fn plugin_timeline_ranges(
    model: &Entity<WindowShell>,
    duration: f64,
    track_bottom: f32,
    hit_h: f32,
    t: ThemeTokens,
    cx: &App,
) -> Vec<AnyElement> {
    if !duration.is_finite() || duration <= 0. {
        return Vec::new();
    }
    let m = model.read(cx);
    let loc = m.ui_locale();
    let Some((_, skip)) = m.plugins().timeline_ranges() else {
        return Vec::new();
    };
    let ratio = |ms: u64| ((ms as f64 / 1000.) / duration).clamp(0., 1.) as f32;
    let mut marks = Vec::new();
    let generation = m.plugins().generation();
    for range in skip.iter() {
        let (start, end) = (ratio(range.start_ms.0), ratio(range.end_ms.0));
        if end <= start {
            continue;
        }
        let target = (range.end_ms.0 as f64 / 1000.).min(duration);
        let target_ratio = (target / duration).clamp(0., 1.) as f32;
        let label = range.label.clone();
        marks.push(
            div()
                .id(skip_range_id(
                    range.start_ms.0,
                    range.end_ms.0,
                    &range.label,
                ))
                .absolute()
                .top_0()
                .left(relative(start))
                .w(relative(end - start))
                .h(px(hit_h))
                .cursor_pointer()
                .tooltip(crate::ui::kit::tip(
                    format!("{} · {}", loc.pick("跳过", "Skip"), range.label),
                    None,
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    model_listener(model, move |this, _, _, cx| {
                        cx.stop_propagation();
                        if can_seek_skip_range(
                            generation,
                            this.plugins().generation(),
                            this.plugins().timeline_ranges().is_some(),
                        ) {
                            let out = this.app.seek_absolute(target);
                            let ok = out.error.is_none();
                            this.apply_playback_action(out, cx);
                            if ok {
                                this.schedule_seek_preview_timeout(Some(target_ratio), cx);
                                let loc = this.ui_locale();
                                let ts = iris_core::player::format_time(target);
                                let prefix = loc.pick("已跳过", "Skipped");
                                let trimmed = label.trim();
                                let osd = if trimmed.is_empty() {
                                    format!("{prefix} · {ts}")
                                } else {
                                    format!("{prefix} {trimmed} · {ts}")
                                };
                                this.show_osd(osd, cx);
                            }
                        }
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(track_bottom))
                        .left_0()
                        .right_0()
                        .h(px(4.))
                        .bg(t.text_muted),
                )
                .into_any_element(),
        );
    }
    marks
}

#[cfg(test)]
mod tests {
    use super::{heat_curve, skip_range_id};
    use iris_api::v2::{WireU64, enhance::HeatRange};
    use iris_core::player::CURVE_POINTS;

    #[test]
    fn heat_maps_onto_the_curve_by_time() {
        let range = |start, end, intensity| HeatRange {
            start_ms: WireU64(start),
            end_ms: WireU64(end),
            intensity,
        };
        let curve = heat_curve(&[range(0, 50_000, 40), range(50_000, 75_000, 100)], 100.).unwrap();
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
    fn skip_range_identity_follows_range_content() {
        assert_eq!(
            skip_range_id(1_000, 2_000, "intro"),
            skip_range_id(1_000, 2_000, "intro")
        );
        assert_ne!(
            skip_range_id(1_000, 2_000, "intro"),
            skip_range_id(2_000, 3_000, "intro")
        );
    }
}
