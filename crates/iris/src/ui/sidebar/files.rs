//! Unified `Files` sidebar view: 3-variant [`iris_app::DirRow`] (`Up`, `Item(CatalogItem)`, `LoadMore`)
//! driving local directories, `MediaSource` plugins, and favorites without render mutations.

use crate::ui::kit::IconSize;
use std::ops::Range;
use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, Div, ElementId, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder, px, svg, uniform_list,
};
use iris_api::v2::source::SourceEntry;
use iris_app::sidebar_pages::is_standalone_location_source;
use iris_app::{
    ActiveSource, DirRow, PluginSourceView, SourceError, SourceErrorKind, SourceHealth, UiLocale,
};
use iris_core::catalog::{CatalogItem, CatalogItemKind, MediaFilter};
use iris_core::library::{self, Kind};
use iris_core::media_uri::MediaUri;
use iris_core::player::format_time;
use iris_core::settings::SidebarRowDensity;

use super::super::actions::{OpenFile, OpenFolder};
use super::super::context_menu::{ContextMenu, ContextTarget};
use super::super::kit::list_row::{
    MediaRowSpec, folder_row, interactive_scrollbar, media_row, media_row_id, row_action_icon,
    sidebar_row_height, with_kb_focus_ring,
};
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{
    Button, ButtonSize, ButtonVariant, badge_pill, bordered_button, ellipsis_text, hbetween,
    hstack, icon, section_label, tip, vstack,
};
use super::super::nav::ListCursor;
use super::super::plugin_runtime::sources::render_source_filters;
use super::super::state::{AutoLoadMoreKey, BrowsePage, ScrollbarTarget};
use super::super::views::model_listener;
use super::super::{IrisWindow, WindowShell};
use crate::assets::{Icon, custom_icon_path, icon_path};
use crate::theme::{ThemeFonts, ThemeTokens};

struct DirRowCtx<'a> {
    cur_uri: Option<&'a MediaUri>,
    focused_ix: Option<usize>,
    plugin_loading: bool,
    plugin_has_error: bool,
    density: SidebarRowDensity,
    row_h: f32,
    loc: UiLocale,
    t: ThemeTokens,
}

fn item_meta_with_description(
    item: &CatalogItem,
    description: Option<&str>,
) -> Option<SharedString> {
    let sub = item
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| description.map(str::trim).filter(|s| !s.is_empty()));
    let dur = item
        .duration
        .filter(|d| d.is_finite() && *d > 0.)
        .map(format_time);
    match (sub, dur) {
        (Some(sub), Some(dur)) => Some(format!("{sub} · {dur}").into()),
        (Some(sub), None) => Some(sub.to_owned().into()),
        (None, Some(dur)) => Some(dur.into()),
        (None, None) => None,
    }
}

#[cfg(test)]
fn item_meta(item: &CatalogItem) -> Option<SharedString> {
    item_meta_with_description(item, None)
}

fn source_entry<'a>(m: &'a WindowShell, uri: &MediaUri) -> Option<&'a SourceEntry> {
    let MediaUri::Plugin {
        plugin_id,
        source_id,
        entry_id,
    } = uri
    else {
        return None;
    };
    m.plugins()
        .source_entry_for_plugin(plugin_id, source_id, entry_id)
}

/// Stable identity for an action nested inside a virtualized directory row.
/// GPUI keeps pointer state by `ElementId`, so an index-based action id can
/// route a delayed click to a different item after sorting or filtering.
fn directory_action_id(prefix: &'static str, uri: &MediaUri, action_id: &str) -> ElementId {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::LazyLock;

    static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    ElementId::named_usize(prefix, HASHER.hash_one((uri, action_id)) as usize)
}

fn directory_row_present(rows: &[DirRow], uri: &MediaUri) -> bool {
    rows.iter()
        .any(|row| matches!(row, DirRow::Item(item) if &item.uri == uri))
}

fn parent_row_id(
    parent_local: Option<&PathBuf>,
    parent_plugin: Option<&(String, String, Option<String>)>,
) -> ElementId {
    if let Some(path) = parent_local {
        return media_row_id("dir-up", &MediaUri::Local(path.clone()));
    }
    if let Some((plugin_id, source_id, folder_id)) = parent_plugin {
        return media_row_id(
            "dir-up",
            &MediaUri::Plugin {
                plugin_id: plugin_id.clone(),
                source_id: source_id.clone(),
                entry_id: folder_id.clone().unwrap_or_default(),
            },
        );
    }
    // `DirRow::Up` always carries one parent, but keep the fallback stable if
    // a future source introduces an empty parent row.
    "dir-up-empty".into()
}

fn load_more_row_id(
    plugin_id: &str,
    source_id: &str,
    folder_id: Option<&str>,
    next_page: &str,
) -> ElementId {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::LazyLock;

    static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    ElementId::named_usize(
        "dir-more",
        HASHER.hash_one((plugin_id, source_id, folder_id, next_page)) as usize,
    )
}

