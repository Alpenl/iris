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

fn audio_output_label(a: Appearance, snapshot: &Snapshot) -> String {
    let status = if snapshot.state.audio.is_none() {
        a.label("无音轨", "none")
    } else if snapshot.media.audio_active {
        a.label("活跃", "active")
    } else {
        a.label("未激活", "inactive")
    };
    if !snapshot.state.can_step_frames || snapshot.state.audio.is_none() {
        return status.to_owned();
    }
    let sync = snapshot
        .media
        .av_sync_ms
        .map_or_else(|| "-".to_owned(), |ms| format!("{ms:+} ms"));
    format!("{status} · {} {sync}", a.label("音画差", "A/V"))
}

fn format_stats(a: Appearance, s: &Snapshot) -> String {
    let mut text = String::new();
    if let Some((w, h)) = s.pixels {
        text.push_str(&format!("{w} × {h} px\n"));
    }
    if let Some(bytes) = s.original_bytes {
        text.push_str(&format!(
            "{} {bytes} {}\n",
            a.label("原件", "Original"),
            a.label("字节", "bytes")
        ));
    }
    if !s.state.still_image {
        let (secs, speed) = (
            s.state.position.as_secs_f64(),
            f64::from(s.state.speed_percent) / 100.,
        );
        text.push_str(&format!("{secs:.2} {}   {speed:.2}×\n", a.label("秒", "s")));
    }
    text.push_str(&format!(
        "{} {} {}",
        a.label("窗口接收", "Window received"),
        s.received_total,
        a.label("帧", "frames")
    ));
    if let Some(rate) = s.received_rate {
        if a.english() {
            text.push_str(&format!("\nReceived {rate:.1} fps"));
        } else {
            text.push_str(&format!("\n每秒接收 {rate:.1} 帧"));
        }
    }
    if !s.state.still_image {
        let (vo, dec, audio) = (
            opt_count(s.media.vo_dropped_frames),
            opt_count(s.media.decoder_dropped_frames),
            audio_output_label(a, s),
        );
        text.push_str(&format!(
            "\n{} {vo} / {} {dec}\n{} {audio}",
            a.label("丢帧 VO", "Dropped VO"),
            a.label("解码", "decoder"),
            a.label("音频输出", "Audio output")
        ));
    }
    let total = s.stage_textures + s.tile_textures;
    if a.english() {
        text.push_str(&format!(
            "\nPreview queue active {} / pending {}\nActive textures {total} (stage {} / tiles {})",
            s.preview_active, s.preview_pending, s.stage_textures, s.tile_textures
        ));
    } else {
        text.push_str(&format!(
            "\n预览队列 活跃 {} / 待处理 {}\n活动纹理 {total}（画面 {} / 缩略图 {}）",
            s.preview_active, s.preview_pending, s.stage_textures, s.tile_textures
        ));
    }
    text
}

