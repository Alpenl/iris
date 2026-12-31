//! Declarative catalog for all 49 persisted [`Preferences`] fields, subpage
//! navigation rows, and unified bilingual cross-page search.

use super::types::{Category, SettingsState, Subpage};
use crate::ui::kit::builtin_themes;
use iris_data::config::{Change, Preferences};

/// Every persisted setting surfaced in the Settings window (49/49).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SettingId {
    // General (2)
    Language,
    StartWindow,
    // Appearance hero (1)
    Theme,
    // Appearance main (6)
    UiSize,
    FramelessWindow,
    DockStyle,
    TimelineVisibility,
    TimelineStyle,
    SidebarSide,
    // Appearance advanced (9)
    AlwaysOnTopMode,
    MusicModeFit,
    SidebarEdgeReveal,
    FineTools,
    FullscreenHideMs,
    OsdPosition,
    FullscreenClock,
    UiFont,
    MonoFont,
    // Playback main (10)
    EndBehavior,
    ResumePlayback,
    SeekStep,
    HoldSpeed,
    SingleWindow,
    FitWindowToVideo,
    OpenWindowSize,
    RememberWindowSize,
    ScreenshotDir,
    ScreenshotFormat,
    // Playback advanced (8)
    SpeedStep,
    SimultaneousPlayback,
    HardwareDecoding,
    ScreenshotSubtitles,
    ScreenshotClipboard,
    PhotoDefaultView,
    PhotoDblclick,
    PhotoFilmstrip,
    // Tracks main (7)
    SubLang,
    SubFont,
    SubBorder,
    SubShadow,
    SubBgOpacity,
    AudioPitch,
    AudioPassthrough,
    // Tracks advanced (7)
    AssOverride,
    SecondarySubPos,
    AudioGain,
    DownmixNormalize,
    DownmixLfe,
    DownmixCenter,
    DownmixSurround,
}

