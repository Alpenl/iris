//! Declarative catalog for the standalone Settings window.
//!
//! Every entry maps directly to one real [`iris_data::config::Preferences`] field
//! (26/26) or one real main-window navigation target. Default checks read
//! [`Preferences::default()`] so reset visibility never drifts from persistence.

use crate::ui::kit::builtin_themes;
use iris_data::config::{Change, Preferences};

/// Top-level categories shown in the Settings window sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(in crate::ui) enum Category {
    General,
    #[default]
    Appearance,
    Playback,
}

impl Category {
    pub(crate) const ALL: [Self; 3] = [Self::General, Self::Appearance, Self::Playback];

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::General => 0,
            Self::Appearance => 1,
            Self::Playback => 2,
        }
    }

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Appearance => "appearance",
            Self::Playback => "playback",
        }
    }

    pub(crate) const fn label(self, english: bool) -> &'static str {
        match (self, english) {
            (Self::General, false) => "常规",
            (Self::General, true) => "General",
            (Self::Appearance, false) => "外观",
            (Self::Appearance, true) => "Appearance",
            (Self::Playback, false) => "播放",
            (Self::Playback, true) => "Playback",
        }
    }
}

/// Real panels in the main player window reachable from the General page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::ui) enum MainPanel {
    Shortcuts,
    Plugins,
    Account,
    Maintenance,
    Help,
}

impl MainPanel {
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Shortcuts => "nav-shortcuts",
            Self::Plugins => "nav-plugins",
            Self::Account => "nav-account",
            Self::Maintenance => "nav-maintenance",
            Self::Help => "nav-help",
        }
    }
}

/// Every persisted setting surfaced in the Settings window (26 total).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SettingId {
    // General (1)
    Language,
    // Appearance visual block (1)
    Theme,
    // Appearance main (6)
    UiSize,
    FramelessWindow,
    DockStyle,
    TimelineVisibility,
    TimelineStyle,
    SidebarSide,
    // Appearance advanced (5)
    AlwaysOnTopMode,
    SidebarEdgeReveal,
    FullscreenHideMs,
    UiFont,
    MonoFont,
    // Playback main (9)
    EndBehavior,
    ResumePlayback,
    SeekStep,
    HoldSpeed,
    SingleWindow,
    FitWindowToVideo,
    OpenWindowSize,
    RememberWindowSize,
    ScreenshotFormat,
    // Playback advanced (4)
    SpeedStep,
    SimultaneousPlayback,
    HardwareDecoding,
    ScreenshotSubtitles,
}

impl SettingId {
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Language => "language",
            Self::Theme => "theme",
            Self::UiSize => "ui_size",
            Self::FramelessWindow => "frameless_window",
            Self::DockStyle => "dock_style",
            Self::TimelineVisibility => "timeline_visibility",
            Self::TimelineStyle => "timeline_style",
            Self::SidebarSide => "sidebar_side",
            Self::AlwaysOnTopMode => "always_on_top_mode",
            Self::SidebarEdgeReveal => "sidebar_edge_reveal",
            Self::FullscreenHideMs => "fullscreen_hide_ms",
            Self::UiFont => "ui_font",
            Self::MonoFont => "mono_font",
            Self::EndBehavior => "end_behavior",
            Self::ResumePlayback => "resume_playback",
            Self::SeekStep => "seek_step",
            Self::HoldSpeed => "hold_speed",
            Self::SingleWindow => "single_window",
            Self::FitWindowToVideo => "fit_window_to_video",
            Self::OpenWindowSize => "open_window_size",
            Self::RememberWindowSize => "remember_window_size",
            Self::ScreenshotFormat => "screenshot_format",
            Self::SpeedStep => "speed_step",
            Self::SimultaneousPlayback => "simultaneous_playback",
            Self::HardwareDecoding => "hardware_decoding",
            Self::ScreenshotSubtitles => "screenshot_subtitles",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LocalizedText {
    pub(crate) zh: &'static str,
    pub(crate) en: &'static str,
}

impl LocalizedText {
    pub(crate) const fn new(zh: &'static str, en: &'static str) -> Self {
        Self { zh, en }
    }

    pub(crate) const fn get(self, english: bool) -> &'static str {
        if english { self.en } else { self.zh }
    }
}

const SECTION_SHORTCUTS_LINKS: LocalizedText =
    LocalizedText::new("快捷入口", "Open in main window");
const SECTION_PLAYBACK: LocalizedText = LocalizedText::new("播放", "Playback");
const SECTION_WINDOW: LocalizedText = LocalizedText::new("窗口", "Window");
const SECTION_CONTROLS: LocalizedText = LocalizedText::new("控制栏", "Controls");
const SECTION_FONTS: LocalizedText = LocalizedText::new("字体", "Fonts");
const SECTION_SCREENSHOTS: LocalizedText = LocalizedText::new("截图", "Screenshots");