fn entry_text(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn entry_action_buttons(
    model: &Entity<WindowShell>,
    id_prefix: &'static str,
    uri: &MediaUri,
    m: &WindowShell,
    entry: Option<&SourceEntry>,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    let MediaUri::Plugin {
        plugin_id,
        source_id,
        entry_id,
    } = uri
    else {
        return Vec::new();
    };
    let Some(entry) = entry else {
        return Vec::new();
    };
    let folder_id = match m.catalog().active_source() {
        ActiveSource::Plugin(ps) => ps.folder_id.as_ref(),
        ActiveSource::Local => None,
    };
    entry
        .actions
        .iter()
        .take(3)
        .map(|action| {
            let pid = plugin_id.clone();
            let sid = source_id.clone();
            let eid = entry_id.clone();
            let fid = folder_id.cloned();
            let aid = action.id.clone();
            let row_uri = uri.clone();
            let svg_path = action
                .icon
                .as_deref()
                .and_then(custom_icon_path)
                .unwrap_or_else(|| icon_path(Icon::Command));
            div()
                .id(directory_action_id(id_prefix, uri, &action.id))
                .size(px(20.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(t.radius_sm)
                .cursor_pointer()
                .hover(|s| s.bg(t.panel))
                .tooltip(tip(action.label.clone(), None))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, move |this, _, w, cx| {
                    if !directory_row_present(this.catalog().rows(), &row_uri) {
                        return;
                    }
                    this.invoke_plugin_source_entry_action(
                        &pid,
                        &sid,
                        fid.clone(),
                        &eid,
                        &aid,
                        w,
                        cx,
                    );
                }))
                .child(svg().path(svg_path).size(t.icon_sm).text_color(t.text_dim))
                .into_any_element()
        })
        .collect()
}

/// Adapts large 2× cover cards to compact 1× rows when the sidebar is narrow (`< 272px`).
pub(super) fn effective_sidebar_row_density(
    density: SidebarRowDensity,
    sidebar_w: f32,
) -> SidebarRowDensity {
    if iris_app::sidebar_is_narrow_at(sidebar_w) {
        SidebarRowDensity::Compact
    } else {
        density
    }
}

/// Whether multi-source plugin tabs collapse into a compact dropdown selector (`sidebar_w < 272px`).
pub(super) fn should_collapse_source_tabs(source_count: usize, sidebar_w: f32) -> bool {
    source_count > 1 && iris_app::sidebar_is_narrow_at(sidebar_w)
}

/// Banner over a plugin source listing: name, back-to-local, filters, load/error/auth state.
/// Plugin location header: 「首页 / 插件名 / 文件夹…」 breadcrumbs with the settings gear,
/// the search box of searchable sources, the source tab row, filters and load state.
#[allow(clippy::too_many_arguments)]
fn source_banner(
    model: &Entity<WindowShell>,
    ps: &PluginSourceView,
    has_source_filters: bool,
    has_rows: bool,
    hide_dividers: bool,
    compact_header: bool,
    sidebar_w: f32,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    // The LoadMore row already shows progress. Keep the header height stable.
    let loading_folder = ps.loading && !m.plugins().has_pending_pagination();
    let exclusive = m.app.exclusive_sidebar_plugin().is_some();
    let has_panel = m
        .plugins()
        .sidebar_panels()
        .iter()
        .any(|(p, _)| *p == ps.plugin_id);
    let all_sources = m.plugins().media_sources();
    let active_desc = all_sources
        .iter()
        .find(|(p, _, d)| *p == ps.plugin_id && d.id == ps.source_id)
        .map(|(_, _, d)| *d);
    let standalone = active_desc.is_some_and(is_standalone_location_source);
    let sources: Vec<(String, String)> = all_sources
        .iter()
        .filter(|(p, _, _)| *p == ps.plugin_id)
        .map(|(_, _, d)| {
            (
                d.id.clone(),
                iris_app::sidebar_pages::source_tab_label(&d.name).to_owned(),
            )
        })
        .collect();
    let configurable = active_desc.is_some_and(|d| d.configurable);
    let removable = active_desc.is_some_and(|d| d.removable);

    let visible_crumbs: Vec<(usize, Option<String>, String)> = ps
        .breadcrumbs
        .iter()
        .enumerate()
        .filter_map(|(ix, crumb)| {
            let label = crumb.label.trim();
            (!label.is_empty()).then(|| (ix, crumb.folder_id.clone(), label.to_owned()))
        })
        .collect();
    let crumb_sep = || {
        div()
            .flex_none()
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child("/")
    };
    let crumb = |id: ElementId, label: String| {
        div()
            .id(id)
            .max_w(px(120.))
            .min_w(px(0.))
            .px(px(3.))
            .py(px(1.))
            .rounded(t.radius_sm)
            .cursor_pointer()
            .text_size(t.text_sm)
            .text_color(t.text_dim)
            .hover(|s| s.bg(t.hover).text_color(t.text))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(ellipsis_text(label))
    };
    let mut crumbs = div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(4.))
        .when(!exclusive, |d| d.child(super::home_crumb(model, loc, t)));
    {
        let pid = ps.plugin_id.clone();
        let sid = ps.source_id.clone();
        let at_root = visible_crumbs.is_empty();
        let root_label = if standalone {
            ps.source_name.clone()
        } else {
            ps.plugin_name.clone()
        };
        crumbs = crumbs.child(
            crumb("src-crumb-plugin".into(), root_label)
                .when(at_root, |d| d.text_color(t.text))
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.clear_search_on_navigation();
                    this.browse_plugin_source(&pid, &sid, None, None, None, cx);
                })),
        );
    }
    let last_pos = visible_crumbs.len().saturating_sub(1);
    for (pos, (ix, folder_id, label)) in visible_crumbs.into_iter().enumerate() {
        crumbs = crumbs.child(crumb_sep());
        if pos == last_pos {
            crumbs = crumbs.child(
                ellipsis_text(label)
                    .max_w(px(140.))
                    .text_size(t.text_sm)
                    .text_color(t.text),
            );
        } else {
            let pid = ps.plugin_id.clone();
            let sid = ps.source_id.clone();
            crumbs = crumbs.child(
                crumb(("src-crumb", ix).into(), label).on_click(model_listener(
                    model,
                    move |this, _, _, cx| {
                        this.clear_search_on_navigation();
                        this.browse_plugin_source(&pid, &sid, folder_id.clone(), None, None, cx);
                    },
                )),
            );
        }
    }

    let mut tools = hstack(4.).flex_none();
    if standalone {
        let (dot_col, status_label) = if loading_folder {
            (t.accent, loc.pick("连接中…", "Connecting…"))
        } else if let Some(err) = ps.error.as_ref() {
            let lbl = match err.kind {
                SourceErrorKind::Auth => loc.pick("认证失败", "Auth Failed"),
                SourceErrorKind::Config => loc.pick("配置有误", "Config Error"),
                SourceErrorKind::NotFound => loc.pick("目录不存在", "Not Found"),
                SourceErrorKind::Network => loc.pick("连不上", "Offline"),
            };
            (t.danger, lbl)
        } else if ps.has_loaded
            || m.plugins().source_health(&ps.plugin_id, &ps.source_id)
                == Some(SourceHealth::Connected)
        {
            (
                super::super::plugin_ui::connected_green(t),
                loc.pick("已连接", "Connected"),
            )
        } else {
            (t.text_faint, loc.pick("未连接", "Idle"))
        };
        tools = tools.child(
            hstack(4.)
                .id("src-conn-status")
                .flex_none()
                .tooltip(tip(status_label, None))
                .child(div().flex_none().size(px(6.)).rounded_full().bg(dot_col))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(t.text_xs)
                        .text_color(if ps.error.is_some() {
                            t.danger
                        } else {
                            t.text_dim
                        })
                        .child(status_label),
                ),
        );
        let pid = ps.plugin_id.clone();
        let sid = ps.source_id.clone();
        let sname = ps.source_name.clone();
        let menu_open = matches!(
            m.overlays.context_menu.as_ref().map(|cm| &cm.target),
            Some(ContextTarget::PluginSource {
                plugin_id,
                source_id,
                ..
            }) if plugin_id == &ps.plugin_id && source_id == &ps.source_id
        );
        tools = tools.child(
            Button::compact_icon("src-more-menu", Icon::More, t)
                .selected(menu_open)
                .tooltip(tip(
                    loc.pick("更多操作（编辑 / 移除）", "More (Edit / Remove)"),
                    None,
                ))
                .on_left_down(model_listener(
                    model,
                    move |this, ev: &MouseDownEvent, w, cx| {
                        let same = matches!(
                            this.overlays.context_menu.as_ref().map(|cm| &cm.target),
                            Some(ContextTarget::PluginSource {
                                plugin_id,
                                source_id,
                                ..
                            }) if plugin_id == &pid && source_id == &sid
                        );
                        if same {
                            this.overlays.context_menu = None;
                            this.overlays.context_menu_index = None;
                        } else {
                            this.overlays.open_context_menu(ContextMenu {
                                pos: ev.position,
                                target: ContextTarget::PluginSource {
                                    plugin_id: pid.clone(),
                                    source_id: sid.clone(),
                                    source_name: sname.clone(),
                                    configurable,
                                    removable,
                                },
                            });
                        }
                        this.reconcile_input_focus(w, cx);
                        cx.stop_propagation();
                        this.notify_ui(cx);
                    },
                )),
        );
    } else {
        if configurable {
            let pid = ps.plugin_id.clone();
            let sid = ps.source_id.clone();
            let sname = ps.source_name.clone();
            tools = tools.child(
                Button::compact_icon("src-cfg-active", Icon::Sliders, t)
                    .tooltip(tip(loc.pick("配置数据源", "Configure Source"), None))
                    .stop_mouse_down(MouseButton::Left)
                    .on_click(model_listener(model, move |this, _, w, cx| {
                        this.open_inline_source_edit(&pid, &sid, &sname, None, w, cx);
                    })),
            );
        }
        if has_panel {
            let pid = ps.plugin_id.clone();
            tools = tools.child(
                Button::compact_icon("src-plugin-settings", Icon::Settings, t)
                    .tooltip(tip(loc.pick("插件设置", "Plugin Settings"), None))
                    .stop_mouse_down(MouseButton::Left)
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        this.show_browse_page(BrowsePage::PluginPanel(pid.clone()), cx);
                    })),
            );
        }
    }
    let crumb_row = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(crumbs)
        .child(tools);

    let search_open = m.text_inputs.search_open;
    let search_row = if search_open {
        Some(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(
                    div().flex_1().min_w(px(0.)).child(render_text_field(
                        model,
                        TextFieldSpec {
                            id: "sidebar-search-input".into(),
                            kind: TextFieldKind::Search,
                            placeholder: if ps.supports_search {
                                loc.pick("搜索（Enter 远程搜索）…", "Search (Enter for remote)…")
                            } else {
                                loc.pick("筛选当前列表…", "Filter list…")
                            }
                            .into(),
                            height: t.control_h_sm,
                            leading_icon: Some(Icon::Search),
                            borderless: false,
                        },
                        Some(window),
                        cx,
                    )),
                )
                .child(
                    Button::compact_icon("sb-search-close", Icon::Close, t)
                        .tooltip(tip(
                            loc.pick("退出搜索", "Close Search"),
                            Some("Esc".into()),
                        ))
                        .stop_mouse_down(MouseButton::Left)
                        .on_click(model_listener(model, |this, _, w, cx| {
                            this.toggle_search(&super::super::actions::ToggleSearch, w, cx);
                        })),
                )
                .into_any_element(),
        )
    } else if ps.supports_search {
        let hint = if standalone {
            match loc {
                UiLocale::ZhHans => format!("在 {} 里搜索（当前文件夹）", ps.source_name),
                UiLocale::En => format!("Search in {} (this folder)", ps.source_name),
            }
        } else {
            match loc {
                UiLocale::ZhHans => format!("搜索{}", ps.plugin_name),
                UiLocale::En => format!("Search {}", ps.plugin_name),
            }
        };
        Some(
            div()
                .id("src-search-box")
                .w_full()
                .h(t.control_h_sm)
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(t.radius_sm)
                .border_1()
                .border_color(t.line)
                .bg(t.window_bg)
                .cursor_text()
                .hover(|s| s.border_color(t.line_strong))
                .child(icon(Icon::Search, IconSize::Sm, t.text_faint, t))
                .child(
                    ellipsis_text(hint)
                        .flex_1()
                        .text_size(t.text_sm)
                        .text_color(t.text_faint),
                )
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_search(&super::super::actions::ToggleSearch, w, cx);
                }))
                .into_any_element(),
        )
    } else {
        None
    };

    let dropdown_open = m.catalog_ui.source_tab_dropdown_open;
    let collapse_tabs = should_collapse_source_tabs(sources.len(), sidebar_w);
    let tab_row = (!standalone && sources.len() > 1).then(|| {
        if collapse_tabs {
            let active_label = sources
                .iter()
                .find(|(sid, _)| sid == &ps.source_id)
                .map(|(_, label)| label.clone())
                .unwrap_or_else(|| ps.source_id.clone());
            let pid = ps.plugin_id.clone();
            let active_sid = ps.source_id.clone();
            let trigger = div()
                .id("src-tab-dropdown")
                .w_full()
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .rounded(t.radius_sm)
                .bg(if dropdown_open {
                    t.selected
                } else {
                    t.window_bg
                })
                .border_1()
                .border_color(if dropdown_open { t.accent } else { t.line })
                .cursor_pointer()
                .hover(|s| s.border_color(t.line_strong))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.catalog_ui.source_tab_dropdown_open =
                        !this.catalog_ui.source_tab_dropdown_open;
                    this.notify_ui(cx);
                }))
                .child(
                    ellipsis_text(active_label)
                        .flex_1()
                        .text_size(t.text_sm)
                        .text_color(t.text),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(if dropdown_open { "▴" } else { "▾" }),
                );
            let menu = dropdown_open.then(|| {
                div()
                    .id("src-tab-dropdown-menu")
                    .w_full()
                    .p(px(2.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .rounded(t.radius_sm)
                    .bg(t.window_bg)
                    .border_1()
                    .border_color(t.line)
                    .children(sources.into_iter().enumerate().map(|(i, (sid, label))| {
                        let active = sid == active_sid;
                        let pid = pid.clone();
                        div()
                            .id(("src-tab-opt", i))
                            .w_full()
                            .h(px(24.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .rounded(t.radius_sm)
                            .cursor_pointer()
                            .text_size(t.text_sm)
                            .when(active, |d| d.bg(t.selected).text_color(t.text))
                            .when(!active, |d| {
                                d.text_color(t.text_dim)
                                    .hover(|s| s.bg(t.hover).text_color(t.text))
                            })
                            .child(ellipsis_text(label).flex_1())
                            .when(active, |d| {
                                d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                this.catalog_ui.source_tab_dropdown_open = false;
                                if !active {
                                    this.browse_plugin_source(&pid, &sid, None, None, None, cx);
                                } else {
                                    this.notify_ui(cx);
                                }
                            }))
                    }))
            });
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(trigger)
                .children(menu)
        } else {
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .children(sources.into_iter().enumerate().map(|(i, (sid, label))| {
                    let active = sid == ps.source_id;
                    let pid = ps.plugin_id.clone();
                    div()
                        .id(("src-tab", i))
                        .h(px(24.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .rounded(t.radius_sm)
                        .cursor_pointer()
                        .text_size(t.text_sm)
                        .when(active, |d| d.bg(t.selected).text_color(t.text))
                        .when(!active, |d| {
                            d.text_color(t.text_dim)
                                .hover(|s| s.bg(t.hover).text_color(t.text))
                        })
                        .child(label)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            if !active {
                                this.browse_plugin_source(&pid, &sid, None, None, None, cx);
                            }
                        }))
                }))
        }
    });

    div()
        .w_full()
        .flex_none()
        .px(px(10.))
        .py(px(if compact_header { 3. } else { 6. }))
        .flex()
        .flex_col()
        .gap(px(if compact_header { 4. } else { 6. }))
        .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
        .child(crumb_row)
        .children(search_row)
        .children(tab_row)
        .when(has_source_filters, |d| {
            d.child(render_source_filters(model, cx))
        })
        .when(loading_folder && has_rows, |d| {
            d.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(loc.pick("正在加载远程目录…", "Loading remote folder…")),
            )
        })
}

