//! Static, bilingual help. Never interpolate a folder, account or file name.
use crate::platform::console::COMMAND;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Access {
    Standard,
    Temporary,
    Portable,
    Restricted,
}

impl Access {
    pub fn for_window(
        regular: bool,
        primary: bool,
        persistent: Option<bool>,
        selected_portable: Option<bool>,
    ) -> Self {
        match (regular && primary, persistent, selected_portable) {
            (true, Some(true), Some(false)) => Self::Standard,
            (true, Some(true), Some(true)) => Self::Portable,
            (true, Some(false), None) => Self::Temporary,
            _ => Self::Restricted,
        }
    }

    pub fn tip(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Standard, false) => {
                "可查看资料位置、备份已保存的偏好。预览旧资料前请关闭旧版。导入与恢复须退出 Iris 后另行确认。"
            }
            (Self::Standard, true) => {
                "View your profile location or back up saved preferences. Close the old app before previewing. Quit Iris to import or restore."
            }
            (Self::Temporary, false) => {
                "退出时会清除临时资料。请先导出作品。预览与备份请使用指定的普通资料。"
            }
            (Self::Temporary, true) => {
                "Temporary data is cleared on exit. Export your work first. Use a regular saved profile for previews and backups."
            }
            (Self::Portable, false) => {
                "便携资料在程序旁的 iris-next-portable 目录。请保留原件，另选普通资料进行维护。"
            }
            (Self::Portable, true) => {
                "Portable data lives in iris-next-portable beside the app. Keep the originals. Maintenance requires a separate regular profile."
            }
            (Self::Restricted, false) => "此窗口只显示说明。请在已指定普通资料的主窗口维护资料。",
            (Self::Restricted, true) => {
                "Instructions only. Use the main window of a regular saved profile for maintenance."
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Topic {
    Import,
    Recovery,
    Location,
    Backup,
    Preferences,
    Favorites,
    Queue,
    Annotations,
    FolderSkips,
}

impl Topic {
    pub const ALL: [Self; 9] = [
        Self::Import,
        Self::Recovery,
        Self::Location,
        Self::Backup,
        Self::Preferences,
        Self::Favorites,
        Self::Queue,
        Self::Annotations,
        Self::FolderSkips,
    ];

    pub fn needs_profile(self) -> bool {
        !matches!(self, Self::Import | Self::Recovery)
    }

    pub fn aliases(self) -> &'static str {
        match self {
            Self::Location => "view profile location folder parent 资料目录 父目录",
            Self::Backup => "back up saved preferences backup settings 备份偏好 备份设置",
            Self::Recovery => {
                "how to back up repair and restore backup recovery settings preferences 恢复偏好 恢复设置 还原 资料备份"
            }
            _ => self.title(true),
        }
    }

    pub fn hint(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Location, false) => "显示本机路径",
            (Self::Location, true) => "Shows local paths",
            (Self::Backup, false) => "核对后另存",
            (Self::Backup, true) => "Review first",
            (Self::Import | Self::Recovery, false) => "操作说明",
            (Self::Import | Self::Recovery, true) => "Instructions",
            (_, false) => "只读预览",
            (_, true) => "Read only",
        }
    }

    pub fn title(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Import, false) => "如何导入旧资料",
            (Self::Import, true) => "How to import a legacy profile",
            (Self::Recovery, false) => "如何备份、修补与恢复",
            (Self::Recovery, true) => "How to back up, repair and restore",
            (Self::Location, false) => "查看当前资料位置",
            (Self::Location, true) => "View profile location",
            (Self::Backup, false) => "备份已保存的偏好…",
            (Self::Backup, true) => "Back up saved preferences…",
            (Self::Preferences, false) => "预览旧版偏好…",
            (Self::Preferences, true) => "Preview preferences…",
            (Self::Favorites, false) => "预览旧版收藏…",
            (Self::Favorites, true) => "Preview favorites…",
            (Self::Annotations, false) => "预览旧版评分、色标和时间标记…",
            (Self::Annotations, true) => "Preview ratings, labels and time markers…",
            (Self::FolderSkips, false) => "预览旧版目录片头片尾规则…",
            (Self::FolderSkips, true) => "Preview folder intro and credit rules…",
            (Self::Queue, false) => "预览旧版播放队列…",
            (Self::Queue, true) => "Preview playback queue…",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Import => "maintenance-import-guide",
            Self::Recovery => "maintenance-recovery-guide",
            Self::Location => "maintenance-location",
            Self::Backup => "maintenance-backup-preferences",
            Self::Preferences => "maintenance-preview-preferences",
            Self::Favorites => "maintenance-preview-favorites",
            Self::Queue => "maintenance-preview-queue",
            Self::Annotations => "maintenance-preview-annotations",
            Self::FolderSkips => "maintenance-preview-folder-skips",
        }
    }

    pub fn instructions(self, en: bool) -> Option<String> {
        let (steps, commands) = match self {
            Self::Import => (
                if en {
                    "Use a separate regular profile. Keep the original folder unchanged. Preview preferences, favorites, the queue, annotations or folder rules here. For unmatched local media, use Gallery > Add folder in the regular profile, then preview again.\n\n\
                 In a terminal, run one example at a time. Replace PARENT with the folder containing iris-next and OLD with the old profile folder. Use separate, existing local folders and full paths. For a new profile only, start with iris --profile-dir \"PARENT\" --init-profile. To preview in a regular window, run iris --profile-dir \"PARENT\". Quit Iris before importing.\n\n\
                 The note example imports the general note and verified frames. For a media note, replace notes with the original 64-character lowercase hexadecimal name without the extension. Accounts and permissions stay separate."
                } else {
                    "使用独立的普通资料，保留旧版原件。可以在这里预览偏好、收藏、播放队列、标记和目录规则。若本地媒体未登记，请先在普通资料的图库选择“添加目录”，然后重新预览。\n\n\
                 在终端中每次运行下面一条命令。把 PARENT 换成包含 iris-next 的父目录，OLD 换成旧资料目录。两处都要使用已存在、互相独立的本地绝对路径。只有新资料才先执行 iris --profile-dir \"PARENT\" --init-profile。用 iris --profile-dir \"PARENT\" 打开普通窗口预览，导入前请退出 Iris。\n\n\
                 笔记示例导入通用笔记和校验通过的附件。导入媒体笔记时，将 notes 换成旧文件名中 64 位小写十六进制名称，不含扩展名。账号和授权不会迁入。"
                },
                IMPORT,
            ),
            Self::Recovery => (
                if en {
                    "Keep the originals and the current profile identity. Replace PARENT with the parent of iris-next and BACKUP with a separate backup folder. Use existing local folders and absolute paths. Run one command in a terminal.\n\n\
                 Back up the library and original works to an empty folder. Keep media separately. For preferences, replace PREFS with another local folder's absolute path. The separate copy includes supported preferences and a profile identifier. It excludes accounts, permissions and device settings. Restore only if this profile's settings are missing.\n\n\
                 Repair fills in missing originals for matching records. Restore the library only if the original database is missing. Never remove existing settings or the database to force a restore. Keep both versions if they differ."
                } else {
                    "保留原件和当前资料身份。把 PARENT 换成包含 iris-next 的父目录，BACKUP 换成独立备份目录。两处都要用已存在的本地绝对路径。在终端中每次只运行一条命令。\n\n\
                 用空目录备份资料库和作品原件，媒体另存。备份偏好时把 PREFS 换成另一个本地目录的绝对路径。偏好副本只含支持的偏好和资料标识，不含账号、授权和设备设置。仅在原资料的设置已缺失时恢复偏好。\n\n\
                 修补只补回记录匹配的缺失原件。仅在数据库已缺失时恢复资料库。切勿为恢复而删除已有设置或数据库。两边内容有差异时，保留双方并停止操作。"
                },
                RECOVERY,
            ),
            _ => return None,
        };
        let commands = commands
            .iter()
            .map(|operation| format!("{COMMAND} --profile-dir \"PARENT\" {operation}"))
            .collect::<Vec<_>>()
            .join("\n");
        let warning = if en {
            "Save or export unfinished work in every window before quitting both versions. Do not proceed while the profile is busy."
        } else {
            "请先在所有窗口保存或导出未完成的作品，再退出新旧两个版本。资料仍在使用时请停止操作。"
        };
        let decision = if en {
            "Review the new preview. Enter cancel to stop. To proceed, type confirm, one space and the full code from this run. If anything changed, start again."
        } else {
            "在终端中重新核对预览。输入 cancel 取消。确认时输入 confirm、一个空格和本次完整确认码。任一资料有变，请重新预览。"
        };
        Some(format!("{warning}\n\n{steps}\n\n{commands}\n\n{decision}"))
    }
}

