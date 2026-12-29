//! 浏览 page home (继续观看, 位置, 插件面板) and the plugin panel page reached from it
//! or from a plugin location's settings gear.

use super::menu::{self, Menu};
use crate::ui::kit::IconSize;
use gpui::{StyledImage, relative};
use iris_core::library::Kind;

use gpui::{
    App, Context, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder, px,
};
use iris_app::sidebar_pages::BrowseLocation;
use iris_app::{ActiveSource, SourceHealth};
use iris_core::bookmarks::PinnedBookmark;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;

use super::super::WindowShell;
use super::super::context_menu::ContextTarget;
use super::super::dialogs::confirm::HistoryOrigin;
use super::super::kit::list_row::{media_row_id, middle_ellipsis_title};
use super::super::kit::{
    Button, ButtonSize, ButtonVariant, ellipsis_text, hbetween, hstack, icon, section_label,
    stable_element_id, stable_ui_hash, text_label, tip, vstack,
};
use super::super::state::{BrowsePage, BuiltinDialog, SettingsTab};
use super::super::views::model_listener;
use super::super::window_manager::WindowManager;
use crate::assets::Icon;
use crate::theme::{SPACE_SM, SPACE_XS, ThemeTokens};

const HOME_PAD: f32 = 10.;
const HOME_SECTION_GAP: f32 = 14.;
const PANEL_CRUMB_PAD_X: f32 = 3.;
const PANEL_HEADER_PAD_Y_COMPACT: f32 = 3.;
const RECENT_SECTION_GAP: f32 = 6.;
const PREVIEW_ITEMS: usize = 3;

// Keep expanded history opt-in. New activity must not hide the location list on entry.
fn recent_limit(count: usize, all: bool) -> usize {
    if all { count } else { count.min(PREVIEW_ITEMS) }
}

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
                .child(locations_section(model, row_h, t, cx)),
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
                .window()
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
                        this.open_plugin_location(&pid, None, cx);
                    })),
            )
            .child(text_label("/", t.text_xs, t.text_faint))
            .child(text_label(loc.pick("设置", "Settings"), t.text_sm, t.text));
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
    /// Opens a source, defaulting to this plugin’s active location or its first source.
    pub(in crate::ui) fn open_plugin_location(
        &mut self,
        plugin_id: &str,
        source_id: Option<&str>,
        cx: &mut gpui::Context<Self>,
    ) {
        if let ActiveSource::Plugin(ps) = self.catalog().active_source()
            && ps.plugin_id == plugin_id
            && source_id.is_none_or(|id| ps.source_id == id)
        {
            // Return from Favorites without reopening the current folder at its root.
            if self.catalog().visible_source().is_none() {
                self.select_directory_filter(iris_core::catalog::MediaFilter::All, cx);
            }
            self.show_browse_page(BrowsePage::Location, cx);
        } else if let Some(sid) = source_id {
            self.browse_plugin_source(plugin_id, sid, None, cx);
        } else if let Some(sid) = self
            .plugins()
            .browsable_media_sources()
            .into_iter()
            .find(|s| s.plugin_id == plugin_id)
            .map(|s| s.id.to_owned())
        {
            self.browse_plugin_source(plugin_id, &sid, None, cx);
        }
    }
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
    text_label("›", t.text_md, t.text_faint).flex_none()
}

