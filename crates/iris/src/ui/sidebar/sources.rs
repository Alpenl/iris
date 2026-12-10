//! Media Library (`媒体库` / `Library`) sidebar panel: frequency-ordered Pinned Bookmarks,
//! Recent Playback History (expanded by default), and Remote / Network Stream connections.

use gpui::{
    App, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement,
    ScrollWheelEvent, SharedString, Stateful, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder, px,
};
use iris_api::SourceManageAction;
use iris_api::v2::source::SourceDescriptor;
use iris_app::ActiveSource;
use iris_core::bookmarks::PinnedBookmark;
use iris_core::library::{self, Kind};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;

use super::super::WindowShell;
use super::super::context_menu::{ContextMenu, ContextTarget};
use super::super::kit::form::chip_button;
use super::super::kit::list_row::{middle_ellipsis_title, row_action_icon};
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, button, compact_icon_button, ellipsis_text, hbetween,
    hstack, icon, section_label, tip, vstack,
};
use super::super::state::BuiltinDialog;
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

/// Formats `+ 添加 <Provider>` with proper CJK–ASCII word spacing (e.g. `+ 添加 WebDAV 远程存储`
/// vs `+ 添加百度网盘`).
fn format_add_provider_label(loc: UiLocale, provider_label: &str) -> String {
    let trimmed = provider_label.trim();
    match loc {
        UiLocale::ZhHans => {
            if trimmed
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
            {
                format!("+ 添加 {trimmed}")
            } else {
                format!("+ 添加{trimmed}")
            }
        }
        UiLocale::En => format!("+ Add {trimmed}"),
    }
}

pub(super) fn render_sidebar_sources(model: &Entity<WindowShell>, cx: &App) -> impl IntoElement {
    let t = ThemeTokens::of(cx);
    div()
        .id("sidebar-sources-scroll")
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .on_scroll_wheel(model_listener(
            model,
            |this, _: &ScrollWheelEvent, _, cx| {
                if this.catalog_ui.hovered_recent_row.take().is_some() {
                    this.notify_ui(cx);
                }
            },
        ))
        .p(px(10.))
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(bookmarks_section(model, t, cx))
        .child(recent_history_section(model, t, cx))
        .child(remote_sources_section(model, t, cx))
}

/// Section with a title, an optional non-zero count badge, and a lightweight single-line hint when empty.
fn counted_section(
    title: &'static str,
    count: usize,
    empty_hint: &'static str,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(section_label(title, t))
                .when(count > 0, |d| {
                    d.child(badge_pill(count.to_string(), false, t, cx))
                }),
        )
        .when(count == 0, |d| {
            d.child(
                div()
                    .px(px(2.))
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(empty_hint),
            )
        })
}

fn icon_title_row(glyph: Icon, title: String, t: ThemeTokens) -> Div {
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap(px(6.))
        .child(icon(glyph, 13., t.accent))
        .child(
            ellipsis_text(title)
                .flex_1()
                .text_size(t.text_md)
                .text_color(t.text),
        )
}

