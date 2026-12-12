//! Compact single-row sidebar fallback entry strip for hidden-titlebar (frameless)
//! and explicit `sidebar_entries` (`Top` / `Bottom`) layouts.
//!
//! Hosts ONLY the missing titlebar app-level entries (`Presets`, `Frameless`, `Pin`, `Settings`,
//! conditional `UpdatePill`, and Windows `☰` App Menu) without duplicating Open File/Folder/URL
//! controls that already live in the sidebar's own action strips.

use gpui::{
    AnyElement, App, Div, Entity, InteractiveElement, MouseButton, MouseDownEvent, ParentElement,
    Stateful, StatefulInteractiveElement, Styled, Window, WindowControlArea, canvas, div,
    prelude::FluentBuilder, px,
};
use iris_app::EffectiveShellConfig;
use iris_core::settings::WindowFrame;

use super::super::WindowShell;
use super::super::actions::{OpenSettings, ToggleAlwaysOnTop, ToggleWindowFrame};
use super::super::kit::{
    compact_icon_button, compact_icon_button_disabled, icon_button, icon_button_disabled, tip,
};
use super::super::state::PopoverKind;
use super::super::strings::presets as p_str;
use super::super::titlebar::{
    macos_minimal_controls_width, render_update_pill_for, windows_minimal_controls_width,
};
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::platform;
use crate::theme::ThemeTokens;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SidebarEntriesPosition {
    Hidden,
    Bottom,
}

pub(super) fn resolve_sidebar_entries_position(
    shell: EffectiveShellConfig,
) -> SidebarEntriesPosition {
    if shell.shows_sidebar_entries() {
        SidebarEntriesPosition::Bottom
    } else {
        SidebarEntriesPosition::Hidden
    }
}

/// Computes the maximum width budget for the conditional update pill so narrow `160px..220px`
/// sidebars always keep `Presets` (when shown), `Frameless` (when shown), `Pin` (when shown),
/// `Settings`, and Windows `☰` App Menu unclipped, hiding the optional pill when remaining width
/// drops below `44px`.
fn update_pill_width_budget(
    sidebar_w: f32,
    show_app_menu: bool,
    show_pin: bool,
    show_presets: bool,
    show_frameless: bool,
    control_h: f32,
    right_inset: f32,
) -> Option<f32> {
    let btn_count = 1.0
        + f32::from(u8::from(show_app_menu))
        + f32::from(u8::from(show_pin))
        + f32::from(u8::from(show_presets))
        + f32::from(u8::from(show_frameless));
    let pad_x = 16.0 + right_inset.max(0.0);
    let reserved = pad_x + btn_count * control_h + (btn_count + 1.0) * 4.0;
    let avail = sidebar_w - reserved;
    (avail >= 44.0).then(|| avail.min(168.0))
}

/// Logical height of the compact single-row sidebar fallback entry strip, matching
/// `files_action_bar` (`control_h_sm + 8` = `32px` at 1.0×).
pub(in crate::ui) const fn sidebar_entries_bar_height(control_h_sm: f32) -> f32 {
    control_h_sm + 8.0
}

/// Returns whether a matching-side windowed frameless sidebar (`needs_controls_header`) has
/// enough horizontal clearance alongside the corner window controls (`minimal-*-controls`) to
/// host the missing app-level entries (`☰` on Windows, `Presets`, `Frameless`, `⚙ Settings`,
/// and optional `UpdatePill`) directly inside the `t.titlebar_h` top crown — eliminating the
/// redundant bottom bar.
pub(in crate::ui) fn can_merge_entries_into_controls_header(
    is_macos: bool,
    shell: EffectiveShellConfig,
    needs_controls_header: bool,
    sidebar_w: f32,
    control_h_sm: f32,
    control_h_md: f32,
) -> bool {
    if !needs_controls_header || !shell.shows_sidebar_entries() {
        return false;
    }
    if is_macos {
        sidebar_w >= macos_minimal_controls_width() + 3.0 * control_h_md + 20.0
    } else {
        sidebar_w >= windows_minimal_controls_width() + 4.0 * control_h_sm + 20.0
    }
}