/// 位置: local folder, pinned bookmarks, standalone remote servers (e.g. each WebDAV server),
/// and grouped entries for multi-tab source plugins.
fn locations_section(model: &Entity<WindowShell>, row_h: f32, t: ThemeTokens, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let active_source = m.catalog().visible_plugin_source();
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
                this.open_folder(w, cx);
            }
        }));

    let media_sources = m.plugins().browsable_media_sources();
    let locations = iris_app::sidebar_pages::browse_locations(&media_sources);
    let mut standalone = Vec::new();
    let mut groups = Vec::new();
    for location in locations
        .into_iter()
        .filter(|item| m.app.plugin_surface_visible(item.plugin_id()))
    {
        match location {
            BrowseLocation::Standalone(source) => {
                let pid = source.plugin_id.to_owned();
                let sid = source.id.to_owned();
                let sname = source.name.to_owned();
                let configurable = source.configurable;
                let removable = source.removable;
                let glyph = super::super::plugin_runtime::source_icon_for_name(source.icon);
                let is_active = active_source.is_some_and(|ps| {
                    ps.plugin_id == source.plugin_id && ps.source_id == source.id
                });
                let failed = m.plugins().source_health(source.plugin_id, source.id)
                    == Some(SourceHealth::Failed);
                let pid_menu = pid.clone();
                let sid_menu = sid.clone();
                let sname_menu = sname.clone();
                standalone.push(
                    home_row(
                        stable_home_row_id("home-loc-src", &format!("{pid}:{sid}")),
                        glyph,
                        sname,
                        is_active,
                        row_h,
                        t,
                    )
                    .when(failed, |d| {
                        d.child(text_label(
                            loc.pick("连接失败", "Offline"),
                            t.text_xs,
                            t.danger,
                        ))
                    })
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
                        this.open_plugin_location(&pid, Some(&sid), cx);
                    })),
                );
            }
            BrowseLocation::PluginGroup(g) => {
                let pid = g.plugin_id.to_owned();
                let glyph = super::super::plugin_runtime::source_icon_for_name(g.icon);
                let is_active = active_source.is_some_and(|ps| ps.plugin_id == g.plugin_id);
                groups.push(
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
                            text_label(g.sources.len().to_string(), t.text_xs, t.text_faint)
                                .flex_none(),
                        )
                    })
                    .child(chevron(t))
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        this.open_plugin_location(&pid, None, cx);
                    })),
                );
            }
        }
    }

    let bookmarks: Vec<PinnedBookmark> = m.catalog().bookmarks().to_vec();
    let bookmark_rows = bookmarks.into_iter().map(|bm| {
        let disp = m.classify_media_uri(&bm.uri);
        let glyph = if disp.remote {
            disp.glyph
        } else {
            Icon::Bookmark
        };
        bookmark_card(model, bm, glyph, row_h, t, cx)
    });

    let providers = m.plugins().window().source_providers();
    let add = Button::compact_icon("locations-add", Icon::Plus, t)
        .tooltip(tip(loc.pick("添加位置", "Add Location"), None));
    let add = menu::popup(model, Menu::Add, add, cx, || {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let single = providers.len() == 1;
        let provider_buttons = providers.into_iter().map(|(pid, spec)| {
            let short_name = spec.display_short_name().to_owned();
            let cmd = spec.add_command_id;
            let label = format_add_provider_label(loc, &short_name);
            let add = menu::item(stable_home_row_id("src-provider-add", &pid), label, t);
            let add = add.on_click(model_listener(model, move |this, _, w, cx| {
                this.panels.menu = None;
                this.open_inline_source_add(&pid, &cmd, short_name.clone(), w, cx);
            }));
            #[cfg(any(debug_assertions, feature = "devtools"))]
            if single {
                return crate::ui::controls::anchor_wrap(m.chrome.probes.provider.clone(), add)
                    .into_any_element();
            }
            add
        });
        vstack(0.)
            .child(
                menu::item(
                    "src-open-folder",
                    loc.pick("打开文件夹…", "Open Folder…"),
                    t,
                )
                .on_click(model_listener(model, |s, _, w, cx| s.open_folder(w, cx))),
            )
            .child(
                menu::item("src-open-http", loc.pick("打开网址…", "Open URL…"), t).on_click(
                    model_listener(model, |s, _, w, cx| {
                        s.open_builtin_dialog(BuiltinDialog::OpenUrl, w, cx)
                    }),
                ),
            )
            .children(provider_buttons)
    });
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let add = crate::ui::controls::anchor_wrap(m.chrome.probes.add_source.clone(), add);
    let rows: Vec<Stateful<Div>> = m
        .visible_sidebar_panels()
        .filter(|(pid, _, _)| !m.plugin_has_sources(pid))
        .map(|(pid, panel, _)| {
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
    let has_folder = m.catalog().local_dir().folder().is_some();
    let first_use = !has_folder
        && standalone.is_empty()
        && m.catalog().bookmarks().is_empty()
        && (m.settings().privacy_mode || m.catalog().store().recent().is_empty());
    let locations = vstack(2.)
        .w_full()
        .child(
            hbetween(6.)
                .w_full()
                .child(section_label(loc.pick("位置", "Locations"), t))
                .child(add),
        )
        .when(has_folder, |d| d.child(local_row))
        .children(bookmark_rows)
        .children(standalone)
        .when(first_use, |d| {
            d.child(
                Button::text(
                    "home-open",
                    loc.pick("打开文件…", "Open File…"),
                    ButtonVariant::Primary,
                    ButtonSize::Sm,
                    t,
                )
                .on_click(model_listener(model, |s, _, w, cx| s.open_file(w, cx))),
            )
        });
    let sources = vstack(2.)
        .w_full()
        .child(
            hbetween(6.)
                .w_full()
                .child(section_label(loc.pick("来源", "Sources"), t))
                .child(
                    Button::compact_icon("sb-pl-manage", Icon::Settings, t)
                        .tooltip(tip(
                            loc.pick("管理与发现插件", "Manage & Discover Plugins"),
                            None,
                        ))
                        .on_click(model_listener(model, |s, _, w, cx| {
                            s.open_settings_tab(Some(SettingsTab::Plugins), Some(w), cx);
                            s.reconcile_input_focus(w, cx);
                            s.notify_ui(cx);
                        })),
                ),
        )
        .children(groups)
        .children(rows);
    vstack(HOME_SECTION_GAP)
        .w_full()
        .child(locations)
        .child(sources)
}

// Browse and the empty viewport both show the first N entries in store order.
fn recent_row_matches(recent: &[MediaUri], index: usize, uri: &MediaUri, private: bool) -> bool {
    !private && recent.get(index) == Some(uri)
}

impl WindowShell {
    /// The Files menu may be docked, floating or in a companion window.
    /// Only the separate Settings window can clear history while private.
    pub(in crate::ui) fn history_origin(&self, epoch: u64, window: &gpui::Window) -> HistoryOrigin {
        if self.is_settings_window(window) {
            HistoryOrigin::Settings(epoch)
        } else {
            HistoryOrigin::Sidebar(epoch)
        }
    }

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
        ) || !self.app.catalog_mut().remove_recent(uri)
        {
            return false;
        }
        let wid = self.window_id;
        cx.defer(move |cx| WindowManager::broadcast_store_sync(wid, cx));
        self.notify_ui(cx);
        true
    }
}