/// Inline recovery card rendered above dimmed last-seen rows when loading a remote source fails.
fn source_error_recovery_card(
    model: &Entity<WindowShell>,
    ps: &PluginSourceView,
    err: &SourceError,
    configurable: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> Div {
    let title = match loc {
        UiLocale::ZhHans => format!("连不上{}", ps.source_name),
        UiLocale::En => format!("Couldn't reach {}", ps.source_name),
    };
    let retry = |variant| {
        let pid = ps.plugin_id.clone();
        let sid = ps.source_id.clone();
        Button::text(
            "src-err-retry",
            loc.pick("重试", "Retry"),
            variant,
            ButtonSize::Sm,
            t,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            this.refresh_plugin_source(&pid, &sid, cx);
        }))
    };
    let edit = |id: &'static str, label: &'static str, variant| {
        let pid = ps.plugin_id.clone();
        let sid = ps.source_id.clone();
        let name = ps.source_name.clone();
        let focus_field = err.focus_field.clone();
        Button::text(id, label, variant, ButtonSize::Sm, t).on_click(model_listener(
            model,
            move |this, _, w, cx| {
                this.open_inline_source_edit(&pid, &sid, &name, focus_field.as_deref(), w, cx);
            },
        ))
    };
    let actions = div().w_full().flex().flex_wrap().items_center().gap(px(6.));
    let actions = match (err.kind, configurable) {
        (SourceErrorKind::Auth, true) => actions
            .child(edit(
                "src-err-update-creds",
                loc.pick("更新凭据", "Update Credentials"),
                ButtonVariant::Primary,
            ))
            .child(retry(ButtonVariant::Secondary)),
        (SourceErrorKind::Config, true) => actions
            .child(edit(
                "src-err-edit",
                loc.pick("编辑设置", "Edit Settings"),
                ButtonVariant::Primary,
            ))
            .child(retry(ButtonVariant::Secondary)),
        (_, true) => actions.child(retry(ButtonVariant::Primary)).child(edit(
            "src-err-edit",
            loc.pick("编辑", "Edit"),
            ButtonVariant::Secondary,
        )),
        (_, false) => actions.child(retry(ButtonVariant::Primary)),
    };

    div()
        .w_full()
        .flex_none()
        .px(px(10.))
        .pt(px(8.))
        .flex()
        .flex_col()
        .child(
            vstack(8.)
                .w_full()
                .p(px(10.))
                .rounded(t.radius_md)
                .bg(t.card_bg)
                .border_1()
                .border_color(t.danger)
                .child(
                    hstack(6.)
                        .w_full()
                        .child(div().flex_none().size(px(7.)).rounded_full().bg(t.danger))
                        .child(
                            ellipsis_text(title)
                                .flex_1()
                                .text_size(t.text_sm)
                                .text_color(t.text),
                        ),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_muted)
                        .child(err.message.clone()),
                )
                .child(actions),
        )
}

