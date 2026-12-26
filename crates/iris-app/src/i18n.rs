//! Zero-dependency bilingual (`zh-Hans` / `en`) strings and domain formatters for `iris-app`.
//!
//! Leaf module: depends only on `iris-core`, `iris-api`, and `std` (zero GPUI deps, zero cycles).

use iris_api::v2::{Capability, ErrorCode};
pub use iris_core::locale::{AppLocale, UiLocale};
use iris_core::ownership::{AutomationOwner, ControlledStateKey};
use iris_core::player::{AspectMode, PlayerActionError, Track};
use iris_core::settings::{
    AudioChannelsMode, AudioEqPreset, AudioPassthroughMode, DeinterlaceMode, VideoEqProfile,
};
use iris_plugin_host::PluginStatus;

/// Fallback display title when a plugin item has no title.
pub const fn default_plugin_media_title(locale: UiLocale) -> &'static str {
    locale.pick("插件媒体", "Plugin Media")
}

/// Human-readable description of a plugin v2 [`ErrorCode`].
pub const fn error_code_label(locale: UiLocale, code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::AuthFailed => locale.pick(
            "鉴权失败或播放源拒绝访问",
            "Authentication failed or access denied",
        ),
        ErrorCode::Denied => locale.pick(
            "播放地址或权限被策略拒绝",
            "Playback URL or permission denied by policy",
        ),
        ErrorCode::QuotaExceeded => locale.pick("插件资源配额不足", "Plugin quota exceeded"),
        ErrorCode::Timeout => locale.pick("请求超时", "Request timed out"),
        ErrorCode::IoError => locale.pick("网络或文件读取失败", "Network or file I/O failed"),
        ErrorCode::StaleHandle => {
            locale.pick("会话已过期，请重试", "Session expired, please retry")
        }
        ErrorCode::Unsupported => locale.pick(
            "不支持的媒体格式或操作",
            "Unsupported media format or action",
        ),
        ErrorCode::Backpressure => locale.pick(
            "请求过于频繁，请稍后重试",
            "Too many requests, please try again shortly",
        ),
        ErrorCode::Cancelled => locale.pick("操作已取消", "Operation cancelled"),
        ErrorCode::InvalidArgument => locale.pick("参数格式无效", "Invalid argument"),
        ErrorCode::RangeInvalid => locale.pick("分片范围无效", "Invalid byte range"),
        ErrorCode::BadState => {
            locale.pick("插件状态异常，请重试", "Invalid plugin state, please retry")
        }
        ErrorCode::OutOfWindow => locale.pick(
            "请求超出当前播放窗口范围",
            "Request outside active playback window",
        ),
        ErrorCode::Internal => locale.pick("插件内部错误", "Internal plugin error"),
    }
}

/// Human-readable localized error message when selecting a UI theme is rejected.
pub fn theme_select_error_label(locale: UiLocale, code: ErrorCode) -> String {
    match code {
        ErrorCode::Denied => locale
            .pick(
                "无法应用插件主题：该插件未获得界面主题权限",
                "Cannot apply plugin theme: plugin lacks UI theme permission",
            )
            .to_owned(),
        other => format!(
            "{} · {}",
            locale.pick("无法切换主题", "Failed to switch theme"),
            error_code_label(locale, other),
        ),
    }
}

/// Human-readable description of a player command failure.
pub fn player_action_error_label(locale: UiLocale, err: &anyhow::Error) -> &'static str {
    if let Some(action_err) = err.downcast_ref::<PlayerActionError>() {
        return match action_err {
            PlayerActionError::NotSeekable => locale.pick(
                "当前媒体不支持设置 A-B 循环",
                "Current media does not support A-B loop",
            ),
            PlayerActionError::InvalidAbRange => locale.pick(
                "A-B 循环区间无效或超出时长范围",
                "Invalid A-B loop range or out of duration bounds",
            ),
            PlayerActionError::NoVisualMedia => locale.pick(
                "LUT 预览仅适用于已加载的视频或图片",
                "LUT preview requires a loaded video or photo",
            ),
            PlayerActionError::InvalidSubtitlePath => locale.pick(
                "本地字幕不支持远程或内部协议路径",
                "Local subtitles do not support remote or internal URLs",
            ),
            PlayerActionError::SubtitleFileNotFound => locale.pick(
                "字幕文件不存在或不可读取",
                "Subtitle file not found or unreadable",
            ),
            PlayerActionError::SubtitleLoadFailed => locale.pick(
                "播放器无法读取该字幕文件：格式不受支持或文件已损坏",
                "The player could not read this subtitle file: unsupported format or damaged file",
            ),
            PlayerActionError::NonUnicodePath => locale.pick(
                "文件路径含有无法识别的字符，无法交给播放器",
                "File path contains invalid characters and cannot be opened",
            ),
        };
    }
    locale.pick(
        "当前状态无法执行此操作",
        "Action unavailable in current state",
    )
}

