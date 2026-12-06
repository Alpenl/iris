//! Bilingual (`zh-Hans` / `en`) playback chrome labels, capability badges, and canonical UI terminology.

use iris_api::v2::Capability;
pub(in crate::ui) use iris_app::{
    aspect_label_for as aspect_label, track_label_for as track_label,
};
use iris_core::catalog::SidebarMode;
use iris_core::locale::UiLocale;
use iris_core::player::AudioDevice;

pub(in crate::ui) const fn sidebar_mode_label(locale: UiLocale, mode: SidebarMode) -> &'static str {
    match mode {
        SidebarMode::Files => locale.pick("文件", "Files"),
        SidebarMode::Sources => locale.pick("数据源", "Sources"),
        SidebarMode::Queue => locale.pick("队列", "Queue"),
        SidebarMode::Plugins => locale.pick("插件", "Plugins"),
    }
}

pub(crate) const fn open_stream_label(locale: UiLocale) -> &'static str {
    locale.pick("打开网络流…", "Open Network Stream…")
}

pub(in crate::ui) const fn open_stream_dialog_title(locale: UiLocale) -> &'static str {
    locale.pick("打开网络流", "Open Network Stream")
}

pub(crate) const fn media_info_label(locale: UiLocale) -> &'static str {
    locale.pick("媒体详情", "Media Info")
}

pub(crate) const fn reset_appearance_label(locale: UiLocale) -> &'static str {
    locale.pick("恢复默认外观", "Reset Default Appearance")
}

/// One-time localized OSD hint shown when switching into hidden-titlebar / `Minimal` mode.
pub(in crate::ui) fn minimal_sidebar_hint(locale: UiLocale, key: Option<&str>) -> String {
    match key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) => match locale {
            UiLocale::ZhHans => format!("按 {k} 打开侧栏"),
            UiLocale::En => format!("Press {k} to open sidebar"),
        },
        None => locale
            .pick(
                "右键画面可打开侧栏或设置",
                "Right-click viewport for sidebar or settings",
            )
            .to_owned(),
    }
}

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
        Capability::UiSidebar => locale.pick("侧栏", "Sidebar"),
        Capability::UiStatus => locale.pick("状态栏", "Status Bar"),
        Capability::UiOverlay => locale.pick("画面叠加", "Video Overlay"),
        Capability::UiToolbar => locale.pick("工具栏", "Toolbar"),
        Capability::UiModal => locale.pick("插件表单", "Plugin Modals"),
        Capability::UiTheme => locale.pick("主题与样式", "Theme & Style"),
        Capability::NetHttp => locale.pick("HTTP 网络", "HTTP Network"),
        Capability::NetWs => locale.pick("WebSocket 网络", "WebSocket Network"),
        Capability::NetTcp => locale.pick("TCP 网络", "TCP Network"),
    }
}

#[cfg(test)]
mod tests {
    use iris_core::locale::UiLocale;

    use super::minimal_sidebar_hint;

    #[test]
    fn minimal_sidebar_hint_formats_bound_key_and_unbound_fallback() {
        assert_eq!(
            minimal_sidebar_hint(UiLocale::ZhHans, Some("Tab")),
            "按 Tab 打开侧栏"
        );
        assert_eq!(
            minimal_sidebar_hint(UiLocale::En, Some("Tab")),
            "Press Tab to open sidebar"
        );
        assert_eq!(
            minimal_sidebar_hint(UiLocale::En, Some("  ⌘B  ")),
            "Press ⌘B to open sidebar"
        );
        assert!(!minimal_sidebar_hint(UiLocale::ZhHans, None).is_empty());
        assert!(!minimal_sidebar_hint(UiLocale::En, Some("")).is_empty());
    }
}
