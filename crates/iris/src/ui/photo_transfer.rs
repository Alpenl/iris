//! Per-window user requests. Image and screenshot work follows the visible
//! media. A folder export owns a frozen selection, independent of navigation.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use futures::lock::Mutex;
use gpui::{Context, PathPromptOptions, Window};
use iris_app::{CompletedScreenshot, PluginDomainChanges};
use iris_core::geometry::OrientationTransform;
use iris_core::library::{self, Kind};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::photo::FileVersion;
use iris_core::photo::transfer::{CopyReport, LocalPhoto, Selection};

use super::WindowShell;
use crate::platform::{
    self, TrashError,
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

// All windows write to the same desktop. A later choice cancels earlier work
// and waits for a shell call that has already started before changing it again.
#[derive(Default)]
struct DesktopWrites {
    latest: CancelSlot,
    serial: Arc<Mutex<()>>,
}

impl gpui::Global for DesktopWrites {}

impl DesktopWrites {
    fn begin(&mut self, transfer: &mut PhotoTransfer) -> Arc<AtomicBool> {
        let flag = self.latest.arm();
        // Navigation, privacy changes and closing the owning window cancel the same job.
        transfer.desktop.0 = Some(flag.clone());
        flag
    }
}

#[derive(Default)]
struct CancelSlot(Option<Arc<AtomicBool>>);

impl CancelSlot {
    fn arm(&mut self) -> Arc<AtomicBool> {
        self.cancel();
        let flag = Arc::new(AtomicBool::new(false));
        self.0 = Some(flag.clone());
        flag
    }

    fn cancel(&mut self) {
        if let Some(flag) = self.0.take() {
            flag.store(true, Ordering::Release);
        }
    }

    fn is_active(&self, flag: &Arc<AtomicBool>) -> bool {
        !flag.load(Ordering::Acquire)
            && self
                .0
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, flag))
    }

    fn complete(&mut self, flag: &Arc<AtomicBool>) -> bool {
        if flag.load(Ordering::Acquire) {
            return false;
        }
        if self
            .0
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, flag))
        {
            self.0 = None;
            true
        } else {
            false
        }
    }
}

#[derive(Default)]
enum ExportState {
    #[default]
    Idle,
    Running {
        id: u64,
        cancelled: Arc<AtomicBool>,
    },
    Cancelling {
        id: u64,
        cancelled: Arc<AtomicBool>,
    },
}

enum ExportOutcome {
    Cancelled,
    Finished(CopyReport),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScreenshotClipboardOutcome {
    Copied,
    Disabled,
    PrivacyBlocked,
    Skipped,
}

fn screenshot_saved_toast(
    loc: UiLocale,
    file_name: Option<&str>,
    outcome: ScreenshotClipboardOutcome,
) -> String {
    let base = match outcome {
        ScreenshotClipboardOutcome::Copied => loc.pick(
            "截图已保存并复制到剪贴板",
            "Screenshot saved and copied to clipboard",
        ),
        ScreenshotClipboardOutcome::Disabled => loc.pick("截图已保存", "Screenshot saved"),
        ScreenshotClipboardOutcome::PrivacyBlocked => loc.pick(
            "截图已保存（无痕模式未写入剪贴板）",
            "Screenshot saved (clipboard paused in Privacy Mode)",
        ),
        ScreenshotClipboardOutcome::Skipped => loc.pick(
            "截图已保存（未复制到剪贴板）",
            "Screenshot saved (clipboard skipped)",
        ),
    };
    match file_name.filter(|name| !name.is_empty()) {
        Some(name) => format!("{base} · {name}"),
        None => base.to_owned(),
    }
}

const fn screenshot_failed_toast(loc: UiLocale) -> &'static str {
    loc.pick("截图失败，请稍后重试", "Screenshot failed; please retry")
}

const fn trash_succeeded_toast(loc: UiLocale, is_macos: bool) -> &'static str {
    if is_macos {
        loc.pick("已移至废纸篓", "Moved to Trash")
    } else {
        loc.pick("已移至回收站", "Moved to Trash")
    }
}

const fn trash_privacy_toast(loc: UiLocale, is_macos: bool) -> &'static str {
    if is_macos {
        loc.pick(
            "隐私模式下无法移至废纸篓",
            "Cannot move to Trash in Privacy Mode",
        )
    } else {
        loc.pick(
            "隐私模式下无法移至回收站",
            "Cannot move to Trash in Privacy Mode",
        )
    }
}

const fn trash_failed_toast(loc: UiLocale, err: TrashError, is_macos: bool) -> &'static str {
    match err {
        TrashError::NotLocal => {
            if is_macos {
                loc.pick(
                    "仅本地照片支持移至废纸篓",
                    "Only local photos can be moved to Trash",
                )
            } else {
                loc.pick(
                    "仅本地照片支持移至回收站",
                    "Only local photos can be moved to Trash",
                )
            }
        }
        TrashError::UnsupportedVolume => {
            if is_macos {
                loc.pick(
                    "当前磁盘不支持废纸篓，未删除文件",
                    "This volume does not support Trash; file kept",
                )
            } else {
                loc.pick(
                    "当前磁盘不支持回收站，未删除文件",
                    "This drive does not support the Recycle Bin; file kept",
                )
            }
        }
        TrashError::InUse => {
            if is_macos {
                loc.pick(
                    "照片正被占用，无法移至废纸篓",
                    "Photo is in use and cannot be moved to Trash",
                )
            } else {
                loc.pick(
                    "照片正被占用，无法移至回收站",
                    "Photo is in use and cannot be moved to Trash",
                )
            }
        }
        TrashError::PermissionDenied => {
            if is_macos {
                loc.pick(
                    "没有权限移至废纸篓",
                    "Permission denied moving photo to Trash",
                )
            } else {
                loc.pick(
                    "没有权限移至回收站",
                    "Permission denied moving photo to Trash",
                )
            }
        }
        TrashError::Changed => {
            if is_macos {
                loc.pick(
                    "无法移至废纸篓，请检查原图",
                    "Could not move to Trash. Check the original photo.",
                )
            } else {
                loc.pick(
                    "无法移至回收站，请检查原图",
                    "Could not move to Trash. Check the original photo.",
                )
            }
        }
        TrashError::Failed | TrashError::Cancelled => {
            if is_macos {
                loc.pick(
                    "移至废纸篓失败，请稍后重试",
                    "Failed to move photo to Trash",
                )
            } else {
                loc.pick(
                    "移至回收站失败，请稍后重试",
                    "Failed to move photo to Trash",
                )
            }
        }
    }
}

