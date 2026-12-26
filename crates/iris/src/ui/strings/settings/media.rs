//! Centralized bilingual (`zh-Hans` / `en`) copy for Settings -> Playback,
//! Subtitles & Audio, and Photo View tabs.

use iris_core::locale::UiLocale;
use iris_core::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, AudioPassthroughMode, DeinterlaceMode,
    HoldSpeedBoostRate, Hwdec, MouseAction, OnEof, PhotoDefault, ScreenshotFormat, SideButtonsMode,
    SubLang, VideoWheel, WheelAction,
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
        video_equalizer_hint => ("保存为所有视频的画面默认值", "Saved as the default picture adjustment for all videos");
        video_equalizer_original_value => ("保持原始值", "Keep source value");
        video_equalizer_adjusted_value => ("相对画面默认值调整", "Adjust from the picture default");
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

pub(in crate::ui) const fn effective_on_eof_label(
    loc: UiLocale,
    mode: OnEof,
    in_queue: bool,
) -> &'static str {
    if in_queue && matches!(mode, OnEof::Pause) {
        loc.pick("本曲播完暂停", "Pause After Current")
    } else {
        on_eof_label(loc, mode)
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
        (
            iris_app::audio_channels_label(loc, AudioChannelsMode::AutoSafe),
            Hwdec::AutoSafe,
        ),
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

pub(in crate::ui) const fn on_eof_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("播完后行为", "End-of-File Action"),
        loc.pick(
            "视频或音频播放到结尾时的循环与连播行为",
            "Loop and auto-next behavior when media reaches the end",
        ),
    )
}

pub(in crate::ui) const fn seek_step_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("方向键跳转步长", "Arrow Key Seek Step"),
        loc.pick(
            "快退快进单步秒数（大幅跳转为 6 倍）",
            "Seconds per arrow seek (large seek is 6×)",
        ),
    )
}

pub(in crate::ui) const fn single_click_pause_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("单击画面暂停 / 播放", "Single-Click to Play / Pause"),
        loc.pick(
            "左键单击视频画面切换播放状态",
            "Toggle playback on left-clicking the video canvas",
        ),
    )
}

pub(in crate::ui) const fn video_wheel_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("视频画面滚轮行为", "Video Canvas Scroll Wheel"),
        loc.pick(
            "指针在视频画面上方直接滚动滚轮时的响应",
            "Action when scrolling directly over the video viewport",
        ),
    )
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

pub(in crate::ui) const fn shift_wheel_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("Shift + 滚轮", "Shift + Scroll"),
        loc.pick(
            "按住 Shift 滚动滚轮时的响应",
            "Action when scrolling while holding Shift",
        ),
    )
}

pub(in crate::ui) const fn video_dbl_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("视频画面双击", "Video Canvas Double-Click"),
        loc.pick(
            "左键双击视频 / 音频画面或空视口时的动作",
            "Action on double-clicking video, audio canvas, or empty viewport",
        ),
    )
}

pub(in crate::ui) const fn middle_click_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("鼠标中键点击", "Middle Mouse Click"),
        loc.pick(
            "在视口上按下鼠标中键时的动作",
            "Action on middle-clicking the viewport",
        ),
    )
}

pub(in crate::ui) const fn side_buttons_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick(
            "鼠标侧键（后退 / 前进）",
            "Mouse Side Buttons (Back / Forward)",
        ),
        loc.pick(
            "按下鼠标侧键时的响应",
            "Action when pressing mouse back/forward buttons",
        ),
    )
}

pub(in crate::ui) const fn hwdec_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("硬件解码", "Hardware Decoding"),
        loc.pick(
            "遇到异常片源花屏时可切换为软解",
            "Switch to software decoding if unusual files show artifacts",
        ),
    )
}

pub(in crate::ui) const fn deinterlace_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("去隔行 (Deinterlace)", "Deinterlace"),
        loc.pick(
            "自动检测并消除隔行扫描视频的锯齿拉丝（不影响 LUT 滤镜链）",
            "Automatically detect and remove interlacing artifacts without affecting LUT filters",
        ),
    )
}