/// Collapsible 20-item Recent History drawer (expanded by default; destructive actions hidden when collapsed).
fn recent_history_section(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let collapsed = m.catalog_ui.recent_history_collapsed;
    let store = m.catalog().store();
    let count = store.recent().len().min(20);
    let confirm_clear = !collapsed && count > 0 && m.is_confirming("clear-recent");
    let confirm_prune = !collapsed && count > 0 && m.is_confirming("prune-missing");

    let header = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(
            div()
                .id("src-recent-toggle")
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .hover(|s| s.text_color(t.text))
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(if collapsed { "▸" } else { "▾" }),
                )
                .child(section_label(loc.pick("最近播放", "Recent"), t))
                .when(count > 0, |d| {
                    d.child(badge_pill(count.to_string(), false, t, cx))
                })
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.catalog_ui.recent_history_collapsed =
                        !this.catalog_ui.recent_history_collapsed;
                    if this.catalog_ui.recent_history_collapsed {
                        this.catalog_ui.hovered_recent_row = None;
                    }
                    this.notify_ui(cx);
                })),
        )
        .when(count > 0 && !collapsed, |d| {
            d.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("src-recent-prune")
                            .whitespace_nowrap()
                            .px(px(4.))
                            .text_size(t.text_xs)
                            .text_color(if confirm_prune {
                                t.danger
                            } else {
                                t.text_faint
                            })
                            .cursor_pointer()
                            .hover(|s| s.text_color(if confirm_prune { t.danger } else { t.text }))
                            .child(if confirm_prune {
                                loc.pick("确认清理", "Confirm Prune")
                            } else {
                                loc.pick("清理失效", "Prune Missing")
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(model_listener(model, |this, _, _, cx| {
                                if this.confirm_destructive("prune-missing", cx) {
                                    let loc = this.ui_locale();
                                    let pruned = this.app.prune_missing_local_records();
                                    this.catalog_ui.hovered_recent_row = None;
                                    if pruned > 0 {
                                        let wid = this.window_id;
                                        cx.defer(move |cx| {
                                            super::super::window_manager::WindowManager::broadcast_store_sync(wid, cx);
                                        });
                                    }
                                    this.notify_ui(cx);
                                    let msg = if pruned == 0 {
                                        loc.pick(
                                            "未发现失效的本地媒体记录",
                                            "No missing local media records found",
                                        )
                                        .to_owned()
                                    } else {
                                        match loc {
                                            UiLocale::ZhHans => {
                                                format!("已清理 {pruned} 条失效的本地媒体记录")
                                            }
                                            UiLocale::En => {
                                                format!("Pruned {pruned} missing local record(s)")
                                            }
                                        }
                                    };
                                    this.show_toast(msg, cx);
                                }
                            })),
                    )
                    .child(
                        div()
                            .id("src-recent-clear")
                            .whitespace_nowrap()
                            .px(px(4.))
                            .text_size(t.text_xs)
                            .text_color(if confirm_clear {
                                t.danger
                            } else {
                                t.text_faint
                            })
                            .cursor_pointer()
                            .hover(|s| s.text_color(if confirm_clear { t.danger } else { t.text }))
                            .child(if confirm_clear {
                                loc.pick("确认清空", "Confirm Clear")
                            } else {
                                loc.pick("清空", "Clear")
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(model_listener(model, |this, _, _, cx| {
                                if this.confirm_destructive("clear-recent", cx) {
                                    let loc = this.ui_locale();
                                    this.app.clear_recent();
                                    this.catalog_ui.hovered_recent_row = None;
                                    let wid = this.window_id;
                                    cx.defer(move |cx| {
                                        super::super::window_manager::WindowManager::broadcast_store_sync(wid, cx);
                                    });
                                    this.notify_ui(cx);
                                    this.show_toast(
                                        loc.pick("已清空最近播放记录", "Recent history cleared"),
                                        cx,
                                    );
                                }
                            })),
                    ),
            )
        });

    let mut sec = div().w_full().flex().flex_col().gap(px(6.)).child(header);
    if collapsed {
        return sec;
    }
    if count == 0 {
        return sec.child(
            div()
                .px(px(2.))
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child(loc.pick(
                    "播放过的本地媒体、网络流与远程条目会记录在此处（最多 20 条）",
                    "Recently played local files, streams, and remote items appear here (up to 20).",
                )),
        );
    }

    let cur_uri = m.playback_view().current_media_uri();
    let recents: Vec<(MediaUri, Option<String>, String, Option<f32>)> = store
        .recent()
        .iter()
        .take(20)
        .map(|uri| {
            (
                uri.clone(),
                store.recent_title(uri).map(str::to_owned),
                store.recent_display_name(uri),
                store.progress_ratio(uri),
            )
        })
        .collect();

    let mono_font = ThemeFonts::of(cx).mono;
    let hovered_ix = m.catalog_ui.hovered_recent_row.filter(|&ix| ix < count);
    let rows = recents
        .into_iter()
        .enumerate()
        .map(|(i, (uri, stored_title, label, progress))| {
            let is_current = cur_uri.as_ref() == Some(&uri);
            let is_hovered = hovered_ix == Some(i);
            let (glyph, kind, badge, remote) = match &uri {
                MediaUri::Local(p) => {
                    let k = library::kind_of(p);
                    let g = match k {
                        Some(Kind::Video) => Icon::Video,
                        Some(Kind::Photo) => Icon::Photo,
                        Some(Kind::Audio) => Icon::Music,
                        None => Icon::Folder,
                    };
                    (g, k, None::<SharedString>, false)
                }
                MediaUri::Plugin {
                    plugin_id,
                    source_id,
                    ..
                } => (
                    m.plugin_source_icon(plugin_id, source_id),
                    Some(Kind::Video),
                    Some(m.plugin_source_badge(plugin_id, source_id)),
                    true,
                ),
                MediaUri::HttpUrl(_) => (Icon::Link, Some(Kind::Video), Some("URL".into()), true),
            };
            let pct_label = progress
                .filter(|r| r.is_finite() && *r > 0.01)
                .map(|r| format!("{}%", (r.clamp(0., 1.) * 100.).round() as u32));
            let uri_menu = uri.clone();
            let uri_reset = uri.clone();
            let uri_remove = uri.clone();
            let has_progress = progress.is_some();
            let title_menu = label.clone();
            let trailing =
                if is_hovered {
                    Some(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .when(has_progress, |d| {
                                d.child(
                                    row_action_icon(
                                        ("src-recent-reset", i),
                                        Icon::Refresh,
                                        false,
                                        true,
                                        t,
                                    )
                                    .tooltip(tip(loc.pick("重置播放进度", "Reset Progress"), None))
                                    .on_click(model_listener(model, move |this, _, _, cx| {
                                        let loc = this.ui_locale();
                                        this.app.reset_progress(&uri_reset);
                                        let wid = this.window_id;
                                        cx.defer(move |cx| {
                                            super::super::window_manager::WindowManager::broadcast_store_sync(wid, cx);
                                        });
                                        cx.stop_propagation();
                                        this.notify_ui(cx);
                                        this.show_toast(
                                            loc.pick("已重置该项播放进度", "Item progress reset"),
                                            cx,
                                        );
                                    })),
                                )
                            })
                            .child(
                                row_action_icon(("src-recent-rm", i), Icon::Close, false, true, t)
                                    .tooltip(tip(
                                        loc.pick("从最近播放移除", "Remove from Recent"),
                                        None,
                                    ))
                                    .on_click(model_listener(model, move |this, _, _, cx| {
                                        let loc = this.ui_locale();
                                        if this.app.remove_recent(&uri_remove) {
                                            let wid = this.window_id;
                                            cx.defer(move |cx| {
                                                super::super::window_manager::WindowManager::broadcast_store_sync(wid, cx);
                                            });
                                            let remaining =
                                                this.catalog().store().recent().len().min(20);
                                            this.catalog_ui.hovered_recent_row =
                                                (i < remaining).then_some(i);
                                            this.notify_ui(cx);
                                            this.show_toast(
                                                loc.pick("已从最近播放移除", "Removed from recent"),
                                                cx,
                                            );
                                        }
                                        cx.stop_propagation();
                                    })),
                            ),
                    )
                } else if pct_label.is_some() || badge.is_some() {
                    Some(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .when_some(pct_label, |d, pct| {
                                d.child(
                                    div()
                                        .whitespace_nowrap()
                                        .font_family(mono_font.clone())
                                        .text_size(t.text_xs)
                                        .text_color(t.text_faint)
                                        .child(pct),
                                )
                            })
                            .when_some(badge, |d, b| {
                                d.child(
                                    div()
                                        .max_w(px(56.))
                                        .min_w(px(0.))
                                        .px(px(5.))
                                        .py(px(1.))
                                        .flex()
                                        .items_center()
                                        .rounded(t.radius_sm)
                                        .border_1()
                                        .border_color(t.line)
                                        .bg(t.window_bg)
                                        .child(
                                            ellipsis_text(b)
                                                .font_family(mono_font.clone())
                                                .text_size(t.text_xs)
                                                .text_color(t.text_dim),
                                        ),
                                )
                            }),
                    )
                } else {
                    None
                };
            div()
                .id(("src-recent-row", i))
                .w_full()
                .min_h(t.row_h)
                .px(px(7.))
                .py(px(3.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .rounded(t.radius_sm)
                .cursor_pointer()
                .when(is_current, |d| d.bg(t.selected))
                .when(!is_current, |d| d.hover(|s| s.bg(t.hover)))
                .on_hover(model_listener(model, move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        if this.catalog_ui.hovered_recent_row != Some(i) {
                            this.catalog_ui.hovered_recent_row = Some(i);
                            this.notify_ui(cx);
                        }
                    } else if this.catalog_ui.hovered_recent_row == Some(i) {
                        this.catalog_ui.hovered_recent_row = None;
                        this.notify_ui(cx);
                    }
                }))
                .on_scroll_wheel(model_listener(
                    model,
                    |this, _: &ScrollWheelEvent, _, cx| {
                        if this.catalog_ui.hovered_recent_row.take().is_some() {
                            this.notify_ui(cx);
                        }
                    },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(icon(
                            glyph,
                            13.,
                            if is_current || remote {
                                t.accent
                            } else {
                                t.text_faint
                            },
                        ))
                        .child(
                            middle_ellipsis_title(label.into(), t.text_sm)
                                .text_color(if is_current { t.text } else { t.text_muted }),
                        ),
                )
                .children(trailing)
                .on_mouse_down(
                    MouseButton::Right,
                    model_listener(model, move |this, ev: &MouseDownEvent, w, cx| {
                        this.overlays.open_context_menu(ContextMenu {
                            pos: ev.position,
                            target: ContextTarget::Media {
                                uri: uri_menu.clone(),
                                title: title_menu.clone(),
                                kind,
                                folder_id: None,
                            },
                        });
                        this.reconcile_input_focus(w, cx);
                        cx.stop_propagation();
                        this.notify_ui(cx);
                    }),
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.catalog_ui.hovered_recent_row = None;
                    let wid = this.window_id;
                    let target_uri = uri.clone();
                    let target_title = stored_title.clone();
                    cx.defer(move |cx| {
                        super::super::window_manager::WindowManager::route_open_media_uri_from_window(
                            wid,
                            iris_app::OpenOrigin::InAppExplicit,
                            target_uri,
                            target_title,
                            cx,
                        );
                    });
                    this.notify_ui(cx);
                }))
        });

    sec = sec.child(
        vstack(2.)
            .w_full()
            .p(px(3.))
            .rounded(t.radius_md)
            .bg(t.card_bg)
            .border_1()
            .border_color(t.line)
            .children(rows),
    );
    sec
}