/// Localized label for a video aspect ratio mode.
pub const fn aspect_label(locale: UiLocale, mode: AspectMode) -> &'static str {
    match mode {
        AspectMode::Original => locale.pick("原始比例", "Original"),
        AspectMode::Ratio16x9 => "16:9",
        AspectMode::Ratio4x3 => "4:3",
        AspectMode::Ratio21x9 => "21:9",
        AspectMode::FillCrop => locale.pick("铺满裁剪", "Fill & Crop"),
    }
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return true;
    }
    let hb = haystack.as_bytes();
    if hb.len() < nb.len() {
        return false;
    }
    hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

/// Localized label for an audio or subtitle track.
pub fn track_label(locale: UiLocale, track: &Track) -> String {
    use std::fmt::Write as _;

    let cap = track.title.len() + track.lang.len() + track.codec.len() + 24;
    let mut text = String::with_capacity(cap);
    let push_sep = |buf: &mut String| {
        if !buf.is_empty() {
            buf.push_str(" · ");
        }
    };
    if !track.title.is_empty() {
        text.push_str(&track.title);
    }
    if !track.lang.is_empty() && !contains_ignore_ascii_case(&track.title, &track.lang) {
        push_sep(&mut text);
        text.push_str(&track.lang);
    }
    if !track.codec.is_empty() {
        push_sep(&mut text);
        for ch in track.codec.chars() {
            text.push(ch.to_ascii_uppercase());
        }
    }
    if text.is_empty() {
        match locale {
            UiLocale::ZhHans => {
                let _ = write!(text, "轨道 {}", track.id);
            }
            UiLocale::En => {
                let _ = write!(text, "Track {}", track.id);
            }
        }
    }
    if track.external {
        text.push_str(locale.pick(" [外挂]", " [External]"));
    }
    text
}

/// Localized label for a one-click video EQ profile.
pub const fn video_eq_profile_label(locale: UiLocale, profile: VideoEqProfile) -> &'static str {
    match profile {
        VideoEqProfile::Standard => locale.pick("标准", "Standard"),
        VideoEqProfile::Cinema => locale.pick("影院", "Cinema"),
        VideoEqProfile::Vivid => locale.pick("鲜艳", "Vivid"),
        VideoEqProfile::Night => locale.pick("夜间", "Night"),
        VideoEqProfile::Warm => locale.pick("暖色", "Warm"),
    }
}

/// Localized label for a video deinterlace mode.
pub const fn deinterlace_label(locale: UiLocale, mode: DeinterlaceMode) -> &'static str {
    match mode {
        DeinterlaceMode::Auto => locale.pick("自动", "Auto"),
        DeinterlaceMode::Yes => locale.pick("开启", "On"),
        DeinterlaceMode::No => locale.pick("关闭", "Off"),
    }
}

/// Localized label for an audio channel layout / downmix mode.
pub const fn audio_channels_label(locale: UiLocale, mode: AudioChannelsMode) -> &'static str {
    match mode {
        AudioChannelsMode::AutoSafe => locale.pick("自动", "Auto"),
        AudioChannelsMode::Stereo => locale.pick("立体声", "Stereo"),
        AudioChannelsMode::Mono => locale.pick("单声道", "Mono"),
        AudioChannelsMode::Surround51 => "5.1",
        AudioChannelsMode::Surround71 => "7.1",
    }
}