impl SettingId {
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Language => "language",
            Self::StartWindow => "start_window",
            Self::Theme => "theme",
            Self::UiSize => "ui_size",
            Self::FramelessWindow => "frameless_window",
            Self::DockStyle => "dock_style",
            Self::TimelineVisibility => "timeline_visibility",
            Self::TimelineStyle => "timeline_style",
            Self::SidebarSide => "sidebar_side",
            Self::AlwaysOnTopMode => "always_on_top_mode",
            Self::MusicModeFit => "music_mode_fit",
            Self::SidebarEdgeReveal => "sidebar_edge_reveal",
            Self::FineTools => "fine_tools",
            Self::FullscreenHideMs => "fullscreen_hide_ms",
            Self::OsdPosition => "osd_position",
            Self::FullscreenClock => "fullscreen_clock",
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
            Self::ScreenshotDir => "screenshot_dir",
            Self::ScreenshotFormat => "screenshot_format",
            Self::SpeedStep => "speed_step",
            Self::SimultaneousPlayback => "simultaneous_playback",
            Self::HardwareDecoding => "hardware_decoding",
            Self::ScreenshotSubtitles => "screenshot_subtitles",
            Self::ScreenshotClipboard => "screenshot_clipboard",
            Self::PhotoDefaultView => "photo_default_view",
            Self::PhotoDblclick => "photo_dblclick",
            Self::PhotoFilmstrip => "photo_filmstrip",
            Self::SubLang => "sub_lang",
            Self::SubFont => "sub_font",
            Self::SubBorder => "sub_border",
            Self::SubShadow => "sub_shadow",
            Self::SubBgOpacity => "sub_bg_opacity",
            Self::AudioPitch => "audio_pitch",
            Self::AudioPassthrough => "audio_passthrough",
            Self::AssOverride => "ass_override",
            Self::SecondarySubPos => "secondary_sub_pos",
            Self::AudioGain => "audio_gain",
            Self::DownmixNormalize => "downmix_normalize",
            Self::DownmixLfe => "downmix_lfe",
            Self::DownmixCenter => "downmix_center",
            Self::DownmixSurround => "downmix_surround",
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

const SECTION_DATA: LocalizedText = LocalizedText::new("账号与数据", "Account & Data");
const SECTION_PLAYBACK: LocalizedText = LocalizedText::new("播放", "Playback");
const SECTION_WINDOW: LocalizedText = LocalizedText::new("窗口", "Window");
const SECTION_CONTROLS: LocalizedText = LocalizedText::new("控制栏与提示", "Controls & OSD");
const SECTION_FONTS: LocalizedText = LocalizedText::new("字体", "Fonts");
const SECTION_SCREENSHOTS: LocalizedText = LocalizedText::new("截图", "Screenshots");
const SECTION_PHOTO: LocalizedText = LocalizedText::new("照片", "Photos");
const SECTION_SUBTITLES: LocalizedText = LocalizedText::new("字幕", "Subtitles");
const SECTION_AUDIO: LocalizedText = LocalizedText::new("音频", "Audio");
const SECTION_DOWNMIX: LocalizedText = LocalizedText::new("多声道转立体声", "Downmix to stereo");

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
    Stepper {
        min: f64,
        max: f64,
        step: f64,
        unit: &'static str,
        decimals: usize,
    },
    FontWithPreset {
        placeholder_zh: &'static str,
        placeholder_en: &'static str,
    },
    FontOnly {
        placeholder_zh: &'static str,
        placeholder_en: &'static str,
    },
    FolderPicker,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SettingSpec {
    pub(crate) id: SettingId,
    pub(crate) category: Category,
    pub(crate) advanced: bool,
    pub(crate) section: Option<LocalizedText>,
    pub(crate) title: LocalizedText,
    pub(crate) desc: Option<LocalizedText>,
    pub(crate) keywords: &'static str,
    pub(crate) kind: ControlKind,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SubpageLink {
    pub(crate) subpage_kind: SubpageLinkKind,
    pub(crate) category: Category,
    pub(crate) section: Option<LocalizedText>,
    pub(crate) title: LocalizedText,
    pub(crate) desc: Option<LocalizedText>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubpageLinkKind {
    Account,
    Files,
    Backup,
    History,
    Presets,
}

impl SubpageLinkKind {
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Account => "nav-account",
            Self::Files => "nav-files",
            Self::Backup => "nav-backup",
            Self::History => "nav-history",
            Self::Presets => "nav-presets",
        }
    }

    pub(crate) fn to_subpage(self) -> Subpage {
        match self {
            Self::Account => Subpage::Account,
            Self::Files => Subpage::Files,
            Self::Backup => Subpage::Backup,
            Self::History => Subpage::History,
            Self::Presets => Subpage::Presets,
        }
    }
}

const OPT_LANG: &[SegmentOption] = &[
    SegmentOption {
        zh: "跟随系统",
        en: "System",
    },
    SegmentOption {
        zh: "中文",
        en: "中文",
    },
    SegmentOption {
        zh: "English",
        en: "English",
    },
];

const OPT_START_WINDOW: &[SegmentOption] = &[
    SegmentOption {
        zh: "继承上次状态",
        en: "Restore previous",
    },
    SegmentOption {
        zh: "默认尺寸居中",
        en: "Default centered",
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

const OPT_OSD_POS: &[SegmentOption] = &[
    SegmentOption {
        zh: "顶部居中",
        en: "Top center",
    },
    SegmentOption {
        zh: "左上",
        en: "Top left",
    },
    SegmentOption {
        zh: "右上",
        en: "Top right",
    },
    SegmentOption {
        zh: "底部居中",
        en: "Bottom center",
    },
];

const OPT_CLOCK: &[SegmentOption] = &[
    SegmentOption {
        zh: "关闭",
        en: "Off",
    },
    SegmentOption {
        zh: "HH:mm",
        en: "HH:mm",
    },
    SegmentOption {
        zh: "HH:mm:ss",
        en: "HH:mm:ss",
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
    SegmentOption {
        zh: "WebP",
        en: "WebP",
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

const OPT_PHOTO_VIEW: &[SegmentOption] = &[
    SegmentOption {
        zh: "适应窗口",
        en: "Fit window",
    },
    SegmentOption {
        zh: "原始 1:1",
        en: "Actual 1:1",
    },
];

const OPT_PHOTO_DBL: &[SegmentOption] = &[
    SegmentOption {
        zh: "切换 1:1",
        en: "Toggle 1:1",
    },
    SegmentOption {
        zh: "跟随视频",
        en: "Follow video",
    },
];

const OPT_SUB_LANG: &[SegmentOption] = &[
    SegmentOption {
        zh: "简中",
        en: "zh-Hans",
    },
    SegmentOption {
        zh: "繁中",
        en: "zh-Hant",
    },
    SegmentOption {
        zh: "英文",
        en: "English",
    },
    SegmentOption {
        zh: "自动",
        en: "Auto",
    },
];

const OPT_ASS_OVERRIDE: &[SegmentOption] = &[
    SegmentOption {
        zh: "保持原样",
        en: "Preserve",
    },
    SegmentOption {
        zh: "仅缩放",
        en: "Scale only",
    },
    SegmentOption {
        zh: "覆盖样式",
        en: "Override",
    },
    SegmentOption {
        zh: "去除特效",
        en: "Strip FX",
    },
];

const OPT_PASSTHROUGH: &[SegmentOption] = &[
    SegmentOption {
        zh: "关闭",
        en: "Off",
    },
    SegmentOption {
        zh: "AC-3 / DTS",
        en: "AC-3 / DTS",
    },
    SegmentOption {
        zh: "全部",
        en: "All",
    },
];

pub(crate) const SETTINGS: &[SettingSpec] = &[
    // General (2)
    SettingSpec {
        id: SettingId::Language,
        category: Category::General,
        advanced: false,
        section: None,
        title: LocalizedText::new("语言 / Language", "Language"),
        desc: None,
        keywords: "locale 中文 英文 system",
        kind: ControlKind::Segmented(OPT_LANG),
    },
    SettingSpec {
        id: SettingId::StartWindow,
        category: Category::General,
        advanced: false,
        section: None,
        title: LocalizedText::new("启动窗口", "Startup window"),
        desc: None,
        keywords: "launch startup restore centered",
        kind: ControlKind::Segmented(OPT_START_WINDOW),
    },
    // Appearance main (6)
    SettingSpec {
        id: SettingId::UiSize,
        category: Category::Appearance,
        advanced: false,
        section: None,
        title: LocalizedText::new("界面大小", "Interface size"),
        desc: None,
        keywords: "scale zoom density 缩放 字体大小",
        kind: ControlKind::Segmented(OPT_UI_SIZE),
    },
    SettingSpec {
        id: SettingId::FramelessWindow,
        category: Category::Appearance,
        advanced: false,
        section: None,
        title: LocalizedText::new("窗口", "Window"),
        desc: None,
        keywords: "frame chrome borderless 无边框",
        kind: ControlKind::Segmented(OPT_FRAME),
    },
    SettingSpec {
        id: SettingId::DockStyle,
        category: Category::Appearance,
        advanced: false,
        section: None,
        title: LocalizedText::new("控制栏", "Controls bar"),
        desc: None,
        keywords: "dock floating pill 悬浮 贴底",
        kind: ControlKind::Segmented(OPT_DOCK),
    },
    SettingSpec {
        id: SettingId::TimelineVisibility,
        category: Category::Appearance,
        advanced: false,
        section: None,
        title: LocalizedText::new("进度条显示", "Timeline display"),
        desc: None,
        keywords: "timeline scrub seekbar 进度条 悬停 隐藏",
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
        keywords: "curve heatmap loudness 高能 曲线 传统",
        kind: ControlKind::Segmented(OPT_TIMELINE_STYLE),
    },
    SettingSpec {
        id: SettingId::SidebarSide,
        category: Category::Appearance,
        advanced: false,
        section: None,
        title: LocalizedText::new("侧栏位置", "Sidebar side"),
        desc: None,
        keywords: "sidebar left right 侧边栏 左侧 右侧",
        kind: ControlKind::Segmented(OPT_SIDEBAR_SIDE),
    },
    // Appearance advanced (9)
    SettingSpec {
        id: SettingId::AlwaysOnTopMode,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_WINDOW),
        title: LocalizedText::new("窗口置顶", "Always on top"),
        desc: None,
        keywords: "pin topmost float 置顶",
        kind: ControlKind::Segmented(OPT_ON_TOP),
    },
    SettingSpec {
        id: SettingId::MusicModeFit,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_WINDOW),
        title: LocalizedText::new("音乐模式贴合封面", "Fit window to album cover"),
        desc: None,
        keywords: "music audio cover fit 音乐 封面",
        kind: ControlKind::Toggle,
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
        keywords: "edge hover reveal sidebar 悬停 侧栏",
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::FineTools,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_CONTROLS),
        title: LocalizedText::new("控制栏精修工具", "Dock precision tools"),
        desc: Some(LocalizedText::new(
            "显示逐帧和 A-B 循环按钮",
            "Show frame-step and A-B loop buttons in dock",
        )),
        keywords: "frame step ab loop precision 逐帧 循环",
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::FullscreenHideMs,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_CONTROLS),
        title: LocalizedText::new("自动隐藏延迟", "Auto-hide delay"),
        desc: None,
        keywords: "hide timeout idle fullscreen 全屏 隐藏",
        kind: ControlKind::Segmented(OPT_HIDE_MS),
    },
    SettingSpec {
        id: SettingId::OsdPosition,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_CONTROLS),
        title: LocalizedText::new("OSD 提示位置", "OSD notice position"),
        desc: None,
        keywords: "osd toast anchor 提示 位置",
        kind: ControlKind::Segmented(OPT_OSD_POS),
    },
    SettingSpec {
        id: SettingId::FullscreenClock,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_CONTROLS),
        title: LocalizedText::new("全屏时钟", "Fullscreen clock"),
        desc: None,
        keywords: "clock time fullscreen 时钟 时间",
        kind: ControlKind::Segmented(OPT_CLOCK),
    },
    SettingSpec {
        id: SettingId::UiFont,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_FONTS),
        title: LocalizedText::new("界面字体", "Interface font"),
        desc: None,
        keywords: "font typeface ui 字体",
        kind: ControlKind::FontWithPreset {
            placeholder_zh: "默认：Space Grotesk",
            placeholder_en: "Default: Space Grotesk",
        },
    },
    SettingSpec {
        id: SettingId::MonoFont,
        category: Category::Appearance,
        advanced: true,
        section: Some(SECTION_FONTS),
        title: LocalizedText::new("等宽字体", "Monospace font"),
        desc: None,
        keywords: "mono monospace font 等宽 字体",
        kind: ControlKind::FontWithPreset {
            placeholder_zh: "默认：IBM Plex Mono",
            placeholder_en: "Default: IBM Plex Mono",
        },
    },
    // Playback main (10)
    SettingSpec {
        id: SettingId::EndBehavior,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("播完后", "After playback ends"),
        desc: None,
        keywords: "eof loop repeat shuffle next 播完 循环 随机",
        kind: ControlKind::Segmented(OPT_END_BEHAVIOR),
    },
    SettingSpec {
        id: SettingId::ResumePlayback,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("记住播放进度", "Resume playback position"),
        desc: None,
        keywords: "resume progress history 进度 续播",
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::SeekStep,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("方向键跳转步长", "Arrow key seek step"),
        desc: None,
        keywords: "seek skip arrow seconds 跳转 快进 快退 步长",
        kind: ControlKind::Segmented(OPT_SEEK_STEP),
    },
    SettingSpec {
        id: SettingId::HoldSpeed,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("长按倍速", "Hold-to-boost speed"),
        desc: None,
        keywords: "hold boost speed 长按 倍速",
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
        keywords: "single replace window 单窗口",
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::FitWindowToVideo,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_WINDOW),
        title: LocalizedText::new("窗口贴合视频", "Fit window to video"),
        desc: None,
        keywords: "aspect fit resize window 贴合 视频",
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::OpenWindowSize,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_WINDOW),
        title: LocalizedText::new("打开时的窗口尺寸", "Window size on open"),
        desc: None,
        keywords: "open size scale 50% 100% 150% 200% fullscreen 窗口尺寸",
        kind: ControlKind::Segmented(OPT_OPEN_SIZE),
    },
    SettingSpec {
        id: SettingId::RememberWindowSize,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_WINDOW),
        title: LocalizedText::new("记住窗口尺寸", "Remember window size"),
        desc: None,
        keywords: "remember window size geometry 记住尺寸",
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::ScreenshotDir,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_SCREENSHOTS),
        title: LocalizedText::new("截图保存目录", "Screenshot folder"),
        desc: None,
        keywords: "screenshot folder directory save 截图 目录",
        kind: ControlKind::FolderPicker,
    },
    SettingSpec {
        id: SettingId::ScreenshotFormat,
        category: Category::Playback,
        advanced: false,
        section: Some(SECTION_SCREENSHOTS),
        title: LocalizedText::new("截图格式", "Screenshot format"),
        desc: None,
        keywords: "png jpeg webp screenshot 截图 格式",
        kind: ControlKind::Segmented(OPT_SCREENSHOT_FMT),
    },
    // Playback advanced (8)
    SettingSpec {
        id: SettingId::SpeedStep,
        category: Category::Playback,
        advanced: true,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("倍速快捷键步长", "Speed shortcut step"),
        desc: None,
        keywords: "speed step rate 倍速 步长",
        kind: ControlKind::Segmented(OPT_SPEED_STEP),
    },
    SettingSpec {
        id: SettingId::SimultaneousPlayback,
        category: Category::Playback,
        advanced: true,
        section: Some(SECTION_PLAYBACK),
        title: LocalizedText::new("允许多窗口同时播放", "Simultaneous playback across windows"),
        desc: None,
        keywords: "multi window parallel simultaneous 多窗口 同时",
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
        keywords: "hwdec 硬解 软解 decoder",
        kind: ControlKind::Segmented(OPT_HWDEC),
    },
    SettingSpec {
        id: SettingId::ScreenshotSubtitles,
        category: Category::Playback,
        advanced: true,
        section: Some(SECTION_SCREENSHOTS),
        title: LocalizedText::new("截图包含字幕", "Include subtitles in screenshots"),
        desc: None,
        keywords: "screenshot subtitle caption 截图 字幕",
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::ScreenshotClipboard,
        category: Category::Playback,
        advanced: true,
        section: Some(SECTION_SCREENSHOTS),
        title: LocalizedText::new("截图同时复制到剪贴板", "Copy screenshots to clipboard"),
        desc: None,
        keywords: "screenshot clipboard copy 剪贴板 复制",
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::PhotoDefaultView,
        category: Category::Playback,
        advanced: true,
        section: Some(SECTION_PHOTO),
        title: LocalizedText::new("默认视图", "Default photo view"),
        desc: None,
        keywords: "photo fit 1:1 照片 视图",
        kind: ControlKind::Segmented(OPT_PHOTO_VIEW),
    },
    SettingSpec {
        id: SettingId::PhotoDblclick,
        category: Category::Playback,
        advanced: true,
        section: Some(SECTION_PHOTO),
        title: LocalizedText::new("双击照片", "Double-click photo"),
        desc: None,
        keywords: "photo double click 双击 照片",
        kind: ControlKind::Segmented(OPT_PHOTO_DBL),
    },
    SettingSpec {
        id: SettingId::PhotoFilmstrip,
        category: Category::Playback,
        advanced: true,
        section: Some(SECTION_PHOTO),
        title: LocalizedText::new("底部缩略图条", "Bottom thumbnail filmstrip"),
        desc: None,
        keywords: "photo filmstrip thumbnails 缩略图 照片",
        kind: ControlKind::Toggle,
    },
    // Tracks main (7)
    SettingSpec {
        id: SettingId::SubLang,
        category: Category::Tracks,
        advanced: false,
        section: Some(SECTION_SUBTITLES),
        title: LocalizedText::new("字幕优先语言", "Preferred subtitle language"),
        desc: None,
        keywords: "subtitle slang language 字幕 语言",
        kind: ControlKind::Segmented(OPT_SUB_LANG),
    },
    SettingSpec {
        id: SettingId::SubFont,
        category: Category::Tracks,
        advanced: false,
        section: Some(SECTION_SUBTITLES),
        title: LocalizedText::new("字幕字体", "Subtitle font"),
        desc: None,
        keywords: "subtitle font 字幕 字体",
        kind: ControlKind::FontOnly {
            placeholder_zh: "默认：sans-serif",
            placeholder_en: "Default: sans-serif",
        },
    },
    SettingSpec {
        id: SettingId::SubBorder,
        category: Category::Tracks,
        advanced: false,
        section: Some(SECTION_SUBTITLES),
        title: LocalizedText::new("描边粗细", "Outline width"),
        desc: None,
        keywords: "subtitle border outline 字幕 描边",
        kind: ControlKind::Stepper {
            min: 0.0,
            max: 10.0,
            step: 0.5,
            unit: "",
            decimals: 1,
        },
    },
    SettingSpec {
        id: SettingId::SubShadow,
        category: Category::Tracks,
        advanced: false,
        section: Some(SECTION_SUBTITLES),
        title: LocalizedText::new("阴影偏移", "Shadow offset"),
        desc: None,
        keywords: "subtitle shadow 字幕 阴影",
        kind: ControlKind::Stepper {
            min: 0.0,
            max: 10.0,
            step: 0.5,
            unit: "",
            decimals: 1,
        },
    },
    SettingSpec {
        id: SettingId::SubBgOpacity,
        category: Category::Tracks,
        advanced: false,
        section: Some(SECTION_SUBTITLES),
        title: LocalizedText::new("背景不透明度", "Background opacity"),
        desc: None,
        keywords: "subtitle background opacity 字幕 背景",
        kind: ControlKind::Stepper {
            min: 0.0,
            max: 100.0,
            step: 10.0,
            unit: "%",
            decimals: 0,
        },
    },
    SettingSpec {
        id: SettingId::AudioPitch,
        category: Category::Tracks,
        advanced: false,
        section: Some(SECTION_AUDIO),
        title: LocalizedText::new("变速时保持音调", "Preserve pitch when changing speed"),
        desc: None,
        keywords: "audio pitch speed 音调 变速",
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::AudioPassthrough,
        category: Category::Tracks,
        advanced: false,
        section: Some(SECTION_AUDIO),
        title: LocalizedText::new("杜比 / DTS 透传", "Dolby / DTS passthrough"),
        desc: Some(LocalizedText::new(
            "接功放或回音壁时开启",
            "Enable when connected to an AV receiver or soundbar",
        )),
        keywords: "audio passthrough spdif dolby dts ac3 透传 杜比",
        kind: ControlKind::Segmented(OPT_PASSTHROUGH),
    },
    // Tracks advanced (7)
    SettingSpec {
        id: SettingId::AssOverride,
        category: Category::Tracks,
        advanced: true,
        section: Some(SECTION_SUBTITLES),
        title: LocalizedText::new("ASS 样式覆盖", "ASS style override"),
        desc: Some(LocalizedText::new(
            "上面的字体和描边是否盖过 ASS 自带样式",
            "Whether font and outline settings override embedded ASS styles",
        )),
        keywords: "subtitle ass ssa override 字幕 覆盖",
        kind: ControlKind::Segmented(OPT_ASS_OVERRIDE),
    },
    SettingSpec {
        id: SettingId::SecondarySubPos,
        category: Category::Tracks,
        advanced: true,
        section: Some(SECTION_SUBTITLES),
        title: LocalizedText::new("副字幕位置", "Secondary subtitle position"),
        desc: Some(LocalizedText::new(
            "副字幕独立显示时的垂直位置（0 为默认顶部）",
            "Vertical position for secondary subtitle (0 uses default)",
        )),
        keywords: "secondary subtitle pos 副字幕 位置 第二字幕",
        kind: ControlKind::Stepper {
            min: 0.0,
            max: 150.0,
            step: 5.0,
            unit: "%",
            decimals: 0,
        },
    },
    SettingSpec {
        id: SettingId::AudioGain,
        category: Category::Tracks,
        advanced: true,
        section: Some(SECTION_AUDIO),
        title: LocalizedText::new("音频增益", "Audio gain"),
        desc: None,
        keywords: "audio gain volume db 增益 音量",
        kind: ControlKind::Stepper {
            min: -12.0,
            max: 12.0,
            step: 0.5,
            unit: " dB",
            decimals: 1,
        },
    },
    SettingSpec {
        id: SettingId::DownmixNormalize,
        category: Category::Tracks,
        advanced: true,
        section: Some(SECTION_DOWNMIX),
        title: LocalizedText::new("平衡混音音量", "Normalize downmix level"),
        desc: None,
        keywords: "downmix normalize stereo 混音 平衡",
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::DownmixLfe,
        category: Category::Tracks,
        advanced: true,
        section: Some(SECTION_DOWNMIX),
        title: LocalizedText::new("混入低音炮声道", "Include LFE channel"),
        desc: None,
        keywords: "downmix lfe bass subwoofer 低音炮",
        kind: ControlKind::Toggle,
    },
    SettingSpec {
        id: SettingId::DownmixCenter,
        category: Category::Tracks,
        advanced: true,
        section: Some(SECTION_DOWNMIX),
        title: LocalizedText::new("中央声道（对白）", "Center channel (dialogue)"),
        desc: None,
        keywords: "downmix center dialogue 中央 对白",
        kind: ControlKind::Stepper {
            min: -12.0,
            max: 12.0,
            step: 0.5,
            unit: " dB",
            decimals: 1,
        },
    },
    SettingSpec {
        id: SettingId::DownmixSurround,
        category: Category::Tracks,
        advanced: true,
        section: Some(SECTION_DOWNMIX),
        title: LocalizedText::new("环绕声道", "Surround channels"),
        desc: None,
        keywords: "downmix surround 环绕",
        kind: ControlKind::Stepper {
            min: -12.0,
            max: 12.0,
            step: 0.5,
            unit: " dB",
            decimals: 1,
        },
    },
];

