//! 浏览 page home (继续观看, 位置, 插件面板) and the plugin panel page reached from it
//! or from a plugin location's settings gear.

use crate::ui::kit::IconSize;

use gpui::{
    App, Context, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder, px,
};
use iris_app::sidebar_pages::BrowseLocation;
use iris_app::{ActiveSource, SourceHealth};
use iris_core::bookmarks::PinnedBookmark;
use iris_core::library::{self, Kind};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;

use super::super::WindowShell;
use super::super::context_menu::ContextTarget;
use super::super::kit::list_row::{
    media_row_id, middle_ellipsis_title, row_action_icon, with_hover_actions,
};
use super::super::kit::{
    Button, ButtonSize, ButtonVariant, badge_pill, ellipsis_text, hbetween, hstack, icon,
    section_label, stable_element_id, stable_ui_hash, tip, vstack,
};
use super::super::state::{BrowsePage, BuiltinDialog, SettingsTab};
use super::super::views::model_listener;
use super::super::window_manager::WindowManager;
use crate::assets::Icon;
use crate::theme::{SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

const HOME_PAD: f32 = 10.;
const HOME_SECTION_GAP: f32 = 14.;
const PANEL_CRUMB_PAD_X: f32 = 3.;
const PANEL_HEADER_PAD_Y_COMPACT: f32 = 3.;
const MANAGE_ROW_GAP: f32 = 5.;
const HEALTH_DOT_SIZE: f32 = 6.;
const RECENT_SECTION_GAP: f32 = 6.;
const RECENT_EMPTY_PAD_X: f32 = 2.;
const RECENT_BADGE_MAX_W: f32 = 56.;
const RECENT_BADGE_PAD_X: f32 = 5.;
const RECENT_BADGE_PAD_Y: f32 = 1.;
const RECENT_ROW_PAD_X: f32 = 7.;
const RECENT_ROW_PAD_Y: f32 = 3.;
const RECENT_CARD_PAD: f32 = 3.;
const RECENT_CARD_GAP: f32 = 2.;
const BOOKMARK_PAD_Y: f32 = 2.;

// Dynamic home rows must keep their identity when a plugin/bookmark is inserted or removed.
// GPUI keeps pending pointer state by ElementId, so an index-only id can deliver a press meant
// for the previous row to whichever item moves into that slot after a rescan.
fn stable_home_row_id(prefix: &'static str, key: &str) -> gpui::ElementId {
    stable_element_id(prefix, key)
}

/// Formats `+ 添加 <Provider>` with proper CJK–ASCII word spacing (e.g. `+ 添加 WebDAV 远程存储`
/// vs `+ 添加百度网盘`).
pub(in crate::ui) fn format_add_provider_label(loc: UiLocale, provider_label: &str) -> String {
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

pub(super) fn render_browse_home(
    model: &Entity<WindowShell>,
    compact_header: bool,
    cx: &App,
) -> impl IntoElement {
    let t = ThemeTokens::of(cx);
    let privacy_mode = model.read(cx).settings().privacy_mode;
    let row_h = super::sidebar_chrome_metrics(compact_header).home_row_h;
    div()
        .id("sidebar-browse-home")
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .flex_none()
                .px(px(HOME_PAD))
                .pb(px(HOME_PAD))
                .flex()
                .flex_col()
                .gap(px(if compact_header {
                    SPACE_SM
                } else {
                    HOME_SECTION_GAP
                }))
                .when(!privacy_mode, |d| {
                    d.child(recent_history_section(model, t, cx))
                })
                .child(locations_section(model, row_h, t, cx))
                .children(panels_section(model, row_h, t, cx))
                .child(manage_plugins_row(model, t, cx)),
        )
}

/// 「首页 / 插件名 / 设置」 page showing one plugin's sidebar panel.
pub(super) fn render_plugin_panel_page(
    model: &Entity<WindowShell>,
    plugin_id: &str,
    compact_header: bool,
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
        .browsable_media_sources()
        .into_iter()
        .find(|s| s.plugin_id == plugin_id)
        .map(|s| s.plugin_name.to_owned())
        .or_else(|| {
            m.plugins()
                .sidebar_panels()
                .into_iter()
                .find(|(p, _)| *p == plugin_id)
                .map(|(_, panel)| panel.title.clone())
                .filter(|t| !t.trim().is_empty())
        })
        .unwrap_or_else(|| plugin_id.to_owned());
    let mut crumbs = hstack(SPACE_XS)
        .flex_1()
        .min_w_0()
        .when(!exclusive, |d| d.child(super::home_crumb(model, loc, t)));
    if has_sources {
        let pid = plugin_id.to_owned();
        crumbs = crumbs
            .child(
                div()
                    .id("sb-panel-crumb-plugin")
                    .min_w_0()
                    .px(px(PANEL_CRUMB_PAD_X))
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
        .min_h_0()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .flex_none()
                .px(px(HOME_PAD))
                .py(px(if compact_header {
                    PANEL_HEADER_PAD_Y_COMPACT
                } else {
                    RECENT_SECTION_GAP
                }))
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
    /// Opens one specific plugin source (e.g. a top-level WebDAV server in 位置).
    pub(in crate::ui) fn open_plugin_source(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        cx: &mut gpui::Context<Self>,
    ) {
        let browsing = matches!(
            self.catalog().active_source(),
            ActiveSource::Plugin(ps) if ps.plugin_id == plugin_id && ps.source_id == source_id
        );
        if browsing {
            self.show_browse_page(BrowsePage::Location, cx);
            return;
        }
        self.browse_plugin_source(plugin_id, source_id, None, None, None, cx);
    }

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
            .browsable_media_sources()
            .into_iter()
            .find(|s| s.plugin_id == plugin_id)
            .map(|s| s.id.to_owned());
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
                .px(px(RECENT_SECTION_GAP))
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(MANAGE_ROW_GAP))
                .rounded(t.radius_sm)
                .cursor_pointer()
                .text_size(t.text_xs)
                .text_color(t.text_muted)
                .hover(|s| s.bg(t.hover).text_color(t.text))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.open_settings_tab(Some(SettingsTab::Plugins), Some(w), cx);
                    this.reconcile_input_focus(w, cx);
                    this.notify_ui(cx);
                }))
                .child(icon(Icon::Settings, IconSize::Sm, t.text_dim, t))
                .child(
                    ellipsis_text(loc.pick("管理与发现插件", "Manage & Discover Plugins")).flex_1(),
                ),
        )
        .child(
            Button::compact_icon("sb-pl-reload", Icon::Refresh, t)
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
    row_h: f32,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .h(px(row_h))
        .px(px(SPACE_SM))
        .flex()
        .items_center()
        .gap(px(SPACE_SM))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .when(active, |d| d.bg(t.selected))
        .when(!active, |d| d.hover(|s| s.bg(t.hover)))
        .child(icon(
            glyph,
            IconSize::Sm,
            if active { t.accent } else { t.text_dim },
            t,
        ))
        .child(
            ellipsis_text(title)
                .flex_1()
                .text_size(t.text_sm)
                .text_color(if active { t.text } else { t.text_muted }),
        )
}