/// Stands in for the tab content of a source that needs signing in: plugin name and a
/// 「登录」 button running the source's auth command through the plugin dialog flow.
fn login_card(model: &Entity<WindowShell>, ps: &PluginSourceView, t: ThemeTokens, cx: &App) -> Div {
    let loc = model.read(cx).ui_locale();
    let pid = ps.plugin_id.clone();
    let cmd = ps.auth_command_id.clone();
    let hint = ps.auth_hint.clone().unwrap_or_else(|| {
        loc.pick("登录后查看内容", "Sign in to see this content")
            .into()
    });
    div().size_full().p(px(10.)).child(
        vstack(10.)
            .w_full()
            .p(px(14.))
            .items_center()
            .rounded(t.radius_md)
            .bg(t.card_bg)
            .border_1()
            .border_color(t.line)
            .child(
                div()
                    .text_size(t.text_md)
                    .text_color(t.text)
                    .child(ps.plugin_name.clone()),
            )
            .child(
                div()
                    .text_center()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(hint),
            )
            .when_some(cmd, |d, cmd| {
                d.child(
                    Button::text(
                        "src-login-card",
                        loc.pick("登录", "Sign In"),
                        ButtonVariant::Primary,
                        ButtonSize::Sm,
                        t,
                    )
                    .on_click(model_listener(model, move |this, _, w, cx| {
                        this.invoke_plugin_command(&pid, &cmd, w, cx);
                    })),
                )
            }),
    )
}

fn format_tab_count(count: usize) -> Option<String> {
    match count {
        0 => None,
        1..=999 => Some(count.to_string()),
        1_000..=999_999 => Some(format!("{}k+", count / 1_000)),
        _ => Some(format!("{}m+", count / 1_000_000)),
    }
}

/// Option A smart filter visibility: hides the media filter strip when no folder is open or when
/// the current listing only contains <= 1 media category and 0 favorites (unless a non-`All`
/// filter is currently active so the user can always reset it).
fn should_show_filter_chips(
    counts: [usize; 5],
    filter: MediaFilter,
    has_source_context: bool,
) -> bool {
    if filter != MediaFilter::All {
        return true;
    }
    let [_, video, audio, photo, favorite] = counts;
    if favorite > 0 {
        return true;
    }
    if !has_source_context {
        return false;
    }
    let distinct_media_kinds =
        usize::from(video > 0) + usize::from(audio > 0) + usize::from(photo > 0);
    distinct_media_kinds >= 2
}

fn filter_chips(
    model: &Entity<WindowShell>,
    filter: MediaFilter,
    counts: [usize; 5],
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let [all, video, audio, photo, favorite] = counts;
    let mono_font = ThemeFonts::of(cx).mono;
    let chip_h = (f32::from(t.control_h_sm) - 2.).max(20.);
    let candidates = [
        (loc.pick("全部", "All"), all, MediaFilter::All),
        (loc.pick("视频", "Video"), video, MediaFilter::Video),
        (loc.pick("音频", "Audio"), audio, MediaFilter::Audio),
        (loc.pick("图片", "Photo"), photo, MediaFilter::Photo),
        (
            loc.pick("收藏", "Fav"),
            favorite,
            MediaFilter::FavoritesOnly,
        ),
    ];
    div()
        .w_full()
        .flex_none()
        .px(px(8.))
        .pt(px(5.))
        .pb(px(3.))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(4.))
        .children(
            candidates
                .into_iter()
                .enumerate()
                .filter(|(_, (_, cnt, f))| *f == MediaFilter::All || *cnt > 0 || *f == filter)
                .map(|(i, (lbl, cnt, f))| {
                    let active = f == filter;
                    let count_str = format_tab_count(cnt);
                    div()
                        .id(("dir-ftab", i))
                        .h(px(chip_h))
                        .px(px(8.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .rounded(px(99.))
                        .border_1()
                        .cursor_pointer()
                        .text_size(t.text_xs)
                        .when(active, |d| {
                            d.bg(t.selected).border_color(t.accent).text_color(t.text)
                        })
                        .when(!active, |d| {
                            d.bg(t.panel)
                                .border_color(t.line)
                                .text_color(t.text_dim)
                                .hover(|s| {
                                    s.bg(t.hover).border_color(t.line_strong).text_color(t.text)
                                })
                        })
                        .tooltip(tip(format!("{lbl} ({cnt})"), None))
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            this.catalog_ui.dir_focus_index = None;
                            this.app.set_filter(f);
                            this.ensure_filmstrip_thumbnails(cx);
                            this.reset_directory_scroll();
                            this.scan_visible_favorites(cx);
                            this.notify_ui(cx);
                        }))
                        .child(lbl)
                        .when_some(count_str, |d, compact| {
                            d.child(
                                div()
                                    .font_family(mono_font.clone())
                                    .text_color(if active { t.accent } else { t.text_faint })
                                    .child(compact),
                            )
                        })
                }),
        )
}

fn empty_list_box(
    message: &'static str,
    is_error: bool,
    cta: Option<AnyElement>,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id("sidebar-empty-box")
        .size_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .flex_none()
                .my_auto()
                .px(px(14.))
                .py(px(12.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .text_size(t.text_md)
                        .text_color(if is_error { t.danger } else { t.text_faint })
                        .child(message),
                )
                .children(cta),
        )
}

/// Right-click handler that opens the media context menu for one catalog row.
fn context_menu_listener(
    model: &Entity<WindowShell>,
    uri: MediaUri,
    title: String,
    kind: Option<Kind>,
    folder_id: Option<String>,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, ev: &MouseDownEvent, w, cx| {
        this.overlays.open_context_menu(ContextMenu {
            pos: ev.position,
            target: ContextTarget::Media {
                uri: uri.clone(),
                title: title.clone(),
                kind,
                folder_id: folder_id.clone(),
            },
        });
        this.reconcile_input_focus(w, cx);
        cx.stop_propagation();
        this.notify_ui(cx);
    })
}

#[allow(clippy::too_many_arguments)]
fn folder_item_row(
    model: &Entity<WindowShell>,
    item: CatalogItem,
    kb_focused: bool,
    density: SidebarRowDensity,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let title = item.name.clone();
    let fid_menu = match &item.kind {
        CatalogItemKind::Folder { folder_id } => folder_id.clone(),
        CatalogItemKind::Media(_) => None,
    };
    let m = model.read(cx);
    let entry = source_entry(m, &item.uri);
    let entry_desc = entry.and_then(|e| entry_text(e.description.as_deref()));
    let entry_badge = entry.and_then(|e| entry_text(e.badge.as_deref()));
    let sub = item
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(entry_desc.as_deref())
        .map(|s| SharedString::from(s.to_owned()));
    let badge_el = entry_badge.map(|b| badge_pill(b, false, t, cx).into_any_element());
    let play_btn = if entry.is_some_and(|e| e.playable_folder)
        && let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = &item.uri
    {
        let pid = plugin_id.clone();
        let sid = source_id.clone();
        let eid = entry_id.clone();
        let play_title = title.clone();
        let play_uri = item.uri.clone();
        Some(
            row_action_icon(
                directory_action_id("dir-folder-play", &item.uri, "play"),
                Icon::Play,
                false,
                true,
                t,
            )
            .tooltip(tip(loc.pick("播放文件夹", "Play Folder"), None))
            .on_click(model_listener(model, move |this, _, _, cx| {
                if !directory_row_present(this.catalog().rows(), &play_uri) {
                    return;
                }
                this.resolve_plugin_entry(&pid, &sid, &eid, Some(play_title.clone()), None, cx);
                this.dismiss_floating_sidebar_if_open(cx);
            }))
            .into_any_element(),
        )
    } else {
        None
    };
    let action_btns = entry_action_buttons(model, "dir-folder-act", &item.uri, m, entry, t);
    let on_menu = context_menu_listener(model, item.uri.clone(), title.clone(), None, fid_menu);
    let row_uri = item.uri.clone();
    folder_row(
        media_row_id("dir-folder", &item.uri),
        false,
        title,
        sub,
        kb_focused,
        density,
        t,
        cx,
    )
    .when_some(entry_desc, |d, desc| d.tooltip(tip(desc, None)))
    .children(badge_el)
    .children(play_btn)
    .children(action_btns)
    .when(density.is_comfortable(), |d| {
        d.child(
            div()
                .flex_none()
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child("›"),
        )
    })
    .on_mouse_down(MouseButton::Right, on_menu)
    .on_click(model_listener(model, move |this, _, _, cx| {
        if !directory_row_present(this.catalog().rows(), &row_uri) {
            return;
        }
        this.catalog_ui.sidebar_kb_active = false;
        this.open_catalog_item(item.clone(), cx);
    }))
    .into_any_element()
}

