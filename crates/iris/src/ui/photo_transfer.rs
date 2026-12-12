//! Per-window user requests. Image and screenshot work follows the visible
//! media. A folder export owns a frozen selection, independent of navigation.
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use futures::lock::Mutex;
use gpui::{Context, PathPromptOptions, Window};
use iris_core::geometry::OrientationTransform;
use iris_core::locale::UiLocale;
use iris_core::photo::FileVersion;
use iris_core::photo::transfer::{CopyReport, LocalPhoto, Selection};

use super::WindowShell;
use crate::platform::{
    self,
    photo_transfer::{self, Clipboard, ClipboardData, Target},
};

// Serialize extra full-resolution bitmap conversions across all windows.
// Original-file copies stream independently with a small fixed buffer.
static PIXELS: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[derive(Clone, Copy, Debug)]
pub(super) enum CopyPhoto {
    Image,
    File,
}

#[derive(Default)]
pub(super) struct PhotoTransfer {
    clipboard: Option<Arc<AtomicBool>>,
    screenshot: Option<Arc<AtomicBool>>,
    export: Option<Arc<AtomicBool>>,
}

fn cancel(slot: &mut Option<Arc<AtomicBool>>) {
    if let Some(flag) = slot.take() {
        flag.store(true, Ordering::Release);
    }
}

impl PhotoTransfer {
    pub(super) fn cancel_current(&mut self) {
        cancel(&mut self.clipboard);
        cancel(&mut self.screenshot);
    }

    pub(super) fn clear(&mut self) {
        self.cancel_current();
        cancel(&mut self.export);
    }

    pub(super) fn exporting(&self) -> bool {
        self.export.is_some()
    }

    pub(super) fn cancel_export(&self) {
        if let Some(flag) = &self.export {
            // Keep the slot until completion so the user receives the count
            // already published. Privacy and shutdown remove it immediately.
            flag.store(true, Ordering::Release);
        }
    }
}

impl Drop for PhotoTransfer {
    fn drop(&mut self) {
        self.clear();
    }
}

impl WindowShell {
    fn local_photo_identity(&self) -> Option<(PathBuf, FileVersion)> {
        let session = self.playback_view();
        Some((
            session.current()?.to_owned(),
            session.photo_version()?.clone(),
        ))
    }

    pub(super) fn can_copy_photo(&self) -> bool {
        let session = self.playback_view();
        !self.settings().privacy_mode
            && !self.gallery_open()
            && !self.photo_open_failed()
            && session.may_share_current_identity()
            && session.current().is_some()
            && session.photo_version().is_some()
            && self.photo_ready()
    }

    pub(super) fn can_copy_photo_pixels(&self) -> bool {
        self.can_copy_photo()
            && (!self
                .playback_view()
                .current()
                .is_some_and(iris_core::photo::is_preview_format)
                || self.photo_plane().is_some_and(|plane| {
                    plane.pixels.size == plane.pixels.source && !plane.pixels.embedded_preview()
                }))
    }

