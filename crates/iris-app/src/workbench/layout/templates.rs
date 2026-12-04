//! Built-in declarative shell layout templates and patch merge pipeline.

use iris_api::{
    BarPlacement, BarSpec, ControlDisplayStyle, HostControlId, LayoutItem, OsdAnchor,
    ShellLayoutSpec, SidebarTabId, TimelineStyle,
};

/// Editable shell bar zones in the declarative layout editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LayoutZone {
    Titlebar,
    DockVideo,
    DockAudio,
    DockPhoto,
    DockFullscreen,
}

impl LayoutZone {
    pub const ALL: &'static [LayoutZone] = &[
        LayoutZone::Titlebar,
        LayoutZone::DockVideo,
        LayoutZone::DockAudio,
        LayoutZone::DockPhoto,
        LayoutZone::DockFullscreen,
    ];

    pub fn bar(self, spec: &ShellLayoutSpec) -> Option<&BarSpec> {
        match self {
            LayoutZone::Titlebar => spec.titlebar.as_ref(),
            LayoutZone::DockVideo => spec.dock_video.as_ref(),
            LayoutZone::DockAudio => spec.dock_audio.as_ref(),
            LayoutZone::DockPhoto => spec.dock_photo.as_ref(),
            LayoutZone::DockFullscreen => spec.dock_fullscreen.as_ref(),
        }
    }

    pub fn bar_mut(self, spec: &mut ShellLayoutSpec) -> &mut Option<BarSpec> {
        match self {
            LayoutZone::Titlebar => &mut spec.titlebar,
            LayoutZone::DockVideo => &mut spec.dock_video,
            LayoutZone::DockAudio => &mut spec.dock_audio,
            LayoutZone::DockPhoto => &mut spec.dock_photo,
            LayoutZone::DockFullscreen => &mut spec.dock_fullscreen,
        }
    }
}

use iris_core::locale::UiLocale;

/// Metadata for a built-in declarative shell layout template.
#[derive(Clone, Copy, Debug)]
pub struct LayoutTemplateInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub name_en: &'static str,
    pub description: &'static str,
    pub description_en: &'static str,
}

impl LayoutTemplateInfo {
    pub const fn display_name(self, locale: UiLocale) -> &'static str {
        locale.pick(self.name, self.name_en)
    }

    pub const fn display_description(self, locale: UiLocale) -> &'static str {
        locale.pick(self.description, self.description_en)
    }
}

pub const BUILTIN_LAYOUT_TEMPLATES: &[LayoutTemplateInfo] = &[
    LayoutTemplateInfo {
        id: "iris_default",
        name: "Iris 默认",
        name_en: "Iris Default",
        description: "顶部标题栏 + 贴底单行控制栏与贴缝进度条",
        description_en: "Top titlebar with bottom-docked single-row controls and seam timeline",
    },
    LayoutTemplateInfo {
        id: "iina_floating",
        name: "IINA 悬浮胶囊",
        name_en: "IINA Floating Pill",
        description: "居中悬浮双行圆角胶囊底栏，窗口沉浸隐藏标题栏",
        description_en: "Centered floating two-row rounded capsule dock with hidden titlebar",
    },
    LayoutTemplateInfo {
        id: "potplayer_dual",
        name: "PotPlayer 双行密排",
        name_en: "PotPlayer Dual-Row",
        description: "独立进度条行 + 下方高密度逐帧与控制按钮行",
        description_en: "Dedicated timeline row above a high-density frame-step and control row",
    },
    LayoutTemplateInfo {
        id: "minimal",
        name: "极简小窗",
        name_en: "Minimal",
        description: "精简悬浮控制条，仅保留核心播放、时间、音量与全屏",
        description_en: "Compact floating dock with only playback, time, volume, and fullscreen",
    },
];

