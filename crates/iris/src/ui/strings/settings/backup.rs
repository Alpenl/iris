//! Bilingual (`zh-Hans` / `en`) copy for portable configuration backup & restore
//! in Settings -> General.

use iris_core::backup::{BackupError, BackupSelection, BackupSummary};
use iris_core::locale::UiLocale;
use iris_core::portable_import::{PortableImportError, PortableImportReport, PortableProfileFile};

l10n! {
    pub(in crate::ui), {
        backup_section_title => ("配置备份与还原", "Config Backup & Restore");
        backup_section_hint => ("选择要导出或还原的项目。备份不含凭据、插件密钥和观看历史。", "Choose what to export or restore. Backups exclude credentials, plugin secrets and watch history.");
        settings_label => ("设置", "Settings");
        keymap_label => ("快捷键", "Shortcuts");
        bookmarks_label => ("常驻书签", "Pinned bookmarks");
        presets_label => ("自定义预设", "Custom presets");
        keep_one_section => ("请至少选择一项", "Select at least one section");
        presets_protected => ("预设未能完整读取，已保护原文件。取消勾选“自定义预设”可处理其他项目。", "Iris couldn't load all presets and has protected the original file. Uncheck Custom presets to use the remaining sections.");
        export_file_btn => ("导出备份文件", "Export Backup");
        import_file_btn => ("导入备份文件", "Import Backup");
        copy_bundle_btn => ("复制备份 JSON", "Copy Backup JSON");
        import_clipboard_btn => ("从剪贴板还原", "Restore Clipboard");
    }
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

l10n! {
    pub(in crate::ui), {
        import_dialog_prompt => ("选择 Iris 配置备份文件 (.json)", "Select Iris Config Backup (.json)");
        exported_file_toast => ("已导出配置备份文件", "Configuration backup exported");
        read_backup_file_failed => ("读取备份文件失败", "Failed to read backup file");
        write_backup_file_failed => ("保存备份文件失败", "Failed to save backup file");
        open_save_dialog_failed => ("无法打开保存文件对话框", "Could not open save file dialog");
        open_import_dialog_failed => ("无法打开选择文件对话框", "Could not open file picker");
    }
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
        BackupError::DestinationExists => loc
            .pick(
                "同名 JSON 文件已存在。如需替换，请在保存时选中该文件。",
                "A JSON file with that name already exists. To replace it, select that file in the save dialog.",
            )
            .to_owned(),
        BackupError::Io(_) => loc
            .pick("备份文件读写失败", "Backup file I/O failed")
            .to_owned(),
    }
}

// ── Portable Mode Config Inheritance (#366) ───────────────────────────────────

l10n! {
    pub(in crate::ui), {
        portable_import_startup_title => ("发现本机已有 Iris 配置", "Existing Iris Configuration Found");
        portable_import_startup_lead => ("发现本机已有 Iris 配置，是否继承到 portable_data 目录？", "Existing Iris configuration was found on this computer. Import it into portable_data?");
        portable_import_startup_later_hint => ("若选择不继承，之后仍可随时在「设置 → 常规 → 数据与备份」中手动导入。", "If you start fresh now, you can still import later from Settings → General → Data & Backup.");
        portable_import_copy_safety_note => ("此操作仅将配置与数据文件复制到 portable_data，绝不会修改或删除本机原目录中的文件。系统凭据与第三方插件包不会自动复制。", "This only copies configuration and data files into portable_data. Original files in the system folder are never modified or deleted. OS credentials and third-party plugin packages are not copied.");
        portable_import_submit_copy => ("继承配置（复制）", "Import Config (Copy)");
        portable_import_decline_fresh => ("保持全新配置（不继承）", "Start Fresh");
        portable_import_manual_title => ("从本机默认目录导入配置", "Import Config from System Folder");
        portable_import_manual_btn => ("从本机默认目录导入配置", "Import Config from System Folder");
        portable_import_manual_lead => ("将本机默认目录中的 Iris 配置与数据复制到当前 portable_data 目录。", "Copy existing Iris configuration and data from the default system folder into portable_data.");
        portable_import_manual_submit => ("确认导入（复制）", "Import Config (Copy)");
        portable_import_manual_overwrite_submit => ("覆盖并导入（复制）", "Overwrite & Import (Copy)");
        portable_import_manual_overwrite_warning => ("注意：portable_data 中已存在部分配置或数据，继续导入将覆盖其中的同名文件；本机原目录文件不会被修改或删除。", "Warning: portable_data already contains configuration or data. Continuing will overwrite matching files in portable_data; original system files will not be modified or deleted.");
        portable_import_source_label => ("来源目录", "Source folder");
        portable_import_items_label => ("将复制以下项目：", "Items to copy:");
        portable_import_none_found_toast => ("本机默认目录中未找到可导入的 Iris 配置", "No eligible Iris configuration found in the default system folder");
    }
}

pub(in crate::ui) const fn portable_import_settings_hint(
    loc: UiLocale,
    target_has_existing: bool,
) -> &'static str {
    if target_has_existing {
        loc.pick(
            "检测到本机默认目录存在已有配置，可将其复制到 portable_data（不修改原目录；导入前会确认是否覆盖已有配置）",
            "Existing configuration was found in the default system folder. Copy it into portable_data (originals untouched; overwrite confirmation required).",
        )
    } else {
        loc.pick(
            "检测到本机默认目录存在已有配置，可将其复制到当前 portable_data 目录（仅复制，不修改原目录）",
            "Existing configuration was found in the default system folder. Copy it into portable_data (originals are never modified).",
        )
    }
}