pub(crate) const GENERAL_SUBPAGE_LINKS: &[SubpageLink] = &[
    SubpageLink {
        subpage_kind: SubpageLinkKind::Account,
        category: Category::General,
        section: Some(SECTION_DATA),
        title: LocalizedText::new("账号与本机诊断", "Account & Local Diagnostics"),
        desc: Some(LocalizedText::new(
            "离线运行状态与本机错误记录",
            "Offline status and local window diagnostics",
        )),
    },
    SubpageLink {
        subpage_kind: SubpageLinkKind::Files,
        category: Category::General,
        section: Some(SECTION_DATA),
        title: LocalizedText::new("文件关联与缩略图", "File Associations & Thumbnails"),
        desc: Some(LocalizedText::new(
            "设置系统默认打开方式与说明",
            "System default player guidance",
        )),
    },
    SubpageLink {
        subpage_kind: SubpageLinkKind::Backup,
        category: Category::General,
        section: Some(SECTION_DATA),
        title: LocalizedText::new("备份与还原", "Backup & Restore"),
        desc: Some(LocalizedText::new(
            "导出或还原已校验的资料备份",
            "Export or restore verified profile archives",
        )),
    },
    SubpageLink {
        subpage_kind: SubpageLinkKind::History,
        category: Category::General,
        section: Some(SECTION_DATA),
        title: LocalizedText::new("历史与数据", "History & Data"),
        desc: Some(LocalizedText::new(
            "清除最近打开、播放进度或打开数据文件夹",
            "Clear recent files, playback positions, or reveal data folder",
        )),
    },
];