pub(in crate::ui) const fn resume_playback_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("记住播放进度", "Resume Playback"),
        loc.pick(
            "再次打开同一本地或远程视频时从上次位置续播",
            "Resume from the last saved timestamp when reopening local or remote videos",
        ),
    )
}

pub(in crate::ui) const fn single_window_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("单窗口模式", "Single-Window Mode"),
        loc.pick(
            "开启后从文件管理器或「打开文件」打开新媒体时，始终在当前窗口替换播放，不再新建窗口（拖放到窗口始终直接打开）",
            "When enabled, opening media from the file manager or File → Open reuses the current window instead of opening a new one (dropping onto a window always opens in that window)",
        ),
    )
}

pub(in crate::ui) const fn speed_step_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("倍速快捷键步长", "Speed Shortcut Step"),
        loc.pick(
            "单按加速/减速快捷键时的调整幅度（长按仍持续平滑加减速）",
            "Single-tap increment for speed up / down shortcuts (holding continues smoothly)",
        ),
    )
}

pub(in crate::ui) const fn speed_step_options()
-> [(&'static str, iris_core::settings::SpeedStep); 4] {
    use iris_core::settings::SpeedStep;
    [
        (SpeedStep::Cents1.label(), SpeedStep::Cents1),
        (SpeedStep::Cents5.label(), SpeedStep::Cents5),
        (SpeedStep::Cents10.label(), SpeedStep::Cents10),
        (SpeedStep::Cents25.label(), SpeedStep::Cents25),
    ]
}

pub(in crate::ui) const fn simultaneous_playback_copy(
    loc: UiLocale,
) -> (&'static str, &'static str) {
    (
        loc.pick("允许多窗口同时播放", "Allow Simultaneous Multi-Window Playback"),
        loc.pick(
            "开启后多个窗口可同时播放视频或音频（默认仅单一窗口活跃播放）",
            "When enabled, multiple windows can play video or audio simultaneously (by default, starting playback pauses other windows)",
        ),
    )
}

pub(in crate::ui) const fn hold_right_speed_boost_copy(
    loc: UiLocale,
) -> (&'static str, &'static str) {
    (
        loc.pick("长按 → 临时倍速", "Hold Right Arrow for Temporary Speed"),
        loc.pick(
            "播放时长按 → 0.3 秒临时加速，松开恢复原速；短按松开仍快进（也可在快捷键页绑定独立按键）",
            "Hold → for 0.3s while playing to temporarily boost speed and release to restore; short taps still seek forward (or bind a dedicated key in Shortcuts)",
        ),
    )
}

pub(in crate::ui) const fn hold_speed_boost_rate_copy(
    loc: UiLocale,
) -> (&'static str, &'static str) {
    (
        loc.pick("长按倍速倍率", "Hold Speed Boost Rate"),
        loc.pick(
            "长按 → 或独立临时倍速快捷键触发的临时倍率，不覆盖默认倍速",
            "Temporary rate for holding → or the Hold for Temporary Speed shortcut; never overwrites default speed",
        ),
    )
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

pub(in crate::ui) const fn screenshot_subs_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("截图包含字幕", "Include Subtitles in Screenshots"),
        loc.pick(
            "关闭后截图仅保存原始视频帧画面",
            "When off, screenshots capture clean video frames only",
        ),
    )
}

pub(in crate::ui) const fn screenshot_copy_clipboard_copy(
    loc: UiLocale,
) -> (&'static str, &'static str) {
    (
        loc.pick("截图同时复制到剪贴板", "Copy screenshot to clipboard"),
        loc.pick(
            "保存视频或照片截图后同步写入系统剪贴板，便于直接粘贴分享",
            "Also copy saved video and photo screenshots to the system clipboard for instant pasting",
        ),
    )
}

pub(in crate::ui) const fn screenshot_copy_clipboard_privacy_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "无痕模式已开启，截图仅保存到磁盘，暂不写入系统剪贴板",
        "Privacy Mode is active; screenshots save to disk without writing to the clipboard",
    )
}

