//! 浏览 page home (继续观看, 位置, 插件面板) and the plugin panel page reached from it
//! or from a plugin location's settings gear.

use gpui::{
    App, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement,
    ScrollWheelEvent, SharedString, Stateful, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder, px,
};
use iris_app::ActiveSource;
use iris_core::bookmarks::PinnedBookmark;
use iris_core::library::{self, Kind};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;

use super::super::WindowShell;
use super::super::context_menu::{ContextMenu, ContextTarget};
use super::super::kit::list_row::{middle_ellipsis_title, row_action_icon};
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, button, compact_icon_button, ellipsis_text, hbetween,
    hstack, icon, section_label, tip, vstack,
};
use super::super::state::{BrowsePage, BuiltinDialog, SettingsTab};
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

pub(super) fn render_browse_home(model: &Entity<WindowShell>, cx: &App) -> impl IntoElement {
    let t = ThemeTokens::of(cx);
    div()
        .id("sidebar-browse-home")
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
        .px(px(10.))
        .pb(px(10.))
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(recent_history_section(model, t, cx))
        .child(locations_section(model, t, cx))
        .children(panels_section(model, t, cx))
        .child(manage_plugins_row(model, t, cx))
}

/// 「首页 / 插件名 / 设置」 page showing one plugin's sidebar panel.
pub(super) fn render_plugin_panel_page(
    model: &Entity<WindowShell>,
    plugin_id: &str,
    window: &gpui::Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let loc = m.ui_locale();
    let exclusive = m.app.exclusive_sidebar_plugin().is_some();
    let has_sources = m.plugin_has_sources(plugin_id);
    let name = m
        .plugins()
        .media_sources()
        .into_iter()
        .find(|(p, _, _)| *p == plugin_id)
        .map(|(_, n, _)| n.to_owned())
        .or_else(|| {
            m.plugins()
                .sidebar_panels()
                .into_iter()
                .find(|(p, _)| *p == plugin_id)
                .map(|(_, panel)| panel.title.clone())
                .filter(|t| !t.trim().is_empty())
        })
        .unwrap_or_else(|| plugin_id.to_owned());
    let mut crumbs = hstack(4.)
        .flex_1()
        .min_w(px(0.))
        .when(!exclusive, |d| d.child(super::home_crumb(model, loc, t)));
    if has_sources {
        let pid = plugin_id.to_owned();
        crumbs = crumbs
            .child(
                div()
                    .id("sb-panel-crumb-plugin")
                    .min_w(px(0.))
                    .px(px(3.))
                    .rounded(t.radius_sm)
                    .cursor_pointer()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .hover(|s| s.bg(t.hover).text_color(t.text))
                    .child(ellipsis_text(name))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        this.open_plugin_location(&pid, cx);
                    })),
            )
            .child(
                div()
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child("/"),
            )
            .child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text)
                    .child(loc.pick("设置", "Settings")),
            );
    } else {
        crumbs = crumbs.child(ellipsis_text(name).text_size(t.text_sm).text_color(t.text));
    }
    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .flex_none()
                .px(px(10.))
                .py(px(6.))
                .flex()
                .items_center()
                .when(!m.hide_shell_dividers(), |d| {
                    d.border_b_1().border_color(t.line)
                })
                .child(crumbs),
        )
        .child(super::super::plugin_ui::render_plugin_sidebar(
            model, plugin_id, window, cx,
        ))
}

impl WindowShell {
    /// Opens a plugin's location: its active source if already browsing it, else its first source.
    pub(in crate::ui) fn open_plugin_location(
        &mut self,
        plugin_id: &str,
        cx: &mut gpui::Context<Self>,
    ) {
        let browsing = matches!(
            self.catalog().active_source(),
            ActiveSource::Plugin(ps) if ps.plugin_id == plugin_id
        );
        if browsing {
            self.show_browse_page(BrowsePage::Location, cx);
            return;
        }
        let first = self
            .plugins()
            .media_sources()
            .into_iter()
            .find(|(p, _, _)| *p == plugin_id)
            .map(|(_, _, d)| d.id.clone());
        if let Some(sid) = first {
            self.browse_plugin_source(plugin_id, &sid, None, None, None, cx);
        }
    }
}

/// 管理与发现插件 link and plugin rescan at the foot of the home.
fn manage_plugins_row(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> Div {
    let loc = model.read(cx).ui_locale();
    hbetween(6.)
        .w_full()
        .child(
            div()
                .id("sb-pl-manage")
                .flex_1()
                .h(t.control_h_sm)
                .px(px(6.))
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(5.))
                .rounded(t.radius_sm)
                .cursor_pointer()
                .text_size(t.text_xs)
                .text_color(t.text_muted)
                .hover(|s| s.bg(t.hover).text_color(t.text))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.open_settings_tab(Some(SettingsTab::Plugins));
                    this.reconcile_input_focus(w, cx);
                    this.notify_ui(cx);
                }))
                .child(icon(Icon::Settings, 12., t.text_dim))
                .child(
                    ellipsis_text(loc.pick("管理与发现插件…", "Manage & Discover Plugins…"))
                        .flex_1(),
                ),
        )
        .child(
            compact_icon_button("sb-pl-reload", Icon::Refresh, false, false, t)
                .tooltip(tip(loc.pick("重新扫描插件", "Reload Plugins"), None))
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.reload_plugins(cx);
                })),
        )
}