pub(crate) const APPEARANCE_PRESETS_LINK: SubpageLink = SubpageLink {
    subpage_kind: SubpageLinkKind::Presets,
    category: Category::Appearance,
    section: None,
    title: LocalizedText::new("工作区预设", "Workspace Presets"),
    desc: Some(LocalizedText::new(
        "一次切换整套布局和播放设置",
        "Switch complete layout and playback presets",
    )),
};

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
        SettingId::Language => match prefs.language.as_str() {
            "system" => 0,
            "en" => 2,
            _ => 1,
        },
        SettingId::StartWindow => usize::from(prefs.start_window == "default"),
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
        SettingId::OsdPosition => match prefs.osd_position.as_str() {
            "top_left" => 1,
            "top_right" => 2,
            "bottom_center" => 3,
            _ => 0,
        },
        SettingId::FullscreenClock => match prefs.fullscreen_clock.as_str() {
            "hm" => 1,
            "hms" => 2,
            _ => 0,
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
        SettingId::ScreenshotFormat => match prefs.screenshot_format.as_str() {
            "jpeg" => 1,
            "webp" => 2,
            _ => 0,
        },
        SettingId::SpeedStep => match prefs.speed_step {
            1 => 0,
            5 => 1,
            25 => 3,
            _ => 2,
        },
        SettingId::HardwareDecoding => usize::from(!prefs.hardware_decoding),
        SettingId::PhotoDefaultView => usize::from(prefs.photo_default_view == "actual"),
        SettingId::PhotoDblclick => usize::from(prefs.photo_dblclick == "follow"),
        SettingId::SubLang => match prefs.sub_lang.as_str() {
            "zh-Hans" => 0,
            "zh-Hant" => 1,
            "en" => 2,
            _ => 3,
        },
        SettingId::AssOverride => match prefs.ass_override.as_str() {
            "no" => 0,
            "force" => 2,
            "strip" => 3,
            _ => 1,
        },
        SettingId::AudioPassthrough => match prefs.audio_passthrough.as_str() {
            "ac3_dts" => 1,
            "all" => 2,
            _ => 0,
        },
        _ => 0,
    }
}

