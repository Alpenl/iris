//! Docked and fullscreen-floating workbench sidebar: a two-page switch
//! (播放列表 / 浏览), the browse page's home / location / plugin panel views,
//! and the drag-resize handle.

mod catalog_sync;
mod entries;
mod files;
mod playlist;
mod queue;
mod sources;

use crate::ui::kit::IconSize;
pub(in crate::ui) use entries::{
    can_merge_entries_into_controls_header, sidebar_bottom_entries_pinned,
    sidebar_entries_bar_height,
};
pub(in crate::ui) use playlist::{
    PlaylistFocusTarget, PlaylistNavKey, clamp_playlist_focus, initial_playlist_focus,
    step_playlist_focus,
};

use gpui::{
    App, Context, CursorStyle, Div, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_app::ActiveSource;
use iris_core::catalog::SidebarMode;
use iris_core::library::{SortBy, SortOrder};
use iris_core::locale::UiLocale;
use iris_core::settings::Side;

use self::entries::{
    render_minimal_controls_crown, render_sidebar_entries, resolve_sidebar_entries_position,
    should_show_sidebar_bottom_entries,
};
use super::context_menu::{ContextMenu, ContextTarget};
use super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::kit::{compact_icon_button, ellipsis_text, icon, tip};
use super::state::BrowsePage;
use super::views::model_listener;
use super::{IrisWindow, WindowShell};
use crate::assets::Icon;
use crate::platform;
use crate::theme::ThemeTokens;

const SIDEBAR_RESIZE_HANDLE_W: f32 = 4.;

/// Returns whether the docked sidebar must reserve a dedicated frameless `t.titlebar_h` top
/// header spacer for Minimal-mode (`TitlebarMode::Hidden`) window controls:
/// - macOS (`is_macos = true`): top-left 4 controls (3 native traffic lights + `Pin`) on `Side::Left`.
/// - Windows (`is_macos = false`): top-right 4 controls (`Pin` + `Min`/`Max`/`Close`) on `Side::Right`.
///
/// Reserving a full-width top header spacer instead of taking horizontal padding from `mode_strip`
/// or `sidebar_entries` keeps sidebar tabs and fallback entries uncrushed even at minimum `160px`
/// width, while keeping opposite-side sidebars and fullscreen floating sidebars untouched.
pub(in crate::ui) fn sidebar_needs_window_controls_header(
    is_macos: bool,
    windowed_titlebar_hidden: bool,
    floating: bool,
    side: Side,
) -> bool {
    if !windowed_titlebar_hidden || floating {
        return false;
    }
    if is_macos {
        side == Side::Left
    } else {
        side == Side::Right
    }
}

fn open_sidebar_folder_menu(
    this: &mut WindowShell,
    ev: &MouseDownEvent,
    w: &mut Window,
    cx: &mut Context<WindowShell>,
) {
    if matches!(
        this.overlays.context_menu.as_ref().map(|m| &m.target),
        Some(ContextTarget::SidebarFolder)
    ) {
        this.overlays.context_menu = None;
        this.overlays.context_menu_index = None;
    } else {
        this.overlays.open_context_menu(ContextMenu {
            pos: ev.position,
            target: ContextTarget::SidebarFolder,
        });
    }
    this.reconcile_input_focus(w, cx);
    cx.stop_propagation();
    this.notify_ui(cx);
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
    let is_local = m.catalog().active_source().is_local();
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
                .px(px(6.))
                .py(px(metrics.files_bar_pad_y))
                .flex()
                .items_center()
                .gap(px(4.))
                .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
                .child(div().flex_1().min_w(px(0.)).child(render_text_field(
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
                    compact_icon_button("sb-search-close", Icon::Close, false, false, t)
                        .tooltip(tip(
                            loc.pick("退出筛选", "Close Filter"),
                            Some("Esc".into()),
                        ))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(model_listener(model, |this, _, w, cx| {
                            this.toggle_search(&super::actions::ToggleSearch, w, cx);
                        })),
                ),
        );
    }

    let active_sort = m.catalog().active_sort();
    let sort_active = if is_local {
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
    let sort_button = compact_icon_button("sb-sort", Icon::Sort, sort_active, true, t)
        .tooltip(tip(sort_tip, None))
        .on_click(model_listener(model, |this, _, _, cx| this.cycle_sort(cx)));
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let sort_button = super::controls::anchor_wrap(m.chrome.probes.photo_sort.clone(), sort_button);
    let is_bookmarked = m.catalog().current_location_bookmark_id().is_some();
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
            .pl(px(6.))
            .pr(px(6.))
            .py(px(metrics.files_bar_pad_y))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
            .when(show_home_crumb, |d| d.child(home_crumb(model, loc, t)))
            .child(
                div()
                    .id("sb-folder-switcher")
                    .flex_1()
                    .min_w(px(0.))
                    .h(t.control_h_sm)
                    .px(px(5.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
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
                        if is_local { Icon::Folder } else { Icon::Globe },
                        IconSize::Sm,
                        if is_local { t.text_dim } else { t.accent },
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
                    .gap(px(2.))
                    .child(
                        compact_icon_button("sb-search", Icon::Search, false, false, t)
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
                        compact_icon_button(
                            ("sb-density", usize::from(comfortable_rows)),
                            Icon::Filmstrip,
                            comfortable_rows,
                            true,
                            t,
                        )
                        .tooltip(tip(
                            if comfortable_rows {
                                loc.pick("切换紧凑列表 (1×)", "Switch to Compact List (1×)")
                            } else {
                                loc.pick("切换大封面列表 (2×)", "Switch to Large Cover List (2×)")
                            },
                            None,
                        ))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(model_listener(
                            model,
                            |this, _, _, cx| {
                                let (_, wb) = this.app.workbench_mut().toggle_sidebar_row_density();
                                this.apply_workbench_changes(wb, None, cx);
                            },
                        )),
                    )
                    .child(
                        compact_icon_button(
                            ("sb-pin", usize::from(is_bookmarked)),
                            Icon::Bookmark,
                            is_bookmarked,
                            true,
                            t,
                        )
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
                            |this, _, _, cx| {
                                this.toggle_current_location_bookmark(cx);
                            },
                        )),
                    )
                    .child(
                        compact_icon_button(
                            "sb-folder-more",
                            Icon::More,
                            folder_menu_open,
                            false,
                            t,
                        )
                        .tooltip(tip(
                            loc.pick(
                                "刷新 / 打开文件或目录 / 在文件管理器中显示",
                                "Refresh / Open File or Folder / Reveal",
                            ),
                            None,
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            model_listener(model, open_sidebar_folder_menu),
                        ),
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
        .gap(px(4.))
        .child(
            div()
                .id("sb-crumb-home")
                .px(px(4.))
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
                    if this.is_active_plugin_modal_inline() || this.catalog_ui.inline_form.is_some()
                    {
                        this.cancel_active_plugin_modal(Some(w), cx);
                    }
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

/// Height of the 播放列表 / 浏览 switch and its outer margin (design 03).
const PAGE_SWITCH_H: f32 = 32.;
const PAGE_SWITCH_MARGIN: f32 = 10.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct SidebarChromeMetrics {
    pub(in crate::ui) page_switch_h: f32,
    pub(in crate::ui) page_switch_margin_x: f32,
    pub(in crate::ui) page_switch_margin_y: f32,
    pub(in crate::ui) files_bar_pad_y: f32,
    pub(in crate::ui) files_bar_extra_h: f32,
    pub(in crate::ui) home_row_h: f32,
}

/// Computes responsive sidebar chrome heights/margins for normal vs compact (`vp_h < 480`) windows.
pub(in crate::ui) fn sidebar_chrome_metrics(compact_header: bool) -> SidebarChromeMetrics {
    if compact_header {
        SidebarChromeMetrics {
            page_switch_h: 26.,
            page_switch_margin_x: 8.,
            page_switch_margin_y: 6.,
            files_bar_pad_y: 1.,
            files_bar_extra_h: 2.,
            home_row_h: 28.,
        }
    } else {
        SidebarChromeMetrics {
            page_switch_h: PAGE_SWITCH_H,
            page_switch_margin_x: PAGE_SWITCH_MARGIN,
            page_switch_margin_y: PAGE_SWITCH_MARGIN,
            files_bar_pad_y: 3.,
            files_bar_extra_h: 8.,
            home_row_h: 32.,
        }
    }
}

/// The two-page switch at the top of the sidebar.
fn page_switch(
    model: &Entity<WindowShell>,
    mode: SidebarMode,
    queue_len: usize,
    compact_header: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> Div {
    let metrics = sidebar_chrome_metrics(compact_header);
    let pages = [SidebarMode::Playlist, SidebarMode::Browse];
    div()
        .flex_none()
        .mx(px(metrics.page_switch_margin_x))
        .my(px(metrics.page_switch_margin_y))
        .h(px(metrics.page_switch_h))
        .p(px(2.))
        .flex()
        .items_center()
        .gap(px(2.))
        .rounded(t.radius_md)
        .bg(t.window_bg)
        .border_1()
        .border_color(t.line)
        .children(pages.into_iter().enumerate().map(|(i, target)| {
            let active = target == mode;
            let label = super::strings::chrome::sidebar_mode_label(loc, target);
            div()
                .id(("sb-page", i))
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(5.))
                .rounded(t.radius_sm)
                .cursor_pointer()
                .text_size(t.text_sm)
                .when(active, |d| d.bg(t.selected).text_color(t.text))
                .when(!active, |d| {
                    d.text_color(t.text_dim)
                        .hover(|s| s.bg(t.hover).text_color(t.text))
                })
                .child(label)
                .when(target == SidebarMode::Playlist && queue_len > 0, |d| {
                    d.child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(queue_len.to_string()),
                    )
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.catalog_ui.hovered_queue_row = None;
                    this.catalog_ui.hovered_recent_row = None;
                    this.catalog_ui.source_tab_dropdown_open = false;
                    this.plugin_ui.active_slider_drag = None;
                    if this.is_active_plugin_modal_inline() || this.catalog_ui.inline_form.is_some()
                    {
                        this.cancel_active_plugin_modal(Some(w), cx);
                    }
                    if target == SidebarMode::Browse && this.app.sidebar_mode() == target {
                        // Clicking 浏览 again goes back to its root.
                        this.catalog_ui.browse_page = BrowsePage::Home;
                        this.catalog_ui.browse_page_gen = this.catalog().dir_generation();
                    }
                    this.app.set_sidebar_mode(target);
                    if this.catalog_ui.sidebar_kb_active {
                        this.sync_sidebar_kb_cursor();
                    }
                    this.sync_view_timer(cx);
                    this.reconcile_input_focus(w, cx);
                    this.broadcast_workspace_changed_now(Some(w), cx);
                    this.notify_ui(cx);
                }))
        }))
}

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
            .media_sources()
            .iter()
            .any(|(p, _, _)| *p == plugin_id)
    }

    /// Plugin whose sidebar panel is on screen, if any.
    pub(in crate::ui) fn visible_plugin_panel(&self) -> Option<String> {
        if !self.sidebar_is_visible() || self.app.sidebar_mode() != SidebarMode::Browse {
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
        self.catalog_ui.hovered_recent_row = None;
        self.catalog_ui.source_tab_dropdown_open = false;
        self.plugin_ui.active_slider_drag = None;
        self.app.set_sidebar_mode(SidebarMode::Browse);
        self.sync_view_timer(cx);
        self.notify_ui(cx);
    }
}

pub(in crate::ui) fn render_sidebar(
    model: &Entity<WindowShell>,
    floating: bool,
    bottom_drawer: bool,
    window: &Window,
    cx: &mut Context<IrisWindow>,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let shell = m.effective_shell_config();
    let hide_dividers = shell.hide_dividers;
    let entries_pos = resolve_sidebar_entries_position(shell);
    let mode = m.app.sidebar_mode();
    let vw = f32::from(window.viewport_size().width);
    let vh = f32::from(window.viewport_size().height);
    let compact_header = iris_app::sidebar_compact_height_at(vh);
    let width = if bottom_drawer {
        vw
    } else {
        m.effective_sidebar_width_for(vw, floating)
    };
    let side = m.settings().directory_side;
    let queue_len = m.catalog().queue().len();
    // A side drawer in a window (not fullscreen, not bottom drawer) still sits under window controls.
    let needs_controls_header = !bottom_drawer
        && sidebar_needs_window_controls_header(
            platform::IS_MACOS,
            m.windowed_titlebar_hidden(),
            m.is_fullscreen(),
            side,
        );
    let merge_entries_into_crown = can_merge_entries_into_controls_header(
        platform::IS_MACOS,
        shell,
        needs_controls_header,
        width,
        f32::from(t.control_h_sm),
        f32::from(t.control_h_md),
    );
    let drawer_handle = bottom_drawer.then(|| {
        div()
            .w_full()
            .flex_none()
            .pt(px(6.))
            .pb(px(2.))
            .flex()
            .items_center()
            .justify_center()
            .child(div().w(px(32.)).h(px(4.)).rounded_full().bg(t.line_strong))
    });
    let controls_header_spacer = if merge_entries_into_crown {
        Some(render_minimal_controls_crown(model, width, window, cx))
    } else if needs_controls_header {
        Some(
            div()
                .id("sidebar-window-controls-spacer")
                .w_full()
                .h(t.titlebar_h)
                .flex_none()
                .when(platform::IS_MACOS, |d| {
                    d.on_mouse_down(
                        MouseButton::Left,
                        model_listener(model, |this, ev: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if this.has_blocking_overlay() {
                                return;
                            }
                            if ev.click_count >= 2 {
                                this.active_mut().pending_win_drag_origin = None;
                                platform::titlebar_double_click(window);
                            } else {
                                this.active_mut().pending_win_drag_origin = Some(ev.position);
                            }
                        }),
                    )
                }),
        )
    } else {
        None
    };

    let mode_strip = page_switch(model, mode, queue_len, compact_header, loc, t);

    let scrollbar_right_inset = if !floating && !bottom_drawer && side == Side::Left {
        SIDEBAR_RESIZE_HANDLE_W
    } else {
        0.
    };

    let browse_page = m.effective_browse_page();
    // 刷剧模式 locks 浏览 to the preset's plugin: pull its first source in if another
    // location is still active.
    if mode == SidebarMode::Browse
        && browse_page == BrowsePage::Location
        && let Some(pid) = m.app.exclusive_sidebar_plugin()
        && !matches!(m.catalog().active_source(), ActiveSource::Plugin(ps) if ps.plugin_id == pid)
    {
        let pid = pid.to_owned();
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                let still_needed = this.app.exclusive_sidebar_plugin() == Some(pid.as_str())
                    && !matches!(
                        this.catalog().active_source(),
                        ActiveSource::Plugin(ps) if ps.plugin_id == pid
                    );
                let gen_now = this.catalog().dir_generation();
                let retried = this
                    .catalog_ui
                    .exclusive_pull
                    .as_ref()
                    .is_some_and(|(p, g)| *p == pid && *g == gen_now);
                if still_needed && !retried {
                    this.open_plugin_location(&pid, cx);
                    // A browse that never starts must not retry every frame.
                    this.catalog_ui.exclusive_pull =
                        Some((pid.clone(), this.catalog().dir_generation()));
                }
            });
        });
    }
    let mode_actions = match (mode, &browse_page) {
        (SidebarMode::Browse, BrowsePage::Location) if m.catalog().active_source().is_local() => {
            files_action_bar(model, window, hide_dividers, compact_header, t, cx)
        }
        _ => None,
    };

    let pres = m.shell_presentation();
    let pin_bottom_entries =
        sidebar_bottom_entries_pinned(pres.docked_titlebar, &m.settings().active_preset);
    let show_bottom_entries = should_show_sidebar_bottom_entries(
        merge_entries_into_crown,
        entries_pos,
        pres.docked_titlebar,
        &m.settings().active_preset,
        m.chrome.sidebar_bottom_hover,
        m.sidebar_bottom_held_by_popover(),
    );
    let bottom_entries = show_bottom_entries.then(|| {
        render_sidebar_entries(
            model,
            pin_bottom_entries,
            floating,
            width,
            scrollbar_right_inset,
            cx,
        )
    });

    let body = match (mode, browse_page) {
        (SidebarMode::Playlist, _) => {
            playlist::render_playlist_page(model, scrollbar_right_inset, compact_header, window, cx)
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

    let resize_hover_line = if t.line_strong.a >= 0.05 {
        t.line_strong
    } else {
        let mut subtle = t.text_faint;
        subtle.a = 0.35;
        subtle
    };

    div()
        .id("sidebar")
        .relative()
        .when(bottom_drawer, |d| d.w_full().rounded_t(t.radius_lg))
        .when(!bottom_drawer, |d| d.w(px(width)))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .bg(if floating || bottom_drawer {
            t.overlay
        } else {
            t.sidebar_bg
        })
        .when(!hide_dividers && bottom_drawer, |d| {
            d.border_t_1().border_color(t.line)
        })
        .when(
            !hide_dividers && !bottom_drawer && side == Side::Left,
            |d| d.border_r_1().border_color(t.line),
        )
        .when(
            !hide_dividers && !bottom_drawer && side == Side::Right,
            |d| d.border_l_1().border_color(t.line),
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .children(drawer_handle)
        .children(controls_header_spacer)
        .child(mode_strip)
        .children(mode_actions)
        .child(body)
        .children(bottom_entries)
        .when(!floating && !bottom_drawer, |d| {
            let handle = div()
                .id("sidebar-resize-handle")
                .group("sidebar-resize")
                .absolute()
                .top_0()
                .bottom_0()
                .w(px(SIDEBAR_RESIZE_HANDLE_W))
                .cursor(CursorStyle::ResizeLeftRight)
                .when(hide_dividers, |h| {
                    let h = h.flex();
                    let h = if side == Side::Left {
                        h.justify_end()
                    } else {
                        h.justify_start()
                    };
                    h.child(
                        div()
                            .w(px(1.))
                            .h_full()
                            .group_hover("sidebar-resize", move |s| s.bg(resize_hover_line)),
                    )
                })
                .on_mouse_down(
                    MouseButton::Left,
                    model_listener(model, |this, ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        if ev.click_count >= 2 {
                            this.chrome.resizing_dir = None;
                            let wb = this.app.workbench_mut().reset_directory_width_auto();
                            this.apply_workbench_changes(wb, Some(window), cx);
                            this.notify_ui(cx);
                            return;
                        }
                        let vw = f32::from(window.viewport_size().width);
                        let start_w = this.effective_sidebar_width_for(vw, false);
                        this.chrome.resizing_dir = Some((f32::from(ev.position.x), start_w));
                        this.notify_ui(cx);
                    }),
                );
            d.child(if side == Side::Left {
                handle.right_0()
            } else {
                handle.left_0()
            })
        })
}

#[cfg(test)]
mod tests {
    use iris_core::settings::Side;

    use super::sidebar_needs_window_controls_header;

    #[test]
    fn sidebar_window_controls_header_reserves_matching_platform_side_only_in_windowed_minimal() {
        // Non-hidden titlebar modes (`Standard` / `Floating` / `DualRow`) and fullscreen floating
        // sidebars never add a top spacer on either OS or side.
        for is_macos in [true, false] {
            for side in [Side::Left, Side::Right] {
                assert!(!sidebar_needs_window_controls_header(
                    is_macos, false, false, side
                ));
                assert!(!sidebar_needs_window_controls_header(
                    is_macos, true, true, side
                ));
                assert!(!sidebar_needs_window_controls_header(
                    is_macos, false, true, side
                ));
            }
        }

        // macOS windowed Minimal reserves top clearance on Side::Left only (for 3 traffic lights + Pin).
        assert!(sidebar_needs_window_controls_header(
            true,
            true,
            false,
            Side::Left
        ));
        assert!(!sidebar_needs_window_controls_header(
            true,
            true,
            false,
            Side::Right
        ));

        // Windows windowed Minimal reserves top clearance on Side::Right only (for Pin + Min/Max/Close).
        assert!(!sidebar_needs_window_controls_header(
            false,
            true,
            false,
            Side::Left
        ));
        assert!(sidebar_needs_window_controls_header(
            false,
            true,
            false,
            Side::Right
        ));
    }

    #[test]
    fn compact_sidebar_chrome_metrics_tighten_header_for_short_windows() {
        let normal = super::sidebar_chrome_metrics(false);
        let compact = super::sidebar_chrome_metrics(true);
        assert_eq!(normal.page_switch_h, 32.);
        assert_eq!(compact.page_switch_h, 26.);
        assert_eq!(normal.home_row_h, 32.);
        assert_eq!(compact.home_row_h, 28.);
        assert!(compact.page_switch_margin_y < normal.page_switch_margin_y);
        assert!(compact.files_bar_extra_h < normal.files_bar_extra_h);
    }
}
