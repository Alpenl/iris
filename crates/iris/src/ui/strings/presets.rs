//! Bilingual (`zh-Hans` / `en`) labels for built-in workspace presets and sidebar modes.

use iris_core::locale::UiLocale;
use iris_core::preset::{PresetManager, SidebarMode, WorkspacePreset};

pub(in crate::ui) const fn default_preset_name(locale: UiLocale) -> &'static str {
    locale.pick("默认工作区", "Default Workspace")
}

pub(in crate::ui) const fn default_custom_preset_name(locale: UiLocale) -> &'static str {
    locale.pick("自定义工作区", "Custom Workspace")
}

pub(in crate::ui) const fn sidebar_mode_label(locale: UiLocale, mode: SidebarMode) -> &'static str {
    match mode {
        SidebarMode::Files => locale.pick("目录", "Files"),
        SidebarMode::Sources => locale.pick("数据源", "Sources"),
        SidebarMode::Queue => locale.pick("队列", "Queue"),
        SidebarMode::Plugins => locale.pick("插件", "Plugins"),
    }
}

pub(in crate::ui) fn preset_name(locale: UiLocale, preset: &WorkspacePreset) -> &str {
    if preset.builtin {
        return match preset.id.as_str() {
            "default" => default_preset_name(locale),
            "cinema" => locale.pick("沉浸观影", "Cinema"),
            "review" => locale.pick("审片与选片", "Review & Cull"),
            "study" => locale.pick("精听与学习", "Study"),
            "pip" => locale.pick("小窗置顶", "Mini PiP"),
            _ => {
                let name = preset.name.trim();
                if name.is_empty() { &preset.id } else { name }
            }
        };
    }
    let name = preset.name.trim();
    if name.is_empty() {
        default_custom_preset_name(locale)
    } else {
        name
    }
}

pub(in crate::ui) fn preset_name_by_id<'a>(
    locale: UiLocale,
    presets: &'a PresetManager,
    id: &str,
) -> &'a str {
    presets
        .get(id)
        .map_or(default_preset_name(locale), |p| preset_name(locale, p))
}

pub(in crate::ui) fn preset_description(locale: UiLocale, preset: &WorkspacePreset) -> &str {
    if preset.builtin {
        return match preset.id.as_str() {
            "default" => locale.pick(
                "回到个人日常基线布局与播放偏好",
                "Return to your everyday layout and playback baseline",
            ),
            "cinema" => locale.pick(
                "收起侧栏、悬浮控制栏、OLED 暗房主题并自动连播下一集",
                "Collapsed sidebar, floating dock, OLED darkroom theme, and auto-next",
            ),
            "review" => locale.pick(
                "右侧宽目录、开启照片缩略图条、胶片暖灰主题并开启三分构图线",
                "Wide right sidebar, filmstrip on, warm studio theme, and rule-of-thirds guides",
            ),
            "study" => locale.pick(
                "左侧插件面板就绪、3 秒精细回退、1.25× 大字幕",
                "Left plugin panel ready, 3s fine seek step, and 1.25× subtitles",
            ),
            "pip" => locale.pick(
                "560×320 迷你窗口、自动置顶、隐藏冗余按钮与目录栏",
                "560×320 compact always-on-top window with minimal controls",
            ),
            _ => preset.description.trim(),
        };
    }
    preset.description.trim()
}