pub(crate) fn toggle_value(id: SettingId, prefs: &Preferences) -> bool {
    match id {
        SettingId::MusicModeFit => prefs.music_mode_fit,
        SettingId::SidebarEdgeReveal => prefs.sidebar_edge_reveal,
        SettingId::FineTools => prefs.fine_tools,
        SettingId::ResumePlayback => prefs.resume_playback,
        SettingId::SingleWindow => prefs.single_window,
        SettingId::FitWindowToVideo => prefs.fit_window_to_video,
        SettingId::RememberWindowSize => prefs.remember_window_size,
        SettingId::SimultaneousPlayback => prefs.simultaneous_playback,
        SettingId::ScreenshotSubtitles => prefs.screenshot_subtitles,
        SettingId::ScreenshotClipboard => prefs.screenshot_clipboard,
        SettingId::PhotoFilmstrip => prefs.photo_filmstrip,
        SettingId::AudioPitch => prefs.audio_pitch,
        SettingId::DownmixNormalize => prefs.downmix_normalize,
        SettingId::DownmixLfe => prefs.downmix_lfe,
        _ => false,
    }
}

pub(crate) fn stepper_value(id: SettingId, prefs: &Preferences) -> f64 {
    match id {
        SettingId::SubBorder => prefs.sub_border,
        SettingId::SubShadow => prefs.sub_shadow,
        SettingId::SubBgOpacity => f64::from(prefs.sub_bg_opacity),
        SettingId::SecondarySubPos => f64::from(prefs.secondary_sub_pos),
        SettingId::AudioGain => prefs.audio_gain,
        SettingId::DownmixCenter => prefs.downmix_center,
        SettingId::DownmixSurround => prefs.downmix_surround,
        _ => 0.0,
    }
}

