//! Play-queue file prompts used by the 播放列表 page: append files, import and
//! export `.m3u8` playlists.

use gpui::{Context, PathPromptOptions, Window};
use iris_app::{
    UiLocale, ensure_m3u8_extension, export_queue_to_m3u8_file, load_playlist_from_path,
    resolve_queue_paths,
};
use iris_core::playlist::{PlaylistError, count_exportable_m3u8, is_playlist_path};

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
            let items = cx
                .background_executor()
                .spawn(async move { resolve_queue_paths(paths) })
                .await;
            if items.is_empty() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if this.app.privacy_epoch() != epoch {
                    return;
                }
                let loc = this.ui_locale();
                let idle = this.playback_view().current_media_uri().is_none()
                    && !this.media_load_pending();
                let (added, auto_open) = this.app.extend_queue_with_idle_check(items, idle);
                this.broadcast_queue_changed_now(None, cx);
                if let Some(q) = auto_open {
                    this.open_media_uri(&q.uri, Some(q.title), cx);
                }
                this.notify_ui(cx);
                let msg = match loc {
                    UiLocale::ZhHans => format!("已追加 {added} 个项目到播放队列"),
                    UiLocale::En => format!("Appended {added} item(s) to queue"),
                };
                this.show_queue_update(msg, cx);
            });
        })
        .detach();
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
                if this.app.privacy_epoch() != epoch {
                    return;
                }
                let loc = this.ui_locale();
                match parsed {
                    Ok((items, skipped)) if items.is_empty() => {
                        let msg = if skipped > 0 {
                            match loc {
                                UiLocale::ZhHans => {
                                    format!("播放列表中无有效媒体（已跳过 {skipped} 项）")
                                }
                                UiLocale::En => {
                                    format!("No valid media in playlist ({skipped} skipped)")
                                }
                            }
                        } else {
                            loc.pick("播放列表为空", "Playlist is empty").to_owned()
                        };
                        this.show_toast(msg, cx);
                    }
                    Ok((items, skipped)) => {
                        let idle = this.playback_view().current_media_uri().is_none()
                            && !this.media_load_pending();
                        let out = this.app.import_playlist_items(items, skipped, idle);
                        this.broadcast_queue_changed_now(None, cx);
                        if let Some(q) = out.auto_open {
                            this.open_media_uri(&q.uri, Some(q.title), cx);
                        }
                        this.notify_ui(cx);
                        let msg = if out.skipped > 0 {
                            match loc {
                                UiLocale::ZhHans => {
                                    format!(
                                        "已导入 {} 个项目（跳过 {} 项）",
                                        out.added, out.skipped
                                    )
                                }
                                UiLocale::En => format!(
                                    "Imported {} item(s) ({} skipped)",
                                    out.added, out.skipped
                                ),
                            }
                        } else {
                            match loc {
                                UiLocale::ZhHans => {
                                    format!("已导入 {} 个项目到播放队列", out.added)
                                }
                                UiLocale::En => {
                                    format!("Imported {} item(s) to queue", out.added)
                                }
                            }
                        };
                        this.show_queue_update(msg, cx);
                    }
                    Err(err) => {
                        this.show_error_toast(playlist_error_label(loc, &err), cx);
                    }
                }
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
        let items = self.app.queue_items_snapshot();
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
        if count_exportable_m3u8(&items).0 == 0 {
            self.show_toast(
                loc.pick(
                    "当前队列无可导出的本地或直链项目",
                    "No exportable local or direct URL items in queue",
                ),
                cx,
            );
            return;
        }
        let dir = self.app.default_playlist_export_dir();
        let rx = cx.prompt_for_new_path(&dir, Some("playlist.m3u8"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(raw_path))) = rx.await else {
                return;
            };
            let dest = ensure_m3u8_extension(raw_path);
            let result = cx
                .background_executor()
                .spawn(async move { export_queue_to_m3u8_file(&items, &dest) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let loc = this.ui_locale();
                match result {
                    Ok(out) if out.exported == 0 => {
                        this.show_toast(
                            loc.pick(
                                "当前队列无可导出的本地或直链项目",
                                "No exportable local or direct URL items in queue",
                            ),
                            cx,
                        );
                    }
                    Ok(out) => {
                        let msg = if out.skipped > 0 {
                            match loc {
                                UiLocale::ZhHans => format!(
                                    "已导出 {} 个项目为 .m3u8（跳过 {} 个插件项）",
                                    out.exported, out.skipped
                                ),
                                UiLocale::En => format!(
                                    "Exported {} item(s) to .m3u8 ({} plugin item(s) skipped)",
                                    out.exported, out.skipped
                                ),
                            }
                        } else {
                            match loc {
                                UiLocale::ZhHans => {
                                    format!("已导出 {} 个项目为 .m3u8", out.exported)
                                }
                                UiLocale::En => {
                                    format!("Exported {} item(s) to .m3u8", out.exported)
                                }
                            }
                        };
                        this.show_toast(msg, cx);
                    }
                    Err(err) => {
                        log::warn!("exporting playlist failed: {err}");
                        this.show_error_toast(
                            loc.pick("导出播放列表失败", "Failed to export playlist"),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }
}