fn default_titlebar_spec() -> BarSpec {
    use HostControlId::*;
    BarSpec {
        visible: true,
        placement: BarPlacement::TopDocked,
        floating_max_width: None,
        timeline_style: TimelineStyle::Seam,
        rows: vec![vec![
            LayoutItem::control(Brand),
            LayoutItem::Separator,
            LayoutItem::control(Breadcrumb),
            LayoutItem::Spacer,
            LayoutItem::control_priority(MediaMeta, 2),
            LayoutItem::control(UpdateBadge),
            LayoutItem::control_priority(PresetSwitcher, 1),
            LayoutItem::control(AlwaysOnTop),
        ]],
    }
}

fn default_video_dock() -> BarSpec {
    use HostControlId::*;
    BarSpec {
        visible: true,
        placement: BarPlacement::BottomDocked,
        floating_max_width: None,
        timeline_style: TimelineStyle::Seam,
        rows: vec![vec![
            LayoutItem::control(SidebarToggle),
            LayoutItem::Separator,
            LayoutItem::control_priority(PrevMedia, 1),
            LayoutItem::control(PlayPause),
            LayoutItem::control_priority(NextMedia, 1),
            LayoutItem::control(TimeReadout),
            LayoutItem::control_priority(AbLoop, 1),
            LayoutItem::Spacer,
            LayoutItem::PluginStatusSlot,
            LayoutItem::PluginToolbarSlot,
            LayoutItem::control_priority(StreamVariant, 1),
            LayoutItem::control_priority(Screenshot, 3),
            LayoutItem::control_priority(LoopToggle, 3),
            LayoutItem::control_priority(AspectCycle, 3),
            LayoutItem::control_priority(Subtitles, 2),
            LayoutItem::control_priority(AudioTrack, 2),
            LayoutItem::control_priority(Speed, 1),
            LayoutItem::control(MoreMenu),
            LayoutItem::Separator,
            LayoutItem::control_priority(Volume, 1),
            LayoutItem::Separator,
            LayoutItem::control_priority(CommandPalette, 1),
            LayoutItem::control_priority(MediaInfo, 3),
            LayoutItem::control_priority(Favorite, 3),
            LayoutItem::control(Settings),
            LayoutItem::control(Fullscreen),
        ]],
    }
}

fn default_audio_dock() -> BarSpec {
    use HostControlId::*;
    BarSpec {
        visible: true,
        placement: BarPlacement::BottomDocked,
        floating_max_width: None,
        timeline_style: TimelineStyle::Seam,
        rows: vec![vec![
            LayoutItem::control(SidebarToggle),
            LayoutItem::Separator,
            LayoutItem::control_priority(PrevMedia, 1),
            LayoutItem::control(PlayPause),
            LayoutItem::control_priority(NextMedia, 1),
            LayoutItem::control(TimeReadout),
            LayoutItem::control_priority(AbLoop, 1),
            LayoutItem::Spacer,
            LayoutItem::PluginStatusSlot,
            LayoutItem::PluginToolbarSlot,
            LayoutItem::control_priority(StreamVariant, 1),
            LayoutItem::control_priority(LoopToggle, 2),
            LayoutItem::control_priority(AudioTrack, 2),
            LayoutItem::control_priority(Speed, 1),
            LayoutItem::Separator,
            LayoutItem::control_priority(Volume, 1),
            LayoutItem::Separator,
            LayoutItem::control_priority(CommandPalette, 1),
            LayoutItem::control_priority(MediaInfo, 2),
            LayoutItem::control_priority(Favorite, 2),
            LayoutItem::control(Settings),
            LayoutItem::control(Fullscreen),
        ]],
    }
}

fn default_photo_dock() -> BarSpec {
    use HostControlId::*;
    BarSpec {
        visible: true,
        placement: BarPlacement::BottomDocked,
        floating_max_width: None,
        timeline_style: TimelineStyle::Seam,
        rows: vec![vec![
            LayoutItem::control(SidebarToggle),
            LayoutItem::Separator,
            LayoutItem::control(PrevMedia),
            LayoutItem::control(NextMedia),
            LayoutItem::control(PhotoCounter),
            LayoutItem::Spacer,
            LayoutItem::PluginStatusSlot,
            LayoutItem::PluginToolbarSlot,
            LayoutItem::control_priority(PhotoFilmstrip, 2),
            LayoutItem::control_priority(PhotoFlipH, 2),
            LayoutItem::control_priority(PhotoRotateCw, 1),
            LayoutItem::control(MoreMenu),
            LayoutItem::Separator,
            LayoutItem::control_priority(PhotoZoomControls, 1),
            LayoutItem::control_priority(PhotoFit, 2),
            LayoutItem::control_priority(PhotoActualSize, 2),
            LayoutItem::Separator,
            LayoutItem::control_priority(CommandPalette, 1),
            LayoutItem::control_priority(MediaInfo, 2),
            LayoutItem::control_priority(Favorite, 2),
            LayoutItem::control(Settings),
            LayoutItem::control(Fullscreen),
        ]],
    }
}