const IMPORT: &[&str] = &[
    "--import-preferences \"OLD\"",
    "--import-favorites \"OLD\"",
    "--import-queue \"OLD\"",
    "--import-annotations \"OLD\"",
    "--import-folder-skips \"OLD\"",
    "--import-note \"OLD\" notes",
];
const RECOVERY: &[&str] = &[
    "--backup-profile \"BACKUP\"",
    "--repair-profile \"BACKUP\"",
    "--restore-profile \"BACKUP\"",
    "--backup-preferences \"PREFS\"",
    "--restore-preferences \"PREFS\"",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_backup_and_location_have_distinct_actions_and_never_offer_live_restore() {
        let ids = Topic::ALL.map(Topic::id);
        assert!(ids.contains(&"maintenance-backup-preferences"));
        assert!(ids.contains(&"maintenance-location"));
        assert!(!ids.iter().any(|id| id.starts_with("maintenance-restore-")));
        assert!(Topic::Backup.aliases().contains("备份偏好"));
        assert!(Topic::Recovery.aliases().contains("恢复设置"));
        assert!(Topic::Location.aliases().contains("profile location"));
        for (index, id) in ids.iter().enumerate() {
            assert!(!ids[..index].contains(id));
        }
    }

    #[test]
    fn only_an_explicit_nonportable_session_on_its_primary_window_can_preview() {
        for regular in [false, true] {
            for primary in [false, true] {
                for persistent in [None, Some(false), Some(true)] {
                    for portable in [None, Some(false), Some(true)] {
                        let access = Access::for_window(regular, primary, persistent, portable);
                        assert_eq!(
                            access == Access::Standard,
                            regular
                                && primary
                                && persistent == Some(true)
                                && portable == Some(false)
                        );
                        assert!(!access.tip(false).is_empty() && !access.tip(true).is_empty());
                    }
                }
            }
        }
        assert_eq!(
            Access::for_window(true, true, Some(false), None),
            Access::Temporary
        );
        assert_eq!(
            Access::for_window(true, true, Some(true), Some(true)),
            Access::Portable
        );
    }

    #[test]
    fn guidance_protects_unsaved_work_and_never_turns_into_a_picker_or_confirmation() {
        for en in [false, true] {
            for topic in Topic::ALL {
                assert!(!topic.title(en).is_empty());
                assert!(topic.id().starts_with("maintenance-"));
                let text = topic.instructions(en);
                assert_eq!(text.is_none(), topic.needs_profile());
                assert!(!topic.hint(en).is_empty());
                if let Some(text) = text {
                    assert!(text.starts_with(if en {
                        "Save or export"
                    } else {
                        "请先在所有窗口保存或导出"
                    }));
                    assert!(text.contains(if en { "busy" } else { "仍在使用" }));
                    assert!(text.contains("cancel") && text.contains("confirm"));
                    assert!(!text.contains("confirm="));
                    assert_eq!(text.contains("--restore-profile"), topic == Topic::Recovery);
                    assert_eq!(
                        text.contains("--backup-preferences"),
                        topic == Topic::Recovery
                    );
                    assert_eq!(
                        text.contains("--restore-preferences"),
                        topic == Topic::Recovery
                    );
                    assert_eq!(text.contains("--import-note"), topic == Topic::Import);
                    let commands = text
                        .lines()
                        .filter(|line| line.contains("--profile-dir \"PARENT\" --"))
                        .filter(|line| line.starts_with(COMMAND))
                        .count();
                    assert_eq!(commands, if topic == Topic::Import { 6 } else { 5 });
                }
            }
        }
    }
}
