use super::{Desktop, SECONDARY};
use gpui::{Context, Role, div, prelude::*, px, rgb, rgba};
use std::time::{Duration, Instant};

/// Sample only frames handed to this window. Decoder FPS, GPU presentation
/// and dropped-frame counts cannot be inferred from coalesced updates.
#[derive(Default)]
pub(super) struct Received {
    total: u64,
    sample: Option<(Instant, u64)>,
    last: Option<Instant>,
    rate: Option<f64>,
}

impl Received {
    pub(super) fn frame(&mut self) {
        self.observe(Instant::now());
    }

    fn observe(&mut self, now: Instant) {
        self.total = self.total.saturating_add(1);
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) > Duration::from_secs(2))
        {
            self.sample = None;
            self.rate = None;
        }
        self.last = Some(now);
        let (begin, start) = *self.sample.get_or_insert((now, self.total));
        let elapsed = now.saturating_duration_since(begin);
        if elapsed >= Duration::from_secs(1) {
            self.rate = Some((self.total - start) as f64 / elapsed.as_secs_f64());
            self.sample = Some((now, self.total));
        }
    }
}

impl Desktop {
    pub(in crate::ui) fn stats_available(&self) -> bool {
        self.details_available()
    }

    pub(in crate::ui) fn toggle_stats(&mut self, cx: &mut Context<Self>) {
        if self.stats_available() && !self.modal_open() && !self.choosing {
            self.details.show_stats = !self.details.show_stats;
            cx.notify();
        }
    }

    pub(in crate::ui) fn stats_overlay(&self) -> Option<impl IntoElement + use<>> {
        if !self.details.show_stats || !self.stats_available() {
            return None;
        }
        let state = self.player.state();
        let stats = &self.details.stats;
        let mut text = String::new();
        if let Some((width, height)) = self.details.pixels {
            text.push_str(&format!("{width} × {height} px\n"));
        }
        if let Some(photo) = self.current_photo() {
            text.push_str(&format!("原件 {} 字节\n", photo.size_bytes()));
        }
        if !state.still_image {
            let speed = f64::from(state.speed_percent) / 100.;
            text.push_str(&format!(
                "{:.2} 秒   {speed:.2}×\n",
                state.position.as_secs_f64()
            ));
        }
        text.push_str(&format!("窗口接收 {} 帧", stats.total));
        if !state.paused
            && !state.ended
            && let Some(rate) = stats.rate
            && stats
                .last
                .is_some_and(|t| t.elapsed() <= Duration::from_secs(2))
        {
            text.push_str(&format!("\n每秒接收 {rate:.1} 帧"));
        }
        Some(
            div()
                .id("media-statistics")
                .role(Role::Group)
                .aria_label("播放统计")
                .aria_value(text.clone())
                .absolute()
                .top(px(10.))
                .right(px(10.))
                .p(px(8.))
                .bg(rgba(0x101113dc))
                .text_color(rgb(SECONDARY))
                .text_size(px(12.))
                .child(text),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_frame_intervals_and_discards_rate_after_a_pause() {
        let mut stats = Received::default();
        let start = Instant::now();
        for step in 0..=10 {
            stats.observe(start + Duration::from_millis(step * 100));
        }
        assert_eq!(stats.total, 11);
        assert_eq!(stats.rate, Some(10.0));
        stats.observe(start + Duration::from_secs(5));
        assert!(stats.rate.is_none());
        assert_eq!(stats.total, 12);
    }
}
