//! Native panel contents. The shared panel deck owns placement, tabs and resize.
mod catalog_sync;
mod files;
pub(in crate::ui) mod playlist;
mod queue;
pub(in crate::ui) use queue::drop_zone as queue_drop_zone;
mod sources;
pub(in crate::ui) use sources::format_add_provider_label;

use crate::ui::kit::IconSize;
pub(in crate::ui) use playlist::{PlaylistNavKey, initial_playlist_focus, step_playlist_focus};

use gpui::{
    App, Context, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::ActiveSource;
use iris_core::catalog::SidebarMode;
use iris_core::library::{SortBy, SortOrder};
use iris_core::locale::UiLocale;

use super::WindowShell;
use super::context_menu::ContextTarget;
use super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::kit::{Button, ellipsis_text, icon, stable_element_id, tip};
use super::state::BrowsePage;
use super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{SPACE_XS, ThemeTokens};

const FILES_BAR_PAD_X: f32 = 6.;
const FOLDER_SWITCHER_PAD_X: f32 = 5.;
const FOLDER_SWITCHER_GAP: f32 = 5.;
const BAR_TOOLS_GAP: f32 = 2.;

fn open_sidebar_folder_menu(
    this: &mut WindowShell,
    ev: &MouseDownEvent,
    w: &mut Window,
    cx: &mut Context<WindowShell>,
) {
    this.toggle_context_menu_at(
        ev.position,
        ContextTarget::SidebarFolder,
        |target| matches!(target, ContextTarget::SidebarFolder),
        w,
        cx,
    );
}

fn files_action_bar(
    model: &Entity<WindowShell>,
    window: &Window,
    hide_dividers: bool,
    compact_header: bool,
    t: ThemeTokens,
    cx: &App,
) -> Option<Div> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let is_local_or_archive =
        m.catalog().active_source().is_local() || m.catalog().active_source().is_archive();
    let is_archive = m.catalog().active_source().is_archive();
    let search_open = m.text_inputs.search_open;
    let show_home_crumb = m.app.exclusive_sidebar_plugin().is_none();
    let metrics = sidebar_chrome_metrics(compact_header);

    let bar_h = f32::from(t.control_h_sm) + metrics.files_bar_extra_h;
    if search_open {
        let remote_searchable = matches!(
            m.catalog().active_source(),
            ActiveSource::Plugin(ps) if ps.supports_search
        );
        let placeholder = if remote_searchable {
            loc.pick("筛选（Enter 远程搜索）…", "Filter (Enter remote)…")
        } else {
            loc.pick("筛选当前列表…", "Filter list…")
        };
        return Some(
            div()
                .w_full()
                .min_h(px(bar_h))
                .flex_none()
                .px(px(FILES_BAR_PAD_X))
                .py(px(metrics.files_bar_pad_y))
                .flex()
                .items_center()
                .gap(px(SPACE_XS))
                .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
                .child(div().flex_1().min_w_0().child(render_text_field(
                    model,
                    TextFieldSpec {
                        id: "sidebar-search-input".into(),
                        kind: TextFieldKind::Search,
                        placeholder: placeholder.into(),
                        height: t.control_h_sm,
                        leading_icon: Some(Icon::Search),
                        borderless: false,
                    },
                    Some(window),
                    cx,
                )))
                .child(
                    Button::compact_icon("sb-search-close", Icon::Close, t)
                        .tooltip(tip(
                            loc.pick("退出筛选", "Close Filter"),
                            Some("Esc".into()),
                        ))
                        .stop_mouse_down(MouseButton::Left)
                        .on_click(model_listener(model, |this, _, w, cx| {
                            this.toggle_search(&super::actions::ToggleSearch, w, cx);
                        })),
                ),
        );
    }

    let active_sort = m.catalog().active_sort();
    let sort_active = if is_local_or_archive {
        active_sort.is_some_and(|sort| sort != (SortBy::Name, SortOrder::Asc))
    } else {
        active_sort.is_some()
    };
    let sort_tip = match active_sort {
        Some((by, order)) => {
            let sort_by_label = match by {
                SortBy::Name => loc.pick("名称", "Name"),
                SortBy::Modified => loc.pick("修改时间", "Modified"),
                SortBy::Size => loc.pick("文件大小", "Size"),
                SortBy::DateTaken => loc.pick("拍摄时间", "Date taken"),
            };
            let sort_order_label = match order {
                SortOrder::Asc => loc.pick("升序", "Asc"),
                SortOrder::Desc => loc.pick("降序", "Desc"),
            };
            let note = if by == SortBy::DateTaken {
                if m.catalog_ui.capture_sort.is_some() {
                    loc.pick(" · 正在读取本地照片", " · Reading local photos")
                } else {
                    loc.pick(
                        " · 仅本地目录，缺失时间排末，队列不变",
                        " · Local folders only, undated last, queue unchanged",
                    )
                }
            } else {
                ""
            };
            match loc {
                UiLocale::ZhHans => {
                    format!("排序：按{sort_by_label} · {sort_order_label}{note}（点击切换）")
                }
                UiLocale::En => {
                    format!("Sort: {sort_by_label} · {sort_order_label}{note} (click to cycle)")
                }
            }
        }
        None => loc
            .pick(
                "排序：默认顺序（点击切换）",
                "Sort: Source order (click to cycle)",
            )
            .to_string(),
    };
    let sort_button = Button::compact_icon("sb-sort", Icon::Sort, t)
        .selected(sort_active)
        .accent_when_selected(true)
        .tooltip(tip(sort_tip, None))
        .on_click(model_listener(model, |this, _, _, cx| this.cycle_sort(cx)));
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let sort_button = super::controls::anchor_wrap(m.chrome.probes.photo_sort.clone(), sort_button);
    let bookmark = m.catalog().current_location_bookmark().cloned();
    let is_bookmarked = bookmark.is_some();
    let comfortable_rows = m.settings().sidebar_row_density.is_comfortable();
    let folder_menu_open = matches!(
        m.overlays.context_menu.as_ref().map(|cm| &cm.target),
        Some(ContextTarget::SidebarFolder)
    );
    let title = m.catalog().sidebar_header_title();
    let hint_search = m.key_hint("toggle_search");

    Some(
        div()
            .w_full()
            .min_h(px(bar_h))
            .flex_none()
            .pl(px(FILES_BAR_PAD_X))
            .pr(px(FILES_BAR_PAD_X))
            .py(px(metrics.files_bar_pad_y))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(SPACE_XS))
            .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
            .when(show_home_crumb, |d| d.child(home_crumb(model, loc, t)))
            .child(
                div()
                    .id("sb-folder-switcher")
                    .flex_1()
                    .min_w_0()
                    .h(t.control_h_sm)
                    .px(px(FOLDER_SWITCHER_PAD_X))
                    .flex()
                    .items_center()
                    .gap(px(FOLDER_SWITCHER_GAP))
                    .rounded(t.radius_sm)
                    .cursor_pointer()
                    .when(folder_menu_open, |d| d.bg(t.selected))
                    .when(!folder_menu_open, |d| d.hover(|s| s.bg(t.hover)))
                    .tooltip(tip(
                        loc.pick("目录操作与常驻书签切换", "Folder Actions & Bookmarks"),
                        None,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        model_listener(model, open_sidebar_folder_menu),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        model_listener(model, open_sidebar_folder_menu),
                    )
                    .child(icon(
                        if is_local_or_archive {
                            Icon::Folder
                        } else {
                            Icon::Globe
                        },
                        IconSize::Sm,
                        if is_archive {
                            t.accent
                        } else if is_local_or_archive {
                            t.text_dim
                        } else {
                            t.accent
                        },
                        t,
                    ))
                    .child(
                        ellipsis_text(title)
                            .flex_1()
                            .text_size(t.text_sm)
                            .text_color(t.text),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child("▾"),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(BAR_TOOLS_GAP))
                    .child(
                        Button::compact_icon("sb-search", Icon::Search, t)
                            .tooltip(tip(
                                super::strings::actions::action_title(loc, "toggle_search"),
                                hint_search,
                            ))
                            .on_click(model_listener(model, |this, _, w, cx| {
                                this.toggle_search(&super::actions::ToggleSearch, w, cx);
                            })),
                    )
                    .child(sort_button)
                    .child(
                        Button::compact_icon(
                            ("sb-density", usize::from(comfortable_rows)),
                            Icon::Filmstrip,
                            t,
                        )
                        .selected(comfortable_rows)
                        .accent_when_selected(true)
                        .tooltip(tip(
                            if comfortable_rows {
                                loc.pick("切换紧凑列表 (1×)", "Switch to Compact List (1×)")
                            } else {
                                loc.pick("切换大封面列表 (2×)", "Switch to Large Cover List (2×)")
                            },
                            None,
                        ))
                        .stop_mouse_down(MouseButton::Left)
                        .on_click(model_listener(
                            model,
                            |this, _, _, cx| {
                                let (_, wb) = this.app.workbench_mut().toggle_sidebar_row_density();
                                this.apply_workbench_changes(wb, None, cx);
                            },
                        )),
                    )
                    .child(
                        Button::compact_icon(
                            stable_element_id("sb-pin", &bookmark),
                            Icon::Bookmark,
                            t,
                        )
                        .selected(is_bookmarked)
                        .accent_when_selected(true)
                        .tooltip(tip(
                            if is_bookmarked {
                                loc.pick("已固定为书签（点击移除）", "Bookmarked (click to remove)")
                            } else {
                                loc.pick("固定当前目录到常驻书签", "Pin Folder to Bookmarks")
                            },
                            None,
                        ))
                        .on_click(model_listener(
                            model,
                            move |this, _, _, cx| {
                                this.toggle_current_location_bookmark(bookmark.as_ref(), cx);
                            },
                        )),
                    )
                    .child(
                        Button::compact_icon("sb-folder-more", Icon::More, t)
                            .selected(folder_menu_open)
                            .tooltip(tip(
                                loc.pick(
                                    "刷新 / 打开文件或目录 / 在文件管理器中显示",
                                    "Refresh / Open File or Folder / Reveal",
                                ),
                                None,
                            ))
                            .on_left_down(model_listener(model, open_sidebar_folder_menu)),
                    ),
            ),
    )
}

