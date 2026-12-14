//! Centralized bilingual (`zh-Hans` / `en`) copy for workspace & plugin presets:
//! built-in names/descriptions, top-right pill & popover, Save/Edit dialogs,
//! Settings -> Appearance -> Presets, shortcuts, plugin detail, and consent cards.

use iris_core::locale::UiLocale;
use iris_core::preset::{PresetOrigin, WorkspacePreset};
use iris_core::settings::{DockStyle, WindowFrame};

use crate::theme::builtin_theme_id;

pub(in crate::ui) const fn default_preset_name(loc: UiLocale) -> &'static str {
    loc.pick("默认工作区", "Default")
}

pub(in crate::ui) fn preset_display_name(loc: UiLocale, preset: &WorkspacePreset) -> String {
    match preset.id.as_str() {
        "default" => default_preset_name(loc).to_owned(),
        "cinema" => loc.pick("沉浸观影", "Cinema").to_owned(),
        "study" => loc.pick("精听学习", "Study").to_owned(),
        "compact" => loc.pick("小窗置顶", "Compact").to_owned(),
        _ => preset.name.clone(),
    }
}

pub(in crate::ui) fn preset_display_description(loc: UiLocale, preset: &WorkspacePreset) -> String {
    match preset.id.as_str() {
        "default" => loc
            .pick(
                "恢复你的个人基线设置与默认工作区布局",
                "Restore your personal baseline settings and default workspace",
            )
            .to_owned(),
        "cinema" => loc
            .pick(
                "OLED 纯黑配色、无边框、悬浮胶囊控制栏、收起侧栏",
                "Pure black OLED theme, frameless window, floating controls, sidebar hidden",
            )
            .to_owned(),
        "study" => loc
            .pick(
                "控制栏逐帧与 A-B 按钮、3 秒精细快退快进、1.15× 字幕缩放、变速音调校正",
                "Frame-step & A-B dock buttons, 3s seek step, 1.15× subtitle scale, pitch correction",
            )
            .to_owned(),
        "compact" => loc
            .pick(
                "640×360 小窗、窗口置顶、无边框与窗口贴合视频",
                "640×360 compact window, always on top, frameless, fit to video",
            )
            .to_owned(),
        _ => preset.description.clone(),
    }
}

pub(in crate::ui) fn pill_tooltip(loc: UiLocale, active_name: &str, modified: bool) -> String {
    match (loc, modified) {
        (UiLocale::ZhHans, true) => {
            format!("工作区预设：{active_name}（已微调）· 点击切换或保存")
        }
        (UiLocale::ZhHans, false) => format!("工作区预设：{active_name} · 点击快速切换或保存"),
        (UiLocale::En, true) => {
            format!("Workspace Preset: {active_name} (Modified) · Click to switch or save")
        }
        (UiLocale::En, false) => {
            format!("Workspace Preset: {active_name} · Click to switch or save")
        }
    }
}

pub(in crate::ui) const fn popover_title(loc: UiLocale) -> &'static str {
    loc.pick("工作区预设", "Workspace Presets")
}

pub(in crate::ui) const fn section_builtin(loc: UiLocale) -> &'static str {
    loc.pick("内置预设", "Built-in Presets")
}

pub(in crate::ui) const fn section_plugins(loc: UiLocale) -> &'static str {
    loc.pick("插件模式", "Plugin Presets")
}

pub(in crate::ui) const fn section_custom(loc: UiLocale) -> &'static str {
    loc.pick("我的预设", "My Presets")
}

pub(in crate::ui) const fn modified_badge(loc: UiLocale) -> &'static str {
    loc.pick("已微调", "Modified")
}

pub(in crate::ui) const fn active_badge(loc: UiLocale) -> &'static str {
    loc.pick("当前", "Active")
}

pub(in crate::ui) const fn builtin_origin_badge(loc: UiLocale) -> &'static str {
    loc.pick("内置", "Built-in")
}

pub(in crate::ui) const fn custom_origin_badge(loc: UiLocale) -> &'static str {
    loc.pick("自定义", "Custom")
}