fn favorite_star(
    model: &Entity<WindowShell>,
    uri: MediaUri,
    is_fav: bool,
    t: ThemeTokens,
) -> AnyElement {
    let glyph = if is_fav { Icon::StarFill } else { Icon::Star };
    row_action_icon(
        directory_action_id("dir-fav", &uri, "favorite"),
        glyph,
        is_fav,
        false,
        t,
    )
    .on_click(model_listener(model, move |this, _, _, cx| {
        if !directory_row_present(this.catalog().rows(), &uri) {
            return;
        }
        this.app.toggle_favorite(&uri);
        let wid = this.window_id;
        cx.defer(move |cx| {
            super::super::window_manager::WindowManager::broadcast_store_sync(wid, cx);
        });
        if !this.catalog().is_favorite_scan_in_flight() {
            this.catalog_ui.favorite_scan = None;
        }
        this.scan_visible_favorites(cx);
        this.notify_ui(cx);
    }))
    .into_any_element()
}

/// Media row; pushes the item's URI onto `missing_thumbs` when a plugin thumbnail must be fetched,
/// or onto `missing_local_video_thumbs` when a local video thumbnail should be extracted.
fn media_item_row(
    model: &Entity<WindowShell>,
    ix: usize,
    item: CatalogItem,
    ctx: &DirRowCtx<'_>,
    missing_thumbs: &mut Vec<MediaUri>,
    missing_local_video_thumbs: &mut Vec<PathBuf>,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let kind = item.media_kind().unwrap_or(Kind::Video);
    let thumbnail = match &item.uri {
        MediaUri::Local(path) if kind == Kind::Video => {
            if iris_core::library::is_slow_network_path(path) {
                None
            } else {
                let thumb = m.cached_local_video_thumbnail(path);
                if thumb.is_none() && m.needs_local_video_thumbnail(path) {
                    missing_local_video_thumbs.push(path.clone());
                }
                thumb
            }
        }
        _ => {
            let thumb = m.cached_plugin_thumbnail(&item.uri);
            if thumb.is_none() && m.needs_plugin_thumbnail(&item.uri) {
                missing_thumbs.push(item.uri.clone());
            }
            thumb
        }
    };
    let store = m.catalog().store();
    let entry = source_entry(m, &item.uri);
    let entry_desc = entry.and_then(|e| entry_text(e.description.as_deref()));
    let entry_badge = entry.and_then(|e| entry_text(e.badge.as_deref()));
    let star_btn = favorite_star(model, item.uri.clone(), store.is_favorite(&item.uri), ctx.t);
    let badge_el = entry_badge.map(|b| badge_pill(b, false, ctx.t, cx).into_any_element());
    let action_btns = entry_action_buttons(model, "dir-media-act", &item.uri, m, entry, ctx.t);
    let trailing = if badge_el.is_none() && action_btns.is_empty() {
        star_btn
    } else {
        hstack(4.)
            .flex_none()
            .children(badge_el)
            .children(action_btns)
            .child(star_btn)
            .into_any_element()
    };
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let cover = thumbnail.as_ref().map(|image| image.id.0);
    let spec = MediaRowSpec {
        thumbnail,
        kind,
        title: item.name.clone().into(),
        meta: item_meta_with_description(&item, entry_desc.as_deref()),
        is_current: ctx.cur_uri == Some(&item.uri),
        kb_focused: ctx.focused_ix == Some(ix),
        is_live: item.is_live,
        progress: store
            .progress_ratio(&item.uri)
            .or_else(|| entry.and_then(|e| e.watched_ratio)),
        trailing: Some(trailing),
        density: ctx.density,
    };
    let on_menu =
        context_menu_listener(model, item.uri.clone(), item.name.clone(), Some(kind), None);
    let row = media_row(media_row_id("dir-media", &item.uri), spec, ctx.t, cx);
    // A virtualized list can prepare rows outside its viewport. Count only
    // painted rows that intersect the scroll mask and have a decoded image.
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let row = row.when_some(cover, |row, id| {
        let covers = m.chrome.probes.directory_covers.clone();
        row.child(
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let visible = bounds.intersect(&window.content_mask().bounds);
                    if visible.size.width > px(0.) && visible.size.height > px(0.) {
                        covers.borrow_mut().push((ix, id));
                    }
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
    });
    row.when_some(entry_desc, |d, desc| d.tooltip(tip(desc, None)))
        .on_mouse_down(MouseButton::Right, on_menu)
        .on_click(model_listener(model, move |this, _, _, cx| {
            if !directory_row_present(this.catalog().rows(), &item.uri) {
                return;
            }
            this.catalog_ui.sidebar_kb_active = false;
            this.open_catalog_item(item.clone(), cx);
            this.dismiss_floating_sidebar_if_open(cx);
        }))
        .into_any_element()
}

fn render_dir_row(
    model: &Entity<WindowShell>,
    ix: usize,
    row: DirRow,
    ctx: &DirRowCtx<'_>,
    missing_thumbs: &mut Vec<MediaUri>,
    missing_local_video_thumbs: &mut Vec<PathBuf>,
    cx: &App,
) -> AnyElement {
    let kb_focused = ctx.focused_ix == Some(ix);
    match row {
        DirRow::Up {
            parent_local,
            parent_plugin,
        } => {
            let expected = DirRow::Up {
                parent_local: parent_local.clone(),
                parent_plugin: parent_plugin.clone(),
            };
            let row_id = parent_row_id(parent_local.as_ref(), parent_plugin.as_ref());
            folder_row(
                row_id,
                true,
                ctx.loc.pick(".. 返回上级", ".. Parent Folder"),
                None,
                kb_focused,
                ctx.density,
                ctx.t,
                cx,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                if this.catalog().rows().first() != Some(&expected) {
                    return;
                }
                if let Some(p) = &parent_local {
                    this.clear_search_on_navigation();
                    this.open_path(p, cx);
                } else if let Some((pid, sid, fid)) = &parent_plugin {
                    this.browse_plugin_source(pid, sid, fid.clone(), None, None, cx);
                }
            }))
            .into_any_element()
        }
        DirRow::LoadMore {
            plugin_id,
            source_id,
            folder_id,
            next_page,
        } => {
            let expected = DirRow::LoadMore {
                plugin_id: plugin_id.clone(),
                source_id: source_id.clone(),
                folder_id: folder_id.clone(),
                next_page: next_page.clone(),
            };
            let t = ctx.t;
            let loading = ctx.plugin_loading;
            let has_error = ctx.plugin_has_error;
            let label = if loading {
                ctx.loc.pick("正在加载更多…", "Loading more…")
            } else if has_error {
                ctx.loc
                    .pick("加载失败，点击重试", "Load failed — click to retry")
            } else {
                ctx.loc.pick("加载更多", "Load more")
            };
            let text_col = if has_error {
                t.danger
            } else if loading || kb_focused {
                t.text
            } else {
                t.text_dim
            };
            let hover_text_col = if has_error { t.danger } else { t.text };
            let row = Button::surface(
                load_more_row_id(&plugin_id, &source_id, folder_id.as_deref(), &next_page),
                (!kb_focused).then(|| {
                    gpui::StyleRefinement::default()
                        .bg(t.hover)
                        .text_color(hover_text_col)
                }),
                Some(gpui::StyleRefinement::default().bg(t.selected)),
                t,
            )
            .relative()
            .h(px(ctx.row_h))
            .w_full()
            .px(px(10.))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .rounded(t.radius_sm)
            .text_color(text_col)
            .busy_with_tip(loading, label)
            .child(icon(
                Icon::Refresh,
                IconSize::Sm,
                if loading { t.accent } else { t.text_dim },
                t,
            ))
            .child(ellipsis_text(label).text_size(t.text_sm));
            with_kb_focus_ring(row, kb_focused, t).on_click(model_listener(
                model,
                move |this, _, _, cx| {
                    if this.catalog().rows().last() != Some(&expected) {
                        return;
                    }
                    if matches!(
                        this.catalog().active_source(),
                        ActiveSource::Plugin(ps) if ps.loading
                    ) {
                        return;
                    }
                    this.catalog_ui.auto_load_more_key = None;
                    this.browse_plugin_source(
                        &plugin_id,
                        &source_id,
                        folder_id.clone(),
                        Some(next_page.clone()),
                        None,
                        cx,
                    );
                },
            ))
        }
        DirRow::Item(item) if item.is_folder() => {
            folder_item_row(model, item, kb_focused, ctx.density, ctx.loc, ctx.t, cx)
        }
        DirRow::Item(item) => media_item_row(
            model,
            ix,
            item,
            ctx,
            missing_thumbs,
            missing_local_video_thumbs,
            cx,
        ),
    }
}

