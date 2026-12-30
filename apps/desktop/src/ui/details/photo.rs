use super::{Access, Action, CAN_TRASH, Desktop, Dialog, Mode, Photo};
use crate::{platform::photo_actions, startup};
use gpui::{Context, PathPromptOptions, RenderImage, ScrollHandle, Window};
use iris_base::{fs_util::new_file::NewFile, rt::CancelToken};
use std::{
    io::{self, ErrorKind},
    path::Path,
    sync::{Arc, LazyLock},
};

// One full-size encode at a time across windows. Each task leases the same
// immutable preview as the compositor. No second decode of a mutable path.
pub(super) static ENCODE: LazyLock<futures::lock::Mutex<()>> =
    LazyLock::new(|| futures::lock::Mutex::new(()));
const FAILED: &str = "无法完成操作。请检查照片或目标是否已更改。";
const DENIED: &str = "系统未确认回收，已保留预览。没有尝试永久删除。";

/// Belongs only to this dialog. Keep a suggested number, never a path or
/// a write capability from the previous picker.
pub(super) struct SaveNotice {
    pub(super) text: String,
    retry: Option<(Action, u32)>,
}

impl SaveNotice {
    pub(super) fn next(&self, action: Action) -> Option<u32> {
        self.retry
            .filter(|&(expected, _)| action == expected)
            .map(|(_, number)| number)
    }

    fn conflict(photo: &Photo, action: Action, number: u32) -> Option<Self> {
        let next = number.checked_add(1)?;
        let name = photo.save_name(action == Action::SavePixels, next);
        let button = action.label().1;
        Some(Self {
            text: format!("目标已存在或已更改。再次点“{button}”选择文件夹，新建 {name}。"),
            retry: Some((action, next)),
        })
    }
}

pub(super) fn destination(folder: &Path, name: &str) -> io::Result<NewFile> {
    if !folder.is_absolute() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let dir = startup::resolve_local(folder).ok_or(ErrorKind::InvalidInput)?;
    NewFile::selected(&dir.join(name))
}

fn bitmap(image: &RenderImage) -> io::Result<(u32, u32, &[u8])> {
    let size = image.size(0);
    let width = u32::try_from(size.width.0).map_err(|_| ErrorKind::InvalidData)?;
    let height = u32::try_from(size.height.0).map_err(|_| ErrorKind::InvalidData)?;
    let pixels = image.as_bytes(0).ok_or(ErrorKind::InvalidData)?;
    Ok((width, height, pixels))
}

async fn encode(photo: &Photo, image: &RenderImage, token: &CancelToken) -> io::Result<Vec<u8>> {
    let _one = ENCODE.lock().await;
    let (width, height, pixels) = bitmap(image)?;
    photo_actions::png(photo, width, height, pixels, token)
}

async fn save_selected(
    photo: &Photo,
    image: &RenderImage,
    folder: &Path,
    name: &str,
    pixels: bool,
    token: &CancelToken,
) -> io::Result<()> {
    if token.is_cancelled() {
        return Err(ErrorKind::Interrupted.into());
    }
    let target = destination(folder, name)?;
    if pixels {
        let png = encode(photo, image, token).await?;
        photo.save_pixels(target, &png, token)
    } else {
        photo.save_original(target, token)
    }
}

impl Desktop {
    pub(in crate::ui) fn current_photo(&self) -> Option<&Photo> {
        self.details.photo.as_ref().filter(|_| {
            self.mode == Mode::Normal
                && self.details_available()
                && self.player.state().still_image
                && self.video.bitmap().is_some()
        })
    }

    pub(in crate::ui) fn photo_trash_available(&self) -> bool {
        CAN_TRASH && self.current_photo().is_some_and(Photo::can_trash)
    }