pub(crate) fn change_for_segment(id: SettingId, index: usize) -> Option<Change> {
    Some(match (id, index) {
        (SettingId::Language, 0) => Change::Language("system".into()),
        (SettingId::Language, 1) => Change::Language("zh".into()),
        (SettingId::Language, 2) => Change::Language("en".into()),
        (SettingId::StartWindow, 0) => Change::StartWindow("inherit".into()),
        (SettingId::StartWindow, 1) => Change::StartWindow("default".into()),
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
        (SettingId::OsdPosition, 0) => Change::OsdPosition("top_center".into()),
        (SettingId::OsdPosition, 1) => Change::OsdPosition("top_left".into()),
        (SettingId::OsdPosition, 2) => Change::OsdPosition("top_right".into()),
        (SettingId::OsdPosition, 3) => Change::OsdPosition("bottom_center".into()),
        (SettingId::FullscreenClock, 0) => Change::FullscreenClock("off".into()),
        (SettingId::FullscreenClock, 1) => Change::FullscreenClock("hm".into()),
        (SettingId::FullscreenClock, 2) => Change::FullscreenClock("hms".into()),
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
        (SettingId::ScreenshotFormat, 2) => Change::ScreenshotFormat("webp".into()),
        (SettingId::SpeedStep, 0) => Change::SpeedStep(1),
        (SettingId::SpeedStep, 1) => Change::SpeedStep(5),
        (SettingId::SpeedStep, 2) => Change::SpeedStep(10),
        (SettingId::SpeedStep, 3) => Change::SpeedStep(25),
        (SettingId::HardwareDecoding, 0) => Change::HardwareDecoding(true),
        (SettingId::HardwareDecoding, 1) => Change::HardwareDecoding(false),
        (SettingId::PhotoDefaultView, 0) => Change::PhotoDefaultView("fit".into()),
        (SettingId::PhotoDefaultView, 1) => Change::PhotoDefaultView("actual".into()),
        (SettingId::PhotoDblclick, 0) => Change::PhotoDblclick("actual".into()),
        (SettingId::PhotoDblclick, 1) => Change::PhotoDblclick("follow".into()),
        (SettingId::SubLang, 0) => Change::SubLang("zh-Hans".into()),
        (SettingId::SubLang, 1) => Change::SubLang("zh-Hant".into()),
        (SettingId::SubLang, 2) => Change::SubLang("en".into()),
        (SettingId::SubLang, 3) => Change::SubLang("auto".into()),
        (SettingId::AssOverride, 0) => Change::AssOverride("no".into()),
        (SettingId::AssOverride, 1) => Change::AssOverride("scale".into()),
        (SettingId::AssOverride, 2) => Change::AssOverride("force".into()),
        (SettingId::AssOverride, 3) => Change::AssOverride("strip".into()),
        (SettingId::AudioPassthrough, 0) => Change::AudioPassthrough("off".into()),
        (SettingId::AudioPassthrough, 1) => Change::AudioPassthrough("ac3_dts".into()),
        (SettingId::AudioPassthrough, 2) => Change::AudioPassthrough("all".into()),
        _ => return None,
    })
}

pub(crate) fn change_for_toggle(id: SettingId, value: bool) -> Option<Change> {
    Some(match id {
        SettingId::MusicModeFit => Change::MusicModeFit(value),
        SettingId::SidebarEdgeReveal => Change::SidebarEdgeReveal(value),
        SettingId::FineTools => Change::FineTools(value),
        SettingId::ResumePlayback => Change::ResumePlayback(value),
        SettingId::SingleWindow => Change::SingleWindow(value),
        SettingId::FitWindowToVideo => Change::FitWindowToVideo(value),
        SettingId::RememberWindowSize => Change::RememberWindowSize(value),
        SettingId::SimultaneousPlayback => Change::SimultaneousPlayback(value),
        SettingId::ScreenshotSubtitles => Change::ScreenshotSubtitles(value),
        SettingId::ScreenshotClipboard => Change::ScreenshotClipboard(value),
        SettingId::PhotoFilmstrip => Change::PhotoFilmstrip(value),
        SettingId::AudioPitch => Change::AudioPitch(value),
        SettingId::DownmixNormalize => Change::DownmixNormalize(value),
        SettingId::DownmixLfe => Change::DownmixLfe(value),
        _ => return None,
    })
}

pub(crate) fn change_for_stepper(id: SettingId, value: f64) -> Option<Change> {
    let round_half = (value * 2.0).round() / 2.0;
    Some(match id {
        SettingId::SubBorder => Change::SubBorder(round_half.clamp(0.0, 10.0)),
        SettingId::SubShadow => Change::SubShadow(round_half.clamp(0.0, 10.0)),
        SettingId::SubBgOpacity => Change::SubBgOpacity(value.round().clamp(0.0, 100.0) as u16),
        SettingId::SecondarySubPos => {
            Change::SecondarySubPos(value.round().clamp(0.0, 150.0) as u16)
        }
        SettingId::AudioGain => Change::AudioGain(round_half.clamp(-12.0, 12.0)),
        SettingId::DownmixCenter => Change::DownmixCenter(round_half.clamp(-12.0, 12.0)),
        SettingId::DownmixSurround => Change::DownmixSurround(round_half.clamp(-12.0, 12.0)),
        _ => return None,
    })
}

