//! Fluent builders and command helpers for plugin-defined workspace presets
//! (`Manifest.preset`, `HostCommand::SetPreset`, `HostCommand::ActivatePreset`).

use iris_api::{
    AspectMode, AudioChannelsMode, AudioEqPreset, DeinterlaceMode, PresetAssOverride,
    PresetDockStyle, PresetLayoutSpec, PresetOnEof, PresetOsdAnchor, PresetPhotoDefault,
    PresetPlaybackSpec, PresetSide, PresetSpec, PresetThemeSpec, PresetWindowFrame, SidebarTab,
    v2::HostCommand,
};

/// Replaces or clears this plugin's runtime workspace preset (`HostCommand::SetPreset`).
pub fn set_preset(preset: Option<PresetSpec>) -> HostCommand {
    HostCommand::SetPreset {
        preset: preset.map(Box::new),
    }
}

/// Requests activating this plugin's own preset (requires user-initiated event turn).
pub fn activate_preset() -> HostCommand {
    HostCommand::ActivatePreset { active: true }
}

/// Requests exiting this plugin's currently active preset back to `"default"` (user-initiated).
pub fn deactivate_preset() -> HostCommand {
    HostCommand::ActivatePreset { active: false }
}

/// Builder for [`PresetSpec`].
pub struct PresetBuilder {
    spec: PresetSpec,
}

impl PresetBuilder {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            spec: PresetSpec {
                name: name.into(),
                description: None,
                icon: None,
                layout: None,
                playback: None,
                open_source_id: None,
            },
        }
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.spec.description = Some(description.into());
        self
    }

    pub fn icon(mut self, icon: impl Into<String>) -> Self {
        self.spec.icon = Some(icon.into());
        self
    }

    pub fn open_source(mut self, source_id: impl Into<String>) -> Self {
        self.spec.open_source_id = Some(source_id.into());
        self
    }

    pub fn layout(mut self, layout: impl Into<PresetLayoutSpec>) -> Self {
        self.spec.layout = Some(layout.into());
        self
    }

    pub fn playback(mut self, playback: impl Into<PresetPlaybackSpec>) -> Self {
        self.spec.playback = Some(playback.into());
        self
    }

    pub fn build(self) -> PresetSpec {
        self.spec
    }
}

/// Builder for [`PresetLayoutSpec`].
#[derive(Default)]
pub struct PresetLayoutBuilder {
    spec: PresetLayoutSpec,
}

impl PresetLayoutBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Activates this plugin's own `UiTheme` (requires `Capability::UiTheme`).
    pub fn self_theme(mut self) -> Self {
        self.spec.theme = Some(PresetThemeSpec::SelfTheme);
        self
    }

    /// Activates a built-in host theme (e.g. `"graphite"`, `"oled"`, `"daylight"`).
    pub fn builtin_theme(mut self, theme_id: impl Into<String>) -> Self {
        self.spec.theme = Some(PresetThemeSpec::Builtin(theme_id.into()));
        self
    }

    pub fn window_frame(mut self, frame: PresetWindowFrame) -> Self {
        self.spec.window_frame = Some(frame);
        self
    }

    pub fn dock_style(mut self, style: PresetDockStyle) -> Self {
        self.spec.dock_style = Some(style);
        self
    }

    pub fn fit_window_to_video(mut self, enabled: bool) -> Self {
        self.spec.fit_window_to_video = Some(enabled);
        self
    }

    pub fn directory_side(mut self, side: PresetSide) -> Self {
        self.spec.directory_side = Some(side);
        self
    }

    pub fn directory_width(mut self, width: f32) -> Self {
        self.spec.directory_width = Some(width);
        self
    }

    pub fn directory_open(mut self, open: bool) -> Self {
        self.spec.directory_open = Some(open);
        self
    }

    pub fn sidebar_mode(mut self, tab: SidebarTab) -> Self {
        self.spec.sidebar_mode = Some(tab);
        self
    }

    pub fn always_on_top(mut self, enabled: bool) -> Self {
        self.spec.always_on_top = Some(enabled);
        self
    }

    pub fn photo_filmstrip(mut self, visible: bool) -> Self {
        self.spec.photo_filmstrip = Some(visible);
        self
    }

    pub fn osd_anchor(mut self, anchor: PresetOsdAnchor) -> Self {
        self.spec.osd_anchor = Some(anchor);
        self
    }

    pub fn window_size(mut self, width: f32, height: f32) -> Self {
        self.spec.window_size = Some([width, height]);
        self
    }

    /// Gives this plugin the whole sidebar while the preset is active (requires `UiSidebar`).
    pub fn exclusive_sidebar(mut self, exclusive: bool) -> Self {
        self.spec.exclusive_sidebar = Some(exclusive);
        self
    }

    pub fn build(self) -> PresetLayoutSpec {
        self.spec
    }
}

impl From<PresetLayoutBuilder> for PresetLayoutSpec {
    fn from(builder: PresetLayoutBuilder) -> Self {
        builder.build()
    }
}