pub(in crate::ui) const fn save_new_action(loc: UiLocale) -> &'static str {
    loc.pick("+ 保存当前状态为新预设…", "+ Save Current as New Preset…")
}

pub(in crate::ui) fn update_active_action(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("↻ 更新「{name}」"),
        UiLocale::En => format!("↻ Update \"{name}\""),
    }
}

pub(in crate::ui) const fn reapply_active_action(loc: UiLocale) -> &'static str {
    loc.pick("↺ 还原到预设初始状态", "↺ Reset Preset Changes")
}

pub(in crate::ui) const fn manage_presets_action(loc: UiLocale) -> &'static str {
    loc.pick("管理全部预设…", "Manage Presets…")
}

pub(in crate::ui) const fn return_default_preset_action(loc: UiLocale) -> &'static str {
    loc.pick("退回默认预设", "Return to Default Preset")
}

pub(in crate::ui) const fn switch_preset_action(loc: UiLocale) -> &'static str {
    loc.pick("切换预设…", "Switch Preset…")
}

// ── Save / Edit dialogs ───────────────────────────────────────────────────────

pub(in crate::ui) const fn save_dialog_title(loc: UiLocale) -> &'static str {
    loc.pick("保存为新预设", "Save as New Preset")
}

pub(in crate::ui) const fn save_dialog_submit(loc: UiLocale) -> &'static str {
    loc.pick("保存预设", "Save Preset")
}

pub(in crate::ui) const fn edit_dialog_title(loc: UiLocale) -> &'static str {
    loc.pick("编辑预设信息", "Edit Preset")
}

pub(in crate::ui) const fn edit_dialog_submit(loc: UiLocale) -> &'static str {
    loc.pick("保存修改", "Save Changes")
}

pub(in crate::ui) const fn name_label(loc: UiLocale) -> &'static str {
    loc.pick("预设名称", "Preset Name")
}

pub(in crate::ui) const fn name_placeholder(loc: UiLocale) -> &'static str {
    loc.pick(
        "例如：夜间追番、外语精听、双屏审片",
        "e.g. Night Cinema, Language Study",
    )
}

pub(in crate::ui) const fn desc_label(loc: UiLocale) -> &'static str {
    loc.pick("简短说明（可选）", "Description (optional)")
}

pub(in crate::ui) const fn desc_placeholder(loc: UiLocale) -> &'static str {
    loc.pick(
        "记录此预设的适用场景",
        "Notes about when to use this preset",
    )
}

pub(in crate::ui) const fn default_new_preset_name(loc: UiLocale) -> &'static str {
    loc.pick("自定义预设", "Custom Preset")
}

pub(in crate::ui) const fn scope_heading(loc: UiLocale) -> &'static str {
    loc.pick("要保存到此预设的内容", "Include in This Preset")
}

pub(in crate::ui) const fn scope_layout_label(loc: UiLocale) -> &'static str {
    loc.pick(
        "界面与布局（主题、窗口与控制栏、缩放、侧栏、窗口置顶、OSD）",
        "Appearance & Layout (theme, window & controls, UI scale, sidebar, pin, OSD)",
    )
}

pub(in crate::ui) fn scope_window_size_label(loc: UiLocale, size: Option<(f32, f32)>) -> String {
    match (loc, size) {
        (UiLocale::ZhHans, Some((w, h))) => {
            format!(
                "同时记住当前窗口尺寸（{}×{}）",
                w.round() as i32,
                h.round() as i32
            )
        }
        (UiLocale::ZhHans, None) => "同时记住当前窗口尺寸".to_owned(),
        (UiLocale::En, Some((w, h))) => format!(
            "Also remember current window size ({}×{})",
            w.round() as i32,
            h.round() as i32
        ),
        (UiLocale::En, None) => "Also remember current window size".to_owned(),
    }
}

pub(in crate::ui) const fn scope_playback_label(loc: UiLocale) -> &'static str {
    loc.pick(
        "播放、字幕与音频偏好（步长、播完行为、字幕样式、音效）",
        "Playback, Subtitle & Audio preferences (seek step, EOF, subtitles, EQ)",
    )
}