pub(crate) fn reset_change(id: SettingId) -> Change {
    let d = Preferences::default();
    match id {
        SettingId::Language => Change::Language(d.language),
        SettingId::StartWindow => Change::StartWindow(d.start_window),
        SettingId::Theme => Change::Theme(d.theme),
        SettingId::UiSize => Change::UiSize(d.ui_size),
        SettingId::FramelessWindow => Change::FramelessWindow(d.frameless_window),
        SettingId::DockStyle => Change::DockStyle(d.dock_style),
        SettingId::TimelineVisibility => Change::TimelineVisibility(d.timeline_visibility),
        SettingId::TimelineStyle => Change::TimelineStyle(d.timeline_style),
        SettingId::SidebarSide => Change::SidebarSide(d.sidebar_side),
        SettingId::AlwaysOnTopMode => Change::AlwaysOnTopMode(d.always_on_top_mode),
        SettingId::MusicModeFit => Change::MusicModeFit(d.music_mode_fit),
        SettingId::SidebarEdgeReveal => Change::SidebarEdgeReveal(d.sidebar_edge_reveal),
        SettingId::FineTools => Change::FineTools(d.fine_tools),
        SettingId::FullscreenHideMs => Change::FullscreenHideMs(d.fullscreen_hide_ms),
        SettingId::OsdPosition => Change::OsdPosition(d.osd_position),
        SettingId::FullscreenClock => Change::FullscreenClock(d.fullscreen_clock),
        SettingId::UiFont => Change::UiFont(d.ui_font),
        SettingId::MonoFont => Change::MonoFont(d.mono_font),
        SettingId::EndBehavior => Change::EndBehavior(d.end_behavior),
        SettingId::ResumePlayback => Change::ResumePlayback(d.resume_playback),
        SettingId::SeekStep => Change::SeekStep(d.seek_step),
        SettingId::HoldSpeed => Change::HoldSpeed(d.hold_speed),
        SettingId::SingleWindow => Change::SingleWindow(d.single_window),
        SettingId::FitWindowToVideo => Change::FitWindowToVideo(d.fit_window_to_video),
        SettingId::OpenWindowSize => Change::OpenWindowSize(d.open_window_size),
        SettingId::RememberWindowSize => Change::RememberWindowSize(d.remember_window_size),
        SettingId::ScreenshotDir => Change::ScreenshotDir(d.screenshot_dir),
        SettingId::ScreenshotFormat => Change::ScreenshotFormat(d.screenshot_format),
        SettingId::SpeedStep => Change::SpeedStep(d.speed_step),
        SettingId::SimultaneousPlayback => Change::SimultaneousPlayback(d.simultaneous_playback),
        SettingId::HardwareDecoding => Change::HardwareDecoding(d.hardware_decoding),
        SettingId::ScreenshotSubtitles => Change::ScreenshotSubtitles(d.screenshot_subtitles),
        SettingId::ScreenshotClipboard => Change::ScreenshotClipboard(d.screenshot_clipboard),
        SettingId::PhotoDefaultView => Change::PhotoDefaultView(d.photo_default_view),
        SettingId::PhotoDblclick => Change::PhotoDblclick(d.photo_dblclick),
        SettingId::PhotoFilmstrip => Change::PhotoFilmstrip(d.photo_filmstrip),
        SettingId::SubLang => Change::SubLang(d.sub_lang),
        SettingId::SubFont => Change::SubFont(d.sub_font),
        SettingId::SubBorder => Change::SubBorder(d.sub_border),
        SettingId::SubShadow => Change::SubShadow(d.sub_shadow),
        SettingId::SubBgOpacity => Change::SubBgOpacity(d.sub_bg_opacity),
        SettingId::AudioPitch => Change::AudioPitch(d.audio_pitch),
        SettingId::AudioPassthrough => Change::AudioPassthrough(d.audio_passthrough),
        SettingId::AssOverride => Change::AssOverride(d.ass_override),
        SettingId::SecondarySubPos => Change::SecondarySubPos(d.secondary_sub_pos),
        SettingId::AudioGain => Change::AudioGain(d.audio_gain),
        SettingId::DownmixNormalize => Change::DownmixNormalize(d.downmix_normalize),
        SettingId::DownmixLfe => Change::DownmixLfe(d.downmix_lfe),
        SettingId::DownmixCenter => Change::DownmixCenter(d.downmix_center),
        SettingId::DownmixSurround => Change::DownmixSurround(d.downmix_surround),
    }
}

