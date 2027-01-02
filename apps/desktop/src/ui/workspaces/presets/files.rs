//! Explicit, portable user layouts. A selected file can replace only the
//! draft. No filesystem location is retained and export never overwrites.
use super::{Action, Active, Appearance, Desktop, Editor, Layout, LoadId, Origin, model::LIMIT};
use gpui::{Context, PathPromptOptions, Window};
use iris_base::{
    fs_util::{new_file::NewFile, read_regular_file_bounded},
    rt::CancelToken,
};
use std::{io::ErrorKind, path::Path};

const NAME: &str = "iris-workspace.json";

pub(super) struct Transfer(CancelToken);

impl Drop for Transfer {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Notice {
    Picking,
    Exporting,
    Preview,
    Exported,
    Exists,
    Read,
    Write,
    Cancelled,
    Changed,
}

impl Notice {
    pub(super) fn label(self, a: Appearance) -> &'static str {
        let (zh, en) = match self {
            Self::Picking => (
                "选择 JSON 预设，仅预览到草稿。",
                "Select a JSON preset to preview in this draft.",
            ),
            Self::Exporting => (
                "选择文件夹，新建 iris-workspace.json。",
                "Choose a folder for iris-workspace.json.",
            ),
            Self::Preview => (
                "正在预览导入的预设。确认后才替换本窗的个人预设。",
                "Preview only. Apply to replace this window’s personal preset.",
            ),
            Self::Exported => (
                "已导出 iris-workspace.json。",
                "Exported iris-workspace.json.",
            ),
            Self::Exists => (
                "已有同名文件，未覆盖。请另选文件夹。",
                "File already exists. Choose another folder.",
            ),
            Self::Read => (
                "预设无效、过大或无法读取。已保留草稿。",
                "Invalid, oversized or unreadable preset. Your draft was kept.",
            ),
            Self::Write => (
                "无法导出。请另选可写文件夹。",
                "Export failed. Choose another writable folder.",
            ),
            Self::Cancelled => ("操作已取消。", "Cancelled."),
            Self::Changed => (
                "窗口或内容已更换，本次选择已取消。",
                "Window or content changed. This selection was cancelled.",
            ),
        };
        a.label(zh, en)
    }
}

fn transfer(
    path: &Path,
    export: Option<Layout>,
    token: &CancelToken,
) -> Result<Option<Layout>, Notice> {
    if token.is_cancelled() {
        return Err(Notice::Cancelled);
    }
    if !path.is_absolute() {
        return Err(if export.is_some() {
            Notice::Write
        } else {
            Notice::Read
        });
    }
    if let Some(draft) = export {
        let bytes = serde_json::to_vec_pretty(&draft).map_err(|_| Notice::Write)?;
        let publish = || -> std::io::Result<()> {
            let mut file = NewFile::selected(&path.join(NAME))?.stage(bytes.len() as u64, None)?;
            file.append(&bytes)?;
            file.publish(|| !token.is_cancelled())?;
            Ok(())
        };
        publish().map_err(|err| {
            if err.kind() == ErrorKind::AlreadyExists {
                Notice::Exists
            } else {
                Notice::Write
            }
        })?;
        Ok(None)
    } else {
        let bytes = read_regular_file_bounded(path, LIMIT)
            .ok()
            .flatten()
            .ok_or(Notice::Read)?;
        let preview = Layout::read(&bytes).map_err(|_| Notice::Read)?;
        if token.is_cancelled() {
            return Err(Notice::Cancelled);
        }
        Ok(Some(preview))
    }
}

impl Desktop {
    fn preset_transfer(&mut self, token: &CancelToken) -> Option<&mut Editor> {
        let Active {
            origin: Origin::Host(host),
            ..
        } = self.workspace.active.as_mut()?
        else {
            return None;
        };
        host.editor.as_mut().filter(|editor| {
            editor
                .transfer
                .as_ref()
                .is_some_and(|current| current.0.same_token(token) && !token.is_cancelled())
        })
    }

    fn transfer_target(&self, owner: Option<LoadId>, cx: &Context<Self>) -> bool {
        !self.modal_open()
            && !self.choosing
            && self.command_owner() == owner
            && self
                .workspace
                .active
                .as_ref()
                .is_some_and(|active| active.current(self, cx))
    }