pub(in crate::ui) const fn scope_plugins_label(loc: UiLocale) -> &'static str {
    loc.pick("插件启用 / 禁用状态", "Enabled / disabled plugin states")
}

pub(in crate::ui) const fn scope_empty_error(loc: UiLocale) -> &'static str {
    loc.pick(
        "请至少勾选一项要保存的预设维度",
        "Select at least one category to include in this preset",
    )
}

pub(in crate::ui) const fn name_empty_error(loc: UiLocale) -> &'static str {
    loc.pick("请输入预设名称", "Enter a preset name")
}

pub(in crate::ui) const fn name_too_long_error(loc: UiLocale) -> &'static str {
    loc.pick(
        "预设名称不能超过 64 字节（约 21 个中文字符）",
        "Preset name cannot exceed 64 UTF-8 bytes",
    )
}

pub(in crate::ui) const fn desc_too_long_error(loc: UiLocale) -> &'static str {
    loc.pick(
        "预设说明不能超过 160 字节",
        "Preset description cannot exceed 160 UTF-8 bytes",
    )
}

pub(in crate::ui) const fn text_control_error(loc: UiLocale) -> &'static str {
    loc.pick(
        "名称或说明包含不允许的控制字符",
        "Name or description contains disallowed control characters",
    )
}

pub(in crate::ui) const fn write_blocked_error(loc: UiLocale) -> &'static str {
    loc.pick(
        "presets.json 处于损坏保护锁定状态，无法保存修改",
        "presets.json is write-protected due to a parse failure; changes cannot be saved",
    )
}

pub(in crate::ui) const fn save_preset_failed_error(loc: UiLocale) -> &'static str {
    loc.pick(
        "保存预设失败（可能已达自定义预设数量上限或磁盘写入失败）",
        "Failed to save preset (custom preset limit reached or disk write error)",
    )
}

// ── Settings -> Appearance -> Presets ─────────────────────────────────────────

pub(in crate::ui) const fn settings_heading(loc: UiLocale) -> &'static str {
    loc.pick("工作区预设与插件模式", "Workspace Presets & Plugin Modes")
}

pub(in crate::ui) const fn settings_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "一键切换界面、布局、播放偏好与插件模式；切回「默认工作区」始终还原你的个人基线设置。",
        "Switch appearance, layout, playback preferences, and plugin modes in one click; returning to Default always restores your personal baseline.",
    )
}

pub(in crate::ui) const fn active_card_label(loc: UiLocale) -> &'static str {
    loc.pick("当前生效预设", "Active Preset")
}

pub(in crate::ui) const fn save_current_btn(loc: UiLocale) -> &'static str {
    loc.pick("保存当前为新预设", "Save Current as Preset")
}

pub(in crate::ui) const fn switch_btn(loc: UiLocale) -> &'static str {
    loc.pick("切换", "Switch")
}

pub(in crate::ui) const fn update_btn(loc: UiLocale) -> &'static str {
    loc.pick("覆盖更新", "Update")
}

pub(in crate::ui) const fn reapply_btn(loc: UiLocale) -> &'static str {
    loc.pick("还原预设", "Reapply")
}

pub(in crate::ui) const fn duplicate_btn(loc: UiLocale) -> &'static str {
    loc.pick("复制为自定义", "Duplicate")
}

pub(in crate::ui) const fn edit_btn(loc: UiLocale) -> &'static str {
    loc.pick("编辑", "Edit")
}

pub(in crate::ui) const fn delete_btn(loc: UiLocale) -> &'static str {
    loc.pick("删除", "Delete")
}

pub(in crate::ui) const fn custom_empty_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "尚未保存自定义预设。调整好主题、侧栏、播放参数后，点击右上角预设下拉菜单或上方按钮即可保存。",
        "No custom presets yet. Adjust your theme, sidebar, or playback settings, then save from the top-right preset switcher or the button above.",
    )
}

pub(in crate::ui) fn duplicate_copy_name(loc: UiLocale, source_name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("{source_name}（副本）"),
        UiLocale::En => format!("{source_name} (Copy)"),
    }
}