fn build_sidebar_app_menu_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    compact: bool,
    t: ThemeTokens,
) -> Div {
    let loc = m.ui_locale();
    let open = m.app_menu_visible() && m.overlays.is_app_menu_from_sidebar();
    let slot = m.chrome.probes.anchor_sidebar_app_menu.clone();
    let btn = if modal_open {
        let disabled = if compact {
            compact_icon_button_disabled("sb-app-menu", Icon::Menu, false, false, t)
        } else {
            icon_button_disabled("sb-app-menu", Icon::Menu, false, t)
        };
        disabled.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    } else {
        let interactive = if compact {
            compact_icon_button(
                ("sb-app-menu", usize::from(open)),
                Icon::Menu,
                open,
                false,
                t,
            )
        } else {
            icon_button(("sb-app-menu", usize::from(open)), Icon::Menu, open, t)
        };
        interactive
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(tip(loc.pick("应用菜单", "App Menu"), None))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_app_menu(true, w, cx);
            }))
    };
    div().relative().flex_none().child(btn).child(
        canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
            .absolute()
            .inset_0()
            .size_full(),
    )
}

fn build_sidebar_settings_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    compact: bool,
    t: ThemeTokens,
) -> Div {
    let loc = m.ui_locale();
    let settings_slot = m.chrome.probes.anchor_settings.clone();
    let settings_open = m.overlays.settings_open;
    let btn = if modal_open {
        let disabled = if compact {
            compact_icon_button_disabled(
                ("sb-settings", usize::from(settings_open)),
                Icon::Settings,
                settings_open,
                false,
                t,
            )
        } else {
            icon_button_disabled(
                ("sb-settings", usize::from(settings_open)),
                Icon::Settings,
                settings_open,
                t,
            )
        };
        disabled.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    } else {
        let interactive = if compact {
            compact_icon_button(
                ("sb-settings", usize::from(settings_open)),
                Icon::Settings,
                settings_open,
                false,
                t,
            )
        } else {
            icon_button(
                ("sb-settings", usize::from(settings_open)),
                Icon::Settings,
                settings_open,
                t,
            )
        };
        interactive
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(tip(
                loc.pick("设置", "Settings"),
                m.key_hint("open_settings"),
            ))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.open_settings(&OpenSettings, w, cx);
            }))
    };
    div().relative().flex_none().child(btn).child(
        canvas(
            move |b, _, _| {
                if settings_slot.get().is_none() {
                    settings_slot.set(Some(b));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full(),
    )
}

fn build_sidebar_presets_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    compact: bool,
    t: ThemeTokens,
) -> Div {
    let loc = m.ui_locale();
    let presets_slot = m.chrome.probes.anchor_presets.clone();
    let presets_open = m.overlays.popover == Some(PopoverKind::Presets);
    let modified = m.app.is_preset_modified();
    let btn = if modal_open {
        let disabled = if compact {
            compact_icon_button_disabled(
                ("sb-presets", usize::from(presets_open)),
                Icon::Layers,
                presets_open,
                true,
                t,
            )
        } else {
            icon_button_disabled(
                ("sb-presets", usize::from(presets_open)),
                Icon::Layers,
                presets_open,
                t,
            )
        };
        disabled.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    } else {
        let active_name = m.active_preset_localized_name();
        let active = presets_open || m.settings().active_preset != "default";
        let interactive = if compact {
            compact_icon_button(
                (
                    "sb-presets",
                    usize::from(presets_open) * 2 + usize::from(active),
                ),
                Icon::Layers,
                active,
                true,
                t,
            )
        } else {
            icon_button(
                ("sb-presets", usize::from(presets_open)),
                Icon::Layers,
                active,
                t,
            )
        };
        interactive
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(tip(
                p_str::pill_tooltip(loc, &active_name, modified),
                m.key_hint("cycle_preset"),
            ))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_popover(PopoverKind::Presets, w, cx);
            }))
    };
    let dot_inset = if compact { 2. } else { 3. };
    div()
        .relative()
        .flex_none()
        .child(btn)
        .when(modified, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(dot_inset))
                    .right(px(dot_inset))
                    .size(px(5.))
                    .rounded_full()
                    .bg(t.accent),
            )
        })
        .child(
            canvas(
                move |b, _, _| {
                    if presets_slot.get().is_none() {
                        presets_slot.set(Some(b));
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
}

fn build_sidebar_frameless_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    compact: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    let loc = m.ui_locale();
    let frameless = m.settings().window_frame == WindowFrame::Frameless;
    let hint = m.key_hint("toggle_window_frame");
    let tip_label = if frameless {
        loc.pick("恢复标准窗口", "Standard Window")
    } else {
        loc.pick("无边框窗口", "Frameless Window")
    };
    let id = ("sb-win-frameless", usize::from(frameless));
    if modal_open {
        let disabled = if compact {
            compact_icon_button_disabled(id, Icon::Frameless, frameless, true, t)
        } else {
            icon_button_disabled(id, Icon::Frameless, frameless, t)
        };
        disabled
            .when(frameless, |d| d.border_1().border_color(t.accent))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
    } else {
        let interactive = if compact {
            compact_icon_button(id, Icon::Frameless, frameless, true, t)
        } else {
            icon_button(id, Icon::Frameless, frameless, t)
        };
        interactive
            .when(frameless, |d| d.border_1().border_color(t.accent))
            .tooltip(tip(tip_label, hint))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_window_frame_action(&ToggleWindowFrame, w, cx);
            }))
    }
}