#[derive(Clone, Copy, Debug)]
pub(crate) struct SegmentOption {
    pub(crate) zh: &'static str,
    pub(crate) en: &'static str,
}

impl SegmentOption {
    pub(crate) const fn label(self, english: bool) -> &'static str {
        if english { self.en } else { self.zh }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ControlKind {
    Toggle,
    Segmented(&'static [SegmentOption]),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SettingSpec {
    pub(crate) id: SettingId,
    pub(crate) category: Category,
    pub(crate) advanced: bool,
    pub(crate) section: Option<LocalizedText>,
    pub(crate) title: LocalizedText,
    pub(crate) desc: Option<LocalizedText>,
    pub(crate) kind: ControlKind,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct NavSpec {
    pub(crate) panel: MainPanel,
    pub(crate) category: Category,
    pub(crate) section: LocalizedText,
    pub(crate) title: LocalizedText,
    pub(crate) desc: LocalizedText,
}

const OPT_LANG: &[SegmentOption] = &[
    SegmentOption {
        zh: "中文",
        en: "中文",
    },
    SegmentOption {
        zh: "English",
        en: "English",
    },
];

const OPT_UI_SIZE: &[SegmentOption] = &[
    SegmentOption {
        zh: "小",
        en: "Small",
    },
    SegmentOption {
        zh: "标准",
        en: "Standard",
    },
    SegmentOption {
        zh: "大",
        en: "Large",
    },
    SegmentOption {
        zh: "特大",
        en: "Extra large",
    },
];

const OPT_FRAME: &[SegmentOption] = &[
    SegmentOption {
        zh: "标准",
        en: "Standard",
    },
    SegmentOption {
        zh: "无边框",
        en: "Frameless",
    },
];

const OPT_DOCK: &[SegmentOption] = &[
    SegmentOption {
        zh: "贴底",
        en: "Docked",
    },
    SegmentOption {
        zh: "悬浮胶囊",
        en: "Floating",
    },
];

const OPT_TIMELINE_VIS: &[SegmentOption] = &[
    SegmentOption {
        zh: "悬停",
        en: "Hover",
    },
    SegmentOption {
        zh: "始终",
        en: "Always",
    },
    SegmentOption {
        zh: "隐藏",
        en: "Hidden",
    },
];

const OPT_TIMELINE_STYLE: &[SegmentOption] = &[
    SegmentOption {
        zh: "传统",
        en: "Standard",
    },
    SegmentOption {
        zh: "高能",
        en: "Energy",
    },
];

const OPT_SIDEBAR_SIDE: &[SegmentOption] = &[
    SegmentOption {
        zh: "左侧",
        en: "Left",
    },
    SegmentOption {
        zh: "右侧",
        en: "Right",
    },
];

const OPT_ON_TOP: &[SegmentOption] = &[
    SegmentOption {
        zh: "从不",
        en: "Never",
    },
    SegmentOption {
        zh: "始终",
        en: "Always",
    },
    SegmentOption {
        zh: "仅播放时",
        en: "Playing",
    },
];

const OPT_HIDE_MS: &[SegmentOption] = &[
    SegmentOption {
        zh: "1.5s",
        en: "1.5s",
    },
    SegmentOption { zh: "2s", en: "2s" },
    SegmentOption { zh: "3s", en: "3s" },
    SegmentOption { zh: "5s", en: "5s" },
];

const OPT_FONT: &[SegmentOption] = &[
    SegmentOption {
        zh: "Iris",
        en: "Iris",
    },
    SegmentOption {
        zh: "系统",
        en: "System",
    },
];

const OPT_END_BEHAVIOR: &[SegmentOption] = &[
    SegmentOption {
        zh: "暂停",
        en: "Pause",
    },
    SegmentOption {
        zh: "顺序连播",
        en: "Play next",
    },
    SegmentOption {
        zh: "列表循环",
        en: "Repeat all",
    },
    SegmentOption {
        zh: "单曲循环",
        en: "Loop",
    },
    SegmentOption {
        zh: "随机",
        en: "Shuffle",
    },
];

const OPT_SEEK_STEP: &[SegmentOption] = &[
    SegmentOption { zh: "3s", en: "3s" },
    SegmentOption { zh: "5s", en: "5s" },
    SegmentOption {
        zh: "10s",
        en: "10s",
    },
    SegmentOption {
        zh: "15s",
        en: "15s",
    },
    SegmentOption {
        zh: "30s",
        en: "30s",
    },
];

const OPT_HOLD_SPEED: &[SegmentOption] = &[
    SegmentOption {
        zh: "关",
        en: "Off",
    },
    SegmentOption {
        zh: "2×", en: "2×"
    },
    SegmentOption {
        zh: "2.5×",
        en: "2.5×",
    },
    SegmentOption {
        zh: "3×", en: "3×"
    },
];

const OPT_OPEN_SIZE: &[SegmentOption] = &[
    SegmentOption {
        zh: "默认",
        en: "Default",
    },
    SegmentOption {
        zh: "50%",
        en: "50%",
    },
    SegmentOption {
        zh: "100%",
        en: "100%",
    },
    SegmentOption {
        zh: "150%",
        en: "150%",
    },
    SegmentOption {
        zh: "200%",
        en: "200%",
    },
    SegmentOption {
        zh: "全屏",
        en: "Fullscreen",
    },
];

const OPT_SCREENSHOT_FMT: &[SegmentOption] = &[
    SegmentOption {
        zh: "PNG",
        en: "PNG",
    },
    SegmentOption {
        zh: "JPEG",
        en: "JPEG",
    },
];

const OPT_SPEED_STEP: &[SegmentOption] = &[
    SegmentOption {
        zh: "0.01",
        en: "0.01",
    },
    SegmentOption {
        zh: "0.05",
        en: "0.05",
    },
    SegmentOption {
        zh: "0.1",
        en: "0.1",
    },
    SegmentOption {
        zh: "0.25",
        en: "0.25",
    },
];

const OPT_HWDEC: &[SegmentOption] = &[
    SegmentOption {
        zh: "自动",
        en: "Auto",
    },
    SegmentOption {
        zh: "软解",
        en: "Software",
    },
];

pub(crate) const SETTINGS: &[SettingSpec] = &[
    // General
    SettingSpec {
        id: SettingId::Language,
        category: Category::General,
        advanced: false,
        section: None,
        title: LocalizedText::new("语言 / Language", "Language"),
        desc: None,
        kind: ControlKind::Segmented(OPT_LANG),
    },
    // Appearance main
    SettingSpec {
        id: SettingId::UiSize,
        category: Category::Appearance,
        advanced: false,
        section: None,
        title: LocalizedText::new("界面大小", "Interface size"),
        desc: None,
        kind: ControlKind::Segmented(OPT_UI_SIZE),
    },
    SettingSpec {
        id: SettingId::FramelessWindow,
        category: Category::Appearance,
        advanced: false,
        section: None,
        title: LocalizedText::new("窗口", "Window"),
        desc: None,
        kind: ControlKind::Segmented(OPT_FRAME),
    },
    SettingSpec {
        id: SettingId::DockStyle,
        category: Category::Appearance,
        advanced: false,
        section: None,
        title: LocalizedText::new("控制栏", "Controls bar"),
        desc: None,
        kind: ControlKind::Segmented(OPT_DOCK),
    },
    SettingSpec {
        id: SettingId::TimelineVisibility,
        category: Category::Appearance,
        advanced: false,
        section: None,
        title: LocalizedText::new("进度条显示", "Timeline display"),
        desc: None,
        kind: ControlKind::Segmented(OPT_TIMELINE_VIS),
    },
    SettingSpec {
        id: SettingId::TimelineStyle,
        category: Category::Appearance,
        advanced: false,
        section: None,
        title: LocalizedText::new("进度条样式", "Timeline style"),
        desc: Some(LocalizedText::new(
            "高能用曲线显示热度或响度",
            "Energy shows a heat or loudness curve",
        )),
        kind: ControlKind::Segmented(OPT_TIMELINE_STYLE),
    },
    SettingSpec {
        id: SettingId::SidebarSide,
        category: Category::Appearance,
        advanced: false,
        section: None,
        title: LocalizedText::new("侧栏位置", "Sidebar side"),
        desc: None,
        kind: ControlKind::Segmented(OPT_SIDEBAR_SIDE),
    },
    // Appearance advanced
    SettingSpec {
        id: SettingId::AlwaysOnTopMode,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_WINDOW),
        title: LocalizedText::new("窗口置顶", "Always on top"),
        desc: None,
        kind: ControlKind::Segmented(OPT_ON_TOP),
    },
    SettingSpec {
        id: SettingId::SidebarEdgeReveal,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_WINDOW),
        title: LocalizedText::new(
            "窗口边缘悬停展开侧栏",
            "Reveal sidebar on window edge hover",
        ),
        desc: None,
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::FullscreenHideMs,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_CONTROLS),
        title: LocalizedText::new("自动隐藏延迟", "Auto-hide delay"),
        desc: None,
        kind: ControlKind::Segmented(OPT_HIDE_MS),
    },
    SettingSpec {
        id: SettingId::UiFont,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_FONTS),
        title: LocalizedText::new("界面字体", "Interface font"),
        desc: None,
        kind: ControlKind::Segmented(OPT_FONT),
    },
    SettingSpec {
        id: SettingId::MonoFont,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_FONTS),
        title: LocalizedText::new("等宽字体", "Monospace font"),
        desc: None,
        kind: ControlKind::Segmented(OPT_FONT),
    },
    // Playback main
    SettingSpec {
        id: SettingId::EndBehavior,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("播完后", "After playback ends"),
        desc: None,
        kind: ControlKind::Segmented(OPT_END_BEHAVIOR),
    },
    SettingSpec {
        id: SettingId::ResumePlayback,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("记住播放进度", "Resume playback position"),
        desc: None,
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::SeekStep,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("方向键跳转步长", "Arrow key seek step"),
        desc: None,
        kind: ControlKind::Segmented(OPT_SEEK_STEP),
    },
    SettingSpec {
        id: SettingId::HoldSpeed,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("长按倍速", "Hold-to-boost speed"),
        desc: None,
        kind: ControlKind::Segmented(OPT_HOLD_SPEED),
    },
    SettingSpec {
        id: SettingId::SingleWindow,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_WINDOW),
        title: LocalizedText::new("单窗口模式", "Single window mode"),
        desc: Some(LocalizedText::new(
            "打开新文件时替换当前窗口",
            "Replace current window when opening new files",
        )),
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::FitWindowToVideo,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_WINDOW),
        title: LocalizedText::new("窗口贴合视频", "Fit window to video"),
        desc: None,
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::OpenWindowSize,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_WINDOW),
        title: LocalizedText::new("打开时的窗口尺寸", "Window size on open"),
        desc: None,
        kind: ControlKind::Segmented(OPT_OPEN_SIZE),
    },
    SettingSpec {
        id: SettingId::RememberWindowSize,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_WINDOW),
        title: LocalizedText::new("记住窗口尺寸", "Remember window size"),
        desc: None,
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::ScreenshotFormat,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_SCREENSHOTS),
        title: LocalizedText::new("截图格式", "Screenshot format"),
        desc: None,
        kind: ControlKind::Segmented(OPT_SCREENSHOT_FMT),
    },
    // Playback advanced
    SettingSpec {
        id: SettingId::SpeedStep,
        category: Category::Playback,
        advanced: true,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("倍速快捷键步长", "Speed shortcut step"),
        desc: None,
        kind: ControlKind::Segmented(OPT_SPEED_STEP),
    },
    SettingSpec {
        id: SettingId::SimultaneousPlayback,
        category: Category::Playback,
        advanced: true,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("允许多窗口同时播放", "Simultaneous playback across windows"),
        desc: None,
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::HardwareDecoding,
        category: Category::Playback,
        advanced: true,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("硬件解码", "Hardware decoding"),
        desc: Some(LocalizedText::new(
            "画面花屏时改用软解",
            "Use software decoding if video shows artifacts",
        )),
        kind: ControlKind::Segmented(OPT_HWDEC),
    },
    SettingSpec {
        id: SettingId::ScreenshotSubtitles,
        category: Category::Playback,
        advanced: true,
        section: Some(SECTION_SCREENSHOTS),
        title: LocalizedText::new("截图包含字幕", "Include subtitles in screenshots"),
        desc: None,
        kind: ControlKind::Toggle,
    },
];

