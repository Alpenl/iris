//! Declarative shell layout schema shared between the host workbench, presets,
//! and theme/chrome plugins.

use serde::{Deserialize, Serialize};

/// Built-in host controls that can be freely arranged across titlebar and dock bars.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostControlId {
    // Titlebar controls
    Brand,
    Breadcrumb,
    MediaMeta,
    UpdateBadge,
    PresetSwitcher,
    AlwaysOnTop,
    SidebarToggle,
    CommandPalette,
    Settings,
    Fullscreen,

    // Playback / Video / Audio controls
    PrevMedia,
    NextMedia,
    PlayPause,
    SeekBack,
    SeekForward,
    FrameBack,
    FrameForward,
    Timeline,
    TimeReadout,
    AbLoop,
    StreamVariant,
    Screenshot,
    LoopToggle,
    AspectCycle,
    Subtitles,
    AudioTrack,
    Speed,
    MoreMenu,
    Volume,
    MuteOnly,
    MediaInfo,
    Favorite,

    // Photo controls
    PhotoCounter,
    PhotoFilmstrip,
    PhotoFlipH,
    PhotoRotateCw,
    PhotoZoomControls,
    PhotoFit,
    PhotoActualSize,
}

impl HostControlId {
    pub const ALL: &'static [HostControlId] = &[
        HostControlId::Brand,
        HostControlId::Breadcrumb,
        HostControlId::MediaMeta,
        HostControlId::UpdateBadge,
        HostControlId::PresetSwitcher,
        HostControlId::AlwaysOnTop,
        HostControlId::SidebarToggle,
        HostControlId::CommandPalette,
        HostControlId::Settings,
        HostControlId::Fullscreen,
        HostControlId::PrevMedia,
        HostControlId::NextMedia,
        HostControlId::PlayPause,
        HostControlId::SeekBack,
        HostControlId::SeekForward,
        HostControlId::FrameBack,
        HostControlId::FrameForward,
        HostControlId::Timeline,
        HostControlId::TimeReadout,
        HostControlId::AbLoop,
        HostControlId::StreamVariant,
        HostControlId::Screenshot,
        HostControlId::LoopToggle,
        HostControlId::AspectCycle,
        HostControlId::Subtitles,
        HostControlId::AudioTrack,
        HostControlId::Speed,
        HostControlId::MoreMenu,
        HostControlId::Volume,
        HostControlId::MuteOnly,
        HostControlId::MediaInfo,
        HostControlId::Favorite,
        HostControlId::PhotoCounter,
        HostControlId::PhotoFilmstrip,
        HostControlId::PhotoFlipH,
        HostControlId::PhotoRotateCw,
        HostControlId::PhotoZoomControls,
        HostControlId::PhotoFit,
        HostControlId::PhotoActualSize,
    ];
}

/// Visual rendering density/style for a single host control item.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlDisplayStyle {
    #[default]
    Default,
    IconOnly,
    Label,
    Compact,
}

/// Placement mode for a declarative shell bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarPlacement {
    #[default]
    BottomDocked,
    BottomFloating,
    TopDocked,
    TopFloating,
}

/// How the playback progress bar is attached to a dock bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineStyle {
    #[default]
    Seam,
    Embedded,
    Pill,
}

/// Viewport corner/edge anchor for transient OSD pills and toasts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OsdAnchor {
    #[default]
    TopCenter,
    TopLeft,
    TopRight,
    BottomCenter,
}

/// Customizable sidebar tab identifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarTabId {
    Files,
    Sources,
    Queue,
    Plugins,
}

impl SidebarTabId {
    pub const ALL: &'static [SidebarTabId] = &[
        SidebarTabId::Files,
        SidebarTabId::Sources,
        SidebarTabId::Queue,
        SidebarTabId::Plugins,
    ];
}

/// Declarative item inside a bar row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LayoutItem {
    Control {
        id: HostControlId,
        #[serde(default)]
        style: ControlDisplayStyle,
        /// Responsive folding priority (`0` = always kept, higher numbers fold first on narrow widths).
        #[serde(default)]
        priority: u8,
    },
    ActionButton {
        action: String,
        #[serde(default)]
        alt_action: Option<String>,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        priority: u8,
    },
    Spacer,
    Separator,
    Group {
        items: Vec<LayoutItem>,
        #[serde(default)]
        pill: bool,
    },
    PluginStatusSlot,
    PluginToolbarSlot,
}

impl LayoutItem {
    pub const fn control(id: HostControlId) -> Self {
        Self::Control {
            id,
            style: ControlDisplayStyle::Default,
            priority: 0,
        }
    }

    pub const fn control_priority(id: HostControlId, priority: u8) -> Self {
        Self::Control {
            id,
            style: ControlDisplayStyle::Default,
            priority,
        }
    }

    pub const fn control_styled(
        id: HostControlId,
        style: ControlDisplayStyle,
        priority: u8,
    ) -> Self {
        Self::Control {
            id,
            style,
            priority,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Declarative bar specification with 1–2 rows of [`LayoutItem`]s.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BarSpec {
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default)]
    pub placement: BarPlacement,
    /// Optional floating bar max width in logical pixels (valid range: `320..=2400`).
    #[serde(default)]
    pub floating_max_width: Option<f32>,
    #[serde(default)]
    pub timeline_style: TimelineStyle,
    /// Up to 2 rows (row 0 = top row, row 1 = bottom row).
    #[serde(default)]
    pub rows: Vec<Vec<LayoutItem>>,
}

impl Default for BarSpec {
    fn default() -> Self {
        Self {
            visible: true,
            placement: BarPlacement::BottomDocked,
            floating_max_width: None,
            timeline_style: TimelineStyle::Seam,
            rows: Vec::new(),
        }
    }
}

/// Complete declarative shell layout patch / definition.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShellLayoutSpec {
    pub titlebar: Option<BarSpec>,
    pub dock_video: Option<BarSpec>,
    pub dock_audio: Option<BarSpec>,
    pub dock_photo: Option<BarSpec>,
    pub dock_fullscreen: Option<BarSpec>,
    pub sidebar_tabs: Option<Vec<SidebarTabId>>,
    pub osd_anchor: Option<OsdAnchor>,
}