/// Localized label for a Dolby / DTS bitstream passthrough mode.
pub const fn audio_passthrough_label(locale: UiLocale, mode: AudioPassthroughMode) -> &'static str {
    match mode {
        AudioPassthroughMode::Off => locale.pick("关闭 (PCM)", "Off (PCM)"),
        AudioPassthroughMode::Ac3Dts => "AC-3 / DTS",
        AudioPassthroughMode::All => locale.pick("全部 (Dolby / DTS)", "All (Dolby / DTS)"),
    }
}

/// Localized label for an audio EQ / loudness preset.
pub const fn audio_eq_preset_label(locale: UiLocale, preset: AudioEqPreset) -> &'static str {
    match preset {
        AudioEqPreset::Flat => locale.pick("平直", "Flat"),
        AudioEqPreset::Voice => locale.pick("人声", "Voice"),
        AudioEqPreset::BassBoost => locale.pick("重低音", "Bass Boost"),
        AudioEqPreset::Cinema => locale.pick("影院", "Cinema"),
        AudioEqPreset::LateNight => locale.pick("夜间", "Late Night"),
    }
}

/// Localized hardware/software video decoding badge shown in titlebar metadata.
pub(crate) fn write_hwdec_badge(locale: UiLocale, hwdec: &str, out: &mut String) {
    if hwdec.is_empty() || hwdec == "no" {
        out.push_str(locale.pick("软解", "SW"));
    } else {
        out.push_str(locale.pick("硬解 ", "HW "));
        out.push_str(hwdec);
    }
}

pub fn hwdec_badge(locale: UiLocale, hwdec: &str) -> String {
    let mut out = String::with_capacity(hwdec.len() + 8);
    write_hwdec_badge(locale, hwdec, &mut out);
    out
}

/// Localized badge for audio-only media in titlebar metadata.
pub const fn audio_kind_label(locale: UiLocale) -> &'static str {
    locale.pick("音频", "Audio")
}

/// Exhaustive localized label for a plugin [`Capability`].
pub const fn capability_label(locale: UiLocale, cap: Capability) -> &'static str {
    match cap {
        Capability::ReadState => locale.pick("读取播放状态", "Read playback state"),
        Capability::ControlPlayback => locale.pick("控制播放状态", "Control playback"),
        Capability::MediaSource => locale.pick("提供媒体源", "Provide media sources"),
        Capability::UrlResolver => locale.pick("解析媒体链接", "Resolve media URLs"),
        Capability::MediaEnhance => locale.pick("增强字幕与音轨", "Enhance subtitles & tracks"),
        Capability::Annotations => locale.pick("读写个人标记", "Read & edit annotations"),
        Capability::Secrets => locale.pick("访问凭据保险库", "Access credential vault"),
        Capability::Notifications => locale.pick("显示通知提示", "Show notifications"),
        Capability::UiDockPanel => {
            locale.pick("提供可停靠和独立显示的面板", "Dockable and detached panels")
        }
        Capability::InsertVideoFrame => {
            locale.pick("点击后将视频帧插入笔记", "Insert a video frame on click")
        }
        Capability::ReadSubtitleCue => {
            locale.pick("点击后摘录当前字幕", "Quote the current subtitle on click")
        }
        Capability::TranscribeAudio => locale.pick(
            "确认后向指定服务发送音频转写",
            "Send audio to a confirmed transcription service",
        ),
        Capability::ReadMediaAudio => {
            locale.pick("读取当前影片的声音", "Read audio from the current video")
        }
        Capability::ReadLocalFiles => locale.pick(
            "读取安装时列出的本机文件",
            "Read the local files listed at installation",
        ),
        Capability::UiTextChanges => {
            locale.pick("自动接收编辑中的文本", "Receive text while you type")
        }
        Capability::UiSidebar => locale.pick("扩展侧栏面板", "Sidebar panel"),
        Capability::UiStatus => locale.pick("扩展状态徽章", "Status badges"),
        Capability::UiOverlay => locale.pick("叠加画面图层", "Viewport overlay"),
        Capability::UiToolbar => locale.pick("扩展控制栏按钮", "Toolbar buttons"),
        Capability::UiModal => locale.pick("显示插件弹窗", "Modal dialogs"),
        Capability::UiTheme => locale.pick("提供界面主题", "UI theme"),
        Capability::UploadSelection => locale.pick(
            "上传你选择并确认的文件",
            "Upload files you select and confirm",
        ),
        Capability::NetHttp => locale.pick("访问 HTTP(S) 网络", "HTTP(S) network access"),
        Capability::NetWs => locale.pick("访问 WebSocket", "WebSocket network access"),
        Capability::NetTcp => locale.pick("访问 TCP 网络", "TCP network access"),
        Capability::ReadChapters => locale.pick("读取章节标记", "Read chapter markers"),
        Capability::SubtitleTranslate => {
            locale.pick("宿主中介字幕翻译", "Host-mediated subtitle translation")
        }
    }
}