pub(in crate::ui) fn preset_summary_tags(loc: UiLocale, preset: &WorkspacePreset) -> Vec<String> {
    let mut tags = Vec::new();
    if let Some(layout) = &preset.layout {
        if let Some(theme_id) = &layout.theme_id {
            let label = match builtin_theme_id(theme_id).unwrap_or(theme_id) {
                "graphite" => loc.pick("石墨", "Graphite").to_owned(),
                "oled" => "OLED".to_owned(),
                "glacier" => loc.pick("冰川", "Glacier").to_owned(),
                "studio" => loc.pick("工作室", "Studio").to_owned(),
                "daylight" => loc.pick("日光", "Daylight").to_owned(),
                "paper" => loc.pick("纸张", "Paper").to_owned(),
                id if id.starts_with("plugin:") => loc.pick("插件主题", "Plugin Theme").to_owned(),
                other => other.to_owned(),
            };
            tags.push(label);
        }
        if let Some(frame) = layout.window_frame {
            tags.push(
                match frame {
                    WindowFrame::Standard => loc.pick("标准窗口", "Standard Window"),
                    WindowFrame::Frameless => loc.pick("无边框", "Frameless"),
                }
                .to_owned(),
            );
        }
        if let Some(dock) = layout.dock_style {
            tags.push(
                match dock {
                    DockStyle::Standard => loc.pick("贴底控制栏", "Bottom Bar"),
                    DockStyle::Floating => loc.pick("悬浮胶囊", "Floating Controls"),
                }
                .to_owned(),
            );
        }
        if layout.dock_precision_controls == Some(true) {
            tags.push(
                loc.pick("控制栏精修工具", "Dock Precision Controls")
                    .to_owned(),
            );
        }
        if let Some(size) = layout.ui_size {
            tags.push(ui_size_label(size, loc));
        }
        if layout.always_on_top == Some(true) {
            tags.push(loc.pick("置顶", "Pinned").to_owned());
        }
        if let Some((w, h)) = layout.window_size {
            tags.push(format!("{}×{}", w.round() as i32, h.round() as i32));
        }
    }
    if preset.open_source.is_some() {
        tags.push(loc.pick("自动打开数据源", "Opens Source").to_owned());
    }
    if preset.playback.is_some() {
        tags.push(loc.pick("播放偏好", "Playback").to_owned());
    }
    if preset.plugins.is_some() {
        tags.push(loc.pick("插件状态", "Plugins").to_owned());
    }
    tags
}

pub(in crate::ui) fn preset_origin_badge(loc: UiLocale, origin: &PresetOrigin) -> String {
    match origin {
        PresetOrigin::Builtin => builtin_origin_badge(loc).to_owned(),
        PresetOrigin::Custom => custom_origin_badge(loc).to_owned(),
        PresetOrigin::Plugin { plugin_name, .. } => plugin_name.clone(),
    }
}

// ── Shortcuts & Palette ───────────────────────────────────────────────────────

pub(in crate::ui) const fn preset_shortcuts_section(loc: UiLocale) -> &'static str {
    loc.pick("工作区预设直达", "Workspace Preset Shortcuts")
}

pub(in crate::ui) const fn preset_shortcut_filter_chip(loc: UiLocale) -> &'static str {
    loc.pick("预设", "Presets")
}

pub(in crate::ui) const fn preset_shortcut_badge(loc: UiLocale) -> &'static str {
    loc.pick("预设", "Preset")
}

pub(in crate::ui) const PRESET_SHORTCUT_KEYWORDS: &str = "preset workspace mode 预设 模式 工作区";

pub(in crate::ui) fn palette_preset_title(loc: UiLocale, name: &str, active: bool) -> String {
    let tag = if active {
        loc.pick(" [当前]", " [Active]")
    } else {
        ""
    };
    match loc {
        UiLocale::ZhHans => format!("预设：切换到 {name}{tag}"),
        UiLocale::En => format!("Preset: Switch to {name}{tag}"),
    }
}