fn is_local_trashable_photo_path(path: &Path) -> bool {
    path.is_absolute()
        && !library::is_slow_network_path(path)
        && library::kind_of(path) == Some(Kind::Photo)
}

struct PendingVideoScreenshot {
    epoch: u64,
    clipboard: Option<(Clipboard, Arc<AtomicBool>)>,
}

#[derive(Default)]
pub(super) struct PhotoTransfer {
    clipboard: CancelSlot,
    screenshot: CancelSlot,
    desktop: CancelSlot,
    trash: CancelSlot,
    video_screenshots: BTreeMap<u64, PendingVideoScreenshot>,
    export: ExportState,
    next_export_id: u64,
}

impl PhotoTransfer {
    /// Cancels only the active clipboard copy (used on window deactivation so
    /// disk screenshots survive alt-tabbing, matching mpv screenshot behavior).
    pub(super) fn cancel_clipboard(&mut self) {
        self.clipboard.cancel();
    }

    /// A plugin playlist can release the old stream before the next resolve
    /// finishes, even if the new item never opens. A pending quality switch
    /// still owns its current stream.
    pub(super) fn sync_plugin_playback(
        &mut self,
        changes: &PluginDomainChanges,
        scoped_released: bool,
    ) {
        if changes.playback_changed && scoped_released {
            self.cancel_current();
        }
    }

    /// Cancels media-scoped transfers when navigating away from the current item.
    pub(super) fn cancel_current(&mut self) {
        self.clipboard.cancel();
        self.screenshot.cancel();
        self.desktop.cancel();
        self.trash.cancel();
    }

    pub(super) fn trashing(&self) -> bool {
        self.trash.0.is_some()
    }

    pub(super) fn clear(&mut self) {
        self.cancel_current();
        self.video_screenshots.clear();
        match std::mem::take(&mut self.export) {
            ExportState::Idle => {}
            ExportState::Running { cancelled, .. } | ExportState::Cancelling { cancelled, .. } => {
                cancelled.store(true, Ordering::Release);
            }
        }
    }

    fn register_video_screenshot(&mut self, receipt: u64, epoch: u64, board: Option<Clipboard>) {
        if receipt == 0 {
            return;
        }
        let clipboard = board.map(|board| {
            let flag = self.clipboard.arm();
            (board, flag)
        });
        self.video_screenshots
            .insert(receipt, PendingVideoScreenshot { epoch, clipboard });
    }

    fn take_video_screenshot(&mut self, receipt: u64) -> Option<PendingVideoScreenshot> {
        self.video_screenshots.remove(&receipt)
    }

    pub(super) fn exporting(&self) -> bool {
        !matches!(self.export, ExportState::Idle)
    }

    pub(super) fn export_cancelling(&self) -> bool {
        matches!(self.export, ExportState::Cancelling { .. })
    }

    fn begin_export(&mut self) -> (u64, Arc<AtomicBool>) {
        self.next_export_id = self.next_export_id.wrapping_add(1).max(1);
        let id = self.next_export_id;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.export = ExportState::Running {
            id,
            cancelled: cancelled.clone(),
        };
        (id, cancelled)
    }

    /// Requests cancellation of an in-flight batch export while keeping the job
    /// tracked in `Cancelling` state until completion reports partial counts.
    /// Returns `true` when transitioning from `Running` -> `Cancelling`.
    pub(super) fn cancel_export(&mut self) -> bool {
        match std::mem::take(&mut self.export) {
            ExportState::Running { id, cancelled } => {
                cancelled.store(true, Ordering::Release);
                self.export = ExportState::Cancelling { id, cancelled };
                true
            }
            other => {
                self.export = other;
                false
            }
        }
    }

    /// Completes the export job matching `id` and returns whether cancellation
    /// was requested (`Some(was_cancelled)`), or `None` if already cleared.
    fn finish_export(&mut self, id: u64) -> Option<bool> {
        let matches = match &self.export {
            ExportState::Running { id: active, .. }
            | ExportState::Cancelling { id: active, .. } => *active == id,
            ExportState::Idle => false,
        };
        if !matches {
            return None;
        }
        match std::mem::take(&mut self.export) {
            ExportState::Running { cancelled, .. } => Some(cancelled.load(Ordering::Acquire)),
            ExportState::Cancelling { .. } => Some(true),
            ExportState::Idle => None,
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
        self.photo_interactive()
            && !self.settings().privacy_mode
            && session.may_share_current_identity()
            && session.current().is_some()
            && session.photo_version().is_some()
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

    /// Copies the actual image bytes returned by a plugin to the native image clipboard.
    pub(super) fn copy_plugin_image(
        &mut self,
        bytes: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        if !window.is_window_active() || self.settings().privacy_mode {
            return;
        }
        let Some(board) = Clipboard::snapshot() else {
            self.show_error_toast(loc.pick("剪贴板不可用", "Clipboard unavailable"), cx);
            return;
        };
        self.photo_transfer.clipboard.cancel();
        let epoch = self.app.privacy_epoch();
        let flag = self.photo_transfer.clipboard.arm();
        let cancelled = flag.clone();
        let task = cx.background_executor().spawn(async move {
            if cancelled.load(Ordering::Acquire) {
                return None;
            }
            let rgba = photo_transfer::decode_clipboard_image(&bytes)?;
            if cancelled.load(Ordering::Acquire) {
                return None;
            }
            ClipboardData::image(&rgba)
        });
        cx.spawn_in(window, async move |this, cx| {
            let data = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.photo_transfer.clipboard.complete(&flag) {
                    return;
                }
                if !window.is_window_active()
                    || epoch != this.app.privacy_epoch()
                    || this.settings().privacy_mode
                {
                    return;
                }
                let Some(data) = data else {
                    this.show_error_toast(
                        loc.pick("图片解码失败或图片过大", "Image is invalid or too large"),
                        cx,
                    );
                    return;
                };
                if board.publish(window, data) {
                    this.show_toast(loc.pick("图片已复制", "Image copied"), cx);
                } else {
                    this.show_error_toast(
                        loc.pick("复制失败，剪贴板已更改或不可用", "Copy failed. Clipboard changed or unavailable."),
                        cx,
                    );
                }
            });
        })
        .detach();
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
        self.photo_transfer.clipboard.cancel();
        let Some(board) = Clipboard::snapshot() else {
            self.show_error_toast(loc.pick("剪贴板不可用", "Clipboard unavailable"), cx);
            return;
        };
        let generation = self.playback().load_generation();
        let epoch = self.app.privacy_epoch();
        let flag = self.photo_transfer.clipboard.arm();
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
                if !this.photo_transfer.clipboard.complete(&flag) {
                    return;
                }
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

    pub(super) fn can_set_desktop_background(&self) -> bool {
        self.can_copy_photo()
            && self
                .playback_view()
                .current()
                .is_some_and(platform::supports_desktop_background)
    }

    pub(super) fn can_trash_photo(&self) -> bool {
        self.can_copy_photo()
            && !self.photo_transfer.trashing()
            && self
                .playback_view()
                .current()
                .is_some_and(is_local_trashable_photo_path)
    }

    fn has_live_text_input_focus(&self, window: &Window) -> bool {
        let ti = &self.text_inputs;
        (ti.search_open && ti.search_focus.is_focused(window))
            || (self.overlays.palette_open && ti.palette_focus.is_focused(window))
            || (ti.active_form_key.is_some() && ti.form_focused_here(window))
            || ti.recorder_focus.is_focused(window)
    }

    /// Keyboard entry point for `photo_trash` (`Delete` in Photo mode): strictly blocks
    /// whenever any text input, modal, popover, menu, directory popup, settings window,
    /// sidebar keyboard navigation, or photo gallery is active.
    pub(super) fn trash_photo_key_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active()
            || window.window_handle().window_id() != self.window_handle.window_id()
            || self.is_settings_window(window)
            || self.has_blocking_overlay()
            || self.overlays.dir_popup.is_open()
            || self.text_inputs.is_any_focused(window)
            || self.sidebar_kb_nav_active()
            || (self.catalog_ui.sidebar_kb_active && self.catalog_ui.playlist_focus.is_some())
            || self.gallery_open()
        {
            return;
        }
        self.trash_current_photo(window, cx);
    }