/// Exhaustive localized label for a plugin [`PluginStatus`].
pub const fn plugin_status_label(locale: UiLocale, status: PluginStatus) -> &'static str {
    match status {
        PluginStatus::Dormant => locale.pick("待机（按需启动）", "Dormant (on demand)"),
        PluginStatus::Loading => locale.pick("加载中", "Loading"),
        PluginStatus::Ready => locale.pick("运行中", "Ready"),
        PluginStatus::Disabled => locale.pick("已停用", "Disabled"),
        PluginStatus::Stopping => locale.pick("正在停止", "Stopping"),
        PluginStatus::FaultSuspended => {
            locale.pick("异常挂起（需手动重试）", "Fault-suspended (retry required)")
        }
        PluginStatus::Failed(_) => locale.pick("加载失败", "Failed"),
    }
}

/// Localized label for a controlled playback state key in ownership arbitration notices.
pub const fn controlled_state_key_label(locale: UiLocale, key: ControlledStateKey) -> &'static str {
    match key {
        ControlledStateKey::PlaybackSpeed => locale.pick("播放倍速", "Playback speed"),
        ControlledStateKey::AspectRatio => locale.pick("画面比例", "Aspect ratio"),
        ControlledStateKey::SubtitleSelection => locale.pick("字幕选择", "Subtitle track"),
        ControlledStateKey::Deinterlace => locale.pick("去隔行", "Deinterlace"),
        ControlledStateKey::AudioEq => locale.pick("音频均衡", "Audio EQ"),
    }
}

/// Localized conflict notice when two automation owners contend for the same playback state key.
pub fn automation_conflict_notice(
    locale: UiLocale,
    key: ControlledStateKey,
    active_owner: &AutomationOwner,
    challenger: &AutomationOwner,
) -> String {
    let key_label = controlled_state_key_label(locale, key);
    match locale {
        UiLocale::ZhHans => format!(
            "自动化冲突（{key_label}）：{} 与 {} 同时请求控制，已保持当前设置",
            active_owner.plugin_id, challenger.plugin_id
        ),
        UiLocale::En => format!(
            "Automation conflict ({key_label}): {} and {} both requested control; kept current setting",
            active_owner.plugin_id, challenger.plugin_id
        ),
    }
}

#[cfg(test)]
mod tests {
    use iris_api::v2::ErrorCode;
    use iris_core::locale::UiLocale;
    use iris_core::player::{AspectMode, PlayerActionError, Track, TrackKind};
    use iris_core::settings::{
        AudioChannelsMode, AudioEqPreset, AudioPassthroughMode, DeinterlaceMode, VideoEqProfile,
    };

    use super::{
        aspect_label, audio_channels_label, audio_eq_preset_label, audio_kind_label,
        audio_passthrough_label, default_plugin_media_title, deinterlace_label, error_code_label,
        hwdec_badge, player_action_error_label, theme_select_error_label, track_label,
        video_eq_profile_label,
    };