/// Home row: icon, title, optional trailing element, chevron; whole row clickable.
fn home_row(
    id: impl Into<gpui::ElementId>,
    glyph: Icon,
    title: String,
    active: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .h(px(HOME_ROW_H))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .when(active, |d| d.bg(t.selected))
        .when(!active, |d| d.hover(|s| s.bg(t.hover)))
        .child(icon(glyph, 13., if active { t.accent } else { t.text_dim }))
        .child(
            ellipsis_text(title)
                .flex_1()
                .text_size(t.text_sm)
                .text_color(if active { t.text } else { t.text_muted }),
        )
}

const HOME_ROW_H: f32 = 32.;

fn chevron(t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .text_size(t.text_md)
        .text_color(t.text_faint)
        .child("›")
}

/// 位置: the local folder, pinned bookmarks, and one entry per source plugin.
fn locations_section(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let active_plugin: Option<String> = match m.catalog().active_source() {
        ActiveSource::Plugin(ps) => Some(ps.plugin_id.clone()),
        ActiveSource::Local => None,
    };
    let local_title = m
        .catalog()
        .local_dir()
        .folder()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| loc.pick("本地文件夹", "Local Folder").to_owned());
    let local_row = home_row("home-loc-local", Icon::Folder, local_title, false, t)
        .child(chevron(t))
        .on_click(model_listener(model, |this, _, w, cx| {
            if this.catalog().local_dir().folder().is_some() {
                this.browse_local_source(cx);
                this.show_browse_page(BrowsePage::Location, cx);
            } else {
                this.open_folder(&super::super::actions::OpenFolder, w, cx);
            }
        }));

    let media_sources = m.plugins().media_sources();
    let groups = iris_app::sidebar_pages::group_sources_by_plugin(&media_sources);
    let plugin_rows: Vec<Stateful<Div>> = groups
        .iter()
        .filter(|g| m.app.plugin_surface_visible(g.plugin_id))
        .enumerate()
        .map(|(i, g)| {
            let pid = g.plugin_id.to_owned();
            let glyph = super::super::plugin_runtime::source_icon_for_name(g.icon);
            let is_active = active_plugin.as_deref() == Some(g.plugin_id);
            home_row(
                ("home-loc-plugin", i),
                glyph,
                g.plugin_name.to_owned(),
                is_active,
                t,
            )
            .when(g.sources.len() > 1, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(g.sources.len().to_string()),
                )
            })
            .child(chevron(t))
            .on_click(model_listener(model, move |this, _, _, cx| {
                this.open_plugin_location(&pid, cx);
            }))
        })
        .collect();

    let bookmarks: Vec<PinnedBookmark> = m.catalog().bookmarks().to_vec();
    let bookmark_rows = bookmarks.into_iter().enumerate().map(|(i, bm)| {
        let confirming = m.is_confirming_parts(&["rm-bm:", &bm.id]);
        let glyph = match &bm.uri {
            MediaUri::Local(_) => Icon::Bookmark,
            MediaUri::Plugin {
                plugin_id,
                source_id,
                ..
            } => m.plugin_source_icon(plugin_id, source_id),
            MediaUri::HttpUrl(_) => Icon::Link,
        };
        bookmark_card(model, i, bm, glyph, confirming, loc, t)
    });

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

    vstack(6.)
        .w_full()
        .child(section_label(loc.pick("位置", "Locations"), t))
        .child(
            vstack(2.)
                .w_full()
                .child(local_row)
                .children(bookmark_rows)
                .children(plugin_rows),
        )
        .child(actions_row)
}

/// 插件面板: plugins that publish a sidebar panel but have no sources.
fn panels_section(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> Option<Div> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let rows: Vec<Stateful<Div>> = m
        .visible_sidebar_panels()
        .into_iter()
        .filter(|(pid, _)| !m.plugin_has_sources(pid))
        .enumerate()
        .map(|(i, (pid, panel))| {
            let pid = pid.to_owned();
            let title = if panel.title.trim().is_empty() {
                pid.clone()
            } else {
                panel.title.clone()
            };
            home_row(("home-panel", i), Icon::Puzzle, title, false, t)
                .child(chevron(t))
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.show_browse_page(BrowsePage::PluginPanel(pid.clone()), cx);
                }))
        })
        .collect();
    (!rows.is_empty()).then(|| {
        vstack(6.)
            .w_full()
            .child(section_label(loc.pick("插件面板", "Plugin Panels"), t))
            .child(vstack(2.).w_full().children(rows))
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
                .child(section_label(loc.pick("继续观看", "Continue Watching"), t))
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
