//! Compact single-row sidebar fallback entry strip for hidden-titlebar (`Minimal`)
//! and explicit `sidebar_entries` (`Top` / `Bottom`) layouts.
//!
//! Hosts ONLY the missing titlebar app-level entries (`Pin`, `Settings`, conditional
//! `UpdatePill`, and Windows `☰` App Menu) without duplicating Open File/Folder/URL
//! controls that already live in the sidebar's own action strips.

use gpui::{
    AnyElement, App, Div, Entity, InteractiveElement, MouseButton, MouseDownEvent, ParentElement,
    Stateful, StatefulInteractiveElement, Styled, Window, WindowControlArea, canvas, div,
    prelude::FluentBuilder, px,
};
use iris_api::SidebarEntryPlacement;
use iris_app::EffectiveShellConfig;

use super::super::WindowShell;
use super::super::actions::OpenSettings;
use super::super::kit::{icon_button, icon_button_disabled, tip};
use super::super::state::PopoverKind;
use super::super::strings::presets as p_str;
use super::super::titlebar::{
    macos_minimal_controls_width, render_pin_button, render_update_pill_for,
    windows_minimal_controls_width,
};
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::platform;
use crate::theme::ThemeTokens;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SidebarEntriesPosition {
    Hidden,
    Top,
    Bottom,
}

pub(super) fn resolve_sidebar_entries_position(
    shell: EffectiveShellConfig,
) -> SidebarEntriesPosition {
    if !shell.shows_sidebar_entries() {
        SidebarEntriesPosition::Hidden
    } else if shell.sidebar_entries_at_top() {
        SidebarEntriesPosition::Top
    } else {
        SidebarEntriesPosition::Bottom
    }
}

/// Computes the maximum width budget for the conditional update pill so narrow `160px..220px`
/// sidebars always keep `Presets` (when shown), `Pin` (when shown), `Settings`, and Windows `☰`
/// App Menu unclipped, hiding the optional pill when remaining width drops below `44px`.
fn update_pill_width_budget(
    sidebar_w: f32,
    show_app_menu: bool,
    show_pin: bool,
    show_presets: bool,
    control_h_md: f32,
) -> Option<f32> {
    let btn_count = 1.0
        + f32::from(u8::from(show_app_menu))
        + f32::from(u8::from(show_pin))
        + f32::from(u8::from(show_presets));
    let reserved = 12.0 + btn_count * control_h_md + (btn_count + 1.0) * 4.0;
    let avail = sidebar_w - reserved;
    (avail >= 44.0).then(|| avail.min(168.0))
}

/// Returns whether a matching-side windowed `Minimal` sidebar (`needs_controls_header`) has
/// enough horizontal clearance alongside the corner window controls (`minimal-*-controls`) to
/// host the missing app-level entries (`☰` on Windows, `Presets`, `⚙ Settings`, and optional
/// `UpdatePill`) directly inside the `t.titlebar_h` top crown — eliminating the redundant bottom bar.
pub(super) fn can_merge_entries_into_controls_header(
    is_macos: bool,
    shell: EffectiveShellConfig,
    needs_controls_header: bool,
    sidebar_w: f32,
    control_h_md: f32,
) -> bool {
    if !needs_controls_header
        || !shell.shows_sidebar_entries()
        || shell.sidebar_entries != SidebarEntryPlacement::Auto
    {
        return false;
    }
    if is_macos {
        sidebar_w >= macos_minimal_controls_width(control_h_md) + 2.0 * control_h_md + 16.0
    } else {
        sidebar_w >= windows_minimal_controls_width(control_h_md) + 3.0 * control_h_md + 22.0
    }
}

