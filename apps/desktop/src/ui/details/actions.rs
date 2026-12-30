#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Close,
    Copy,
    Export,
    CaptureFormat,
    CaptureCaptions,
    SaveFrame,
    CopyFrame,
    CopyPixels,
    SavePixels,
    SaveOriginal,
    CopyFile,
    ConfirmFile,
    Wallpaper,
    Trash,
    ConfirmWallpaper,
    ConfirmTrash,
}

impl Action {
    pub(super) fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Close => ("details-close", "关闭"),
            Self::Copy => ("details-copy", "复制信息"),
            Self::Export => ("details-export", "导出文本"),
            Self::CaptureFormat => ("capture-format", "格式 PNG"),
            Self::CaptureCaptions => ("capture-captions", "字幕 关"),
            Self::SaveFrame => ("capture-save", "保存截图"),
            Self::CopyFrame => ("capture-copy", "复制截图"),
            Self::CopyPixels => ("photo-copy-pixels", "复制像素"),
            Self::SavePixels => ("photo-save-png", "保存 PNG"),
            Self::SaveOriginal => ("photo-save-original", "另存原件"),
            Self::CopyFile => ("photo-copy-file", "复制文件…"),
            Self::ConfirmFile => ("photo-confirm-file", "确认复制文件"),
            Self::Wallpaper => ("photo-wallpaper", "设为壁纸…"),
            Self::Trash => ("photo-trash", "移至回收站…"),
            Self::ConfirmWallpaper => ("photo-wallpaper-confirm", "确认设置壁纸"),
            Self::ConfirmTrash => ("photo-trash-confirm", "确认移至回收站"),
        }
    }

    pub(super) fn review(self) -> Option<(Self, &'static str)> {
        match self {
            Self::CopyFile => Some((
                Self::ConfirmFile,
                "复制当前照片文件？\n其他应用可从剪贴板获取本地路径、原件和元数据。只需图片时，请取消并选择“复制像素”。",
            )),
            Self::Wallpaper => Some((
                Self::ConfirmWallpaper,
                "将当前照片设为桌面壁纸？\n系统可能保留原图副本。",
            )),
            Self::Trash => Some((
                Self::ConfirmTrash,
                "将当前照片原件移至系统回收站？\n若系统不支持回收，将取消操作。没有永久删除选项。",
            )),
            _ => None,
        }
    }

    pub(super) fn choices(
        normal: bool,
        photo: bool,
        copy_file: bool,
        trash: bool,
        wallpaper: bool,
    ) -> Vec<Self> {
        let mut choices = Vec::new();
        if normal {
            choices.extend([Self::Copy, Self::Export]);
            if photo {
                choices.extend([Self::CopyPixels, Self::SavePixels, Self::SaveOriginal]);
                if copy_file {
                    choices.push(Self::CopyFile);
                }
                if wallpaper {
                    choices.push(Self::Wallpaper);
                }
                if trash {
                    choices.push(Self::Trash);
                }
            }
        }
        choices
    }
}

#[cfg(test)]
mod tests {
    use super::Action::{self, *};

    #[test]
    fn confirmation_is_not_a_menu_item_and_cannot_be_chained() {
        let choices = Action::choices(true, true, true, true, true);
        for action in [Wallpaper, Trash, CopyFile] {
            assert!(choices.contains(&action));
            let (confirm, _) = action.review().unwrap();
            assert!(!choices.contains(&confirm));
            assert!(confirm.review().is_none());
        }
        assert_ne!(Wallpaper.review(), Trash.review());
        assert!(SaveOriginal.review().is_none());
    }

    #[test]
    fn restricted_mode_and_unverified_sources_offer_no_photo_action() {
        assert!(Action::choices(false, true, true, true, true).is_empty());
        assert_eq!(
            Action::choices(true, false, true, true, true),
            [Copy, Export]
        );
        let linux_profile = Action::choices(true, true, false, true, false);
        assert!(linux_profile.contains(&Trash));
        assert!(!linux_profile.contains(&Wallpaper));
        assert!(!linux_profile.contains(&CopyFile));
        assert!(linux_profile.contains(&CopyPixels));
        assert!(linux_profile.contains(&SaveOriginal));
        assert!(linux_profile.contains(&SavePixels));

        let fallback = Action::choices(true, true, false, false, false);
        assert!(!fallback.contains(&Trash));
        assert!(!fallback.contains(&Wallpaper));
        assert!(!fallback.contains(&CopyFile));
    }
}
