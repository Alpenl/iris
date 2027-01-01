//! Declarative catalog for all 49 persisted [`Preferences`] fields, subpage
//! navigation rows, and unified bilingual cross-page search.

use super::types::{Category, SettingsCommand, SettingsState, ShortcutRow, Subpage};
use crate::ui::kit::builtin_themes;
use iris_base::text::CaseInsensitiveNeedle;
use iris_data::config::{Change, Preferences};
#[cfg(test)]
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LocalizedText {
    pub(crate) zh: &'static str,
    pub(crate) en: &'static str,
}

impl LocalizedText {
    pub(crate) const fn new(zh: &'static str, en: &'static str) -> Self {
        Self { zh, en }
    }
    pub(crate) const fn same(s: &'static str) -> Self {
        Self { zh: s, en: s }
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
const fn stepper_kind(
    min: f64,
    max: f64,
    step: f64,
    unit: &'static str,
    decimals: usize,
) -> ControlKind {
    ControlKind::Stepper {
        min,
        max,
        step,
        unit,
        decimals,
    }
}

macro_rules! define_opts {
    ($( $name:ident = [ $( $item:expr ),+ $(,)? ]; )+) => {
        $( const $name: &[LocalizedText] = &[ $( $item ),+ ]; )+
    };
}

define_opts! {
    OPT_LANG = [opt("跟随系统", "System"), same("中文"), same("English")];
    OPT_START_WINDOW = [opt("继承上次状态", "Restore previous"), opt("默认尺寸居中", "Default centered")];
    OPT_UI_SIZE = [opt("小", "Small"), opt("标准", "Standard"), opt("大", "Large"), opt("特大", "Extra large")];
    OPT_FRAME = [opt("标准", "Standard"), opt("无边框", "Frameless")];
    OPT_TIMELINE_VIS = [opt("悬停", "Hover"), opt("始终", "Always"), opt("隐藏", "Hidden")];
    OPT_TIMELINE_STYLE = [opt("传统", "Standard"), opt("高能", "Energy")];
    OPT_ON_TOP = [opt("从不", "Never"), opt("始终", "Always"), opt("仅播放时", "Playing")];
    OPT_HIDE_MS = [same("1.5s"), same("2s"), same("3s"), same("5s")];
    OPT_OSD_POS = [opt("顶部居中", "Top center"), opt("左上", "Top left"), opt("右上", "Top right"), opt("底部居中", "Bottom center")];
    OPT_CLOCK = [opt("关闭", "Off"), same("HH:mm"), same("HH:mm:ss")];
    OPT_END_BEHAVIOR = [opt("暂停", "Pause"), opt("顺序连播", "Play next"), opt("列表循环", "Repeat all"), opt("单曲循环", "Loop"), opt("随机", "Shuffle")];
    OPT_SEEK_STEP = [same("3s"), same("5s"), same("10s"), same("15s"), same("30s")];
    OPT_HOLD_SPEED = [opt("关", "Off"), same("2×"), same("2.5×"), same("3×")];
    OPT_OPEN_SIZE = [opt("默认", "Default"), same("50%"), same("100%"), same("150%"), same("200%"), opt("全屏", "Fullscreen")];
    OPT_SCREENSHOT_FMT = [same("PNG"), same("JPEG"), same("WebP")];
    OPT_SPEED_STEP = [same("0.01"), same("0.05"), same("0.1"), same("0.25")];
    OPT_HWDEC = [opt("自动", "Auto"), opt("软解", "Software")];
    OPT_PHOTO_VIEW = [opt("适应窗口", "Fit window"), opt("原始 1:1", "Actual 1:1")];
    OPT_PHOTO_DBL = [opt("切换 1:1", "Toggle 1:1"), opt("跟随视频", "Follow video")];
    OPT_SUB_LANG = [opt("简中", "zh-Hans"), opt("繁中", "zh-Hant"), opt("英文", "English"), opt("自动", "Auto")];
    OPT_ASS_OVERRIDE = [opt("保持原样", "Preserve"), opt("仅缩放", "Scale only"), opt("覆盖样式", "Override"), opt("去除特效", "Strip FX")];
    OPT_PASSTHROUGH = [opt("关闭", "Off"), same("AC-3 / DTS"), opt("全部", "All")];
}

const STEPPER_BORDER: ControlKind = stepper_kind(0.0, 10.0, 0.5, "", 1);
const STEPPER_DB: ControlKind = stepper_kind(-12.0, 12.0, 0.5, " dB", 1);
const STEPPER_BG_OPACITY: ControlKind = stepper_kind(0.0, 100.0, 10.0, "%", 0);
const STEPPER_SECONDARY_POS: ControlKind = stepper_kind(0.0, 150.0, 5.0, "%", 0);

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
        $id:ident ($slug:literal) in $cat:ident $(@$adv:ident)? $([$sec:ident])? : ($zh:literal, $en:literal)
        $(desc ($dzh:literal, $den:literal))?
        | $kw:literal => $kind:expr
    );+ $(;)?) => {
        /// Every persisted setting surfaced in the Settings window (49 rows + Theme hero).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub(crate) enum SettingId {
            Theme,
            $( $id, )+
        }

        impl SettingId {
            pub(crate) const fn id(self) -> &'static str {
                match self {
                    Self::Theme => "theme",
                    $( Self::$id => $slug, )+
                }
            }
        }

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
    Language ("language") in General : ("语言 / Language", "Language") | "locale 中文 英文 system" => Segmented(OPT_LANG);
    StartWindow ("start_window") in General : ("启动窗口", "Startup window") | "launch startup restore centered" => Segmented(OPT_START_WINDOW);
    UiSize ("ui_size") in Appearance : ("界面大小", "Interface size") | "scale zoom density 缩放 字体大小" => Segmented(OPT_UI_SIZE);
    FramelessWindow ("frameless_window") in Appearance : ("窗口", "Window") | "frame chrome borderless 无边框" => Segmented(OPT_FRAME);
    TimelineVisibility ("timeline_visibility") in Appearance : ("进度条显示", "Timeline display") | "timeline scrub seekbar 进度条 悬停 隐藏" => Segmented(OPT_TIMELINE_VIS);
    TimelineStyle ("timeline_style") in Appearance : ("进度条样式", "Timeline style")
        desc ("高能用曲线显示热度或响度", "Energy shows a heat or loudness curve")
        | "curve heatmap loudness 高能 曲线 传统" => Segmented(OPT_TIMELINE_STYLE);
    AlwaysOnTopMode ("always_on_top_mode") in Appearance @adv [SECTION_WINDOW] : ("窗口置顶", "Always on top") | "pin topmost float 置顶" => Segmented(OPT_ON_TOP);
    MusicModeFit ("music_mode_fit") in Appearance @adv [SECTION_WINDOW] : ("音乐模式贴合封面", "Fit window to album cover") | "music audio cover fit 音乐 封面" => Toggle;
    FineTools ("fine_tools") in Appearance @adv [SECTION_CONTROLS] : ("控制栏精修工具", "Dock precision tools")
        desc ("显示逐帧和 A-B 循环按钮", "Show frame-step and A-B loop buttons in dock")
        | "frame step ab loop precision 逐帧 循环" => Toggle;
    FullscreenHideMs ("fullscreen_hide_ms") in Appearance @adv [SECTION_CONTROLS] : ("自动隐藏延迟", "Auto-hide delay") | "hide timeout idle fullscreen 全屏 隐藏" => Segmented(OPT_HIDE_MS);
    OsdPosition ("osd_position") in Appearance @adv [SECTION_CONTROLS] : ("OSD 提示位置", "OSD notice position") | "osd toast anchor 提示 位置" => Segmented(OPT_OSD_POS);
    FullscreenClock ("fullscreen_clock") in Appearance @adv [SECTION_CONTROLS] : ("全屏时钟", "Fullscreen clock") | "clock time fullscreen 时钟 时间" => Segmented(OPT_CLOCK);
    UiFont ("ui_font") in Appearance @adv [SECTION_FONTS] : ("界面字体", "Interface font")
        | "font typeface ui 字体" => FontWithPreset { placeholder: opt("默认：Space Grotesk", "Default: Space Grotesk") };
    MonoFont ("mono_font") in Appearance @adv [SECTION_FONTS] : ("等宽字体", "Monospace font")
        | "mono monospace font 等宽 字体" => FontWithPreset { placeholder: opt("默认：IBM Plex Mono", "Default: IBM Plex Mono") };
    EndBehavior ("end_behavior") in Playback [SECTION_PLAYBACK] : ("播完后", "After playback ends") | "eof loop repeat shuffle next 播完 循环 随机" => Segmented(OPT_END_BEHAVIOR);
    ResumePlayback ("resume_playback") in Playback [SECTION_PLAYBACK] : ("记住播放进度", "Resume playback position") | "resume progress history 进度 续播" => Toggle;
    SeekStep ("seek_step") in Playback [SECTION_PLAYBACK] : ("方向键跳转步长", "Arrow key seek step") | "seek skip arrow seconds 跳转 快进 快退 步长" => Segmented(OPT_SEEK_STEP);
    HoldSpeed ("hold_speed") in Playback [SECTION_PLAYBACK] : ("长按倍速", "Hold-to-boost speed") | "hold boost speed 长按 倍速" => Segmented(OPT_HOLD_SPEED);
    SingleWindow ("single_window") in Playback [SECTION_WINDOW] : ("单窗口模式", "Single window mode")
        desc ("打开新文件时替换当前窗口", "Replace current window when opening new files")
        | "single replace window 单窗口" => Toggle;
    FitWindowToVideo ("fit_window_to_video") in Playback [SECTION_WINDOW] : ("窗口贴合视频", "Fit window to video") | "aspect fit resize window 贴合 视频" => Toggle;
    OpenWindowSize ("open_window_size") in Playback [SECTION_WINDOW] : ("打开时的窗口尺寸", "Window size on open") | "open size scale 50% 100% 150% 200% fullscreen 窗口尺寸" => Segmented(OPT_OPEN_SIZE);
    RememberWindowSize ("remember_window_size") in Playback [SECTION_WINDOW] : ("记住窗口尺寸", "Remember window size") | "remember window size geometry 记住尺寸" => Toggle;
    ScreenshotDir ("screenshot_dir") in Playback [SECTION_SCREENSHOTS] : ("截图保存目录", "Screenshot folder") | "screenshot folder directory save 截图 目录" => FolderPicker;
    ScreenshotFormat ("screenshot_format") in Playback [SECTION_SCREENSHOTS] : ("截图格式", "Screenshot format") | "png jpeg webp screenshot 截图 格式" => Segmented(OPT_SCREENSHOT_FMT);
    SpeedStep ("speed_step") in Playback @adv [SECTION_PLAYBACK] : ("倍速快捷键步长", "Speed shortcut step") | "speed step rate 倍速 步长" => Segmented(OPT_SPEED_STEP);
    SimultaneousPlayback ("simultaneous_playback") in Playback @adv [SECTION_PLAYBACK] : ("允许多窗口同时播放", "Simultaneous playback across windows") | "multi window parallel simultaneous 多窗口 同时" => Toggle;
    HardwareDecoding ("hardware_decoding") in Playback @adv [SECTION_PLAYBACK] : ("硬件解码", "Hardware decoding")
        desc ("画面花屏时改用软解", "Use software decoding if video shows artifacts")
        | "hwdec 硬解 软解 decoder" => Segmented(OPT_HWDEC);
    ScreenshotSubtitles ("screenshot_subtitles") in Playback @adv [SECTION_SCREENSHOTS] : ("截图包含字幕", "Include subtitles in screenshots") | "screenshot subtitle caption 截图 字幕" => Toggle;
    ScreenshotClipboard ("screenshot_clipboard") in Playback @adv [SECTION_SCREENSHOTS] : ("截图同时复制到剪贴板", "Copy screenshots to clipboard") | "screenshot clipboard copy 剪贴板 复制" => Toggle;
    PhotoDefaultView ("photo_default_view") in Playback @adv [SECTION_PHOTO] : ("默认视图", "Default photo view") | "photo fit 1:1 照片 视图" => Segmented(OPT_PHOTO_VIEW);
    PhotoDblclick ("photo_dblclick") in Playback @adv [SECTION_PHOTO] : ("双击照片", "Double-click photo") | "photo double click 双击 照片" => Segmented(OPT_PHOTO_DBL);
    PhotoFilmstrip ("photo_filmstrip") in Playback @adv [SECTION_PHOTO] : ("底部缩略图条", "Bottom thumbnail filmstrip") | "photo filmstrip thumbnails 缩略图 照片" => Toggle;
    SubLang ("sub_lang") in Tracks [SECTION_SUBTITLES] : ("字幕优先语言", "Preferred subtitle language") | "subtitle slang language 字幕 语言" => Segmented(OPT_SUB_LANG);
    SubFont ("sub_font") in Tracks [SECTION_SUBTITLES] : ("字幕字体", "Subtitle font")
        | "subtitle font 字幕 字体" => FontOnly { placeholder: opt("默认：sans-serif", "Default: sans-serif") };
    SubBorder ("sub_border") in Tracks [SECTION_SUBTITLES] : ("描边粗细", "Outline width") | "subtitle border outline 字幕 描边" => STEPPER_BORDER;
    SubShadow ("sub_shadow") in Tracks [SECTION_SUBTITLES] : ("阴影偏移", "Shadow offset") | "subtitle shadow 字幕 阴影" => STEPPER_BORDER;
    SubBgOpacity ("sub_bg_opacity") in Tracks [SECTION_SUBTITLES] : ("背景不透明度", "Background opacity") | "subtitle background opacity 字幕 背景" => STEPPER_BG_OPACITY;
    AudioPitch ("audio_pitch") in Tracks [SECTION_AUDIO] : ("变速时保持音调", "Preserve pitch when changing speed") | "audio pitch speed 音调 变速" => Toggle;
    AudioPassthrough ("audio_passthrough") in Tracks [SECTION_AUDIO] : ("杜比 / DTS 透传", "Dolby / DTS passthrough")
        desc ("仅为当前窗口的兼容接收器开启。自动设备下次播放会关闭直通。", "Enable only for a compatible receiver in this window. Automatic output disables passthrough on the next load.")
        | "audio passthrough spdif dolby dts ac3 透传 杜比" => Segmented(OPT_PASSTHROUGH);
    AssOverride ("ass_override") in Tracks @adv [SECTION_SUBTITLES] : ("ASS 样式覆盖", "ASS style override")
        desc ("上面的字体和描边是否盖过 ASS 自带样式", "Whether font and outline settings override embedded ASS styles")
        | "subtitle ass ssa override 字幕 覆盖" => Segmented(OPT_ASS_OVERRIDE);
    SecondarySubPos ("secondary_sub_pos") in Tracks @adv [SECTION_SUBTITLES] : ("副字幕位置", "Secondary subtitle position")
        desc ("副字幕独立显示时的垂直位置（0 为默认顶部）", "Vertical position for secondary subtitle (0 uses default)")
        | "secondary subtitle pos 副字幕 位置 第二字幕" => STEPPER_SECONDARY_POS;
    AudioGain ("audio_gain") in Tracks @adv [SECTION_AUDIO] : ("音频增益", "Audio gain") | "audio gain volume db 增益 音量" => STEPPER_DB;
    DownmixNormalize ("downmix_normalize") in Tracks @adv [SECTION_DOWNMIX] : ("平衡混音音量", "Normalize downmix level") | "downmix normalize stereo 混音 平衡" => Toggle;
    DownmixLfe ("downmix_lfe") in Tracks @adv [SECTION_DOWNMIX] : ("混入低音炮声道", "Include LFE channel") | "downmix lfe bass subwoofer 低音炮" => Toggle;
    DownmixCenter ("downmix_center") in Tracks @adv [SECTION_DOWNMIX] : ("中央声道（对白）", "Center channel (dialogue)") | "downmix center dialogue 中央 对白" => STEPPER_DB;
    DownmixSurround ("downmix_surround") in Tracks @adv [SECTION_DOWNMIX] : ("环绕声道", "Surround channels") | "downmix surround 环绕" => STEPPER_DB;
}