fn build_sidebar_app_menu_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> Div {
    let loc = m.ui_locale();
    let open = m.app_menu_visible() && m.overlays.is_app_menu_from_sidebar();
    let slot = m.chrome.probes.anchor_sidebar_app_menu.clone();
    let btn = if modal_open {
        icon_button_disabled("sb-app-menu", Icon::Menu, false, t)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    } else {
        icon_button(("sb-app-menu", usize::from(open)), Icon::Menu, open, t)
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
    t: ThemeTokens,
) -> Div {
    let loc = m.ui_locale();
    let settings_slot = m.chrome.probes.anchor_settings.clone();
    let settings_open = m.overlays.settings_open;
    let btn = if modal_open {
        icon_button_disabled(
            ("sb-settings", usize::from(settings_open)),
            Icon::Settings,
            settings_open,
            t,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    } else {
        icon_button(
            ("sb-settings", usize::from(settings_open)),
            Icon::Settings,
            settings_open,
            t,
        )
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
    t: ThemeTokens,
) -> Div {
    let loc = m.ui_locale();
    let presets_slot = m.chrome.probes.anchor_presets.clone();
    let presets_open = m.overlays.popover == Some(PopoverKind::Presets);
    let modified = m.app.is_preset_modified();
    let btn = if modal_open {
        icon_button_disabled(
            ("sb-presets", usize::from(presets_open)),
            Icon::Layers,
            presets_open,
            t,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    } else {
        let active_name = m.active_preset_localized_name();
        icon_button(
            ("sb-presets", usize::from(presets_open)),
            Icon::Layers,
            presets_open || m.settings().active_preset != "default",
            t,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .tooltip(tip(
            p_str::pill_tooltip(loc, &active_name, modified),
            m.key_hint("cycle_preset"),
        ))
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_popover(PopoverKind::Presets, w, cx);
        }))
    };
    div()
        .relative()
        .flex_none()
        .child(btn)
        .when(modified, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(3.))
                    .right(px(3.))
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

/// Renders the unified `t.titlebar_h` top crown for a matching-side windowed `Minimal` sidebar,
/// co-locating app entries (`☰` on Windows, `Presets`, `⚙ Settings`, optional `UpdatePill`, plus
/// drag area) in the unoccupied half opposite `render_minimal_window_controls` (`Pin` + OS window controls).
pub(super) fn render_minimal_controls_crown(
    model: &Entity<WindowShell>,
    sidebar_w: f32,
    window: &Window,
    cx: &App,
) -> Stateful<Div> {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let modal_open = m.has_active_modal();
    let ctrl_h = f32::from(t.control_h_md);
    let presets_btn = build_sidebar_presets_button(model, m, modal_open, t);
    let settings_btn = build_sidebar_settings_button(model, m, modal_open, t);

    if platform::IS_MACOS {
        let left_reserve = macos_minimal_controls_width(ctrl_h) + 2.0;
        let pill_room = sidebar_w - left_reserve - 2.0 * ctrl_h - 18.0;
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
            .child(settings_btn)
    } else {
        let right_reserve = windows_minimal_controls_width(ctrl_h) + 4.0;
        let app_menu_btn = build_sidebar_app_menu_button(model, m, modal_open, t);
        let pill_room = sidebar_w - right_reserve - 3.0 * ctrl_h - 22.0;
        let update_pill: Option<AnyElement> = (pill_room >= 52.0)
            .then(|| render_update_pill_for(model, m, modal_open, t, "sb", pill_room.min(168.0)))
            .flatten();
        let maximized = platform::is_window_maximized(window);
        div()
            .id("sidebar-window-controls-crown")
            .w_full()
            .h(t.titlebar_h)
            .flex_none()
            .pl(px(6.))
            .pr(px(right_reserve))
            .flex()
            .items_center()
            .gap(px(4.))
            .child(app_menu_btn)
            .child(settings_btn)
            .child(presets_btn)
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

pub(super) fn render_sidebar_entries(
    model: &Entity<WindowShell>,
    at_top: bool,
    floating: bool,
    sidebar_w: f32,
    cx: &App,
) -> Stateful<Div> {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let hide_dividers = m.hide_shell_dividers();
    let modal_open = m.has_active_modal();
    let show_app_menu = !platform::IS_MACOS && !floating;
    let show_pin =
        floating || (!m.shell_presentation().docked_titlebar && !m.show_minimal_window_controls());
    let show_presets = !m.shell_presentation().docked_titlebar;

    let app_menu_btn =
        show_app_menu.then(|| build_sidebar_app_menu_button(model, m, modal_open, t));

    let pill_max_w = update_pill_width_budget(
        sidebar_w,
        show_app_menu,
        show_pin,
        show_presets,
        f32::from(t.control_h_md),
    );
    let update_pill =
        pill_max_w.and_then(|max_w| render_update_pill_for(model, m, modal_open, t, "sb", max_w));

    let presets_btn = show_presets.then(|| build_sidebar_presets_button(model, m, modal_open, t));
    let pin_btn = show_pin.then(|| render_pin_button(model, m, "sb-win-pin", modal_open, false, t));
    let settings_btn = build_sidebar_settings_button(model, m, modal_open, t);

    let row_h = f32::from(t.control_h_md) + 6.;

    div()
        .id(if at_top {
            "sidebar-entries-top"
        } else {
            "sidebar-entries-bottom"
        })
        .w_full()
        .min_h(px(row_h))
        .flex_none()
        .px(px(6.))
        .py(px(3.))
        .flex()
        .items_center()
        .gap(px(4.))
        .overflow_hidden()
        .when(at_top && !hide_dividers, |d| {
            d.border_b_1().border_color(t.line)
        })
        .when(!at_top && !hide_dividers, |d| {
            d.border_t_1().border_color(t.line)
        })
        .children(app_menu_btn)
        .children(update_pill)
        .child(div().flex_1().min_w(px(0.)))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.))
                .children(presets_btn)
                .children(pin_btn)
                .child(settings_btn),
        )
}

#[cfg(test)]
mod tests {
    use iris_api::{SidebarEntryPlacement, TitlebarMode, UiShellSpec, UiThemeSpec};
    use iris_app::EffectiveShellConfig;
    use iris_core::settings::{ChromeStylePreference, ResolvedChromeStyle};

    use super::{
        SidebarEntriesPosition, can_merge_entries_into_controls_header,
        resolve_sidebar_entries_position, update_pill_width_budget,
    };

    #[test]
    fn sidebar_entries_position_respects_auto_top_bottom_and_hidden() {
        assert_eq!(
            resolve_sidebar_entries_position(EffectiveShellConfig::preset(
                ResolvedChromeStyle::Standard
            )),
            SidebarEntriesPosition::Hidden
        );
        assert_eq!(
            resolve_sidebar_entries_position(EffectiveShellConfig::preset(
                ResolvedChromeStyle::Minimal
            )),
            SidebarEntriesPosition::Bottom
        );

        let top_spec = UiThemeSpec {
            shell: Some(UiShellSpec {
                titlebar: Some(TitlebarMode::Docked),
                sidebar_entries: Some(SidebarEntryPlacement::Top),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            resolve_sidebar_entries_position(EffectiveShellConfig::resolve(
                ChromeStylePreference::Auto,
                Some(&top_spec)
            )),
            SidebarEntriesPosition::Top
        );

        let hidden_spec = UiThemeSpec {
            shell: Some(UiShellSpec {
                titlebar: Some(TitlebarMode::Hidden),
                sidebar_entries: Some(SidebarEntryPlacement::Hidden),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            resolve_sidebar_entries_position(EffectiveShellConfig::resolve(
                ChromeStylePreference::Auto,
                Some(&hidden_spec)
            )),
            SidebarEntriesPosition::Hidden
        );
    }

    #[test]
    fn update_pill_budget_and_minimal_crown_merge_fit_narrow_and_standard_sidebars() {
        // On ultra-narrow 160px Windows sidebar with all 4 buttons (AppMenu, Presets, Pin, Settings),
        // the optional update pill yields cleanly (`None`) instead of clipping any action button.
        assert_eq!(
            update_pill_width_budget(160.0, true, true, true, 28.0),
            None
        );
        let mac_narrow = update_pill_width_budget(160.0, false, true, true, 28.0)
            .expect("macOS 160px sidebar fits 3 buttons + update pill");
        assert!((44.0..=168.0).contains(&mac_narrow));
        assert!(mac_narrow + 12.0 + 3.0 * 28.0 + 16.0 <= 160.0 + 0.01);

        let mac_std = update_pill_width_budget(220.0, false, true, true, 28.0).unwrap();
        let win_std = update_pill_width_budget(220.0, true, true, true, 28.0).unwrap();
        assert!((44.0..=168.0).contains(&mac_std));
        assert!((44.0..=168.0).contains(&win_std));
        assert!(mac_std > win_std);
        assert!(mac_std + 12.0 + 3.0 * 28.0 + 16.0 <= 220.0 + 0.01);
        assert!(win_std + 12.0 + 4.0 * 28.0 + 20.0 <= 220.0 + 0.01);

        let minimal = EffectiveShellConfig::preset(ResolvedChromeStyle::Minimal);
        // Windows right sidebar merges into top crown at >= 281px (1.0x) / >= 321px (1.35x),
        // falling back cleanly to the bottom strip on narrower widths without colliding with
        // `minimal-win-controls`.
        assert!(!can_merge_entries_into_controls_header(
            false, minimal, true, 220.0, 28.0
        ));
        assert!(!can_merge_entries_into_controls_header(
            false, minimal, true, 280.0, 28.0
        ));
        assert!(can_merge_entries_into_controls_header(
            false, minimal, true, 288.0, 28.0
        ));
        assert!(!can_merge_entries_into_controls_header(
            false, minimal, true, 288.0, 38.0
        ));
        assert!(can_merge_entries_into_controls_header(
            false, minimal, true, 324.0, 38.0
        ));
        // macOS left sidebar merges into top crown at >= 176px (1.0x) / >= 206px (1.35x)
        // (both well below MIN_DIRECTORY_WIDTH = 220px).
        assert!(!can_merge_entries_into_controls_header(
            true, minimal, true, 160.0, 28.0
        ));
        assert!(can_merge_entries_into_controls_header(
            true, minimal, true, 180.0, 28.0
        ));
        assert!(can_merge_entries_into_controls_header(
            true, minimal, true, 220.0, 38.0
        ));
        // Opposite-side sidebars (`needs_controls_header = false`) keep their entry strip.
        assert!(!can_merge_entries_into_controls_header(
            false, minimal, false, 320.0, 28.0
        ));
    }
}