pub(crate) const GENERAL_LINKS: &[NavSpec] = &[
    NavSpec {
        panel: MainPanel::Shortcuts,
        category: Category::General,
        section: SECTION_SHORTCUTS_LINKS,
        title: LocalizedText::new("快捷键", "Shortcuts"),
        desc: LocalizedText::new(
            "按键方案与自定义快捷键",
            "Keymap schemes and custom bindings",
        ),
    },
    NavSpec {
        panel: MainPanel::Plugins,
        category: Category::General,
        section: SECTION_SHORTCUTS_LINKS,
        title: LocalizedText::new("插件", "Plugins"),
        desc: LocalizedText::new(
            "管理已安装插件与权限",
            "Manage installed plugins and permissions",
        ),
    },
    NavSpec {
        panel: MainPanel::Account,
        category: Category::General,
        section: SECTION_SHORTCUTS_LINKS,
        title: LocalizedText::new("账号", "Account"),
        desc: LocalizedText::new(
            "连接账号与本机诊断选项",
            "Connected accounts and local diagnostics",
        ),
    },
    NavSpec {
        panel: MainPanel::Maintenance,
        category: Category::General,
        section: SECTION_SHORTCUTS_LINKS,
        title: LocalizedText::new("备份与导入恢复", "Import & Recovery"),
        desc: LocalizedText::new(
            "资料维护、导入旧版与恢复选项",
            "Profile maintenance, legacy import, and recovery",
        ),
    },
    NavSpec {
        panel: MainPanel::Help,
        category: Category::General,
        section: SECTION_SHORTCUTS_LINKS,
        title: LocalizedText::new("帮助与反馈", "Help & Feedback"),
        desc: LocalizedText::new("操作说明与离线反馈导出", "User guide and offline feedback"),
    },
];

