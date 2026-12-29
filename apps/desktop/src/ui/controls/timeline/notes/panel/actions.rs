//! A picker is not a grant to copy a different row. While the picker or
//! profile queue is active only dismissal remains available.
use super::{Button, Context, Desktop, Format, Window};
use crate::progress::markers::RenderError;
use gpui::ClipboardItem;
use iris_base::{fs_util::new_file::PendingFile, rt::CancelToken};
use iris_data::db::DbError;
use std::path::Path;

enum Delivery {
    Jump(iris_app::Action),
    Copy(String),
    Save,
}

impl Desktop {
    pub(super) fn submit_marker_action(
        &mut self,
        action: Button,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let notes = &self.timeline.notes;
        let (Some(panel), Some(items), Some(row), Some(target)) = (
            notes.panel.as_ref(),
            notes.items.as_ref(),
            notes.row.as_ref(),
            self.current_progress(),
        ) else {
            return;
        };
        let selected = panel.selected.as_deref();
        let format = panel.format;
        let token = panel.token.clone();
        let delivery = if action == Button::Jump {
            let Some(seek) = selected.and_then(|id| items.seek(target.media, id)) else {
                return;
            };
            Delivery::Jump(seek)
        } else {
            let scope = if panel.all {
                if self.marker_chapters() != panel.chapters {
                    self.markers_changed(window, cx);
                    return;
                }
                None
            } else {
                let Some(id) = selected else { return };
                Some(id)
            };
            match row.render(format, &self.player, scope, &panel.chapters) {
                Ok(text) => Delivery::Copy(text),
                Err(RenderError::Unavailable) => {
                    self.markers_changed(window, cx);
                    return;
                }
                Err(RenderError::TitleContinuation) => {
                    let message = self.appearance.label(
                        "部分标题以反斜线结尾，FFmpeg 可能多读一个换行。未复制或保存。请将范围切到“选中标记”逐枚原样导出，或用 Markdown 导出全部。",
                        "FFmpeg may add a line break after a trailing backslash. Nothing copied or saved. Set Scope to Selected for exact titles one at a time, or choose Markdown for all.",
                    );
                    self.marker_status(message, window, cx);
                    return;
                }
            }
        };

        let Some(panel) = self.timeline.notes.panel.as_mut() else {
            return;
        };
        panel.busy = true;
        panel.status = self
            .appearance
            .label("正在核对时间标记…", "Checking markers…");
        window.focus(&panel.document, cx);
        panel.rebind(window, cx);
        match (action, delivery) {
            (Button::Save, Delivery::Copy(text)) => {
                panel.status = self
                    .appearance
                    .label("请选择一个新文件。", "Choose a new file.");
                self.pick_marker_file(format, text, token, window, cx);
            }
            (_, delivery) => self.finish_marker_action(delivery, None, window, cx),
        }
    }

    fn pick_marker_file(
        &self,
        format: Format,
        text: String,
        token: CancelToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picked = cx.prompt_for_new_path(Path::new(""), Some(format.file_name()));
        cx.spawn_in(window, async move |view, cx| {
            let result = match picked.await {
                Ok(Ok(Some(path))) if !token.is_cancelled() => {
                    let grant = token.clone();
                    cx.background_executor()
                        .spawn(async move { format.stage(&path, &text, &grant) })
                        .await
                        .map(Some)
                        .map_err(|_| ())
                }
                Ok(Ok(None)) => Ok(None),
                _ => Err(()),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.marker_panel_owns(&token) {
                    return;
                }
                let a = view.appearance;
                let status = match result {
                    Ok(Some(output)) => {
                        view.finish_marker_action(Delivery::Save, Some(output), window, cx);
                        return;
                    }
                    Ok(None) => a.label("已取消导出。", "Export cancelled."),
                    Err(()) => a.label(
                        "请选择新建的本地文件，保留建议的扩展名。",
                        "Choose a new local file with the suggested extension.",
                    ),
                };
                view.marker_status(status, window, cx);
            });
        })
        .detach();
    }

    fn marker_status(&mut self, status: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.timeline.notes.panel {
            panel.busy = false;
            panel.status = status;
            panel.rebind(window, cx);
        }
    }

    fn finish_marker_action(
        &mut self,
        delivery: Delivery,
        output: Option<PendingFile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let notes = &self.timeline.notes;
        let Some(panel) = notes.panel.as_ref() else {
            return;
        };
        let token = panel.token.clone();
        let check = self.marker_access().and_then(|access| {
            if !panel.busy
                || !self.can_open_markers()
                || (panel.all
                    && !matches!(delivery, Delivery::Jump(_))
                    && panel.chapters != self.marker_chapters())
            {
                return None;
            }
            access.finish_markers(
                &self.player,
                self.current_progress()?,
                notes.row.as_ref()?,
                token.clone(),
                output,
            )
        });
        let Some(check) = check else {
            self.markers_changed(window, cx);
            return;
        };
        cx.spawn_in(window, async move |view, cx| {
            let result = check.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.marker_panel_owns(&token) {
                    return;
                }
                let a = view.appearance;
                let status = match result {
                    Err(DbError::Conflict | DbError::Stale) => {
                        view.markers_changed(window, cx);
                        return;
                    }
                    Err(_) => a.label(
                        "未能完成操作，请重试。",
                        "Could not complete the action. Try again.",
                    ),
                    Ok(()) if matches!(delivery, Delivery::Save) => {
                        a.label("已导出时间标记。", "Time markers exported.")
                    }
                    Ok(()) if !window.is_window_active() || !view.can_open_markers() => a.label(
                        "窗口状态已变化，已取消操作。",
                        "Window changed. Action cancelled.",
                    ),
                    Ok(()) => match delivery {
                        Delivery::Jump(action) => {
                            view.close_markers(window, cx);
                            if view.timeline_range().is_some() {
                                view.perform(action, cx);
                            }
                            return;
                        }
                        Delivery::Copy(text) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            a.label("已复制到剪贴板。", "Copied to clipboard.")
                        }
                        Delivery::Save => return,
                    },
                };
                view.marker_status(status, window, cx);
            });
        })
        .detach();
    }
}