pub(in crate::ui) const fn screenshot_format_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("截图保存格式", "Screenshot Format"),
        loc.pick(
            "截图输出图像编码格式（PNG 无损、JPEG 体积小、WebP 兼顾清晰度）",
            "Image format for saved screenshots (lossless PNG, compact JPEG, or WebP)",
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
            "留空使用默认 sans-serif，可填写系统已安装字体家族名",
            "Leave blank for default sans-serif, or enter an installed font family",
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

pub(in crate::ui) const fn sub_border_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("字幕描边粗细", "Subtitle Outline Width"),
        loc.pick(
            "外挂或纯文本字幕的文字描边宽度（0.0–6.0，默认 3.0）",
            "Outline thickness for external or plain-text subtitles (0.0–6.0, default 3.0)",
        ),
    )
}

pub(in crate::ui) const fn sub_shadow_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("字幕阴影偏移", "Subtitle Shadow Offset"),
        loc.pick(
            "文字投影偏移距离（0.0–4.0，默认 0.0）",
            "Drop-shadow offset distance (0.0–4.0, default 0.0)",
        ),
    )
}

pub(in crate::ui) const fn sub_back_opacity_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("字幕背景盒不透明度", "Subtitle Background Box Opacity"),
        loc.pick(
            "在字幕后方叠加半透明黑色底框以提高亮画面可读性（0%–100%）",
            "Add a translucent dark backdrop behind subtitles for bright scenes (0%–100%)",
        ),
    )
}

pub(in crate::ui) const fn sub_ass_override_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("ASS 特效样式覆盖", "ASS Style Override"),
        loc.pick(
            "控制自定义字幕字体与样式是否覆盖 ASS/SSA 字幕原有排版",
            "Control whether custom font and style settings override ASS/SSA styling",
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

l10n! {
    pub(in crate::ui), {
        audio_processing_section => ("音频处理", "Audio Processing");
        reset_audio_processing_btn => ("重置声音处理", "Reset Processing");
    }
}

pub(in crate::ui) const fn audio_channels_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("声道输出", "Audio Channels"),
        loc.pick(
            "耳机和双扬声器建议用立体声；多声道音箱或功放可手动指定 5.1 / 7.1，自动模式跟随设备报告的声道布局",
            "Use Stereo for headphones or two speakers, or select 5.1 / 7.1 manually for surround setups. Auto follows the device layout.",
        ),
    )
}

pub(in crate::ui) const fn audio_channels_options(
    loc: UiLocale,
) -> [(&'static str, AudioChannelsMode); 5] {
    [
        (
            iris_app::audio_channels_label(loc, AudioChannelsMode::AutoSafe),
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
        (
            iris_app::audio_channels_label(loc, AudioChannelsMode::Surround51),
            AudioChannelsMode::Surround51,
        ),
        (
            iris_app::audio_channels_label(loc, AudioChannelsMode::Surround71),
            AudioChannelsMode::Surround71,
        ),
    ]
}

pub(in crate::ui) const fn audio_passthrough_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("杜比 / DTS 源码透传", "Dolby / DTS Passthrough"),
        loc.pick(
            "将 AC-3 / E-AC-3 / DTS / DTS-HD / TrueHD 原始比特流直通给支持解码的功放或回音壁（透传生效时软件混音与均衡将被绕过）",
            "Pass Dolby and DTS bitstreams directly to a compatible AVR or soundbar (software downmix and EQ are bypassed while passthrough is active)",
        ),
    )
}

pub(in crate::ui) const fn audio_passthrough_options(
    loc: UiLocale,
) -> [(&'static str, AudioPassthroughMode); 3] {
    [
        (
            iris_app::audio_passthrough_label(loc, AudioPassthroughMode::Off),
            AudioPassthroughMode::Off,
        ),
        (
            iris_app::audio_passthrough_label(loc, AudioPassthroughMode::Ac3Dts),
            AudioPassthroughMode::Ac3Dts,
        ),
        (
            iris_app::audio_passthrough_label(loc, AudioPassthroughMode::All),
            AudioPassthroughMode::All,
        ),
    ]
}

pub(in crate::ui) const fn audio_normalize_downmix_copy(
    loc: UiLocale,
) -> (&'static str, &'static str) {
    (
        loc.pick("混音音量归一化", "Normalize Downmix"),
        loc.pick(
            "将多声道（5.1 / 7.1）混音到立体声或单声道时自动平衡响度，避免爆音或忽大忽小",
            "Normalize volume when downmixing surround audio (5.1 / 7.1) to stereo or mono to prevent clipping",
        ),
    )
}

pub(in crate::ui) const fn audio_lfe_downmix_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("低音重定向到 LFE 混入", "Mix LFE Channel in Downmix"),
        loc.pick(
            "多声道下混到立体声时将独立低音炮（LFE）声道按标准 -3 dB 混入主声道，增强低频厚度",
            "Fold the dedicated LFE subwoofer channel into stereo downmix at -3 dB for fuller bass",
        ),
    )
}