fn chevron(t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .text_size(t.text_md)
        .text_color(t.text_faint)
        .child("›")
}

/// 位置: local folder, pinned bookmarks, standalone remote servers (e.g. each WebDAV server),
/// and grouped entries for multi-tab source plugins.
fn locations_section(model: &Entity<WindowShell>, row_h: f32, t: ThemeTokens, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let active_source: Option<(String, String)> = match m.catalog().active_source() {
        ActiveSource::Plugin(ps) => Some((ps.plugin_id.clone(), ps.source_id.clone())),
        ActiveSource::Local | ActiveSource::Archive => None,
    };
    let local_title = m
        .catalog()
        .local_dir()
        .folder()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| loc.pick("本地文件夹", "Local Folder").to_owned());
    let local_row = home_row("home-loc-local", Icon::Folder, local_title, false, row_h, t)
        .child(chevron(t))
        .on_click(model_listener(model, |this, _, w, cx| {
            if this.catalog().local_dir().folder().is_some() {
                this.browse_local_source(cx);
                this.show_browse_page(BrowsePage::Location, cx);
            } else {
                this.open_folder(&super::super::actions::OpenFolder, w, cx);
            }
        }));

    let media_sources = m.plugins().browsable_media_sources();
    let locations = iris_app::sidebar_pages::browse_locations(&media_sources);
    let plugin_rows: Vec<Stateful<Div>> = locations
        .into_iter()
        .filter(|loc_item| m.app.plugin_surface_visible(loc_item.plugin_id()))
        .map(|loc_item| match loc_item {
            BrowseLocation::Standalone(source) => {
                let pid = source.plugin_id.to_owned();
                let sid = source.id.to_owned();
                let sname = source.name.to_owned();
                let configurable = source.configurable;
                let removable = source.removable;
                let glyph = super::super::plugin_runtime::source_icon_for_name(source.icon);
                let is_active = active_source
                    .as_ref()
                    .is_some_and(|(p, s)| p == source.plugin_id && s == source.id);
                let health_dot = m
                    .plugins()
                    .source_health(source.plugin_id, source.id)
                    .map(|h| {
                        let col = match h {
                            SourceHealth::Connected => super::super::plugin_ui::connected_green(t),
                            SourceHealth::Failed => t.danger,
                        };
                        div()
                            .flex_none()
                            .size(px(HEALTH_DOT_SIZE))
                            .rounded_full()
                            .bg(col)
                    });
                let pid_menu = pid.clone();
                let sid_menu = sid.clone();
                let sname_menu = sname.clone();
                home_row(
                    stable_home_row_id("home-loc-src", &format!("{pid}:{sid}")),
                    glyph,
                    sname,
                    is_active,
                    row_h,
                    t,
                )
                .children(health_dot)
                .child(chevron(t))
                .on_mouse_down(
                    MouseButton::Right,
                    model_listener(model, move |this, ev: &MouseDownEvent, w, cx| {
                        this.open_context_menu_at(
                            ev.position,
                            ContextTarget::PluginSource {
                                plugin_id: pid_menu.clone(),
                                source_id: sid_menu.clone(),
                                source_name: sname_menu.clone(),
                                configurable,
                                removable,
                            },
                            w,
                            cx,
                        );
                    }),
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.open_plugin_source(&pid, &sid, cx);
                }))
            }
            BrowseLocation::PluginGroup(g) => {
                let pid = g.plugin_id.to_owned();
                let glyph = super::super::plugin_runtime::source_icon_for_name(g.icon);
                let is_active = active_source
                    .as_ref()
                    .is_some_and(|(p, _)| p == g.plugin_id);
                home_row(
                    stable_home_row_id("home-loc-plugin", &pid),
                    glyph,
                    g.plugin_name.to_owned(),
                    is_active,
                    row_h,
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
            }
        })
        .collect();

    let bookmarks: Vec<PinnedBookmark> = m.catalog().bookmarks().to_vec();
    let bookmark_rows = bookmarks.into_iter().map(|bm| {
        let glyph = match &bm.uri {
            MediaUri::Local(_) | MediaUri::Archive { .. } => Icon::Bookmark,
            MediaUri::Plugin {
                plugin_id,
                source_id,
                ..
            } => m.plugin_source_icon(plugin_id, source_id),
            MediaUri::HttpUrl(_) => Icon::Link,
        };
        bookmark_card(model, m, bm, glyph, t)
    });

    let providers = m.plugins().source_providers();
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let single_provider = providers.len() == 1;
    let provider_buttons = providers.into_iter().map(|(pid, spec)| {
        let short_name = spec.display_short_name().to_owned();
        let cmd = spec.add_command_id;
        let label = format_add_provider_label(loc, &short_name);
        let add = Button::text(
            stable_home_row_id("src-provider-add", &pid),
            label,
            ButtonVariant::Secondary,
            ButtonSize::Sm,
            t,
        );
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let add = add.when(single_provider, |button| {
            let slot = m.chrome.probes.add_source.clone();
            button.relative().child(
                gpui::canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .inset_0()
                    .size_full(),
            )
        });
        add.on_click(model_listener(model, move |this, _, w, cx| {
            this.open_inline_source_add(&pid, &cmd, short_name.clone(), w, cx);
        }))
    });
    let actions_row = div()
        .w_full()
        .flex()
        .flex_wrap()
        .gap(px(RECENT_SECTION_GAP))
        .children(provider_buttons)
        .child(
            Button::text(
                "src-open-http",
                loc.pick("打开网络流 URL", "Open Network Stream"),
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
fn panels_section(
    model: &Entity<WindowShell>,
    row_h: f32,
    t: ThemeTokens,
    cx: &App,
) -> Option<Div> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let rows: Vec<Stateful<Div>> = m
        .visible_sidebar_panels()
        .into_iter()
        .filter(|(pid, _)| !m.plugin_has_sources(pid))
        .map(|(pid, panel)| {
            let pid = pid.to_owned();
            let title = if panel.title.trim().is_empty() {
                pid.clone()
            } else {
                panel.title.clone()
            };
            home_row(
                stable_home_row_id("home-panel", &pid),
                Icon::Puzzle,
                title,
                false,
                row_h,
                t,
            )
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
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(RECENT_SECTION_GAP))
        .child(icon(glyph, IconSize::Sm, t.accent, t))
        .child(
            ellipsis_text(title)
                .flex_1()
                .text_size(t.text_md)
                .text_color(t.text),
        )
}

// Browse and the empty viewport both show the first N entries in store order.
fn recent_row_matches(recent: &[MediaUri], index: usize, uri: &MediaUri, private: bool) -> bool {
    !private && recent.get(index) == Some(uri)
}

impl WindowShell {
    pub(in crate::ui) fn remove_recent_row(
        &mut self,
        index: usize,
        uri: &MediaUri,
        cx: &mut Context<Self>,
    ) -> bool {
        if !recent_row_matches(
            self.catalog().store().recent(),
            index,
            uri,
            self.settings().privacy_mode,
        ) || !self.app.remove_recent(uri)
        {
            return false;
        }
        let wid = self.window_id;
        cx.defer(move |cx| WindowManager::broadcast_store_sync(wid, cx));
        self.notify_ui(cx);
        true
    }
}

fn recent_row_actions(
    model: &Entity<WindowShell>,
    index: usize,
    uri: &MediaUri,
    has_progress: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> Div {
    let remove_uri = uri.clone();
    hstack(2.)
        .flex_none()
        .when(has_progress, |d| {
            let reset_uri = uri.clone();
            d.child(
                row_action_icon("src-recent-reset", Icon::Refresh, false, true, t)
                    .tooltip(tip(loc.pick("重置播放进度", "Reset Progress"), None))
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        cx.stop_propagation();
                        let store = this.catalog().store();
                        if !recent_row_matches(
                            store.recent(),
                            index,
                            &reset_uri,
                            this.settings().privacy_mode,
                        ) || store.watched_ratio(&reset_uri).is_none()
                        {
                            return;
                        }
                        this.reset_item_progress(&reset_uri, cx);
                    })),
            )
        })
        .child(
            row_action_icon("src-recent-rm", Icon::Close, false, true, t)
                .tooltip(tip(loc.pick("从最近播放移除", "Remove from Recent"), None))
                .on_click(model_listener(model, move |this, _, _, cx| {
                    cx.stop_propagation();
                    if this.remove_recent_row(index, &remove_uri, cx) {
                        this.show_toast(
                            this.ui_locale()
                                .pick("已从最近播放移除", "Removed from recent"),
                            cx,
                        );
                    }
                })),
        )
}