    pub(in crate::ui) fn begin_photo_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open()
            || self.choosing
            || !self.photo_trash_available()
            || !window.is_window_active()
            || self.gallery.focused(window)
        {
            return;
        }
        self.begin_details(window, cx);
        if let Some(dialog) = self.details.dialog.as_ref() {
            let token = dialog.access.token.clone();
            self.detail_action(Action::Trash, &token, window, cx);
        }
    }

    fn reviewing(&mut self, photo: &Photo, token: &CancelToken) -> Option<&mut Dialog> {
        if self.current_photo() != Some(photo) {
            return None;
        }
        self.share_details(token).filter(|dialog| dialog.busy)
    }

    pub(super) fn photo_action(
        &mut self,
        action: Action,
        token: CancelToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(photo) = self.current_photo().cloned() else {
            return;
        };
        let Some(owner) = self.command_owner() else {
            return;
        };
        if let Some((confirm, prompt)) = action.review() {
            let mode = self.mode;
            let Some(dialog) = self.share_details(&token) else {
                return;
            };
            // Drop the menu's token and every old focus identity. Accessibility
            // callbacks from the menu cannot activate this confirmation.
            dialog.access = Access::new(owner, mode);
            dialog.confirming = true;
            dialog.body = prompt.into();
            dialog.document = cx.focus_handle();
            dialog.close = cx.focus_handle();
            dialog.buttons = vec![(confirm, cx.focus_handle())];
            dialog.scroll = ScrollHandle::new();
            dialog.status = "按 Esc 取消";
            window.focus(&dialog.close, cx);
            return;
        }
        let Some(dialog) = self.share_details(&token) else {
            return;
        };
        dialog.busy = true;
        dialog.status = if action == Action::ConfirmTrash {
            "正在请求系统回收。关闭面板无法撤销系统已接受的操作。"
        } else {
            "正在核对照片…"
        };
        window.focus(&dialog.close, cx);
        match action {
            Action::CopyPixels | Action::ConfirmFile => {
                self.copy_photo(photo, action, token, window, cx)
            }
            Action::SavePixels | Action::SaveOriginal => {
                let number = dialog
                    .photo_save
                    .take()
                    .and_then(|notice| notice.next(action))
                    .unwrap_or(1);
                self.save_photo(photo, action, number, token, window, cx);
            }
            Action::ConfirmTrash | Action::ConfirmWallpaper => {
                self.confirm_photo(photo, action, token, window, cx);
            }
            _ => unreachable!("only a mounted photo button reaches this point"),
        }
    }

    fn copy_photo(
        &self,
        photo: Photo,
        action: Action,
        token: CancelToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(image) = self.video.bitmap() else {
            return;
        };
        let before = photo_actions::clipboard_epoch();
        let file = action == Action::ConfirmFile;
        let source = photo.clone();
        let grant = token.clone();
        let preview = image.clone();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if file {
                        return photo_actions::Clipboard::file(&source, &grant);
                    }
                    let _one = ENCODE.lock().await;
                    let (width, height, pixels) = bitmap(&preview)?;
                    photo_actions::Clipboard::pixels(&source, width, height, pixels, &grant)
                })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                let current = view
                    .video
                    .bitmap()
                    .is_some_and(|now| Arc::ptr_eq(&now, &image));
                let Some(dialog) = view.reviewing(&photo, &token) else {
                    return;
                };
                dialog.busy = false;
                if file {
                    dialog.buttons.clear();
                }
                dialog.status = match result {
                    Ok(_)
                        if !current
                            || !window.is_window_active()
                            || photo_actions::clipboard_epoch() != before =>
                    {
                        "窗口或剪贴板已更改，未复制。"
                    }
                    Ok(data) => {
                        if data.publish(&photo, &token, before, window, cx) {
                            if file {
                                "已复制照片文件"
                            } else {
                                "已发送预览像素到剪贴板"
                            }
                        } else {
                            "系统未确认复制，请检查剪贴板或选择另存。"
                        }
                    }
                    Err(_) => FAILED,
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn save_photo(
        &self,
        photo: Photo,
        action: Action,
        number: u32,
        token: CancelToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pixels = action == Action::SavePixels;
        let name = photo.save_name(pixels, number);
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(format!("在此文件夹新建 {name}").into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = match picked.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    let Ok(Some(image)) = view.update(cx, |view, cx| {
                        let dialog = view.reviewing(&photo, &token)?;
                        dialog.status = "正在另存…";
                        cx.notify();
                        view.video.bitmap()
                    }) else {
                        return;
                    };
                    let source = photo.clone();
                    let grant = token.clone();
                    cx.background_executor()
                        .spawn(async move {
                            match save_selected(&source, &image, &paths[0], &name, pixels, &grant)
                                .await
                            {
                                Ok(()) => Ok(SaveNotice {
                                    text: if pixels {
                                        format!("已新建 {name}")
                                    } else {
                                        format!("已另存 {name}，保留原始文件内容。")
                                    },
                                    retry: None,
                                }),
                                Err(error)
                                    if error.kind() == ErrorKind::AlreadyExists
                                        && source.verify(&grant).is_ok() =>
                                {
                                    SaveNotice::conflict(&source, action, number).ok_or(FAILED)
                                }
                                Err(_) => Err(FAILED),
                            }
                        })
                        .await
                }
                Ok(Ok(None)) => Err("已取消另存"),
                _ => Err("无法选择目标文件夹。"),
            };
            let _ = view.update(cx, |view, cx| {
                let Some(owner) = view.command_owner() else {
                    return;
                };
                let mode = view.mode;
                if let Some(dialog) = view.reviewing(&photo, &token) {
                    // Old button callbacks must never accept the next name.
                    if number > 1 || result.as_ref().is_ok_and(|notice| notice.retry.is_some()) {
                        dialog.access = Access::new(owner, mode);
                        for (key, focus) in &mut dialog.buttons {
                            if *key == action {
                                *focus = cx.focus_handle();
                            }
                        }
                    }
                    dialog.busy = false;
                    match result {
                        Ok(notice) => dialog.photo_save = Some(notice),
                        Err(status) => dialog.status = status,
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn confirm_photo(
        &self,
        photo: Photo,
        action: Action,
        token: CancelToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = photo.clone();
        let grant = token.clone();
        let owner = self.command_owner();
        let trash = action == Action::ConfirmTrash;
        cx.spawn_in(window, async move |view, cx| {
            let done = cx
                .background_executor()
                .spawn(async move {
                    if trash {
                        source.trash(&grant)
                    } else {
                        // Do the initial source check off the foreground. AppKit
                        // requires the actual wallpaper request on its own thread.
                        source.verify(&grant).is_ok()
                    }
                })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                if owner != view.command_owner() || view.current_photo() != Some(&photo) {
                    return;
                }
                if trash && done {
                    // Retain the already-displayed preview for navigation but
                    // immediately revoke the original, even if the user closed
                    // the dialog while the system was finishing its move.
                    view.detail_action(Action::Close, &token, window, cx);
                    view.details.photo = None;
                    view.message = Some("已移至系统回收站，窗口中仅保留预览。");
                    cx.notify();
                    return;
                }
                let Some(dialog) = view.reviewing(&photo, &token) else {
                    return;
                };
                if !trash && done && window.is_window_active() && photo.wallpaper(&token) {
                    view.detail_action(Action::Close, &token, window, cx);
                    view.message = Some("已设置桌面壁纸");
                } else {
                    // A failed operation consumes this confirmation. Retrying
                    // requires returning to the menu and reviewing afresh.
                    dialog.busy = false;
                    dialog.buttons.clear();
                    dialog.status = if trash {
                        DENIED
                    } else {
                        "未能设置桌面壁纸。"
                    };
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_base::fs_util::FileStamp;

    #[test]
    fn save_feedback_suggests_only_the_specific_reviewed_action() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/iris-media/tests/clockwise.jpg")
            .canonicalize()
            .unwrap();
        let photo = Photo::decoded(&path, FileStamp::read(&path).unwrap().unwrap()).unwrap();
        let original = SaveNotice::conflict(&photo, Action::SaveOriginal, 1).unwrap();
        assert!(original.text.contains("Iris-original (2).jpg"));
        assert_eq!(original.next(Action::SaveOriginal), Some(2));
        assert_eq!(original.next(Action::SavePixels), None);
        let pixels = SaveNotice::conflict(&photo, Action::SavePixels, 2).unwrap();
        assert!(pixels.text.contains("Iris (3).png"));
        assert_eq!(pixels.next(Action::SavePixels), Some(3));
        assert_eq!(pixels.next(Action::SaveOriginal), None);
        assert!(SaveNotice::conflict(&photo, Action::SavePixels, u32::MAX).is_none());
    }
}
