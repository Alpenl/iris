//! Plugin source location header banner (breadcrumbs, status/settings tools,
//! search row, multi-source tabs/dropdown), error recovery card, and login card.

use gpui::{
    AnyElement, App, Div, ElementId, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_app::sidebar_pages::is_standalone_location_source;
use iris_app::{PluginSourceView, SourceError, SourceErrorKind, SourceHealth, UiLocale};

use super::super::home_crumb;
use super::should_collapse_source_tabs;
use crate::assets::Icon;
use crate::theme::{SPACE_SM, SPACE_XS, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::context_menu::{ContextMenu, ContextTarget};
use crate::ui::kit::IconSize;
use crate::ui::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use crate::ui::kit::{Button, ButtonSize, ButtonVariant, ellipsis_text, hstack, icon, tip, vstack};
use crate::ui::plugin_runtime::sources::render_source_filters;
use crate::ui::state::BrowsePage;
use crate::ui::views::model_listener;

const CRUMB_MAX_W: f32 = 120.;
const CRUMB_LEAF_MAX_W: f32 = 140.;
const CRUMB_PAD_X: f32 = 3.;
const CRUMB_PAD_Y: f32 = 1.;
const STATUS_DOT_SIZE: f32 = 6.;
const ERROR_DOT_SIZE: f32 = 7.;
const BANNER_PAD_X: f32 = 10.;
const BANNER_PAD_Y_COMPACT: f32 = 3.;
const BANNER_PAD_Y: f32 = 6.;
const BANNER_GAP: f32 = 6.;
const TAB_ROW_H: f32 = 24.;
const DROPDOWN_PAD: f32 = 2.;
const LOGIN_CARD_PAD: f32 = 14.;

pub(super) struct SourceBannerSpec<'a> {
    pub(super) ps: &'a PluginSourceView,
    pub(super) has_source_filters: bool,
    pub(super) has_rows: bool,
    pub(super) hide_dividers: bool,
    pub(super) compact_header: bool,
    pub(super) sidebar_w: f32,
}

struct SourceToolFlags {
    standalone: bool,
    loading_folder: bool,
    configurable: bool,
    removable: bool,
    has_panel: bool,
}

fn render_source_breadcrumbs(
    model: &Entity<WindowShell>,
    ps: &PluginSourceView,
    standalone: bool,
    exclusive: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> Div {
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
            .max_w(px(CRUMB_MAX_W))
            .min_w_0()
            .px(px(CRUMB_PAD_X))
            .py(px(CRUMB_PAD_Y))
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
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(SPACE_XS))
        .when(!exclusive, |d| d.child(home_crumb(model, loc, t)));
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
                    .max_w(px(CRUMB_LEAF_MAX_W))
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
    crumbs
}

fn render_source_tools(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    ps: &PluginSourceView,
    flags: SourceToolFlags,
    loc: UiLocale,
    t: ThemeTokens,
) -> Div {
    let mut tools = hstack(SPACE_XS).flex_none();
    if flags.standalone {
        let (dot_col, status_label) = if flags.loading_folder {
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
                crate::ui::plugin_ui::connected_green(t),
                loc.pick("已连接", "Connected"),
            )
        } else {
            (t.text_faint, loc.pick("未连接", "Idle"))
        };
        tools = tools.child(
            hstack(SPACE_XS)
                .id("src-conn-status")
                .flex_none()
                .tooltip(tip(status_label, None))
                .child(
                    div()
                        .flex_none()
                        .size(px(STATUS_DOT_SIZE))
                        .rounded_full()
                        .bg(dot_col),
                )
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
        let configurable = flags.configurable;
        let removable = flags.removable;
        let menu_open = matches!(
            m.overlays.context_menu.as_ref().map(|cm| &cm.target),
            Some(ContextTarget::PluginSource {
                plugin_id,
                source_id,
                ..
            }) if plugin_id == &ps.plugin_id && source_id == &ps.source_id
        );
        return tools.child(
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
    }

    if flags.configurable {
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
    if flags.has_panel {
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
    tools
}

fn render_source_search_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    ps: &PluginSourceView,
    standalone: bool,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    let loc = m.ui_locale();
    if m.text_inputs.search_open {
        return Some(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(SPACE_XS))
                .child(
                    div().flex_1().min_w_0().child(render_text_field(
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
                            this.toggle_search(&crate::ui::actions::ToggleSearch, w, cx);
                        })),
                )
                .into_any_element(),
        );
    }

    if !ps.supports_search {
        return None;
    }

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
            .px(px(SPACE_SM))
            .flex()
            .items_center()
            .gap(px(BANNER_GAP))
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
                this.toggle_search(&crate::ui::actions::ToggleSearch, w, cx);
            }))
            .into_any_element(),
    )
}