    pub(super) fn pick_preset(
        &mut self,
        export: bool,
        owner: Option<LoadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open()
            || self.choosing
            || self.preset_profile().is_none()
            || self.workspace.window != cx.entity_id()
        {
            return;
        }
        let Some(Active {
            origin: Origin::Host(host),
            ..
        }) = &mut self.workspace.active
        else {
            return;
        };
        let Some(editor) = host
            .editor
            .as_mut()
            .filter(|editor| editor.transfer.is_none())
        else {
            return;
        };
        let token = CancelToken::new();
        let draft = export.then(|| editor.draft.clone());
        editor.transfer = Some(Transfer(token.clone()));
        editor.notice = Some(if export {
            Notice::Exporting
        } else {
            Notice::Picking
        });
        self.choosing = true;
        self.rebind_preset(Action::CancelTransfer, window, cx);
        let prompt = if export {
            self.appearance
                .label("新建 iris-workspace.json", "Create iris-workspace.json")
        } else {
            self.appearance.label("预览预设", "Preview preset")
        };
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !export,
            directories: export,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let outcome = picked.await;
            let current = view
                .update_in(cx, |view, _, cx| {
                    view.choosing = false;
                    view.transfer_target(owner, cx) && view.preset_transfer(&token).is_some()
                })
                .unwrap_or(false);
            let result = match outcome {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    if current {
                        let guard = token.clone();
                        cx.background_executor()
                            .spawn(async move { transfer(&paths[0], draft, &guard) })
                            .await
                    } else {
                        Err(Notice::Changed)
                    }
                }
                Ok(Ok(None)) => Err(Notice::Cancelled),
                _ => Err(if export { Notice::Write } else { Notice::Read }),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                let current = view.transfer_target(owner, cx);
                let Some(editor) = view.preset_transfer(&token) else {
                    return;
                };
                editor.transfer = None;
                editor.notice = Some(match result {
                    Ok(Some(layout)) if current => {
                        editor.draft = layout;
                        Notice::Preview
                    }
                    Ok(Some(_)) => Notice::Changed,
                    Ok(None) => Notice::Exported,
                    Err(issue) => issue,
                });
                view.rebind_preset(
                    if export {
                        Action::Export
                    } else {
                        Action::Import
                    },
                    window,
                    cx,
                );
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::Slot;
    use super::*;

    #[test]
    fn personal_files_roundtrip_without_overwriting_or_publishing_cancelled_work() {
        let root = tempfile::tempdir().unwrap();
        let draft = Slot::Compare.layout(None).unwrap();
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert_eq!(
            transfer(root.path(), Some(draft.clone()), &cancelled),
            Err(Notice::Cancelled)
        );
        let file = root.path().join(NAME);
        assert!(!file.exists());
        let token = CancelToken::new();
        assert_eq!(transfer(root.path(), Some(draft.clone()), &token), Ok(None));
        let other = Slot::Browse.layout(None).unwrap();
        assert_eq!(
            transfer(root.path(), Some(other), &token),
            Err(Notice::Exists)
        );
        assert_eq!(transfer(&file, None, &token), Ok(Some(draft)));
        std::fs::write(&file, b"{}").unwrap();
        assert_eq!(transfer(&file, None, &token), Err(Notice::Read));
    }

    #[test]
    fn a_theme_export_does_not_change_the_other_windows_layout_or_grant_a_plugin() {
        let root = tempfile::tempdir().unwrap();
        let token = CancelToken::new();
        let other = Slot::Compare.layout(None).unwrap();
        let mut draft = other.clone();
        draft.change(super::super::Edit::Theme);
        draft.change(super::super::Edit::Theme);
        assert_eq!(transfer(root.path(), Some(draft.clone()), &token), Ok(None));
        let file = root.path().join(NAME);
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains(r#""oled""#));
        assert_eq!(transfer(&file, None, &token), Ok(Some(draft)));
        std::fs::write(&file, saved.replace("oled", "self")).unwrap();
        assert_eq!(transfer(&file, None, &token), Err(Notice::Read));
        assert_eq!(other, Slot::Compare.layout(None).unwrap());
    }

    #[test]
    fn dropping_an_editor_with_a_pending_picker_revokes_only_that_transfer() {
        let first = CancelToken::new();
        let other = CancelToken::new();
        let pending = Editor {
            draft: Slot::Browse.layout(None).unwrap(),
            notice: Some(Notice::Picking),
            transfer: Some(Transfer(first.clone())),
        };
        assert!(!first.is_cancelled());
        drop(pending);
        assert!(first.is_cancelled());
        assert!(!other.is_cancelled());
    }
}