/// Builder for [`PresetPlaybackSpec`].
#[derive(Default)]
pub struct PresetPlaybackBuilder {
    spec: PresetPlaybackSpec,
}

impl PresetPlaybackBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn speed(mut self, speed: f64) -> Self {
        self.spec.speed = Some(speed);
        self
    }

    pub fn on_eof(mut self, on_eof: PresetOnEof) -> Self {
        self.spec.on_eof = Some(on_eof);
        self
    }

    pub fn seek_step(mut self, seconds: f64) -> Self {
        self.spec.seek_step = Some(seconds);
        self
    }

    pub fn sub_scale(mut self, scale: f64) -> Self {
        self.spec.sub_scale = Some(scale);
        self
    }

    pub fn sub_pos(mut self, pos: i64) -> Self {
        self.spec.sub_pos = Some(pos);
        self
    }

    pub fn sub_border_size(mut self, size: f64) -> Self {
        self.spec.sub_border_size = Some(size);
        self
    }

    pub fn sub_shadow_offset(mut self, offset: f64) -> Self {
        self.spec.sub_shadow_offset = Some(offset);
        self
    }

    pub fn sub_back_opacity(mut self, opacity: u8) -> Self {
        self.spec.sub_back_opacity = Some(opacity);
        self
    }

    pub fn sub_ass_override(mut self, mode: PresetAssOverride) -> Self {
        self.spec.sub_ass_override = Some(mode);
        self
    }

    pub fn deinterlace(mut self, mode: DeinterlaceMode) -> Self {
        self.spec.deinterlace = Some(mode);
        self
    }

    pub fn audio_channels(mut self, channels: AudioChannelsMode) -> Self {
        self.spec.audio_channels = Some(channels);
        self
    }

    pub fn audio_eq_preset(mut self, preset: AudioEqPreset) -> Self {
        self.spec.audio_eq_preset = Some(preset);
        self
    }

    pub fn volume_boost(mut self, enabled: bool) -> Self {
        self.spec.volume_boost = Some(enabled);
        self
    }

    pub fn audio_pitch_correction(mut self, enabled: bool) -> Self {
        self.spec.audio_pitch_correction = Some(enabled);
        self
    }

    pub fn aspect(mut self, aspect: AspectMode) -> Self {
        self.spec.aspect = Some(aspect);
        self
    }

    pub fn photo_default(mut self, mode: PresetPhotoDefault) -> Self {
        self.spec.photo_default = Some(mode);
        self
    }

    pub fn single_click_pause(mut self, enabled: bool) -> Self {
        self.spec.single_click_pause = Some(enabled);
        self
    }

    pub fn build(self) -> PresetPlaybackSpec {
        self.spec
    }
}

impl From<PresetPlaybackBuilder> for PresetPlaybackSpec {
    fn from(builder: PresetPlaybackBuilder) -> Self {
        builder.build()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PresetBuilder, PresetLayoutBuilder, PresetPlaybackBuilder, activate_preset,
        deactivate_preset, set_preset,
    };
    use iris_api::{
        PresetDockStyle, PresetOnEof, PresetSide, PresetThemeSpec, PresetWindowFrame, SidebarTab,
        v2::HostCommand,
    };

    #[test]
    fn preset_builders_construct_valid_specs_and_commands() {
        let spec = PresetBuilder::new("B站模式")
            .description("弹幕工具栏 · 右侧B站分区")
            .icon("layers")
            .open_source("bili")
            .layout(
                PresetLayoutBuilder::new()
                    .self_theme()
                    .window_frame(PresetWindowFrame::Frameless)
                    .dock_style(PresetDockStyle::Floating)
                    .fit_window_to_video(false)
                    .directory_open(true)
                    .directory_side(PresetSide::Right)
                    .sidebar_mode(SidebarTab::Browse),
            )
            .playback(
                PresetPlaybackBuilder::new()
                    .on_eof(PresetOnEof::Next)
                    .seek_step(5.0),
            )
            .build();

        assert_eq!(spec.name, "B站模式");
        assert_eq!(spec.open_source_id.as_deref(), Some("bili"));
        let layout = spec.layout.as_ref().unwrap();
        assert_eq!(layout.theme, Some(PresetThemeSpec::SelfTheme));
        assert_eq!(layout.window_frame, Some(PresetWindowFrame::Frameless));
        assert_eq!(layout.dock_style, Some(PresetDockStyle::Floating));
        assert_eq!(layout.fit_window_to_video, Some(false));
        assert_eq!(layout.sidebar_mode, Some(SidebarTab::Browse));
        assert!(matches!(
            set_preset(Some(spec)),
            HostCommand::SetPreset { preset: Some(_) }
        ));
        assert!(matches!(
            set_preset(None),
            HostCommand::SetPreset { preset: None }
        ));
        assert!(matches!(
            activate_preset(),
            HostCommand::ActivatePreset { active: true }
        ));
        assert!(matches!(
            deactivate_preset(),
            HostCommand::ActivatePreset { active: false }
        ));
    }
}
