//! Independent `PlayQueue` sidebar panel: supports mixed local, HTTP(S), and
//! `MediaSource` plugin URIs, ordering (`Sequential` / `RepeatAll` / `Shuffle`),
//! reordering, "Play Next", appending files or catalog items, item removal, and clear.

use std::ops::Range;

use gpui::{
    App, Context, Div, ElementId, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, PathPromptOptions, ScrollWheelEvent, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, uniform_list,
};
use iris_app::{
    QueueOrder, UiLocale, ensure_m3u8_extension, export_queue_to_m3u8_file,
    load_playlist_from_path, resolve_queue_paths,
};
use iris_core::media_uri::MediaUri;
use iris_core::playlist::{PlaylistError, count_exportable_m3u8, is_playlist_path};

use super::super::context_menu::{ContextMenu, ContextTarget};
use super::super::kit::list_row::{
    MediaRowSpec, interactive_scrollbar, media_row, row_action_icon,
};
use super::super::kit::{
    ButtonSize, ButtonVariant, button, compact_icon_button, ellipsis_text, hstack, icon, tip,
};
use super::super::nav::ListCursor;
use super::super::state::ScrollbarTarget;
use super::super::views::model_listener;
use super::super::{IrisWindow, WindowShell};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

fn sync_hovered_queue_row(ix: usize, new_len: usize) -> Option<usize> {
    (ix < new_len).then_some(ix)
}

fn queue_order_meta(loc: UiLocale, order: QueueOrder) -> (Icon, &'static str, &'static str, bool) {
    match order {
        QueueOrder::Sequential => (
            Icon::PlayNext,
            loc.pick("顺序播放", "Sequential"),
            loc.pick("播放队列：顺序播放", "Queue: Sequential"),
            false,
        ),
        QueueOrder::RepeatAll => (
            Icon::Repeat,
            loc.pick("列表循环", "Repeat All"),
            loc.pick("播放队列：列表循环", "Queue: Repeat All"),
            true,
        ),
        QueueOrder::Shuffle => (
            Icon::Shuffle,
            loc.pick("随机循环", "Shuffle"),
            loc.pick("播放队列：随机循环", "Queue: Shuffle"),
            true,
        ),
    }
}

fn queue_move_btn(id: impl Into<ElementId>, glyph: &'static str, t: ThemeTokens) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(20.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.radius_sm)
        .cursor_pointer()
        .text_size(t.text_xs)
        .text_color(t.text_dim)
        .hover(|s| s.bg(t.panel).text_color(t.text))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(glyph)
}

