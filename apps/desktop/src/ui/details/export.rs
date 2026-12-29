use super::{Desktop, PROMPT};
use crate::startup;
use gpui::{Context, PathPromptOptions, Window};
use iris_base::{fs_util::new_file::NewFile, rt::CancelToken};
use std::{io, path::Path, sync::Arc};

/// The picker grants a directory. The prompt names the single file to be
/// created, so no file extension can be silently rewritten by a save panel.
fn save(folder: &Path, text: &str, cancel: &CancelToken) -> io::Result<()> {
    if cancel.is_cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if !folder.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let directory = startup::resolve_local(folder).ok_or(io::ErrorKind::InvalidInput)?;
    let target = NewFile::selected(&directory.join("Iris.txt"))?;
    if cancel.is_cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut pending = target.stage(text.len() as u64, None)?;
    pending.append(text.as_bytes())?;
    pending.publish(|| !cancel.is_cancelled())?;
    Ok(())
}

impl Desktop {
    pub(super) fn export_details(
        &self,
        token: CancelToken,
        text: Arc<str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("在此文件夹新建 Iris.txt".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let status = match picked.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    if !view
                        .update(cx, |view, cx| {
                            let Some(dialog) =
                                view.share_details(&token).filter(|dialog| dialog.busy)
                            else {
                                return false;
                            };
                            dialog.status = "正在导出…";
                            cx.notify();
                            true
                        })
                        .unwrap_or(false)
                    {
                        return;
                    }
                    let grant = token.clone();
                    match cx
                        .background_executor()
                        .spawn(async move { save(&paths[0], &text, &grant) })
                        .await
                    {
                        Ok(()) => "已新建 Iris.txt",
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            "Iris.txt 已存在或目标已更改，请选择其他文件夹。"
                        }
                        Err(_) => "无法导出，请选择可写的本地文件夹。",
                    }
                }
                Ok(Ok(None)) => PROMPT,
                _ => "无法选择导出文件夹，请重试。",
            };
            let _ = view.update(cx, |view, cx| {
                if let Some(dialog) = view.share_details(&token).filter(|dialog| dialog.busy) {
                    dialog.busy = false;
                    dialog.status = status;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn save_writes_only_the_preview_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let token = CancelToken::new();
        let path = dir.path().join("Iris.txt");
        let text = super::super::report::report(
            iris_app::State::default(),
            None,
            None,
            Default::default(),
        );
        save(dir.path(), &text, &token).unwrap();
        assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
        assert!(save(dir.path(), "another", &token).is_err());
        assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn retired_or_invalid_grants_cannot_create_a_text_file() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = CancelToken::new();
        cancel.cancel();
        let err = save(temp.path(), "retired", &cancel).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        let active = CancelToken::new();
        assert!(save(&temp.path().join("missing"), "bad", &active).is_err());
        assert!(save(Path::new("relative"), "bad", &active).is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn neither_a_linked_folder_nor_a_symlink_at_the_target_can_redirect_export() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let alias = temp.path().join("folder");
        let dest = temp.path().join("Iris.txt");
        symlink(other.path(), &alias).unwrap();
        symlink(other.path().join("outside"), &dest).unwrap();
        let active = CancelToken::new();
        assert!(save(&alias, "bad", &active).is_err());
        assert!(save(temp.path(), "bad", &active).is_err());
        assert!(dest.is_symlink());
        assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
    }
}
