//! Docked and fullscreen-floating workbench sidebar: single `t.titlebar_h`
//! mode switcher (`Files`, `Sources`, `Queue`, optional `Plugins`), compact
//! per-mode action strip, and drag-resize handle.

mod catalog_sync;
mod entries;
mod files;
mod queue;
mod sources;

pub(in crate::ui) use catalog_sync::clear_pending_remote_search_clear;

use gpui::{
    App, Context, CursorStyle, Div, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_core::catalog::SidebarMode;
use iris_core::library::{SortBy, SortOrder};
use iris_core::locale::UiLocale;
use iris_core::settings::Side;

use self::entries::{
    SidebarEntriesPosition, render_sidebar_entries, resolve_sidebar_entries_position,
};
use super::actions::{OpenFile, OpenFolder};
use super::kit::{icon_button, tab_strip_item, tip};
use super::views::model_listener;
use super::{IrisWindow, WindowShell};
use crate::assets::Icon;
use crate::platform;
use crate::theme::ThemeTokens;

const SIDEBAR_RESIZE_HANDLE_W: f32 = 4.;
/// Horizontal inset reserved for native macOS traffic lights (`x = 12` + 3 buttons)
/// in the docked left sidebar's top strip when the host titlebar is hidden (`Minimal`).
/// Matches the `70px` traffic-light spacer in [`super::titlebar`].
const MACOS_TRAFFIC_LIGHT_INSET: f32 = 70.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarTrafficLightClearance {
    None,
    TopEntries,
    ModeStrip,
}

fn resolve_sidebar_traffic_light_clearance(
    is_macos: bool,
    windowed_titlebar_hidden: bool,
    floating: bool,
    side: Side,
    entries_pos: SidebarEntriesPosition,
) -> SidebarTrafficLightClearance {
    if !is_macos || !windowed_titlebar_hidden || floating || side != Side::Left {
        return SidebarTrafficLightClearance::None;
    }
    if entries_pos == SidebarEntriesPosition::Top {
        SidebarTrafficLightClearance::TopEntries
    } else {
        SidebarTrafficLightClearance::ModeStrip
    }
}

fn files_action_bar(
    model: &Entity<WindowShell>,
    hide_dividers: bool,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let active_sort = m.catalog().active_sort();
    let sort_active = if m.catalog().active_source().is_local() {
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
    let search_open = m.text_inputs.search_open;
    let title = m.catalog().sidebar_header_title();
    let hint_search = m.key_hint("toggle_search");
    let hint_refresh = m.key_hint("refresh_directory");
    let hint_open = m.key_hint("open_file");
    let split_open = !cx.can_select_mixed_files_and_dirs();
    let hint_open_folder = if split_open {
        m.key_hint("open_folder")
    } else {
        None
    };

    div()
        .w_full()
        .min_h(px(f32::from(t.control_h_sm) + 6.))
        .flex_none()
        .pl(px(10.))
        .pr(px(6.))
        .py(px(2.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .line_clamp(1)
                .text_ellipsis()
                .text_size(t.text_sm)
                .text_color(t.text_muted)
                .child(title),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(2.))
                .child(
                    icon_button("sb-search", Icon::Search, search_open, t)
                        .tooltip(tip(
                            super::strings::actions::action_title(loc, "toggle_search"),
                            hint_search,
                        ))
                        .on_click(model_listener(model, |this, _, w, cx| {
                            this.toggle_search(&super::actions::ToggleSearch, w, cx);
                        })),
                )
                .child(
                    icon_button("sb-sort", Icon::Sort, sort_active, t)
                        .tooltip(tip(sort_tip, None))
                        .on_click(model_listener(model, |this, _, _, cx| this.cycle_sort(cx))),
                )
                .child(
                    icon_button("sb-pin", Icon::Bookmark, false, t)
                        .tooltip(tip(
                            loc.pick("收藏当前目录为书签", "Bookmark Current Folder"),
                            None,
                        ))
                        .on_click(model_listener(model, |this, _, _, cx| {
                            this.pin_current_location(cx);
                        })),
                )
                .child(
                    icon_button("sb-refresh", Icon::Refresh, false, t)
                        .tooltip(tip(
                            super::strings::actions::action_title(loc, "refresh_directory"),
                            hint_refresh,
                        ))
                        .on_click(model_listener(model, |this, _, w, cx| {
                            this.refresh_directory(&super::actions::RefreshDirectory, w, cx);
                        })),
                )
                .child(
                    icon_button("sb-open", Icon::FolderOpen, false, t)
                        .tooltip(tip(
                            super::strings::actions::action_title(loc, "open_file"),
                            hint_open,
                        ))
                        .on_click(model_listener(model, |this, _, w, cx| {
                            this.open_file(&OpenFile, w, cx);
                        })),
                )
                .when(split_open, |d| {
                    d.child(
                        icon_button("sb-open-folder", Icon::Folder, false, t)
                            .tooltip(tip(
                                super::strings::actions::action_title(loc, "open_folder"),
                                hint_open_folder,
                            ))
                            .on_click(model_listener(model, |this, _, w, cx| {
                                this.open_folder(&OpenFolder, w, cx);
                            })),
                    )
                }),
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
        .min_h(px(f32::from(t.control_h_sm) + 6.))
        .flex_none()
        .pl(px(10.))
        .pr(px(6.))
        .py(px(2.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .line_clamp(1)
                .text_ellipsis()
                .text_size(t.text_sm)
                .text_color(t.text_muted)
                .child(loc.pick("插件面板", "Plugin Panels")),
        )
        .child(
            icon_button("sb-pl-reload", Icon::Refresh, false, t)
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
    let mode = m.catalog().sidebar_mode();
    let vw = f32::from(window.viewport_size().width);
    let max_w = if floating {
        (vw - 48.).max(180.)
    } else {
        (vw - 220.).max(180.)
    };
    let width = m.effective_sidebar_width().min(max_w);
    let side = m.settings().directory_side;
    let queue_len = m.catalog().queue().len();
    let modes: Vec<SidebarMode> = m.app.effective_sidebar_tabs();
    let strip_h = f32::from(t.titlebar_h).max(f32::from(t.control_h_sm) + 6.);
    let tl_clearance = resolve_sidebar_traffic_light_clearance(
        platform::IS_MACOS,
        m.windowed_titlebar_hidden(),
        floating,
        side,
        entries_pos,
    );
    let mode_strip_pl = if tl_clearance == SidebarTrafficLightClearance::ModeStrip {
        MACOS_TRAFFIC_LIGHT_INSET
    } else {
        6.
    };

    let mode_strip = {
        let app: &App = cx;
        div()
            .min_h(px(f32::from(t.control_h_sm) + 6.))
            .h(px(strip_h))
            .flex_none()
            .pl(px(mode_strip_pl))
            .pr(px(6.))
            .py(px(3.))
            .flex()
            .items_center()
            .gap(px(2.))
            .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
            .children(modes.into_iter().enumerate().map(|(i, target_mode)| {
                let active = target_mode == mode;
                let badge = (target_mode == SidebarMode::Queue && queue_len > 0)
                    .then(|| queue_len.to_string().into());
                tab_strip_item(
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
        SidebarMode::Files => Some(files_action_bar(model, hide_dividers, t, cx)),
        SidebarMode::Queue => Some(queue::queue_action_bar(model, t, cx)),
        SidebarMode::Plugins => Some(plugins_action_bar(model, hide_dividers, loc, t)),
        SidebarMode::Sources => None,
    };

    let top_entries = if entries_pos == SidebarEntriesPosition::Top {
        let left_inset = if tl_clearance == SidebarTrafficLightClearance::TopEntries {
            MACOS_TRAFFIC_LIGHT_INSET
        } else {
            6.
        };
        Some(render_sidebar_entries(
            model, true, floating, width, left_inset, cx,
        ))
    } else {
        None
    };
    let bottom_entries = if entries_pos == SidebarEntriesPosition::Bottom {
        Some(render_sidebar_entries(
            model, false, floating, width, 6., cx,
        ))
    } else {
        None
    };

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
        .children(top_entries)
        .child(mode_strip)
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
                    model_listener(model, move |this, ev: &MouseDownEvent, _, cx| {
                        this.chrome.resizing_dir = Some((f32::from(ev.position.x), width));
                        cx.stop_propagation();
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

    use super::entries::SidebarEntriesPosition;
    use super::{SidebarTrafficLightClearance, resolve_sidebar_traffic_light_clearance};

    #[test]
    fn sidebar_traffic_light_clearance_targets_top_row_only_on_macos_windowed_left_minimal() {
        for pos in [
            SidebarEntriesPosition::Hidden,
            SidebarEntriesPosition::Bottom,
            SidebarEntriesPosition::Top,
        ] {
            // Windows never reserves macOS traffic-light clearance.
            assert_eq!(
                resolve_sidebar_traffic_light_clearance(false, true, false, Side::Left, pos),
                SidebarTrafficLightClearance::None
            );
            // Docked/overlay titlebar modes sit below the titlebar, never overlapping traffic lights.
            assert_eq!(
                resolve_sidebar_traffic_light_clearance(true, false, false, Side::Left, pos),
                SidebarTrafficLightClearance::None
            );
            // Fullscreen floating sidebar lets AppKit manage fullscreen traffic lights.
            assert_eq!(
                resolve_sidebar_traffic_light_clearance(true, true, true, Side::Left, pos),
                SidebarTrafficLightClearance::None
            );
            // Right-docked sidebar never collides with top-left traffic lights.
            assert_eq!(
                resolve_sidebar_traffic_light_clearance(true, true, false, Side::Right, pos),
                SidebarTrafficLightClearance::None
            );
        }

        // macOS + windowed Minimal + left sidebar reserves clearance on whichever row sits at y=0.
        assert_eq!(
            resolve_sidebar_traffic_light_clearance(
                true,
                true,
                false,
                Side::Left,
                SidebarEntriesPosition::Bottom,
            ),
            SidebarTrafficLightClearance::ModeStrip
        );
        assert_eq!(
            resolve_sidebar_traffic_light_clearance(
                true,
                true,
                false,
                Side::Left,
                SidebarEntriesPosition::Hidden,
            ),
            SidebarTrafficLightClearance::ModeStrip
        );
        assert_eq!(
            resolve_sidebar_traffic_light_clearance(
                true,
                true,
                false,
                Side::Left,
                SidebarEntriesPosition::Top,
            ),
            SidebarTrafficLightClearance::TopEntries
        );
    }
}