pub(crate) fn rows_for(
    category: Category,
    advanced: bool,
) -> impl Iterator<Item = &'static SettingSpec> {
    SETTINGS
        .iter()
        .filter(move |spec| spec.category == category && spec.advanced == advanced)
}

pub(crate) fn advanced_count(category: Category) -> usize {
    SETTINGS
        .iter()
        .filter(|spec| spec.category == category && spec.advanced)
        .count()
}

pub(crate) fn selected_index(id: SettingId, prefs: &Preferences) -> usize {
    match id {
        SettingId::Language => usize::from(prefs.language == "en"),
        SettingId::UiSize => match prefs.ui_size.as_str() {
            "small" => 0,
            "large" => 2,
            "xlarge" => 3,
            _ => 1,
        },
        SettingId::FramelessWindow => usize::from(prefs.frameless_window),
        SettingId::DockStyle => usize::from(prefs.dock_style == "floating"),
        SettingId::TimelineVisibility => match prefs.timeline_visibility.as_str() {
            "hover" => 0,
            "hidden" => 2,
            _ => 1,
        },
        SettingId::TimelineStyle => usize::from(prefs.timeline_style == "energy"),
        SettingId::SidebarSide => usize::from(prefs.sidebar_side == "right"),
        SettingId::AlwaysOnTopMode => match prefs.always_on_top_mode.as_str() {
            "always" => 1,
            "while_playing" => 2,
            _ => 0,
        },
        SettingId::FullscreenHideMs => match prefs.fullscreen_hide_ms {
            0..=1749 => 0,
            1750..=2499 => 1,
            2500..=3999 => 2,
            _ => 3,
        },
        SettingId::UiFont => usize::from(prefs.ui_font == "system"),
        SettingId::MonoFont => usize::from(prefs.mono_font == "system"),
        SettingId::EndBehavior => match prefs.end_behavior.as_str() {
            "next" => 1,
            "repeat_all" => 2,
            "loop" => 3,
            "shuffle" => 4,
            _ => 0,
        },
        SettingId::SeekStep => [3.0, 5.0, 10.0, 15.0, 30.0]
            .iter()
            .position(|v| (prefs.seek_step - v).abs() < 1e-6)
            .unwrap_or(1),
        SettingId::HoldSpeed => match prefs.hold_speed {
            0 => 0,
            250 => 2,
            300 => 3,
            _ => 1,
        },
        SettingId::OpenWindowSize => match prefs.open_window_size.as_str() {
            "50%" => 1,
            "100%" => 2,
            "150%" => 3,
            "200%" => 4,
            "fullscreen" => 5,
            _ => 0,
        },
        SettingId::ScreenshotFormat => usize::from(prefs.screenshot_format == "jpeg"),
        SettingId::SpeedStep => match prefs.speed_step {
            1 => 0,
            5 => 1,
            25 => 3,
            _ => 2,
        },
        SettingId::HardwareDecoding => usize::from(!prefs.hardware_decoding),
        SettingId::Theme
        | SettingId::SidebarEdgeReveal
        | SettingId::ResumePlayback
        | SettingId::SingleWindow
        | SettingId::FitWindowToVideo
        | SettingId::RememberWindowSize
        | SettingId::SimultaneousPlayback
        | SettingId::ScreenshotSubtitles => 0,
    }
}