macro_rules! subpage_link_entry {
    ($kind:ident in $cat:ident $([$sec:ident])? : ($zh:literal, $en:literal) / ($dzh:literal, $den:literal)) => {
        SubpageLink {
            subpage_kind: SubpageLinkKind::$kind,
            category: Category::$cat,
            section: opt_sec!($($sec)?),
            title: opt($zh, $en),
            desc: Some(opt($dzh, $den)),
        }
    };
}

pub(crate) const GENERAL_SUBPAGE_LINKS: &[SubpageLink] = &[
    subpage_link_entry!(Account in General [SECTION_DATA] : ("账号与本机诊断", "Account & Local Diagnostics") / ("离线运行状态与本机错误记录", "Offline status and local window diagnostics")),
    subpage_link_entry!(Files in General [SECTION_DATA] : ("文件关联与缩略图", "File Associations & Thumbnails") / ("设置系统默认打开方式与说明", "System default player guidance")),
    subpage_link_entry!(Backup in General [SECTION_DATA] : ("备份与还原", "Backup & Restore") / ("导出或还原已校验的资料备份", "Export or restore verified profile archives")),
    subpage_link_entry!(History in General [SECTION_DATA] : ("历史与数据", "History & Data") / ("清除最近打开、播放进度或打开数据文件夹", "Clear recent files, playback positions, or reveal data folder")),
];

