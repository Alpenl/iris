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
        macro_rules! msg {
            ($($v:ident => ($zh:literal, $eng:literal);)+) => {
                match self { $(Self::$v => if en { $eng } else { $zh },)+ }
            };
        }
        msg! {
            Standard => ("关闭旧版后逐项预览，确认才会导入。恢复数据库或偏好前请退出 Iris。", "Close the old app, preview each selection, then confirm to import. Quit Iris before restoring a database or preferences.");
            Temporary => ("退出时会清除临时资料。请先导出作品。预览与备份请使用指定的普通资料。", "Temporary data is cleared on exit. Export your work first. Use a regular saved profile for previews and backups.");
            Portable => ("便携资料在程序旁的 iris-next-portable 目录。请保留原件，另选普通资料进行维护。", "Portable data lives in iris-next-portable beside the app. Keep the originals. Maintenance requires a separate regular profile.");
            Restricted => ("此窗口只显示说明。请在已指定普通资料的主窗口维护资料。", "Instructions only. Use the main window of a regular saved profile for maintenance.");
        }
    }
}

macro_rules! define_topics {
    ($( $variant:ident => ($id:literal, $zh:literal, $en:literal) ),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(crate) enum Topic { $( $variant ),+ }

        impl Topic {
            pub const ALL: [Self; 14] = [ $( Self::$variant ),+ ];
            pub fn title(self, en: bool) -> &'static str {
                let (zh, eng) = match self { $( Self::$variant => ($zh, $en) ),+ };
                if en { eng } else { zh }
            }
            pub fn id(self) -> &'static str {
                match self { $( Self::$variant => $id ),+ }
            }
        }
    };
}

define_topics! {
    Import => ("maintenance-import-guide", "如何导入旧资料", "How to import a legacy profile"),
    Recovery => ("maintenance-recovery-guide", "如何备份、修补与恢复", "How to back up, repair and restore"),
    Location => ("maintenance-location", "查看当前资料位置", "View profile location"),
    Backup => ("maintenance-backup-preferences", "备份已保存的偏好", "Back up saved preferences"),
    Archive => ("maintenance-backup-library", "备份资料库和作品", "Back up the library and works"),
    RepairWorks => ("maintenance-repair-works", "从备份找回缺失作品", "Recover missing works from a backup"),
    Preferences => ("maintenance-preview-preferences", "预览旧版偏好", "Preview preferences"),
    Favorites => ("maintenance-preview-favorites", "预览旧版收藏", "Preview favorites"),
    Progress => ("maintenance-preview-progress", "预览旧版进度和已看区间", "Preview playback progress and watched ranges"),
    Recent => ("maintenance-preview-recent", "预览旧版最近打开，另存播放列表", "Preview recent items as a playlist"),
    Queue => ("maintenance-preview-queue", "预览旧版播放队列", "Preview playback queue"),
    Note => ("maintenance-preview-note", "预览一篇旧版笔记和帧图", "Preview one legacy note and frames"),
    Annotations => ("maintenance-preview-annotations", "预览旧版评分、色标和时间标记", "Preview ratings, labels and time markers"),
    FolderSkips => ("maintenance-preview-folder-skips", "预览旧版目录片头片尾规则", "Preview folder intro and credit rules"),
}

impl Topic {
    pub fn needs_profile(self) -> bool {
        !matches!(self, Self::Import | Self::Recovery)
    }