pub(in crate::ui) const fn palette_save_preset_title(loc: UiLocale) -> &'static str {
    loc.pick(
        "预设：保存当前状态为新预设…",
        "Preset: Save Current as New Preset…",
    )
}

pub(in crate::ui) const fn palette_save_preset_sub(loc: UiLocale) -> &'static str {
    loc.pick(
        "捕获当前主题、布局、播放参数或插件状态，便于右上角一键切换",
        "Capture current theme, layout, playback, or plugin state for quick switching",
    )
}

// ── Plugin detail & consent ───────────────────────────────────────────────────

pub(in crate::ui) const fn consent_presets_heading(loc: UiLocale) -> &'static str {
    loc.pick("包含的工作区预设", "Workspace Preset Included")
}

pub(in crate::ui) const fn plugin_contrib_presets_title(loc: UiLocale) -> &'static str {
    loc.pick("工作区预设", "Workspace Preset")
}

pub(in crate::ui) const fn plugin_contrib_preset_apply_btn(loc: UiLocale) -> &'static str {
    loc.pick("启用预设", "Apply Preset")
}

pub(in crate::ui) const fn plugin_contrib_preset_exit_btn(loc: UiLocale) -> &'static str {
    loc.pick("当前生效 · 退出", "Active · Exit")
}

pub(in crate::ui) fn plugin_contrib_presets_desc(
    loc: UiLocale,
    name: &str,
    enabled: bool,
) -> String {
    match (loc, enabled) {
        (UiLocale::ZhHans, true) => {
            format!("提供快捷预设「{name}」，可在右上角预设菜单中一键切换")
        }
        (UiLocale::ZhHans, false) => {
            format!("包含预设「{name}」，启用插件后可在右上角菜单切换")
        }
        (UiLocale::En, true) => {
            format!("Provides quick preset \"{name}\" in the top-right preset switcher")
        }
        (UiLocale::En, false) => {
            format!("Includes preset \"{name}\"; enable the plugin to apply it")
        }
    }
}

// ── Toasts ────────────────────────────────────────────────────────────────────

pub(in crate::ui) fn switched_toast(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已切换预设：{name}"),
        UiLocale::En => format!("Switched preset: {name}"),
    }
}

pub(in crate::ui) fn reapplied_toast(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已还原预设：{name}"),
        UiLocale::En => format!("Reapplied preset: {name}"),
    }
}

pub(in crate::ui) fn saved_toast(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已保存新预设：{name}"),
        UiLocale::En => format!("Saved preset: {name}"),
    }
}

pub(in crate::ui) fn updated_toast(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已更新预设：{name}"),
        UiLocale::En => format!("Updated preset: {name}"),
    }
}

pub(in crate::ui) fn renamed_toast(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已更新预设信息：{name}"),
        UiLocale::En => format!("Updated preset details: {name}"),
    }
}

pub(in crate::ui) fn duplicated_toast(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已复制为自定义预设：{name}"),
        UiLocale::En => format!("Duplicated as custom preset: {name}"),
    }
}

pub(in crate::ui) fn deleted_toast(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已删除预设：{name}"),
        UiLocale::En => format!("Deleted preset: {name}"),
    }
}

pub(in crate::ui) const fn fallback_default_toast(loc: UiLocale) -> &'static str {
    loc.pick(
        "当前插件预设已不可用，已回退到默认工作区",
        "Active plugin preset is no longer available; restored Default workspace",
    )
}

// ── Preset active-stream conflict guard ───────────────────────────────────────

#[allow(dead_code)]
pub(in crate::ui) const fn stream_guard_title(loc: UiLocale) -> &'static str {
    loc.pick(
        "切换预设将中断其他窗口的播放流",
        "Switching Preset Will Interrupt Active Streams",
    )
}

#[allow(dead_code)]
pub(in crate::ui) fn stream_guard_desc(
    loc: UiLocale,
    preset_name: &str,
    affected_count: usize,
) -> String {
    match loc {
        UiLocale::ZhHans => format!(
            "切换到「{preset_name}」会停用正在为其他窗口供流的 {affected_count} 个插件。继续切换将立即中断这些窗口的远程播放。"
        ),
        UiLocale::En => format!(
            "Switching to \"{preset_name}\" will disable {affected_count} plugin(s) currently streaming media in other windows. Continuing will interrupt those streams."
        ),
    }
}