fn bookmarks_section(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let bookmarks: Vec<PinnedBookmark> = m.catalog().bookmarks().to_vec();
    counted_section(
        loc.pick("常驻书签", "Bookmarks"),
        bookmarks.len(),
        loc.pick(
            "在目录操作栏点击书签按钮可将常用文件夹固定在此处",
            "Bookmark folders from the Files toolbar to keep them here.",
        ),
        t,
        cx,
    )
    .children(bookmarks.into_iter().enumerate().map(|(i, bm)| {
        let confirming = m.is_confirming_parts(&["rm-bm:", &bm.id]);
        let glyph = match &bm.uri {
            MediaUri::Local(_) => Icon::Folder,
            MediaUri::Plugin {
                plugin_id,
                source_id,
                ..
            } => m.plugin_source_icon(plugin_id, source_id),
            MediaUri::HttpUrl(_) => Icon::Link,
        };
        bookmark_card(model, i, bm, glyph, confirming, loc, t)
    }))
}

fn bookmark_card(
    model: &Entity<WindowShell>,
    i: usize,
    bm: PinnedBookmark,
    glyph: Icon,
    confirming: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> Stateful<Div> {
    let confirm_key = format!("rm-bm:{}", bm.id);
    let bm_id = bm.id.clone();
    let on_remove = model_listener(model, move |this, _, _, cx| {
        if this.confirm_destructive(confirm_key.clone(), cx) {
            let loc = this.ui_locale();
            this.app.remove_bookmark(&bm_id);
            let wid = this.window_id;
            cx.defer(move |cx| {
                super::super::window_manager::WindowManager::broadcast_store_sync(wid, cx);
            });
            this.notify_ui(cx);
            this.show_toast(loc.pick("已移除书签", "Bookmark removed"), cx);
        }
    });
    let remove_el = if confirming {
        button(
            ("bm-del", i),
            loc.pick("确认移除", "Confirm"),
            ButtonVariant::Danger,
            ButtonSize::Xs,
            t,
        )
        .on_click(on_remove)
    } else {
        compact_icon_button(("bm-del", i), Icon::Close, false, false, t)
            .tooltip(tip(loc.pick("移除书签", "Remove Bookmark"), None))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(on_remove)
    };
    let title = bm.name.clone();
    div()
        .id(("bm-card", i))
        .w_full()
        .min_h(t.row_h)
        .px(px(8.))
        .py(px(2.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .rounded(t.radius_md)
        .bg(t.window_bg)
        .border_1()
        .border_color(t.line)
        .cursor_pointer()
        .hover(|s| s.bg(t.hover).border_color(t.line_strong))
        .child(icon_title_row(glyph, title, t))
        .child(remove_el)
        .on_click(model_listener(model, move |this, _, _, cx| {
            this.open_bookmark(&bm, cx);
        }))
}

struct PluginSourceGroup {
    plugin_id: String,
    plugin_name: String,
    entries: Vec<(usize, SourceDescriptor)>,
}

/// Connected `MediaSource` instances grouped by owning plugin plus secondary remote/network actions.
fn remote_sources_section(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let active_plugin_source: Option<(String, String)> = match m.catalog().active_source() {
        ActiveSource::Plugin(ps) => Some((ps.plugin_id.clone(), ps.source_id.clone())),
        ActiveSource::Local => None,
    };

    // Preserve first-seen plugin order while grouping multiple sources from the same plugin.
    let mut groups: Vec<PluginSourceGroup> = Vec::new();
    let mut total_sources = 0usize;
    for (i, (pid, pname, desc)) in m.plugins().media_sources().into_iter().enumerate() {
        total_sources += 1;
        if let Some(group) = groups.iter_mut().find(|g| g.plugin_id == pid) {
            group.entries.push((i, desc.clone()));
        } else {
            groups.push(PluginSourceGroup {
                plugin_id: pid.to_string(),
                plugin_name: pname.to_string(),
                entries: vec![(i, desc.clone())],
            });
        }
    }

    let providers = m.plugins().source_providers();
    let provider_buttons = providers.into_iter().enumerate().map(|(i, (pid, spec))| {
        let cmd = spec.add_command_id;
        let label = format_add_provider_label(loc, &spec.label);
        button(
            ("src-provider-add", i),
            label,
            ButtonVariant::Secondary,
            ButtonSize::Sm,
            t,
        )
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.invoke_plugin_command(&pid, &cmd, w, cx);
        }))
    });

    let actions_row = div()
        .w_full()
        .flex()
        .flex_wrap()
        .gap(px(6.))
        .children(provider_buttons)
        .child(
            button(
                "src-open-http",
                loc.pick("打开网络流 URL…", "Open Network Stream…"),
                ButtonVariant::Secondary,
                ButtonSize::Sm,
                t,
            )
            .on_click(model_listener(model, |this, _, w, cx| {
                this.open_builtin_dialog(BuiltinDialog::OpenUrl, w, cx);
            })),
        );

    counted_section(
        loc.pick("远程数据源与网络流", "Remote Sources & Streams"),
        total_sources,
        loc.pick(
            "尚未连接远程存储或云盘数据源",
            "No remote storage or cloud sources connected yet.",
        ),
        t,
        cx,
    )
    .children(groups.into_iter().map(|group| {
        let PluginSourceGroup {
            plugin_id: pid,
            plugin_name: pname,
            entries,
        } = group;
        let count = entries.len();
        let rows = entries.into_iter().map(|(i, desc)| {
            let is_active = active_plugin_source
                .as_ref()
                .is_some_and(|(ap, asid)| ap == &pid && asid == &desc.id);
            source_row(model, m, i, (&pid, desc), is_active, t, cx)
        });
        vstack(4.)
            .w_full()
            .child(
                hbetween(6.)
                    .w_full()
                    .px(px(2.))
                    .child(
                        hstack(0.).flex_1().min_w(px(0.)).child(
                            ellipsis_text(pname)
                                .flex_1()
                                .text_size(t.text_xs)
                                .text_color(t.text_dim),
                        ),
                    )
                    .when(count > 1, |d| {
                        d.child(badge_pill(count.to_string(), false, t, cx))
                    }),
            )
            .child(
                vstack(2.)
                    .w_full()
                    .p(px(3.))
                    .rounded(t.radius_md)
                    .bg(t.card_bg)
                    .border_1()
                    .border_color(t.line)
                    .children(rows),
            )
    }))
    .child(actions_row)
}

