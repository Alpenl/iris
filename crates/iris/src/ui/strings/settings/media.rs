//! Centralized bilingual (`zh-Hans` / `en`) copy for Settings -> Playback,
//! Subtitles & Audio, and Photo View tabs.

use iris_core::locale::UiLocale;
use iris_core::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, AudioPassthroughMode, HoldSpeedBoostRate, Hwdec,
    MouseAction, OnEof, PhotoDefault, ScreenshotFormat, SideButtonsMode, SpeedStep, SubLang,
    VideoWheel, WheelAction,
};

pub(in crate::ui) fn hold_right_speed_boost_copy(loc: UiLocale, keys: &str) -> (String, String) {
    if keys.is_empty() {
        return (
            loc.pick("长按快进键临时倍速", "Hold Seek Forward to Boost")
                .into(),
            loc.pick(
                "请先在快捷键设置中为快进绑定一个不带修饰键的按键。",
                "Assign an unmodified key to Seek Forward in Shortcuts first.",
            )
            .into(),
        );
    }
    match loc {
        UiLocale::ZhHans => (
            format!("长按 {keys} 临时倍速"),
            "长按 0.3 秒加速，松开恢复。".to_owned(),
        ),
        UiLocale::En => (
            format!("Hold {keys} to Boost"),
            "Hold for 0.3s and release to restore the previous speed.".to_owned(),
        ),
    }
}

// ── Playback tab ──────────────────────────────────────────────────────────────

l10n! {
    pub(in crate::ui), {
        off_label => ("关", "Off");
        mouse_section => ("鼠标与手势", "Mouse & Gestures");
        photos_section => ("照片", "Photos");
        panel_controls_hint => ("播放时，在字幕和音轨面板调整字号、位置、第二字幕、声道和输出设备。", "During playback, use Subtitles and Audio for size, position, second subtitles, channels and output devices.");
        downmix_section => ("多声道转立体声", "Downmix to Stereo");
    }
}

l10n! {
    pub(in crate::ui), {
        video_playback_section => ("播放行为", "Playback");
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
            "打开本地视频后，可为它所在的文件夹设置跳过秒数。",
            "Open a local video to set skip times for its folder.",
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
                "下次打开视频时生效，保留更靠后的续播进度。",
                "On next open, a later resume point takes priority.",
            ),
        )
    } else {
        (
            loc.pick("跳过片尾", "Skip Outro"),
            loc.pick(
                "正常播放到片尾时，按播放模式结束或连播。",
                "When playback reaches the outro, follow the selected end mode.",
            ),
        )
    }
}

l10n! {
    pub(in crate::ui), {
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
        OnEof::Next => loc.pick("播完放下一个", "Play Next"),
        OnEof::RepeatAll => loc.pick("列表循环", "Repeat All"),
        OnEof::Loop => loc.pick("单曲循环", "Repeat One"),
        OnEof::Shuffle => loc.pick("随机循环", "Shuffle"),
    }
}

pub(in crate::ui) fn on_eof_options(loc: UiLocale) -> [(&'static str, OnEof); 5] {
    OnEof::ALL.map(|value| (on_eof_label(loc, value), value))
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
        (loc.pick("自动", "Auto"), Hwdec::AutoSafe),
        (loc.pick("软解", "Software"), Hwdec::Off),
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
            loc.pick(
                "当前：系统默认目录（桌面 / Desktop）",
                "Current: System default folder (Desktop)",
            )
        } else {
            loc.pick(
                "当前：系统默认目录（图片 / Pictures）",
                "Current: System default folder (Pictures)",
            )
        }
        .to_owned()
    } else {
        match loc {
            UiLocale::ZhHans => format!("当前：{dir}"),
            UiLocale::En => format!("Current: {dir}"),
        }
    }
}

pub(in crate::ui) const fn ctrl_wheel_copy(
    loc: UiLocale,
    is_macos: bool,
) -> (&'static str, &'static str) {
    if is_macos {
        (
            loc.pick("⌘ + 滚轮", "⌘ + Scroll"),
            loc.pick(
                "按住 ⌘（Command）滚动滚轮时的响应",
                "Action when scrolling while holding ⌘ (Command)",
            ),
        )
    } else {
        (
            loc.pick("Ctrl + 滚轮", "Ctrl + Scroll"),
            loc.pick(
                "按住 Ctrl 滚动滚轮时的响应",
                "Action when scrolling while holding Ctrl",
            ),
        )
    }
}