pub(in crate::ui) const fn audio_center_mix_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("中央声道水平", "Center Channel Mix Level"),
        loc.pick(
            "调整多声道下混时中央声道（人声对白）的混音增益（-12.0 至 +12.0 dB，默认 0.0 dB）",
            "Adjust center (dialogue) channel level during surround downmix (-12.0 to +12.0 dB, default 0.0 dB)",
        ),
    )
}

pub(in crate::ui) const fn audio_surround_mix_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("环绕声道水平", "Surround Channel Mix Level"),
        loc.pick(
            "调整多声道下混时环绕声道（环境音效）的混音增益（-12.0 至 +12.0 dB，默认 0.0 dB）",
            "Adjust surround (ambience) channel level during surround downmix (-12.0 to +12.0 dB, default 0.0 dB)",
        ),
    )
}

pub(in crate::ui) const fn audio_gain_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("音频增益", "Audio Gain"),
        loc.pick(
            "前置线性音频增益调节（-12.0 至 +12.0 dB，默认 0.0 dB，与音效预设叠加生效）",
            "Pre-output audio gain adjustment (-12.0 to +12.0 dB, default 0.0 dB; composes with EQ presets)",
        ),
    )
}

pub(in crate::ui) const fn audio_eq_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("音效均衡预设", "Audio EQ Preset"),
        loc.pick(
            "内置安全静态音频滤镜，实时调整对白、低频或夜间动态响度",
            "Built-in safe static audio filters for dialogue clarity, bass, or late-night dynamics",
        ),
    )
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
            "多字幕轨视频自动选择的语言顺序",
            "Automatic language priority when videos contain multiple subtitle tracks",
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
            "按比例放大或缩小文字字幕；PGS/SUP 等图片字幕无法缩放。ASS/SSA 需在“ASS 特效样式覆盖”中选择“仅缩放”或“覆盖样式”",
            "Scale text subtitle fonts. Image subtitles such as PGS/SUP cannot be scaled. For ASS/SSA, choose Scale Only or Force Style under ASS Style Override",
        ),
    )
}

pub(in crate::ui) const fn sub_pos_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("字幕垂直位置", "Subtitle Vertical Position"),
        loc.pick(
            "纯音频字幕从顶部（0%）移到底部（100%）。视频字幕 0% 在顶部，100% 是字幕原始位置，超过 100% 可移入下方黑边；PGS/SUP 图片字幕无法调整。ASS/SSA 需开启样式覆盖",
            "Audio-only captions move from top (0%) to bottom (100%). For video, 0% is the top, 100% is the subtitle's original position, and values above 100% move it into the lower letterbox. PGS/SUP image subtitles cannot be moved. ASS/SSA needs style override",
        ),
    )
}

pub(in crate::ui) const fn secondary_sub_pos_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("副字幕垂直位置", "Secondary Subtitle Position"),
        loc.pick(
            "副字幕使用独立位置时生效，默认 0%（贴近画面顶部）。0% 在顶部，100% 在底部，可调范围 0%–150%，与主字幕位置互相独立；全屏或无边框顶栏浮出遮挡画面顶部时会自动按字号行高下移避让",
            "Used while the secondary subtitle keeps its own position; defaults to 0% (top edge). 0% is the top, 100% is the bottom, and the range is 0%–150%. Independent of the primary subtitle position; automatically shifts down by rendered line height while an overlaid titlebar covers the top of the video",
        ),
    )
}