    #[test]
    fn all_error_codes_and_player_errors_have_bilingual_copy() {
        let codes = [
            ErrorCode::AuthFailed,
            ErrorCode::Denied,
            ErrorCode::QuotaExceeded,
            ErrorCode::Timeout,
            ErrorCode::IoError,
            ErrorCode::StaleHandle,
            ErrorCode::Unsupported,
            ErrorCode::Backpressure,
            ErrorCode::Cancelled,
            ErrorCode::InvalidArgument,
            ErrorCode::RangeInvalid,
            ErrorCode::BadState,
            ErrorCode::OutOfWindow,
            ErrorCode::Internal,
        ];
        for code in codes {
            let zh = error_code_label(UiLocale::ZhHans, code);
            let en = error_code_label(UiLocale::En, code);
            assert!(!zh.is_empty() && !en.is_empty() && zh != en, "{code:?}");
        }

        let player_errors = [
            PlayerActionError::NotSeekable,
            PlayerActionError::InvalidAbRange,
            PlayerActionError::NoVisualMedia,
            PlayerActionError::InvalidSubtitlePath,
            PlayerActionError::SubtitleFileNotFound,
            PlayerActionError::SubtitleLoadFailed,
            PlayerActionError::NonUnicodePath,
        ];
        for err in player_errors {
            let wrapped = anyhow::Error::new(err);
            let zh = player_action_error_label(UiLocale::ZhHans, &wrapped);
            let en = player_action_error_label(UiLocale::En, &wrapped);
            assert!(!zh.is_empty() && !en.is_empty() && zh != en);
        }
        let fallback = anyhow::anyhow!("other");
        assert_ne!(
            player_action_error_label(UiLocale::ZhHans, &fallback),
            player_action_error_label(UiLocale::En, &fallback)
        );
        let context = anyhow::anyhow!("mpv error -12 (error running command): command sub-add");
        let wrapped = anyhow::Error::new(PlayerActionError::SubtitleLoadFailed).context(context);
        assert_eq!(
            player_action_error_label(UiLocale::ZhHans, &wrapped),
            "播放器无法读取该字幕文件：格式不受支持或文件已损坏"
        );
        assert_eq!(
            player_action_error_label(UiLocale::En, &wrapped),
            "The player could not read this subtitle file: unsupported format or damaged file"
        );
    }

    #[test]
    fn playback_and_sidebar_labels_localize_cleanly() {
        assert_eq!(default_plugin_media_title(UiLocale::ZhHans), "插件媒体");
        assert_eq!(default_plugin_media_title(UiLocale::En), "Plugin Media");
        assert_eq!(aspect_label(UiLocale::En, AspectMode::Original), "Original");
        assert_eq!(
            aspect_label(UiLocale::En, AspectMode::FillCrop),
            "Fill & Crop"
        );
        assert_eq!(aspect_label(UiLocale::En, AspectMode::Ratio16x9), "16:9");

        for p in VideoEqProfile::ALL {
            assert_ne!(
                video_eq_profile_label(UiLocale::ZhHans, p),
                video_eq_profile_label(UiLocale::En, p)
            );
        }
        for m in [
            DeinterlaceMode::Auto,
            DeinterlaceMode::Yes,
            DeinterlaceMode::No,
        ] {
            assert_ne!(
                deinterlace_label(UiLocale::ZhHans, m),
                deinterlace_label(UiLocale::En, m)
            );
        }
        for m in [
            AudioChannelsMode::AutoSafe,
            AudioChannelsMode::Stereo,
            AudioChannelsMode::Mono,
        ] {
            assert_ne!(
                audio_channels_label(UiLocale::ZhHans, m),
                audio_channels_label(UiLocale::En, m)
            );
        }
        assert_eq!(
            audio_channels_label(UiLocale::En, AudioChannelsMode::Surround51),
            "5.1"
        );
        assert_eq!(
            audio_channels_label(UiLocale::En, AudioChannelsMode::Surround71),
            "7.1"
        );
        for m in [AudioPassthroughMode::Off, AudioPassthroughMode::All] {
            assert_ne!(
                audio_passthrough_label(UiLocale::ZhHans, m),
                audio_passthrough_label(UiLocale::En, m)
            );
        }
        assert_eq!(
            audio_passthrough_label(UiLocale::En, AudioPassthroughMode::Ac3Dts),
            "AC-3 / DTS"
        );
        for p in AudioEqPreset::ALL {
            assert_ne!(
                audio_eq_preset_label(UiLocale::ZhHans, p),
                audio_eq_preset_label(UiLocale::En, p)
            );
        }

        let unnamed_ext = Track {
            id: 3,
            kind: TrackKind::Sub,
            title: String::new(),
            lang: String::new(),
            codec: String::new(),
            selected: false,
            external: true,
            external_path: None,
            is_text_codec: true,
        };
        assert_eq!(track_label(UiLocale::ZhHans, &unnamed_ext), "轨道 3 [外挂]");
        assert_eq!(
            track_label(UiLocale::En, &unnamed_ext),
            "Track 3 [External]"
        );
        assert_eq!(hwdec_badge(UiLocale::ZhHans, "no"), "软解");
        assert_eq!(hwdec_badge(UiLocale::En, "no"), "SW");
        assert_eq!(hwdec_badge(UiLocale::En, "videotoolbox"), "HW videotoolbox");
        assert_eq!(audio_kind_label(UiLocale::En), "Audio");
    }