pub(crate) fn toggle_value(id: SettingId, prefs: &Preferences) -> bool {
    match id {
        SettingId::SidebarEdgeReveal => prefs.sidebar_edge_reveal,
        SettingId::ResumePlayback => prefs.resume_playback,
        SettingId::SingleWindow => prefs.single_window,
        SettingId::FitWindowToVideo => prefs.fit_window_to_video,
        SettingId::RememberWindowSize => prefs.remember_window_size,
        SettingId::SimultaneousPlayback => prefs.simultaneous_playback,
        SettingId::ScreenshotSubtitles => prefs.screenshot_subtitles,
        _ => false,
    }
}

pub(crate) fn change_for_segment(id: SettingId, index: usize) -> Option<Change> {
    Some(match (id, index) {
        (SettingId::Language, 0) => Change::Language("zh".into()),
        (SettingId::Language, 1) => Change::Language("en".into()),
        (SettingId::UiSize, 0) => Change::UiSize("small".into()),
        (SettingId::UiSize, 1) => Change::UiSize("standard".into()),
        (SettingId::UiSize, 2) => Change::UiSize("large".into()),
        (SettingId::UiSize, 3) => Change::UiSize("xlarge".into()),
        (SettingId::FramelessWindow, 0) => Change::FramelessWindow(false),
        (SettingId::FramelessWindow, 1) => Change::FramelessWindow(true),
        (SettingId::DockStyle, 0) => Change::DockStyle("docked".into()),
        (SettingId::DockStyle, 1) => Change::DockStyle("floating".into()),
        (SettingId::TimelineVisibility, 0) => Change::TimelineVisibility("hover".into()),
        (SettingId::TimelineVisibility, 1) => Change::TimelineVisibility("always".into()),
        (SettingId::TimelineVisibility, 2) => Change::TimelineVisibility("hidden".into()),
        (SettingId::TimelineStyle, 0) => Change::TimelineStyle("standard".into()),
        (SettingId::TimelineStyle, 1) => Change::TimelineStyle("energy".into()),
        (SettingId::SidebarSide, 0) => Change::SidebarSide("left".into()),
        (SettingId::SidebarSide, 1) => Change::SidebarSide("right".into()),
        (SettingId::AlwaysOnTopMode, 0) => Change::AlwaysOnTopMode("never".into()),
        (SettingId::AlwaysOnTopMode, 1) => Change::AlwaysOnTopMode("always".into()),
        (SettingId::AlwaysOnTopMode, 2) => Change::AlwaysOnTopMode("while_playing".into()),
        (SettingId::FullscreenHideMs, 0) => Change::FullscreenHideMs(1500),
        (SettingId::FullscreenHideMs, 1) => Change::FullscreenHideMs(2000),
        (SettingId::FullscreenHideMs, 2) => Change::FullscreenHideMs(3000),
        (SettingId::FullscreenHideMs, 3) => Change::FullscreenHideMs(5000),
        (SettingId::UiFont, 0) => Change::UiFont("iris".into()),
        (SettingId::UiFont, 1) => Change::UiFont("system".into()),
        (SettingId::MonoFont, 0) => Change::MonoFont("iris".into()),
        (SettingId::MonoFont, 1) => Change::MonoFont("system".into()),
        (SettingId::EndBehavior, 0) => Change::EndBehavior("pause".into()),
        (SettingId::EndBehavior, 1) => Change::EndBehavior("next".into()),
        (SettingId::EndBehavior, 2) => Change::EndBehavior("repeat_all".into()),
        (SettingId::EndBehavior, 3) => Change::EndBehavior("loop".into()),
        (SettingId::EndBehavior, 4) => Change::EndBehavior("shuffle".into()),
        (SettingId::SeekStep, 0) => Change::SeekStep(3.0),
        (SettingId::SeekStep, 1) => Change::SeekStep(5.0),
        (SettingId::SeekStep, 2) => Change::SeekStep(10.0),
        (SettingId::SeekStep, 3) => Change::SeekStep(15.0),
        (SettingId::SeekStep, 4) => Change::SeekStep(30.0),
        (SettingId::HoldSpeed, 0) => Change::HoldSpeed(0),
        (SettingId::HoldSpeed, 1) => Change::HoldSpeed(200),
        (SettingId::HoldSpeed, 2) => Change::HoldSpeed(250),
        (SettingId::HoldSpeed, 3) => Change::HoldSpeed(300),
        (SettingId::OpenWindowSize, 0) => Change::OpenWindowSize("default".into()),
        (SettingId::OpenWindowSize, 1) => Change::OpenWindowSize("50%".into()),
        (SettingId::OpenWindowSize, 2) => Change::OpenWindowSize("100%".into()),
        (SettingId::OpenWindowSize, 3) => Change::OpenWindowSize("150%".into()),
        (SettingId::OpenWindowSize, 4) => Change::OpenWindowSize("200%".into()),
        (SettingId::OpenWindowSize, 5) => Change::OpenWindowSize("fullscreen".into()),
        (SettingId::ScreenshotFormat, 0) => Change::ScreenshotFormat("png".into()),
        (SettingId::ScreenshotFormat, 1) => Change::ScreenshotFormat("jpeg".into()),
        (SettingId::SpeedStep, 0) => Change::SpeedStep(1),
        (SettingId::SpeedStep, 1) => Change::SpeedStep(5),
        (SettingId::SpeedStep, 2) => Change::SpeedStep(10),
        (SettingId::SpeedStep, 3) => Change::SpeedStep(25),
        (SettingId::HardwareDecoding, 0) => Change::HardwareDecoding(true),
        (SettingId::HardwareDecoding, 1) => Change::HardwareDecoding(false),
        _ => return None,
    })
}