    /// Moves the currently displayed verified local photo to the OS Recycle Bin / Trash
    /// on a background worker, then evicts caches, removes it from the active catalog/queue,
    /// and advances smoothly to the next (or previous) photo or clean idle state.
    pub(super) fn trash_current_photo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active()
            || window.window_handle().window_id() != self.window_handle.window_id()
            || self.is_settings_window(window)
            || self.has_blocking_overlay()
            || self.overlays.dir_popup.is_open()
            || self.gallery_open()
            || self.has_live_text_input_focus(window)
            || (self.catalog_ui.sidebar_kb_active && self.catalog_ui.playlist_focus.is_some())
            || self.photo_transfer.trashing()
            || !self.photo_interactive()
        {
            return;
        }
        let loc = self.ui_locale();
        if self.settings().privacy_mode {
            self.show_error_toast(trash_privacy_toast(loc, platform::IS_MACOS), cx);
            return;
        }
        let session = self.playback_view();
        if !session.may_share_current_identity() {
            self.show_error_toast(
                trash_failed_toast(loc, TrashError::NotLocal, platform::IS_MACOS),
                cx,
            );
            return;
        }
        let Some((path, version)) = self.local_photo_identity() else {
            self.show_error_toast(
                trash_failed_toast(loc, TrashError::NotLocal, platform::IS_MACOS),
                cx,
            );
            return;
        };
        if !is_local_trashable_photo_path(&path) {
            self.show_error_toast(
                trash_failed_toast(loc, TrashError::NotLocal, platform::IS_MACOS),
                cx,
            );
            return;
        }
        let is_mpv_photo = session.native_photo_rotation().is_none();

        self.stop_slideshow();
        self.end_photo_peek(None, cx);
        self.photo_transfer.cancel_current();
        self.photos.cancel();
        let decode_lock = self.photos.decode_lock();
        let generation = self.playback().load_generation();
        let epoch = self.app.privacy_epoch();
        let flag = self.photo_transfer.trash.arm();
        let cancelled = flag.clone();
        let task_path = path.clone();
        let task_version = version.clone();
        let task = cx.background_executor().spawn(async move {
            let _guard = decode_lock.lock().await;
            platform::capture_and_trash_local_photo(task_path, &task_version, &cancelled)
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            if result == Err(TrashError::InUse) && is_mpv_photo {
                let stopped_gen = this
                    .update_in(cx, |this, _, _| {
                        if this.photo_transfer.trash.is_active(&flag)
                            && generation == this.playback().load_generation()
                            && epoch == this.app.privacy_epoch()
                            && this.playback_view().current() == Some(path.as_path())
                        {
                            let _ = this.app.release_playback_for_trash();
                            Some(this.playback().load_generation())
                        } else {
                            None
                        }
                    })
                    .ok()
                    .flatten();
                if let Some(stopped_gen) = stopped_gen {
                    let retry_path = path.clone();
                    let retry_version = version.clone();
                    let retry_cancel = flag.clone();
                    let bg = cx.background_executor().clone();
                    let retry_result = cx
                        .background_executor()
                        .spawn(async move {
                            let mut last = Err(TrashError::InUse);
                            for attempt in 0..20 {
                                if retry_cancel.load(Ordering::Acquire) {
                                    return Err(TrashError::Cancelled);
                                }
                                if attempt > 0 {
                                    bg.timer(Duration::from_millis(25)).await;
                                }
                                last = platform::capture_and_trash_local_photo(
                                    retry_path.clone(),
                                    &retry_version,
                                    &retry_cancel,
                                );
                                if last != Err(TrashError::InUse) {
                                    break;
                                }
                            }
                            last
                        })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        let slot_completed = this.photo_transfer.trash.complete(&flag);
                        let still_waiting = slot_completed
                            && stopped_gen == this.playback().load_generation()
                            && epoch == this.app.privacy_epoch();
                        match retry_result {
                            Ok(()) => {
                                this.finish_trashed_photo(&path, epoch, still_waiting, window, cx);
                            }
                            Err(err) => {
                                if still_waiting {
                                    this.open_path(&path, cx);
                                    if err != TrashError::Cancelled {
                                        this.show_error_toast(
                                            trash_failed_toast(
                                                this.ui_locale(),
                                                err,
                                                platform::IS_MACOS,
                                            ),
                                            cx,
                                        );
                                    }
                                }
                            }
                        }
                    });
                    return;
                }
            }