/// Returns a complete resolved [`ShellLayoutSpec`] for the requested built-in template ID.
pub fn builtin_shell_layout(template_id: &str) -> ShellLayoutSpec {
    use HostControlId::*;
    match template_id.trim().to_ascii_lowercase().as_str() {
        "iina_floating" => ShellLayoutSpec {
            titlebar: Some(BarSpec {
                visible: false,
                placement: BarPlacement::TopFloating,
                ..default_titlebar_spec()
            }),
            dock_video: Some(BarSpec {
                visible: true,
                placement: BarPlacement::BottomFloating,
                floating_max_width: Some(680.),
                timeline_style: TimelineStyle::Pill,
                rows: vec![
                    vec![
                        LayoutItem::control(PrevMedia),
                        LayoutItem::control(SeekBack),
                        LayoutItem::control(PlayPause),
                        LayoutItem::control(SeekForward),
                        LayoutItem::control(NextMedia),
                        LayoutItem::Spacer,
                        LayoutItem::control_priority(Volume, 1),
                        LayoutItem::control_priority(Subtitles, 2),
                        LayoutItem::control_priority(Speed, 1),
                        LayoutItem::control(MoreMenu),
                        LayoutItem::control(Fullscreen),
                    ],
                    vec![
                        LayoutItem::control(TimeReadout),
                        LayoutItem::control(Timeline),
                    ],
                ],
            }),
            dock_audio: Some(BarSpec {
                visible: true,
                placement: BarPlacement::BottomFloating,
                floating_max_width: Some(640.),
                timeline_style: TimelineStyle::Pill,
                rows: vec![
                    vec![
                        LayoutItem::control(PrevMedia),
                        LayoutItem::control(PlayPause),
                        LayoutItem::control(NextMedia),
                        LayoutItem::Spacer,
                        LayoutItem::control_priority(LoopToggle, 2),
                        LayoutItem::control_priority(Speed, 1),
                        LayoutItem::control(Volume),
                        LayoutItem::control(MoreMenu),
                        LayoutItem::control(Fullscreen),
                    ],
                    vec![
                        LayoutItem::control(TimeReadout),
                        LayoutItem::control(Timeline),
                    ],
                ],
            }),
            dock_photo: Some(BarSpec {
                placement: BarPlacement::BottomFloating,
                floating_max_width: Some(680.),
                ..default_photo_dock()
            }),
            dock_fullscreen: None,
            sidebar_tabs: Some(SidebarTabId::ALL.to_vec()),
            osd_anchor: Some(OsdAnchor::TopCenter),
        },
        "potplayer_dual" => ShellLayoutSpec {
            titlebar: Some(default_titlebar_spec()),
            dock_video: Some(BarSpec {
                visible: true,
                placement: BarPlacement::BottomDocked,
                floating_max_width: None,
                timeline_style: TimelineStyle::Embedded,
                rows: vec![
                    vec![LayoutItem::control(Timeline)],
                    vec![
                        LayoutItem::control(PrevMedia),
                        LayoutItem::control(PlayPause),
                        LayoutItem::control(NextMedia),
                        LayoutItem::Separator,
                        LayoutItem::control_priority(FrameBack, 2),
                        LayoutItem::control_priority(FrameForward, 2),
                        LayoutItem::control(TimeReadout),
                        LayoutItem::control_priority(AbLoop, 1),
                        LayoutItem::PluginStatusSlot,
                        LayoutItem::Spacer,
                        LayoutItem::PluginToolbarSlot,
                        LayoutItem::control_priority(StreamVariant, 1),
                        LayoutItem::control_priority(Screenshot, 2),
                        LayoutItem::control_priority(LoopToggle, 2),
                        LayoutItem::control_priority(AspectCycle, 2),
                        LayoutItem::control_priority(Subtitles, 1),
                        LayoutItem::control_priority(AudioTrack, 1),
                        LayoutItem::control_priority(Speed, 1),
                        LayoutItem::control(MoreMenu),
                        LayoutItem::control_priority(Volume, 1),
                        LayoutItem::control_priority(MediaInfo, 2),
                        LayoutItem::control_priority(Favorite, 2),
                        LayoutItem::control(Fullscreen),
                    ],
                ],
            }),
            dock_audio: Some(BarSpec {
                visible: true,
                placement: BarPlacement::BottomDocked,
                floating_max_width: None,
                timeline_style: TimelineStyle::Embedded,
                rows: vec![
                    vec![LayoutItem::control(Timeline)],
                    default_audio_dock()
                        .rows
                        .into_iter()
                        .next()
                        .unwrap_or_default(),
                ],
            }),
            dock_photo: Some(default_photo_dock()),
            dock_fullscreen: None,
            sidebar_tabs: Some(SidebarTabId::ALL.to_vec()),
            osd_anchor: Some(OsdAnchor::TopCenter),
        },
        "minimal" => ShellLayoutSpec {
            titlebar: Some(BarSpec {
                visible: true,
                placement: BarPlacement::TopDocked,
                floating_max_width: None,
                timeline_style: TimelineStyle::Seam,
                rows: vec![vec![
                    LayoutItem::control(Breadcrumb),
                    LayoutItem::Spacer,
                    LayoutItem::control(AlwaysOnTop),
                    LayoutItem::control(Settings),
                ]],
            }),
            dock_video: Some(BarSpec {
                visible: true,
                placement: BarPlacement::BottomFloating,
                floating_max_width: Some(520.),
                timeline_style: TimelineStyle::Seam,
                rows: vec![vec![
                    LayoutItem::control(PlayPause),
                    LayoutItem::control(TimeReadout),
                    LayoutItem::Spacer,
                    LayoutItem::control_styled(Volume, ControlDisplayStyle::Compact, 1),
                    LayoutItem::control(MoreMenu),
                    LayoutItem::control(Fullscreen),
                ]],
            }),
            dock_audio: Some(BarSpec {
                visible: true,
                placement: BarPlacement::BottomFloating,
                floating_max_width: Some(520.),
                timeline_style: TimelineStyle::Seam,
                rows: vec![vec![
                    LayoutItem::control(PlayPause),
                    LayoutItem::control(TimeReadout),
                    LayoutItem::Spacer,
                    LayoutItem::control_styled(Volume, ControlDisplayStyle::Compact, 1),
                    LayoutItem::control(Fullscreen),
                ]],
            }),
            dock_photo: Some(BarSpec {
                visible: true,
                placement: BarPlacement::BottomFloating,
                floating_max_width: Some(520.),
                timeline_style: TimelineStyle::Seam,
                rows: vec![vec![
                    LayoutItem::control(PrevMedia),
                    LayoutItem::control(NextMedia),
                    LayoutItem::control(PhotoCounter),
                    LayoutItem::Spacer,
                    LayoutItem::control(PhotoFit),
                    LayoutItem::control(Fullscreen),
                ]],
            }),
            dock_fullscreen: None,
            sidebar_tabs: Some(SidebarTabId::ALL.to_vec()),
            osd_anchor: Some(OsdAnchor::TopCenter),
        },
        _ => ShellLayoutSpec {
            titlebar: Some(default_titlebar_spec()),
            dock_video: Some(default_video_dock()),
            dock_audio: Some(default_audio_dock()),
            dock_photo: Some(default_photo_dock()),
            dock_fullscreen: None,
            sidebar_tabs: Some(SidebarTabId::ALL.to_vec()),
            osd_anchor: Some(OsdAnchor::TopCenter),
        },
    }
}