pub(crate) fn change_for_toggle(id: SettingId, value: bool) -> Option<Change> {
    Some(match id {
        SettingId::SidebarEdgeReveal => Change::SidebarEdgeReveal(value),
        SettingId::ResumePlayback => Change::ResumePlayback(value),
        SettingId::SingleWindow => Change::SingleWindow(value),
        SettingId::FitWindowToVideo => Change::FitWindowToVideo(value),
        SettingId::RememberWindowSize => Change::RememberWindowSize(value),
        SettingId::SimultaneousPlayback => Change::SimultaneousPlayback(value),
        SettingId::ScreenshotSubtitles => Change::ScreenshotSubtitles(value),
        _ => return None,
    })
}

pub(crate) fn reset_change(id: SettingId) -> Change {
    let defaults = Preferences::default();
    match id {
        SettingId::Language => Change::Language(defaults.language),
        SettingId::Theme => Change::Theme(defaults.theme),
        SettingId::UiSize => Change::UiSize(defaults.ui_size),
        SettingId::FramelessWindow => Change::FramelessWindow(defaults.frameless_window),
        SettingId::DockStyle => Change::DockStyle(defaults.dock_style),
        SettingId::TimelineVisibility => Change::TimelineVisibility(defaults.timeline_visibility),
        SettingId::TimelineStyle => Change::TimelineStyle(defaults.timeline_style),
        SettingId::SidebarSide => Change::SidebarSide(defaults.sidebar_side),
        SettingId::AlwaysOnTopMode => Change::AlwaysOnTopMode(defaults.always_on_top_mode),
        SettingId::SidebarEdgeReveal => Change::SidebarEdgeReveal(defaults.sidebar_edge_reveal),
        SettingId::FullscreenHideMs => Change::FullscreenHideMs(defaults.fullscreen_hide_ms),
        SettingId::UiFont => Change::UiFont(defaults.ui_font),
        SettingId::MonoFont => Change::MonoFont(defaults.mono_font),
        SettingId::EndBehavior => Change::EndBehavior(defaults.end_behavior),
        SettingId::ResumePlayback => Change::ResumePlayback(defaults.resume_playback),
        SettingId::SeekStep => Change::SeekStep(defaults.seek_step),
        SettingId::HoldSpeed => Change::HoldSpeed(defaults.hold_speed),
        SettingId::SingleWindow => Change::SingleWindow(defaults.single_window),
        SettingId::FitWindowToVideo => Change::FitWindowToVideo(defaults.fit_window_to_video),
        SettingId::OpenWindowSize => Change::OpenWindowSize(defaults.open_window_size),
        SettingId::RememberWindowSize => Change::RememberWindowSize(defaults.remember_window_size),
        SettingId::ScreenshotFormat => Change::ScreenshotFormat(defaults.screenshot_format),
        SettingId::SpeedStep => Change::SpeedStep(defaults.speed_step),
        SettingId::SimultaneousPlayback => {
            Change::SimultaneousPlayback(defaults.simultaneous_playback)
        }
        SettingId::HardwareDecoding => Change::HardwareDecoding(defaults.hardware_decoding),
        SettingId::ScreenshotSubtitles => {
            Change::ScreenshotSubtitles(defaults.screenshot_subtitles)
        }
    }
}