    pub(super) fn copy_photo(
        &mut self,
        kind: CopyPhoto,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        if !window.is_window_active()
            || !self.can_copy_photo()
            || (matches!(kind, CopyPhoto::Image) && !self.can_copy_photo_pixels())
        {
            return;
        }
        let Some((path, version)) = self.local_photo_identity() else {
            return;
        };
        cancel(&mut self.photo_transfer.clipboard);
        let Some(board) = Clipboard::snapshot() else {
            self.show_error_toast(loc.pick("剪贴板不可用", "Clipboard unavailable"), cx);
            return;
        };
        let generation = self.playback().load_generation();
        let epoch = self.app.privacy_epoch();
        let flag = Arc::new(AtomicBool::new(false));
        self.photo_transfer.clipboard = Some(flag.clone());
        let cancelled = flag.clone();
        let full = self
            .photo_plane()
            .map(|plane| plane.pixels)
            .filter(|p| p.size == p.source);
        let task = cx.background_executor().spawn(async move {
            if cancelled.load(Ordering::Acquire) {
                return None;
            }
            let source = LocalPhoto::capture(path, Some(&version)).ok()?;
            let data = match kind {
                CopyPhoto::Image => {
                    let _guard = PIXELS.lock().await;
                    if cancelled.load(Ordering::Acquire) {
                        return None;
                    }
                    let rgba = photo_transfer::pixels(
                        &source,
                        full.as_deref(),
                        OrientationTransform::IDENTITY,
                        &cancelled,
                    )?;
                    ClipboardData::image(&rgba)?
                }
                CopyPhoto::File => ClipboardData::file(source.path())?,
            };
            if cancelled.load(Ordering::Acquire) {
                return None;
            }
            // Check the path again after any slow decode/encoding.
            source.open().ok()?;
            Some(data)
        });
        cx.spawn_in(window, async move |this, cx| {
            let data = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if flag.load(Ordering::Acquire) {
                    return;
                }
                this.photo_transfer.clipboard = None;
                if !window.is_window_active()
                    || generation != this.playback().load_generation()
                    || epoch != this.app.privacy_epoch()
                    || !this.can_copy_photo()
                {
                    return;
                }
                let Some(data) = data else {
                    this.show_error_toast(
                        loc.pick(
                            "复制失败，请检查原图",
                            "Copy failed. Check the original photo.",
                        ),
                        cx,
                    );
                    return;
                };
                if board.publish(window, data) {
                    let message = match kind {
                        CopyPhoto::Image => loc.pick("图片已复制", "Image copied"),
                        CopyPhoto::File => loc.pick("文件已复制", "File copied"),
                    };
                    this.show_toast(message, cx);
                } else {
                    this.show_error_toast(
                        loc.pick(
                            "复制失败，剪贴板已更改或不可用",
                            "Copy failed. Clipboard changed or unavailable.",
                        ),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    pub(super) fn save_native_screenshot(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        if !self.can_copy_photo_pixels() || self.photos.comparing() {
            self.show_error_toast(
                loc.pick("当前图片无法截图", "Screenshot unavailable for this photo"),
                cx,
            );
            return;
        }
        let Some((current, version)) = self.local_photo_identity() else {
            return;
        };
        let Some(plane) = self.photo_plane() else {
            return;
        };
        let view = plane.orientation;
        let full = (plane.pixels.size == plane.pixels.source).then_some(plane.pixels);
        let custom = self.settings().screenshot_dir.trim().to_owned();
        let format = self.settings().screenshot_format;
        let generation = self.playback().load_generation();
        let epoch = self.app.privacy_epoch();
        let cancelled = Arc::new(AtomicBool::new(false));
        cancel(&mut self.photo_transfer.screenshot);
        self.photo_transfer.screenshot = Some(cancelled.clone());
        let flag = cancelled.clone();
        let task = cx.background_executor().spawn(async move {
            let _guard = PIXELS.lock().await;
            if cancelled.load(Ordering::Acquire) {
                return None;
            }
            let source = LocalPhoto::capture(current, Some(&version)).ok()?;
            let rgba = photo_transfer::pixels(&source, full.as_deref(), view, &cancelled)?;
            let bytes = photo_transfer::encode(&rgba, format)?;
            if cancelled.load(Ordering::Acquire) {
                return None;
            }
            let target = match Target::resolve()? {
                Target::Desktop if path.is_absolute() => path,
                Target::Desktop => {
                    let dir = if custom.is_empty() {
                        platform::default_screenshot_dir()
                    } else {
                        PathBuf::from(custom)
                    };
                    if !dir.is_absolute() {
                        return None;
                    }
                    dir.join(path.file_name()?)
                }
                #[cfg(feature = "devtools")]
                Target::Isolated { profile, .. } => {
                    profile.join("Screenshots").join(path.file_name()?)
                }
            };
            std::fs::create_dir_all(target.parent()?).ok()?;
            source.save_screenshot(&target, &bytes, &cancelled).ok()
        });
        cx.spawn(async move |this, cx| {
            let saved = task.await.is_some();
            let _ = this.update(cx, |this, cx| {
                if flag.load(Ordering::Acquire) {
                    return;
                }
                this.photo_transfer.screenshot = None;
                if epoch != this.app.privacy_epoch()
                    || generation != this.playback().load_generation()
                {
                    return;
                }
                if saved {
                    this.show_toast(loc.pick("截图已保存", "Screenshot saved"), cx);
                } else {
                    this.show_error_toast(
                        loc.pick(
                            "截图失败，请检查原图或保存目录",
                            "Screenshot failed. Check the original or destination.",
                        ),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    pub(super) fn can_export_photos(&self) -> bool {
        let session = self.playback_view();
        !self.settings().privacy_mode
            && !self.media_load_pending()
            && !self.plugins().host_annotation_in_flight()
            && (self.gallery_open() || session.current().is_some())
            && (session.current().is_none() || session.may_share_current_identity())
    }

    pub(super) fn export_filtered_photos(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        if self.photo_transfer.exporting() {
            self.show_toast(loc.pick("正在复制照片…", "Copying photos…"), cx);
            return;
        }
        if !self.can_export_photos() {
            self.show_error_toast(
                loc.pick(
                    "当前无法复制筛选结果",
                    "Cannot copy the selection right now",
                ),
                cx,
            );
            return;
        }
        let paths = self.app.filtered_local_photos();
        if paths.is_empty() {
            self.show_toast(
                loc.pick("没有符合条件的本地照片", "No matching local photos"),
                cx,
            );
            return;
        }
        let Some(destination) = Target::resolve() else {
            self.show_error_toast(loc.pick("无法选择文件夹", "Folder picker unavailable"), cx);
            return;
        };
        let current = self.local_photo_identity();
        let epoch = self.app.privacy_epoch();
        let total = paths.len();
        let flag = Arc::new(AtomicBool::new(false));
        self.photo_transfer.export = Some(flag.clone());
        let cancelled = flag.clone();
        let selection = cx
            .background_executor()
            .spawn(async move { Selection::capture(paths, current, &cancelled) });
        self.show_toast(loc.pick("正在检查原图…", "Checking originals…"), cx);
        cx.spawn(async move |this, cx| {
            let selection = selection.await;
            let report = async {
                let selection = selection.ok()?;
                if flag.load(Ordering::Acquire) {
                    return None;
                }
                if selection.count() == 0 {
                    return Some(CopyReport {
                        failed: total,
                        ..CopyReport::default()
                    });
                }
                let folder = match destination {
                    Target::Desktop => {
                        let receiver = this
                            .update(cx, |_, cx| {
                                cx.prompt_for_paths(PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: Some(loc.pick("复制到此文件夹", "Copy Here").into()),
                                })
                            })
                            .ok()?;
                        match receiver.await {
                            Ok(Ok(Some(mut paths))) if paths.len() == 1 => paths.pop()?,
                            Ok(Ok(None)) => return None,
                            _ => {
                                return Some(CopyReport {
                                    failed: total,
                                    ..CopyReport::default()
                                });
                            }
                        }
                    }
                    #[cfg(feature = "devtools")]
                    Target::Isolated { profile, .. } => profile.join("Export"),
                };
                if flag.load(Ordering::Acquire) {
                    return None;
                }
                this.update(cx, |this, cx| {
                    this.show_toast(loc.pick("正在复制照片…", "Copying photos…"), cx)
                })
                .ok()?;
                let cancelled = flag.clone();
                Some(
                    cx.background_executor()
                        .spawn(async move { selection.copy_into(&folder, &cancelled) })
                        .await,
                )
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                if this.app.privacy_epoch() != epoch
                    || !this
                        .photo_transfer
                        .export
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &flag))
                {
                    return;
                }
                this.photo_transfer.export = None;
                let Some(report) = report else {
                    this.show_toast(loc.pick("已取消复制", "Copy cancelled"), cx);
                    return;
                };
                let message = export_message(loc, &report, flag.load(Ordering::Acquire));
                if report.failed == 0 {
                    this.show_toast(message, cx);
                } else {
                    this.show_error_toast(message, cx);
                }
            });
        })
        .detach();
    }
}

fn export_message(loc: UiLocale, report: &CopyReport, cancelled: bool) -> String {
    let CopyReport {
        copied,
        renamed,
        failed,
    } = report;
    let prefix = if cancelled {
        loc.pick("已取消 · ", "Cancelled · ")
    } else {
        ""
    };
    match loc {
        UiLocale::ZhHans => {
            format!("{prefix}已复制 {copied} 张，同名改名 {renamed} 张，失败 {failed} 张")
        }
        UiLocale::En => {
            let noun = if *copied == 1 { "photo" } else { "photos" };
            format!("{prefix}Copied {copied} {noun} · {renamed} renamed · {failed} failed")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_transfer_navigation_keeps_export_but_privacy_and_close_cancel_every_job() {
        let mut current = PhotoTransfer::default();
        let other = PhotoTransfer::default();
        let single = Arc::new(AtomicBool::new(false));
        let shot = Arc::new(AtomicBool::new(false));
        let batch = Arc::new(AtomicBool::new(false));
        current.clipboard = Some(single.clone());
        current.screenshot = Some(shot.clone());
        current.export = Some(batch.clone());
        drop(other);
        assert!(!single.load(Ordering::Acquire));
        current.cancel_current();
        assert!(single.load(Ordering::Acquire) && shot.load(Ordering::Acquire));
        assert!(current.exporting() && !batch.load(Ordering::Acquire));
        current.clear();
        assert!(!current.exporting() && batch.load(Ordering::Acquire));
        let late = Arc::new(AtomicBool::new(false));
        current.export = Some(late.clone());
        drop(current);
        assert!(late.load(Ordering::Acquire));
    }

    #[test]
    fn photo_transfer_interrupted_export_reports_completed_and_failed_items() {
        let result = CopyReport {
            copied: 3,
            renamed: 1,
            failed: 2,
        };
        assert_eq!(
            export_message(UiLocale::En, &result, true),
            "Cancelled · Copied 3 photos · 1 renamed · 2 failed"
        );
        assert_eq!(
            export_message(UiLocale::ZhHans, &result, false),
            "已复制 3 张，同名改名 1 张，失败 2 张"
        );
    }
}
