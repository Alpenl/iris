//! Play-queue file prompts used by the 播放列表 page: append files, import and
//! export `.m3u8` playlists.

use super::super::views::model_listener;
use crate::platform::prompt_for_save_path;
use crate::theme::ThemeTokens;
use gpui::{
    AppContext, Context, InteractiveElement, ParentElement, PathPromptOptions,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use iris_app::sidebar_pages::PlaylistRowKey;

#[derive(Clone)]
enum DragOrigin {
    Catalog(MediaUri),
    Queue(PlaylistRowKey),
}

#[derive(Clone)]
struct QueueDrag {
    item: QueueItem,
    origin: DragOrigin,
    window: u64,
    epoch: u64,
}

impl gpui::Render for QueueDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let t = ThemeTokens::of(cx);
        div()
            .bg(t.window_bg)
            .text_color(t.text)
            .text_size(t.text_sm)
            .p(px(6.))
            .max_w(px(240.))
            .overflow_hidden()
            .child(self.item.title.clone())
    }
}

pub(in crate::ui::sidebar) fn draggable(
    row: gpui::Stateful<gpui::Div>,
    item: QueueItem,
    row_uri: &MediaUri,
    m: &WindowShell,
) -> gpui::Stateful<gpui::Div> {
    drag_row(row, item, DragOrigin::Catalog(row_uri.clone()), m)
}

fn drag_row(
    row: gpui::Stateful<gpui::Div>,
    item: QueueItem,
    origin: DragOrigin,
    m: &WindowShell,
) -> gpui::Stateful<gpui::Div> {
    let drag = QueueDrag {
        item,
        origin,
        window: m.window_id,
        epoch: m.app.privacy_epoch(),
    };
    row.on_drag(drag, |data, _, _, cx| cx.new(|_| data.clone()))
}

pub(super) fn queue_row(
    row: gpui::Stateful<gpui::Div>,
    model: &gpui::Entity<WindowShell>,
    m: &WindowShell,
    item: &QueueItem,
    key: &PlaylistRowKey,
    next: Option<PlaylistRowKey>,
    t: ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    // Both halves resolve to a boundary in visible (possibly shuffled) order.
    // Absolute hitboxes keep the list height fixed while showing the insertion line.
    let half = || div().absolute().left_0().right_0().h(gpui::relative(0.5));
    drag_row(row, item.clone(), DragOrigin::Queue(key.clone()), m)
        .relative()
        .child(drop_target(
            half().top_0().id("before"),
            model,
            Some(key.clone()),
            false,
            t,
        ))
        .child(drop_target(
            half().bottom_0().id("after"),
            model,
            next,
            true,
            t,
        ))
}

pub(in crate::ui) fn drop_zone(
    row: gpui::Stateful<gpui::Div>,
    model: &gpui::Entity<WindowShell>,
    t: ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    drop_target(row, model, None, true, t)
}

fn drop_target(
    row: gpui::Stateful<gpui::Div>,
    model: &gpui::Entity<WindowShell>,
    before: Option<PlaylistRowKey>,
    after: bool,
    t: ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    let line = move |style: gpui::StyleRefinement| {
        if after {
            style.border_b_2()
        } else {
            style.border_t_2()
        }
        .border_color(t.accent)
    };
    let anchor = before.clone();

    row.drag_over::<gpui::ExternalPaths>(move |s, _, _, _| line(s))
        .drag_over::<QueueDrag>(move |s, _, _, _| line(s))
        .on_drop(model_listener(
            model,
            move |this, ev: &gpui::ExternalPaths, _, cx| {
                cx.stop_propagation();
                this.queue_dropped_paths(ev, anchor.clone(), cx);
            },
        ))
        .on_drop(model_listener(
            model,
            move |this, drag: &QueueDrag, window, cx| {
                cx.stop_propagation();
                if !this.has_active_modal()
                    && this.window_id == drag.window
                    && this.app.privacy_epoch() == drag.epoch
                {
                    match &drag.origin {
                        DragOrigin::Catalog(row) => this.add_queue_items(
                            QueueInput::Catalog(&drag.item, row),
                            before.as_ref(),
                            cx,
                        ),
                        DragOrigin::Queue(key) => {
                            if this.app.move_queue_before(key, before.as_ref()) {
                                this.clamp_playlist_focus();
                                this.broadcast_queue_changed_now(Some(window), cx);
                                this.notify_ui(cx);
                            }
                        }
                    }
                }
            },
        ))
}

