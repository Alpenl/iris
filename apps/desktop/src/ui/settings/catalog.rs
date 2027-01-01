//! Declarative catalog for all 49 persisted [`Preferences`] fields, subpage
//! navigation rows, and unified bilingual cross-page search.

use super::types::{Category, SettingsState, Subpage};
use crate::ui::kit::builtin_themes;
use iris_data::config::{Change, Preferences};

macro_rules! define_setting_ids {
    ($( $variant:ident => $slug:literal ),+ $(,)?) => {
        /// Every persisted setting surfaced in the Settings window (49/49).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub(crate) enum SettingId {
            $( $variant, )+
        }

        impl SettingId {
            pub(crate) const fn id(self) -> &'static str {
                match self {
                    $( Self::$variant => $slug, )+
                }
            }
        }
    };
}

define_setting_ids! {
    // General (2)
    Language => "language",
    StartWindow => "start_window",
    // Appearance hero (1)
    Theme => "theme",
    // Appearance main (6)
    UiSize => "ui_size",
    FramelessWindow => "frameless_window",
    DockStyle => "dock_style",
    TimelineVisibility => "timeline_visibility",
    TimelineStyle => "timeline_style",
    SidebarSide => "sidebar_side",
    // Appearance advanced (9)
    AlwaysOnTopMode => "always_on_top_mode",
    MusicModeFit => "music_mode_fit",
    SidebarEdgeReveal => "sidebar_edge_reveal",
    FineTools => "fine_tools",
    FullscreenHideMs => "fullscreen_hide_ms",
    OsdPosition => "osd_position",
    FullscreenClock => "fullscreen_clock",
    UiFont => "ui_font",
    MonoFont => "mono_font",
    // Playback main (10)
    EndBehavior => "end_behavior",
    ResumePlayback => "resume_playback",
    SeekStep => "seek_step",
    HoldSpeed => "hold_speed",
    SingleWindow => "single_window",
    FitWindowToVideo => "fit_window_to_video",
    OpenWindowSize => "open_window_size",
    RememberWindowSize => "remember_window_size",
    ScreenshotDir => "screenshot_dir",
    ScreenshotFormat => "screenshot_format",
    // Playback advanced (8)
    SpeedStep => "speed_step",
    SimultaneousPlayback => "simultaneous_playback",
    HardwareDecoding => "hardware_decoding",
    ScreenshotSubtitles => "screenshot_subtitles",
    ScreenshotClipboard => "screenshot_clipboard",
    PhotoDefaultView => "photo_default_view",
    PhotoDblclick => "photo_dblclick",
    PhotoFilmstrip => "photo_filmstrip",
    // Tracks main (7)
    SubLang => "sub_lang",
    SubFont => "sub_font",
    SubBorder => "sub_border",
    SubShadow => "sub_shadow",
    SubBgOpacity => "sub_bg_opacity",
    AudioPitch => "audio_pitch",
    AudioPassthrough => "audio_passthrough",
    // Tracks advanced (7)
    AssOverride => "ass_override",
    SecondarySubPos => "secondary_sub_pos",
    AudioGain => "audio_gain",
    DownmixNormalize => "downmix_normalize",
    DownmixLfe => "downmix_lfe",
    DownmixCenter => "downmix_center",
    DownmixSurround => "downmix_surround",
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

    pub(crate) const fn same(label: &'static str) -> Self {
        Self {
            zh: label,
            en: label,
        }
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
pub(crate) enum ControlKind {
    Toggle,
    Segmented(&'static [LocalizedText]),
    Stepper {
        min: f64,
        max: f64,
        step: f64,
        unit: &'static str,
        decimals: usize,
    },
    FontWithPreset {
        placeholder: LocalizedText,
    },
    FontOnly {
        placeholder: LocalizedText,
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
        const IDS: [&str; 5] = [
            "nav-account",
            "nav-files",
            "nav-backup",
            "nav-history",
            "nav-presets",
        ];
        IDS[self as usize]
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

const fn opt(zh: &'static str, en: &'static str) -> LocalizedText {
    LocalizedText::new(zh, en)
}

const fn same(label: &'static str) -> LocalizedText {
    LocalizedText::same(label)
}

const OPT_LANG: &[LocalizedText] = &[opt("跟随系统", "System"), same("中文"), same("English")];
const OPT_START_WINDOW: &[LocalizedText] = &[
    opt("继承上次状态", "Restore previous"),
    opt("默认尺寸居中", "Default centered"),
];
const OPT_UI_SIZE: &[LocalizedText] = &[
    opt("小", "Small"),
    opt("标准", "Standard"),
    opt("大", "Large"),
    opt("特大", "Extra large"),
];
const OPT_FRAME: &[LocalizedText] = &[opt("标准", "Standard"), opt("无边框", "Frameless")];
const OPT_DOCK: &[LocalizedText] = &[opt("贴底", "Docked"), opt("悬浮胶囊", "Floating")];
const OPT_TIMELINE_VIS: &[LocalizedText] = &[
    opt("悬停", "Hover"),
    opt("始终", "Always"),
    opt("隐藏", "Hidden"),
];
const OPT_TIMELINE_STYLE: &[LocalizedText] = &[opt("传统", "Standard"), opt("高能", "Energy")];
const OPT_SIDEBAR_SIDE: &[LocalizedText] = &[opt("左侧", "Left"), opt("右侧", "Right")];
const OPT_ON_TOP: &[LocalizedText] = &[
    opt("从不", "Never"),
    opt("始终", "Always"),
    opt("仅播放时", "Playing"),
];
const OPT_HIDE_MS: &[LocalizedText] = &[same("1.5s"), same("2s"), same("3s"), same("5s")];
const OPT_OSD_POS: &[LocalizedText] = &[
    opt("顶部居中", "Top center"),
    opt("左上", "Top left"),
    opt("右上", "Top right"),
    opt("底部居中", "Bottom center"),
];
const OPT_CLOCK: &[LocalizedText] = &[opt("关闭", "Off"), same("HH:mm"), same("HH:mm:ss")];
const OPT_END_BEHAVIOR: &[LocalizedText] = &[
    opt("暂停", "Pause"),
    opt("顺序连播", "Play next"),
    opt("列表循环", "Repeat all"),
    opt("单曲循环", "Loop"),
    opt("随机", "Shuffle"),
];
const OPT_SEEK_STEP: &[LocalizedText] = &[
    same("3s"),
    same("5s"),
    same("10s"),
    same("15s"),
    same("30s"),
];
const OPT_HOLD_SPEED: &[LocalizedText] = &[opt("关", "Off"), same("2×"), same("2.5×"), same("3×")];
const OPT_OPEN_SIZE: &[LocalizedText] = &[
    opt("默认", "Default"),
    same("50%"),
    same("100%"),
    same("150%"),
    same("200%"),
    opt("全屏", "Fullscreen"),
];
const OPT_SCREENSHOT_FMT: &[LocalizedText] = &[same("PNG"), same("JPEG"), same("WebP")];
const OPT_SPEED_STEP: &[LocalizedText] = &[same("0.01"), same("0.05"), same("0.1"), same("0.25")];
const OPT_HWDEC: &[LocalizedText] = &[opt("自动", "Auto"), opt("软解", "Software")];
const OPT_PHOTO_VIEW: &[LocalizedText] =
    &[opt("适应窗口", "Fit window"), opt("原始 1:1", "Actual 1:1")];
const OPT_PHOTO_DBL: &[LocalizedText] = &[
    opt("切换 1:1", "Toggle 1:1"),
    opt("跟随视频", "Follow video"),
];
const OPT_SUB_LANG: &[LocalizedText] = &[
    opt("简中", "zh-Hans"),
    opt("繁中", "zh-Hant"),
    opt("英文", "English"),
    opt("自动", "Auto"),
];
const OPT_ASS_OVERRIDE: &[LocalizedText] = &[
    opt("保持原样", "Preserve"),
    opt("仅缩放", "Scale only"),
    opt("覆盖样式", "Override"),
    opt("去除特效", "Strip FX"),
];
const OPT_PASSTHROUGH: &[LocalizedText] =
    &[opt("关闭", "Off"), same("AC-3 / DTS"), opt("全部", "All")];

const STEPPER_BORDER: ControlKind = ControlKind::Stepper {
    min: 0.0,
    max: 10.0,
    step: 0.5,
    unit: "",
    decimals: 1,
};
const STEPPER_DB: ControlKind = ControlKind::Stepper {
    min: -12.0,
    max: 12.0,
    step: 0.5,
    unit: " dB",
    decimals: 1,
};
const STEPPER_BG_OPACITY: ControlKind = ControlKind::Stepper {
    min: 0.0,
    max: 100.0,
    step: 10.0,
    unit: "%",
    decimals: 0,
};
const STEPPER_SECONDARY_POS: ControlKind = ControlKind::Stepper {
    min: 0.0,
    max: 150.0,
    step: 5.0,
    unit: "%",
    decimals: 0,
};

macro_rules! opt_sec {
    () => {
        None
    };
    ($sec:ident) => {
        Some($sec)
    };
}
macro_rules! opt_desc {
    () => {
        None
    };
    (($zh:literal, $en:literal)) => {
        Some(LocalizedText::new($zh, $en))
    };
}
macro_rules! flag_adv {
    () => {
        false
    };
    (adv) => {
        true
    };
}
macro_rules! define_settings {
    ($(
        $id:ident in $cat:ident $(@$adv:ident)? $([$sec:ident])? : ($zh:literal, $en:literal)
        $(desc ($dzh:literal, $den:literal))?
        | $kw:literal => $kind:expr
    );+ $(;)?) => {
        pub(crate) const SETTINGS: &[SettingSpec] = {
            use ControlKind::*;
            &[
                $(SettingSpec {
                    id: SettingId::$id,
                    category: Category::$cat,
                    advanced: flag_adv!($($adv)?),
                    section: opt_sec!($($sec)?),
                    title: LocalizedText::new($zh, $en),
                    desc: opt_desc!($(($dzh, $den))?),
                    keywords: $kw,
                    kind: $kind,
                },)+
            ]
        };
    };
}

define_settings! {
    // General (2)
    Language in General : ("语言 / Language", "Language") | "locale 中文 英文 system" => Segmented(OPT_LANG);
    StartWindow in General : ("启动窗口", "Startup window") | "launch startup restore centered" => Segmented(OPT_START_WINDOW);
    // Appearance main (6)
    UiSize in Appearance : ("界面大小", "Interface size") | "scale zoom density 缩放 字体大小" => Segmented(OPT_UI_SIZE);
    FramelessWindow in Appearance : ("窗口", "Window") | "frame chrome borderless 无边框" => Segmented(OPT_FRAME);
    DockStyle in Appearance : ("控制栏", "Controls bar") | "dock floating pill 悬浮 贴底" => Segmented(OPT_DOCK);
    TimelineVisibility in Appearance : ("进度条显示", "Timeline display") | "timeline scrub seekbar 进度条 悬停 隐藏" => Segmented(OPT_TIMELINE_VIS);
    TimelineStyle in Appearance : ("进度条样式", "Timeline style")
        desc ("高能用曲线显示热度或响度", "Energy shows a heat or loudness curve")
        | "curve heatmap loudness 高能 曲线 传统" => Segmented(OPT_TIMELINE_STYLE);
    SidebarSide in Appearance : ("侧栏位置", "Sidebar side")
        desc ("笔记在另一侧", "Notes open on the other side")
        | "sidebar left right 侧边栏 左侧 右侧" => Segmented(OPT_SIDEBAR_SIDE);
    // Appearance advanced (9)
    AlwaysOnTopMode in Appearance @adv [SECTION_WINDOW] : ("窗口置顶", "Always on top") | "pin topmost float 置顶" => Segmented(OPT_ON_TOP);
    MusicModeFit in Appearance @adv [SECTION_WINDOW] : ("音乐模式贴合封面", "Fit window to album cover") | "music audio cover fit 音乐 封面" => Toggle;
    SidebarEdgeReveal in Appearance @adv [SECTION_WINDOW] : ("窗口边缘悬停展开侧栏", "Reveal sidebar on window edge hover") | "edge hover reveal sidebar 悬停 侧栏" => Toggle;
    FineTools in Appearance @adv [SECTION_CONTROLS] : ("控制栏精修工具", "Dock precision tools")
        desc ("显示逐帧和 A-B 循环按钮", "Show frame-step and A-B loop buttons in dock")
        | "frame step ab loop precision 逐帧 循环" => Toggle;
    FullscreenHideMs in Appearance @adv [SECTION_CONTROLS] : ("自动隐藏延迟", "Auto-hide delay") | "hide timeout idle fullscreen 全屏 隐藏" => Segmented(OPT_HIDE_MS);
    OsdPosition in Appearance @adv [SECTION_CONTROLS] : ("OSD 提示位置", "OSD notice position") | "osd toast anchor 提示 位置" => Segmented(OPT_OSD_POS);
    FullscreenClock in Appearance @adv [SECTION_CONTROLS] : ("全屏时钟", "Fullscreen clock") | "clock time fullscreen 时钟 时间" => Segmented(OPT_CLOCK);
    UiFont in Appearance @adv [SECTION_FONTS] : ("界面字体", "Interface font")
        | "font typeface ui 字体" => FontWithPreset { placeholder: opt("默认：Space Grotesk", "Default: Space Grotesk") };
    MonoFont in Appearance @adv [SECTION_FONTS] : ("等宽字体", "Monospace font")
        | "mono monospace font 等宽 字体" => FontWithPreset { placeholder: opt("默认：IBM Plex Mono", "Default: IBM Plex Mono") };
    // Playback main (10)
    EndBehavior in Playback [SECTION_PLAYBACK] : ("播完后", "After playback ends") | "eof loop repeat shuffle next 播完 循环 随机" => Segmented(OPT_END_BEHAVIOR);
    ResumePlayback in Playback [SECTION_PLAYBACK] : ("记住播放进度", "Resume playback position") | "resume progress history 进度 续播" => Toggle;
    SeekStep in Playback [SECTION_PLAYBACK] : ("方向键跳转步长", "Arrow key seek step") | "seek skip arrow seconds 跳转 快进 快退 步长" => Segmented(OPT_SEEK_STEP);
    HoldSpeed in Playback [SECTION_PLAYBACK] : ("长按倍速", "Hold-to-boost speed") | "hold boost speed 长按 倍速" => Segmented(OPT_HOLD_SPEED);
    SingleWindow in Playback [SECTION_WINDOW] : ("单窗口模式", "Single window mode")
        desc ("打开新文件时替换当前窗口", "Replace current window when opening new files")
        | "single replace window 单窗口" => Toggle;
    FitWindowToVideo in Playback [SECTION_WINDOW] : ("窗口贴合视频", "Fit window to video") | "aspect fit resize window 贴合 视频" => Toggle;
    OpenWindowSize in Playback [SECTION_WINDOW] : ("打开时的窗口尺寸", "Window size on open") | "open size scale 50% 100% 150% 200% fullscreen 窗口尺寸" => Segmented(OPT_OPEN_SIZE);
    RememberWindowSize in Playback [SECTION_WINDOW] : ("记住窗口尺寸", "Remember window size") | "remember window size geometry 记住尺寸" => Toggle;
    ScreenshotDir in Playback [SECTION_SCREENSHOTS] : ("截图保存目录", "Screenshot folder") | "screenshot folder directory save 截图 目录" => FolderPicker;
    ScreenshotFormat in Playback [SECTION_SCREENSHOTS] : ("截图格式", "Screenshot format") | "png jpeg webp screenshot 截图 格式" => Segmented(OPT_SCREENSHOT_FMT);
    // Playback advanced (8)
    SpeedStep in Playback @adv [SECTION_PLAYBACK] : ("倍速快捷键步长", "Speed shortcut step") | "speed step rate 倍速 步长" => Segmented(OPT_SPEED_STEP);
    SimultaneousPlayback in Playback @adv [SECTION_PLAYBACK] : ("允许多窗口同时播放", "Simultaneous playback across windows") | "multi window parallel simultaneous 多窗口 同时" => Toggle;
    HardwareDecoding in Playback @adv [SECTION_PLAYBACK] : ("硬件解码", "Hardware decoding")
        desc ("画面花屏时改用软解", "Use software decoding if video shows artifacts")
        | "hwdec 硬解 软解 decoder" => Segmented(OPT_HWDEC);
    ScreenshotSubtitles in Playback @adv [SECTION_SCREENSHOTS] : ("截图包含字幕", "Include subtitles in screenshots") | "screenshot subtitle caption 截图 字幕" => Toggle;
    ScreenshotClipboard in Playback @adv [SECTION_SCREENSHOTS] : ("截图同时复制到剪贴板", "Copy screenshots to clipboard") | "screenshot clipboard copy 剪贴板 复制" => Toggle;
    PhotoDefaultView in Playback @adv [SECTION_PHOTO] : ("默认视图", "Default photo view") | "photo fit 1:1 照片 视图" => Segmented(OPT_PHOTO_VIEW);
    PhotoDblclick in Playback @adv [SECTION_PHOTO] : ("双击照片", "Double-click photo") | "photo double click 双击 照片" => Segmented(OPT_PHOTO_DBL);
    PhotoFilmstrip in Playback @adv [SECTION_PHOTO] : ("底部缩略图条", "Bottom thumbnail filmstrip") | "photo filmstrip thumbnails 缩略图 照片" => Toggle;
    // Tracks main (7)
    SubLang in Tracks [SECTION_SUBTITLES] : ("字幕优先语言", "Preferred subtitle language") | "subtitle slang language 字幕 语言" => Segmented(OPT_SUB_LANG);
    SubFont in Tracks [SECTION_SUBTITLES] : ("字幕字体", "Subtitle font")
        | "subtitle font 字幕 字体" => FontOnly { placeholder: opt("默认：sans-serif", "Default: sans-serif") };
    SubBorder in Tracks [SECTION_SUBTITLES] : ("描边粗细", "Outline width") | "subtitle border outline 字幕 描边" => STEPPER_BORDER;
    SubShadow in Tracks [SECTION_SUBTITLES] : ("阴影偏移", "Shadow offset") | "subtitle shadow 字幕 阴影" => STEPPER_BORDER;
    SubBgOpacity in Tracks [SECTION_SUBTITLES] : ("背景不透明度", "Background opacity") | "subtitle background opacity 字幕 背景" => STEPPER_BG_OPACITY;
    AudioPitch in Tracks [SECTION_AUDIO] : ("变速时保持音调", "Preserve pitch when changing speed") | "audio pitch speed 音调 变速" => Toggle;
    AudioPassthrough in Tracks [SECTION_AUDIO] : ("杜比 / DTS 透传", "Dolby / DTS passthrough")
        desc ("接功放或回音壁时开启", "Enable when connected to an AV receiver or soundbar")
        | "audio passthrough spdif dolby dts ac3 透传 杜比" => Segmented(OPT_PASSTHROUGH);
    // Tracks advanced (7)
    AssOverride in Tracks @adv [SECTION_SUBTITLES] : ("ASS 样式覆盖", "ASS style override")
        desc ("上面的字体和描边是否盖过 ASS 自带样式", "Whether font and outline settings override embedded ASS styles")
        | "subtitle ass ssa override 字幕 覆盖" => Segmented(OPT_ASS_OVERRIDE);
    SecondarySubPos in Tracks @adv [SECTION_SUBTITLES] : ("副字幕位置", "Secondary subtitle position")
        desc ("副字幕独立显示时的垂直位置（0 为默认顶部）", "Vertical position for secondary subtitle (0 uses default)")
        | "secondary subtitle pos 副字幕 位置 第二字幕" => STEPPER_SECONDARY_POS;
    AudioGain in Tracks @adv [SECTION_AUDIO] : ("音频增益", "Audio gain") | "audio gain volume db 增益 音量" => STEPPER_DB;
    DownmixNormalize in Tracks @adv [SECTION_DOWNMIX] : ("平衡混音音量", "Normalize downmix level") | "downmix normalize stereo 混音 平衡" => Toggle;
    DownmixLfe in Tracks @adv [SECTION_DOWNMIX] : ("混入低音炮声道", "Include LFE channel") | "downmix lfe bass subwoofer 低音炮" => Toggle;
    DownmixCenter in Tracks @adv [SECTION_DOWNMIX] : ("中央声道（对白）", "Center channel (dialogue)") | "downmix center dialogue 中央 对白" => STEPPER_DB;
    DownmixSurround in Tracks @adv [SECTION_DOWNMIX] : ("环绕声道", "Surround channels") | "downmix surround 环绕" => STEPPER_DB;
}

const fn subpage_link(
    subpage_kind: SubpageLinkKind,
    category: Category,
    section: Option<LocalizedText>,
    title: LocalizedText,
    desc: LocalizedText,
) -> SubpageLink {
    SubpageLink {
        subpage_kind,
        category,
        section,
        title,
        desc: Some(desc),
    }
}

pub(crate) const GENERAL_SUBPAGE_LINKS: &[SubpageLink] = &[
    subpage_link(
        SubpageLinkKind::Account,
        Category::General,
        Some(SECTION_DATA),
        opt("账号与本机诊断", "Account & Local Diagnostics"),
        opt(
            "离线运行状态与本机错误记录",
            "Offline status and local window diagnostics",
        ),
    ),
    subpage_link(
        SubpageLinkKind::Files,
        Category::General,
        Some(SECTION_DATA),
        opt("文件关联与缩略图", "File Associations & Thumbnails"),
        opt(
            "设置系统默认打开方式与说明",
            "System default player guidance",
        ),
    ),
    subpage_link(
        SubpageLinkKind::Backup,
        Category::General,
        Some(SECTION_DATA),
        opt("备份与还原", "Backup & Restore"),
        opt(
            "导出或还原已校验的资料备份",
            "Export or restore verified profile archives",
        ),
    ),
    subpage_link(
        SubpageLinkKind::History,
        Category::General,
        Some(SECTION_DATA),
        opt("历史与数据", "History & Data"),
        opt(
            "清除最近打开、播放进度或打开数据文件夹",
            "Clear recent files, playback positions, or reveal data folder",
        ),
    ),
];

pub(crate) const APPEARANCE_PRESETS_LINK: SubpageLink = subpage_link(
    SubpageLinkKind::Presets,
    Category::Appearance,
    None,
    opt("工作区预设", "Workspace Presets"),
    opt(
        "一次切换整套布局和播放设置",
        "Switch complete layout and playback presets",
    ),
);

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

const VAL_HIDE_MS: &[u16] = &[1500, 2000, 3000, 5000];
const VAL_SEEK_STEP: &[f64] = &[3.0, 5.0, 10.0, 15.0, 30.0];
const VAL_HOLD_SPEED: &[u16] = &[0, 200, 250, 300];
const VAL_SPEED_STEP: &[u16] = &[1, 5, 10, 25];

macro_rules! define_string_segments {
    ($( $id:ident => ($field:ident, $default:expr, [$($val:literal),+]) ),+ $(,)?) => {
        pub(crate) fn selected_index(id: SettingId, prefs: &Preferences) -> usize {
            match id {
                $( SettingId::$id => [$($val),+].iter().position(|&v| v == prefs.$field).unwrap_or($default), )+
                SettingId::FramelessWindow => usize::from(prefs.frameless_window),
                SettingId::HardwareDecoding => usize::from(!prefs.hardware_decoding),
                SettingId::FullscreenHideMs => match prefs.fullscreen_hide_ms {
                    0..=1749 => 0,
                    1750..=2499 => 1,
                    2500..=3999 => 2,
                    _ => 3,
                },
                SettingId::SeekStep => VAL_SEEK_STEP
                    .iter()
                    .position(|v| (prefs.seek_step - v).abs() < 1e-6)
                    .unwrap_or(1),
                SettingId::HoldSpeed => VAL_HOLD_SPEED.iter().position(|&v| v == prefs.hold_speed).unwrap_or(1),
                SettingId::SpeedStep => VAL_SPEED_STEP.iter().position(|&v| v == prefs.speed_step).unwrap_or(2),
                _ => 0,
            }
        }

        pub(crate) fn change_for_segment(id: SettingId, index: usize) -> Option<Change> {
            Some(match id {
                $( SettingId::$id => Change::$id((*[$($val),+].get(index)?).to_owned()), )+
                SettingId::FramelessWindow if index <= 1 => Change::FramelessWindow(index == 1),
                SettingId::HardwareDecoding if index <= 1 => Change::HardwareDecoding(index == 0),
                SettingId::FullscreenHideMs => Change::FullscreenHideMs(*VAL_HIDE_MS.get(index)?),
                SettingId::SeekStep => Change::SeekStep(*VAL_SEEK_STEP.get(index)?),
                SettingId::HoldSpeed => Change::HoldSpeed(*VAL_HOLD_SPEED.get(index)?),
                SettingId::SpeedStep => Change::SpeedStep(*VAL_SPEED_STEP.get(index)?),
                _ => return None,
            })
        }
    };
}

define_string_segments! {
    Language => (language, 1, ["system", "zh", "en"]),
    StartWindow => (start_window, 0, ["inherit", "default"]),
    UiSize => (ui_size, 1, ["small", "standard", "large", "xlarge"]),
    DockStyle => (dock_style, 0, ["docked", "floating"]),
    TimelineVisibility => (timeline_visibility, 1, ["hover", "always", "hidden"]),
    TimelineStyle => (timeline_style, 0, ["standard", "energy"]),
    SidebarSide => (sidebar_side, 0, ["left", "right"]),
    AlwaysOnTopMode => (always_on_top_mode, 0, ["never", "always", "while_playing"]),
    OsdPosition => (osd_position, 0, ["top_center", "top_left", "top_right", "bottom_center"]),
    FullscreenClock => (fullscreen_clock, 0, ["off", "hm", "hms"]),
    UiFont => (ui_font, 0, ["iris", "system"]),
    MonoFont => (mono_font, 0, ["iris", "system"]),
    EndBehavior => (end_behavior, 0, ["pause", "next", "repeat_all", "loop", "shuffle"]),
    OpenWindowSize => (open_window_size, 0, ["default", "50%", "100%", "150%", "200%", "fullscreen"]),
    ScreenshotFormat => (screenshot_format, 0, ["png", "jpeg", "webp"]),
    PhotoDefaultView => (photo_default_view, 0, ["fit", "actual"]),
    PhotoDblclick => (photo_dblclick, 0, ["actual", "follow"]),
    SubLang => (sub_lang, 3, ["zh-Hans", "zh-Hant", "en", "auto"]),
    AssOverride => (ass_override, 1, ["no", "scale", "force", "strip"]),
    AudioPassthrough => (audio_passthrough, 0, ["off", "ac3_dts", "all"]),
}

macro_rules! define_toggles {
    ($( $id:ident => $field:ident ),+ $(,)?) => {
        pub(crate) fn toggle_value(id: SettingId, prefs: &Preferences) -> bool {
            match id {
                $( SettingId::$id => prefs.$field, )+
                _ => false,
            }
        }

        pub(crate) fn change_for_toggle(id: SettingId, value: bool) -> Option<Change> {
            Some(match id {
                $( SettingId::$id => Change::$id(value), )+
                _ => return None,
            })
        }
    };
}

define_toggles! {
    MusicModeFit => music_mode_fit,
    SidebarEdgeReveal => sidebar_edge_reveal,
    FineTools => fine_tools,
    ResumePlayback => resume_playback,
    SingleWindow => single_window,
    FitWindowToVideo => fit_window_to_video,
    RememberWindowSize => remember_window_size,
    SimultaneousPlayback => simultaneous_playback,
    ScreenshotSubtitles => screenshot_subtitles,
    ScreenshotClipboard => screenshot_clipboard,
    PhotoFilmstrip => photo_filmstrip,
    AudioPitch => audio_pitch,
    DownmixNormalize => downmix_normalize,
    DownmixLfe => downmix_lfe,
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
    Gestures,
    ShortcutQuery(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SearchHit {
    pub(crate) title: String,
    pub(crate) breadcrumb: String,
    pub(crate) target: SearchTarget,
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let bytes = haystack.as_bytes();
    if needle_lower.len() > bytes.len() {
        return false;
    }
    // Fast path for ASCII + CJK/symbols (no non-ASCII cased letters).
    if bytes.len() <= 256 && haystack.chars().all(|c| c.is_ascii() || !c.is_uppercase()) {
        let mut buf = [0_u8; 256];
        let slice = &mut buf[..bytes.len()];
        slice.copy_from_slice(bytes);
        slice.make_ascii_lowercase();
        return std::str::from_utf8(slice).is_ok_and(|s| s.contains(needle_lower));
    }
    haystack.to_lowercase().contains(needle_lower)
}

fn any_ci(fields: &[&str], needle_lower: &str) -> bool {
    fields.iter().any(|&s| contains_ci(s, needle_lower))
}

fn loc_ci(loc: LocalizedText, needle_lower: &str) -> bool {
    contains_ci(loc.zh, needle_lower) || contains_ci(loc.en, needle_lower)
}

fn setting_matches(spec: &SettingSpec, needle_lower: &str) -> bool {
    loc_ci(spec.title, needle_lower)
        || contains_ci(spec.keywords, needle_lower)
        || spec.desc.is_some_and(|d| loc_ci(d, needle_lower))
        || spec.section.is_some_and(|s| loc_ci(s, needle_lower))
        || matches!(spec.kind, ControlKind::Segmented(opts) if opts.iter().any(|&o| loc_ci(o, needle_lower)))
}

fn theme_matches(needle_lower: &str) -> bool {
    any_ci(&["主题", "theme"], needle_lower)
        || builtin_themes()
            .iter()
            .any(|i| any_ci(&[i.id, i.zh, i.en, i.desc_zh, i.desc_en], needle_lower))
}

fn breadcrumb(category: Category, advanced: bool, english: bool) -> String {
    let base = category.label(english);
    if advanced {
        format!("{base} › {}", super::tr(english, "高级", "Advanced"))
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
            .any(|pt| any_ci(&[&pt.label, &pt.plugin_id], &needle))
    {
        hits.push(SearchHit {
            title: super::tr(english, "主题", "Theme").to_owned(),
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
        if loc_ci(link.title, &needle) || link.desc.is_some_and(|d| loc_ci(d, &needle)) {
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
        if any_ci(
            &[&g.label_zh, &g.label_en, "鼠标 手势 mouse gesture wheel"],
            &needle,
        ) {
            hits.push(SearchHit {
                title: super::tr(english, &g.label_zh, &g.label_en).to_owned(),
                breadcrumb: format!(
                    "{} › {}",
                    Category::Playback.label(english),
                    super::tr(english, "高级 › 鼠标与手势", "Advanced › Mouse & Gestures")
                ),
                target: SearchTarget::Gestures,
            });
        }
    }

    for row in &state.shortcuts.rows {
        let keys = row.keys.join(" ");
        if any_ci(&[&row.label_zh, &row.label_en, &keys], &needle) {
            let title = super::tr(english, &row.label_zh, &row.label_en).to_owned();
            hits.push(SearchHit {
                title: title.clone(),
                breadcrumb: Category::Shortcuts.label(english).to_owned(),
                target: SearchTarget::ShortcutQuery(title),
            });
        }
    }

    for p in &state.plugins.plugins {
        if any_ci(&[&p.name, &p.summary, "插件 plugin"], &needle) {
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
        if any_ci(
            &[
                &link.label_zh,
                &link.label_en,
                &link.desc_zh,
                &link.desc_en,
                "关于 版本 about version",
            ],
            &needle,
        ) {
            hits.push(SearchHit {
                title: super::tr(english, &link.label_zh, &link.label_en).to_owned(),
                breadcrumb: Category::About.label(english).to_owned(),
                target: SearchTarget::Category(Category::About),
            });
        }
    }

    hits
}

fn count_group_slots(
    category: Category,
    advanced: bool,
    target: Option<SettingId>,
    slot: &mut usize,
) -> bool {
    let mut last_section = None;
    let cat_en = category.label(true);
    for spec in rows_for(category, advanced) {
        let key = spec.section.map(|s| s.en);
        if key != last_section {
            last_section = key;
            if spec.section.is_some_and(|s| s.en != cat_en) {
                *slot += 1;
            }
        }
        if target == Some(spec.id) {
            return true;
        }
        *slot += 1;
    }
    false
}

/// 0-based child index inside the scrollable page container (excluding any
/// top notice banner) so a search jump scrolls the target row into view.
pub(crate) fn scroll_slot_for(id: SettingId, category: Category) -> usize {
    if id == SettingId::Theme {
        return 0;
    }
    // Page title (index 0) plus hero preview on Appearance / Tracks.
    let mut slot = 1 + usize::from(matches!(category, Category::Appearance | Category::Tracks));
    if count_group_slots(category, false, Some(id), &mut slot) {
        return slot;
    }
    if category == Category::Appearance {
        slot += 1; // presets subpage link
    }
    if advanced_count(category) > 0 {
        slot += 1; // collapsible Advanced header
    }
    let _ = count_group_slots(category, true, Some(id), &mut slot);
    slot
}

/// 0-based child index of the Mouse & Gestures heading under Playback → Advanced.
pub(crate) fn gestures_scroll_slot() -> usize {
    let mut slot = 1; // Playback page title
    let _ = count_group_slots(Category::Playback, false, None, &mut slot);
    slot += 1; // Advanced header
    let _ = count_group_slots(Category::Playback, true, None, &mut slot);
    slot
}
