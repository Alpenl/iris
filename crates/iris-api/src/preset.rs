//! Declarative plugin workspace preset contracts (`PresetSpec`, `PresetLayoutSpec`,
//! `PresetPlaybackSpec`). Normal dependency remains `serde`-only; never uses
//! `skip_serializing_if` so host `decode_exact_with_open_keys` roundtrips stay exact.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::workbench::{
    AspectMode, AudioChannelsMode, AudioEqPreset, DeinterlaceMode, SidebarTab,
    deserialize_opt_enum_or_none,
};

/// Maximum number of presets a single plugin may declare (manifest or runtime `SetPresets`).
pub const MAX_PLUGIN_PRESETS: usize = 16;

/// Known host built-in visual theme IDs that plugin presets may safely reference.
pub const BUILTIN_THEME_IDS: &[&str] = &["graphite", "oled", "nord", "warm", "daylight", "paper"];

/// Theme target for a plugin-defined workspace preset.
///
/// Serializes as `"self"` (activates this plugin's own `UiTheme`, requiring `Capability::UiTheme`)
/// or a built-in host theme ID (e.g. `"oled"`, `"graphite"`). Never permits referencing another
/// plugin's theme (`"plugin:..."`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PresetThemeSpec {
    SelfTheme,
    Builtin(String),
}

impl Serialize for PresetThemeSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            PresetThemeSpec::SelfTheme => serializer.serialize_str("self"),
            PresetThemeSpec::Builtin(id) => serializer.serialize_str(id),
        }
    }
}

impl<'de> Deserialize<'de> for PresetThemeSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl de::Visitor<'_> for Visitor {
            type Value = PresetThemeSpec;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("\"self\" or a built-in theme id (no colons)")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                let trimmed = v.trim();
                if trimmed == "self" {
                    Ok(PresetThemeSpec::SelfTheme)
                } else if crate::is_valid_id(trimmed)
                    && trimmed.len() <= 64
                    && !trimmed.contains(':')
                {
                    Ok(PresetThemeSpec::Builtin(trimmed.to_owned()))
                } else {
                    Err(E::custom("invalid preset theme id"))
                }
            }
        }
        deserializer.deserialize_str(Visitor)
    }
}

/// Host chrome layout preference targeted by a plugin preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetChromeStyle {
    Auto,
    Standard,
    Floating,
    DualRow,
    Minimal,
}

/// Window fit-to-video preference targeted by a plugin preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetFitWindow {
    Auto,
    On,
    Off,
}

/// Sidebar dock edge targeted by a plugin preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetSide {
    Left,
    Right,
}

/// Viewport OSD anchor targeted by a plugin preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetOsdAnchor {
    TopCenter,
    TopLeft,
    TopRight,
    BottomCenter,
}

/// End-of-file behavior targeted by a plugin preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetOnEof {
    Pause,
    Next,
    RepeatAll,
    Loop,
    Shuffle,
}

/// ASS/SSA subtitle override mode targeted by a plugin preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetAssOverride {
    No,
    Scale,
    Force,
    Strip,
}

/// Default photo zoom behavior targeted by a plugin preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetPhotoDefault {
    Fit,
    Actual,
}

/// Sparse workspace appearance and window-chrome patch declared by a plugin preset.
/// Unknown future fields are tolerated under host open-key decoding.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PresetLayoutSpec {
    pub theme: Option<PresetThemeSpec>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub chrome_style: Option<PresetChromeStyle>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub fit_window_to_video: Option<PresetFitWindow>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub directory_side: Option<PresetSide>,
    pub directory_width: Option<f32>,
    pub directory_open: Option<bool>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub sidebar_mode: Option<SidebarTab>,
    pub always_on_top: Option<bool>,
    pub photo_filmstrip: Option<bool>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub osd_anchor: Option<PresetOsdAnchor>,
    pub window_size: Option<[f32; 2]>,
    /// While this preset is active, the sidebar shows only this plugin's panel: no
    /// Files/Sources/Queue tabs and no other plugin's panel, toolbar buttons or status badges.
    /// Requires `Capability::UiSidebar`; ignored while the plugin has no live sidebar panel.
    pub exclusive_sidebar: Option<bool>,
}

/// Sparse playback, subtitle, and audio policy patch declared by a plugin preset.
/// Unknown future fields are tolerated under host open-key decoding.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PresetPlaybackSpec {
    pub speed: Option<f64>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub on_eof: Option<PresetOnEof>,
    pub seek_step: Option<f64>,
    pub sub_scale: Option<f64>,
    pub sub_pos: Option<i64>,
    pub sub_border_size: Option<f64>,
    pub sub_shadow_offset: Option<f64>,
    pub sub_back_opacity: Option<u8>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub sub_ass_override: Option<PresetAssOverride>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub deinterlace: Option<DeinterlaceMode>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub audio_channels: Option<AudioChannelsMode>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub audio_eq_preset: Option<AudioEqPreset>,
    pub volume_boost: Option<bool>,
    pub audio_pitch_correction: Option<bool>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub aspect: Option<AspectMode>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub photo_default: Option<PresetPhotoDefault>,
    pub single_click_pause: Option<bool>,
}

/// Named workspace preset contributed by a plugin via `Manifest.presets` or `HostCommand::SetPresets`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PresetSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub layout: Option<PresetLayoutSpec>,
    #[serde(default)]
    pub playback: Option<PresetPlaybackSpec>,
    /// Optional `source_id` owned by this plugin (requires `Capability::MediaSource`).
    #[serde(default)]
    pub open_source_id: Option<String>,
}