pub(in crate::ui) fn speed_step_options() -> [(&'static str, SpeedStep); 4] {
    SpeedStep::ALL.map(|value| (value.label(), value))
}

pub(in crate::ui) fn hold_speed_boost_rate_options() -> [(&'static str, HoldSpeedBoostRate); 3] {
    HoldSpeedBoostRate::ALL.map(|value| (value.label(), value))
}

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

pub(in crate::ui) const fn ass_override_options(loc: UiLocale) -> [(&'static str, AssOverride); 4] {
    [
        (loc.pick("保持原样", "Original"), AssOverride::No),
        (loc.pick("仅缩放", "Scale Only"), AssOverride::Scale),
        (loc.pick("覆盖样式", "Force Style"), AssOverride::Force),
        (loc.pick("去除特效", "Strip All"), AssOverride::Strip),
    ]
}

pub(in crate::ui) fn audio_channels_options(
    loc: UiLocale,
) -> [(&'static str, AudioChannelsMode); 5] {
    AudioChannelsMode::ALL.map(|value| (iris_app::audio_channels_label(loc, value), value))
}

pub(in crate::ui) fn audio_passthrough_options(
    loc: UiLocale,
) -> [(&'static str, AudioPassthroughMode); 3] {
    AudioPassthroughMode::ALL.map(|value| (iris_app::audio_passthrough_label(loc, value), value))
}

pub(in crate::ui) fn audio_eq_options(loc: UiLocale) -> [(&'static str, AudioEqPreset); 5] {
    AudioEqPreset::ALL.map(|value| (iris_app::audio_eq_preset_label(loc, value), value))
}

pub(in crate::ui) const fn sub_lang_options(loc: UiLocale) -> [(&'static str, SubLang); 4] {
    [
        (loc.pick("简中", "ZH-Hans"), SubLang::ZhHans),
        (loc.pick("繁中", "ZH-Hant"), SubLang::ZhHant),
        (loc.pick("英文", "English"), SubLang::En),
        (loc.pick("自动", "Auto"), SubLang::Auto),
    ]
}

pub(in crate::ui) const fn photo_default_options(
    loc: UiLocale,
) -> [(&'static str, PhotoDefault); 2] {
    [
        (loc.pick("适应窗口", "Fit to Window"), PhotoDefault::Fit),
        (loc.pick("原始 1:1", "Actual 1:1"), PhotoDefault::Actual),
    ]
}

pub(in crate::ui) const fn photo_dbl_options(loc: UiLocale) -> [(&'static str, bool); 2] {
    [
        (loc.pick("切换 1:1", "Toggle 1:1"), true),
        (loc.pick("跟随视频", "Use Video Setting"), false),
    ]
}

l10n! {
    pub(in crate::ui), {
        screenshot_copy_clipboard_privacy_hint => ("无痕模式已开启，截图仅保存到磁盘，暂不写入系统剪贴板", "Privacy Mode is active; screenshots save to disk without writing to the clipboard");
        screenshot_dir_title => ("截图保存目录", "Screenshot Folder");
        choose_folder_btn => ("选择目录", "Choose Folder");
        shot_dir_reset_toast => ("已恢复默认截图目录", "Restored default screenshot folder");

        // ── Subtitles & Audio tab ─────────────────────────────────────────────────────
        sub_font_applied_toast => ("已应用字幕字体", "Applied subtitle font");
        sub_font_reset_toast => ("已恢复默认字幕字体", "Restored default subtitle font");
        sub_style_section_label => ("字幕样式", "Subtitle Styling");
        reset_sub_style_all_btn => ("重置全部样式", "Reset All Styles");
        sub_style_reset_toast => ("已恢复默认字幕样式", "Restored default subtitle styling");
        audio_processing_section => ("音频处理", "Audio Processing");
        reset_audio_processing_btn => ("重置声音处理", "Reset Processing");
    }
}

l10n_copy! {
    single_window_copy => (
        "单窗口模式", "Single-Window Mode";
        "打开新文件时复用当前窗口。", "Reuse this window when opening a file."
    ),
    simultaneous_playback_copy => (
        "允许多窗口同时播放", "Allow Simultaneous Multi-Window Playback";
        "关闭时，开始播放会暂停其他窗口。", "When off, starting playback pauses other windows."
    ),
    screenshot_copy_clipboard_copy => (
        "截图同时复制到剪贴板", "Copy screenshot to clipboard";
        "截图仍会保存到磁盘。", "Screenshots are also saved to disk."
    ),
    sub_font_copy => (
        "字幕字体", "Subtitle Font";
        "留空使用默认字体。", "Leave blank for the default font."
    ),
    sub_ass_override_copy => (
        "ASS 特效样式覆盖", "ASS Style Override";
        "控制自定义字幕字体与样式是否覆盖 ASS/SSA 字幕原有排版", "Control whether custom font and style settings override ASS/SSA styling"
    ),
    audio_passthrough_copy => (
        "杜比 / DTS 源码透传", "Dolby / DTS Passthrough";
        "仅适用于支持解码的设备。透传时不使用软件混音和均衡器。", "Requires a compatible receiver. Passthrough bypasses software mixing and EQ."
    ),
    audio_normalize_downmix_copy => (
        "混音音量归一化", "Normalize Downmix";
        "减少多声道转立体声时的失真。", "Reduce clipping during stereo downmix."
    ),
    audio_lfe_downmix_copy => (
        "混入低音炮声道", "Mix LFE Channel in Downmix";
        "以 −3 dB 混入低音炮声道。", "Mix the subwoofer channel in at −3 dB."
    ),
    audio_center_mix_copy => (
        "中央声道（对白）", "Center Channel Mix Level";
        "调节对白音量。", "Adjust dialogue volume."
    ),
    audio_surround_mix_copy => (
        "环绕声道", "Surround Channel Mix Level";
        "调节环境音量。", "Adjust ambience volume."
    ),
    photo_filmstrip_copy => (
        "照片底部胶片条", "Bottom Photo Filmstrip";
        "浏览多张照片时显示。", "Show when browsing multiple photos."
    ),
    plugin_gestures_copy => (
        "插件手势", "Plugin gestures";
        "允许当前视频来源在画面上使用双指滑动和双击。", "Allow the current video source to handle swipes and double-clicks."
    ),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_equalizer_choices_match_the_menu_and_playback_feedback() {
        for (loc, expected) in [
            (UiLocale::ZhHans, ["平直", "人声", "重低音", "影院", "夜间"]),
            (
                UiLocale::En,
                ["Flat", "Voice", "Bass Boost", "Cinema", "Late Night"],
            ),
        ] {
            let choices = audio_eq_options(loc);
            assert_eq!(choices.map(|(name, _)| name), expected);
            assert_eq!(choices.map(|(_, value)| value), AudioEqPreset::ALL);
        }
    }
}