fn format_stats_rows(a: Appearance, s: &Snapshot) -> Vec<(&'static str, String)> {
    let en = a.english();
    let mut rows = Vec::with_capacity(7);
    if let Some((w, h)) = s.pixels {
        rows.push((a.label("尺寸", "Resolution"), format!("{w} × {h} px")));
    }
    if let Some(bytes) = s.original_bytes {
        rows.push((
            a.label("原件", "Original"),
            format!("{bytes} {}", a.label("字节", "bytes")),
        ));
    }
    if !s.state.still_image {
        let (secs, speed) = (
            s.state.position.as_secs_f64(),
            f64::from(s.state.speed_percent) / 100.,
        );
        rows.push((
            a.label("播放", "Playback"),
            format!("{secs:.2} {} · {speed:.2}×", a.label("秒", "s")),
        ));
    }
    let f_unit = a.label("帧", "frames");
    let received = match s.received_rate {
        Some(rate) => format!("{} {f_unit} · {rate:.1} fps", s.received_total),
        None => format!("{} {f_unit}", s.received_total),
    };
    rows.push((a.label("窗口接收", "Received"), received));
    if !s.state.still_image {
        let (vo, dec) = (
            opt_count(s.media.vo_dropped_frames),
            opt_count(s.media.decoder_dropped_frames),
        );
        rows.push((
            a.label("丢帧", "Dropped"),
            format!("VO {vo} / {} {dec}", a.label("解码", "dec")),
        ));
        rows.push((a.label("音频输出", "Audio"), audio_output_label(a, s)));
    }
    let q_val = if en {
        format!(
            "{} active / {} pending",
            s.preview_active, s.preview_pending
        )
    } else {
        format!("活跃 {} / 待处理 {}", s.preview_active, s.preview_pending)
    };
    rows.push((a.label("预览队列", "Preview"), q_val));
    let total = s.stage_textures + s.tile_textures;
    let t_val = if en {
        format!(
            "{total} (stage {} / tiles {})",
            s.stage_textures, s.tile_textures
        )
    } else {
        format!(
            "{total}（画面 {} / 缩略图 {}）",
            s.stage_textures, s.tile_textures
        )
    };
    rows.push((a.label("活动纹理", "Textures"), t_val));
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
        let text = format_stats(self.appearance, &snapshot);
        let t = self.appearance.tokens();
        let (label_color, value_color) = (rgba(STATS_HUD_LABEL), rgba(STATS_HUD_VALUE));
        // Intentionally omit `.occlude()`, pointer listeners, and scroll handlers so
        // clicks, drags, right-clicks, and wheel gestures pass straight through.
        Some(
            kit::stats_hud_surface(t)
                .id("media-statistics")
                .accessibility_id("media-statistics")
                .role(Role::Group)
                .aria_label(self.appearance.label("播放统计", "Playback statistics"))
                .aria_description(text.clone())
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
        assert_eq!((stats.total, stats.rate), (11, Some(10.0)));
        stats.observe(start + Duration::from_secs(5));
        assert!(stats.rate.is_none() && stats.total == 12);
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
        let zh = format_stats(Appearance::default(), &video_snapshot());
        for needle in [
            "1280 × 720 px",
            "窗口接收 42 帧",
            "丢帧 VO 1 / 解码 0",
            "音频输出 活跃",
            "预览队列 活跃 2 / 待处理 5",
            "活动纹理 15（画面 1 / 缩略图 14）",
        ] {
            assert!(zh.contains(needle), "{needle}");
        }
        let en_a = Appearance::default().with_english(true);
        let en = format_stats(en_a, &video_snapshot());
        for needle in [
            "Window received 42 frames",
            "Received 29.8 fps",
            "Dropped VO 1 / decoder 0",
            "Audio output active",
            "Preview queue active 2 / pending 5",
            "Active textures 15 (stage 1 / tiles 14)",
        ] {
            assert!(en.contains(needle), "{needle}");
        }
        let silent = Snapshot {
            state: State::default(),
            media: PlaybackStats::default(),
            ..video_snapshot()
        };
        let silent_en = format_stats(en_a, &silent);
        assert!(
            silent_en.contains("Dropped VO - / decoder -")
                && silent_en.contains("Audio output none")
        );

        let still = Snapshot {
            original_bytes: Some(2048),
            state: State {
                still_image: true,
                ..State::default()
            },
            received_rate: None,
            ..video_snapshot()
        };
        let still_en = format_stats(en_a, &still);
        assert!(
            still_en.contains("Original 2048 bytes")
                && !still_en.contains("Dropped VO")
                && !still_en.contains("Audio output")
        );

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
        let en_rows = format_stats_rows(en_a, &video_snapshot());
        assert!(
            en_rows
                .iter()
                .any(|(k, v)| *k == "Received" && v == "42 frames · 29.8 fps")
        );
        assert!(en_rows.iter().any(|(k, v)| *k == "Audio" && v == "active"));
        let mut av = video_snapshot();
        av.state.can_step_frames = true;
        assert!(format_stats(en_a, &av).contains("Audio output active · A/V -"));
        for (offset, expected) in [(-18, "-18 ms"), (12, "+12 ms")] {
            av.media.av_sync_ms = Some(offset);
            assert!(
                format_stats(Appearance::default(), &av)
                    .contains(&format!("音频输出 活跃 · 音画差 {expected}"))
            );
            assert!(
                format_stats_rows(en_a, &av)
                    .iter()
                    .any(|(k, v)| *k == "Audio" && *v == format!("active · A/V {expected}"))
            );
        }
    }
}