use iris_app::{
    PlaylistExportOutcome, UiLocale, export_queue_to_m3u8_file, load_playlist_from_path,
    resolve_queue_paths,
};
use iris_core::catalog::QueueItem;
use iris_core::media_uri::MediaUri;

enum QueueInput<'a> {
    Catalog(&'a QueueItem, &'a MediaUri),
    Paths(Vec<QueueItem>),
}

use iris_core::playlist::{PlaylistError, is_playlist_path};

use iris_core::store::QueueStoreError;

use super::super::WindowShell;

fn playlist_error_label(loc: UiLocale, err: &PlaylistError) -> &'static str {
    match err {
        PlaylistError::HlsManifestNotSupported => loc.pick(
            "该文件是 HLS 流媒体索引，请使用「打开网络流」播放",
            "This file is an HLS manifest; use Open Network Stream to play it",
        ),
        PlaylistError::TooLarge { .. } => loc.pick(
            "播放列表文件超过 8 MiB 上限",
            "Playlist file exceeds the 8 MiB limit",
        ),
        PlaylistError::TooManyEntries { .. } => loc.pick(
            "播放列表条目超过 10000 项上限",
            "Playlist exceeds the 10,000-item limit",
        ),
        PlaylistError::InvalidUtf8 => loc.pick(
            "播放列表不是有效的 UTF-8 文本",
            "Playlist is not valid UTF-8 text",
        ),
        PlaylistError::ForbiddenControlOrBidi => loc.pick(
            "播放列表包含非法控制字符或双向控制符",
            "Playlist contains disallowed control or bidi characters",
        ),
        PlaylistError::UnsupportedFormat => {
            loc.pick("不支持的播放列表格式", "Unsupported playlist format")
        }
        PlaylistError::DestinationExists => loc.pick(
            "同名播放列表已存在。如需替换，请在保存时选中该文件。",
            "Playlist already exists. To replace it, select that file in the save dialog.",
        ),
        PlaylistError::Io(_) => loc.pick("读取播放列表文件失败", "Failed to read playlist file"),
    }
}

