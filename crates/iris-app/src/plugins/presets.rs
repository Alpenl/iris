//! Translates plugin-contributed [`iris_api::PresetSpec`] entries into host
//! [`iris_core::preset::WorkspacePreset`] items while enforcing `Capability::UiTheme`,
//! `Capability::MediaSource`, and `Capability::ControlPlayback` boundaries.

use iris_api::v2::{Capability, SidebarTab as ApiSidebarTab, source::SourceDescriptor};
use iris_api::{
    AspectMode as ApiAspectMode, AudioChannelsMode as ApiAudioChannelsMode,
    AudioEqPreset as ApiAudioEqPreset, DeinterlaceMode as ApiDeinterlaceMode, PresetAssOverride,
    PresetChromeStyle, PresetFitWindow, PresetLayoutSpec, PresetOnEof, PresetOsdAnchor,
    PresetPhotoDefault, PresetPlaybackSpec, PresetSide, PresetSpec, PresetThemeSpec,
};
use iris_core::catalog::SidebarMode;
use iris_core::player::AspectMode;
use iris_core::preset::{
    LayoutPatch, PlaybackPatch, PresetOrigin, WorkspacePreset, parse_plugin_preset_id,
    plugin_preset_id, sanitize_preset,
};
use iris_core::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, DeinterlaceMode, DockStyle,
    FitWindowToVideoPreference, OnEof, OsdAnchor, PhotoDefault, Side, WindowFrame,
};
use iris_plugin_host::{PluginInfo, WindowSession};

/// Maps the protocol's single `chrome_style` onto the host frame + dock pair. `auto` (follow
/// the theme) leaves both unchanged: themes no longer decide the window structure.
fn map_chrome_style(style: PresetChromeStyle) -> Option<(WindowFrame, DockStyle)> {
    match style {
        PresetChromeStyle::Auto => None,
        PresetChromeStyle::Standard => Some((WindowFrame::Standard, DockStyle::Standard)),
        PresetChromeStyle::Floating => Some((WindowFrame::Frameless, DockStyle::Floating)),
        PresetChromeStyle::DualRow => Some((WindowFrame::Standard, DockStyle::DualRow)),
        PresetChromeStyle::Minimal => Some((WindowFrame::Frameless, DockStyle::Standard)),
    }
}

/// `auto` (follow the theme) reads as off: themes no longer resize the window.
fn map_fit_window(fit: PresetFitWindow) -> FitWindowToVideoPreference {
    match fit {
        PresetFitWindow::On => FitWindowToVideoPreference::On,
        PresetFitWindow::Auto | PresetFitWindow::Off => FitWindowToVideoPreference::Off,
    }
}

fn map_side(side: PresetSide) -> Side {
    match side {
        PresetSide::Left => Side::Left,
        PresetSide::Right => Side::Right,
    }
}

fn map_sidebar_tab(tab: ApiSidebarTab) -> SidebarMode {
    match tab {
        ApiSidebarTab::Files | ApiSidebarTab::Sources | ApiSidebarTab::Plugins => {
            SidebarMode::Browse
        }
        ApiSidebarTab::Queue => SidebarMode::Playlist,
    }
}

fn map_osd_anchor(anchor: PresetOsdAnchor) -> OsdAnchor {
    match anchor {
        PresetOsdAnchor::TopCenter => OsdAnchor::TopCenter,
        PresetOsdAnchor::TopLeft => OsdAnchor::TopLeft,
        PresetOsdAnchor::TopRight => OsdAnchor::TopRight,
        PresetOsdAnchor::BottomCenter => OsdAnchor::BottomCenter,
    }
}

fn map_on_eof(eof: PresetOnEof) -> OnEof {
    match eof {
        PresetOnEof::Pause => OnEof::Pause,
        PresetOnEof::Next => OnEof::Next,
        PresetOnEof::RepeatAll => OnEof::RepeatAll,
        PresetOnEof::Loop => OnEof::Loop,
        PresetOnEof::Shuffle => OnEof::Shuffle,
    }
}

fn map_ass_override(mode: PresetAssOverride) -> AssOverride {
    match mode {
        PresetAssOverride::No => AssOverride::No,
        PresetAssOverride::Scale => AssOverride::Scale,
        PresetAssOverride::Force => AssOverride::Force,
        PresetAssOverride::Strip => AssOverride::Strip,
    }
}

