//! Centralized bilingual (`zh-Hans` / `en`) copy for Settings -> Playback,
//! Subtitles & Audio, and Photo View tabs.

use iris_core::locale::UiLocale;
use iris_core::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, DeinterlaceMode, HoldSpeedBoostRate, Hwdec,
    MouseAction, OnEof, PhotoDefault, ScreenshotFormat, SideButtonsMode, SubLang, VideoWheel,
    WheelAction,
};

use crate::ui::state::{PlaybackView, TracksView};

// ── Playback tab ──────────────────────────────────────────────────────────────

pub(in crate::ui) const fn playback_view_label(loc: UiLocale, view: PlaybackView) -> &'static str {
    match view {
        PlaybackView::Video => loc.pick("视频播放", "Video"),
        PlaybackView::Gestures => loc.pick("鼠标与手势", "Mouse & Gestures"),
        PlaybackView::Photo => loc.pick("照片浏览", "Photo View"),
    }
}

pub(in crate::ui) const fn tracks_view_label(loc: UiLocale, view: TracksView) -> &'static str {
    match view {
        TracksView::Subtitles => loc.pick("字幕", "Subtitles"),
        TracksView::Audio => loc.pick("音频", "Audio"),
    }
}

l10n! {
    pub(in crate::ui), {
        video_playback_section => ("播放行为", "Playback");
        video_equalizer_section => ("画面均衡器", "Video Equalizer");
        video_equalizer_hint => ("对所有视频生效", "Applies to all videos");
        folder_skip_title => ("按文件夹跳过片头与片尾", "Skip Intro and Outro by Folder");
    }
}

pub(in crate::ui) fn folder_skip_value(loc: UiLocale, seconds: u16) -> String {
    if seconds == 0 {
        loc.pick("关闭", "Off").to_owned()
    } else {
        format!("{seconds}{}", loc.pick(" 秒", "s"))
    }
}

pub(in crate::ui) const fn folder_skip_unavailable(loc: UiLocale, private: bool) -> &'static str {
    if private {
        loc.pick("隐私模式下停用", "Disabled in private mode")
    } else {
        loc.pick(
            "先打开一个本地视频，再为它的文件夹设置",
            "Open a local video to set this for its folder",
        )
    }
}

l10n! {
    pub(in crate::ui), {
        folder_skip_blocked => ("无法读取此设置，已保留原文件。", "Could not read these settings. The original file is unchanged.");
        folder_skip_save_failed => ("未能保存，请检查当前文件夹和设置文件。", "Could not save. Check the current folder and settings file.");
    }
}

pub(in crate::ui) const fn folder_skip_copy(
    loc: UiLocale,
    intro: bool,
) -> (&'static str, &'static str) {
    if intro {
        (
            loc.pick("跳过片头", "Skip Intro"),
            loc.pick(
                "下次打开时生效；续播位置更靠后时从续播位置开始",
                "Applies on next open, unless your resume point is later",
            ),
        )
    } else {
        (
            loc.pick("跳过片尾", "Skip Outro"),
            loc.pick(
                "到片尾时按播放模式结束或播下一个",
                "At the outro, stops or plays next per the playback mode",
            ),
        )
    }
}

l10n! {
    pub(in crate::ui), {
        video_decoding_section => ("解码与画面", "Decoding");
        video_screenshots_section => ("截图", "Screenshots");
    }
}

pub(in crate::ui) const fn mouse_action_options(loc: UiLocale) -> [(&'static str, MouseAction); 7] {
    [
        (
            loc.pick("全屏", "Fullscreen"),
            MouseAction::ToggleFullscreen,
        ),
        (
            loc.pick("播放暂停", "Play / Pause"),
            MouseAction::TogglePlayback,
        ),
        (loc.pick("静音", "Mute"), MouseAction::ToggleMute),
        (loc.pick("置顶", "Pin"), MouseAction::ToggleAlwaysOnTop),
        (loc.pick("命令面板", "Palette"), MouseAction::OpenPalette),
        (loc.pick("打开文件", "Open File"), MouseAction::OpenFile),
        (loc.pick("无", "None"), MouseAction::None),
    ]
}

pub(in crate::ui) const fn on_eof_label(loc: UiLocale, mode: OnEof) -> &'static str {
    match mode {
        OnEof::Pause => loc.pick("播完暂停", "Pause at End"),
        OnEof::Next => loc.pick("顺序连播", "Play Next"),
        OnEof::RepeatAll => loc.pick("列表循环", "Repeat All"),
        OnEof::Loop => loc.pick("单曲循环", "Repeat One"),
        OnEof::Shuffle => loc.pick("随机循环", "Shuffle"),
    }
}

