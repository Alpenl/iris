//! Bilingual (`zh-Hans` / `en`) copy for portable configuration backup & restore
//! in Settings -> General.

use iris_core::backup::{BackupError, BackupSummary};
use iris_core::locale::UiLocale;

pub(in crate::ui) const fn backup_section_title(loc: UiLocale) -> &'static str {
    loc.pick("配置备份与还原", "Config Backup & Restore")
}

pub(in crate::ui) const fn backup_section_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "便携导出或导入设置、自定义预设、快捷键与常驻书签（严格排除凭据库、插件密钥与观看历史）",
        "Export or restore settings, custom presets, shortcuts, and pinned bookmarks (strictly excludes credentials, plugin secrets, and watch history)",
    )
}

pub(in crate::ui) const fn include_bookmarks_label(loc: UiLocale) -> &'static str {
    loc.pick("包含常驻书签", "Include Bookmarks")
}

pub(in crate::ui) const fn export_file_btn(loc: UiLocale) -> &'static str {
    loc.pick("导出备份文件", "Export Backup")
}

pub(in crate::ui) const fn import_file_btn(loc: UiLocale) -> &'static str {
    loc.pick("导入备份文件", "Import Backup")
}

pub(in crate::ui) const fn copy_bundle_btn(loc: UiLocale) -> &'static str {
    loc.pick("复制备份 JSON", "Copy Backup JSON")
}

pub(in crate::ui) const fn import_clipboard_btn(loc: UiLocale) -> &'static str {
    loc.pick("从剪贴板还原", "Restore Clipboard")
}

pub(in crate::ui) const fn confirm_restore_warning(
    loc: UiLocale,
    include_bookmarks: bool,
) -> &'static str {
    if include_bookmarks {
        loc.pick(
            "再次点击将覆盖当前的设置、自定义预设、快捷键与常驻书签",
            "Click again to overwrite your current settings, custom presets, shortcuts, and bookmarks",
        )
    } else {
        loc.pick(
            "再次点击将覆盖当前的设置、自定义预设与快捷键（保留现有书签）",
            "Click again to overwrite your current settings, custom presets, and shortcuts (existing bookmarks kept)",
        )
    }
}

pub(in crate::ui) const fn legacy_restore_title(loc: UiLocale) -> &'static str {
    loc.pick(
        "仅还原 Iris 0.0.11 备份中的兼容项？",
        "Restore compatible items from Iris 0.0.11?",
    )
}

pub(in crate::ui) const fn legacy_restore_detail(loc: UiLocale, bookmarks: bool) -> &'static str {
    if bookmarks {
        loc.pick(
            "旧版预设和工具栏布局已停用，将跳过这两项并保留现有自定义预设。备份中的设置、快捷键和书签会覆盖对应的当前配置。",
            "Legacy presets and toolbar layouts are no longer supported. Iris will skip them and keep your custom presets. Settings, shortcuts, and bookmarks in the backup will replace their current values.",
        )
    } else {
        loc.pick(
            "旧版预设和工具栏布局已停用，将跳过这两项并保留现有自定义预设和书签。备份中的设置和快捷键会覆盖对应的当前配置。",
            "Legacy presets and toolbar layouts are no longer supported. Iris will skip them and keep your custom presets and bookmarks. Settings and shortcuts in the backup will replace their current values.",
        )
    }
}

pub(in crate::ui) const fn legacy_restore_button(loc: UiLocale) -> &'static str {
    loc.pick(
        "跳过旧预设与布局并还原",
        "Skip Legacy Presets and Layouts and Restore",
    )
}

pub(in crate::ui) const fn import_dialog_prompt(loc: UiLocale) -> &'static str {
    loc.pick(
        "选择 Iris 配置备份文件 (.json)",
        "Select Iris Config Backup (.json)",
    )
}

pub(in crate::ui) const fn exported_file_toast(loc: UiLocale) -> &'static str {
    loc.pick("已导出配置备份文件", "Configuration backup exported")
}

pub(in crate::ui) const fn copied_bundle_toast(loc: UiLocale) -> &'static str {
    loc.pick(
        "已复制配置备份 JSON 到剪贴板",
        "Backup JSON copied to clipboard",
    )
}