/// 「首页 /」 breadcrumb leading back to the 浏览 home.
pub(in crate::ui) fn home_crumb(model: &Entity<WindowShell>, loc: UiLocale, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(SPACE_XS))
        .child(
            div()
                .id("sb-crumb-home")
                .px(px(SPACE_XS))
                .h(t.control_h_sm)
                .flex()
                .items_center()
                .rounded(t.radius_sm)
                .cursor_pointer()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .hover(|s| s.bg(t.hover).text_color(t.text))
                .child(loc.pick("首页", "Home"))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.cancel_inline_plugin_form(Some(w), cx);
                    this.show_browse_page(BrowsePage::Home, cx);
                })),
        )
        .child(
            div()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child("/"),
        )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct SidebarChromeMetrics {
    pub(in crate::ui) files_bar_pad_y: f32,
    pub(in crate::ui) files_bar_extra_h: f32,
    pub(in crate::ui) home_row_h: f32,
}

/// Computes responsive sidebar chrome heights/margins for normal vs compact (`vp_h < 480`) windows.
pub(in crate::ui) fn sidebar_chrome_metrics(compact_header: bool) -> SidebarChromeMetrics {
    if compact_header {
        SidebarChromeMetrics {
            files_bar_pad_y: 1.,
            files_bar_extra_h: 2.,
            home_row_h: 28.,
        }
    } else {
        SidebarChromeMetrics {
            files_bar_pad_y: 3.,
            files_bar_extra_h: 8.,
            home_row_h: 32.,
        }
    }
}