fn render_source_tabs_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    ps: &PluginSourceView,
    sources: Vec<(String, String)>,
    sidebar_w: f32,
    t: ThemeTokens,
) -> Option<Div> {
    if sources.len() <= 1 {
        return None;
    }
    let dropdown_open = m.catalog_ui.source_tab_dropdown_open;
    if should_collapse_source_tabs(sources.len(), sidebar_w) {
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
            .h(px(TAB_ROW_H))
            .px(px(SPACE_SM))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(BANNER_GAP))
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
                .p(px(DROPDOWN_PAD))
                .flex()
                .flex_col()
                .gap(px(DROPDOWN_PAD))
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
                        .h(px(TAB_ROW_H))
                        .px(px(SPACE_SM))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(BANNER_GAP))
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
        return Some(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(SPACE_XS))
                .child(trigger)
                .children(menu),
        );
    }

    Some(
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(SPACE_XS))
            .children(sources.into_iter().enumerate().map(|(i, (sid, label))| {
                let active = sid == ps.source_id;
                let pid = ps.plugin_id.clone();
                div()
                    .id(("src-tab", i))
                    .h(px(TAB_ROW_H))
                    .px(px(SPACE_SM))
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
            })),
    )
}

/// Plugin location header: 「首页 / 插件名 / 文件夹…」 breadcrumbs with the settings gear,
/// the search box of searchable sources, the source tab row, filters and load state.
pub(super) fn source_banner(
    model: &Entity<WindowShell>,
    spec: SourceBannerSpec<'_>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let SourceBannerSpec {
        ps,
        has_source_filters,
        has_rows,
        hide_dividers,
        compact_header,
        sidebar_w,
    } = spec;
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

    let crumbs = render_source_breadcrumbs(model, ps, standalone, exclusive, loc, t);
    let tools = render_source_tools(
        model,
        m,
        ps,
        SourceToolFlags {
            standalone,
            loading_folder,
            configurable,
            removable,
            has_panel,
        },
        loc,
        t,
    );
    let crumb_row = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(BANNER_GAP))
        .child(crumbs)
        .child(tools);
    let search_row = render_source_search_row(model, m, ps, standalone, window, t, cx);
    let tab_row = (!standalone)
        .then(|| render_source_tabs_row(model, m, ps, sources, sidebar_w, t))
        .flatten();

    div()
        .w_full()
        .flex_none()
        .px(px(BANNER_PAD_X))
        .py(px(if compact_header {
            BANNER_PAD_Y_COMPACT
        } else {
            BANNER_PAD_Y
        }))
        .flex()
        .flex_col()
        .gap(px(if compact_header { SPACE_XS } else { BANNER_GAP }))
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
pub(super) fn source_error_recovery_card(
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
    let actions = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(BANNER_GAP));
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
        .px(px(BANNER_PAD_X))
        .pt(px(SPACE_SM))
        .flex()
        .flex_col()
        .child(
            vstack(SPACE_SM)
                .w_full()
                .p(px(BANNER_PAD_X))
                .rounded(t.radius_md)
                .bg(t.card_bg)
                .border_1()
                .border_color(t.danger)
                .child(
                    hstack(BANNER_GAP)
                        .w_full()
                        .child(
                            div()
                                .flex_none()
                                .size(px(ERROR_DOT_SIZE))
                                .rounded_full()
                                .bg(t.danger),
                        )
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
pub(super) fn login_card(
    model: &Entity<WindowShell>,
    ps: &PluginSourceView,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let loc = model.read(cx).ui_locale();
    let pid = ps.plugin_id.clone();
    let cmd = ps.auth_command_id.clone();
    let hint = ps.auth_hint.clone().unwrap_or_else(|| {
        loc.pick("登录后查看内容", "Sign in to see this content")
            .into()
    });
    div().size_full().p(px(BANNER_PAD_X)).child(
        vstack(BANNER_PAD_X)
            .w_full()
            .p(px(LOGIN_CARD_PAD))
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
