//! Bilingual (`zh-Hans` / `en`) playback chrome labels, capability badges, and canonical UI terminology.

pub(in crate::ui) use iris_app::i18n::capability_label;
pub(in crate::ui) use iris_app::{aspect_label, track_label};
use iris_core::catalog::{MediaFilter, SidebarMode};
use iris_core::locale::UiLocale;

use iris_core::player::AudioDevice;

pub(in crate::ui) const fn sidebar_mode_label(locale: UiLocale, mode: SidebarMode) -> &'static str {
    match mode {
        SidebarMode::Playlist => locale.pick("播放列表", "Playlist"),
        SidebarMode::Browse => locale.pick("浏览", "Browse"),
    }
}

pub(in crate::ui) const fn media_filter_label(
    locale: UiLocale,
    filter: MediaFilter,
) -> &'static str {
    match filter {
        MediaFilter::All => locale.pick("全部", "All"),
        MediaFilter::Video => locale.pick("视频", "Videos"),
        MediaFilter::Audio => locale.pick("音频", "Audio"),
        MediaFilter::Photo => locale.pick("图片", "Photos"),
        MediaFilter::FavoritesOnly => locale.pick("收藏", "Fav"),
    }
}

pub(in crate::ui) const fn media_filter_empty_label(
    locale: UiLocale,
    filter: MediaFilter,
) -> &'static str {
    match filter {
        MediaFilter::All => locale.pick("暂无匹配的目录条目", "No matching items"),
        MediaFilter::Video => {
            locale.pick("当前筛选下没有视频", "No videos match the current filter")
        }
        MediaFilter::Audio => locale.pick(
            "当前筛选下没有音频",
            "No audio files match the current filter",
        ),
        MediaFilter::Photo => {
            locale.pick("当前筛选下没有图片", "No photos match the current filter")
        }
        MediaFilter::FavoritesOnly => locale.pick("暂无收藏条目", "No favorite items"),
    }
}

l10n! {
    pub(in crate::ui) media_filter_show_all_label => ("显示全部", "Show All");
    pub(in crate::ui) media_filter_reset_label => ("重置筛选", "Reset Filter");
    pub(in crate::ui) media_filter_no_matches_label => ("暂无匹配的目录条目", "No matching items");
}

l10n! {
    pub(crate) open_stream_label => ("打开网络流…", "Open Network Stream…");
    pub(in crate::ui) open_stream_dialog_title => ("打开网络流", "Open Network Stream");
    pub(crate) media_info_label => ("媒体详情", "Media Info");
}

pub(in crate::ui) fn pin_toggle_label(
    locale: UiLocale,
    mode: iris_core::settings::AlwaysOnTopMode,
) -> &'static str {
    use iris_core::settings::AlwaysOnTopMode;
    match mode {
        AlwaysOnTopMode::Never => locale.pick("开启始终置顶", "Enable Always on Top"),
        AlwaysOnTopMode::Always => locale.pick("关闭始终置顶", "Disable Always on Top"),
        AlwaysOnTopMode::WhilePlaying => locale.pick("切为始终置顶", "Switch to Always on Top"),
    }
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
    use iris_core::locale::UiLocale;

    use super::super::assert_bilingual;

    #[test]
    fn pin_action_labels_follow_the_requested_mode_even_when_playback_changes() {
        use iris_app::WorkbenchController;
        use iris_core::keymap::Keymap;
        use iris_core::settings::{AlwaysOnTopMode::*, Settings};

        for playing in [true, false] {
            for (mode, next, zh, en) in [
                (Never, Always, "开启始终置顶", "Enable Always on Top"),
                (
                    WhilePlaying,
                    Always,
                    "切为始终置顶",
                    "Switch to Always on Top",
                ),
                (Always, Never, "关闭始终置顶", "Disable Always on Top"),
            ] {
                let settings = Settings {
                    always_on_top_mode: mode,
                    ..Default::default()
                };
                let mut wb = WorkbenchController::new(settings, Keymap::default());
                assert_eq!(super::pin_toggle_label(UiLocale::ZhHans, mode), zh);
                assert_eq!(super::pin_toggle_label(UiLocale::En, mode), en);
                let (pinned, _) = wb.toggle_always_on_top();
                assert_eq!(wb.settings().always_on_top_mode, next);
                assert_eq!(pinned, next.should_pin(playing));
                assert_eq!(pinned, next.should_pin(!playing));
            }
        }
    }

    #[test]
    fn media_filter_copy_covers_all_variants_bilingually() {
        use iris_core::catalog::MediaFilter;

        let all = [
            MediaFilter::All,
            MediaFilter::Video,
            MediaFilter::Audio,
            MediaFilter::Photo,
            MediaFilter::FavoritesOnly,
        ];
        for filter in all {
            assert_bilingual(
                super::media_filter_label(UiLocale::ZhHans, filter),
                super::media_filter_label(UiLocale::En, filter),
            );
            assert_bilingual(
                super::media_filter_empty_label(UiLocale::ZhHans, filter),
                super::media_filter_empty_label(UiLocale::En, filter),
            );
        }
    }
}