pub(crate) const APPEARANCE_PRESETS_LINK: SubpageLink = subpage_link_entry!(
    Presets in Appearance : ("工作区预设", "Workspace Presets") / ("一次切换整套布局和播放设置", "Switch complete layout and playback presets")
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
    TimelineVisibility => (timeline_visibility, 1, ["hover", "always", "hidden"]),
    TimelineStyle => (timeline_style, 0, ["standard", "energy"]),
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
    FineTools => fine_tools, ResumePlayback => resume_playback,
    SingleWindow => single_window, FitWindowToVideo => fit_window_to_video,
    RememberWindowSize => remember_window_size, SimultaneousPlayback => simultaneous_playback,
    ScreenshotSubtitles => screenshot_subtitles, ScreenshotClipboard => screenshot_clipboard,
    PhotoFilmstrip => photo_filmstrip, AudioPitch => audio_pitch,
    DownmixNormalize => downmix_normalize, DownmixLfe => downmix_lfe,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalAction {
    Help,
    Feedback,
    Diagnostics,
}

impl LocalAction {
    pub(super) fn command(self, state: &SettingsState) -> Option<SettingsCommand> {
        match self {
            Self::Help => Some(SettingsCommand::OpenHelp),
            Self::Feedback => Some(SettingsCommand::OpenFeedback),
            Self::Diagnostics => state
                .general
                .local_recording
                .map(|_| SettingsCommand::ExportDiagnostics),
        }
    }
}

const LOCAL_ACTIONS: &[(LocalAction, LocalizedText, &str)] = &[
    (
        LocalAction::Help,
        opt("帮助与入门", "Getting started"),
        "help guide tutorial 引导",
    ),
    (
        LocalAction::Feedback,
        opt("离线反馈", "Offline feedback"),
        "免登录反馈 composer",
    ),
    (
        LocalAction::Diagnostics,
        opt("导出离线诊断包", "Export offline diagnostics"),
        "本机诊断 diagnostic preview",
    ),
];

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
    Local(LocalAction),
    Gestures,
    ShortcutQuery(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SearchHit {
    pub(crate) control_id: String,
    pub(crate) title: String,
    pub(crate) breadcrumb: String,
    pub(crate) target: SearchTarget,
}

#[inline]
fn anchor_pair(b: u8) -> (u8, u8) {
    if b.is_ascii_lowercase() {
        (b, b - 32)
    } else {
        (b, b)
    }
}

#[inline]
fn has_anchor(hb: &[u8], (lo, hi): (u8, u8)) -> bool {
    if lo == hi {
        hb.contains(&lo)
    } else {
        hb.contains(&lo) || hb.contains(&hi)
    }
}

#[inline]
fn bytes_contain_exact(hb: &[u8], nb: &[u8]) -> bool {
    match nb.len() {
        0 => true,
        1 => hb.contains(&nb[0]),
        n if hb.len() < n => false,
        n => {
            let (first, last, mid, end) = (nb[0], nb[n - 1], &nb[1..n - 1], hb.len() - n);
            let mut i = 0;
            while i <= end {
                if hb[i + n - 1] == last && hb[i] == first && &hb[i + 1..i + n - 1] == mid {
                    return true;
                }
                i += 1;
            }
            false
        }
    }
}

#[inline]
fn bytes_contain_ascii_ci(hb: &[u8], nb: &[u8]) -> bool {
    let Some((&last, _)) = nb.split_last() else {
        return true;
    };
    hb.windows(nb.len())
        .any(|w| w[nb.len() - 1].eq_ignore_ascii_case(&last) && w.eq_ignore_ascii_case(nb))
}

pub(in crate::ui) struct QueryTerm {
    lower: String,
    needle: CaseInsensitiveNeedle,
    lower_ascii: bool,
    caseless: bool,
    has_k: bool,
    ends_with_i: bool,
    a1: Option<(u8, u8)>,
    a2: Option<(u8, u8)>,
}

impl QueryTerm {
    fn new(raw: &str) -> Self {
        let lower = if raw.is_ascii() {
            raw.to_ascii_lowercase()
        } else {
            raw.to_lowercase()
        };
        let lower_ascii = lower.is_ascii();
        let caseless = !lower.is_empty()
            && (lower
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_punctuation())
                || lower
                    .chars()
                    .all(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)));
        // Across all 1,112,064 Unicode scalars, only U+212A ('K' -> "k") and
        // U+0130 ('İ' -> "i\u{307}") introduce ASCII bytes under to_lowercase().
        let nb = lower.as_bytes();
        let has_k = lower_ascii && nb.contains(&b'k');
        let ends_with_i = lower_ascii && nb.last() == Some(&b'i');
        let safe_ascii = |b: u8| b < 0x80 && b != b'k' && b != b'i';
        let mut pick = [None; 2];
        let mut n = 0usize;
        if caseless && !lower_ascii {
            for &b in [nb.last(), nb.get(nb.len() / 2), nb.first()]
                .into_iter()
                .flatten()
            {
                let p = (b, b);
                if !pick[..n].contains(&Some(p)) {
                    pick[n] = Some(p);
                    n += 1;
                    if n == 2 {
                        break;
                    }
                }
            }
        } else {
            for b in nb
                .iter()
                .rev()
                .copied()
                .filter(|&b| safe_ascii(b) && !b.is_ascii_alphanumeric())
                .chain(nb.iter().rev().copied().filter(|b| b.is_ascii_digit()))
                .chain(nb.iter().rev().copied().filter(|&b| safe_ascii(b)))
                .chain(nb.iter().copied().filter(|&b| safe_ascii(b)))
            {
                let p = anchor_pair(b);
                if !pick[..n].contains(&Some(p)) {
                    pick[n] = Some(p);
                    n += 1;
                    if n == 2 {
                        break;
                    }
                }
            }
        }
        let needle = CaseInsensitiveNeedle::from_lowercased(lower.clone());
        Self {
            lower,
            needle,
            lower_ascii,
            caseless,
            has_k,
            ends_with_i,
            a1: pick[0],
            a2: pick[1],
        }
    }

    #[inline]
    pub(in crate::ui) fn lower(&self) -> &str {
        &self.lower
    }

    #[inline]
    pub(in crate::ui) fn lower_is_ascii(&self) -> bool {
        self.lower_ascii
    }

    #[inline]
    pub(in crate::ui) fn matches(&self, haystack: &str) -> bool {
        let (hb, nb) = (haystack.as_bytes(), self.lower.as_bytes());
        if (self.lower_ascii || self.caseless) && hb.len() < nb.len() {
            return false;
        }
        if !self.lower_ascii && haystack.is_ascii() {
            return false;
        }
        if let Some(a) = self.a1
            && !has_anchor(hb, a)
        {
            return false;
        }
        if let Some(a) = self.a2
            && !has_anchor(hb, a)
        {
            return false;
        }
        if self.caseless {
            return bytes_contain_exact(hb, nb);
        }
        if self.lower_ascii {
            if bytes_contain_ascii_ci(hb, nb) {
                return true;
            }
            if haystack.is_ascii()
                || !((self.has_k && haystack.contains('K'))
                    || (self.ends_with_i && haystack.contains('İ')))
            {
                return false;
            }
            return self.needle.matches(haystack);
        }
        bytes_contain_exact(hb, nb) || self.needle.matches(haystack)
    }

    #[inline]
    pub(in crate::ui) fn find_in(&self, haystack: &str) -> Option<usize> {
        if self.caseless {
            return haystack.find(&self.lower);
        }
        let (hb, nb) = (haystack.as_bytes(), self.lower.as_bytes());
        if self.lower_ascii
            && self.matches(haystack)
            && let Some(pos) = hb
                .windows(nb.len())
                .position(|w| w.eq_ignore_ascii_case(nb))
        {
            return Some(pos);
        }
        self.matches(haystack)
            .then(|| {
                self.needle
                    .match_ranges(haystack)
                    .into_iter()
                    .next()
                    .map(|r| r.start)
            })
            .flatten()
    }
}