pub(in crate::ui) const fn on_eof_options(loc: UiLocale) -> [(&'static str, OnEof); 5] {
    [
        (on_eof_label(loc, OnEof::Pause), OnEof::Pause),
        (on_eof_label(loc, OnEof::Next), OnEof::Next),
        (on_eof_label(loc, OnEof::RepeatAll), OnEof::RepeatAll),
        (on_eof_label(loc, OnEof::Loop), OnEof::Loop),
        (on_eof_label(loc, OnEof::Shuffle), OnEof::Shuffle),
    ]
}

pub(in crate::ui) const fn video_wheel_options(loc: UiLocale) -> [(&'static str, VideoWheel); 4] {
    [
        (loc.pick("音量", "Volume"), VideoWheel::Volume),
        (loc.pick("快进退", "Seek"), VideoWheel::Seek),
        (loc.pick("倍速", "Speed"), VideoWheel::Speed),
        (loc.pick("无", "None"), VideoWheel::None),
    ]
}

pub(in crate::ui) const fn ctrl_wheel_options(loc: UiLocale) -> [(&'static str, WheelAction); 5] {
    [
        (loc.pick("缩放", "Zoom"), WheelAction::Zoom),
        (loc.pick("音量", "Volume"), WheelAction::Volume),
        (loc.pick("快进退", "Seek"), WheelAction::Seek),
        (loc.pick("倍速", "Speed"), WheelAction::Speed),
        (loc.pick("无", "None"), WheelAction::None),
    ]
}

pub(in crate::ui) const fn shift_wheel_options(loc: UiLocale) -> [(&'static str, WheelAction); 5] {
    [
        (loc.pick("快进退", "Seek"), WheelAction::Seek),
        (loc.pick("音量", "Volume"), WheelAction::Volume),
        (loc.pick("倍速", "Speed"), WheelAction::Speed),
        (loc.pick("缩放", "Zoom"), WheelAction::Zoom),
        (loc.pick("无", "None"), WheelAction::None),
    ]
}

pub(in crate::ui) const fn side_buttons_options(
    loc: UiLocale,
) -> [(&'static str, SideButtonsMode); 4] {
    [
        (
            loc.pick("切换上下项", "Prev / Next"),
            SideButtonsMode::MediaPrevNext,
        ),
        (loc.pick("快进退", "Seek"), SideButtonsMode::SeekStep),
        (loc.pick("调节音量", "Volume"), SideButtonsMode::VolumeStep),
        (loc.pick("无", "None"), SideButtonsMode::None),
    ]
}

pub(in crate::ui) const fn hwdec_options(loc: UiLocale) -> [(&'static str, Hwdec); 2] {
    [
        (loc.pick("自动安全", "Auto Safe"), Hwdec::AutoSafe),
        (loc.pick("软解", "Software"), Hwdec::Off),
    ]
}

pub(in crate::ui) const fn deinterlace_options(
    loc: UiLocale,
) -> [(&'static str, DeinterlaceMode); 3] {
    [
        (
            iris_app::deinterlace_label(loc, DeinterlaceMode::Auto),
            DeinterlaceMode::Auto,
        ),
        (
            iris_app::deinterlace_label(loc, DeinterlaceMode::Yes),
            DeinterlaceMode::Yes,
        ),
        (
            iris_app::deinterlace_label(loc, DeinterlaceMode::No),
            DeinterlaceMode::No,
        ),
    ]
}

pub(in crate::ui) const fn screenshot_format_options() -> [(&'static str, ScreenshotFormat); 3] {
    [
        ("PNG", ScreenshotFormat::Png),
        ("JPEG", ScreenshotFormat::Jpg),
        ("WebP", ScreenshotFormat::Webp),
    ]
}

pub(in crate::ui) fn screenshot_dir_desc(loc: UiLocale, dir: &str, is_macos: bool) -> String {
    if dir.is_empty() {
        if is_macos {
            loc.pick("桌面", "Desktop")
        } else {
            loc.pick("图片文件夹", "Pictures")
        }
        .to_owned()
    } else {
        dir.to_owned()
    }
}

pub(in crate::ui) const fn on_eof_title(loc: UiLocale) -> &'static str {
    loc.pick("播完后行为", "End-of-File Action")
}

pub(in crate::ui) const fn seek_step_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("方向键跳转步长", "Arrow Key Seek Step"),
        loc.pick(
            "大幅跳转为 6 倍，15 到 120 秒之间",
            "Large seeks are 6×, between 15 and 120 s",
        ),
    )
}

pub(in crate::ui) const fn single_click_pause_title(loc: UiLocale) -> &'static str {
    loc.pick("单击画面暂停 / 播放", "Single-Click to Play / Pause")
}

pub(in crate::ui) const fn video_wheel_title(loc: UiLocale) -> &'static str {
    loc.pick("视频画面滚轮行为", "Video Canvas Scroll Wheel")
}

pub(in crate::ui) const fn ctrl_wheel_title(loc: UiLocale, is_macos: bool) -> &'static str {
    if is_macos {
        loc.pick("⌘ + 滚轮", "⌘ + Scroll")
    } else {
        loc.pick("Ctrl + 滚轮", "Ctrl + Scroll")
    }
}

pub(in crate::ui) const fn shift_wheel_title(loc: UiLocale) -> &'static str {
    loc.pick("Shift + 滚轮", "Shift + Scroll")
}

pub(in crate::ui) const fn video_dbl_title(loc: UiLocale) -> &'static str {
    loc.pick("视频画面双击", "Video Canvas Double-Click")
}

