//! Declarative plugin workspace preset contracts (`PresetSpec`, `PresetLayoutSpec`,
//! `PresetPlaybackSpec`). Normal dependency remains `serde`-only.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::workbench::{AspectMode, AudioChannelsMode, AudioEqPreset, DeinterlaceMode, SidebarTab};

/// Known host built-in visual theme IDs that plugin presets may safely reference.
pub const BUILTIN_THEME_IDS: &[&str] =
    &["graphite", "oled", "studio", "glacier", "daylight", "paper"];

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

/// Window frame style targeted by a plugin preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetWindowFrame {
    Standard,
    Frameless,
}

/// Control dock style targeted by a plugin preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetDockStyle {
    Standard,
    Floating,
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
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PresetLayoutSpec {
    pub theme: Option<PresetThemeSpec>,
    pub window_frame: Option<PresetWindowFrame>,
    pub dock_style: Option<PresetDockStyle>,
    pub fit_window_to_video: Option<bool>,
    pub directory_side: Option<PresetSide>,
    pub directory_width: Option<f32>,
    pub directory_open: Option<bool>,
    pub sidebar_mode: Option<SidebarTab>,
    pub always_on_top: Option<bool>,
    pub photo_filmstrip: Option<bool>,
    pub osd_anchor: Option<PresetOsdAnchor>,
    pub window_size: Option<[f32; 2]>,
    /// While this preset is active, the sidebar shows only this plugin's panel: no
    /// Browse/Playlist tabs and no other plugin's panel, toolbar buttons or status badges.
    /// Requires `Capability::UiSidebar`; ignored while the plugin has no live sidebar panel.
    pub exclusive_sidebar: Option<bool>,
}

/// Sparse playback, subtitle, and audio policy patch declared by a plugin preset.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PresetPlaybackSpec {
    pub speed: Option<f64>,
    pub on_eof: Option<PresetOnEof>,
    pub seek_step: Option<f64>,
    pub sub_scale: Option<f64>,
    pub sub_pos: Option<i64>,
    pub sub_border_size: Option<f64>,
    pub sub_shadow_offset: Option<f64>,
    pub sub_back_opacity: Option<u8>,
    pub sub_ass_override: Option<PresetAssOverride>,
    pub deinterlace: Option<DeinterlaceMode>,
    pub audio_channels: Option<AudioChannelsMode>,
    pub audio_eq_preset: Option<AudioEqPreset>,
    pub volume_boost: Option<bool>,
    pub audio_pitch_correction: Option<bool>,
    pub aspect: Option<AspectMode>,
    pub photo_default: Option<PresetPhotoDefault>,
    pub single_click_pause: Option<bool>,
}

/// Named workspace preset contributed by a plugin via `Manifest.preset` or `HostCommand::SetPreset`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetSpec {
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
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.name.trim().is_empty()
            || self.name.len() > 64
            || self.description.as_ref().is_some_and(|d| d.len() > 160)
            || self
                .icon
                .as_ref()
                .is_some_and(|ic| !crate::is_valid_id(ic) || ic.len() > 64)
            || self
                .open_source_id
                .as_ref()
                .is_some_and(|sid| !crate::is_valid_id(sid) || sid.len() > 128)
        {
            return Err("invalid plugin preset");
        }
        Ok(())
    }
}

fn finite_in(value: f64, min: f64, max: f64) -> bool {
    value.is_finite() && (min..=max).contains(&value)
}