impl PresetSpec {
    pub fn validate_all(presets: &[Self]) -> Result<(), &'static str> {
        if presets.len() > MAX_PLUGIN_PRESETS {
            return Err("too many plugin presets");
        }
        let mut seen = std::collections::BTreeSet::new();
        for p in presets {
            if !crate::is_valid_id(&p.id)
                || p.id.len() > 64
                || p.name.trim().is_empty()
                || p.name.len() > 64
                || p.description.as_ref().is_some_and(|d| d.len() > 160)
                || p.icon
                    .as_ref()
                    .is_some_and(|ic| !crate::is_valid_id(ic) || ic.len() > 64)
                || p.open_source_id
                    .as_ref()
                    .is_some_and(|sid| !crate::is_valid_id(sid) || sid.len() > 128)
                || !seen.insert(p.id.as_str())
            {
                return Err("invalid plugin preset");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PresetChromeStyle, PresetFitWindow, PresetLayoutSpec, PresetOnEof, PresetPlaybackSpec,
        PresetSide, PresetSpec, PresetThemeSpec,
    };
    use crate::workbench::{AspectMode, AudioEqPreset, SidebarTab};

    #[test]
    fn preset_spec_roundtrips_and_degrades_future_enums() {
        let raw = r#"{
            "id": "bilibili_mode",
            "name": "B站模式",
            "description": "弹幕工具栏与右侧分区",
            "icon": "layers",
            "layout": {
                "theme": "self",
                "chrome_style": "floating",
                "fit_window_to_video": "off",
                "directory_side": "right",
                "directory_open": true,
                "sidebar_mode": "plugins",
                "future_layout_opt": true
            },
            "playback": {
                "speed": 1.25,
                "on_eof": "next",
                "seek_step": 5.0,
                "audio_eq_preset": "voice",
                "aspect": "ratio16x9",
                "future_playback_opt": 99
            },
            "open_source_id": "bili_main"
        }"#;
        let spec: PresetSpec = serde_json::from_str(raw).unwrap();
        assert!(PresetSpec::validate_all(std::slice::from_ref(&spec)).is_ok());
        assert_eq!(spec.id, "bilibili_mode");
        assert_eq!(spec.open_source_id.as_deref(), Some("bili_main"));
        let layout = spec.layout.as_ref().unwrap();
        assert_eq!(layout.theme, Some(PresetThemeSpec::SelfTheme));
        assert_eq!(layout.chrome_style, Some(PresetChromeStyle::Floating));
        assert_eq!(layout.fit_window_to_video, Some(PresetFitWindow::Off));
        assert_eq!(layout.directory_side, Some(PresetSide::Right));
        assert_eq!(layout.sidebar_mode, Some(SidebarTab::Plugins));
        let playback = spec.playback.as_ref().unwrap();
        assert_eq!(playback.speed, Some(1.25));
        assert_eq!(playback.on_eof, Some(PresetOnEof::Next));
        assert_eq!(playback.audio_eq_preset, Some(AudioEqPreset::Voice));
        assert_eq!(playback.aspect, Some(AspectMode::Ratio16x9));

        // Roundtrip serialization preserves exact enum spelling.
        let encoded = serde_json::to_string(&spec).unwrap();
        let decoded: PresetSpec = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, spec);

        // Unknown future enum strings degrade safely to None.
        let future_layout: PresetLayoutSpec = serde_json::from_str(
            r#"{"chrome_style":"glass_v9","fit_window_to_video":"stretch","directory_side":"top","sidebar_mode":"future_tab","osd_anchor":"center"}"#,
        )
        .unwrap();
        assert_eq!(future_layout.chrome_style, None);
        assert_eq!(future_layout.fit_window_to_video, None);
        assert_eq!(future_layout.directory_side, None);
        assert_eq!(future_layout.sidebar_mode, None);
        assert_eq!(future_layout.osd_anchor, None);

        let repeat_pb: PresetPlaybackSpec =
            serde_json::from_str(r#"{"on_eof":"repeat_all"}"#).unwrap();
        assert_eq!(repeat_pb.on_eof, Some(PresetOnEof::RepeatAll));
        let shuffle_pb: PresetPlaybackSpec =
            serde_json::from_str(r#"{"on_eof":"shuffle"}"#).unwrap();
        assert_eq!(shuffle_pb.on_eof, Some(PresetOnEof::Shuffle));

        let future_pb: PresetPlaybackSpec = serde_json::from_str(
            r#"{"on_eof":"future_mode","sub_ass_override":"custom","deinterlace":"bob","audio_channels":"surround","audio_eq_preset":"rock","aspect":"ultrawide","photo_default":"fill"}"#,
        )
        .unwrap();
        assert_eq!(future_pb.on_eof, None);
        assert_eq!(future_pb.sub_ass_override, None);
        assert_eq!(future_pb.deinterlace, None);
        assert_eq!(future_pb.audio_channels, None);
        assert_eq!(future_pb.audio_eq_preset, None);
        assert_eq!(future_pb.aspect, None);
        assert_eq!(future_pb.photo_default, None);

        // Cross-plugin theme references with colons are strictly rejected.
        assert!(serde_json::from_str::<PresetThemeSpec>(r#""plugin:other""#).is_err());
        assert_eq!(
            serde_json::from_str::<PresetThemeSpec>(r#""oled""#).unwrap(),
            PresetThemeSpec::Builtin("oled".into())
        );
    }
}