struct RecentHeaderState {
    collapsed: bool,
    count: usize,
    confirm_prune: bool,
    confirm_clear: bool,
}

fn format_prune_toast(loc: UiLocale, pruned: usize) -> String {
    if pruned == 0 {
        return loc
            .pick(
                "未发现失效的本地媒体记录",
                "No missing local media records found",
            )
            .to_owned();
    }
    match loc {
        UiLocale::ZhHans => format!("已清理 {pruned} 条失效的本地媒体记录"),
        UiLocale::En => format!("Pruned {pruned} missing local record(s)"),
    }
}

fn render_recent_history_header(
    model: &Entity<WindowShell>,
    state: RecentHeaderState,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let RecentHeaderState {
        collapsed,
        count,
        confirm_prune,
        confirm_clear,
    } = state;
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(RECENT_SECTION_GAP))
        .child(
            div()
                .id("src-recent-toggle")
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(RECENT_SECTION_GAP))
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
                    this.notify_ui(cx);
                })),
        )
        .when(count > 0 && !collapsed, |d| {
            d.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(RECENT_SECTION_GAP))
                    .child(
                        div()
                            .id("src-recent-prune")
                            .whitespace_nowrap()
                            .px(px(SPACE_XS))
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
                                if !this.confirm_destructive("prune-missing", cx) {
                                    return;
                                }
                                let loc = this.ui_locale();
                                let pruned = this.app.prune_missing_local_records();
                                if pruned > 0 {
                                    let wid = this.window_id;
                                    cx.defer(move |cx| {
                                        WindowManager::broadcast_store_sync(wid, cx);
                                    });
                                }
                                this.notify_ui(cx);
                                this.show_toast(format_prune_toast(loc, pruned), cx);
                            })),
                    )
                    .child(
                        div()
                            .id("src-recent-clear")
                            .whitespace_nowrap()
                            .px(px(SPACE_XS))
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
                                    this.clear_recent_and_os_history(cx);
                                }
                            })),
                    ),
            )
        })
}