pub(in crate::ui) struct QueryTerms {
    terms: Vec<QueryTerm>,
}

impl QueryTerms {
    pub(in crate::ui) fn parse(query: &str) -> Self {
        let mut terms: Vec<QueryTerm> = query.split_whitespace().map(QueryTerm::new).collect();
        if terms.len() > 1 {
            terms.sort_by_key(|t| {
                let has_alpha = t.lower.bytes().any(|b| b.is_ascii_lowercase());
                (!t.caseless, has_alpha, usize::MAX - t.lower.len())
            });
        }
        Self { terms }
    }

    #[inline]
    pub(in crate::ui) fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    #[inline]
    pub(in crate::ui) fn all(&self, mut pred: impl FnMut(&QueryTerm) -> bool) -> bool {
        self.terms.iter().all(&mut pred)
    }

    #[inline]
    fn kw_mask(&self, kw: &str) -> u64 {
        self.terms.iter().enumerate().fold(0u64, |acc, (i, t)| {
            if i < 64 && t.matches(kw) {
                acc | (1u64 << i)
            } else {
                acc
            }
        })
    }

    #[inline]
    fn all_with_mask(&self, mask: u64, mut pred: impl FnMut(&QueryTerm) -> bool) -> bool {
        self.terms
            .iter()
            .enumerate()
            .all(|(i, t)| (i < 64 && (mask & (1u64 << i)) != 0) || pred(t))
    }
}