/// The two-page switch at the top of the sidebar.
impl WindowShell {
    /// The 浏览 page's view after the exclusive-preset (刷剧模式) lock: the owning
    /// plugin's location, or its panel when it has no sources. No 首页 there.
    pub(in crate::ui) fn effective_browse_page(&self) -> BrowsePage {
        let Some(pid) = self.app.exclusive_sidebar_plugin() else {
            if self.catalog_ui.browse_page_gen != self.catalog().dir_generation() {
                return BrowsePage::Location;
            }
            if self.catalog_ui.browse_page == BrowsePage::InlineForm
                && self.catalog_ui.inline_form.is_none()
            {
                return BrowsePage::Home;
            }
            return self.catalog_ui.browse_page.clone();
        };
        let on_own_location = matches!(
            self.catalog().active_source(),
            ActiveSource::Plugin(ps) if ps.plugin_id == pid
        );
        match &self.catalog_ui.browse_page {
            BrowsePage::PluginPanel(p) if p == pid => BrowsePage::PluginPanel(p.clone()),
            _ if on_own_location => BrowsePage::Location,
            _ if self.plugin_has_sources(pid) => BrowsePage::Location,
            _ => BrowsePage::PluginPanel(pid.to_owned()),
        }
    }

    pub(in crate::ui) fn plugin_has_sources(&self, plugin_id: &str) -> bool {
        self.plugins()
            .browsable_media_sources()
            .iter()
            .any(|s| s.plugin_id == plugin_id)
    }