pub(crate) fn is_default(id: SettingId, prefs: &Preferences) -> bool {
    let d = Preferences::default();
    match id {
        SettingId::Language => prefs.language == d.language,
        SettingId::StartWindow => prefs.start_window == d.start_window,
        SettingId::Theme => prefs.theme == d.theme,
        SettingId::UiSize => prefs.ui_size == d.ui_size,
        SettingId::FramelessWindow => prefs.frameless_window == d.frameless_window,
        SettingId::DockStyle => prefs.dock_style == d.dock_style,
        SettingId::TimelineVisibility => prefs.timeline_visibility == d.timeline_visibility,
        SettingId::TimelineStyle => prefs.timeline_style == d.timeline_style,
        SettingId::SidebarSide => prefs.sidebar_side == d.sidebar_side,
        SettingId::AlwaysOnTopMode => prefs.always_on_top_mode == d.always_on_top_mode,
        SettingId::MusicModeFit => prefs.music_mode_fit == d.music_mode_fit,
        SettingId::SidebarEdgeReveal => prefs.sidebar_edge_reveal == d.sidebar_edge_reveal,
        SettingId::FineTools => prefs.fine_tools == d.fine_tools,
        SettingId::FullscreenHideMs => prefs.fullscreen_hide_ms == d.fullscreen_hide_ms,
        SettingId::OsdPosition => prefs.osd_position == d.osd_position,
        SettingId::FullscreenClock => prefs.fullscreen_clock == d.fullscreen_clock,
        SettingId::UiFont => prefs.ui_font == d.ui_font,
        SettingId::MonoFont => prefs.mono_font == d.mono_font,
        SettingId::EndBehavior => prefs.end_behavior == d.end_behavior,
        SettingId::ResumePlayback => prefs.resume_playback == d.resume_playback,
        SettingId::SeekStep => (prefs.seek_step - d.seek_step).abs() < 1e-6,
        SettingId::HoldSpeed => prefs.hold_speed == d.hold_speed,
        SettingId::SingleWindow => prefs.single_window == d.single_window,
        SettingId::FitWindowToVideo => prefs.fit_window_to_video == d.fit_window_to_video,
        SettingId::OpenWindowSize => prefs.open_window_size == d.open_window_size,
        SettingId::RememberWindowSize => prefs.remember_window_size == d.remember_window_size,
        SettingId::ScreenshotDir => prefs.screenshot_dir == d.screenshot_dir,
        SettingId::ScreenshotFormat => prefs.screenshot_format == d.screenshot_format,
        SettingId::SpeedStep => prefs.speed_step == d.speed_step,
        SettingId::SimultaneousPlayback => prefs.simultaneous_playback == d.simultaneous_playback,
        SettingId::HardwareDecoding => prefs.hardware_decoding == d.hardware_decoding,
        SettingId::ScreenshotSubtitles => prefs.screenshot_subtitles == d.screenshot_subtitles,
        SettingId::ScreenshotClipboard => prefs.screenshot_clipboard == d.screenshot_clipboard,
        SettingId::PhotoDefaultView => prefs.photo_default_view == d.photo_default_view,
        SettingId::PhotoDblclick => prefs.photo_dblclick == d.photo_dblclick,
        SettingId::PhotoFilmstrip => prefs.photo_filmstrip == d.photo_filmstrip,
        SettingId::SubLang => prefs.sub_lang == d.sub_lang,
        SettingId::SubFont => prefs.sub_font == d.sub_font,
        SettingId::SubBorder => (prefs.sub_border - d.sub_border).abs() < 1e-6,
        SettingId::SubShadow => (prefs.sub_shadow - d.sub_shadow).abs() < 1e-6,
        SettingId::SubBgOpacity => prefs.sub_bg_opacity == d.sub_bg_opacity,
        SettingId::AudioPitch => prefs.audio_pitch == d.audio_pitch,
        SettingId::AudioPassthrough => prefs.audio_passthrough == d.audio_passthrough,
        SettingId::AssOverride => prefs.ass_override == d.ass_override,
        SettingId::SecondarySubPos => prefs.secondary_sub_pos == d.secondary_sub_pos,
        SettingId::AudioGain => (prefs.audio_gain - d.audio_gain).abs() < 1e-6,
        SettingId::DownmixNormalize => prefs.downmix_normalize == d.downmix_normalize,
        SettingId::DownmixLfe => prefs.downmix_lfe == d.downmix_lfe,
        SettingId::DownmixCenter => (prefs.downmix_center - d.downmix_center).abs() < 1e-6,
        SettingId::DownmixSurround => (prefs.downmix_surround - d.downmix_surround).abs() < 1e-6,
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
    Subpage {
        category: Category,
        subpage: Subpage,
    },
    Category(Category),
    ShortcutQuery(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SearchHit {
    pub(crate) title: String,
    pub(crate) breadcrumb: String,
    pub(crate) target: SearchTarget,
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    haystack.to_lowercase().contains(needle_lower)
}

fn setting_matches(spec: &SettingSpec, needle_lower: &str) -> bool {
    if contains_ci(spec.title.zh, needle_lower)
        || contains_ci(spec.title.en, needle_lower)
        || contains_ci(spec.keywords, needle_lower)
    {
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

/// Cross-page bilingual search covering all 7 categories, subpages, built-in
/// themes, live shortcuts, live plugins, gestures, and About links.
pub(crate) fn search(state: &SettingsState, query: &str, english: bool) -> Vec<SearchHit> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();

    if theme_matches(&needle)
        || state
            .plugin_themes
            .iter()
            .any(|pt| contains_ci(&pt.label, &needle) || contains_ci(&pt.plugin_id, &needle))
    {
        hits.push(SearchHit {
            title: if english { "Theme" } else { "主题" }.to_owned(),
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
                title: spec.title.get(english).to_owned(),
                breadcrumb: breadcrumb(spec.category, spec.advanced, english),
                target: SearchTarget::Setting {
                    id: spec.id,
                    category: spec.category,
                    advanced: spec.advanced,
                },
            });
        }
    }

    for link in GENERAL_SUBPAGE_LINKS
        .iter()
        .chain(std::iter::once(&APPEARANCE_PRESETS_LINK))
    {
        let matched = contains_ci(link.title.zh, &needle)
            || contains_ci(link.title.en, &needle)
            || link
                .desc
                .is_some_and(|d| contains_ci(d.zh, &needle) || contains_ci(d.en, &needle));
        if matched {
            let sub = link.subpage_kind.to_subpage();
            hits.push(SearchHit {
                title: link.title.get(english).to_owned(),
                breadcrumb: format!(
                    "{} › {}",
                    link.category.label(english),
                    sub.label(english, &state.plugins.plugins)
                ),
                target: SearchTarget::Subpage {
                    category: link.category,
                    subpage: sub,
                },
            });
        }
    }

    for g in &state.gestures {
        if contains_ci(&g.label_zh, &needle)
            || contains_ci(&g.label_en, &needle)
            || contains_ci("鼠标 手势 mouse gesture wheel", &needle)
        {
            hits.push(SearchHit {
                title: if english {
                    g.label_en.clone()
                } else {
                    g.label_zh.clone()
                },
                breadcrumb: format!(
                    "{} › {}",
                    Category::Playback.label(english),
                    if english {
                        "Advanced › Mouse & Gestures"
                    } else {
                        "高级 › 鼠标与手势"
                    }
                ),
                target: SearchTarget::Category(Category::Playback),
            });
        }
    }

    for row in &state.shortcuts.rows {
        let keys = row.keys.join(" ");
        if contains_ci(&row.label_zh, &needle)
            || contains_ci(&row.label_en, &needle)
            || contains_ci(&keys, &needle)
        {
            let title = if english {
                row.label_en.clone()
            } else {
                row.label_zh.clone()
            };
            hits.push(SearchHit {
                title: title.clone(),
                breadcrumb: Category::Shortcuts.label(english).to_owned(),
                target: SearchTarget::ShortcutQuery(title),
            });
        }
    }

    for p in &state.plugins.plugins {
        if contains_ci(&p.name, &needle)
            || contains_ci(&p.summary, &needle)
            || contains_ci("插件 plugin", &needle)
        {
            hits.push(SearchHit {
                title: p.name.clone(),
                breadcrumb: Category::Plugins.label(english).to_owned(),
                target: SearchTarget::Subpage {
                    category: Category::Plugins,
                    subpage: Subpage::PluginDetail(p.id.clone()),
                },
            });
        }
    }

    for link in &state.about.links {
        if contains_ci(&link.label_zh, &needle)
            || contains_ci(&link.label_en, &needle)
            || contains_ci(&link.desc_zh, &needle)
            || contains_ci(&link.desc_en, &needle)
            || contains_ci("关于 版本 about version", &needle)
        {
            hits.push(SearchHit {
                title: if english {
                    link.label_en.clone()
                } else {
                    link.label_zh.clone()
                },
                breadcrumb: Category::About.label(english).to_owned(),
                target: SearchTarget::Category(Category::About),
            });
        }
    }

    hits
}

/// Approximate 0-based child index inside the scrollable page container so a
/// search jump scrolls the target row smoothly into view.
pub(crate) fn scroll_slot_for(id: SettingId, category: Category) -> usize {
    let mut slot = usize::from(matches!(category, Category::Appearance | Category::Tracks));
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
    if category == Category::Appearance {
        slot += 1; // presets subpage link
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
