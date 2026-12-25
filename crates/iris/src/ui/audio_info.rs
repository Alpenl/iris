//! Formatting shared by the audio dock summary and the existing media-info panel.

use iris_core::audio_source::{AudioBitrateKind, AudioSourceFacts};
use iris_core::library::format_size;
use iris_core::locale::UiLocale;
use iris_core::player::format_time;

pub(super) fn sample_rate_label(hz: u32) -> String {
    let khz = f64::from(hz) / 1_000.;
    let value = format!("{khz:.3}");
    let trimmed = value.trim_end_matches('0').trim_end_matches('.');
    format!("{trimmed} kHz")
}

fn channels_label(loc: UiLocale, channels: u8) -> String {
    match loc {
        UiLocale::ZhHans => format!("{channels} 声道"),
        UiLocale::En => {
            if channels == 1 {
                "1 channel".into()
            } else {
                format!("{channels} channels")
            }
        }
    }
}

pub(super) fn audio_source_summary(loc: UiLocale, facts: &AudioSourceFacts) -> String {
    let mut parts = Vec::new();
    if let Some(format) = &facts.source.format {
        parts.push(format.clone());
    }
    if let Some(depth) = facts.source.bit_depth {
        parts.push(format!("{depth} bit"));
    }
    if let Some(hz) = facts.source.sample_rate_hz {
        parts.push(sample_rate_label(hz));
    }
    if let Some(channels) = facts.source.channels {
        parts.push(channels_label(loc, channels));
    }
    if let Some(kbps) = facts.source.audio_bitrate_kbps {
        let label = match (loc, facts.source.audio_bitrate_kind) {
            (UiLocale::ZhHans, Some(AudioBitrateKind::Average)) => "平均码率",
            (UiLocale::ZhHans, _) => "码率",
            (UiLocale::En, Some(AudioBitrateKind::Average)) => "average",
            (UiLocale::En, _) => "bitrate",
        };
        parts.push(format!("{label} {kbps} kbps"));
    }
    parts.join(" · ")
}

pub(super) fn audio_source_info_rows(
    loc: UiLocale,
    facts: &AudioSourceFacts,
    file_name: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut rows = Vec::new();
    if let Some(name) = file_name.filter(|name| !name.is_empty()) {
        rows.push((loc.pick("文件", "File"), name.to_owned()));
    }
    if let Some(title) = &facts.presentation.title {
        rows.push((loc.pick("歌名", "Title"), title.clone()));
    }
    if !facts.presentation.artists.is_empty() {
        rows.push((
            loc.pick("歌手", "Artists"),
            facts.presentation.artists.join(" / "),
        ));
    }
    if let Some(album) = &facts.presentation.album {
        rows.push((loc.pick("专辑", "Album"), album.clone()));
    }
    if let Some(size) = facts.source.file_size {
        rows.push((loc.pick("大小", "Size"), format_size(size)));
    }
    if let Some(format) = &facts.source.format {
        rows.push((loc.pick("格式", "Format"), format.clone()));
    }
    if let Some(duration) = facts.source.duration_ms {
        rows.push((
            loc.pick("时长", "Duration"),
            format_time(duration as f64 / 1_000.),
        ));
    }
    if let Some(depth) = facts.source.bit_depth {
        rows.push((loc.pick("位深", "Bit Depth"), format!("{depth} bit")));
    }
    if let Some(hz) = facts.source.sample_rate_hz {
        rows.push((loc.pick("采样率", "Sample Rate"), sample_rate_label(hz)));
    }
    if let Some(channels) = facts.source.channels {
        rows.push((loc.pick("声道", "Channels"), channels_label(loc, channels)));
    }
    if let Some(kbps) = facts.source.audio_bitrate_kbps {
        let label = match (loc, facts.source.audio_bitrate_kind) {
            (UiLocale::ZhHans, Some(AudioBitrateKind::Average)) => "平均码率",
            (UiLocale::ZhHans, _) => "码率",
            (UiLocale::En, Some(AudioBitrateKind::Average)) => "Average Bitrate",
            (UiLocale::En, _) => "Bitrate",
        };
        rows.push((label, format!("{kbps} kbps")));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_core::audio_source::{AudioPresentation, AudioSourceSpec};

    #[test]
    fn summary_and_details_use_the_same_units_and_average_wording() {
        let facts = AudioSourceFacts {
            presentation: AudioPresentation {
                title: Some("歌".into()),
                artists: vec!["甲".into(), "乙".into()],
                album: Some("专辑".into()),
            },
            source: AudioSourceSpec {
                format: Some("FLAC".into()),
                duration_ms: Some(61_000),
                file_size: Some(1_048_576),
                sample_rate_hz: Some(44_100),
                channels: Some(2),
                bit_depth: Some(24),
                audio_bitrate_kbps: Some(1_064),
                audio_bitrate_kind: Some(AudioBitrateKind::Average),
            },
            cover: None,
            lyrics: iris_core::audio_source::AudioLyricsState::Missing,
        };
        assert_eq!(
            audio_source_summary(UiLocale::ZhHans, &facts),
            "FLAC · 24 bit · 44.1 kHz · 2 声道 · 平均码率 1064 kbps"
        );
        let rows = audio_source_info_rows(UiLocale::ZhHans, &facts, Some("song.flac"));
        assert!(rows.contains(&("位深", "24 bit".into())));
        assert!(rows.contains(&("平均码率", "1064 kbps".into())));
        assert!(rows.contains(&("歌手", "甲 / 乙".into())));
        assert!(!rows.iter().any(|(label, _)| *label == "音频编码"));
    }

    #[test]
    fn omits_unreliable_fields_instead_of_printing_placeholders() {
        let facts = AudioSourceFacts {
            presentation: AudioPresentation::default(),
            source: AudioSourceSpec {
                format: Some("MP3".into()),
                ..Default::default()
            },
            cover: None,
            lyrics: iris_core::audio_source::AudioLyricsState::Missing,
        };
        assert_eq!(audio_source_summary(UiLocale::En, &facts), "MP3");
    }
}