fn source_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    i: usize,
    (pid, desc): (&str, SourceDescriptor),
    is_active: bool,
    t: ThemeTokens,
    cx: &App,
) -> Stateful<Div> {
    let loc = m.ui_locale();
    let rm_confirming = m.is_confirming_parts(&["rm-src:", pid, ":", &desc.id]);
    let glyph = super::super::plugin_runtime::source_icon_for_name(desc.icon.as_deref());
    let mono_font = ThemeFonts::of(cx).mono;
    let pid_browse = pid.to_string();
    let sid_browse = desc.id.clone();
    let subtitle = desc.subtitle.clone().filter(|s| !s.is_empty());

    let auth_cmd = desc.auth_command_id.clone().filter(|_| desc.requires_auth);
    let has_actions = auth_cmd.is_some() || desc.configurable || desc.removable;

    let mut actions = hstack(2.).flex_none();
    if let Some(cmd) = auth_cmd {
        let pid_auth = pid.to_string();
        actions = actions.child(
            chip_button(("src-login", i), loc.pick("登录", "Sign In"), false, t).on_click(
                model_listener(model, move |this, _, w, cx| {
                    this.invoke_plugin_command(&pid_auth, &cmd, w, cx);
                }),
            ),
        );
    }
    if desc.configurable {
        let pid_cfg = pid.to_string();
        let sid_cfg = desc.id.clone();
        actions = actions.child(
            compact_icon_button(("src-cfg", i), Icon::Settings, false, false, t)
                .tooltip(tip(loc.pick("配置数据源", "Configure Source"), None))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.manage_plugin_source(
                        &pid_cfg,
                        &sid_cfg,
                        SourceManageAction::Configure,
                        w,
                        cx,
                    );
                })),
        );
    }
    if desc.removable {
        let pid_rm = pid.to_string();
        let sid_rm = desc.id.clone();
        let rm_key = format!("rm-src:{pid}:{}", desc.id);
        let on_remove = model_listener(model, move |this, _, w, cx| {
            if this.confirm_destructive(rm_key.clone(), cx) {
                this.manage_plugin_source(&pid_rm, &sid_rm, SourceManageAction::Remove, w, cx);
            }
        });
        if rm_confirming {
            actions = actions.child(
                button(
                    ("src-rm", i),
                    loc.pick("确认移除", "Confirm"),
                    ButtonVariant::Danger,
                    ButtonSize::Xs,
                    t,
                )
                .on_click(on_remove),
            );
        } else {
            actions = actions.child(
                compact_icon_button(("src-rm", i), Icon::Close, false, false, t)
                    .tooltip(tip(loc.pick("移除数据源", "Remove Source"), None))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(on_remove),
            );
        }
    }

    div()
        .id(("src-inst", i))
        .w_full()
        .px(px(7.))
        .py(px(5.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .when(is_active, |d| d.bg(t.selected))
        .when(!is_active, |d| d.hover(|s| s.bg(t.hover)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, move |this, _, _, cx| {
            this.browse_plugin_source(&pid_browse, &sid_browse, None, None, None, cx);
        }))
        .child(icon(
            glyph,
            13.,
            if is_active { t.accent } else { t.text_dim },
        ))
        .child(
            vstack(1.)
                .flex_1()
                .min_w(px(0.))
                .child(
                    hstack(0.).w_full().child(
                        ellipsis_text(desc.name)
                            .flex_1()
                            .text_size(t.text_sm)
                            .text_color(if is_active { t.text } else { t.text_muted }),
                    ),
                )
                .when_some(subtitle, |d, sub| {
                    d.child(
                        hstack(0.).w_full().child(
                            ellipsis_text(sub)
                                .flex_1()
                                .font_family(mono_font)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint),
                        ),
                    )
                }),
        )
        .when(has_actions, |d| d.child(actions))
        .when(!has_actions, |d| {
            d.child(
                div()
                    .flex_none()
                    .text_size(t.text_md)
                    .text_color(t.text_faint)
                    .child("›"),
            )
        })
}

#[cfg(test)]
mod tests {
    use iris_core::locale::UiLocale;

    use super::format_add_provider_label;

    #[test]
    fn add_provider_label_inserts_space_before_ascii_and_omits_before_cjk() {
        assert_eq!(
            format_add_provider_label(UiLocale::ZhHans, "WebDAV 远程存储"),
            "+ 添加 WebDAV 远程存储"
        );
        assert_eq!(
            format_add_provider_label(UiLocale::ZhHans, "百度网盘"),
            "+ 添加百度网盘"
        );
        assert_eq!(
            format_add_provider_label(UiLocale::En, "WebDAV Storage"),
            "+ Add WebDAV Storage"
        );
    }
}
