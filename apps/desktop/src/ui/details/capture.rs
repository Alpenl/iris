#[cfg(feature = "devtools")]
mod probe;

use super::{
    Action, Desktop, Mode,
    photo::{ENCODE, destination},
};
use crate::platform::photo_actions::{
    Clipboard,
    capture::{self, Capture, Content, Cues, Fonts, Format},
    clipboard_epoch,
};
use gpui::{Context, PathPromptOptions, Window};
use iris_app::LoadId;
use iris_base::rt::CancelToken;
use std::{io::ErrorKind, path::PathBuf};

#[derive(Clone, Default)]
pub(super) struct Options {
    pub(super) format: Format,
    pub(super) captions: bool,
    pub(super) dir: String,
    pub(super) clipboard: bool,
}

impl Options {
    pub(in crate::ui) fn apply_preferences(&mut self, prefs: &iris_data::config::Preferences) {
        self.format = crate::ui::windows::capture_format_from_str(&prefs.screenshot_format);
        self.captions = prefs.screenshot_subtitles;
        self.dir = prefs.screenshot_dir.clone();
        self.clipboard = prefs.screenshot_clipboard;
    }
}

impl Desktop {
    pub(in crate::ui) fn capture_cues(&self, window: &Window, font: &'static str) -> Option<Cues> {
        if self.mode != Mode::Normal
            || !self.details_available()
            || self.show_lyrics()
            || self.player.state().still_image
            || self.video.layout().is_none()
            || !window.is_visible()
        {
            return None;
        }
        let subtitle = &self.subtitles;
        let visible = subtitle.visible;
        Some(Cues {
            owner: self.command_owner()?,
            primary: visible.then(|| subtitle.snapshot.primary.clone()).flatten(),
            secondary: visible
                .then(|| subtitle.snapshot.secondary.clone())
                .flatten(),
            follow: subtitle.follow_primary(),
            gap: subtitle.lyric_gap(),
            scale: subtitle.lyric_scale(),
            top: if self.message.is_some() { 56. } else { 16. },
            font,
        })
    }

    pub(in crate::ui) fn screenshot_available(&self) -> bool {
        self.mode == Mode::Normal
            && self.details_available()
            && !self.player.state().still_image
            && !self.show_lyrics()
            && self
                .command_owner()
                .is_some_and(|owner| self.video.screenshot(owner).is_some())
    }