    /// Plugin whose sidebar panel is on screen, if any.
    pub(in crate::ui) fn visible_plugin_panel(&self) -> Option<String> {
        if !self.native_panel_visible(SidebarMode::Browse) {
            return None;
        }
        match self.effective_browse_page() {
            BrowsePage::PluginPanel(pid) => Some(pid),
            _ => None,
        }
    }

    /// Opens a 浏览 view (and the sidebar page that holds it).
    pub(in crate::ui) fn show_browse_page(&mut self, page: BrowsePage, cx: &mut Context<Self>) {
        self.catalog_ui.browse_page = page;
        self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
        self.catalog_ui.source_tab_dropdown_open = false;
        self.plugin_ui.active_slider_drag = None;
        self.app.catalog_mut().set_sidebar_mode(SidebarMode::Browse);
        self.focus_native_panel(SidebarMode::Browse, cx);
        self.sync_exclusive_sidebar_location(cx);
        self.sync_view_timer(cx);
        self.notify_ui(cx);
    }
}

pub(in crate::ui) fn render_panel(
    model: &Entity<WindowShell>,
    mode: SidebarMode,
    width: f32,
    height: f32,
    window: &Window,
    cx: &App,
) -> gpui::AnyElement {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let hide_dividers = m.hide_shell_dividers();
    let compact_header = iris_app::sidebar_compact_height_at(height);
    let scrollbar_right_inset = 5.;
    let browse_page = m.effective_browse_page();
    let mode_actions = match (mode, &browse_page) {
        (SidebarMode::Browse, BrowsePage::Location)
            if m.catalog().active_source().is_local()
                || m.catalog().active_source().is_archive() =>
        {
            files_action_bar(model, window, hide_dividers, compact_header, t, cx)
        }
        _ => None,
    };

    let body = match (mode, browse_page) {
        (SidebarMode::Playlist, _) => {
            playlist::render_playlist_page(model, scrollbar_right_inset, compact_header, cx)
                .into_any_element()
        }
        (SidebarMode::Browse, BrowsePage::Home) => {
            sources::render_browse_home(model, compact_header, cx).into_any_element()
        }
        (SidebarMode::Browse, BrowsePage::Location) => files::render_sidebar_files(
            model,
            scrollbar_right_inset,
            compact_header,
            width,
            window,
            cx,
        )
        .into_any_element(),
        (SidebarMode::Browse, BrowsePage::PluginPanel(pid)) => {
            sources::render_plugin_panel_page(model, &pid, compact_header, window, cx)
                .into_any_element()
        }
        (SidebarMode::Browse, BrowsePage::InlineForm) => {
            super::plugin_ui::render_inline_plugin_form(model, window, cx).into_any_element()
        }
    };

    div()
        .id(match mode {
            SidebarMode::Browse => "files-panel",
            SidebarMode::Playlist => "playlist-panel",
        })
        .relative()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(t.sidebar_bg)
        .capture_any_mouse_down(model_listener(
            model,
            move |this, ev: &MouseDownEvent, w, cx| {
                if ev.button == MouseButton::Left && !this.has_blocking_overlay() {
                    this.app.catalog_mut().set_sidebar_mode(mode);
                    if mode == SidebarMode::Browse && this.catalog_ui.sidebar_kb_active {
                        this.catalog_ui.sidebar_kb_active = false;
                        this.notify_ui(cx);
                    }
                    if !this.text_inputs.is_any_focused(w) {
                        this.focus.focus(w, cx);
                    }
                }
            },
        ))
        // The field consumes its own presses. Other sidebar clicks never reach
        // the window's focus handler, so release text entry here.
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, _, window, cx| {
                this.leave_directory_search(window, cx);
                cx.stop_propagation();
            }),
        )
        .children(mode_actions)
        .child(body)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    #[test]
    fn compact_sidebar_chrome_metrics_tighten_header_for_short_windows() {
        let normal = super::sidebar_chrome_metrics(false);
        let compact = super::sidebar_chrome_metrics(true);
        assert_eq!(normal.home_row_h, 32.);
        assert_eq!(compact.home_row_h, 28.);
        assert!(compact.files_bar_extra_h < normal.files_bar_extra_h);
    }
}