pub(in crate::ui) const fn secondary_sub_follow_copy(
    loc: UiLocale,
) -> (&'static str, &'static str) {
    (
        loc.pick("副字幕紧跟主字幕", "Secondary Follows Primary"),
        loc.pick(
            "开启后副字幕紧贴主字幕上方排列并随主字幕位置同步移动（内封 ASS 软字幕保留原有字体与配色并自动接管垂直位置），译文和原文可按槽位选择上下顺序；关闭时副字幕使用独立的垂直位置",
            "Place the secondary subtitle directly above the primary subtitle and move them together (embedded ASS soft subtitles keep their fonts and colors while allowing vertical stacking); assign either slot to choose top/bottom order. Off uses the independent secondary position",
        ),
    )
}

pub(in crate::ui) const fn secondary_sub_follow_options(
    loc: UiLocale,
) -> [(&'static str, bool); 2] {
    [
        (loc.pick("独立位置", "Independent"), false),
        (loc.pick("紧跟主字幕", "Follow Primary"), true),
    ]
}

pub(in crate::ui) const fn secondary_sub_gap_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("副字幕间距", "Secondary Subtitle Gap"),
        loc.pick(
            "紧跟主字幕时，副字幕在主字幕上方留出的间距（百分点，默认 10%）；字号放大或主字幕换行时可调大",
            "Gap in percent points kept above the primary subtitle while following (default 10%); increase it when the font is scaled up or the primary subtitle wraps",
        ),
    )
}

pub(in crate::ui) const fn volume_boost_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("音量增益放大至 200%", "Boost Volume Up to 200%"),
        loc.pick(
            "开启软件增益以提升低音量片源响度（超过 100% 可能引入轻微削波失真）",
            "Enable software amplification for quiet sources (above 100% may introduce mild clipping)",
        ),
    )
}

pub(in crate::ui) const fn pitch_correction_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("变速音调校正", "Speed Pitch Correction"),
        loc.pick(
            "倍速播放时保持原始人声音调不变（关闭后随倍速升降调）",
            "Preserve original vocal pitch during speed changes",
        ),
    )
}

pub(in crate::ui) const fn audio_device_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("默认音频输出设备", "Default Audio Output Device"),
        loc.pick(
            "选择音频输出通道，切换立即生效并持久化",
            "Select audio output device; switches live and persists",
        ),
    )
}

pub(in crate::ui) fn audio_device_toast(loc: UiLocale, device: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("音频输出 · {device}"),
        UiLocale::En => format!("Audio Output · {device}"),
    }
}

// ── Photo View tab ────────────────────────────────────────────────────────────

pub(in crate::ui) const fn photo_default_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("照片默认视图", "Default Photo View"),
        loc.pick(
            "打开新照片时的初始缩放模式",
            "Initial zoom mode when opening a new photo",
        ),
    )
}

pub(in crate::ui) const fn photo_default_options(
    loc: UiLocale,
) -> [(&'static str, PhotoDefault); 2] {
    [
        (loc.pick("适应窗口", "Fit to Window"), PhotoDefault::Fit),
        (loc.pick("原始 1:1", "Actual 1:1"), PhotoDefault::Actual),
    ]
}

pub(in crate::ui) const fn photo_dbl_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("看图双击行为", "Photo Double-Click Action"),
        loc.pick(
            "双击照片时在原始大小与适应窗口间切换，或使用视频的双击设置",
            "Double-click a photo to switch between actual size and fit, or use the video double-click action",
        ),
    )
}

pub(in crate::ui) const fn photo_dbl_options(loc: UiLocale) -> [(&'static str, bool); 2] {
    [
        (loc.pick("切换 1:1", "Toggle 1:1"), true),
        (loc.pick("跟随视频", "Use Video Setting"), false),
    ]
}

pub(in crate::ui) const fn photo_filmstrip_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("照片底部缩略图条", "Bottom Photo Filmstrip"),
        loc.pick(
            "浏览多张照片时在画面下方显示内存缩略图快速跳转",
            "Show an in-memory thumbnail strip along the bottom when browsing multiple photos",
        ),
    )
}

pub(in crate::ui) const fn plugin_gestures_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("插件手势", "Plugin gestures"),
        loc.pick(
            "允许当前视频来源在画面上使用双指滑动和双击。",
            "Allow the current video source to handle swipes and double-clicks.",
        ),
    )
}