    pub(in crate::ui) fn begin_screenshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_frame_capture(Action::SaveFrame, window, cx);
    }

    pub(in crate::ui) fn begin_copy_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_frame_capture(Action::CopyFrame, window, cx);
    }

    fn begin_frame_capture(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing
            || self.modal_open()
            || !window.is_window_active()
            || !window.is_visible()
            || !self.screenshot_available()
        {
            return;
        }
        self.begin_details(window, cx);
        if let Some(dialog) = &self.details.dialog {
            let token = dialog.access.token.clone();
            self.detail_action(action, &token, window, cx);
        }
    }

    pub(super) fn frame_action(
        &mut self,
        action: Action,
        token: CancelToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.screenshot_available() || !window.is_visible() {
            if let Some(dialog) = self.share_details(&token) {
                dialog.status = "当前没有可读取的已显示视频帧。";
            }
            return;
        }
        let options = &mut self.details.capture;
        match action {
            Action::CaptureFormat => {
                options.format = match options.format {
                    Format::Png => Format::Jpeg,
                    Format::Jpeg => Format::Webp,
                    Format::Webp => Format::Png,
                };
                let next = options.format;
                if let Some(dialog) = self.share_details(&token) {
                    dialog.status = "格式只影响保存。复制始终使用无损像素。";
                }
                let value = crate::ui::windows::capture_format_to_str(next);
                self.save_preference(
                    iris_data::config::Change::ScreenshotFormat(value.to_owned()),
                    cx,
                );
                return;
            }
            Action::CaptureCaptions => {
                options.captions = !options.captions;
                let next = options.captions;
                if let Some(dialog) = self.share_details(&token) {
                    dialog.status = "只叠加当前可见的主副字幕，画面自带文字不变。";
                }
                self.save_preference(iris_data::config::Change::ScreenshotSubtitles(next), cx);
                return;
            }
            Action::SaveFrame | Action::CopyFrame => {}
            _ => return,
        }
        let include = options.captions;
        let default_dir = options.dir.clone();
        let auto_copy = action == Action::SaveFrame && options.clipboard;
        let file = (action == Action::SaveFrame).then_some(options.format);
        let Some(owner) = self.command_owner() else {
            return;
        };
        let Some(snapshot) = self.video.screenshot(owner) else {
            return;
        };
        let clip_shot = auto_copy.then(|| self.video.screenshot(owner)).flatten();
        let Some(dialog) = self.share_details(&token) else {
            return;
        };
        let fonts = include.then(|| Fonts::current(cx)).flatten();
        let clip_fonts = (include && clip_shot.is_some())
            .then(|| Fonts::current(cx))
            .flatten();
        let before = (file.is_none() || auto_copy)
            .then(clipboard_epoch)
            .flatten();
        dialog.busy = true;
        dialog.status = "正在读取当前显示的画面…";
        window.focus(&dialog.close, cx);
        let grant = token.clone();
        let work = cx.background_executor().spawn(async move {
            // Do not pin multiple GPU surfaces while waiting behind encoders.
            let _one = ENCODE.try_lock().ok_or(ErrorKind::WouldBlock)?;
            let clip =
                clip_shot.and_then(|shot| shot.prepare(include, None, clip_fonts, &grant).ok());
            let main = snapshot.prepare(include, file, fonts, &grant)?;
            Ok::<_, std::io::Error>((main, clip))
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.command_owner() != Some(owner) {
                    return;
                }
                let eligible = view.screenshot_available();
                let Some(dialog) = view.share_details(&token).filter(|d| d.busy) else {
                    return;
                };
                dialog.busy = false;
                if !eligible || !window.is_window_active() || !window.is_visible() {
                    dialog.status = "窗口已切换，截图未发送或保存。";
                    cx.notify();
                    return;
                }
                match result {
                    Err(error) => {
                        dialog.status = match error.kind() {
                            ErrorKind::WouldBlock => "另一张图片正在处理，请稍后重试。",
                            ErrorKind::Unsupported => {
                                "当前画面或所选字幕无法可靠读取，未输出截图。"
                            }
                            _ => "未能取得完整画面，未输出截图。",
                        };
                    }
                    Ok((
                        Capture {
                            width,
                            height,
                            captions,
                            content,
                        },
                        clip,
                    )) => {
                        let deferred_clip = clip.and_then(|c| match c.content {
                            Content::Clipboard(data) => {
                                Some(DeferredClipboard::new(owner, before, data))
                            }
                            Content::File(_) => None,
                        });
                        match content {
                            Content::Clipboard(data) => {
                                dialog.status =
                                    if data.publish_frame(owner, &token, before, window, cx) {
                                        dialog.saved_size = Some((width, height));
                                        if captions {
                                            "已发送截图及字幕"
                                        } else {
                                            "已发送截图，无叠加字幕"
                                        }
                                    } else {
                                        "剪贴板已更改或系统未确认，请重试。"
                                    };
                            }
                            Content::File(bytes) => {
                                let Some(format) = file else { return };
                                dialog.status = if default_dir.is_empty() {
                                    "请选择新建截图的文件夹"
                                } else {
                                    "正在保存到默认截图文件夹…"
                                };
                                dialog.busy = true;
                                let prepared = Prepared {
                                    format,
                                    dimensions: (width, height),
                                    bytes,
                                    captions,
                                    clipboard: deferred_clip,
                                };
                                view.save_capture(prepared, default_dir, token, window, cx);
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_capture(
        &self,
        mut prepared: Prepared,
        default_dir: String,
        token: CancelToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = prepared.format.filename();
        let configured = (!default_dir.is_empty())
            .then(|| PathBuf::from(&default_dir))
            .filter(|p| p.is_absolute() && p.is_dir());
        let picked = configured.is_none().then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(format!("在此文件夹新建 {name}").into()),
            })
        });
        cx.spawn_in(window, async move |view, cx| {
            let folder = if let Some(folder) = configured {
                Ok((folder, true))
            } else {
                match picked.unwrap().await {
                    Ok(Ok(Some(mut paths))) if paths.len() == 1 => {
                        if !view
                            .update(cx, |view, _| {
                                view.share_details(&token).is_some_and(|d| d.busy)
                            })
                            .unwrap_or(false)
                        {
                            return;
                        }
                        Ok((paths.remove(0), false))
                    }
                    Ok(Ok(None)) => Err("已取消截图保存"),
                    _ => Err("无法选择截图文件夹。"),
                }
            };
            let (saved, status) = match folder {
                Err(status) => (false, status),
                Ok((dir, is_default)) => {
                    let grant = token.clone();
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            if grant.is_cancelled() {
                                return Err(ErrorKind::Interrupted.into());
                            }
                            capture::save(destination(&dir, name)?, &prepared.bytes, &grant)
                        })
                        .await;
                    match result {
                        Ok(()) => (
                            true,
                            if prepared.captions {
                                "已保存截图及字幕"
                            } else {
                                "已保存截图，无叠加字幕"
                            },
                        ),
                        Err(e) if e.kind() == ErrorKind::AlreadyExists && is_default => (
                            false,
                            "默认目录已有同名文件或目标已更改，请换目录或手动选择。",
                        ),
                        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                            (false, "已有同名文件或目标已更改，请选择其他文件夹。")
                        }
                        Err(_) if is_default => (false, "无法保存到默认截图目录，请检查权限。"),
                        Err(_) => (false, "无法保存截图，请检查目录权限。"),
                    }
                }
            };
            let _ = view.update_in(cx, |view, window, cx| {
                let active = if let Some(dialog) = view.share_details(&token) {
                    dialog.status = status;
                    dialog.saved_size = saved.then_some(prepared.dimensions);
                    dialog.busy = false;
                    true
                } else {
                    false
                };
                if active {
                    if let Some((owner, before, data)) = prepared
                        .clipboard
                        .as_mut()
                        .and_then(|clip| clip.take_if_saved(saved, view.command_owner(), &token))
                    {
                        let _ = data.publish_frame(owner, &token, before, window, cx);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

/// Holds an auto-copy clipboard payload until `SaveFrame` finishes writing to
/// disk; cancellation, save error, owner change, or revocation drops it without
/// touching the system clipboard.
struct DeferredClipboard<O, T> {
    owner: O,
    before: Option<u64>,
    payload: Option<T>,
}

impl<O: Copy + PartialEq, T> DeferredClipboard<O, T> {
    fn new(owner: O, before: Option<u64>, payload: T) -> Self {
        Self {
            owner,
            before,
            payload: Some(payload),
        }
    }

    fn take_if_saved(
        &mut self,
        saved: bool,
        live_owner: Option<O>,
        token: &CancelToken,
    ) -> Option<(O, Option<u64>, T)> {
        if !saved || live_owner != Some(self.owner) || token.is_cancelled() {
            self.payload = None;
            return None;
        }
        self.payload
            .take()
            .map(|payload| (self.owner, self.before, payload))
    }
}

struct Prepared {
    format: Format,
    dimensions: (u32, u32),
    bytes: Vec<u8>,
    captions: bool,
    clipboard: Option<DeferredClipboard<LoadId, Clipboard>>,
}

impl Options {
    pub(super) fn label(&self, action: Action) -> (&'static str, &'static str) {
        let (name, label) = action.label();
        let caption = match action {
            Action::CaptureFormat if self.format == Format::Jpeg => "格式 JPEG",
            Action::CaptureFormat if self.format == Format::Webp => "格式 WebP",
            Action::CaptureCaptions if self.captions => "字幕 开",
            _ => label,
        };
        (name, caption)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ir045_deferred_clipboard_only_publishes_after_confirmed_save() {
        let owner = 7u64;
        let token = CancelToken::new();

        // Counterexample 1: folder picker cancelled (saved=false) drops payload, never publishes.
        let mut cancelled = DeferredClipboard::new(owner, Some(42), "frame-png");
        assert!(
            cancelled
                .take_if_saved(false, Some(owner), &token)
                .is_none()
        );
        // Cannot be released later even if retried with saved=true.
        assert!(cancelled.take_if_saved(true, Some(owner), &token).is_none());

        // Counterexample 2: disk save fails (AlreadyExists) -> never publishes clipboard.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let name = Format::Png.filename();
        std::fs::write(root.join(name), b"existing").unwrap();
        let fail_saved = destination(&root, name)
            .and_then(|dest| capture::save(dest, b"png", &token))
            .is_ok();
        assert!(!fail_saved);
        let mut on_err = DeferredClipboard::new(owner, Some(42), "frame-png");
        assert!(
            on_err
                .take_if_saved(fail_saved, Some(owner), &token)
                .is_none()
        );

        // Counterexample 3: playback owner changed or token cancelled -> never publishes.
        let mut moved = DeferredClipboard::new(owner, Some(42), "frame-png");
        assert!(moved.take_if_saved(true, Some(8u64), &token).is_none());
        let revoked = CancelToken::new();
        revoked.cancel();
        let mut on_revoke = DeferredClipboard::new(owner, Some(42), "frame-png");
        assert!(
            on_revoke
                .take_if_saved(true, Some(owner), &revoked)
                .is_none()
        );

        // Normal control: real disk save succeeds + owner & token match -> releases once.
        let fresh_dir = tempfile::tempdir().unwrap();
        let fresh_root = fresh_dir.path().canonicalize().unwrap();
        let ok_saved = capture::save(
            destination(&fresh_root, name).unwrap(),
            b"png-bytes",
            &token,
        )
        .is_ok();
        assert!(ok_saved);
        assert_eq!(std::fs::read(fresh_root.join(name)).unwrap(), b"png-bytes");
        let mut ok_clip = DeferredClipboard::new(owner, Some(99), "frame-png");
        assert_eq!(
            ok_clip.take_if_saved(ok_saved, Some(owner), &token),
            Some((owner, Some(99), "frame-png"))
        );
        // Single-use: second release returns None.
        assert!(ok_clip.take_if_saved(true, Some(owner), &token).is_none());
    }
}