struct RecentRowCtx<'a> {
    m: &'a WindowShell,
    cur_uri: Option<&'a MediaUri>,
    mono_font: &'a SharedString,
    loc: UiLocale,
    t: ThemeTokens,
}

fn render_recent_history_row(
    model: &Entity<WindowShell>,
    ctx: &RecentRowCtx<'_>,
    index: usize,
    item: iris_app::BrowseRecentItem,
) -> Stateful<Div> {
    let m = ctx.m;
    let loc = ctx.loc;
    let t = ctx.t;
    let uri = item.uri;
    let stored_title = item.title;
    let label = SharedString::from(item.display_name);
    let progress = item.progress_ratio;
    let is_current = ctx.cur_uri == Some(&uri);
    let setup = match &uri {
        MediaUri::Plugin { plugin_id, .. } => m.plugins().source_setup_action(plugin_id),
        _ => None,
    };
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
        MediaUri::Archive { archive, entry } => {
            let k = library::kind_of(std::path::Path::new(entry));
            let g = match k {
                Some(Kind::Video) => Icon::Video,
                Some(Kind::Photo) => Icon::Photo,
                Some(Kind::Audio) => Icon::Music,
                None => Icon::Folder,
            };
            let ext = if archive
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("cbz"))
            {
                "CBZ"
            } else {
                "ZIP"
            };
            (g, k, Some(SharedString::from(ext)), false)
        }
        MediaUri::Plugin {
            plugin_id,
            source_id,
            ..
        } => (
            m.plugin_source_icon(plugin_id, source_id),
            Some(Kind::Video),
            Some(
                setup
                    .map(SharedString::from)
                    .unwrap_or_else(|| m.plugin_source_badge(plugin_id, source_id)),
            ),
            true,
        ),
        MediaUri::HttpUrl(_) => (Icon::Link, Some(Kind::Video), Some("URL".into()), true),
    };
    let pct_label = progress
        .filter(|r| r.is_finite() && *r > 0.01)
        .map(|r| format!("{}%", (r.clamp(0., 1.) * 100.).round() as u32));
    let uri_menu = uri.clone();
    let has_stored_progress = m.catalog().store().watched_ratio(&uri).is_some();
    let actions = recent_row_actions(model, index, &uri, has_stored_progress, loc, t);
    let metadata = (pct_label.is_some() || badge.is_some()).then(|| {
        hstack(SPACE_XS)
            .flex_none()
            .when_some(pct_label, |d, pct| {
                d.child(
                    div()
                        .whitespace_nowrap()
                        .font_family(ctx.mono_font.clone())
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(pct),
                )
            })
            .when_some(badge, |d, b| {
                d.child(
                    div()
                        .max_w(px(RECENT_BADGE_MAX_W))
                        .min_w_0()
                        .px(px(RECENT_BADGE_PAD_X))
                        .py(px(RECENT_BADGE_PAD_Y))
                        .flex()
                        .items_center()
                        .rounded(t.radius_sm)
                        .border_1()
                        .border_color(t.line)
                        .bg(t.window_bg)
                        .child(
                            ellipsis_text(b)
                                .font_family(ctx.mono_font.clone())
                                .text_size(t.text_xs)
                                .text_color(t.text_dim),
                        ),
                )
            })
    });
    let row = div()
        .id(media_row_id("src-recent-row", &uri))
        .w_full()
        .min_h(t.row_h)
        .px(px(RECENT_ROW_PAD_X))
        .py(px(RECENT_ROW_PAD_Y))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(RECENT_SECTION_GAP))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .when(is_current, |d| d.bg(t.selected))
        .when(!is_current, |d| d.hover(|s| s.bg(t.hover)))
        .child(icon(
            glyph,
            IconSize::Sm,
            if is_current || remote {
                t.accent
            } else {
                t.text_faint
            },
            t,
        ));
    with_hover_actions(
        row,
        RECENT_SECTION_GAP,
        || {
            middle_ellipsis_title(label.clone(), t.text_sm).text_color(if is_current {
                t.text
            } else {
                t.text_muted
            })
        },
        metadata,
        actions,
    )
    .on_mouse_down(
        MouseButton::Right,
        model_listener(model, move |this, ev: &MouseDownEvent, w, cx| {
            this.open_context_menu_at(
                ev.position,
                ContextTarget::Media {
                    uri: uri_menu.clone(),
                    catalog_row: None,
                    title: label.to_string(),
                    kind,
                    folder_id: None,
                },
                w,
                cx,
            );
        }),
    )
    .when(setup.is_some(), |row| {
        row.tooltip(tip(loc.pick("管理插件", "Manage plugins"), None))
    })
    .on_click(model_listener(model, move |this, _, w, cx| {
        if setup.is_some()
            && let MediaUri::Plugin { plugin_id, .. } = &uri
        {
            this.open_recent_plugin_settings(plugin_id, w, cx);
            return;
        }
        let wid = this.window_id;
        let target_uri = uri.clone();
        let target_title = stored_title.clone();
        this.dismiss_floating_sidebar_if_open(cx);
        cx.defer(move |cx| {
            WindowManager::route_open_media_uri_from_window(
                wid,
                iris_app::OpenOrigin::InAppExplicit,
                target_uri,
                target_title,
                cx,
            );
        });
        this.notify_ui(cx);
    }))
}

