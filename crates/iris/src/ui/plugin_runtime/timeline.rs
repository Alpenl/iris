use std::hash::{BuildHasher, RandomState};
use std::sync::LazyLock;
use std::time::Duration;

use super::super::{WindowShell, views::model_listener};
use crate::theme::ThemeTokens;
use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, div, px, relative,
};
use iris_app::can_seek_skip_range;

// Plugin timeline ranges may be replaced while the track remains mounted.
// Keep the hit target tied to the range identity instead of its current index.
static SKIP_RANGE_HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);

fn skip_range_id(start_ms: u64, end_ms: u64, label: &str) -> gpui::ElementId {
    gpui::ElementId::named_usize(
        "plugin-skip",
        SKIP_RANGE_HASHER.hash_one((start_ms, end_ms, label)) as usize,
    )
}

pub(in crate::ui) fn plugin_timeline_ranges(
    model: &Entity<WindowShell>,
    duration: f64,
    track_top: f32,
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
    let Some((heat, skip)) = m.plugins().timeline_ranges() else {
        return Vec::new();
    };
    let ratio = |ms: u64| ((ms as f64 / 1000.) / duration).clamp(0., 1.) as f32;
    let heat_top = (track_top - 3.).max(1.);
    let mut marks = Vec::new();
    for range in heat {
        let (start, end) = (ratio(range.start_ms.0), ratio(range.end_ms.0));
        if end <= start {
            continue;
        }
        let mut color = t.accent;
        color.a = range.intensity as f32 / 100.;
        marks.push(
            div()
                .absolute()
                .top(px(heat_top))
                .left(relative(start))
                .w(relative(end - start))
                .h(px(2.))
                .bg(color)
                .into_any_element(),
        );
    }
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
                            let out = this.app.playback_mut().seek_absolute(target);
                            let ok = out.error.is_none();
                            this.apply_playback_action(out, cx);
                            if ok {
                                this.chrome.scrub.seek_preview_ratio = Some(target_ratio);
                                this.chrome.scrub.seek_preview_timeout =
                                    Some(cx.spawn(async move |this, cx| {
                                        cx.background_executor()
                                            .timer(Duration::from_millis(350))
                                            .await;
                                        let _ = this.update(cx, |this, cx| {
                                            if !this.chrome.scrub.seeking
                                                && this
                                                    .chrome
                                                    .scrub
                                                    .seek_preview_ratio
                                                    .take()
                                                    .is_some()
                                            {
                                                this.notify_ui(cx);
                                            }
                                        });
                                    }));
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
    use super::skip_range_id;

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