fn build_sidebar_pin_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    let loc = m.ui_locale();
    let pinned = m.settings().always_on_top;
    let pin_hint = m.key_hint("toggle_always_on_top");
    let tip_label = if pinned {
        loc.pick("取消窗口置顶", "Disable Always on Top")
    } else {
        loc.pick("窗口置顶", "Always on Top")
    };
    if modal_open {
        compact_icon_button_disabled(
            ("sb-win-pin", usize::from(pinned)),
            Icon::Pin,
            pinned,
            true,
            t,
        )
        .when(pinned, |d| d.border_1().border_color(t.accent))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
    } else {
        compact_icon_button(
            ("sb-win-pin", usize::from(pinned)),
            Icon::Pin,
            pinned,
            true,
            t,
        )
        .when(pinned, |d| d.border_1().border_color(t.accent))
        .tooltip(tip(tip_label, pin_hint))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
        }))
    }
}

/// Renders the unified `t.titlebar_h` top crown for a matching-side windowed frameless sidebar,
/// co-locating app entries (`☰` on Windows, `Presets`, `Frameless`, `⚙ Settings`, optional
/// `UpdatePill`, plus drag area) in the unoccupied half opposite `render_minimal_window_controls`
/// (`Pin` + OS window controls).
pub(super) fn render_minimal_controls_crown(
    model: &Entity<WindowShell>,
    sidebar_w: f32,
    window: &Window,
    cx: &App,
) -> Stateful<Div> {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let modal_open = m.has_active_modal();
    let compact = !platform::IS_MACOS;
    let presets_btn = build_sidebar_presets_button(model, m, modal_open, compact, t);
    let frameless_btn = build_sidebar_frameless_button(model, m, modal_open, compact, t);
    let settings_btn = build_sidebar_settings_button(model, m, modal_open, compact, t);

    if platform::IS_MACOS {
        let ctrl_h = f32::from(t.control_h_md);
        let left_reserve = macos_minimal_controls_width() + 2.0;
        let pill_room = sidebar_w - left_reserve - 3.0 * ctrl_h - 22.0;
        let update_pill: Option<AnyElement> = (pill_room >= 52.0)
            .then(|| render_update_pill_for(model, m, modal_open, t, "sb", pill_room.min(168.0)))
            .flatten();
        div()
            .id("sidebar-window-controls-crown")
            .w_full()
            .h(t.titlebar_h)
            .flex_none()
            .pl(px(left_reserve))
            .pr(px(6.))
            .flex()
            .items_center()
            .gap(px(4.))
            .on_mouse_down(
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
            .child(div().flex_1().min_w(px(0.)).h_full())
            .children(update_pill)
            .child(presets_btn)
            .child(frameless_btn)
            .child(settings_btn)
    } else {
        let ctrl_h = f32::from(t.control_h_sm);
        let right_reserve = windows_minimal_controls_width() + 2.0;
        let app_menu_btn = build_sidebar_app_menu_button(model, m, modal_open, true, t);
        let pill_room = sidebar_w - right_reserve - 4.0 * ctrl_h - 16.0;
        let update_pill: Option<AnyElement> = (pill_room >= 52.0)
            .then(|| render_update_pill_for(model, m, modal_open, t, "sb", pill_room.min(168.0)))
            .flatten();
        let maximized = platform::is_window_maximized(window);
        div()
            .id("sidebar-window-controls-crown")
            .w_full()
            .h(t.titlebar_h)
            .flex_none()
            .pl(px(4.))
            .pr(px(right_reserve))
            .flex()
            .items_center()
            .gap(px(2.))
            .child(app_menu_btn)
            .child(presets_btn)
            .child(frameless_btn)
            .child(settings_btn)
            .children(update_pill)
            .child(
                div().relative().flex_1().min_w(px(0.)).h_full().child(
                    div()
                        .absolute()
                        .top(if maximized { px(0.) } else { px(4.) })
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .when(!m.has_blocking_overlay(), |d| {
                            d.window_control_area(WindowControlArea::Drag)
                        }),
                ),
            )
    }
}

/// Keeps the sidebar bottom entry strip pinned visible as a docked footer whenever the
/// titlebar is not docked and a non-default preset is active, ensuring users always have
/// a visible Presets / Settings escape hatch without hovering blind or covering scrolled rows.
pub(in crate::ui) fn sidebar_bottom_entries_pinned(
    docked_titlebar: bool,
    active_preset: &str,
) -> bool {
    !docked_titlebar && active_preset != "default"
}

pub(super) fn should_show_sidebar_bottom_entries(
    merge_entries_into_crown: bool,
    entries_pos: SidebarEntriesPosition,
    docked_titlebar: bool,
    active_preset: &str,
    hovered: bool,
    held_by_popover: bool,
) -> bool {
    !merge_entries_into_crown
        && entries_pos == SidebarEntriesPosition::Bottom
        && (sidebar_bottom_entries_pinned(docked_titlebar, active_preset)
            || hovered
            || held_by_popover)
}

pub(super) fn render_sidebar_entries(
    model: &Entity<WindowShell>,
    pinned_bottom: bool,
    floating: bool,
    sidebar_w: f32,
    scrollbar_right_inset: f32,
    cx: &App,
) -> Stateful<Div> {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let hide_dividers = m.hide_shell_dividers();
    let modal_open = m.has_active_modal();
    let show_app_menu = !platform::IS_MACOS && !floating;
    // macOS keeps Pin exclusively beside the native lights, including in narrow windows.
    let show_pin = !platform::IS_MACOS
        && (floating
            || (!m.shell_presentation().docked_titlebar && !m.show_minimal_window_controls()));
    let show_presets = !m.shell_presentation().docked_titlebar;
    let show_frameless = !m.shell_presentation().docked_titlebar;
    let right_inset = scrollbar_right_inset.max(0.);

    let app_menu_btn =
        show_app_menu.then(|| build_sidebar_app_menu_button(model, m, modal_open, true, t));

    let pill_max_w = update_pill_width_budget(
        sidebar_w,
        show_app_menu,
        show_pin,
        show_presets,
        show_frameless,
        f32::from(t.control_h_sm),
        right_inset,
    );
    let update_pill =
        pill_max_w.and_then(|max_w| render_update_pill_for(model, m, modal_open, t, "sb", max_w));

    let presets_btn =
        show_presets.then(|| build_sidebar_presets_button(model, m, modal_open, true, t));
    let frameless_btn =
        show_frameless.then(|| build_sidebar_frameless_button(model, m, modal_open, true, t));
    let pin_btn = show_pin.then(|| build_sidebar_pin_button(model, m, modal_open, t));
    let settings_btn = build_sidebar_settings_button(model, m, modal_open, true, t);

    let row_h = sidebar_entries_bar_height(f32::from(t.control_h_sm));
    let bar_slot = m.chrome.probes.sidebar_bottom_bounds.clone();

    div()
        .id("sidebar-entries-bottom")
        .w_full()
        .h(px(row_h))
        .pl(px(8.))
        .pr(px(8. + right_inset))
        .flex()
        .items_center()
        .gap(px(4.))
        .overflow_hidden()
        .when(pinned_bottom, |d| d.relative().flex_none())
        .when(!pinned_bottom, |d| {
            d.absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .bg(t.overlay)
                .occlude()
        })
        .border_t_1()
        .border_color(if !hide_dividers {
            t.line_strong
        } else {
            t.line
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(
            canvas(move |b, _, _| bar_slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        )
        .children(app_menu_btn)
        .children(presets_btn)
        .children(frameless_btn)
        .child(div().flex_1().min_w(px(0.)))
        .children(update_pill)
        .children(pin_btn)
        .child(settings_btn)
}

#[cfg(test)]
mod tests {
    use iris_app::EffectiveShellConfig;
    use iris_core::settings::{DockStyle, WindowFrame};

    use super::{
        SidebarEntriesPosition, can_merge_entries_into_controls_header,
        resolve_sidebar_entries_position, should_show_sidebar_bottom_entries,
        sidebar_bottom_entries_pinned, sidebar_entries_bar_height, update_pill_width_budget,
    };

    #[test]
    fn sidebar_entries_show_at_bottom_only_without_titlebar() {
        assert_eq!(
            resolve_sidebar_entries_position(EffectiveShellConfig::preset(
                WindowFrame::Standard,
                DockStyle::Standard
            )),
            SidebarEntriesPosition::Hidden
        );
        assert_eq!(
            resolve_sidebar_entries_position(EffectiveShellConfig::preset(
                WindowFrame::Frameless,
                DockStyle::Standard
            )),
            SidebarEntriesPosition::Bottom
        );
    }

    #[test]
    fn update_pill_budget_and_minimal_crown_merge_fit_narrow_and_standard_sidebars() {
        assert_eq!(sidebar_entries_bar_height(24.0), 32.0);
        // On ultra-narrow 160px Windows sidebar with all 5 compact buttons (AppMenu, Presets,
        // Frameless, Pin, Settings) and a 4px resize-handle right inset, the optional update pill
        // yields cleanly (`None`) instead of clipping any action button.
        assert_eq!(
            update_pill_width_budget(160.0, true, true, true, true, 24.0, 4.0),
            None
        );
        assert_eq!(
            update_pill_width_budget(160.0, false, true, true, true, 24.0, 4.0),
            None
        );

        let mac_std = update_pill_width_budget(220.0, false, true, true, true, 24.0, 4.0).unwrap();
        let win_std = update_pill_width_budget(220.0, true, true, true, true, 24.0, 4.0).unwrap();
        assert!((44.0..=168.0).contains(&mac_std));
        assert!((44.0..=168.0).contains(&win_std));
        assert!(mac_std > win_std);
        assert!(mac_std + 20.0 + 4.0 * 24.0 + 20.0 <= 220.0 + 0.01);
        assert!(win_std + 20.0 + 5.0 * 24.0 + 24.0 <= 220.0 + 0.01);

        let minimal = EffectiveShellConfig::preset(WindowFrame::Frameless, DockStyle::Standard);
        // Windows right sidebar merges into top crown at >= 276px (1.0x, incl. 288px default) /
        // >= 308px (1.35x), falling back cleanly to the bottom strip on narrower widths without
        // colliding with `minimal-win-controls`.
        assert!(!can_merge_entries_into_controls_header(
            false, minimal, true, 220.0, 24.0, 28.0
        ));
        assert!(!can_merge_entries_into_controls_header(
            false, minimal, true, 275.0, 24.0, 28.0
        ));
        assert!(can_merge_entries_into_controls_header(
            false, minimal, true, 276.0, 24.0, 28.0
        ));
        assert!(can_merge_entries_into_controls_header(
            false, minimal, true, 288.0, 24.0, 28.0
        ));
        assert!(!can_merge_entries_into_controls_header(
            false, minimal, true, 307.0, 32.0, 38.0
        ));
        assert!(can_merge_entries_into_controls_header(
            false, minimal, true, 308.0, 32.0, 38.0
        ));
        // macOS left sidebar merges into top crown at >= 211px (1.0x, below MIN_DIRECTORY_WIDTH = 216px)
        // / >= 241px (1.35x).
        assert!(!can_merge_entries_into_controls_header(
            true, minimal, true, 210.0, 24.0, 28.0
        ));
        assert!(can_merge_entries_into_controls_header(
            true, minimal, true, 211.0, 24.0, 28.0
        ));
        assert!(!can_merge_entries_into_controls_header(
            true, minimal, true, 240.0, 32.0, 38.0
        ));
        assert!(can_merge_entries_into_controls_header(
            true, minimal, true, 241.0, 32.0, 38.0
        ));
        // Opposite-side sidebars (`needs_controls_header = false`) keep their entry strip.
        assert!(!can_merge_entries_into_controls_header(
            false, minimal, false, 320.0, 24.0, 28.0
        ));
    }

    #[test]
    fn non_default_preset_without_docked_titlebar_pins_sidebar_bottom_entries() {
        assert!(!sidebar_bottom_entries_pinned(true, "default"));
        assert!(!sidebar_bottom_entries_pinned(true, "cinema"));
        assert!(!sidebar_bottom_entries_pinned(false, "default"));
        assert!(sidebar_bottom_entries_pinned(false, "cinema"));
        assert!(sidebar_bottom_entries_pinned(
            false,
            "plugin:hongguo:binge-16-9"
        ));

        // Default preset in titlebar-less layout still requires hover or open popover.
        assert!(!should_show_sidebar_bottom_entries(
            false,
            SidebarEntriesPosition::Bottom,
            false,
            "default",
            false,
            false,
        ));
        assert!(should_show_sidebar_bottom_entries(
            false,
            SidebarEntriesPosition::Bottom,
            false,
            "default",
            true,
            false,
        ));
        assert!(should_show_sidebar_bottom_entries(
            false,
            SidebarEntriesPosition::Bottom,
            false,
            "default",
            false,
            true,
        ));

        // Non-default preset in titlebar-less layout stays visible without hover.
        assert!(should_show_sidebar_bottom_entries(
            false,
            SidebarEntriesPosition::Bottom,
            false,
            "plugin:hongguo:binge-16-9",
            false,
            false,
        ));
        // Merged top-crown or non-bottom placement never shows a duplicate bottom strip.
        assert!(!should_show_sidebar_bottom_entries(
            true,
            SidebarEntriesPosition::Bottom,
            false,
            "plugin:hongguo:binge-16-9",
            false,
            false,
        ));
        assert!(!should_show_sidebar_bottom_entries(
            false,
            SidebarEntriesPosition::Hidden,
            false,
            "plugin:hongguo:binge-16-9",
            false,
            false,
        ));
    }
}