#[cfg(test)]
#[inline]
pub(in crate::ui) fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    needle_lower.is_empty() || QueryTerm::new(needle_lower).matches(haystack)
}

/// Guaranteed UTF-8 char-boundary match span in `haystack` for `needle_lower`.
#[cfg(test)]
pub(in crate::ui) fn highlight_range_utf8(
    haystack: &str,
    needle_lower: &str,
) -> Option<Range<usize>> {
    if needle_lower.is_empty() {
        return Some(0..0);
    }
    CaseInsensitiveNeedle::new(needle_lower)
        .match_ranges(haystack)
        .into_iter()
        .next()
}

#[inline]
fn any_term(fields: &[&str], term: &QueryTerm) -> bool {
    fields.iter().any(|&s| term.matches(s))
}

#[inline]
fn loc_term(loc: LocalizedText, term: &QueryTerm) -> bool {
    term.matches(loc.zh) || term.matches(loc.en)
}

fn setting_matches_term(spec: &SettingSpec, term: &QueryTerm) -> bool {
    loc_term(spec.title, term)
        || term.matches(spec.keywords)
        || spec.desc.is_some_and(|d| loc_term(d, term))
        || spec.section.is_some_and(|s| loc_term(s, term))
        || matches!(spec.kind, ControlKind::Segmented(opts) if opts.iter().any(|&o| loc_term(o, term)))
}