pub(in crate::ui) const fn portable_profile_file_label(
    loc: UiLocale,
    file: PortableProfileFile,
) -> &'static str {
    match file {
        PortableProfileFile::Settings => loc.pick("设置", "Settings"),
        PortableProfileFile::Keymap => loc.pick("快捷键", "Shortcuts"),
        PortableProfileFile::Presets => loc.pick("自定义预设", "Custom presets"),
        PortableProfileFile::Bookmarks => loc.pick("常驻书签", "Pinned bookmarks"),
        PortableProfileFile::Records => loc.pick("收藏与播放进度", "Favorites & progress"),
        PortableProfileFile::Recent => loc.pick("最近播放", "Recent history"),
        PortableProfileFile::Queue => loc.pick("播放队列", "Playback queue"),
        PortableProfileFile::Annotations => loc.pick("标注与标记", "Annotations & markers"),
        PortableProfileFile::FolderSkips => loc.pick("片头片尾规则", "Folder skip rules"),
    }
}

pub(in crate::ui) fn portable_profile_file_summary(
    loc: UiLocale,
    files: &[PortableProfileFile],
) -> String {
    files
        .iter()
        .map(|&f| portable_profile_file_label(loc, f))
        .collect::<Vec<_>>()
        .join(loc.pick("、", ", "))
}

pub(in crate::ui) fn portable_import_success_toast(
    loc: UiLocale,
    report: &PortableImportReport,
) -> String {
    let joined = portable_profile_file_summary(loc, &report.copied_files);
    if report.skipped_symlinks.is_empty() {
        match loc {
            UiLocale::ZhHans => format!("已继承本机配置：{joined}"),
            UiLocale::En => format!("Imported configuration: {joined}"),
        }
    } else {
        let skipped = report.skipped_symlinks.len();
        match loc {
            UiLocale::ZhHans => {
                format!("已继承本机配置：{joined}（已跳过 {skipped} 个符号链接）")
            }
            UiLocale::En => {
                format!("Imported configuration: {joined} (skipped {skipped} symlink(s))")
            }
        }
    }
}

pub(in crate::ui) fn portable_import_error_message(
    loc: UiLocale,
    err: &PortableImportError,
) -> String {
    match err {
        PortableImportError::NotPortableMode => loc
            .pick("当前未处于便携模式", "Iris is not running in portable mode")
            .to_owned(),
        PortableImportError::SameDirectory => loc
            .pick(
                "来源目录与便携目录相同，无法导入",
                "Source and portable directories are identical",
            )
            .to_owned(),
        PortableImportError::UnsafeDirectory(_) => loc
            .pick(
                "配置目录路径无效或为符号链接，已拒绝导入",
                "Refused import: configuration directory is invalid or a symlink/reparse point",
            )
            .to_owned(),
        PortableImportError::SourceNotFound | PortableImportError::NothingToImport => loc
            .pick(
                "本机默认目录中未找到可导入的常规配置文件",
                "No eligible regular configuration files were found in the default folder",
            )
            .to_owned(),
        PortableImportError::ConfirmationChanged(_) => loc
            .pick(
                "导入文件或覆盖范围已变化。请核对更新后的列表，再确认导入。",
                "The files to import or overwrite have changed. Review the updated list and confirm again.",
            )
            .to_owned(),
        PortableImportError::PendingProfileRestore(_) => loc
            .pick(
                "检测到未完成的配置恢复记录，已中止导入以保护原文件",
                "Import blocked: an incomplete profile restore record is present",
            )
            .to_owned(),
        PortableImportError::TargetWriteBlocked(files) => {
            let names = files.join(loc.pick("、", ", "));
            match loc {
                UiLocale::ZhHans => {
                    format!("便携目录中的 {names} 处于只读保护状态，已中止导入以保护磁盘原件")
                }
                UiLocale::En => {
                    format!(
                        "Import aborted: {names} in portable_data is write-protected to preserve disk files"
                    )
                }
            }
        }
        PortableImportError::UnsafeTargetEntry(file) => match loc {
            UiLocale::ZhHans => {
                format!("便携目录中的 {file} 不是常规文件（可能为目录或符号链接），已拒绝覆写")
            }
            UiLocale::En => {
                format!("Refused to overwrite non-regular entry {file} in portable_data")
            }
        },
        PortableImportError::UnreadableSource { file, .. } => match loc {
            UiLocale::ZhHans => {
                format!("无法安全读取源目录中的 {file}，已中止导入（未改动任何文件）")
            }
            UiLocale::En => {
                format!("Could not safely read source {file}; import aborted with no files written")
            }
        },
        PortableImportError::InvalidSourceFile { file, .. } => match loc {
            UiLocale::ZhHans => {
                format!("源目录中的 {file} 内容无效或已损坏，已中止导入（未改动任何文件）")
            }
            UiLocale::En => {
                format!(
                    "Source {file} is invalid or corrupted; import aborted with no files written"
                )
            }
        },
        PortableImportError::RollbackIncomplete(files) => {
            let names = files.join(loc.pick("、", ", "));
            match loc {
                UiLocale::ZhHans => {
                    format!("导入失败且未能完全回滚 {names}，请检查 portable_data 中的磁盘文件")
                }
                UiLocale::En => {
                    format!(
                        "Import failed and could not revert {names}; check files in portable_data"
                    )
                }
            }
        }
        PortableImportError::Io(_) => loc
            .pick(
                "复制配置文件时发生读写错误，请检查目录权限后重试",
                "File I/O error while copying configuration; check folder permissions and retry",
            )
            .to_owned(),
    }
}