/// Full canonical [`PresetSpec`] validation matching the host loader (single-line text
/// checks, built-in theme allowlist, layout dimensions, and playback numeric bounds).
pub fn validate_preset_spec(preset: &PresetSpec) -> Result<(), &'static str> {
    crate::manifest::validate_single_line(&preset.name, 64).map_err(|_| "invalid preset name")?;
    if preset.name.trim().is_empty() {
        return Err("invalid preset name");
    }
    if let Some(desc) = &preset.description {
        crate::manifest::validate_single_line(desc, 160)
            .map_err(|_| "invalid preset description")?;
    }
    if let Some(icon) = &preset.icon
        && (!crate::is_valid_id(icon) || icon.len() > 64)
    {
        return Err("invalid preset icon");
    }
    if let Some(source_id) = &preset.open_source_id
        && (!crate::is_valid_id(source_id) || source_id.len() > 128)
    {
        return Err("invalid preset open_source_id");
    }
    if let Some(layout) = &preset.layout {
        if let Some(PresetThemeSpec::Builtin(id)) = &layout.theme
            && !BUILTIN_THEME_IDS.contains(&id.as_str())
        {
            return Err("invalid preset builtin theme");
        }
        if let Some(width) = layout.directory_width
            && !finite_in(f64::from(width), 160.0, 640.0)
        {
            return Err("invalid preset directory_width");
        }
        if let Some([w, h]) = layout.window_size
            && (!finite_in(f64::from(w), 480.0, 7680.0) || !finite_in(f64::from(h), 300.0, 4320.0))
        {
            return Err("invalid preset window_size");
        }
    }
    if let Some(pb) = &preset.playback {
        if let Some(speed) = pb.speed
            && !finite_in(speed, 0.25, 4.0)
        {
            return Err("invalid preset playback speed");
        }
        if let Some(step) = pb.seek_step
            && !finite_in(step, 1.0, 60.0)
        {
            return Err("invalid preset playback seek_step");
        }
        if let Some(scale) = pb.sub_scale
            && !finite_in(scale, 0.5, 2.5)
        {
            return Err("invalid preset playback sub_scale");
        }
        if let Some(pos) = pb.sub_pos
            && !(0..=150).contains(&pos)
        {
            return Err("invalid preset playback sub_pos");
        }
        if let Some(border) = pb.sub_border_size
            && !finite_in(border, 0.0, 6.0)
        {
            return Err("invalid preset playback sub_border_size");
        }
        if let Some(shadow) = pb.sub_shadow_offset
            && !finite_in(shadow, 0.0, 4.0)
        {
            return Err("invalid preset playback sub_shadow_offset");
        }
        if let Some(opacity) = pb.sub_back_opacity
            && opacity > 100
        {
            return Err("invalid preset playback sub_back_opacity");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        BUILTIN_THEME_IDS, PresetDockStyle, PresetLayoutSpec, PresetOnEof, PresetPlaybackSpec,
        PresetSide, PresetSpec, PresetThemeSpec, PresetWindowFrame,
    };
    use crate::workbench::{AspectMode, AudioEqPreset, SidebarTab};

    #[test]
    fn preset_spec_roundtrips_strictly_and_rejects_removed_fields() {
        assert_eq!(
            BUILTIN_THEME_IDS,
            &["graphite", "oled", "studio", "glacier", "daylight", "paper"]
        );

        let raw = r#"{
            "name": "B站模式",
            "description": "弹幕工具栏与右侧分区",
            "icon": "layers",
            "layout": {
                "theme": "self",
                "window_frame": "frameless",
                "dock_style": "floating",
                "fit_window_to_video": false,
                "directory_side": "right",
                "directory_open": true,
                "sidebar_mode": "browse"
            },
            "playback": {
                "speed": 1.25,
                "on_eof": "next",
                "seek_step": 5.0,
                "audio_eq_preset": "voice",
                "aspect": "ratio16x9"
            },
            "open_source_id": "bili_main"
        }"#;
        let spec: PresetSpec = serde_json::from_str(raw).unwrap();
        assert!(spec.validate().is_ok());
        assert_eq!(spec.name, "B站模式");
        assert_eq!(spec.open_source_id.as_deref(), Some("bili_main"));
        let layout = spec.layout.as_ref().unwrap();
        assert_eq!(layout.theme, Some(PresetThemeSpec::SelfTheme));
        assert_eq!(layout.window_frame, Some(PresetWindowFrame::Frameless));
        assert_eq!(layout.dock_style, Some(PresetDockStyle::Floating));
        assert_eq!(layout.fit_window_to_video, Some(false));
        assert_eq!(layout.directory_side, Some(PresetSide::Right));
        assert_eq!(layout.sidebar_mode, Some(SidebarTab::Browse));
        let playback = spec.playback.as_ref().unwrap();
        assert_eq!(playback.speed, Some(1.25));
        assert_eq!(playback.on_eof, Some(PresetOnEof::Next));
        assert_eq!(playback.audio_eq_preset, Some(AudioEqPreset::Voice));
        assert_eq!(playback.aspect, Some(AspectMode::Ratio16x9));

        // Roundtrip serialization preserves exact enum spelling.
        let encoded = serde_json::to_string(&spec).unwrap();
        let decoded: PresetSpec = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, spec);

        let repeat_pb: PresetPlaybackSpec =
            serde_json::from_str(r#"{"on_eof":"repeat_all"}"#).unwrap();
        assert_eq!(repeat_pb.on_eof, Some(PresetOnEof::RepeatAll));
        let shuffle_pb: PresetPlaybackSpec =
            serde_json::from_str(r#"{"on_eof":"shuffle"}"#).unwrap();
        assert_eq!(shuffle_pb.on_eof, Some(PresetOnEof::Shuffle));

        // Removed legacy fields, unknown keys, and unknown enum variants are strictly rejected.
        for bad_layout in [
            r#"{"chrome_style":"floating"}"#,
            r#"{"dock_style":"dual_row"}"#,
            r#"{"window_frame":"minimal"}"#,
            r#"{"fit_window_to_video":"off"}"#,
            r#"{"sidebar_mode":"plugins"}"#,
            r#"{"future_layout_opt":true}"#,
        ] {
            assert!(
                serde_json::from_str::<PresetLayoutSpec>(bad_layout).is_err(),
                "expected rejection for {bad_layout}"
            );
        }
        for bad_pb in [
            r#"{"on_eof":"future_mode"}"#,
            r#"{"future_playback_opt":99}"#,
        ] {
            assert!(
                serde_json::from_str::<PresetPlaybackSpec>(bad_pb).is_err(),
                "expected rejection for {bad_pb}"
            );
        }
        assert!(serde_json::from_str::<PresetSpec>(r#"{"name":"X","unknown_key":1}"#).is_err());

        // Cross-plugin theme references with colons are strictly rejected.
        assert!(serde_json::from_str::<PresetThemeSpec>(r#""plugin:other""#).is_err());
        assert_eq!(
            serde_json::from_str::<PresetThemeSpec>(r#""oled""#).unwrap(),
            PresetThemeSpec::Builtin("oled".into())
        );
    }
}