pub(crate) fn is_default(id: SettingId, prefs: &Preferences) -> bool {
    let defaults = Preferences::default();
    match id {
        SettingId::Language => prefs.language == defaults.language,
        SettingId::Theme => prefs.theme == defaults.theme,
        SettingId::UiSize => prefs.ui_size == defaults.ui_size,
        SettingId::FramelessWindow => prefs.frameless_window == defaults.frameless_window,
        SettingId::DockStyle => prefs.dock_style == defaults.dock_style,
        SettingId::TimelineVisibility => prefs.timeline_visibility == defaults.timeline_visibility,
        SettingId::TimelineStyle => prefs.timeline_style == defaults.timeline_style,
        SettingId::SidebarSide => prefs.sidebar_side == defaults.sidebar_side,
        SettingId::AlwaysOnTopMode => prefs.always_on_top_mode == defaults.always_on_top_mode,
        SettingId::SidebarEdgeReveal => prefs.sidebar_edge_reveal == defaults.sidebar_edge_reveal,
        SettingId::FullscreenHideMs => prefs.fullscreen_hide_ms == defaults.fullscreen_hide_ms,
        SettingId::UiFont => prefs.ui_font == defaults.ui_font,
        SettingId::MonoFont => prefs.mono_font == defaults.mono_font,
        SettingId::EndBehavior => prefs.end_behavior == defaults.end_behavior,
        SettingId::ResumePlayback => prefs.resume_playback == defaults.resume_playback,
        SettingId::SeekStep => (prefs.seek_step - defaults.seek_step).abs() < 1e-6,
        SettingId::HoldSpeed => prefs.hold_speed == defaults.hold_speed,
        SettingId::SingleWindow => prefs.single_window == defaults.single_window,
        SettingId::FitWindowToVideo => prefs.fit_window_to_video == defaults.fit_window_to_video,
        SettingId::OpenWindowSize => prefs.open_window_size == defaults.open_window_size,
        SettingId::RememberWindowSize => {
            prefs.remember_window_size == defaults.remember_window_size
        }
        SettingId::ScreenshotFormat => prefs.screenshot_format == defaults.screenshot_format,
        SettingId::SpeedStep => prefs.speed_step == defaults.speed_step,
        SettingId::SimultaneousPlayback => {
            prefs.simultaneous_playback == defaults.simultaneous_playback
        }
        SettingId::HardwareDecoding => prefs.hardware_decoding == defaults.hardware_decoding,
        SettingId::ScreenshotSubtitles => {
            prefs.screenshot_subtitles == defaults.screenshot_subtitles
        }
    }
}

