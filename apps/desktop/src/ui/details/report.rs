//! The preview, clipboard and text file share exactly this snapshot. Keep
//! arbitrary strings (titles, paths, track names, source URLs) out of it.
use iris_app::State;
use iris_media::{VideoAspect, VideoLayout};
use std::time::Duration;

#[derive(Clone, Copy, Default)]
pub(super) struct Captions {
    count: usize,
    slots: [Option<usize>; 2],
    delay_ms: i32,
}

impl Captions {
    pub(super) fn observed(tracks: &[u32], selected: [Option<u32>; 2], delay_ms: i32) -> Self {
        Self {
            count: tracks.len(),
            slots: selected.map(|id| {
                let id = id?;
                tracks
                    .iter()
                    .position(|candidate| *candidate == id)
                    .map(|index| index + 1)
            }),
            delay_ms,
        }
    }
}

fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        time.subsec_millis()
    )
}

pub(super) fn report(
    state: State,
    pixels: Option<(u32, u32)>,
    layout: Option<VideoLayout>,
    captions: Captions,
) -> String {
    let video = state.can_step_frames || layout.is_some();
    let kind = if state.still_image {
        "图片"
    } else if video {
        "视频"
    } else if state.audio.is_some() {
        "音频"
    } else {
        "音视频"
    };
    let mut text = format!("Iris\n类型\t{kind}\n");
    if (state.still_image || video)
        && let Some((width, height)) = pixels
        && width > 0
        && height > 0
    {
        // These are the pixels delivered to the window. They may already
        // have been scaled by the decoder and are not source dimensions.
        let label = if state.still_image {
            "预览尺寸"
        } else {
            "画面尺寸"
        };
        text.push_str(&format!("{label}\t{width} × {height} px\n"));
    }
    if state.still_image {
        return text;
    }
    let position = clock(state.position);
    let duration = state.duration.map(clock).unwrap_or_else(|| "未知".into());
    let status = if state.ended {
        "已结束"
    } else if state.paused {
        "已暂停"
    } else {
        "播放中"
    };
    let speed = f64::from(state.speed_percent) / 100.;
    text.push_str(&format!(
        "状态\t{status}\n位置\t{position}\n时长\t{duration}\n速度\t{speed:.2}×\n"
    ));
    if let Some(chapter) = state.chapter {
        let count = chapter.count;
        if chapter.ordinal == 0 {
            text.push_str(&format!("章节\t共 {count} 章\n"));
        } else {
            text.push_str(&format!("章节\t{} / {count}\n", chapter.ordinal));
        }
    }
    if let Some(layout) = layout {
        let (w, h) = layout.display_pixels();
        if w.is_finite() && h.is_finite() && w >= 1. && h >= 1. {
            text.push_str(&format!("显示尺寸\t{w:.0} × {h:.0} px\n"));
        }
        let aspect = match layout.aspect() {
            VideoAspect::Original => "原始比例",
            VideoAspect::Ratio16x9 => "16:9",
            VideoAspect::Ratio4x3 => "4:3",
            VideoAspect::Ratio21x9 => "21:9",
            VideoAspect::FillCrop => "裁切填充",
        };
        let mirror = match layout.mirrors() {
            (false, false) => "无",
            (true, false) => "水平",
            (false, true) => "垂直",
            (true, true) => "水平和垂直",
        };
        text.push_str(&format!(
            "显示比例\t{aspect}\n画面旋转\t{}°\n镜像\t{mirror}\n",
            layout.rotation()
        ));
    }
    if let Some(track) = state.audio {
        let muted = if state.muted { "（静音）" } else { "" };
        let pitch = if state.pitch_correction {
            "开启"
        } else {
            "关闭"
        };
        text.push_str(&format!(
            "音轨\t{} / {}\n音量\t{}%{muted}\n音频偏移\t{} ms\n变速保调\t{pitch}\n",
            track.ordinal, track.count, state.volume, state.audio_delay_ms
        ));
    }
    if captions.count > 0 {
        text.push_str(&format!("字幕轨数\t{}\n", captions.count));
        for (label, slot) in ["主字幕", "副字幕"].into_iter().zip(captions.slots) {
            let value = slot.map_or_else(|| "关闭".to_owned(), |n| format!("第 {n} 轨"));
            text.push_str(&format!("{label}\t{value}\n"));
        }
        text.push_str(&format!("字幕偏移\t{} ms\n", captions.delay_ms));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::{AudioTrack, Chapter};

    #[test]
    fn stills_never_export_clock_or_audio_defaults() {
        let state = State {
            still_image: true,
            ..State::default()
        };
        assert_eq!(
            report(state, Some((3000, 2000)), None, Captions::default()),
            "Iris\n类型\t图片\n预览尺寸\t3000 × 2000 px\n"
        );
        assert_eq!(
            report(state, Some((0, 42)), None, Captions::default()),
            "Iris\n类型\t图片\n"
        );
    }

    #[test]
    fn cover_art_is_not_a_video_and_unknown_duration_is_not_zero() {
        let state = State {
            position: Duration::from_millis(90_061_007),
            audio: Some(AudioTrack {
                ordinal: 2,
                count: 3,
                revision: 837_293,
            }),
            chapter: Some(Chapter {
                ordinal: 0,
                count: 5,
            }),
            audio_delay_ms: -150,
            muted: true,
            ..State::default()
        };
        let text = report(state, Some((64, 64)), None, Captions::default());
        for field in [
            "类型\t音频\n",
            "位置\t25:01:01.007\n",
            "时长\t未知\n",
            "音轨\t2 / 3\n",
            "章节\t共 5 章\n",
            "音频偏移\t-150 ms\n",
            "音量\t100%（静音）\n",
        ] {
            assert!(text.contains(field), "{text}");
        }
        assert!(!text.contains("837293"));
        assert!(!text.contains("64"));
        assert!(!text.contains("视频"));
    }

    #[test]
    fn report_is_repeatable_and_tied_to_the_observed_clock() {
        let state = State {
            duration: Some(Duration::from_secs(60)),
            position: Duration::from_millis(59_997),
            ended: true,
            can_step_frames: true,
            speed_percent: 125,
            ..State::default()
        };
        let text = report(state, Some((1280, 720)), None, Captions::default());
        assert_eq!(
            report(state, Some((1280, 720)), None, Captions::default()),
            text
        );
        assert!(text.contains("画面尺寸\t1280 × 720 px\n"));
        assert!(text.contains("位置\t00:00:59.997\n时长\t00:01:00.000\n"));
        assert!(text.contains("速度\t1.25×\n"));
        assert!(!text.contains("音轨"));
        assert!(
            text.lines()
                .skip(1)
                .all(|line| line.matches('\t').count() == 1)
        );
    }

    #[test]
    fn captions_use_current_ordinals_without_cue_text_or_internal_track_ids() {
        let summary = Captions::observed(&[991, 877], [Some(877), None], -250);
        let text = report(State::default(), None, None, summary);
        assert!(text.ends_with("字幕轨数\t2\n主字幕\t第 2 轨\n副字幕\t关闭\n字幕偏移\t-250 ms\n"));
        assert!(!text.contains("877"));
        let fresh = report(State::default(), None, None, Captions::default());
        assert!(!fresh.contains("字幕"));
    }
}