/// Collapsible 20-item Recent History drawer (expanded by default; destructive actions hidden when collapsed).
fn recent_history_section(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let collapsed = m.catalog_ui.recent_history_collapsed;
    let recents = m.app.browse_home_recent_items(20);
    let count = recents.len();
    let header = render_recent_history_header(
        model,
        RecentHeaderState {
            collapsed,
            count,
            confirm_prune: !collapsed && count > 0 && m.is_confirming("prune-missing"),
            confirm_clear: !collapsed && count > 0 && m.is_confirming("clear-recent"),
        },
        loc,
        t,
        cx,
    );

    let sec = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(RECENT_SECTION_GAP))
        .child(header);
    if collapsed {
        return sec;
    }
    if count == 0 {
        return sec.child(
            div()
                .px(px(RECENT_EMPTY_PAD_X))
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child(loc.pick(
                    "播放过的本地媒体、网络流与远程条目会记录在此处（最多 20 条）",
                    "Recently played local files, streams, and remote items appear here (up to 20).",
                )),
        );
    }

    let cur_uri = m.playback_view().current_media_uri();
    let mono_font = ThemeFonts::of(cx).mono;
    let row_ctx = RecentRowCtx {
        m,
        cur_uri: cur_uri.as_ref(),
        mono_font: &mono_font,
        loc,
        t,
    };
    let rows = recents
        .into_iter()
        .enumerate()
        .map(|(i, item)| render_recent_history_row(model, &row_ctx, i, item));

    sec.child(
        vstack(RECENT_CARD_GAP)
            .w_full()
            .p(px(RECENT_CARD_PAD))
            .rounded(t.radius_md)
            .bg(t.card_bg)
            .border_1()
            .border_color(t.line)
            .children(rows),
    )
}