fn theme_matches_term(term: &QueryTerm) -> bool {
    any_term(&["主题", "theme"], term)
        || builtin_themes()
            .iter()
            .any(|i| any_term(&[i.id, i.zh, i.en, i.desc_zh, i.desc_en], term))
}

#[inline]
pub(crate) fn shortcut_row_matches_terms(row: &ShortcutRow, terms: &QueryTerms) -> bool {
    terms.all(|term| {
        term.matches(&row.label_zh)
            || term.matches(&row.label_en)
            || row.keys.iter().any(|k| term.matches(k))
    })
}

pub(crate) fn shortcut_row_matches(row: &ShortcutRow, query: &str) -> bool {
    let terms = QueryTerms::parse(query);
    terms.is_empty() || shortcut_row_matches_terms(row, &terms)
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
    let terms = QueryTerms::parse(query);
    if terms.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let mut push = |control_id: String, title: String, breadcrumb: String, target| {
        hits.push(SearchHit {
            control_id,
            title,
            breadcrumb,
            target,
        });
    };

    for &(action, title, aliases) in LOCAL_ACTIONS {
        if action.command(state).is_some()
            && terms.all(|term| loc_term(title, term) || term.matches(aliases))
        {
            push(
                format!("settings-hit-local-{action:?}"),
                title.get(english).into(),
                Category::About.label(english).into(),
                SearchTarget::Local(action),
            );
        }
    }

    if terms.all(theme_matches_term)
        || state
            .plugin_themes
            .iter()
            .any(|pt| terms.all(|t| any_term(&[&pt.label, pt.owner.id(), "主题", "theme"], t)))
    {
        push(
            "settings-hit-theme".into(),
            super::tr(english, "主题", "Theme").to_owned(),
            breadcrumb(Category::Appearance, false, english),
            SearchTarget::Setting {
                id: SettingId::Theme,
                category: Category::Appearance,
                advanced: false,
            },
        );
    }

    for spec in SETTINGS {
        if terms.all(|t| setting_matches_term(spec, t)) {
            push(
                format!("settings-hit-{}", spec.id.id()),
                spec.title.get(english).to_owned(),
                breadcrumb(spec.category, spec.advanced, english),
                SearchTarget::Setting {
                    id: spec.id,
                    category: spec.category,
                    advanced: spec.advanced,
                },
            );
        }
    }

    for link in GENERAL_SUBPAGE_LINKS
        .iter()
        .chain(std::iter::once(&APPEARANCE_PRESETS_LINK))
    {
        if terms.all(|t| loc_term(link.title, t) || link.desc.is_some_and(|d| loc_term(d, t))) {
            let sub = link.subpage_kind.to_subpage();
            push(
                format!("settings-hit-{}", link.subpage_kind.id()),
                link.title.get(english).to_owned(),
                format!(
                    "{} › {}",
                    link.category.label(english),
                    sub.label(english, &state.plugins.plugins)
                ),
                SearchTarget::Subpage {
                    category: link.category,
                    subpage: sub,
                },
            );
        }
    }

    let gesture_mask = terms.kw_mask("鼠标 手势 mouse gesture wheel");
    for g in &state.gestures {
        if terms.all_with_mask(gesture_mask, |t| {
            t.matches(&g.label_zh) || t.matches(&g.label_en)
        }) {
            push(
                format!("settings-hit-gesture-{}-{}", g.content, g.slot),
                super::tr(english, &g.label_zh, &g.label_en).to_owned(),
                format!(
                    "{} › {}",
                    Category::Playback.label(english),
                    super::tr(english, "高级 › 鼠标与手势", "Advanced › Mouse & Gestures")
                ),
                SearchTarget::Gestures,
            );
        }
    }

    let shortcuts_crumb = Category::Shortcuts.label(english);
    for row in &state.shortcuts.rows {
        if shortcut_row_matches_terms(row, &terms) {
            let title = super::tr(english, &row.label_zh, &row.label_en).to_owned();
            push(
                format!("settings-hit-key-{}-{}", state.shortcuts.scope, row.id),
                title.clone(),
                shortcuts_crumb.to_owned(),
                SearchTarget::ShortcutQuery(title),
            );
        }
    }

    let plugins_crumb = Category::Plugins.label(english);
    let plugin_mask = terms.kw_mask("插件 plugin");
    for p in &state.plugins.plugins {
        if terms.all_with_mask(plugin_mask, |t| t.matches(&p.name) || t.matches(&p.summary)) {
            push(
                format!("settings-hit-plugin-{}", p.id),
                p.name.clone(),
                plugins_crumb.to_owned(),
                SearchTarget::Subpage {
                    category: Category::Plugins,
                    subpage: Subpage::PluginDetail(p.id.clone()),
                },
            );
        }
    }

    let about_crumb = Category::About.label(english);
    let about_mask = terms.kw_mask("关于 版本 about version");
    for link in &state.about.links {
        if terms.all_with_mask(about_mask, |t| {
            any_term(
                &[&link.label_zh, &link.label_en, &link.desc_zh, &link.desc_en],
                t,
            )
        }) {
            push(
                format!("settings-hit-link-{}", link.id),
                super::tr(english, &link.label_zh, &link.label_en).to_owned(),
                about_crumb.to_owned(),
                SearchTarget::Category(Category::About),
            );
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