    fn contains_cjk(s: &str) -> bool {
        s.chars().any(|c| {
            matches!(
                c,
                '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}'
            )
        })
    }

    fn strip_tests_and_comments(src: &str) -> String {
        let code = src.find("\n#[cfg(test)]").map_or(src, |idx| &src[..idx]);
        let bytes = code.as_bytes();
        let mut out = String::with_capacity(code.len());
        let mut i = 0;
        let mut in_str = false;
        while i < bytes.len() {
            if in_str {
                let ch = code[i..].chars().next().unwrap_or('\0');
                out.push(ch);
                if ch == '\\' && i + 1 < bytes.len() {
                    let next = code[i + 1..].chars().next().unwrap_or('\0');
                    out.push(next);
                    i += 1 + next.len_utf8();
                    continue;
                }
                if ch == '"' {
                    in_str = false;
                }
                i += ch.len_utf8();
                continue;
            }
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                let mut depth = 1usize;
                i += 2;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                    } else {
                        if bytes[i] == b'\n' {
                            out.push('\n');
                        }
                        i += 1;
                    }
                }
                continue;
            }
            let ch = code[i..].chars().next().unwrap_or('\0');
            if ch == '"' {
                in_str = true;
            }
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    fn parse_quoted_string(src: &str, quote_pos: usize) -> Option<(String, usize)> {
        let bytes = src.as_bytes();
        if bytes.get(quote_pos) != Some(&b'"') {
            return None;
        }
        let mut i = quote_pos + 1;
        let mut out = String::new();
        while i < bytes.len() {
            let ch = src[i..].chars().next()?;
            if ch == '\\' && i + 1 < bytes.len() {
                let next = src[i + 1..].chars().next()?;
                out.push(next);
                i += 1 + next.len_utf8();
                continue;
            }
            if ch == '"' {
                return Some((out, i + 1));
            }
            out.push(ch);
            i += ch.len_utf8();
        }
        None
    }

    fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    #[test]
    fn english_app_i18n_labels_contain_no_cjk() {
        for mode in [
            AspectMode::Original,
            AspectMode::Ratio16x9,
            AspectMode::Ratio4x3,
            AspectMode::Ratio21x9,
            AspectMode::FillCrop,
        ] {
            let en = aspect_label(UiLocale::En, mode);
            assert!(!en.is_empty() && !contains_cjk(en), "{mode:?}: {en}");
        }
        for profile in VideoEqProfile::ALL {
            let en = video_eq_profile_label(UiLocale::En, profile);
            assert!(!en.is_empty() && !contains_cjk(en), "{profile:?}: {en}");
        }
        for mode in AudioChannelsMode::ALL {
            let en = audio_channels_label(UiLocale::En, mode);
            assert!(!en.is_empty() && !contains_cjk(en), "{mode:?}: {en}");
        }
        for mode in AudioPassthroughMode::ALL {
            let en = audio_passthrough_label(UiLocale::En, mode);
            assert!(!en.is_empty() && !contains_cjk(en), "{mode:?}: {en}");
        }
        for preset in AudioEqPreset::ALL {
            let en = audio_eq_preset_label(UiLocale::En, preset);
            assert!(!en.is_empty() && !contains_cjk(en), "{preset:?}: {en}");
        }
        assert!(!contains_cjk(default_plugin_media_title(UiLocale::En)));
        assert!(!contains_cjk(audio_kind_label(UiLocale::En)));
        assert!(!contains_cjk(&hwdec_badge(UiLocale::En, "no")));
        assert!(!contains_cjk(&theme_select_error_label(
            UiLocale::En,
            ErrorCode::Denied
        )));
        assert_ne!(
            theme_select_error_label(UiLocale::ZhHans, ErrorCode::Denied),
            theme_select_error_label(UiLocale::En, ErrorCode::Denied)
        );
        assert!(!contains_cjk(&theme_select_error_label(
            UiLocale::En,
            ErrorCode::InvalidArgument
        )));
    }

    #[test]
    fn ui_bilingual_pick_parity_and_zero_stray_cjk_in_settings() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let iris_src = manifest_dir.join("../iris/src");
        let app_src = manifest_dir.join("src");
        let mut all_files = Vec::new();
        collect_rs_files(&iris_src, &mut all_files);
        collect_rs_files(&app_src, &mut all_files);
        assert!(!all_files.is_empty());

        let mut pick_count = 0usize;
        for path in &all_files {
            let raw = std::fs::read_to_string(path).expect("read source file");
            let code = strip_tests_and_comments(&raw);
            let mut offset = 0usize;
            while let Some(rel) = code[offset..].find(".pick(") {
                let mut pos = offset + rel + ".pick(".len();
                let rest = &code[pos..];
                let ws1 = rest.len() - rest.trim_start().len();
                pos += ws1;
                if let Some((zh, after_zh)) = parse_quoted_string(&code, pos) {
                    let after_comma = code[after_zh..].trim_start();
                    if let Some(after_comma) = after_comma.strip_prefix(',') {
                        let en_start = code.len() - after_comma.trim_start().len();
                        if let Some((en, after_en)) = parse_quoted_string(&code, en_start) {
                            pick_count += 1;
                            assert!(
                                !zh.trim().is_empty() && !en.trim().is_empty(),
                                "empty .pick() literal in {}",
                                path.display()
                            );
                            assert!(
                                !contains_cjk(&en) || en == "简体中文",
                                "unexpected CJK in English .pick() arg in {}: {en:?}",
                                path.display()
                            );
                            offset = after_en;
                            continue;
                        }
                    }
                }
                offset += rel + ".pick(".len();
            }
        }
        assert!(
            pick_count >= 500,
            "expected >= 500 .pick() calls across UI/app, found {pick_count}"
        );

        // Every settings UI file must delegate all localized copy to `ui/strings/settings/`.
        let mut settings_files = Vec::new();
        collect_rs_files(&iris_src.join("ui/settings"), &mut settings_files);
        assert!(settings_files.len() >= 10);
        for path in &settings_files {
            let raw = std::fs::read_to_string(path).expect("read settings file");
            let code = strip_tests_and_comments(&raw);
            let mut i = 0usize;
            while i < code.len() {
                if code.as_bytes()[i] == b'"'
                    && let Some((lit, next)) = parse_quoted_string(&code, i)
                {
                    assert!(
                        !contains_cjk(&lit) || lit == "简体中文",
                        "stray CJK literal in {}: {lit:?}",
                        path.display()
                    );
                    i = next;
                    continue;
                }
                i += code[i..].chars().next().map_or(1, char::len_utf8);
            }
        }

        // Verify compat hooks are fully cleaned up across `crates/iris/src`.
        let mut iris_files = Vec::new();
        collect_rs_files(&iris_src, &mut iris_files);
        for path in &iris_files {
            let raw = std::fs::read_to_string(path).expect("read iris file");
            let code = strip_tests_and_comments(&raw);
            for forbidden in [
                "REVEAL_IN_FILE_MANAGER_LABEL",
                "FILE_ASSOC_SECTION_TITLE",
                "pub(in crate::ui) fn stepper(",
            ] {
                assert!(
                    !code.contains(forbidden),
                    "stale WP-10C1 compat wrapper `{forbidden}` still present in {}",
                    path.display()
                );
            }
        }

        // Verify language selector & search index exist in `ui/strings/settings/mod.rs`.
        let settings_strings = std::fs::read_to_string(iris_src.join("ui/strings/settings/mod.rs"))
            .expect("read settings strings");
        assert!(settings_strings.contains("语言 / Language"));
        assert!(
            settings_strings.contains("language") && settings_strings.contains("语言"),
            "settings search index must include bilingual language keywords"
        );
    }
}