fn playlist_error_label(loc: UiLocale, err: &PlaylistError) -> &'static str {
    match err {
        PlaylistError::HlsManifestNotSupported => loc.pick(
            "该文件是 HLS 流媒体索引，请使用「打开网络流」播放",
            "This file is an HLS manifest; use Open Network Stream to play it",
        ),
        PlaylistError::TooLarge { .. } => loc.pick(
            "播放列表文件超过 2 MiB 上限",
            "Playlist file exceeds the 2 MiB limit",
        ),
        PlaylistError::TooManyEntries { .. } => loc.pick(
            "播放列表条目超过 2000 项上限",
            "Playlist exceeds the 2,000-item limit",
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
    pub(super) fn prompt_append_queue(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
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
                this.show_toast(msg, cx);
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
                        this.show_toast(msg, cx);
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

pub(super) fn queue_action_bar(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let item_count = m.catalog().queue().len();
    let has_catalog = m.catalog().playable_count() > 0;
    let confirm_clear_queue = m.is_confirming("clear-queue");
    let (order_icon, order_label, _, order_active) =
        queue_order_meta(loc, m.catalog().queue().order());

    let order_btn = div()
        .id("q-order")
        .flex_shrink()
        .min_w(px(0.))
        .h(t.control_h_sm)
        .px(px(7.))
        .flex()
        .items_center()
        .gap(px(5.))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .text_size(t.text_sm)
        .when(order_active, |d| d.bg(t.selected).text_color(t.text))
        .when(!order_active, |d| {
            d.text_color(t.text_muted)
                .hover(|s| s.bg(t.hover).text_color(t.text))
        })
        .active(|s| s.bg(t.selected))
        .tooltip(tip(
            loc.pick(
                "切换队列播放顺序（顺序 / 列表循环 / 随机循环）",
                "Cycle queue order (Sequential / Repeat All / Shuffle)",
            ),
            None,
        ))
        .on_click(model_listener(model, |this, _, w, cx| {
            let mut window = Some(w);
            let loc = this.ui_locale();
            let (next, wb) = this.app.cycle_queue_order();
            let (_, _, toast, _) = queue_order_meta(loc, next);
            this.apply_workbench_changes(wb, window.as_deref_mut(), cx);
            this.broadcast_queue_changed_now(window.as_deref_mut(), cx);
            let state_out = this
                .app
                .broadcast_plugin_state_changed(std::time::Instant::now());
            this.apply_plugin_outcome(state_out, window, cx);
            this.notify_ui(cx);
            this.show_toast(toast, cx);
        }))
        .child(icon(
            order_icon,
            13.,
            if order_active { t.accent } else { t.text_dim },
        ))
        .child(ellipsis_text(order_label));

    let clear_btn = if confirm_clear_queue {
        div()
            .id("sb-q-clear")
            .h(t.control_h_sm)
            .min_w(t.control_h_sm)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.radius_sm)
            .cursor_pointer()
            .bg(t.danger)
            .hover(|s| s.opacity(0.9))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(tip(
                loc.pick(
                    "再次点击确认清空播放队列",
                    "Click again to confirm clearing play queue",
                ),
                None,
            ))
            .child(icon(Icon::Check, 14., t.window_bg))
    } else {
        compact_icon_button("sb-q-clear", Icon::Close, false, false, t)
            .tooltip(tip(loc.pick("清空播放队列", "Clear Play Queue"), None))
    }
    .on_click(model_listener(model, |this, _, w, cx| {
        if this.confirm_destructive("clear-queue", cx) {
            let loc = this.ui_locale();
            this.app.clear_queue();
            this.catalog_ui.hovered_queue_row = None;
            this.catalog_ui.queue_focus_index = None;
            this.broadcast_queue_changed_now(Some(w), cx);
            this.notify_ui(cx);
            this.show_toast(loc.pick("已清空播放队列", "Play queue cleared"), cx);
        }
    }));

    div()
        .w_full()
        .min_h(px(f32::from(t.control_h_sm) + 8.))
        .flex_none()
        .pl(px(6.))
        .pr(px(6.))
        .py(px(3.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(4.))
        .when(!m.hide_shell_dividers(), |d| {
            d.border_b_1().border_color(t.line)
        })
        .child(order_btn)
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(2.))
                .child(
                    compact_icon_button("q-add-files", Icon::Plus, false, false, t)
                        .tooltip(tip(
                            loc.pick("追加文件到播放队列…", "Add Files to Queue…"),
                            None,
                        ))
                        .on_click(model_listener(model, |this, _, w, cx| {
                            this.prompt_append_queue(w, cx);
                        })),
                )
                .when(has_catalog, |d| {
                    d.child(
                        compact_icon_button("q-add-cat", Icon::Layers, false, false, t)
                            .tooltip(tip(
                                loc.pick("加入当前目录全部媒体", "Add Current Folder Media"),
                                None,
                            ))
                            .on_click(model_listener(model, |this, _, w, cx| {
                                let loc = this.ui_locale();
                                let added = this.app.extend_queue_from_catalog();
                                this.broadcast_queue_changed_now(Some(w), cx);
                                this.notify_ui(cx);
                                let msg = match loc {
                                    UiLocale::ZhHans => format!("已加入 {added} 个目录条目"),
                                    UiLocale::En => format!("Added {added} folder item(s)"),
                                };
                                this.show_toast(msg, cx);
                            })),
                    )
                })
                .child(
                    compact_icon_button("q-import-m3u", Icon::FolderOpen, false, false, t)
                        .tooltip(tip(
                            loc.pick(
                                "导入本地 .m3u / .m3u8 播放列表到队列",
                                "Import local .m3u / .m3u8 playlist into queue",
                            ),
                            None,
                        ))
                        .on_click(model_listener(model, |this, _, w, cx| {
                            this.prompt_import_playlist(w, cx);
                        })),
                )
                .when(item_count > 0, |d| {
                    d.child(
                        div()
                            .id("q-export-m3u")
                            .h(t.control_h_sm)
                            .px(px(5.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .rounded(t.radius_sm)
                            .cursor_pointer()
                            .font_family(mono_font)
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .hover(|s| s.bg(t.hover).text_color(t.text))
                            .tooltip(tip(
                                loc.pick(
                                    "将当前播放队列导出为 .m3u8 文件",
                                    "Export current play queue as .m3u8 file",
                                ),
                                None,
                            ))
                            .on_click(model_listener(model, |this, _, w, cx| {
                                this.prompt_export_playlist(w, cx);
                            }))
                            .child(".m3u8"),
                    )
                    .child(clear_btn)
                }),
        )
}

pub(super) fn render_sidebar_queue(
    model: &Entity<WindowShell>,
    scrollbar_right_inset: f32,
    cx: &mut Context<IrisWindow>,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let item_count = m.catalog().queue().len();
    let queue_write_blocked = m.catalog().is_queue_write_blocked();
    let queue_scroll = m.catalog_ui.queue_scroll.clone();
    let dragging_scroll = m
        .chrome
        .scrub
        .scrollbar_drag
        .is_some_and(|d| d.target == ScrollbarTarget::Queue);
    let weak_scroll = model.downgrade();
    let scrollbar = interactive_scrollbar(
        "queue-vscroll",
        &queue_scroll,
        dragging_scroll,
        scrollbar_right_inset,
        t,
        move |grab_offset, _, cx| {
            let _ = weak_scroll.update(cx, |this, cx| {
                this.catalog_ui.hovered_queue_row = None;
                this.begin_scrollbar_drag(ScrollbarTarget::Queue, grab_offset, cx);
            });
        },
    );

    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .when(queue_write_blocked, |d| {
            d.child(
                div()
                    .flex_none()
                    .px(px(10.))
                    .py(px(6.))
                    .border_b_1()
                    .border_color(t.line)
                    .text_size(t.text_xs)
                    .text_color(t.danger)
                    .child(loc.pick(
                        "queue.json 异常：已保留磁盘原文件并暂停自动覆写",
                        "queue.json error: preserved original file on disk and paused auto-save",
                    )),
            )
        })
        .child(if item_count == 0 {
            let has_catalog = m.catalog().playable_count() > 0;
            let cta = hstack(6.)
                .flex_wrap()
                .justify_center()
                .when(has_catalog, |d| {
                    d.child(
                        button(
                            "q-empty-add-cat",
                            loc.pick("+ 加入当前目录", "+ Add Current Folder"),
                            ButtonVariant::Secondary,
                            ButtonSize::Sm,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            |this, _, w, cx| {
                                let loc = this.ui_locale();
                                let added = this.app.extend_queue_from_catalog();
                                this.broadcast_queue_changed_now(Some(w), cx);
                                this.notify_ui(cx);
                                let msg = match loc {
                                    UiLocale::ZhHans => format!("已加入 {added} 个目录条目"),
                                    UiLocale::En => format!("Added {added} folder item(s)"),
                                };
                                this.show_toast(msg, cx);
                            },
                        )),
                    )
                })
                .child(
                    button(
                        "q-empty-add-files",
                        loc.pick("+ 添加文件…", "+ Add Files…"),
                        ButtonVariant::Secondary,
                        ButtonSize::Sm,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.prompt_append_queue(w, cx);
                    })),
                )
                .child(
                    button(
                        "q-empty-import-m3u",
                        loc.pick("导入 .m3u8…", "Import .m3u8…"),
                        ButtonVariant::Secondary,
                        ButtonSize::Sm,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.prompt_import_playlist(w, cx);
                    })),
                );
            div()
                .size_full()
                .px(px(14.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .child(
                    div()
                        .flex_none()
                        .w_full()
                        .max_w(px((360. * t.ui_scale.max(1.0)).round()))
                        .line_height(gpui::relative(1.45))
                        .text_center()
                        .text_size(t.text_sm)
                        .text_color(t.text_faint)
                        .child(loc.pick(
                            "播放队列为空 · 支持本地与远程混合排队",
                            "Play queue is empty · Mix local & remote media",
                        )),
                )
                .child(cta)
                .into_any_element()
        } else {
            let list = uniform_list(
                "sidebar-queue-scroll",
                item_count,
                cx.processor(|win: &mut IrisWindow, range: Range<usize>, window, cx| {
                    let model = win.model.clone();
                    let m = model.read(cx);
                    let loc = m.ui_locale();
                    let cur_uri = m.playback_view().current_media_uri();
                    let total = m.catalog().queue().len();
                    let hovered_ix = m.catalog_ui.hovered_queue_row.filter(|&ix| ix < total);
                    let focused_ix = if m.catalog_ui.sidebar_kb_active {
                        ListCursor::clamp(m.catalog_ui.queue_focus_index, total)
                    } else {
                        None
                    };
                    let density = m.settings().sidebar_row_density;
                    let t = ThemeTokens::of(cx);
                    let mut missing_thumbs: Vec<MediaUri> = Vec::new();
                    let elements: Vec<_> = range
                        .filter_map(|ix| {
                            let item = m.catalog().queue().get(ix)?;
                            let thumbnail = m.cached_plugin_thumbnail(&item.uri);
                            if thumbnail.is_none() && m.needs_plugin_thumbnail(&item.uri) {
                                missing_thumbs.push(item.uri.clone());
                            }
                            let is_current = cur_uri.as_ref() == Some(&item.uri);
                            let is_hovered = hovered_ix == Some(ix);
                            let badge: Option<SharedString> = match &item.uri {
                                MediaUri::Local(_) => None,
                                MediaUri::Plugin {
                                    plugin_id,
                                    source_id,
                                    ..
                                } => Some(m.plugin_source_badge(plugin_id, source_id)),
                                MediaUri::HttpUrl(_) => Some("URL".into()),
                            };
                            let trailing = is_hovered.then(|| {
                                let play_next = (!is_current && total > 1).then(|| {
                                    row_action_icon(("q-next", ix), Icon::Next, false, true, t)
                                        .tooltip(tip(loc.pick("下一首播放", "Play Next"), None))
                                        .on_click(model_listener(&model, move |this, _, w, cx| {
                                            let loc = this.ui_locale();
                                            if let Some(q) = this.catalog().queue().get(ix).cloned()
                                            {
                                                this.app.insert_queue_next(q);
                                                this.catalog_ui.hovered_queue_row =
                                                    sync_hovered_queue_row(
                                                        ix,
                                                        this.catalog().queue().len(),
                                                    );
                                                this.broadcast_queue_changed_now(Some(w), cx);
                                                this.show_toast(
                                                    loc.pick(
                                                        "已设为下一首播放",
                                                        "Queued to play next",
                                                    ),
                                                    cx,
                                                );
                                            }
                                            cx.stop_propagation();
                                            this.notify_ui(cx);
                                        }))
                                });
                                let move_up = (ix > 0).then(|| {
                                    queue_move_btn(("q-up", ix), "↑", t)
                                        .tooltip(tip(loc.pick("上移一项", "Move Up"), None))
                                        .on_click(model_listener(&model, move |this, _, w, cx| {
                                            this.app.move_queue_item(ix, ix - 1);
                                            this.catalog_ui.hovered_queue_row =
                                                sync_hovered_queue_row(
                                                    ix,
                                                    this.catalog().queue().len(),
                                                );
                                            this.broadcast_queue_changed_now(Some(w), cx);
                                            cx.stop_propagation();
                                            this.notify_ui(cx);
                                        }))
                                });
                                let move_dn = (ix + 1 < total).then(|| {
                                    queue_move_btn(("q-dn", ix), "↓", t)
                                        .tooltip(tip(loc.pick("下移一项", "Move Down"), None))
                                        .on_click(model_listener(&model, move |this, _, w, cx| {
                                            this.app.move_queue_item(ix, ix + 1);
                                            this.catalog_ui.hovered_queue_row =
                                                sync_hovered_queue_row(
                                                    ix,
                                                    this.catalog().queue().len(),
                                                );
                                            this.broadcast_queue_changed_now(Some(w), cx);
                                            cx.stop_propagation();
                                            this.notify_ui(cx);
                                        }))
                                });
                                let remove =
                                    row_action_icon(("q-rm", ix), Icon::Close, false, true, t)
                                        .tooltip(tip(
                                            loc.pick("移出队列", "Remove from Queue"),
                                            None,
                                        ))
                                        .on_click(model_listener(&model, move |this, _, w, cx| {
                                            this.app.remove_queue_at(ix);
                                            let new_len = this.catalog().queue().len();
                                            this.catalog_ui.hovered_queue_row =
                                                sync_hovered_queue_row(ix, new_len);
                                            this.catalog_ui.queue_focus_index = ListCursor::clamp(
                                                this.catalog_ui.queue_focus_index,
                                                new_len,
                                            );
                                            this.broadcast_queue_changed_now(Some(w), cx);
                                            cx.stop_propagation();
                                            this.notify_ui(cx);
                                        }));
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.))
                                    .children(play_next)
                                    .children(move_up)
                                    .children(move_dn)
                                    .child(remove)
                                    .into_any_element()
                            });
                            Some(
                                media_row(
                                    ("q-row", ix),
                                    MediaRowSpec {
                                        thumbnail,
                                        kind: item.kind,
                                        title: item.title.clone().into(),
                                        meta: if is_hovered { None } else { badge },
                                        is_current,
                                        kb_focused: focused_ix == Some(ix),
                                        is_live: false,
                                        progress: m.catalog().store().progress_ratio(&item.uri),
                                        trailing,
                                        density,
                                    },
                                    t,
                                    cx,
                                )
                                .on_hover(model_listener(
                                    &model,
                                    move |this, hovered: &bool, _, cx| {
                                        if *hovered {
                                            if this.catalog_ui.hovered_queue_row != Some(ix) {
                                                this.catalog_ui.hovered_queue_row = Some(ix);
                                                this.notify_ui(cx);
                                            }
                                        } else if this.catalog_ui.hovered_queue_row == Some(ix) {
                                            this.catalog_ui.hovered_queue_row = None;
                                            this.notify_ui(cx);
                                        }
                                    },
                                ))
                                .on_scroll_wheel(model_listener(
                                    &model,
                                    |this, _: &ScrollWheelEvent, _, cx| {
                                        if this.catalog_ui.hovered_queue_row.take().is_some() {
                                            this.notify_ui(cx);
                                        }
                                    },
                                ))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    model_listener(
                                        &model,
                                        move |this, ev: &MouseDownEvent, w, cx| {
                                            if let Some(item) =
                                                this.catalog().queue().get(ix).cloned()
                                            {
                                                this.overlays.open_context_menu(ContextMenu {
                                                    pos: ev.position,
                                                    target: ContextTarget::Media {
                                                        uri: item.uri,
                                                        title: item.title,
                                                        kind: Some(item.kind),
                                                        folder_id: None,
                                                    },
                                                });
                                                this.reconcile_input_focus(w, cx);
                                                cx.stop_propagation();
                                                this.notify_ui(cx);
                                            }
                                        },
                                    ),
                                )
                                .on_click(model_listener(
                                    &model,
                                    move |this, _, _, cx| {
                                        this.catalog_ui.sidebar_kb_active = false;
                                        if let Some(item) = this.catalog().queue().get(ix).cloned()
                                        {
                                            this.open_media_uri(&item.uri, Some(item.title), cx);
                                        }
                                    },
                                )),
                            )
                        })
                        .collect();
                    if !missing_thumbs.is_empty() {
                        let weak = win.model.downgrade();
                        window.on_next_frame(move |_, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.request_plugin_thumbnails(missing_thumbs, cx);
                            });
                        });
                    }
                    elements
                }),
            )
            .track_scroll(queue_scroll)
            .size_full();
            div()
                .relative()
                .flex_1()
                .min_h(px(0.))
                .on_scroll_wheel(model_listener(
                    model,
                    |this, _: &ScrollWheelEvent, _, cx| {
                        if this.catalog_ui.hovered_queue_row.take().is_some() {
                            this.notify_ui(cx);
                        }
                    },
                ))
                .child(list)
                .children(scrollbar)
                .into_any_element()
        })
}