pub(super) fn render_sidebar_files(
    model: &Entity<WindowShell>,
    scrollbar_right_inset: f32,
    compact_header: bool,
    sidebar_w: f32,
    window: &Window,
    cx: &mut Context<IrisWindow>,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    if m.catalog_ui
        .take_pending_remote_search_clear(m.catalog().dir_generation())
        && m.catalog().search_query().trim().is_empty()
        && m.active_plugin_remote_search_active()
    {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                if this.catalog().search_query().trim().is_empty()
                    && this.active_plugin_remote_search_active()
                {
                    this.clear_directory_search(cx);
                }
            });
        });
    }
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let filter = m.catalog().filter();
    let row_count = m.catalog().rows().len();
    let counts = m.catalog().counts();
    let favorite_count = counts.favorite;
    let tab_counts = [
        counts.total_media(),
        counts.video,
        counts.audio,
        counts.photo,
        favorite_count,
    ];
    let favorites_loading = filter == MediaFilter::FavoritesOnly
        && m.catalog().favorite_items().is_empty()
        && favorite_count > 0;
    let dir_scroll = &m.catalog_ui.dir_scroll;
    let has_source_filters = !m.plugins().source_filters().is_empty();
    let hide_dividers = m.hide_shell_dividers();

    let has_source_context = match m.catalog().active_source() {
        ActiveSource::Local => m.catalog().local_dir().folder().is_some(),
        ActiveSource::Plugin(_) => true,
    };
    let banner = match m.catalog().active_source() {
        ActiveSource::Local => None,
        ActiveSource::Plugin(ps) => Some(source_banner(
            model,
            ps,
            has_source_filters,
            row_count > 0,
            hide_dividers,
            compact_header,
            sidebar_w,
            window,
            t,
            cx,
        )),
    };
    let login = match m.catalog().active_source() {
        ActiveSource::Plugin(ps) if !ps.authenticated && ps.auth_command_id.is_some() => {
            Some(login_card(model, ps, t, cx))
        }
        _ => None,
    };
    let error_card = if login.is_none() {
        match m.catalog().active_source() {
            ActiveSource::Plugin(ps) if !ps.loading => ps.error.as_ref().map(|err| {
                let configurable =
                    m.plugins().media_sources().into_iter().any(|(p, _, d)| {
                        p == ps.plugin_id && d.id == ps.source_id && d.configurable
                    });
                source_error_recovery_card(model, ps, err, configurable, loc, t)
            }),
            _ => None,
        }
    } else {
        None
    };
    let dimmed_last_seen = error_card.is_some() && row_count > 0;
    let filters = (error_card.is_none()
        && should_show_filter_chips(tab_counts, filter, has_source_context))
    .then(|| filter_chips(model, filter, tab_counts, loc, t, cx));

    let dragging_scroll = m
        .chrome
        .scrub
        .scrollbar_drag
        .is_some_and(|d| d.target == ScrollbarTarget::Files);
    let weak_scroll = model.downgrade();
    let scrollbar = interactive_scrollbar(
        "files-vscroll",
        dir_scroll,
        dragging_scroll,
        scrollbar_right_inset,
        t,
        move |grab_offset, _, cx| {
            let _ = weak_scroll.update(cx, |this, cx| {
                this.begin_scrollbar_drag(ScrollbarTarget::Files, grab_offset, cx);
            });
        },
    );
    let list = uniform_list(
        "sidebar-files-list",
        row_count,
        cx.processor(|win: &mut IrisWindow, range: Range<usize>, window, cx| {
            let model = win.model.clone();
            let m = model.read(cx);
            let t = ThemeTokens::of(cx);
            let cur_uri = m.playback_view().current_media_uri();
            let total_rows = m.catalog().rows().len();
            let range_end = range.end;
            let focused_ix = if m.text_inputs.search_open || m.catalog_ui.sidebar_kb_active {
                ListCursor::clamp(m.catalog_ui.dir_focus_index, total_rows)
            } else {
                None
            };
            let (plugin_loading, plugin_has_error) = match m.catalog().active_source() {
                ActiveSource::Plugin(ps) => (ps.loading, ps.error.is_some()),
                ActiveSource::Local => (false, false),
            };
            let eff_sidebar_w =
                m.effective_sidebar_content_width(f32::from(window.viewport_size().width));
            let density =
                effective_sidebar_row_density(m.settings().sidebar_row_density, eff_sidebar_w);
            let row_h = sidebar_row_height(t, density);
            let row_ctx = DirRowCtx {
                cur_uri: cur_uri.as_ref(),
                focused_ix,
                plugin_loading,
                plugin_has_error,
                density,
                row_h,
                loc: m.ui_locale(),
                t,
            };
            let mut missing_thumbs: Vec<MediaUri> = Vec::new();
            let mut missing_local_video_thumbs: Vec<PathBuf> = Vec::new();

            let elements: Vec<AnyElement> = range
                .map(|ix| match m.catalog().rows().get(ix).cloned() {
                    Some(row) => render_dir_row(
                        &model,
                        ix,
                        row,
                        &row_ctx,
                        &mut missing_thumbs,
                        &mut missing_local_video_thumbs,
                        cx,
                    ),
                    None => div().h(px(row_h)).into_any_element(),
                })
                .collect();

            if !missing_thumbs.is_empty() || !missing_local_video_thumbs.is_empty() {
                let weak = win.model.downgrade();
                let videos = m.video_preview.defer_thumbnails(missing_local_video_thumbs);
                window.on_next_frame(move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if !missing_thumbs.is_empty() {
                            this.request_plugin_thumbnails(missing_thumbs, cx);
                        }
                        if let Some(paths) = videos.into_current_paths(&this.video_preview) {
                            this.request_local_video_thumbnails(paths, cx);
                        }
                    });
                });
            }

            if m.catalog().filter() == MediaFilter::All
                && m.catalog().search_query().trim().is_empty()
                && range_end >= total_rows.saturating_sub(4)
                && !m.catalog().items().is_empty()
                && let Some(DirRow::LoadMore {
                    plugin_id,
                    source_id,
                    folder_id,
                    next_page,
                }) = m.catalog().rows().last().cloned()
                && let ActiveSource::Plugin(ps) = m.catalog().active_source()
                && !ps.loading
                && ps.error.is_none()
                && ps.remote_search_query.is_none()
            {
                let key = AutoLoadMoreKey {
                    dir_generation: m.catalog().dir_generation(),
                    plugin_id: plugin_id.clone(),
                    source_id: source_id.clone(),
                    folder_id: folder_id.clone(),
                    next_page: next_page.clone(),
                };
                if m.catalog_ui.auto_load_more_key.as_ref() != Some(&key) {
                    let weak = win.model.downgrade();
                    window.on_next_frame(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.auto_load_more_plugin_source(
                                plugin_id, source_id, folder_id, next_page, cx,
                            );
                        });
                    });
                }
            }
            elements
        }),
    )
    .track_scroll(dir_scroll)
    .size_full();

    let empty_view = (row_count == 0 && error_card.is_none()).then(|| {
        let has_search = !m.catalog().search_query().trim().is_empty();
        let make_reset_btn = |label: &'static str| {
            bordered_button("dir-empty-reset", label, false, t).on_click(model_listener(
                model,
                |this, _, _, cx| {
                    this.app.set_filter(MediaFilter::All);
                    this.text_inputs.search_input.clear();
                    this.clear_directory_search(cx);
                },
            ))
        };
        if favorites_loading {
            return empty_list_box(
                loc.pick("正在加载收藏…", "Loading favorites…"),
                false,
                None,
                t,
            );
        }
        if filter == MediaFilter::FavoritesOnly {
            return if has_search {
                empty_list_box(
                    loc.pick("暂无匹配的目录条目", "No matching items"),
                    false,
                    Some(make_reset_btn(loc.pick("重置筛选", "Reset Filter"))),
                    t,
                )
            } else {
                empty_list_box(
                    loc.pick("暂无收藏条目", "No favorite items"),
                    false,
                    Some(make_reset_btn(loc.pick("显示全部", "Show All"))),
                    t,
                )
            };
        }
        match m.catalog().active_source() {
            ActiveSource::Plugin(ps) => {
                if ps.loading {
                    empty_list_box(
                        loc.pick("正在加载远程目录…", "Loading remote folder…"),
                        false,
                        None,
                        t,
                    )
                } else if ps.error.is_some() {
                    let retry_pid = ps.plugin_id.clone();
                    let retry_sid = ps.source_id.clone();
                    let retry_btn =
                        bordered_button("dir-empty-retry", loc.pick("重试", "Retry"), false, t)
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                this.refresh_plugin_source(&retry_pid, &retry_sid, cx);
                            }));
                    empty_list_box(
                        loc.pick("远程目录加载失败", "Failed to load remote folder"),
                        true,
                        Some(retry_btn),
                        t,
                    )
                } else if filter != MediaFilter::All
                    || has_search
                    || ps.remote_search_query.is_some()
                {
                    empty_list_box(
                        loc.pick("暂无匹配的目录条目", "No matching items"),
                        false,
                        Some(make_reset_btn(loc.pick("重置筛选", "Reset Filter"))),
                        t,
                    )
                } else {
                    empty_list_box(
                        loc.pick("此远程目录为空", "This remote folder is empty"),
                        false,
                        None,
                        t,
                    )
                }
            }
            ActiveSource::Local => {
                if m.catalog().local_dir().folder().is_none() {
                    let can_mixed = cx.can_select_mixed_files_and_dirs();
                    let actions_row = hstack(6.)
                        .flex_wrap()
                        .justify_center()
                        .when(!can_mixed, |d| {
                            d.child(
                                Button::text(
                                    "dir-empty-open-folder",
                                    loc.pick("打开文件夹", "Open Folder"),
                                    ButtonVariant::Secondary,
                                    ButtonSize::Md,
                                    t,
                                )
                                .on_click(model_listener(
                                    model,
                                    |this, _, w, cx| {
                                        this.open_folder(&OpenFolder, w, cx);
                                    },
                                )),
                            )
                        })
                        .child(
                            Button::text(
                                "dir-empty-open-file",
                                if can_mixed {
                                    loc.pick("打开文件 / 目录", "Open File / Folder")
                                } else {
                                    loc.pick("打开文件", "Open File")
                                },
                                ButtonVariant::Secondary,
                                ButtonSize::Md,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                |this, _, w, cx| {
                                    this.open_file(&OpenFile, w, cx);
                                },
                            )),
                        );

                    let quick_bookmarks: Vec<_> =
                        m.catalog().bookmarks().iter().take(3).cloned().collect();
                    let quick_recents = m.app.browse_home_recent_items(3);
                    let has_quick = !quick_bookmarks.is_empty() || !quick_recents.is_empty();
                    let cta = vstack(12.)
                        .w_full()
                        .max_w(px(340.))
                        .items_center()
                        .child(actions_row)
                        .when(has_quick, |d| {
                            d.child(
                                vstack(6.)
                                    .w_full()
                                    .pt(px(6.))
                                    .border_t_1()
                                    .border_color(t.line)
                                    .when(!quick_bookmarks.is_empty(), |col| {
                                        col.child(section_label(
                                            loc.pick("常驻书签", "Bookmarks"),
                                            t,
                                        ))
                                        .children(
                                            quick_bookmarks.into_iter().enumerate().map(
                                                |(i, bm)| {
                                                    let name = bm.name.clone();
                                                    div()
                                                        .id(("dir-empty-bm", i))
                                                        .w_full()
                                                        .min_h(t.control_h_md)
                                                        .px(px(8.))
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.))
                                                        .rounded(t.radius_sm)
                                                        .cursor_pointer()
                                                        .hover(|s| s.bg(t.hover))
                                                        .child(icon(
                                                            Icon::Bookmark,
                                                            IconSize::Sm,
                                                            t.accent,
                                                            t,
                                                        ))
                                                        .child(
                                                            ellipsis_text(name)
                                                                .flex_1()
                                                                .text_size(t.text_sm)
                                                                .text_color(t.text),
                                                        )
                                                        .on_click(model_listener(
                                                            model,
                                                            move |this, _, _, cx| {
                                                                this.open_bookmark(&bm, cx);
                                                            },
                                                        ))
                                                },
                                            ),
                                        )
                                    })
                                    .when(!quick_recents.is_empty(), |col| {
                                        col.child(section_label(loc.pick("最近播放", "Recent"), t))
                                            .children(quick_recents.into_iter().enumerate().map(
                                                |(i, item)| {
                                                    let uri = item.uri;
                                                    let stored_title = item.title;
                                                    let label = item.display_name;
                                                    let glyph = match &uri {
                                                        MediaUri::Local(p) => {
                                                            match library::kind_of(p) {
                                                                Some(Kind::Video) => Icon::Video,
                                                                Some(Kind::Photo) => Icon::Photo,
                                                                Some(Kind::Audio) => Icon::Music,
                                                                None => Icon::Folder,
                                                            }
                                                        }
                                                        MediaUri::Plugin {
                                                            plugin_id,
                                                            source_id,
                                                            ..
                                                        } => m.plugin_source_icon(
                                                            plugin_id, source_id,
                                                        ),
                                                        MediaUri::HttpUrl(_) => Icon::Link,
                                                    };
                                                    div()
                                                    .id(("dir-empty-rec", i))
                                                    .w_full()
                                                    .min_h(t.control_h_md)
                                                    .px(px(8.))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.))
                                                    .rounded(t.radius_sm)
                                                    .cursor_pointer()
                                                    .hover(|s| s.bg(t.hover))
                                                    .child(icon(
                                                        glyph,
                                                        IconSize::Sm,
                                                        t.text_dim,
                                                        t,
                                                    ))
                                                    .child(
                                                        ellipsis_text(label)
                                                            .flex_1()
                                                            .text_size(t.text_sm)
                                                            .text_color(t.text_muted),
                                                    )
                                                    .on_click(model_listener(
                                                        model,
                                                        move |this, _, _, cx| {
                                                            this.catalog_ui.sidebar_kb_active =
                                                                false;
                                                            this.open_media_uri(
                                                                &uri,
                                                                stored_title.clone(),
                                                                cx,
                                                            );
                                                            this.dismiss_floating_sidebar_if_open(
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                },
                                            ))
                                    }),
                            )
                        })
                        .into_any_element();
                    empty_list_box(
                        loc.pick("尚未打开本地文件夹", "No folder open"),
                        false,
                        Some(cta),
                        t,
                    )
                } else if filter != MediaFilter::All
                    || has_search
                    || m.catalog().photo_filter().active()
                {
                    empty_list_box(
                        loc.pick("暂无匹配的目录条目", "No matching items"),
                        false,
                        Some(make_reset_btn(loc.pick("重置筛选", "Reset Filter"))),
                        t,
                    )
                } else {
                    empty_list_box(
                        loc.pick(
                            "当前文件夹没有可播放的媒体",
                            "No playable media in this folder",
                        ),
                        false,
                        None,
                        t,
                    )
                }
            }
        }
    });
    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .children(banner)
        .map(|d| match login {
            Some(card) => d.child(card),
            None => d
                .children(error_card)
                .when(dimmed_last_seen, |d| {
                    d.child(
                        hbetween(6.)
                            .w_full()
                            .flex_none()
                            .px(px(10.))
                            .pt(px(10.))
                            .pb(px(4.))
                            .child(section_label(loc.pick("上次看到的内容", "Last Seen"), t))
                            .child(
                                div()
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint)
                                    .child(loc.pick("离线", "Offline")),
                            ),
                    )
                })
                .children(filters)
                .when(m.catalog().photo_filter().active(), |d| {
                    d.child(
                        hstack(4.).px(px(10.)).pb(px(4.)).child(
                            bordered_button(
                                "dir-clear-photo-filter",
                                loc.pick("清除照片筛选", "Clear photo filters"),
                                true,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                |this, _, _, cx| {
                                    this.change_photo_filter(Default::default(), cx);
                                },
                            )),
                        ),
                    )
                })
                .child(
                    div()
                        .relative()
                        .w_full()
                        .flex_1()
                        .min_h(px(0.))
                        .children(empty_view)
                        .when(row_count > 0, |d| {
                            d.child(
                                div()
                                    .size_full()
                                    .when(dimmed_last_seen, |inner| inner.opacity(0.45))
                                    .child(list),
                            )
                            .children(scrollbar)
                        }),
                ),
        })
}