fn map_deinterlace(mode: ApiDeinterlaceMode) -> DeinterlaceMode {
    match mode {
        ApiDeinterlaceMode::Auto => DeinterlaceMode::Auto,
        ApiDeinterlaceMode::Yes => DeinterlaceMode::Yes,
        ApiDeinterlaceMode::No => DeinterlaceMode::No,
    }
}

fn map_audio_channels(mode: ApiAudioChannelsMode) -> AudioChannelsMode {
    match mode {
        ApiAudioChannelsMode::AutoSafe => AudioChannelsMode::AutoSafe,
        ApiAudioChannelsMode::Stereo => AudioChannelsMode::Stereo,
        ApiAudioChannelsMode::Mono => AudioChannelsMode::Mono,
    }
}

fn map_audio_eq(preset: ApiAudioEqPreset) -> AudioEqPreset {
    match preset {
        ApiAudioEqPreset::Flat => AudioEqPreset::Flat,
        ApiAudioEqPreset::Voice => AudioEqPreset::Voice,
        ApiAudioEqPreset::BassBoost => AudioEqPreset::BassBoost,
        ApiAudioEqPreset::Cinema => AudioEqPreset::Cinema,
        ApiAudioEqPreset::LateNight => AudioEqPreset::LateNight,
    }
}

fn map_aspect(aspect: ApiAspectMode) -> AspectMode {
    match aspect {
        ApiAspectMode::Original => AspectMode::Original,
        ApiAspectMode::Ratio16x9 => AspectMode::Ratio16x9,
        ApiAspectMode::Ratio4x3 => AspectMode::Ratio4x3,
        ApiAspectMode::Ratio21x9 => AspectMode::Ratio21x9,
        ApiAspectMode::FillCrop => AspectMode::FillCrop,
    }
}

fn map_photo_default(mode: PresetPhotoDefault) -> PhotoDefault {
    match mode {
        PresetPhotoDefault::Fit => PhotoDefault::Fit,
        PresetPhotoDefault::Actual => PhotoDefault::Actual,
    }
}

fn convert_layout_spec(
    plugin_id: &str,
    info: Option<&PluginInfo>,
    spec: &PresetLayoutSpec,
) -> LayoutPatch {
    let has_control = info.is_some_and(|p| p.has_capability(Capability::ControlPlayback));
    let theme_id = match &spec.theme {
        Some(PresetThemeSpec::SelfTheme) => {
            if info.is_some_and(PluginInfo::has_ui_theme_grant) {
                Some(format!("plugin:{plugin_id}"))
            } else {
                None
            }
        }
        Some(PresetThemeSpec::Builtin(id))
            if iris_api::BUILTIN_THEME_IDS.contains(&id.as_str()) =>
        {
            Some(id.clone())
        }
        _ => None,
    };
    let frame_dock = spec.chrome_style.and_then(map_chrome_style);
    LayoutPatch {
        theme_id,
        window_frame: frame_dock.map(|(frame, _)| frame),
        dock_style: frame_dock.map(|(_, dock)| dock),
        fit_window_to_video: spec.fit_window_to_video.map(map_fit_window),
        directory_side: spec.directory_side.map(map_side),
        directory_width: spec.directory_width,
        directory_open: spec.directory_open,
        sidebar_mode: spec.sidebar_mode.map(map_sidebar_tab),
        window_size: spec.window_size.map(|[w, h]| (w, h)),
        // `SetAlwaysOnTop` requires `Capability::ControlPlayback`; gate preset pin identically.
        always_on_top: has_control.then_some(spec.always_on_top).flatten(),
        photo_filmstrip: spec.photo_filmstrip,
        osd_anchor: spec.osd_anchor.map(map_osd_anchor),
        ui_size: None,
        ui_font_scale: None,
    }
}