#[allow(dead_code)]
pub(in crate::ui) const fn stream_guard_plugins_heading(loc: UiLocale) -> &'static str {
    loc.pick("受影响的供流插件", "Affected Streaming Plugins")
}

#[allow(dead_code)]
pub(in crate::ui) const fn stream_guard_confirm_btn(loc: UiLocale) -> &'static str {
    loc.pick("仍然切换预设", "Switch Anyway")
}

#[allow(dead_code)]
pub(in crate::ui) const fn stream_guard_cancel_btn(loc: UiLocale) -> &'static str {
    loc.pick("取消切换", "Cancel")
}

pub(crate) fn ui_size_label(size: iris_core::settings::UiSize, loc: UiLocale) -> String {
    format!(
        "{}{}{}",
        super::settings::ui_size_title(loc),
        loc.pick("：", ": "),
        ui_size_name(size, loc)
    )
}

pub(crate) fn ui_size_name(size: iris_core::settings::UiSize, loc: UiLocale) -> &'static str {
    use iris_core::settings::UiSize;
    match size {
        UiSize::Small => loc.pick("小", "Small"),
        UiSize::Standard => loc.pick("标准", "Standard"),
        UiSize::Large => loc.pick("大", "Large"),
        UiSize::XLarge => loc.pick("特大", "Extra large"),
    }
}

#[cfg(test)]
mod tests {
    use iris_core::locale::UiLocale;
    use iris_core::preset::{LayoutPatch, PresetManager, PresetOrigin, WorkspacePreset};

    use super::*;