/// Applies non-`None` slots from `patch` on top of `base`.
pub fn merge_shell_layout(base: &mut ShellLayoutSpec, patch: &ShellLayoutSpec) {
    if let Some(bar) = &patch.titlebar {
        base.titlebar = Some(bar.clone());
    }
    if let Some(bar) = &patch.dock_video {
        base.dock_video = Some(bar.clone());
    }
    if let Some(bar) = &patch.dock_audio {
        base.dock_audio = Some(bar.clone());
    }
    if let Some(bar) = &patch.dock_photo {
        base.dock_photo = Some(bar.clone());
    }
    if let Some(bar) = &patch.dock_fullscreen {
        base.dock_fullscreen = Some(bar.clone());
    }
    if let Some(tabs) = &patch.sidebar_tabs
        && !tabs.is_empty()
    {
        base.sidebar_tabs = Some(tabs.clone());
    }
    if let Some(anchor) = patch.osd_anchor {
        base.osd_anchor = Some(anchor);
    }
}

pub(super) fn is_spec_empty(spec: &ShellLayoutSpec) -> bool {
    spec.titlebar.is_none()
        && spec.dock_video.is_none()
        && spec.dock_audio.is_none()
        && spec.dock_photo.is_none()
        && spec.dock_fullscreen.is_none()
        && spec.sidebar_tabs.is_none()
        && spec.osd_anchor.is_none()
}