#[cfg(test)]
mod tests {
    use iris_app::DirRow;
    use iris_core::catalog::{CatalogItem, CatalogItemKind, MediaFilter};
    use iris_core::library::Kind;
    use iris_core::media_uri::MediaUri;

    use super::{
        directory_action_id, directory_row_present, format_tab_count, item_meta,
        item_meta_with_description, should_show_filter_chips,
    };

    #[test]
    fn filter_chips_auto_hide_for_empty_or_single_category_and_show_for_mixed_or_active_filter() {
        // Empty folder / fresh launch: hidden unless an explicit filter is active.
        assert!(!should_show_filter_chips(
            [0, 0, 0, 0, 0],
            MediaFilter::All,
            false
        ));
        assert!(!should_show_filter_chips(
            [0, 0, 0, 0, 0],
            MediaFilter::All,
            true
        ));
        assert!(should_show_filter_chips(
            [0, 0, 0, 0, 0],
            MediaFilter::FavoritesOnly,
            false
        ));

        // Single media category with 0 favorites: hidden under All, shown if filtered.
        assert!(!should_show_filter_chips(
            [12, 12, 0, 0, 0],
            MediaFilter::All,
            true
        ));
        assert!(!should_show_filter_chips(
            [8, 0, 0, 8, 0],
            MediaFilter::All,
            true
        ));
        assert!(should_show_filter_chips(
            [12, 12, 0, 0, 0],
            MediaFilter::Video,
            true
        ));

        // Single media category + favorites, or >= 2 media categories: shown.
        assert!(should_show_filter_chips(
            [12, 12, 0, 0, 2],
            MediaFilter::All,
            true
        ));
        assert!(should_show_filter_chips(
            [7, 3, 1, 3, 0],
            MediaFilter::All,
            true
        ));
    }