fn recent_row(
    model: &Entity<WindowShell>,
    index: usize,
    item: iris_app::BrowseRecentItem,
    missing: &mut Vec<MediaUri>,
    videos: &mut Vec<std::path::PathBuf>,
    cx: &App,
) -> Stateful<Div> {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let loc = m.ui_locale();
    let uri = item.uri;
    let stored_title = item.title;
    let label = SharedString::from(item.display_name);
    let disp = m.classify_media_uri(&uri);
    let setup = disp.setup;
    let current = m.playback_view().current_media_uri().as_ref() == Some(&uri);
    let progress = if current {
        super::playback_ratio(m).or(item.progress_ratio)
    } else {
        item.progress_ratio
    };
    let thumb = match &uri {
        MediaUri::Local(path)
            if disp.kind == Some(Kind::Video)
                && !iris_core::library::is_slow_network_path(path) =>
        {
            let img = m.cached_local_video_thumbnail(path);
            if img.is_none() && m.needs_local_video_thumbnail(path) {
                videos.push(path.clone());
            }
            img
        }
        MediaUri::Plugin { .. } => {
            let img = m.cached_plugin_thumbnail(&uri);
            if img.is_none() && m.needs_plugin_thumbnail(&uri) {
                missing.push(uri.clone());
            }
            img
        }
        _ => None,
    };
    let cover = div()
        .relative()
        .w(px(56.))
        .h(px(32.))
        .rounded(t.radius_sm)
        .overflow_hidden()
        .flex_none()
        .bg(t.card_bg)
        .flex()
        .items_center()
        .justify_center()
        .map(|d| match thumb {
            Some(image) => d.child(
                gpui::img(image)
                    .size_full()
                    .object_fit(gpui::ObjectFit::Cover),
            ),
            None => d.child(icon(disp.glyph, IconSize::Sm, t.text_dim, t)),
        })
        .when_some(progress.filter(|r| r.is_finite() && *r > 0.), |d, r| {
            d.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w(relative(r.clamp(0., 1.)))
                    .h(px(2.))
                    .bg(t.accent),
            )
        });
    let kind = Menu::Recent(stable_ui_hash(&uri));
    let more = menu::popup(
        model,
        kind,
        Button::compact_icon(stable_element_id("recent-more", &uri), Icon::More, t)
            .tooltip(tip(loc.pick("更多", "More"), None)),
        cx,
        || {
            let reset_uri = uri.clone();
            let remove_uri = uri.clone();
            let menu_uri = uri.clone();
            let title = label.to_string();
            let media_kind = disp.kind;
            vstack(0.)
                .when(m.catalog().store().watched_ratio(&uri).is_some(), |d| {
                    d.child(
                        menu::item(
                            "src-recent-reset",
                            loc.pick("重置播放进度", "Reset Progress"),
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |s, _, _, cx| {
                                let store = s.catalog().store();
                                if recent_row_matches(
                                    store.recent(),
                                    index,
                                    &reset_uri,
                                    s.settings().privacy_mode,
                                ) && store.watched_ratio(&reset_uri).is_some()
                                {
                                    s.reset_item_progress(&reset_uri, cx);
                                }
                            },
                        )),
                    )
                })
                .child(
                    menu::item(
                        "src-recent-rm",
                        loc.pick("从最近播放移除", "Remove from Recent"),
                        t,
                    )
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        if s.remove_recent_row(index, &remove_uri, cx) {
                            s.show_toast(loc.pick("已从最近播放移除", "Removed from Recent"), cx);
                        }
                    })),
                )
                .child(
                    menu::item(
                        "src-recent-actions",
                        loc.pick("媒体操作…", "Media Actions…"),
                        t,
                    )
                    .on_left_down(model_listener(
                        model,
                        move |s, ev: &MouseDownEvent, w, cx| {
                            if recent_row_matches(
                                s.catalog().store().recent(),
                                index,
                                &menu_uri,
                                s.settings().privacy_mode,
                            ) {
                                s.panels.menu = None;
                                s.open_context_menu_at(
                                    ev.position,
                                    ContextTarget::Media {
                                        uri: menu_uri.clone(),
                                        catalog_row: None,
                                        title: title.clone(),
                                        kind: media_kind,
                                        folder_id: None,
                                    },
                                    w,
                                    cx,
                                );
                            }
                        },
                    )),
                )
        },
    );
    let menu_uri = uri.clone();
    div()
        .id(media_row_id("src-recent-row", &uri))
        .group("recent-item")
        .w_full()
        .h(px(44.))
        .px(px(4.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .when(current, |d| d.bg(t.selected))
        .hover(|s| s.bg(t.hover))
        .child(cover)
        .child(
            middle_ellipsis_title(label, t.text_sm).text_color(if current {
                t.accent
            } else {
                t.text
            }),
        )
        .when_some(progress.filter(|r| r.is_finite() && *r > 0.), |d, r| {
            d.child(text_label(
                format!("{:.0}%", r.clamp(0., 1.) * 100.),
                t.text_xs,
                t.text_dim,
            ))
        })
        .child(more.when(m.panels.menu != Some(kind), |d| {
            d.invisible().group_hover("recent-item", |s| s.visible())
        }))
        .on_mouse_down(
            MouseButton::Right,
            model_listener(model, move |s, _, w, cx| {
                if recent_row_matches(
                    s.catalog().store().recent(),
                    index,
                    &menu_uri,
                    s.settings().privacy_mode,
                ) {
                    s.show_sidebar_menu(kind, w, cx);
                }
            }),
        )
        .when(setup.is_some(), |row| {
            row.tooltip(tip(loc.pick("管理插件", "Manage plugins"), None))
        })
        .on_click(model_listener(model, move |this, _, w, cx| {
            if !recent_row_matches(
                this.catalog().store().recent(),
                index,
                &uri,
                this.settings().privacy_mode,
            ) {
                return;
            }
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

fn recent_history_section(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let count = m.catalog().store().recent().len();
    let expanded = m.panels.all_recent;
    let shown = recent_limit(count, expanded);
    let recents = m.app.browse_home_recent_items(shown);
    let mut missing = Vec::new();
    let mut videos = Vec::new();
    let rows = recents
        .into_iter()
        .enumerate()
        .map(|(i, item)| recent_row(model, i, item, &mut missing, &mut videos, cx))
        .collect::<Vec<_>>();
    let mut section = vstack(2.)
        .w_full()
        .pt(px(6.))
        .child(
            hbetween(6.)
                .w_full()
                .min_h(t.control_h_sm)
                .child(section_label(loc.pick("继续观看", "Continue Watching"), t))
                .when(count > PREVIEW_ITEMS, |d| {
                    d.child(
                        Button::ghost("recent-expand", t)
                            .child(text_label(
                                if expanded {
                                    loc.pick("收起", "Show Less").to_owned()
                                } else {
                                    format!("{} ({count})", loc.pick("查看全部", "Show All"))
                                },
                                t.text_xs,
                                t.accent,
                            ))
                            .on_click(model_listener(model, move |s, _, _, cx| {
                                s.panels.all_recent = !expanded;
                                s.notify_ui(cx);
                            })),
                    )
                }),
        )
        .children(rows)
        .when(count == 0, |d| {
            d.child(text_label(
                loc.pick("暂无播放记录", "Nothing played yet"),
                t.text_sm,
                t.text_dim,
            ))
        });
    if !videos.is_empty() || !missing.is_empty() {
        let pending = (!videos.is_empty()).then(|| m.video_preview.defer_thumbnails(videos));
        let epoch = m.app.privacy_epoch();
        let weak = model.downgrade();
        section = section.child(
            gpui::canvas(
                move |_, _, cx| {
                    if let Some(model) = weak.upgrade()
                        && model.read(cx).app.privacy_epoch() == epoch
                    {
                        super::files::schedule_files_list_followups(
                            &model, missing, pending, None, cx,
                        );
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size(px(1.)),
        );
    }
    section
}

fn bookmark_card(
    model: &Entity<WindowShell>,
    bm: PinnedBookmark,
    glyph: Icon,
    row_h: f32,
    t: ThemeTokens,
    cx: &App,
) -> Stateful<Div> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let kind = Menu::Bookmark(stable_ui_hash(&bm));
    let target = bm.clone();
    let menu = menu::popup(
        model,
        kind,
        Button::compact_icon(stable_element_id("bm-options", &bm), Icon::More, t)
            .tooltip(tip(loc.pick("书签操作", "Bookmark Actions"), None)),
        cx,
        || {
            vstack(0.).child(
                menu::item(
                    stable_element_id("bm-del", &target),
                    loc.pick("移除书签", "Remove Bookmark"),
                    t,
                )
                .text_color(t.danger)
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.remove_bookmark(&target, cx)
                })),
            )
        },
    );
    home_row(
        stable_element_id("bm-card", &bm),
        glyph,
        bm.name.clone(),
        false,
        row_h,
        t,
    )
    .group("bookmark-item")
    .child(menu.when(m.panels.menu != Some(kind), |d| {
        d.invisible().group_hover("bookmark-item", |s| s.visible())
    }))
    .on_mouse_down(
        MouseButton::Right,
        model_listener(model, move |s, _, w, cx| s.show_sidebar_menu(kind, w, cx)),
    )
    .on_click(model_listener(model, move |s, _, _, cx| {
        if s.catalog().bookmarks().contains(&bm) {
            s.open_bookmark(&bm, cx);
        }
    }))
}

#[cfg(test)]
mod tests {
    use iris_core::locale::UiLocale;

    use super::{format_add_provider_label, recent_row_matches};
    use iris_core::media_uri::MediaUri;

    #[test]
    fn recent_preview_expands_to_the_whole_history() {
        assert_eq!(super::recent_limit(2, false), 2);
        assert_eq!(super::recent_limit(12, false), 3);
        assert_eq!(super::recent_limit(12, true), 12);
    }

    #[test]
    fn bookmark_menu_identity_does_not_follow_a_reused_id() {
        use super::{PinnedBookmark, stable_ui_hash};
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
        assert_ne!(stable_ui_hash(&original), stable_ui_hash(&replacement));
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