fn convert_playback_spec(
    info: Option<&PluginInfo>,
    spec: &PresetPlaybackSpec,
) -> Option<PlaybackPatch> {
    let has_control = info.is_some_and(|p| p.has_capability(Capability::ControlPlayback));
    let patch = PlaybackPatch {
        // Privileged live mpv playback & audio/subtitle overrides require `ControlPlayback`.
        speed: has_control.then_some(spec.speed).flatten(),
        on_eof: spec.on_eof.map(map_on_eof),
        seek_step: spec.seek_step,
        sub_scale: spec.sub_scale,
        sub_pos: has_control.then_some(spec.sub_pos).flatten(),
        sub_font: None,
        sub_border_size: spec.sub_border_size,
        sub_shadow_offset: spec.sub_shadow_offset,
        sub_back_opacity: spec.sub_back_opacity,
        sub_ass_override: spec.sub_ass_override.map(map_ass_override),
        deinterlace: has_control
            .then(|| spec.deinterlace.map(map_deinterlace))
            .flatten(),
        audio_channels: has_control
            .then(|| spec.audio_channels.map(map_audio_channels))
            .flatten(),
        audio_eq_preset: has_control
            .then(|| spec.audio_eq_preset.map(map_audio_eq))
            .flatten(),
        volume_boost: has_control.then_some(spec.volume_boost).flatten(),
        audio_pitch_correction: spec.audio_pitch_correction,
        aspect: has_control.then(|| spec.aspect.map(map_aspect)).flatten(),
        photo_default: spec.photo_default.map(map_photo_default),
        single_click_pause: spec.single_click_pause,
    };
    (patch != PlaybackPatch::default()).then_some(patch)
}

fn resolve_open_source<'w>(
    window: &'w WindowSession,
    cached_sources: &mut Option<Vec<(&'w str, &'w str, &'w SourceDescriptor)>>,
    plugin_id: &str,
    info: Option<&PluginInfo>,
    source_id: Option<&str>,
) -> Option<(String, String)> {
    let sid = source_id?.trim();
    if sid.is_empty() {
        return None;
    }
    if !info.is_some_and(|p| p.has_capability(Capability::MediaSource)) {
        return None;
    }
    let declared_manifest = info
        .and_then(|p| p.binding.as_ref())
        .is_some_and(|b| b.manifest.sources.iter().any(|s| s.id == sid));
    if declared_manifest {
        return Some((plugin_id.to_owned(), sid.to_owned()));
    }
    let sources = cached_sources.get_or_insert_with(|| window.media_sources());
    let declared_live = sources
        .iter()
        .any(|(pid, _, src)| *pid == plugin_id && src.id == sid);
    declared_live.then(|| (plugin_id.to_owned(), sid.to_owned()))
}

/// Checks whether a plugin holds the capabilities needed to programmatically self-activate
/// `preset` via `HostCommand::ActivatePreset`, blocking zero-permission plugins from smuggling
/// playback, window geometry, chrome, or sidebar mutations via `SetPresets` + `ActivatePreset`.
pub(super) fn plugin_preset_authorized_for_programmatic_activation(
    info: Option<&PluginInfo>,
    preset: &WorkspacePreset,
) -> bool {
    let Some(info) = info else {
        return false;
    };
    let has_control = info.has_capability(Capability::ControlPlayback);
    let has_theme = info.has_ui_theme_grant();
    let has_sidebar = info.has_capability(Capability::UiSidebar);

    if preset.playback.is_some() && !has_control {
        return false;
    }
    if let Some(l) = &preset.layout {
        if (l.always_on_top.is_some() || l.window_size.is_some()) && !has_control {
            return false;
        }
        if (l.theme_id.is_some()
            || l.window_frame.is_some()
            || l.dock_style.is_some()
            || l.fit_window_to_video.is_some()
            || l.osd_anchor.is_some()
            || l.photo_filmstrip.is_some())
            && !(has_theme || has_control)
        {
            return false;
        }
        if (l.directory_open.is_some()
            || l.directory_side.is_some()
            || l.directory_width.is_some()
            || l.sidebar_mode.is_some())
            && !(has_sidebar || has_theme)
        {
            return false;
        }
    }
    preset.open_source.is_none() || info.has_capability(Capability::MediaSource)
}