// A peer can reuse a bookmark ID during the confirmation window. Keep the
// pending press and confirmation tied to the same record without exposing its URL.
fn bookmark_removal_key(bm: &PinnedBookmark) -> String {
    format!("rm-bm:{}", stable_ui_hash(bm))
}

fn bookmark_card(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    bm: PinnedBookmark,
    glyph: Icon,
    t: ThemeTokens,
) -> Stateful<Div> {
    let loc = m.ui_locale();
    let confirm_key = bookmark_removal_key(&bm);
    let confirming = m.is_confirming(&confirm_key);
    let row_id = stable_home_row_id("bm-card", &confirm_key);
    let remove_id = stable_home_row_id("bm-del", &confirm_key);
    let target = bm.clone();
    let on_remove = model_listener(model, move |this, _, _, cx| {
        if this.confirm_destructive(confirm_key.clone(), cx) {
            this.remove_bookmark(&target, cx);
        }
    });
    let remove_el = if confirming {
        Button::text(
            remove_id.clone(),
            loc.pick("确认移除", "Confirm"),
            ButtonVariant::Danger,
            ButtonSize::Xs,
            t,
        )
        .on_click_in_row(on_remove)
    } else {
        Button::compact_icon(remove_id, Icon::Close, t)
            .tooltip(tip(loc.pick("移除书签", "Remove Bookmark"), None))
            .stop_mouse_down(MouseButton::Left)
            .on_click_in_row(on_remove)
    };
    let title = bm.name.clone();
    div()
        .id(row_id)
        .w_full()
        .min_h(t.row_h)
        .px(px(SPACE_SM))
        .py(px(BOOKMARK_PAD_Y))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(RECENT_SECTION_GAP))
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

    use super::{format_add_provider_label, recent_row_matches};
    use iris_core::media_uri::MediaUri;

    #[test]
    fn bookmark_removal_confirmation_does_not_follow_a_reused_id() {
        use super::{PinnedBookmark, bookmark_removal_key};
        use crate::ui::state::OverlayState;
        use std::time::{Duration, Instant};

        let original = PinnedBookmark {
            id: "bm-1".into(),
            name: "Live".into(),
            uri: MediaUri::HttpUrl("https://example.org/first".into()),
            folder_id: None,
        };
        let replacement = PinnedBookmark {
            uri: MediaUri::HttpUrl("https://example.org/second".into()),
            ..original.clone()
        };
        let mut pending = OverlayState::default();
        let now = Instant::now();
        let ttl = Duration::from_secs(3);
        assert!(!pending.confirm_or_arm(bookmark_removal_key(&original), now, ttl));
        assert!(!pending.is_confirming(&bookmark_removal_key(&replacement), now));
        assert!(!pending.confirm_or_arm(bookmark_removal_key(&replacement), now, ttl));
        assert!(pending.confirm_or_arm(bookmark_removal_key(&replacement), now, ttl));
    }

    #[test]
    fn recent_actions_reject_replacements_and_privacy_changes() {
        let item = |source_id: &str| MediaUri::Plugin {
            plugin_id: "test".into(),
            source_id: source_id.into(),
            entry_id: "same-entry".into(),
        };
        let first = item("first");
        let mut recent = vec![first.clone(), item("second")];
        assert!(recent_row_matches(&recent, 0, &first, false));
        assert!(!recent_row_matches(&recent, 0, &first, true));
        recent.swap(0, 1);
        assert!(!recent_row_matches(&recent, 0, &first, false));
        assert!(recent_row_matches(&recent, 1, &first, false));
        recent.remove(0);
        assert!(!recent_row_matches(&recent, 1, &first, false));
        assert!(recent_row_matches(&recent, 0, &first, false));
    }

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

    #[test]
    fn dynamic_home_row_ids_follow_stable_keys_instead_of_positions() {
        let first = super::stable_home_row_id("home-loc-src", "plugin:source-a");
        let same = super::stable_home_row_id("home-loc-src", "plugin:source-a");
        let moved = super::stable_home_row_id("home-loc-src", "plugin:source-b");
        let other_kind = super::stable_home_row_id("home-panel", "plugin:source-a");
        assert_eq!(first, same);
        assert_ne!(first, moved);
        assert_ne!(first, other_kind);
    }
}
