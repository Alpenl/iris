use super::super::{WindowShell, views::model_listener};
use crate::theme::ThemeTokens;
use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton,
    StatefulInteractiveElement, Styled, div, px, relative,
};
use iris_app::can_seek_skip_range;

pub(in crate::ui) fn plugin_timeline_ranges(
    model: &Entity<WindowShell>,
    duration: f64,
    track_top: f32,
    track_bottom: f32,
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
    for (index, range) in skip.iter().enumerate() {
        let (start, end) = (ratio(range.start_ms.0), ratio(range.end_ms.0));
        if end <= start {
            continue;
        }
        let target = (range.end_ms.0 as f64 / 1000.).min(duration);
        marks.push(
            div()
                .id(("plugin-skip", index))
                .absolute()
                .top(px(track_bottom))
                .left(relative(start))
                .w(relative(end - start))
                .h(px(4.))
                .bg(t.text_muted)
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
                            this.apply_playback_action(out, cx);
                        }
                    }),
                )
                .into_any_element(),
        );
    }
    marks
}