pub(super) fn seed_zone_bar(zone: LayoutZone, base: &ShellLayoutSpec) -> BarSpec {
    let mut bar = zone
        .bar(base)
        .cloned()
        .or_else(|| {
            (zone == LayoutZone::DockFullscreen)
                .then(|| base.dock_video.clone())
                .flatten()
                .map(|mut b| {
                    b.placement = BarPlacement::BottomFloating;
                    b
                })
        })
        .unwrap_or_default();
    if bar.rows.is_empty() {
        bar.rows.push(Vec::new());
    }
    bar
}

pub(super) fn export_theme_package_json(
    locale: UiLocale,
    theme: iris_api::UiThemeSpec,
    layout: ShellLayoutSpec,
) -> Result<String, String> {
    let manifest = iris_api::v2::Manifest {
        id: "community.custom-theme".into(),
        name: "Custom Iris Theme".into(),
        version: "0.1.0".into(),
        protocol: iris_api::PROTOCOL_VERSION,
        abi: iris_api::v2::ABI_VERSION,
        author: "User".into(),
        description: locale
            .pick(
                "由 Iris 导出的零代码声明式主题与布局包",
                "Zero-code declarative theme and layout package exported by Iris",
            )
            .into(),
        entry: None,
        permissions: vec![iris_api::v2::Capability::UiTheme],
        network: Default::default(),
        commands: Vec::new(),
        sources: Vec::new(),
        source_provider: None,
        theme: Some(theme),
        chrome: Some(iris_api::ChromeLayoutSpec {
            layout: Some(layout),
            ..Default::default()
        }),
        url_patterns: Vec::new(),
        sensitive_keys: Vec::new(),
    };
    let val_err = locale.pick("导出主题包校验失败", "Theme package validation failed");
    let ser_err = locale.pick("导出主题包失败", "Failed to export theme package");
    manifest.validate().map_err(|e| format!("{val_err}: {e}"))?;
    serde_json::to_string_pretty(&manifest).map_err(|e| format!("{ser_err}: {e}"))
}

/// Converts `iris_core::settings::OsdAnchor` into `iris_api::OsdAnchor`.
pub fn core_to_api_osd_anchor(anchor: iris_core::settings::OsdAnchor) -> OsdAnchor {
    match anchor {
        iris_core::settings::OsdAnchor::TopCenter => OsdAnchor::TopCenter,
        iris_core::settings::OsdAnchor::TopLeft => OsdAnchor::TopLeft,
        iris_core::settings::OsdAnchor::TopRight => OsdAnchor::TopRight,
        iris_core::settings::OsdAnchor::BottomCenter => OsdAnchor::BottomCenter,
    }
}