pub(in crate::ui) const fn middle_click_title(loc: UiLocale) -> &'static str {
    loc.pick("鼠标中键点击", "Middle Mouse Click")
}

pub(in crate::ui) const fn side_buttons_title(loc: UiLocale) -> &'static str {
    loc.pick(
        "鼠标侧键（后退 / 前进）",
        "Mouse Side Buttons (Back / Forward)",
    )
}

pub(in crate::ui) const fn hwdec_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("硬件解码", "Hardware Decoding"),
        loc.pick(
            "画面花屏时换成软解",
            "Switch to software if the picture looks corrupted",
        ),
    )
}

pub(in crate::ui) const fn deinterlace_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("去隔行", "Deinterlace"),
        loc.pick(
            "消除老电视录像画面里的横纹",
            "Removes the comb lines in old TV recordings",
        ),
    )
}

pub(in crate::ui) const fn resume_playback_title(loc: UiLocale) -> &'static str {
    loc.pick("记住播放进度", "Resume Playback")
}

pub(in crate::ui) const fn simultaneous_playback_copy(
    loc: UiLocale,
) -> (&'static str, &'static str) {
    (
        loc.pick(
            "允许多窗口同时播放",
            "Allow Simultaneous Multi-Window Playback",
        ),
        loc.pick(
            "关闭时，一个窗口开始播放，其他窗口会暂停",
            "When off, playing in one window pauses the others",
        ),
    )
}

pub(in crate::ui) const fn remember_speed_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("启动时恢复倍速", "Remember Playback Speed"),
        loc.pick(
            "关闭时每次启动都是 1×",
            "When off, every launch starts at 1×",
        ),
    )
}

pub(in crate::ui) const fn hold_right_speed_boost_copy(
    loc: UiLocale,
) -> (&'static str, &'static str) {
    (
        loc.pick("长按 → 临时倍速", "Hold Right Arrow for Temporary Speed"),
        loc.pick(
            "松开恢复原速；短按仍是快进",
            "Release to restore; a short tap still seeks",
        ),
    )
}

pub(in crate::ui) const fn hold_speed_boost_rate_title(loc: UiLocale) -> &'static str {
    loc.pick("长按倍速倍率", "Hold Speed Boost Rate")
}

pub(in crate::ui) const fn hold_speed_boost_rate_options() -> [(&'static str, HoldSpeedBoostRate); 3]
{
    [
        (HoldSpeedBoostRate::Two.label(), HoldSpeedBoostRate::Two),
        (
            HoldSpeedBoostRate::TwoPointFive.label(),
            HoldSpeedBoostRate::TwoPointFive,
        ),
        (HoldSpeedBoostRate::Three.label(), HoldSpeedBoostRate::Three),
    ]
}

pub(in crate::ui) const fn screenshot_subs_title(loc: UiLocale) -> &'static str {
    loc.pick("截图包含字幕", "Include Subtitles in Screenshots")
}

pub(in crate::ui) const fn screenshot_copy_clipboard_title(loc: UiLocale) -> &'static str {
    loc.pick("截图同时复制到剪贴板", "Copy screenshot to clipboard")
}

