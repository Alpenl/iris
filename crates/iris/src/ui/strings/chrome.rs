//! Bilingual (`zh-Hans` / `en`) playback chrome labels, capability badges, and canonical UI terminology.

use iris_api::v2::Capability;
pub(in crate::ui) use iris_app::{aspect_label, track_label};
use iris_core::catalog::SidebarMode;
use iris_core::locale::UiLocale;

use iris_core::player::AudioDevice;

pub(in crate::ui) const fn sidebar_mode_label(locale: UiLocale, mode: SidebarMode) -> &'static str {
    match mode {
        SidebarMode::Playlist => locale.pick("播放列表", "Playlist"),
        SidebarMode::Browse => locale.pick("浏览", "Browse"),
    }
}

l10n! {
    pub(crate) open_stream_label => ("打开网络流…", "Open Network Stream…");
    pub(in crate::ui) open_stream_dialog_title => ("打开网络流", "Open Network Stream");
    pub(crate) media_info_label => ("媒体详情", "Media Info");
}

pub(in crate::ui) const fn frame_toggle_label(locale: UiLocale, frameless: bool) -> &'static str {
    if frameless {
        locale.pick("恢复标准窗口", "Standard Window")
    } else {
        locale.pick("无边框窗口", "Frameless Window")
    }
}

l10n!(pub(crate) reset_appearance_label => ("恢复默认外观", "Reset Default Appearance"););

pub(in crate::ui) fn audio_device_label(
    locale: UiLocale,
    dev: &AudioDevice,
    verbose_auto: bool,
) -> String {
    if dev.name == "auto" {
        return if verbose_auto {
            locale.pick("自动选择（跟随系统默认）", "Auto (Follow System Default)")
        } else {
            locale.pick("自动选择设备", "Auto Device")
        }
        .to_string();
    }
    let desc = dev.description.trim();
    if desc.is_empty() {
        dev.name.clone()
    } else {
        desc.to_string()
    }
}

pub(in crate::ui) fn chapter_title(locale: UiLocale, index: usize, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        match locale {
            UiLocale::ZhHans => format!("第 {} 章", index + 1),
            UiLocale::En => format!("Chapter {}", index + 1),
        }
    } else {
        trimmed.to_string()
    }
}

pub(in crate::ui) const fn capability_label(locale: UiLocale, cap: Capability) -> &'static str {
    match cap {
        Capability::ReadState => locale.pick(
            "读取播放状态与媒体身份",
            "Read Playback State & Media Identity",
        ),
        Capability::ControlPlayback => locale.pick("控制播放", "Control Playback"),
        Capability::MediaSource => locale.pick("媒体数据源", "Media Source"),
        Capability::UrlResolver => locale.pick("解析媒体网址", "Resolve Media URLs"),
        Capability::MediaEnhance => locale.pick("添加媒体增强", "Media Enhancements"),
        Capability::Annotations => locale.pick("编辑已授权的标注", "Edit Authorized Annotations"),
        Capability::Secrets => locale.pick("私有凭据", "Private Credentials"),
        Capability::Notifications => locale.pick("通知", "Notifications"),
        Capability::UiDockPanel => {
            locale.pick("可停靠和独立显示的面板", "Dockable and detached panels")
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
        Capability::UiSidebar => locale.pick("侧栏", "Sidebar"),
        Capability::UiStatus => locale.pick("状态栏", "Status Bar"),
        Capability::UiOverlay => locale.pick("画面叠加", "Video Overlay"),
        Capability::UiToolbar => locale.pick("工具栏", "Toolbar"),
        Capability::UiModal => locale.pick("插件表单", "Plugin Modals"),
        Capability::UiTheme => locale.pick("主题与样式", "Theme & Style"),
        Capability::UploadSelection => locale.pick("上传已确认的文件", "Upload Selected Files"),
        Capability::NetHttp => locale.pick("HTTP 网络", "HTTP Network"),
        Capability::NetWs => locale.pick("WebSocket 网络", "WebSocket Network"),
        Capability::NetTcp => locale.pick("TCP 网络", "TCP Network"),
        Capability::ReadChapters => locale.pick("读取章节列表", "Read Chapters"),
        Capability::SubtitleTranslate => locale.pick("受限字幕翻译", "Scoped Subtitle Translation"),
    }
}

pub(in crate::ui) fn temp_speed_boost_hud(
    locale: UiLocale,
    rate: iris_core::settings::HoldSpeedBoostRate,
) -> String {
    format!(
        "{} · {}",
        locale.pick("临时倍速", "Speed Boost"),
        rate.label()
    )
}

#[cfg(test)]
mod tests {
    use iris_api::v2::Capability;
    use iris_core::locale::UiLocale;

    use super::capability_label;

    fn has_cjk(s: &str) -> bool {
        s.chars().any(|c| {
            ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3000}'..='\u{303F}').contains(&c)
        })
    }

    #[test]
    fn capability_labels_cover_all_variants_bilingually() {
        let all = [
            Capability::ReadState,
            Capability::ControlPlayback,
            Capability::MediaSource,
            Capability::UrlResolver,
            Capability::MediaEnhance,
            Capability::Annotations,
            Capability::Secrets,
            Capability::Notifications,
            Capability::UiSidebar,
            Capability::UiStatus,
            Capability::UiOverlay,
            Capability::UiToolbar,
            Capability::UiModal,
            Capability::UiTheme,
            Capability::NetHttp,
            Capability::NetWs,
            Capability::NetTcp,
            Capability::ReadChapters,
            Capability::ReadMediaAudio,
            Capability::SubtitleTranslate,
        ];
        for cap in all {
            let zh = capability_label(UiLocale::ZhHans, cap);
            let en = capability_label(UiLocale::En, cap);
            assert!(!zh.is_empty() && !en.is_empty() && zh != en);
            assert!(!has_cjk(en), "unexpected CJK in EN capability label: {en}");
        }
    }
}
