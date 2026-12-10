//! Docked and fullscreen-floating workbench sidebar: single `t.titlebar_h`
//! mode switcher (`Files`, `Sources`, `Queue`, optional `Plugins`), compact
//! per-mode action strip, and drag-resize handle.

mod catalog_sync;
mod entries;
mod files;
mod queue;
mod sources;

pub(in crate::ui) use entries::{
    can_merge_entries_into_controls_header, sidebar_bottom_entries_pinned,
    sidebar_entries_bar_height,
};

use gpui::{
    App, Context, CursorStyle, Div, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_app::ActiveSource;
use iris_core::catalog::{MediaFilter, SidebarMode};
use iris_core::library::{SortBy, SortOrder};
use iris_core::locale::UiLocale;
use iris_core::settings::Side;

use self::entries::{
    SidebarEntriesPosition, render_minimal_controls_crown, render_sidebar_entries,
    resolve_sidebar_entries_position, should_show_sidebar_bottom_entries,
};
use super::context_menu::{ContextMenu, ContextTarget};
use super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::kit::{compact_icon_button, ellipsis_text, icon, nav_tab_item, tip};
use super::state::SettingsTab;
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
    t: ThemeTokens,
    cx: &App,
) -> Option<Div> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let is_local = m.catalog().active_source().is_local();
    let has_local_folder = m.catalog().local_dir().folder().is_some();
    let search_open = m.text_inputs.search_open;
    if is_local && !has_local_folder && !search_open && m.catalog().filter() == MediaFilter::All {
        return None;
    }

    let bar_h = f32::from(t.control_h_sm) + 8.;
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
                .py(px(3.))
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
            };
            let sort_order_label = match order {
                SortOrder::Asc => loc.pick("升序", "Asc"),
                SortOrder::Desc => loc.pick("降序", "Desc"),
            };
            match loc {
                UiLocale::ZhHans => {
                    format!("排序：按{sort_by_label} · {sort_order_label}（点击切换）")
                }
                UiLocale::En => {
                    format!("Sort: {sort_by_label} · {sort_order_label} (click to cycle)")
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
            .py(px(3.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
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
                        13.,
                        if is_local { t.text_dim } else { t.accent },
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
                    .child(
                        compact_icon_button("sb-sort", Icon::Sort, sort_active, true, t)
                            .tooltip(tip(sort_tip, None))
                            .on_click(model_listener(model, |this, _, _, cx| this.cycle_sort(cx))),
                    )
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

fn plugins_action_bar(
    model: &Entity<WindowShell>,
    hide_dividers: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> Div {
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
        .gap(px(6.))
        .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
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

pub(in crate::ui) fn render_sidebar(
    model: &Entity<WindowShell>,
    floating: bool,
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
    let width = m.effective_sidebar_width_for(vw, floating);
    let side = m.settings().directory_side;
    let queue_len = m.catalog().queue().len();
    let modes: Vec<SidebarMode> = m.app.effective_sidebar_tabs();
    // An exclusive plugin preset owns the sidebar: no tab strip, no plugin manager bar.
    let exclusive = m.app.exclusive_sidebar_plugin().is_some();
    let strip_h = f32::from(t.titlebar_h).max(f32::from(t.control_h_sm) + 6.);
    // A drawer in a window (not fullscreen) still sits under the window controls.
    let needs_controls_header = sidebar_needs_window_controls_header(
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

    let mode_strip = {
        let app: &App = cx;
        div()
            .min_h(px(f32::from(t.control_h_sm) + 6.))
            .h(px(strip_h))
            .flex_none()
            .px(px(4.))
            .flex()
            .items_center()
            .gap(px(2.))
            .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
            .children(modes.into_iter().enumerate().map(|(i, target_mode)| {
                let active = target_mode == mode;
                let badge = (target_mode == SidebarMode::Queue && queue_len > 0)
                    .then(|| queue_len.to_string().into());
                nav_tab_item(
                    ("sb-mode", i),
                    super::strings::chrome::sidebar_mode_label(loc, target_mode),
                    badge,
                    active,
                    t,
                    app,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.catalog_ui.hovered_queue_row = None;
                    this.catalog_ui.hovered_recent_row = None;
                    this.plugin_ui.active_slider_drag = None;
                    this.app.set_sidebar_mode(target_mode);
                    if this.catalog_ui.sidebar_kb_active {
                        this.sync_sidebar_kb_cursor();
                    }
                    this.sync_view_timer(cx);
                    this.reconcile_input_focus(w, cx);
                    this.notify_ui(cx);
                }))
            }))
    };

    let scrollbar_right_inset = if !floating && side == Side::Left {
        SIDEBAR_RESIZE_HANDLE_W
    } else {
        0.
    };

    let mode_actions = match mode {
        _ if exclusive => None,
        SidebarMode::Files => files_action_bar(model, window, hide_dividers, t, cx),
        SidebarMode::Queue => Some(queue::queue_action_bar(model, t, cx)),
        SidebarMode::Plugins => Some(plugins_action_bar(model, hide_dividers, loc, t)),
        SidebarMode::Sources => None,
    };

    let pres = m.shell_presentation();
    let pin_bottom_entries =
        sidebar_bottom_entries_pinned(pres.docked_titlebar, &m.settings().active_preset);
    let top_entries = if !merge_entries_into_crown && entries_pos == SidebarEntriesPosition::Top {
        Some(render_sidebar_entries(
            model,
            true,
            false,
            floating,
            width,
            scrollbar_right_inset,
            cx,
        ))
    } else {
        None
    };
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
            false,
            pin_bottom_entries,
            floating,
            width,
            scrollbar_right_inset,
            cx,
        )
    });

    let body = match mode {
        SidebarMode::Files => {
            files::render_sidebar_files(model, scrollbar_right_inset, window, cx).into_any_element()
        }
        SidebarMode::Sources => sources::render_sidebar_sources(model, cx).into_any_element(),
        SidebarMode::Queue => {
            queue::render_sidebar_queue(model, scrollbar_right_inset, cx).into_any_element()
        }
        SidebarMode::Plugins => {
            super::plugin_ui::render_plugin_sidebar(model, window, cx).into_any_element()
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
        .w(px(width))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .bg(if floating { t.overlay } else { t.sidebar_bg })
        .when(!hide_dividers && side == Side::Left, |d| {
            d.border_r_1().border_color(t.line)
        })
        .when(!hide_dividers && side == Side::Right, |d| {
            d.border_l_1().border_color(t.line)
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .children(controls_header_spacer)
        .children(top_entries)
        .when(!exclusive, |d| d.child(mode_strip))
        .children(mode_actions)
        .child(body)
        .children(bottom_entries)
        .when(!floating, |d| {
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
                            this.chrome.sidebar_width_hint_overridden = false;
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
}