pub(in crate::ui) const fn screenshot_copy_clipboard_privacy_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "隐私模式下只保存，不复制",
        "Privacy Mode is on: saved, not copied",
    )
}

pub(in crate::ui) const fn screenshot_format_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("截图保存格式", "Screenshot Format"),
        loc.pick(
            "PNG 无损，JPEG 和 WebP 体积更小",
            "PNG is lossless; JPEG and WebP are smaller",
        ),
    )
}

l10n! {
    pub(in crate::ui), {
        screenshot_dir_title => ("截图保存目录", "Screenshot Folder");
        choose_folder_btn => ("选择目录", "Choose Folder");
        shot_dir_reset_toast => ("已恢复默认截图目录", "Restored default screenshot folder");

        // ── Subtitles & Audio tab ─────────────────────────────────────────────────────
        sub_font_applied_toast => ("已应用字幕字体", "Applied subtitle font");
        sub_style_section_label => ("字幕样式", "Subtitle Styling");
        reset_sub_style_all_btn => ("重置全部样式", "Reset All Styles");
        sub_style_reset_toast => ("已恢复默认字幕样式", "Restored default subtitle styling");
    }
}

pub(in crate::ui) const fn sub_font_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("字幕字体", "Subtitle Font"),
        loc.pick(
            "填写已安装的字体名，留空用默认字体",
            "Enter an installed font, or leave blank for the default",
        ),
    )
}

l10n!(pub(in crate::ui) sub_font_reset_toast => ("已恢复默认字幕字体", "Restored default subtitle font"););

pub(in crate::ui) const fn sub_font_placeholder(loc: UiLocale) -> &'static str {
    if crate::platform::IS_MACOS {
        loc.pick(
            "默认：sans-serif（例如 PingFang SC / Noto Sans CJK SC）",
            "Default: sans-serif (e.g. Inter / Noto Sans)",
        )
    } else {
        loc.pick(
            "默认：sans-serif（例如 Microsoft YaHei / Noto Sans CJK SC）",
            "Default: sans-serif (e.g. Inter / Noto Sans)",
        )
    }
}

pub(in crate::ui) const fn sub_border_title(loc: UiLocale) -> &'static str {
    loc.pick("字幕描边粗细", "Subtitle Outline Width")
}

pub(in crate::ui) const fn sub_shadow_title(loc: UiLocale) -> &'static str {
    loc.pick("字幕阴影偏移", "Subtitle Shadow Offset")
}

pub(in crate::ui) const fn sub_back_opacity_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("字幕背景不透明度", "Subtitle Background Opacity"),
        loc.pick(
            "给字幕加黑底，亮画面上更清楚",
            "Adds a dark backdrop, easier to read on bright scenes",
        ),
    )
}

pub(in crate::ui) const fn sub_ass_override_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("ASS 特效样式覆盖", "ASS Style Override"),
        loc.pick(
            "让上面的字体和样式也作用于 ASS 字幕",
            "Lets the font and styles above apply to ASS subtitles",
        ),
    )
}

pub(in crate::ui) const fn ass_override_options(loc: UiLocale) -> [(&'static str, AssOverride); 4] {
    [
        (loc.pick("保持原样", "Original"), AssOverride::No),
        (loc.pick("仅缩放", "Scale Only"), AssOverride::Scale),
        (loc.pick("覆盖样式", "Force Style"), AssOverride::Force),
        (loc.pick("去除特效", "Strip All"), AssOverride::Strip),
    ]
}

l10n!(pub(in crate::ui) audio_processing_section => ("音频处理", "Audio Processing"););

pub(in crate::ui) const fn audio_channels_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("声道输出", "Audio Channels"),
        loc.pick(
            "用耳机或双音箱时选立体声",
            "Choose Stereo for headphones or two speakers",
        ),
    )
}

pub(in crate::ui) const fn audio_channels_options(
    loc: UiLocale,
) -> [(&'static str, AudioChannelsMode); 3] {
    [
        (
            loc.pick("自动安全", "Auto Safe"),
            AudioChannelsMode::AutoSafe,
        ),
        (
            iris_app::audio_channels_label(loc, AudioChannelsMode::Stereo),
            AudioChannelsMode::Stereo,
        ),
        (
            iris_app::audio_channels_label(loc, AudioChannelsMode::Mono),
            AudioChannelsMode::Mono,
        ),
    ]
}

pub(in crate::ui) const fn audio_eq_title(loc: UiLocale) -> &'static str {
    loc.pick("音效均衡预设", "Audio EQ Preset")
}