    #[test]
    fn format_tab_count_omits_zero_and_compacts_large_counts() {
        assert_eq!(format_tab_count(0), None);
        assert_eq!(format_tab_count(1), Some("1".into()));
        assert_eq!(format_tab_count(999), Some("999".into()));
        assert_eq!(format_tab_count(1_000), Some("1k+".into()));
        assert_eq!(format_tab_count(12_500), Some("12k+".into()));
        assert_eq!(format_tab_count(1_000_000), Some("1m+".into()));
        assert_eq!(format_tab_count(2_500_000), Some("2m+".into()));
    }

    #[test]
    fn item_meta_formats_subtitle_and_duration_cleanly() {
        let base = |subtitle: Option<&str>, duration: Option<f64>| CatalogItem {
            uri: MediaUri::HttpUrl("https://example.com/a.mp4".into()),
            name: "Demo".into(),
            kind: CatalogItemKind::Media(Kind::Video),
            size: 0,
            modified_secs: 0,
            duration,
            subtitle: subtitle.map(str::to_owned),
            is_live: false,
            variants: Vec::new(),
        };
        assert_eq!(
            item_meta(&base(Some("1080p"), Some(125.0))),
            Some("1080p · 02:05".into())
        );
        assert_eq!(
            item_meta(&base(Some("Author"), None)),
            Some("Author".into())
        );
        assert_eq!(item_meta(&base(None, Some(3661.0))), Some("1:01:01".into()));
        assert_eq!(item_meta(&base(Some("  "), Some(0.0))), None);
        assert_eq!(
            item_meta_with_description(&base(None, Some(90.0)), Some("Season 1 Premiere")),
            Some("Season 1 Premiere · 01:30".into())
        );
        assert_eq!(
            item_meta_with_description(
                &base(Some("1080p"), Some(90.0)),
                Some("Ignored when subtitle present")
            ),
            Some("1080p · 01:30".into())
        );
        assert_eq!(
            item_meta_with_description(&base(None, None), Some("  ")),
            None
        );
    }

    #[test]
    fn narrow_sidebar_collapses_multi_source_tabs_and_compacts_row_density() {
        use iris_core::settings::SidebarRowDensity;

        assert!(super::should_collapse_source_tabs(2, 271.9));
        assert!(super::should_collapse_source_tabs(4, 220.0));
        assert!(!super::should_collapse_source_tabs(1, 220.0));
        assert!(!super::should_collapse_source_tabs(3, 272.0));

        assert_eq!(
            super::effective_sidebar_row_density(SidebarRowDensity::Comfortable, 271.9),
            SidebarRowDensity::Compact
        );
        assert_eq!(
            super::effective_sidebar_row_density(SidebarRowDensity::Comfortable, 272.0),
            SidebarRowDensity::Comfortable
        );
        assert_eq!(
            super::effective_sidebar_row_density(SidebarRowDensity::Compact, 320.0),
            SidebarRowDensity::Compact
        );
    }

    #[test]
    fn directory_action_ids_follow_uri_and_stale_rows_are_rejected() {
        let first = MediaUri::Local("/tmp/first.mp4".into());
        let second = MediaUri::Local("/tmp/second.mp4".into());
        assert_eq!(
            directory_action_id("dir-fav", &first, "favorite"),
            directory_action_id("dir-fav", &first, "favorite")
        );
        assert_ne!(
            directory_action_id("dir-fav", &first, "favorite"),
            directory_action_id("dir-fav", &second, "favorite")
        );
        let rows = vec![DirRow::Item(CatalogItem {
            uri: second.clone(),
            name: "second".into(),
            kind: CatalogItemKind::Media(Kind::Video),
            size: 0,
            modified_secs: 0,
            duration: None,
            subtitle: None,
            is_live: false,
            variants: Vec::new(),
        })];
        assert!(!directory_row_present(&rows, &first));
        assert!(directory_row_present(&rows, &second));
    }
}