pub(in crate::ui) const fn read_backup_file_failed(loc: UiLocale) -> &'static str {
    loc.pick("读取备份文件失败", "Failed to read backup file")
}

pub(in crate::ui) const fn write_backup_file_failed(loc: UiLocale) -> &'static str {
    loc.pick("保存备份文件失败", "Failed to save backup file")
}

pub(in crate::ui) fn restored_summary_toast(loc: UiLocale, summary: &BackupSummary) -> String {
    let mut parts: Vec<String> = Vec::new();
    if summary.has_settings {
        parts.push(loc.pick("设置", "settings").to_owned());
    }
    if let Some(n) = summary.keymap_override_count {
        parts.push(match loc {
            UiLocale::ZhHans => format!("快捷键（{n} 项覆写）"),
            UiLocale::En => format!("keymap ({n} override(s))"),
        });
    }
    if let Some(n) = summary.preset_count {
        parts.push(match loc {
            UiLocale::ZhHans => format!("{n} 个自定义预设"),
            UiLocale::En => format!("{n} custom preset(s)"),
        });
    }
    if let Some(n) = summary.bookmark_count {
        parts.push(match loc {
            UiLocale::ZhHans => format!("{n} 个书签"),
            UiLocale::En => format!("{n} bookmark(s)"),
        });
    }
    let joined = parts.join(loc.pick("、", ", "));
    match loc {
        UiLocale::ZhHans => format!("已还原配置：{joined}"),
        UiLocale::En => format!("Restored configuration: {joined}"),
    }
}

pub(in crate::ui) fn backup_error_message(loc: UiLocale, err: &BackupError) -> String {
    match err {
        BackupError::TooLarge => loc
            .pick("备份文件超过 2 MiB 上限", "Backup file exceeds 2 MiB limit")
            .to_owned(),
        BackupError::InvalidJson => loc
            .pick(
                "备份 JSON 格式无效或包含未知/重复字段",
                "Invalid backup JSON or unknown/duplicate fields",
            )
            .to_owned(),
        BackupError::UnsupportedSchemaVersion(v) => match loc {
            UiLocale::ZhHans => format!("不支持的备份格式版本（schema_version = {v}）"),
            UiLocale::En => format!("Unsupported backup schema version (schema_version = {v})"),
        },
        BackupError::EmptyBundle => loc
            .pick(
                "备份文件中没有可还原的配置项",
                "Backup contains no restorable sections",
            )
            .to_owned(),
        BackupError::InvalidSettings(_) => loc
            .pick("备份中的设置内容无效", "Invalid settings section in backup")
            .to_owned(),
        BackupError::InvalidKeymap(_) => loc
            .pick("备份中的快捷键配置无效", "Invalid keymap section in backup")
            .to_owned(),
        BackupError::InvalidPresets(_) => loc
            .pick("备份中的预设内容无效", "Invalid presets section in backup")
            .to_owned(),
        BackupError::InvalidBookmarks(_) => loc
            .pick(
                "备份中的书签内容无效或包含私密链接",
                "Invalid bookmarks section or private URI in backup",
            )
            .to_owned(),
        BackupError::WriteBlocked(files) => {
            let names = files.join(loc.pick("、", ", "));
            match loc {
                UiLocale::ZhHans => {
                    format!(
                        "已中止还原。{names} 受写保护或在还原过程中发生了变化。请检查原件后重启 Iris。"
                    )
                }
                UiLocale::En => format!(
                    "Restore stopped. Check {names} for write protection or changes made during the restore, then restart Iris."
                ),
            }
        }
        BackupError::RollbackIncomplete(files) => {
            let names = files.join(loc.pick("、", ", "));
            match loc {
                UiLocale::ZhHans => {
                    format!("还原失败，未能恢复 {names} 的原件。当前设置未切换，请先检查磁盘文件。")
                }
                UiLocale::En => format!(
                    "Restore failed. Could not revert {names}. Current settings are unchanged. Check the files on disk."
                ),
            }
        }
        BackupError::Io(_) => loc
            .pick("备份文件读写失败", "Backup file I/O failed")
            .to_owned(),
    }
}
