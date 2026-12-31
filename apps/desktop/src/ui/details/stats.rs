use super::Desktop;
use crate::ui::kit::{self, Appearance};
use gpui::{Context, Role, div, prelude::*, px, rgba};
use iris_app::State;
use iris_media::PlaybackStats;
use std::time::{Duration, Instant};

const STATS_HUD_LABEL: u32 = 0xC9D1_D9CC;
const STATS_HUD_VALUE: u32 = 0xF5F7_FAFF;

/// Sample frames handed to this window alongside real backend counters.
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

    pub(super) fn rate(&self) -> Option<f64> {
        self.rate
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

struct Snapshot {
    pixels: Option<(u32, u32)>,
    original_bytes: Option<u64>,
    state: State,
    received_total: u64,
    received_rate: Option<f64>,
    media: PlaybackStats,
    preview_active: usize,
    preview_pending: usize,
    stage_textures: usize,
    tile_textures: usize,
}

fn opt_count(value: Option<u64>) -> String {
    value.map_or_else(|| "-".to_owned(), |n| n.to_string())
}

fn format_stats(a: Appearance, snapshot: Snapshot) -> String {
    let mut text = String::new();
    if let Some((width, height)) = snapshot.pixels {
        text.push_str(&format!("{width} × {height} px\n"));
    }
    if let Some(bytes) = snapshot.original_bytes {
        if a.english() {
            text.push_str(&format!("Original {bytes} bytes\n"));
        } else {
            text.push_str(&format!("原件 {bytes} 字节\n"));
        }
    }
    if !snapshot.state.still_image {
        let speed = f64::from(snapshot.state.speed_percent) / 100.;
        let secs = snapshot.state.position.as_secs_f64();
        if a.english() {
            text.push_str(&format!("{secs:.2} s   {speed:.2}×\n"));
        } else {
            text.push_str(&format!("{secs:.2} 秒   {speed:.2}×\n"));
        }
    }
    if a.english() {
        text.push_str(&format!(
            "Window received {} frames",
            snapshot.received_total
        ));
    } else {
        text.push_str(&format!("窗口接收 {} 帧", snapshot.received_total));
    }
    if let Some(rate) = snapshot.received_rate {
        if a.english() {
            text.push_str(&format!("\nReceived {rate:.1} fps"));
        } else {
            text.push_str(&format!("\n每秒接收 {rate:.1} 帧"));
        }
    }
    if !snapshot.state.still_image {
        let vo = opt_count(snapshot.media.vo_dropped_frames);
        let dec = opt_count(snapshot.media.decoder_dropped_frames);
        let audio = if snapshot.state.audio.is_none() {
            a.label("无音轨", "none")
        } else if snapshot.media.audio_active {
            a.label("活跃", "active")
        } else {
            a.label("未激活", "inactive")
        };
        if a.english() {
            text.push_str(&format!(
                "\nDropped VO {vo} / decoder {dec}\nAudio output {audio}"
            ));
        } else {
            text.push_str(&format!("\n丢帧 VO {vo} / 解码 {dec}\n音频输出 {audio}"));
        }
    }
    let total_textures = snapshot.stage_textures + snapshot.tile_textures;
    if a.english() {
        text.push_str(&format!(
            "\nPreview queue active {} / pending {}\nActive textures {} (stage {} / tiles {})",
            snapshot.preview_active,
            snapshot.preview_pending,
            total_textures,
            snapshot.stage_textures,
            snapshot.tile_textures,
        ));
    } else {
        text.push_str(&format!(
            "\n预览队列 活跃 {} / 待处理 {}\n活动纹理 {}（画面 {} / 缩略图 {}）",
            snapshot.preview_active,
            snapshot.preview_pending,
            total_textures,
            snapshot.stage_textures,
            snapshot.tile_textures,
        ));
    }
    text
}

fn format_stats_rows(a: Appearance, snapshot: &Snapshot) -> Vec<(&'static str, String)> {
    let mut rows = Vec::new();
    if let Some((width, height)) = snapshot.pixels {
        rows.push((
            a.label("尺寸", "Resolution"),
            format!("{width} × {height} px"),
        ));
    }
    if let Some(bytes) = snapshot.original_bytes {
        rows.push((
            a.label("原件", "Original"),
            if a.english() {
                format!("{bytes} bytes")
            } else {
                format!("{bytes} 字节")
            },
        ));
    }
    if !snapshot.state.still_image {
        let speed = f64::from(snapshot.state.speed_percent) / 100.;
        let secs = snapshot.state.position.as_secs_f64();
        rows.push((
            a.label("播放", "Playback"),
            if a.english() {
                format!("{secs:.2} s · {speed:.2}×")
            } else {
                format!("{secs:.2} 秒 · {speed:.2}×")
            },
        ));
    }
    let received = match (snapshot.received_rate, a.english()) {
        (Some(rate), true) => format!("{} frames · {rate:.1} fps", snapshot.received_total),
        (Some(rate), false) => format!("{} 帧 · {rate:.1} fps", snapshot.received_total),
        (None, true) => format!("{} frames", snapshot.received_total),
        (None, false) => format!("{} 帧", snapshot.received_total),
    };
    rows.push((a.label("窗口接收", "Received"), received));
    if !snapshot.state.still_image {
        let vo = opt_count(snapshot.media.vo_dropped_frames);
        let dec = opt_count(snapshot.media.decoder_dropped_frames);
        rows.push((
            a.label("丢帧", "Dropped"),
            if a.english() {
                format!("VO {vo} / dec {dec}")
            } else {
                format!("VO {vo} / 解码 {dec}")
            },
        ));
        let audio = if snapshot.state.audio.is_none() {
            a.label("无音轨", "none")
        } else if snapshot.media.audio_active {
            a.label("活跃", "active")
        } else {
            a.label("未激活", "inactive")
        };
        rows.push((a.label("音频输出", "Audio"), audio.to_owned()));
    }
    rows.push((
        a.label("预览队列", "Preview"),
        if a.english() {
            format!(
                "{} active / {} pending",
                snapshot.preview_active, snapshot.preview_pending
            )
        } else {
            format!(
                "活跃 {} / 待处理 {}",
                snapshot.preview_active, snapshot.preview_pending
            )
        },
    ));
    let total_textures = snapshot.stage_textures + snapshot.tile_textures;
    rows.push((
        a.label("活动纹理", "Textures"),
        if a.english() {
            format!(
                "{total_textures} (stage {} / tiles {})",
                snapshot.stage_textures, snapshot.tile_textures
            )
        } else {
            format!(
                "{total_textures}（画面 {} / 缩略图 {}）",
                snapshot.stage_textures, snapshot.tile_textures
            )
        },
    ));
    rows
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
        let received_rate = (!state.paused && !state.ended)
            .then_some(stats.rate)
            .flatten()
            .filter(|_| {
                stats
                    .last
                    .is_some_and(|t| t.elapsed() <= Duration::from_secs(2))
            });
        let (preview_active, preview_pending, tile_textures) = self.gallery.preview_metrics();
        let snapshot = Snapshot {
            pixels: self.details.pixels,
            original_bytes: self.current_photo().map(|p| p.size_bytes()),
            state,
            received_total: stats.total,
            received_rate,
            media: self.details.media_stats,
            preview_active,
            preview_pending,
            stage_textures: self.video.texture_count(),
            tile_textures,
        };
        let rows = format_stats_rows(self.appearance, &snapshot);
        let text = format_stats(self.appearance, snapshot);
        let t = self.appearance.tokens();
        let label_color = rgba(STATS_HUD_LABEL);
        let value_color = rgba(STATS_HUD_VALUE);
        // Intentionally omit `.occlude()`, pointer listeners, and scroll handlers so
        // clicks, drags, right-clicks, and wheel gestures pass straight through.
        Some(
            kit::stats_hud_surface(t)
                .id("media-statistics")
                .accessibility_id("media-statistics")
                .role(Role::Group)
                .aria_label(self.appearance.label("播放统计", "Playback statistics"))
                .aria_value(text)
                .absolute()
                .top(t.sp_3)
                .right(t.sp_3)
                .max_w(px((380. * t.ui_scale).min(460.)))
                .overflow_hidden()
                .flex()
                .flex_col()
                .gap(px(3.))
                .children(rows.into_iter().map(move |(key, value)| {
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .text_color(label_color)
                                .child(key),
                        )
                        .child(
                            kit::ellipsis_text(value)
                                .flex_1()
                                .text_right()
                                .text_color(value_color),
                        )
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::AudioTrack;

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

    #[test]
    fn formats_real_telemetry_bilingually_for_video_and_still() {
        let video_snapshot = || Snapshot {
            pixels: Some((1280, 720)),
            original_bytes: None,
            state: State {
                position: Duration::from_millis(12_500),
                speed_percent: 125,
                audio: Some(AudioTrack {
                    ordinal: 1,
                    count: 1,
                    revision: 1,
                }),
                ..State::default()
            },
            received_total: 42,
            received_rate: Some(29.8),
            media: PlaybackStats {
                vo_dropped_frames: Some(1),
                decoder_dropped_frames: Some(0),
                audio_active: true,
                av_sync_ms: None,
            },
            preview_active: 2,
            preview_pending: 5,
            stage_textures: 1,
            tile_textures: 14,
        };
        let zh = format_stats(Appearance::default(), video_snapshot());
        assert!(zh.contains("1280 × 720 px"));
        assert!(zh.contains("窗口接收 42 帧"));
        assert!(zh.contains("丢帧 VO 1 / 解码 0"));
        assert!(zh.contains("音频输出 活跃"));
        assert!(zh.contains("预览队列 活跃 2 / 待处理 5"));
        assert!(zh.contains("活动纹理 15（画面 1 / 缩略图 14）"));

        let en_appearance = Appearance::default().with_english(true);
        let en = format_stats(en_appearance, video_snapshot());
        assert!(en.contains("Window received 42 frames"));
        assert!(en.contains("Received 29.8 fps"));
        assert!(en.contains("Dropped VO 1 / decoder 0"));
        assert!(en.contains("Audio output active"));
        assert!(en.contains("Preview queue active 2 / pending 5"));
        assert!(en.contains("Active textures 15 (stage 1 / tiles 14)"));

        let silent_en = format_stats(
            en_appearance,
            Snapshot {
                state: State::default(),
                media: PlaybackStats::default(),
                ..video_snapshot()
            },
        );
        assert!(silent_en.contains("Dropped VO - / decoder -"));
        assert!(silent_en.contains("Audio output none"));

        let still_en = format_stats(
            en_appearance,
            Snapshot {
                original_bytes: Some(2048),
                state: State {
                    still_image: true,
                    ..State::default()
                },
                received_rate: None,
                ..video_snapshot()
            },
        );
        assert!(still_en.contains("Original 2048 bytes"));
        assert!(!still_en.contains("Dropped VO"));
        assert!(!still_en.contains("Audio output"));

        let zh_rows = format_stats_rows(Appearance::default(), &video_snapshot());
        assert!(
            zh_rows
                .iter()
                .any(|(k, v)| *k == "尺寸" && v == "1280 × 720 px")
        );
        assert!(
            zh_rows
                .iter()
                .any(|(k, v)| *k == "丢帧" && v == "VO 1 / 解码 0")
        );
        assert!(zh_rows.iter().any(|(k, v)| *k == "音频输出" && v == "活跃"));

        let en_rows = format_stats_rows(en_appearance, &video_snapshot());
        assert!(
            en_rows
                .iter()
                .any(|(k, v)| *k == "Received" && v == "42 frames · 29.8 fps")
        );
        assert!(en_rows.iter().any(|(k, v)| *k == "Audio" && v == "active"));
    }
}