pub(crate) fn timeline_caption(prefs: &Preferences, english: bool) -> &'static str {
    match (prefs.timeline_visibility.as_str(), english) {
        ("hover", false) => "移动指针时显示进度条",
        ("hover", true) => "Timeline appears on pointer hover",
        ("hidden", false) => "进度条不显示，只留按钮",
        ("hidden", true) => "Timeline hidden, buttons only",
        (_, false) => "进度条一直显示",
        (_, true) => "Timeline always visible",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SearchTarget {
    Setting {
        id: SettingId,
        category: Category,
        advanced: bool,
    },
    Link {
        panel: MainPanel,
        category: Category,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SearchHit {
    pub(crate) title: &'static str,
    pub(crate) breadcrumb: String,
    pub(crate) target: SearchTarget,
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    haystack.to_lowercase().contains(needle_lower)
}

fn setting_matches(spec: &SettingSpec, needle_lower: &str) -> bool {
    if contains_ci(spec.title.zh, needle_lower) || contains_ci(spec.title.en, needle_lower) {
        return true;
    }
    if let Some(desc) = spec.desc
        && (contains_ci(desc.zh, needle_lower) || contains_ci(desc.en, needle_lower))
    {
        return true;
    }
    if let Some(section) = spec.section
        && (contains_ci(section.zh, needle_lower) || contains_ci(section.en, needle_lower))
    {
        return true;
    }
    if let ControlKind::Segmented(options) = spec.kind
        && options
            .iter()
            .any(|opt| contains_ci(opt.zh, needle_lower) || contains_ci(opt.en, needle_lower))
    {
        return true;
    }
    false
}

fn theme_matches(needle_lower: &str) -> bool {
    contains_ci("主题", needle_lower)
        || contains_ci("theme", needle_lower)
        || builtin_themes().iter().any(|info| {
            contains_ci(info.id, needle_lower)
                || contains_ci(info.zh, needle_lower)
                || contains_ci(info.en, needle_lower)
                || contains_ci(info.desc_zh, needle_lower)
                || contains_ci(info.desc_en, needle_lower)
        })
}

fn breadcrumb(category: Category, advanced: bool, english: bool) -> String {
    let base = category.label(english);
    if advanced {
        format!("{base} › {}", if english { "Advanced" } else { "高级" })
    } else {
        base.to_owned()
    }
}

/// Cross-page bilingual search across General, Appearance, Playback, Advanced,
/// main-window navigation links, and built-in theme names/descriptions.
pub(crate) fn search(query: &str, english: bool) -> Vec<SearchHit> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    if theme_matches(&needle) {
        hits.push(SearchHit {
            title: if english { "Theme" } else { "主题" },
            breadcrumb: breadcrumb(Category::Appearance, false, english),
            target: SearchTarget::Setting {
                id: SettingId::Theme,
                category: Category::Appearance,
                advanced: false,
            },
        });
    }
    for spec in SETTINGS {
        if setting_matches(spec, &needle) {
            hits.push(SearchHit {
                title: spec.title.get(english),
                breadcrumb: breadcrumb(spec.category, spec.advanced, english),
                target: SearchTarget::Setting {
                    id: spec.id,
                    category: spec.category,
                    advanced: spec.advanced,
                },
            });
        }
    }
    for link in GENERAL_LINKS {
        if contains_ci(link.title.zh, &needle)
            || contains_ci(link.title.en, &needle)
            || contains_ci(link.desc.zh, &needle)
            || contains_ci(link.desc.en, &needle)
        {
            hits.push(SearchHit {
                title: link.title.get(english),
                breadcrumb: breadcrumb(link.category, false, english),
                target: SearchTarget::Link {
                    panel: link.panel,
                    category: link.category,
                },
            });
        }
    }
    hits
}

/// Approximate 0-based scroll-item index inside the category container so a
/// search jump scrolls the target row smoothly into view.
pub(crate) fn scroll_slot_for(id: SettingId, category: Category) -> usize {
    let mut slot = usize::from(category == Category::Appearance); // top preview block
    if id == SettingId::Theme {
        return 0;
    }
    let mut last_section = None;
    for spec in rows_for(category, false) {
        if spec.section.map(|s| s.en) != last_section {
            last_section = spec.section.map(|s| s.en);
            if spec.section.is_some() {
                slot += 1;
            }
        }
        if spec.id == id {
            return slot;
        }
        slot += 1;
    }
    if advanced_count(category) > 0 {
        slot += 1; // collapsible Advanced header
    }
    last_section = None;
    for spec in rows_for(category, true) {
        if spec.section.map(|s| s.en) != last_section {
            last_section = spec.section.map(|s| s.en);
            if spec.section.is_some() {
                slot += 1;
            }
        }
        if spec.id == id {
            return slot;
        }
        slot += 1;
    }
    slot
}