            let _ = this.update_in(cx, |this, window, cx| {
                let slot_completed = this.photo_transfer.trash.complete(&flag);
                match result {
                    Ok(()) => {
                        let still_viewing = slot_completed
                            && generation == this.playback().load_generation()
                            && epoch == this.app.privacy_epoch()
                            && this.playback_view().current() == Some(path.as_path());
                        this.finish_trashed_photo(&path, epoch, still_viewing, window, cx);
                    }
                    Err(err) => {
                        if slot_completed
                            && err != TrashError::Cancelled
                            && generation == this.playback().load_generation()
                            && epoch == this.app.privacy_epoch()
                        {
                            this.show_error_toast(
                                trash_failed_toast(this.ui_locale(), err, platform::IS_MACOS),
                                cx,
                            );
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn finish_trashed_photo(
        &mut self,
        path: &Path,
        epoch: u64,
        still_viewing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cleared_photo_plane = self.photos.evict_trashed_path(path);
        let trashed_uri = MediaUri::from(path);
        self.catalog_ui.thumbs.evict(&trashed_uri);
        let outcome = self.app.remove_trashed_local_photo(path, still_viewing);
        if outcome.queue_changed {
            self.broadcast_queue_changed_now(Some(window), cx);
        }
        if still_viewing {
            if let Some(next_uri) = outcome.next_photo {
                if cleared_photo_plane
                    && let Some(video) = self.active().video.borrow_mut().as_mut()
                {
                    video.set_photos(&[]);
                }
                self.photos.direction = 1;
                self.open_media_uri(&next_uri, None, cx);
                self.refresh_gallery(cx);
            } else {
                self.plugin_ui.reset_marker_page();
                if self.reset_ui_for_media_stop_or_change(true, cx) {
                    self.reconcile_input_focus(window, cx);
                }
                if let Some(video) = self.active().video.borrow_mut().as_mut() {
                    video.set_photos(&[]);
                }
                self.catalog_ui.gallery.reset();
                self.catalog_ui.thumbs.enqueue_window(Vec::new());
                self.sync_viewport_effects(cx);
                self.sleep_preventer
                    .set_active(self.app.playback().should_prevent_sleep());
                self.sync_now_playing(true, cx);
                let closed_out = self.app.broadcast_plugin_media_closed(Instant::now());
                self.apply_plugin_outcome(closed_out, Some(window), cx);
                self.schedule_sync_window_fit(cx);
            }
        } else {
            if cleared_photo_plane {
                self.sync_native_photo(cx);
            }
            self.ensure_filmstrip_thumbnails(cx);
            self.refresh_gallery(cx);
        }
        if self.catalog_ui.sidebar_kb_active {
            self.sync_sidebar_kb_cursor(cx);
        }
        if epoch == self.app.privacy_epoch() {
            self.show_toast(
                trash_succeeded_toast(self.ui_locale(), platform::IS_MACOS),
                cx,
            );
        }
        self.notify_ui(cx);
    }

    /// Hands the original file to the system. Iris neither converts nor modifies it.
    pub(super) fn set_desktop_background(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Tests run against a disposable profile and must not touch the real desktop.
        if !self.can_set_desktop_background() || !matches!(Target::resolve(), Some(Target::Desktop))
        {
            return;
        }
        let Some((path, version)) = self.local_photo_identity() else {
            return;
        };
        let loc = self.ui_locale();
        let epoch = self.app.privacy_epoch();
        let generation = self.playback().load_generation();
        let current = move |this: &WindowShell| {
            epoch == this.app.privacy_epoch()
                && generation == this.playback().load_generation()
                && this.can_set_desktop_background()
        };
        let writes = cx.default_global::<DesktopWrites>();
        let flag = writes.begin(&mut self.photo_transfer);
        let serial = writes.serial.clone();
        let task = cx
            .background_executor()
            .spawn(async move { LocalPhoto::capture(path, Some(&version)).ok() });
        cx.spawn_in(window, async move |this, cx| {
            let source = task.await;
            let _guard = serial.lock().await;
            if flag.load(Ordering::Acquire)
                || !this
                    .update_in(cx, |this, _, _| current(this))
                    .unwrap_or(false)
            {
                return;
            }
            let cancelled = flag.clone();
            let apply = move || {
                source.is_some_and(|source| platform::set_desktop_background(&source, &cancelled))
            };
            // AppKit requires the main thread. Windows may copy a large file in SetWallpaper.
            let done = if platform::IS_MACOS {
                apply()
            } else {
                cx.background_executor().spawn(async move { apply() }).await
            };
            let _ = this.update_in(cx, |this, _, cx| {
                if !this.photo_transfer.desktop.complete(&flag) || !current(this) {
                    return;
                }
                if done {
                    this.show_toast(loc.pick("已设为桌面背景", "Desktop background updated"), cx);
                } else {
                    this.show_error_toast(
                        loc.pick(
                            "无法设为桌面背景，请检查原图",
                            "Could not set the desktop background. Check the original photo.",
                        ),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    pub(super) fn register_video_screenshot(&mut self, receipt: u64, board: Option<Clipboard>) {
        self.photo_transfer
            .register_video_screenshot(receipt, self.app.privacy_epoch(), board);
    }

    pub(super) fn handle_completed_video_screenshot(
        &mut self,
        completed: CompletedScreenshot,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.photo_transfer.take_video_screenshot(completed.id) else {
            return;
        };
        if pending.epoch != self.app.privacy_epoch() {
            if let Some((_, flag)) = pending.clipboard {
                let _ = self.photo_transfer.clipboard.complete(&flag);
            }
            return;
        }
        let loc = self.ui_locale();
        if let Some(code) = completed.error {
            if let Some((_, flag)) = pending.clipboard {
                let _ = self.photo_transfer.clipboard.complete(&flag);
            }
            log::warn!("screenshot failed with mpv error {code}");
            self.show_error_toast(screenshot_failed_toast(loc), cx);
            return;
        }
        let file_name = completed
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        if !completed.copy_to_clipboard || self.settings().privacy_mode {
            if let Some((_, flag)) = pending.clipboard {
                let _ = self.photo_transfer.clipboard.complete(&flag);
            }
            let outcome =
                if self.settings().privacy_mode && self.settings().screenshot_copy_clipboard {
                    ScreenshotClipboardOutcome::PrivacyBlocked
                } else {
                    ScreenshotClipboardOutcome::Disabled
                };
            self.show_toast(
                screenshot_saved_toast(loc, file_name.as_deref(), outcome),
                cx,
            );
            return;
        }
        let Some((board, clip_flag)) = pending.clipboard else {
            self.show_toast(
                screenshot_saved_toast(
                    loc,
                    file_name.as_deref(),
                    ScreenshotClipboardOutcome::Skipped,
                ),
                cx,
            );
            return;
        };
        if clip_flag.load(Ordering::Acquire) {
            self.show_toast(
                screenshot_saved_toast(
                    loc,
                    file_name.as_deref(),
                    ScreenshotClipboardOutcome::Skipped,
                ),
                cx,
            );
            return;
        }
        let path = completed.path;
        let cancelled = clip_flag.clone();
        let task = cx.background_executor().spawn(async move {
            let _guard = PIXELS.lock().await;
            if cancelled.load(Ordering::Acquire) {
                return None;
            }
            let rgba = photo_transfer::decode_saved_screenshot(&path, &cancelled)?;
            if cancelled.load(Ordering::Acquire) {
                return None;
            }
            ClipboardData::image(&rgba)
        });
        let epoch = pending.epoch;
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let data = task.await;
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| {
                    if epoch != this.app.privacy_epoch() {
                        let _ = this.photo_transfer.clipboard.complete(&clip_flag);
                        return;
                    }
                    let allow_publish = window.is_window_active() && !this.settings().privacy_mode;
                    let outcome = finish_screenshot_clipboard(
                        &mut this.photo_transfer,
                        &clip_flag,
                        allow_publish,
                        data,
                        |payload| board.publish(window, payload),
                    );
                    this.show_toast(
                        screenshot_saved_toast(this.ui_locale(), file_name.as_deref(), outcome),
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    pub(super) fn save_native_screenshot(
        &mut self,
        path: PathBuf,
        copy_requested: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let format = self.settings().screenshot_format;
        let generation = self.playback().load_generation();
        let epoch = self.app.privacy_epoch();
        let flag = self.photo_transfer.screenshot.arm();
        let cancelled = flag.clone();
        let clipboard = if copy_requested && window.is_window_active() {
            Clipboard::snapshot().map(|board| {
                let clip_flag = self.photo_transfer.clipboard.arm();
                (board, clip_flag)
            })
        } else {
            None
        };
        let clip_cancelled = clipboard.as_ref().map(|(_, f)| f.clone());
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
            std::fs::create_dir_all(path.parent()?).ok()?;
            source.save_screenshot(&path, &bytes, &cancelled).ok()?;
            // Disk save is already durable; clipboard preparation must never fail the save.
            let clip_data = clip_cancelled
                .as_ref()
                .filter(|f| !f.load(Ordering::Acquire))
                .and_then(|_| ClipboardData::image(&rgba));
            Some(clip_data)
        });
        cx.spawn_in(window, async move |this, cx| {
            let saved = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.photo_transfer.screenshot.complete(&flag) {
                    if let Some((_, clip_flag)) = clipboard {
                        let _ = this.photo_transfer.clipboard.complete(&clip_flag);
                    }
                    return;
                }
                if epoch != this.app.privacy_epoch()
                    || generation != this.playback().load_generation()
                {
                    if let Some((_, clip_flag)) = clipboard {
                        let _ = this.photo_transfer.clipboard.complete(&clip_flag);
                    }
                    return;
                }
                let Some(clip_data) = saved else {
                    if let Some((_, clip_flag)) = clipboard {
                        let _ = this.photo_transfer.clipboard.complete(&clip_flag);
                    }
                    this.show_error_toast(
                        loc.pick(
                            "截图失败，请检查原图或保存目录",
                            "Screenshot failed. Check the original or destination.",
                        ),
                        cx,
                    );
                    return;
                };
                let allow_publish = window.is_window_active() && this.can_copy_photo();
                let outcome = resolve_native_screenshot_clipboard(
                    &mut this.photo_transfer,
                    copy_requested,
                    clipboard,
                    allow_publish,
                    clip_data,
                    |board, payload| board.publish(window, payload),
                );
                this.show_toast(screenshot_saved_toast(loc, None, outcome), cx);
            });
        })
        .detach();
    }

    pub(super) fn can_export_photos(&self) -> bool {
        let session = self.playback_view();
        let gallery_has_local = self.gallery_open()
            && !self.catalog().active_source().is_archive()
            && !self.app.filtered_local_photos().is_empty();
        !self.settings().privacy_mode
            && !self.media_load_pending()
            && !self.plugins().host_annotation_in_flight()
            && (gallery_has_local || session.current().is_some())
            && (session.current().is_none() || session.may_share_current_identity())
    }

    pub(super) fn export_filtered_photos(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        if self.photo_transfer.export_cancelling() {
            self.show_toast(loc.pick("正在取消复制…", "Cancelling copy…"), cx);
            return;
        }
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
        let (export_id, flag) = self.photo_transfer.begin_export();
        let cancelled = flag.clone();
        let selection = cx
            .background_executor()
            .spawn(async move { Selection::capture(paths, current, &cancelled) });
        self.show_toast(loc.pick("正在检查原图…", "Checking originals…"), cx);
        cx.spawn(async move |this, cx| {
            let selection = selection.await;
            let outcome = async {
                let Ok(selection) = selection else {
                    return ExportOutcome::Cancelled;
                };
                if flag.load(Ordering::Acquire) {
                    return ExportOutcome::Cancelled;
                }
                if selection.count() == 0 {
                    return ExportOutcome::Finished(CopyReport {
                        failed: total,
                        ..CopyReport::default()
                    });
                }
                let folder = match destination {
                    Target::Desktop => {
                        let Ok(receiver) = this.update(cx, |_, cx| {
                            cx.prompt_for_paths(PathPromptOptions {
                                files: false,
                                directories: true,
                                multiple: false,
                                prompt: Some(loc.pick("复制到此文件夹", "Copy Here").into()),
                            })
                        }) else {
                            return ExportOutcome::Cancelled;
                        };
                        match receiver.await {
                            Ok(Ok(Some(mut paths))) if paths.len() == 1 => match paths.pop() {
                                Some(folder) => folder,
                                None => return ExportOutcome::Cancelled,
                            },
                            Ok(Ok(None)) => return ExportOutcome::Cancelled,
                            _ => {
                                return ExportOutcome::Finished(CopyReport {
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
                    return ExportOutcome::Cancelled;
                }
                if this
                    .update(cx, |this, cx| {
                        this.show_toast(loc.pick("正在复制照片…", "Copying photos…"), cx)
                    })
                    .is_err()
                {
                    return ExportOutcome::Cancelled;
                }
                let cancelled = flag.clone();
                let report = cx
                    .background_executor()
                    .spawn(async move { selection.copy_into(&folder, &cancelled) })
                    .await;
                ExportOutcome::Finished(report)
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                if this.app.privacy_epoch() != epoch {
                    return;
                }
                let Some(was_cancelled) = this.photo_transfer.finish_export(export_id) else {
                    return;
                };
                match outcome {
                    ExportOutcome::Cancelled => {
                        this.show_toast(loc.pick("已取消复制", "Copy cancelled"), cx);
                    }
                    ExportOutcome::Finished(report) => {
                        let message = export_message(loc, &report, was_cancelled);
                        if report.failed == 0 {
                            this.show_toast(message, cx);
                        } else {
                            this.show_error_toast(message, cx);
                        }
                    }
                }
                this.notify_ui(cx);
            });
        })
        .detach();
    }
}

fn finish_screenshot_clipboard<T>(
    transfer: &mut PhotoTransfer,
    clip_flag: &Arc<AtomicBool>,
    allow_publish: bool,
    payload: Option<T>,
    publish: impl FnOnce(T) -> bool,
) -> ScreenshotClipboardOutcome {
    if transfer.clipboard.complete(clip_flag)
        && allow_publish
        && let Some(data) = payload
        && publish(data)
    {
        ScreenshotClipboardOutcome::Copied
    } else {
        ScreenshotClipboardOutcome::Skipped
    }
}

fn resolve_native_screenshot_clipboard<B, T>(
    transfer: &mut PhotoTransfer,
    copy_requested: bool,
    clipboard: Option<(B, Arc<AtomicBool>)>,
    allow_publish: bool,
    payload: Option<T>,
    publish: impl FnOnce(B, T) -> bool,
) -> ScreenshotClipboardOutcome {
    if !copy_requested {
        if let Some((_, clip_flag)) = clipboard {
            let _ = transfer.clipboard.complete(&clip_flag);
        }
        return ScreenshotClipboardOutcome::Disabled;
    }
    let Some((board, clip_flag)) = clipboard else {
        return ScreenshotClipboardOutcome::Skipped;
    };
    finish_screenshot_clipboard(transfer, &clip_flag, allow_publish, payload, |data| {
        publish(board, data)
    })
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
    fn desktop_background_cancels_pending_and_stale_completions_across_windows() {
        let mut desktop = DesktopWrites::default();
        let mut first = PhotoTransfer::default();
        let mut second = PhotoTransfer::default();

        let pending = desktop.begin(&mut first);
        first.cancel_current();
        assert!(pending.load(Ordering::Acquire));
        assert!(!first.desktop.complete(&pending));

        let private = desktop.begin(&mut first);
        first.clear();
        assert!(private.load(Ordering::Acquire));
        assert!(!first.desktop.complete(&private));

        let old = desktop.begin(&mut first);
        let other = desktop.begin(&mut second);
        assert!(old.load(Ordering::Acquire));
        assert!(!first.desktop.complete(&old));
        drop(first);
        assert!(!other.load(Ordering::Acquire));

        let newest = desktop.begin(&mut second);
        assert!(other.load(Ordering::Acquire));
        assert!(!second.desktop.complete(&other));
        assert!(second.desktop.complete(&newest));

        let closing = desktop.begin(&mut second);
        drop(second);
        assert!(closing.load(Ordering::Acquire));
    }

    #[test]
    fn photo_transfer_navigation_keeps_export_but_privacy_and_close_cancel_every_job() {
        let mut current = PhotoTransfer::default();
        let other = PhotoTransfer::default();
        let single = current.clipboard.arm();
        let shot = current.screenshot.arm();
        let (export_id, batch) = current.begin_export();
        drop(other);
        assert!(!single.load(Ordering::Acquire));

        // Window blur (`cancel_clipboard`) cancels clipboard only; screenshots survive.
        current.cancel_clipboard();
        assert!(single.load(Ordering::Acquire));
        assert!(!shot.load(Ordering::Acquire));
        assert!(current.exporting() && !current.export_cancelling());

        // Media navigation (`cancel_current`) cancels screenshot too while export continues.
        let single2 = current.clipboard.arm();
        current.cancel_current();
        assert!(single2.load(Ordering::Acquire) && shot.load(Ordering::Acquire));
        // A video screenshot may already be decoded when playback stops or changes.
        assert_eq!(
            finish_screenshot_clipboard(&mut current, &single2, true, Some(()), |()| {
                panic!("a late screenshot must not reach the clipboard")
            }),
            ScreenshotClipboardOutcome::Skipped
        );
        assert!(current.exporting() && !batch.load(Ordering::Acquire));

        // User cancel transitions Running -> Cancelling until completion reports partial counts.
        assert!(current.cancel_export());
        assert!(!current.cancel_export());
        assert!(current.exporting() && current.export_cancelling());
        assert!(batch.load(Ordering::Acquire));
        assert_eq!(current.finish_export(export_id), Some(true));
        assert!(!current.exporting() && !current.export_cancelling());

        // Privacy / clear drops export immediately so stale completion is ignored.
        let (cleared_id, cleared) = current.begin_export();
        current.clear();
        assert!(!current.exporting() && cleared.load(Ordering::Acquire));
        assert_eq!(current.finish_export(cleared_id), None);

        let (_, late) = current.begin_export();
        drop(current);
        assert!(late.load(Ordering::Acquire));
    }

    #[test]
    fn plugin_stream_release_cancels_screenshot_before_the_next_item_opens() {
        let mut transfer = PhotoTransfer::default();
        let shot = transfer.clipboard.arm();
        let changes = PluginDomainChanges {
            playback_changed: true,
            ..Default::default()
        };
        transfer.sync_plugin_playback(&changes, false);
        assert!(transfer.clipboard.is_active(&shot));

        transfer.sync_plugin_playback(&changes, true);
        assert!(shot.load(Ordering::Acquire));
        assert_eq!(
            finish_screenshot_clipboard(&mut transfer, &shot, true, Some(()), |()| {
                panic!("a released stream must not publish its screenshot")
            }),
            ScreenshotClipboardOutcome::Skipped
        );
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

    #[test]
    fn screenshot_toast_copy_preserves_saved_prefix_and_distinguishes_clipboard_outcomes() {
        for outcome in [
            ScreenshotClipboardOutcome::Copied,
            ScreenshotClipboardOutcome::Disabled,
            ScreenshotClipboardOutcome::PrivacyBlocked,
            ScreenshotClipboardOutcome::Skipped,
        ] {
            let en_photo = screenshot_saved_toast(UiLocale::En, None, outcome);
            assert!(
                en_photo.starts_with("Screenshot saved"),
                "unexpected EN native toast: {en_photo}"
            );
            let en_video = screenshot_saved_toast(UiLocale::En, Some("Iris-clip.png"), outcome);
            assert!(en_video.starts_with("Screenshot saved"));
            assert!(en_video.ends_with(" · Iris-clip.png"));
            let zh_video = screenshot_saved_toast(UiLocale::ZhHans, Some("Iris-clip.png"), outcome);
            assert!(zh_video.starts_with("截图已保存"));
            assert!(zh_video.ends_with(" · Iris-clip.png"));
        }
        assert_eq!(
            screenshot_saved_toast(UiLocale::En, None, ScreenshotClipboardOutcome::Copied),
            "Screenshot saved and copied to clipboard"
        );
        assert_eq!(
            screenshot_saved_toast(UiLocale::ZhHans, None, ScreenshotClipboardOutcome::Copied),
            "截图已保存并复制到剪贴板"
        );
        assert_eq!(
            screenshot_saved_toast(UiLocale::En, None, ScreenshotClipboardOutcome::Disabled),
            "Screenshot saved"
        );
        assert_eq!(
            screenshot_saved_toast(
                UiLocale::En,
                None,
                ScreenshotClipboardOutcome::PrivacyBlocked
            ),
            "Screenshot saved (clipboard paused in Privacy Mode)"
        );
        assert_eq!(
            screenshot_saved_toast(
                UiLocale::ZhHans,
                None,
                ScreenshotClipboardOutcome::PrivacyBlocked
            ),
            "截图已保存（无痕模式未写入剪贴板）"
        );
        assert_eq!(
            screenshot_saved_toast(UiLocale::En, None, ScreenshotClipboardOutcome::Skipped),
            "Screenshot saved (clipboard skipped)"
        );
    }

    #[test]
    fn video_screenshot_clipboard_pipeline_honors_setting_guards_superseding_and_fallbacks() {
        use image::{Rgba, RgbaImage};
        use iris_core::settings::ScreenshotFormat;

        let dir =
            std::env::temp_dir().join(format!("iris-ui-video-shot-pipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let source = RgbaImage::from_pixel(4, 2, Rgba([12, 34, 56, 255]));
        let saved_png = dir.join("Iris-clip-1.png");
        std::fs::write(
            &saved_png,
            photo_transfer::encode(&source, ScreenshotFormat::Png).unwrap(),
        )
        .unwrap();

        let mut transfer = PhotoTransfer::default();

        // 1. Enabled path: saved file decodes, builds ClipboardData, and publishes cleanly.
        let clip_flag = transfer.clipboard.arm();
        let rgba = photo_transfer::decode_saved_screenshot(&saved_png, &clip_flag).unwrap();
        let data = ClipboardData::image(&rgba);
        let mut published = 0usize;
        let outcome = finish_screenshot_clipboard(&mut transfer, &clip_flag, true, data, |_| {
            published += 1;
            true
        });
        assert_eq!(outcome, ScreenshotClipboardOutcome::Copied);
        assert_eq!(published, 1);

        // 2. Publish failure (e.g. clipboard revision changed) falls back to Skipped while keeping file.
        let clip_flag_fail = transfer.clipboard.arm();
        let rgba_fail =
            photo_transfer::decode_saved_screenshot(&saved_png, &clip_flag_fail).unwrap();
        let outcome_fail = finish_screenshot_clipboard(
            &mut transfer,
            &clip_flag_fail,
            true,
            ClipboardData::image(&rgba_fail),
            |_| false,
        );
        assert_eq!(outcome_fail, ScreenshotClipboardOutcome::Skipped);
        assert!(saved_png.is_file());

        // 3. Missing/corrupt file fallback produces None payload -> Skipped without invoking publisher.
        let missing = dir.join("missing.png");
        let clip_flag_missing = transfer.clipboard.arm();
        let payload_missing = photo_transfer::decode_saved_screenshot(&missing, &clip_flag_missing)
            .and_then(|img| ClipboardData::image(&img));
        assert!(payload_missing.is_none());
        let mut publish_called = false;
        let outcome_missing = finish_screenshot_clipboard(
            &mut transfer,
            &clip_flag_missing,
            true,
            payload_missing,
            |_| {
                publish_called = true;
                true
            },
        );
        assert_eq!(outcome_missing, ScreenshotClipboardOutcome::Skipped);
        assert!(!publish_called);

        // 4. Window blur cancels clipboard publication without affecting disk save.
        let clip_flag_blur = transfer.clipboard.arm();
        transfer.cancel_clipboard();
        assert!(clip_flag_blur.load(Ordering::Acquire));
        assert!(photo_transfer::decode_saved_screenshot(&saved_png, &clip_flag_blur).is_none());
        let outcome_blur =
            finish_screenshot_clipboard(&mut transfer, &clip_flag_blur, true, Some(()), |()| true);
        assert_eq!(outcome_blur, ScreenshotClipboardOutcome::Skipped);

        // 5. Rapid double screenshot supersedes #1 so only #2 publishes to clipboard.
        let flag_1 = transfer.clipboard.arm();
        let flag_2 = transfer.clipboard.arm();
        assert!(flag_1.load(Ordering::Acquire));
        assert!(!flag_2.load(Ordering::Acquire));
        let mut published_ids = Vec::new();
        assert_eq!(
            finish_screenshot_clipboard(&mut transfer, &flag_1, true, Some(1u8), |id| {
                published_ids.push(id);
                true
            }),
            ScreenshotClipboardOutcome::Skipped
        );
        assert_eq!(
            finish_screenshot_clipboard(&mut transfer, &flag_2, true, Some(2u8), |id| {
                published_ids.push(id);
                true
            }),
            ScreenshotClipboardOutcome::Copied
        );
        assert_eq!(published_ids, vec![2]);

        // 6. Privacy clear drops pending video screenshot entries cleanly.
        transfer.register_video_screenshot(42, 7, None);
        assert!(transfer.take_video_screenshot(42).is_some());
        transfer.register_video_screenshot(43, 7, None);
        transfer.clear();
        assert!(transfer.take_video_screenshot(43).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_photo_screenshot_publishes_clipboard_when_enabled_and_preserves_file_on_fallback() {
        use image::{Rgba, RgbaImage};
        use iris_core::settings::ScreenshotFormat;

        let dir =
            std::env::temp_dir().join(format!("iris-ui-native-shot-pipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let src_path = dir.join("photo.png");
        let src_img = RgbaImage::from_pixel(3, 2, Rgba([200, 100, 50, 255]));
        std::fs::write(
            &src_path,
            photo_transfer::encode(&src_img, ScreenshotFormat::Png).unwrap(),
        )
        .unwrap();

        let source = LocalPhoto::capture(src_path, None).unwrap();
        let cancelled = AtomicBool::new(false);
        let rgba =
            photo_transfer::pixels(&source, None, OrientationTransform::IDENTITY, &cancelled)
                .unwrap();
        let encoded = photo_transfer::encode(&rgba, ScreenshotFormat::Png).unwrap();

        let mut transfer = PhotoTransfer::default();

        // 1. Enabled: saves screenshot file AND publishes ClipboardData::image(&rgba).
        let out_enabled = dir.join("shot-enabled.png");
        source
            .save_screenshot(&out_enabled, &encoded, &cancelled)
            .unwrap();
        let clip_flag = transfer.clipboard.arm();
        let mut published = 0usize;
        let outcome = resolve_native_screenshot_clipboard(
            &mut transfer,
            true,
            Some(("board", clip_flag)),
            true,
            ClipboardData::image(&rgba),
            |_, _| {
                published += 1;
                true
            },
        );
        assert!(out_enabled.is_file());
        assert_eq!(outcome, ScreenshotClipboardOutcome::Copied);
        assert_eq!(published, 1);

        // 2. Disabled: saves screenshot file and never touches clipboard publisher.
        let out_disabled = dir.join("shot-disabled.png");
        source
            .save_screenshot(&out_disabled, &encoded, &cancelled)
            .unwrap();
        let mut disabled_published = false;
        let outcome_disabled = resolve_native_screenshot_clipboard(
            &mut transfer,
            false,
            None::<(&str, Arc<AtomicBool>)>,
            true,
            None::<ClipboardData>,
            |_, _| {
                disabled_published = true;
                true
            },
        );
        assert!(out_disabled.is_file());
        assert_eq!(outcome_disabled, ScreenshotClipboardOutcome::Disabled);
        assert!(!disabled_published);

        // 3. Clipboard publish failure preserves the saved screenshot file on disk.
        let out_fallback = dir.join("shot-fallback.png");
        source
            .save_screenshot(&out_fallback, &encoded, &cancelled)
            .unwrap();
        let clip_flag_fail = transfer.clipboard.arm();
        let outcome_fallback = resolve_native_screenshot_clipboard(
            &mut transfer,
            true,
            Some(("board", clip_flag_fail)),
            true,
            ClipboardData::image(&rgba),
            |_, _| false,
        );
        assert!(out_fallback.is_file());
        assert_eq!(std::fs::read(&out_fallback).unwrap(), encoded);
        assert_eq!(outcome_fallback, ScreenshotClipboardOutcome::Skipped);

        // 4. Inactive window or missing clipboard snapshot skips clipboard without losing saved file.
        let out_inactive = dir.join("shot-inactive.png");
        source
            .save_screenshot(&out_inactive, &encoded, &cancelled)
            .unwrap();
        let outcome_inactive = resolve_native_screenshot_clipboard(
            &mut transfer,
            true,
            None::<(&str, Arc<AtomicBool>)>,
            false,
            None::<ClipboardData>,
            |_, _| panic!("publisher must not run without clipboard snapshot"),
        );
        assert!(out_inactive.is_file());
        assert_eq!(outcome_inactive, ScreenshotClipboardOutcome::Skipped);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn photo_trash_slot_cancels_on_navigation_privacy_and_drop_and_formats_localized_toasts() {
        let mut transfer = PhotoTransfer::default();
        assert!(!transfer.trashing());

        let first = transfer.trash.arm();
        assert!(transfer.trashing());
        assert!(transfer.trash.is_active(&first));
        transfer.cancel_current();
        assert!(!transfer.trashing());
        assert!(first.load(Ordering::Acquire));
        assert!(!transfer.trash.is_active(&first));
        assert!(!transfer.trash.complete(&first));

        let second = transfer.trash.arm();
        assert!(transfer.trash.complete(&second));
        assert!(!transfer.trashing());
        assert!(!transfer.trash.complete(&second));

        let third = transfer.trash.arm();
        transfer.clear();
        assert!(third.load(Ordering::Acquire));
        assert!(!transfer.trashing());

        let fourth = transfer.trash.arm();
        drop(transfer);
        assert!(fourth.load(Ordering::Acquire));

        // Path guard rejects relative paths, network/UNC shares, and non-photo media.
        assert!(!is_local_trashable_photo_path(Path::new("relative.jpg")));
        assert!(!is_local_trashable_photo_path(Path::new(
            r"\\server\share\photo.jpg"
        )));
        #[cfg(windows)]
        {
            assert!(is_local_trashable_photo_path(Path::new(
                r"C:\Photos\shot.jpg"
            )));
            assert!(!is_local_trashable_photo_path(Path::new(
                r"C:\Videos\clip.mp4"
            )));
            assert!(!is_local_trashable_photo_path(Path::new(
                r"C:\Music\track.flac"
            )));
        }
        #[cfg(not(windows))]
        {
            assert!(is_local_trashable_photo_path(Path::new("/Photos/shot.jpg")));
            assert!(!is_local_trashable_photo_path(Path::new(
                "/Videos/clip.mp4"
            )));
            assert!(!is_local_trashable_photo_path(Path::new(
                "/Music/track.flac"
            )));
        }

        // Localized toast copy covers Windows/macOS and ZhHans/En cleanly.
        assert_eq!(
            trash_succeeded_toast(UiLocale::ZhHans, false),
            "已移至回收站"
        );
        assert_eq!(
            trash_succeeded_toast(UiLocale::ZhHans, true),
            "已移至废纸篓"
        );
        assert_eq!(trash_succeeded_toast(UiLocale::En, false), "Moved to Trash");
        assert_eq!(trash_succeeded_toast(UiLocale::En, true), "Moved to Trash");
        for is_macos in [false, true] {
            for loc in [UiLocale::ZhHans, UiLocale::En] {
                assert!(!trash_privacy_toast(loc, is_macos).is_empty());
                for err in [
                    TrashError::NotLocal,
                    TrashError::UnsupportedVolume,
                    TrashError::InUse,
                    TrashError::PermissionDenied,
                    TrashError::Changed,
                    TrashError::Failed,
                    TrashError::Cancelled,
                ] {
                    assert!(!trash_failed_toast(loc, err, is_macos).is_empty());
                }
            }
        }
    }
}