    pub fn aliases(self) -> &'static str {
        match self {
            Self::Location => "view profile location folder parent 资料目录 父目录",
            Self::Backup => "back up saved preferences backup settings 备份偏好 备份设置",
            Self::Archive => "library backup works 备份资料库 备份笔记",
            Self::RepairWorks => {
                "repair originals recover missing works 找回作品 修补原件 补回帧图"
            }
            Self::Progress => "import progress watched ranges resume 续播 导入进度 已看区间",
            Self::Recent => "import recent history playlist 导入最近打开 导入历史",
            Self::Note => "import legacy note markdown attachments 导入笔记 帧图 附件",
            Self::Preferences => "import preferences 导入偏好",
            Self::Queue => "import playback queue 导入队列",
            Self::Favorites => "import favorites 导入收藏",
            Self::Annotations => "import ratings labels time markers 导入标记 导入评分 色标",
            Self::FolderSkips => "import intro credit rules 导入目录规则 跳过片头",
            Self::Recovery => {
                "how to back up repair and restore backup recovery settings preferences 恢复偏好 恢复设置 还原 资料备份"
            }
            _ => self.title(true),
        }
    }

    pub fn hint(self, en: bool) -> &'static str {
        let (zh, eng) = match self {
            Self::Location => ("显示本机路径", "Shows local paths"),
            Self::Backup | Self::Archive => ("核对后另存", "Review first"),
            Self::RepairWorks => ("只补缺失原件", "Missing files only"),
            Self::Import | Self::Recovery => ("操作说明", "Instructions"),
            _ => ("预览后确认", "Review first"),
        };
        if en { eng } else { zh }
    }

    pub fn instructions(self, en: bool) -> Option<String> {
        let (steps, commands) = match self {
            Self::Import => (
                if en {
                    "Choose an item here and select the old profile folder. For a note, select its .md file in the old notes folder. Review before confirming. Esc cancels. Recent items and the queue become separate playlists in Gallery > Saved lists. For a changed note or list, review the proposed independent copy. For unmatched local media, use Gallery > Add folder and preview again.\n\n\
                 For terminal use, quit Iris and run one example at a time. Replace PARENT with the folder containing iris-next and OLD with the old profile folder. Use separate, existing local folders and full paths. For a new profile only, start with iris --profile-dir \"PARENT\" --init-profile. To open the profile, run iris --profile-dir \"PARENT\".\n\n\
                 The note example imports the general note and verified frames. For a media note, replace notes with the original 64-character lowercase hexadecimal name without the extension. Accounts and permissions stay separate."
                } else {
                    "在这里选一项，再选择旧资料目录。导入笔记请选择旧版 notes 目录内的一篇 .md 文件。核对预览后确认，按 Esc 取消。最近打开和队列各存为独立播放列表，可在图库的“保存的列表”中查看。笔记或列表有改动时，可核对差异后另存副本。若本地媒体未登记，请先到图库选择“添加目录”，再重新预览。\n\n\
                 如使用终端，请退出 Iris 后每次运行下面一条命令。把 PARENT 换成包含 iris-next 的父目录，OLD 换成旧资料目录。两处都要使用已存在、互相独立的本地绝对路径。只有新资料才先执行 iris --profile-dir \"PARENT\" --init-profile。用 iris --profile-dir \"PARENT\" 打开普通窗口。\n\n\
                 笔记示例导入通用笔记和校验通过的附件。导入媒体笔记时，将 notes 换成旧文件名中 64 位小写十六进制名称，不含扩展名。账号和授权不会迁入。"
                },
                IMPORT,
            ),
            Self::Recovery => (
                if en {
                    "Use this panel to back up the library and works, or recover missing originals from this profile's own backup. Confirm after reviewing the counts. Keep your originals and your current profile identity.\n\n\
                 For terminal operations, quit Iris first. Replace PARENT with the parent of iris-next and BACKUP with a separate backup folder. Use existing local folders and absolute paths. Run one command at a time.\n\n\
                 Back up the library and original works to an empty folder. Keep media separately. For preferences, replace PREFS with another local folder's absolute path. The separate copy includes supported preferences and a profile identifier. It excludes accounts, permissions and device settings. Restore only if this profile's settings are missing.\n\n\
                 Repair fills in missing originals for matching records. Restore the library only if the original database is missing. Never remove existing settings or the database to force a restore. Keep both versions if they differ."
                } else {
                    "可在这里备份资料库和作品，也可从当前资料的备份找回缺失原件。请核对数量后再确认。保留原件和当前资料身份。\n\n\
                 如使用终端，请先退出 Iris。把 PARENT 换成包含 iris-next 的父目录，BACKUP 换成独立备份目录。两处都要用已存在的本地绝对路径。每次只运行一条命令。\n\n\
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
            "Save or export unfinished work in every window and close the old app. Do not proceed while the profile is busy."
        } else {
            "请先在所有窗口保存或导出未完成的作品，再退出旧版。资料仍在使用时请停止操作。"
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
    "--import-progress \"OLD\"",
    "--import-recent \"OLD\"",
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
                    assert_eq!(commands, if topic == Topic::Import { 8 } else { 5 });
                }
            }
        }
    }
}