pub(in crate::ui) const fn audio_eq_options(loc: UiLocale) -> [(&'static str, AudioEqPreset); 5] {
    [
        (
            iris_app::audio_eq_preset_label(loc, AudioEqPreset::Flat),
            AudioEqPreset::Flat,
        ),
        (
            iris_app::audio_eq_preset_label(loc, AudioEqPreset::Voice),
            AudioEqPreset::Voice,
        ),
        (
            iris_app::audio_eq_preset_label(loc, AudioEqPreset::BassBoost),
            AudioEqPreset::BassBoost,
        ),
        (
            iris_app::audio_eq_preset_label(loc, AudioEqPreset::Cinema),
            AudioEqPreset::Cinema,
        ),
        (loc.pick("夜间响度", "Late Night"), AudioEqPreset::LateNight),
    ]
}

pub(in crate::ui) const fn sub_lang_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("字幕优先语言", "Preferred Subtitle Language"),
        loc.pick(
            "有多条字幕时先选这种语言",
            "Picked first when a video has several subtitle tracks",
        ),
    )
}

pub(in crate::ui) const fn sub_lang_options(loc: UiLocale) -> [(&'static str, SubLang); 4] {
    [
        (loc.pick("简中", "ZH-Hans"), SubLang::ZhHans),
        (loc.pick("繁中", "ZH-Hant"), SubLang::ZhHant),
        (loc.pick("英文", "English"), SubLang::En),
        (loc.pick("自动", "Auto"), SubLang::Auto),
    ]
}

pub(in crate::ui) const fn sub_scale_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("字幕字号缩放", "Subtitle Scale"),
        loc.pick(
            "图片字幕不能缩放；ASS 字幕要先在「ASS 特效样式覆盖」里选「仅缩放」或「覆盖样式」",
            "Not for image subtitles. For ASS, first pick Scale Only or Force Style under ASS Style Override",
        ),
    )
}

pub(in crate::ui) const fn sub_pos_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("字幕垂直位置", "Subtitle Vertical Position"),
        loc.pick(
            "超过 100% 会移到画面下方的黑边；图片字幕不能移动，ASS 字幕要先开启样式覆盖",
            "Above 100% moves into the lower black bar. Not for image subtitles; ASS needs style override",
        ),
    )
}

pub(in crate::ui) const fn volume_boost_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("音量增益放大至 200%", "Boost Volume Up to 200%"),
        loc.pick(
            "片源声音太小时用；超过 100% 可能失真",
            "For quiet videos; above 100% may distort",
        ),
    )
}

pub(in crate::ui) const fn pitch_correction_title(loc: UiLocale) -> &'static str {
    loc.pick("变速不变调", "Keep Pitch When Changing Speed")
}

pub(in crate::ui) const fn audio_device_title(loc: UiLocale) -> &'static str {
    loc.pick("默认音频输出设备", "Default Audio Output Device")
}

pub(in crate::ui) fn audio_device_toast(loc: UiLocale, device: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("音频输出 · {device}"),
        UiLocale::En => format!("Audio Output · {device}"),
    }
}

// ── Photo View tab ────────────────────────────────────────────────────────────

pub(in crate::ui) const fn photo_default_title(loc: UiLocale) -> &'static str {
    loc.pick("照片默认视图", "Default Photo View")
}

pub(in crate::ui) const fn photo_default_options(
    loc: UiLocale,
) -> [(&'static str, PhotoDefault); 2] {
    [
        (loc.pick("适应窗口", "Fit to Window"), PhotoDefault::Fit),
        (loc.pick("原始 1:1", "Actual 1:1"), PhotoDefault::Actual),
    ]
}

pub(in crate::ui) const fn photo_dbl_title(loc: UiLocale) -> &'static str {
    loc.pick("看图双击行为", "Photo Double-Click Action")
}

pub(in crate::ui) const fn photo_dbl_options(loc: UiLocale) -> [(&'static str, bool); 2] {
    [
        (loc.pick("切换 1:1", "Toggle 1:1"), true),
        (loc.pick("跟随视频", "Use Video Setting"), false),
    ]
}

pub(in crate::ui) const fn photo_filmstrip_title(loc: UiLocale) -> &'static str {
    loc.pick("照片底部缩略图条", "Bottom Photo Filmstrip")
}