fn convert_plugin_preset_with_context<'w>(
    window: &'w WindowSession,
    cached_sources: &mut Option<Vec<(&'w str, &'w str, &'w SourceDescriptor)>>,
    info: Option<&PluginInfo>,
    plugin_id: &str,
    plugin_name: &str,
    spec: &PresetSpec,
) -> WorkspacePreset {
    let layout = spec
        .layout
        .as_ref()
        .map(|l| convert_layout_spec(plugin_id, info, l))
        .filter(|l| *l != LayoutPatch::default());
    let mut preset = WorkspacePreset {
        id: plugin_preset_id(plugin_id),
        name: spec.name.clone(),
        description: spec.description.clone().unwrap_or_default(),
        origin: PresetOrigin::Plugin {
            plugin_id: plugin_id.to_owned(),
            plugin_name: plugin_name.to_owned(),
            icon: spec.icon.clone(),
        },
        layout,
        playback: spec
            .playback
            .as_ref()
            .and_then(|pb| convert_playback_spec(info, pb)),
        // Plugin presets can NEVER enable/disable other plugins.
        plugins: None,
        open_source: resolve_open_source(
            window,
            cached_sources,
            plugin_id,
            info,
            spec.open_source_id.as_deref(),
        ),
    };
    sanitize_preset(&mut preset);
    preset
}

/// Whether `plugin_id`'s preset takes the whole sidebar right now: it sets
/// `layout.exclusive_sidebar`, the plugin holds `UiSidebar`, and its sidebar panel is up.
/// Without a panel the normal sidebar stays, so a crashed plugin never leaves it empty.
pub(super) fn preset_claims_sidebar(window: &WindowSession, plugin_id: &str) -> bool {
    window
        .preset_for(plugin_id)
        .and_then(|spec| spec.layout.as_ref())
        .is_some_and(|l| l.exclusive_sidebar == Some(true))
        && window
            .list()
            .iter()
            .any(|p| p.id == plugin_id && p.has_capability(Capability::UiSidebar))
        && window
            .sidebar_panels()
            .iter()
            .any(|(pid, _)| *pid == plugin_id)
}

/// Converts all active plugin-contributed presets on `window` into sanitized,
/// capability-enforced [`WorkspacePreset`] items.
pub(super) fn plugin_presets_as_workspace(window: &WindowSession) -> Vec<WorkspacePreset> {
    let plugins = window.list();
    let mut cached_sources = None;
    let mut last_info: Option<(&str, Option<&PluginInfo>)> = None;
    window
        .presets()
        .into_iter()
        .map(|(pid, pname, spec)| {
            let info = match last_info {
                Some((cached_pid, info)) if cached_pid == pid => info,
                _ => {
                    let found = plugins.iter().find(|p| p.id == pid);
                    last_info = Some((pid, found));
                    found
                }
            };
            convert_plugin_preset_with_context(window, &mut cached_sources, info, pid, pname, spec)
        })
        .collect()
}

/// Resolves a single plugin preset by canonical `"plugin:<pid>"` without converting
/// unrelated presets across other plugins.
pub(super) fn find_plugin_preset(window: &WindowSession, full_id: &str) -> Option<WorkspacePreset> {
    let target_pid = parse_plugin_preset_id(full_id)?;
    let spec = window.preset_for(target_pid)?;
    let info = window.list().iter().find(|p| p.id == target_pid);
    let pname = info
        .and_then(|p| p.binding.as_ref())
        .map_or(target_pid, |b| b.manifest.name.as_str());
    let mut cached_sources = None;
    Some(convert_plugin_preset_with_context(
        window,
        &mut cached_sources,
        info,
        target_pid,
        pname,
        spec,
    ))
}

/// Resolves only the display name of a single plugin preset by canonical `"plugin:<pid>"`.
pub(super) fn find_plugin_preset_name(window: &WindowSession, full_id: &str) -> Option<String> {
    let target_pid = parse_plugin_preset_id(full_id)?;
    window.preset_for(target_pid).map(|spec| spec.name.clone())
}

/// Returns canonical `"plugin:<pid>"` IDs for all enabled plugin presets in display order.
pub(super) fn plugin_preset_ids(window: &WindowSession) -> Vec<String> {
    window
        .presets()
        .into_iter()
        .map(|(pid, _, _)| plugin_preset_id(pid))
        .collect()
}