impl WindowShell {
    pub(in crate::ui) fn queue_save_warning(&self) -> Option<&'static str> {
        let loc = self.ui_locale();
        Some(match self.catalog().queue_save_error()? {
            QueueStoreError::QuotaExceeded | QueueStoreError::TooLarge => loc.pick(
                "队列超限，改动尚未保存。请减少条目或缩短路径。",
                "Queue not saved. Remove some items or shorten long paths.",
            ),
            QueueStoreError::WriteBlocked | QueueStoreError::InvalidSchema => loc.pick(
                "无法读取队列，已保留原文件并暂停保存。",
                "Cannot read queue.json. Original preserved, saving paused.",
            ),
            QueueStoreError::Io => loc.pick(
                "队列尚未保存，请检查可用空间和写入权限。",
                "Queue not saved. Check free space and write permissions.",
            ),
        })
    }

    pub(in crate::ui) fn show_queue_update(
        &mut self,
        message: impl Into<gpui::SharedString>,
        cx: &mut Context<Self>,
    ) {
        if let Some(warning) = self.queue_save_warning() {
            self.show_error_toast(warning, cx);
        } else {
            self.show_toast(message, cx);
        }
    }

    pub(super) fn prompt_append_queue(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        let epoch = self.app.privacy_epoch();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(loc.pick("追加到播放队列", "Append to Play Queue").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.app.privacy_epoch() == epoch {
                    this.queue_paths(paths, None, cx);
                }
            });
        })
        .detach();
    }

    pub(in crate::ui) fn queue_dropped_paths(
        &mut self,
        paths: &gpui::ExternalPaths,
        before: Option<PlaylistRowKey>,
        cx: &mut Context<Self>,
    ) {
        if !self.has_active_modal() {
            self.queue_paths(paths.paths().to_vec(), before, cx);
        }
    }

    fn queue_paths(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        before: Option<PlaylistRowKey>,
        cx: &mut Context<Self>,
    ) {
        let epoch = self.app.privacy_epoch();
        cx.spawn(async move |this, cx| {
            let items = cx
                .background_executor()
                .spawn(async move { resolve_queue_paths(paths) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.app.privacy_epoch() == epoch {
                    this.add_queue_items(QueueInput::Paths(items), before.as_ref(), cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn append_catalog_item_to_queue(
        &mut self,
        item: &iris_core::catalog::CatalogItem,
        cx: &mut Context<Self>,
    ) {
        let Some(q) = QueueItem::from_catalog_item(item) else {
            return;
        };
        self.add_queue_items(QueueInput::Catalog(&q, item.row_uri()), None, cx);
    }

    fn add_queue_items(
        &mut self,
        input: QueueInput<'_>,
        before: Option<&PlaylistRowKey>,
        cx: &mut Context<Self>,
    ) {
        let idle = self.playback_view().current_media_uri().is_none() && !self.media_load_pending();
        if before.is_some_and(|key| !self.app.playlist_view().matches_row(key)) {
            return;
        }
        let anchor = before.map(PlaylistRowKey::uri);
        let queue = self.catalog().queue();
        let queued = match &input {
            QueueInput::Catalog(item, _) => queue.position_of(&item.uri).is_some(),
            QueueInput::Paths(items) => {
                !items.is_empty() && items.iter().all(|i| queue.position_of(&i.uri).is_some())
            }
        };
        let (added, auto_open) = match input {
            QueueInput::Catalog(item, row) => {
                self.app
                    .insert_catalog_queue_item(item.clone(), row, anchor, idle)
            }
            QueueInput::Paths(items) => self.app.insert_queue_items(items, anchor, idle),
        };
        if added > 0 {
            self.broadcast_queue_changed_now(None, cx);
        }
        if let Some(q) = auto_open {
            self.open_media_uri(&q.uri, Some(q.title), cx);
        }
        self.notify_ui(cx);
        let msg = match (self.ui_locale(), added) {
            (loc, 0) if queued => loc.pick("已在播放队列中", "Already in queue").to_owned(),
            (loc, 0) => loc
                .pick("没有可加入队列的媒体", "No playable media to queue")
                .to_owned(),
            (UiLocale::ZhHans, _) => format!("已加入 {added} 个项目到播放队列"),
            (UiLocale::En, _) => format!("Added {added} item(s) to queue"),
        };
        self.show_queue_update(msg, cx);
    }

    fn apply_imported_playlist(
        &mut self,
        epoch: u64,
        parsed: Result<(Vec<QueueItem>, usize), PlaylistError>,
        cx: &mut Context<Self>,
    ) {
        if self.app.privacy_epoch() != epoch {
            return;
        }
        let loc = self.ui_locale();
        let (items, skipped) = match parsed {
            Ok(pair) => pair,
            Err(err) => {
                self.show_error_toast(playlist_error_label(loc, &err), cx);
                return;
            }
        };
        if items.is_empty() {
            let msg = if skipped > 0 {
                match loc {
                    UiLocale::ZhHans => {
                        format!("播放列表中无有效媒体（已跳过 {skipped} 项）")
                    }
                    UiLocale::En => format!("No valid media in playlist ({skipped} skipped)"),
                }
            } else {
                loc.pick("播放列表为空", "Playlist is empty").to_owned()
            };
            self.show_toast(msg, cx);
            return;
        }
        let idle = self.playback_view().current_media_uri().is_none() && !self.media_load_pending();
        let out = self.app.import_playlist_items(items, skipped, idle);
        self.broadcast_queue_changed_now(None, cx);
        if let Some(q) = out.auto_open {
            self.open_media_uri(&q.uri, Some(q.title), cx);
        }
        self.notify_ui(cx);
        let msg = if out.skipped > 0 {
            match loc {
                UiLocale::ZhHans => {
                    format!("已导入 {} 个项目（跳过 {} 项）", out.added, out.skipped)
                }
                UiLocale::En => {
                    format!("Imported {} item(s) ({} skipped)", out.added, out.skipped)
                }
            }
        } else {
            match loc {
                UiLocale::ZhHans => format!("已导入 {} 个项目到播放队列", out.added),
                UiLocale::En => format!("Imported {} item(s) to queue", out.added),
            }
        };
        self.show_queue_update(msg, cx);
    }

    fn report_exported_playlist(
        &mut self,
        result: Result<PlaylistExportOutcome, PlaylistError>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let out = match result {
            Ok(out) => out,
            Err(err) => {
                log::warn!("exporting playlist failed: {err}");
                let message = match &err {
                    PlaylistError::Io(_) => {
                        loc.pick("导出播放列表失败", "Failed to export playlist")
                    }
                    _ => playlist_error_label(loc, &err),
                };
                self.show_error_toast(message, cx);
                return;
            }
        };
        if out.exported == 0 {
            self.show_toast(
                loc.pick(
                    "当前队列无可导出的本地或直链项目",
                    "No exportable local or direct URL items in queue",
                ),
                cx,
            );
            return;
        }
        let msg = if out.skipped > 0 {
            match loc {
                UiLocale::ZhHans => format!(
                    "已导出 {} 个项目为 .m3u8（跳过 {} 项）",
                    out.exported, out.skipped
                ),
                UiLocale::En => format!(
                    "Exported {} item(s) to .m3u8 ({} item(s) skipped)",
                    out.exported, out.skipped
                ),
            }
        } else {
            match loc {
                UiLocale::ZhHans => format!("已导出 {} 个项目为 .m3u8", out.exported),
                UiLocale::En => format!("Exported {} item(s) to .m3u8", out.exported),
            }
        };
        self.show_toast(msg, cx);
    }

    pub(in crate::ui) fn prompt_import_playlist(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let epoch = self.app.privacy_epoch();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                loc.pick(
                    "导入播放列表 (.m3u / .m3u8)",
                    "Import Playlist (.m3u / .m3u8)",
                )
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            if !is_playlist_path(&path) {
                let _ = this.update(cx, |this, cx| {
                    let loc = this.ui_locale();
                    this.show_error_toast(
                        loc.pick(
                            "请选择 .m3u 或 .m3u8 本地播放列表文件",
                            "Select a local .m3u or .m3u8 playlist file",
                        ),
                        cx,
                    );
                });
                return;
            }
            let parsed = cx
                .background_executor()
                .spawn(async move { load_playlist_from_path(&path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.apply_imported_playlist(epoch, parsed, cx);
            });
        })
        .detach();
    }

    pub(in crate::ui) fn prompt_export_playlist(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let items = self.catalog().queue_items_snapshot();
        if items.is_empty() {
            self.show_toast(
                loc.pick(
                    "播放队列为空，无可导出的项目",
                    "Play queue is empty; nothing to export",
                ),
                cx,
            );
            return;
        }
        if !items.iter().any(|item| {
            matches!(&item.uri, MediaUri::Local(_) | MediaUri::HttpUrl(_))
                && item.uri.may_share_identity()
        }) {
            self.show_toast(
                loc.pick(
                    "当前队列无可导出的本地或直链项目",
                    "No exportable local or direct URL items in queue",
                ),
                cx,
            );
            return;
        }
        let epoch = self.app.privacy_epoch();
        let dir = self.app.default_playlist_export_dir();
        let rx = prompt_for_save_path(cx, &dir, "playlist.m3u8");
        cx.spawn(async move |this, cx| {
            let raw_path = match super::super::await_save_dialog(&dir, rx, || {
                Some(cx.update(|cx| {
                    prompt_for_save_path(cx, std::path::Path::new(""), "playlist.m3u8")
                }))
            })
            .await
            {
                Ok(Some(raw_path)) => raw_path,
                Ok(None) => return,
                Err(_) => {
                    let _ = this.update(cx, |this, cx| {
                        let loc = this.ui_locale();
                        this.show_error_toast(
                            loc.pick("无法打开保存文件对话框", "Could not open save file dialog"),
                            cx,
                        );
                    });
                    return;
                }
            };
            if this.update(cx, |this, _| this.app.privacy_epoch()).ok() != Some(epoch) {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move { export_queue_to_m3u8_file(&items, &raw_path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.report_exported_playlist(result, cx);
            });
        })
        .detach();
    }
}
