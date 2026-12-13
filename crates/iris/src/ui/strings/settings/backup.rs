//! Bilingual (`zh-Hans` / `en`) copy for portable configuration backup & restore
//! in Settings -> General.

use iris_core::backup::{BackupError, BackupSelection, BackupSummary};
use iris_core::locale::UiLocale;

pub(in crate::ui) const fn backup_section_title(loc: UiLocale) -> &'static str {
    loc.pick("配置备份与还原", "Config Backup & Restore")
}

pub(in crate::ui) const fn backup_section_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "选择要导出或还原的项目。备份不含凭据、插件密钥和观看历史。",
        "Choose what to export or restore. Backups exclude credentials, plugin secrets and watch history.",
    )
}

pub(in crate::ui) const fn settings_label(loc: UiLocale) -> &'static str {
    loc.pick("设置", "Settings")
}

pub(in crate::ui) const fn keymap_label(loc: UiLocale) -> &'static str {
    loc.pick("快捷键", "Shortcuts")
}

pub(in crate::ui) const fn bookmarks_label(loc: UiLocale) -> &'static str {
    loc.pick("常驻书签", "Pinned bookmarks")
}

pub(in crate::ui) const fn presets_label(loc: UiLocale) -> &'static str {
    loc.pick("自定义预设", "Custom presets")
}

pub(in crate::ui) const fn keep_one_section(loc: UiLocale) -> &'static str {
    loc.pick("请至少选择一项", "Select at least one section")
}

pub(in crate::ui) const fn presets_protected(loc: UiLocale) -> &'static str {
    loc.pick(
        "预设未能完整读取，已保护原文件。取消勾选“自定义预设”可处理其他项目。",
        "Iris couldn't load all presets and has protected the original file. Uncheck Custom presets to use the remaining sections.",
    )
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

pub(in crate::ui) fn confirm_restore_warning(loc: UiLocale, selection: BackupSelection) -> String {
    let names = [
        (selection.settings, settings_label(loc)),
        (selection.keymap, keymap_label(loc)),
        (selection.presets, presets_label(loc)),
        (selection.bookmarks, bookmarks_label(loc)),
    ]
    .into_iter()
    .filter_map(|(active, name)| active.then_some(name))
    .collect::<Vec<_>>()
    .join(loc.pick("、", ", "));
    match loc {
        UiLocale::ZhHans => format!("再次点击将用备份中包含的项目覆盖当前的{names}。"),
        UiLocale::En => format!("Click again to overwrite {names} where present in the backup."),
    }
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
            .pick("备份中的预设无效。取消勾选“自定义预设”可还原其他项目。", "Invalid presets in backup. Uncheck Custom presets to restore the remaining sections.")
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
                        "操作已中止。{names} 受保护或已更改。请保留原文件，取消勾选对应项目后重试。"
                    )
                }
                UiLocale::En => format!(
                    "{names} changed or is protected. Keep the original files and try again with those sections unchecked."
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