    fn has_cjk(s: &str) -> bool {
        s.chars().any(|c| {
            ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3000}'..='\u{303F}').contains(&c)
        })
    }

    #[test]
    fn every_builtin_theme_tag_is_labelled_under_both_host_and_api_ids() {
        let tags = |id: &str| {
            let mut preset = PresetManager::builtin_presets().remove(0);
            preset.layout = Some(LayoutPatch {
                theme_id: Some(id.into()),
                ..Default::default()
            });
            preset_summary_tags(UiLocale::En, &preset)
        };
        for id in crate::theme::BUILTIN_THEMES
            .iter()
            .map(|t| t.id)
            .chain(iris_api::BUILTIN_THEME_IDS.iter().copied())
        {
            assert_ne!(tags(id), [id], "{id} shows its raw ID");
        }
    }

    #[test]
    fn preset_strings_are_bilingual_with_zero_cjk_in_en() {
        let static_pairs: &[(&str, &str)] = &[
            (popover_title(UiLocale::ZhHans), popover_title(UiLocale::En)),
            (
                section_builtin(UiLocale::ZhHans),
                section_builtin(UiLocale::En),
            ),
            (
                section_plugins(UiLocale::ZhHans),
                section_plugins(UiLocale::En),
            ),
            (
                section_custom(UiLocale::ZhHans),
                section_custom(UiLocale::En),
            ),
            (
                modified_badge(UiLocale::ZhHans),
                modified_badge(UiLocale::En),
            ),
            (active_badge(UiLocale::ZhHans), active_badge(UiLocale::En)),
            (
                builtin_origin_badge(UiLocale::ZhHans),
                builtin_origin_badge(UiLocale::En),
            ),
            (
                custom_origin_badge(UiLocale::ZhHans),
                custom_origin_badge(UiLocale::En),
            ),
            (
                save_new_action(UiLocale::ZhHans),
                save_new_action(UiLocale::En),
            ),
            (
                reapply_active_action(UiLocale::ZhHans),
                reapply_active_action(UiLocale::En),
            ),
            (
                manage_presets_action(UiLocale::ZhHans),
                manage_presets_action(UiLocale::En),
            ),
            (
                save_dialog_title(UiLocale::ZhHans),
                save_dialog_title(UiLocale::En),
            ),
            (
                save_dialog_submit(UiLocale::ZhHans),
                save_dialog_submit(UiLocale::En),
            ),
            (
                edit_dialog_title(UiLocale::ZhHans),
                edit_dialog_title(UiLocale::En),
            ),
            (
                edit_dialog_submit(UiLocale::ZhHans),
                edit_dialog_submit(UiLocale::En),
            ),
            (name_label(UiLocale::ZhHans), name_label(UiLocale::En)),
            (
                name_placeholder(UiLocale::ZhHans),
                name_placeholder(UiLocale::En),
            ),
            (desc_label(UiLocale::ZhHans), desc_label(UiLocale::En)),
            (
                desc_placeholder(UiLocale::ZhHans),
                desc_placeholder(UiLocale::En),
            ),
            (
                default_new_preset_name(UiLocale::ZhHans),
                default_new_preset_name(UiLocale::En),
            ),
            (scope_heading(UiLocale::ZhHans), scope_heading(UiLocale::En)),
            (
                scope_layout_label(UiLocale::ZhHans),
                scope_layout_label(UiLocale::En),
            ),
            (
                scope_playback_label(UiLocale::ZhHans),
                scope_playback_label(UiLocale::En),
            ),
            (
                scope_plugins_label(UiLocale::ZhHans),
                scope_plugins_label(UiLocale::En),
            ),
            (
                scope_empty_error(UiLocale::ZhHans),
                scope_empty_error(UiLocale::En),
            ),
            (
                name_empty_error(UiLocale::ZhHans),
                name_empty_error(UiLocale::En),
            ),
            (
                name_too_long_error(UiLocale::ZhHans),
                name_too_long_error(UiLocale::En),
            ),
            (
                desc_too_long_error(UiLocale::ZhHans),
                desc_too_long_error(UiLocale::En),
            ),
            (
                text_control_error(UiLocale::ZhHans),
                text_control_error(UiLocale::En),
            ),
            (
                write_blocked_error(UiLocale::ZhHans),
                write_blocked_error(UiLocale::En),
            ),
            (
                save_preset_failed_error(UiLocale::ZhHans),
                save_preset_failed_error(UiLocale::En),
            ),
            (
                settings_heading(UiLocale::ZhHans),
                settings_heading(UiLocale::En),
            ),
            (settings_hint(UiLocale::ZhHans), settings_hint(UiLocale::En)),
            (
                active_card_label(UiLocale::ZhHans),
                active_card_label(UiLocale::En),
            ),
            (
                save_current_btn(UiLocale::ZhHans),
                save_current_btn(UiLocale::En),
            ),
            (switch_btn(UiLocale::ZhHans), switch_btn(UiLocale::En)),
            (update_btn(UiLocale::ZhHans), update_btn(UiLocale::En)),
            (reapply_btn(UiLocale::ZhHans), reapply_btn(UiLocale::En)),
            (duplicate_btn(UiLocale::ZhHans), duplicate_btn(UiLocale::En)),
            (edit_btn(UiLocale::ZhHans), edit_btn(UiLocale::En)),
            (delete_btn(UiLocale::ZhHans), delete_btn(UiLocale::En)),
            (
                custom_empty_hint(UiLocale::ZhHans),
                custom_empty_hint(UiLocale::En),
            ),
            (
                preset_shortcuts_section(UiLocale::ZhHans),
                preset_shortcuts_section(UiLocale::En),
            ),
            (
                preset_shortcut_filter_chip(UiLocale::ZhHans),
                preset_shortcut_filter_chip(UiLocale::En),
            ),
            (
                preset_shortcut_badge(UiLocale::ZhHans),
                preset_shortcut_badge(UiLocale::En),
            ),
            (
                palette_save_preset_title(UiLocale::ZhHans),
                palette_save_preset_title(UiLocale::En),
            ),
            (
                palette_save_preset_sub(UiLocale::ZhHans),
                palette_save_preset_sub(UiLocale::En),
            ),
            (
                consent_presets_heading(UiLocale::ZhHans),
                consent_presets_heading(UiLocale::En),
            ),
            (
                plugin_contrib_presets_title(UiLocale::ZhHans),
                plugin_contrib_presets_title(UiLocale::En),
            ),
            (
                plugin_contrib_preset_apply_btn(UiLocale::ZhHans),
                plugin_contrib_preset_apply_btn(UiLocale::En),
            ),
            (
                plugin_contrib_preset_exit_btn(UiLocale::ZhHans),
                plugin_contrib_preset_exit_btn(UiLocale::En),
            ),
            (
                fallback_default_toast(UiLocale::ZhHans),
                fallback_default_toast(UiLocale::En),
            ),
            (
                return_default_preset_action(UiLocale::ZhHans),
                return_default_preset_action(UiLocale::En),
            ),
            (
                switch_preset_action(UiLocale::ZhHans),
                switch_preset_action(UiLocale::En),
            ),
            (
                stream_guard_title(UiLocale::ZhHans),
                stream_guard_title(UiLocale::En),
            ),
            (
                stream_guard_plugins_heading(UiLocale::ZhHans),
                stream_guard_plugins_heading(UiLocale::En),
            ),
            (
                stream_guard_confirm_btn(UiLocale::ZhHans),
                stream_guard_confirm_btn(UiLocale::En),
            ),
            (
                stream_guard_cancel_btn(UiLocale::ZhHans),
                stream_guard_cancel_btn(UiLocale::En),
            ),
        ];
        for &(zh, en) in static_pairs {
            assert!(!zh.is_empty() && !en.is_empty() && zh != en);
            assert!(!has_cjk(en), "unexpected CJK in EN string: {en}");
        }

        for preset in PresetManager::builtin_presets() {
            let name_en = preset_display_name(UiLocale::En, &preset);
            let desc_en = preset_display_description(UiLocale::En, &preset);
            assert!(!name_en.is_empty() && !has_cjk(&name_en));
            assert!(!desc_en.is_empty() && !has_cjk(&desc_en));
            let tags_en = preset_summary_tags(UiLocale::En, &preset);
            for tag in &tags_en {
                assert!(!has_cjk(tag), "unexpected CJK in EN tag: {tag}");
            }
            if preset.id == "study" {
                assert!(tags_en.contains(&"Dock Precision Controls".to_owned()));
            }
        }

        let scaled_preset = WorkspacePreset {
            id: "scaled".into(),
            name: "Scaled".into(),
            description: String::new(),
            origin: PresetOrigin::Custom,
            layout: Some(LayoutPatch {
                ui_size: Some(iris_core::settings::UiSize::Large),
                ..Default::default()
            }),
            open_source: None,
            playback: None,
            plugins: None,
        };
        assert!(
            preset_summary_tags(UiLocale::En, &scaled_preset)
                .contains(&"Interface Size: Large".to_owned()),
            "UI size tag must be surfaced in summary tags"
        );

        let en_dynamic = [
            pill_tooltip(UiLocale::En, "Cinema", false),
            pill_tooltip(UiLocale::En, "Cinema", true),
            update_active_action(UiLocale::En, "Night"),
            scope_window_size_label(UiLocale::En, Some((1280., 720.))),
            scope_window_size_label(UiLocale::En, None),
            duplicate_copy_name(UiLocale::En, "Cinema"),
            palette_preset_title(UiLocale::En, "Cinema", true),
            palette_preset_title(UiLocale::En, "Cinema", false),
            plugin_contrib_presets_desc(UiLocale::En, "Cinema Mode", true),
            plugin_contrib_presets_desc(UiLocale::En, "Cinema Mode", false),
            switched_toast(UiLocale::En, "Cinema"),
            reapplied_toast(UiLocale::En, "Cinema"),
            saved_toast(UiLocale::En, "Night"),
            updated_toast(UiLocale::En, "Night"),
            renamed_toast(UiLocale::En, "Night"),
            duplicated_toast(UiLocale::En, "Night"),
            deleted_toast(UiLocale::En, "Night"),
            stream_guard_desc(UiLocale::En, "Cinema", 2),
        ];
        for s in en_dynamic {
            assert!(!s.is_empty() && !has_cjk(&s), "unexpected CJK in EN: {s}");
        }
    }
}
