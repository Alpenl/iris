//! Compact single-row sidebar fallback entry strip for hidden-titlebar (`Minimal`)
//! and explicit `sidebar_entries` (`Top` / `Bottom`) layouts.
//!
//! Hosts ONLY the missing titlebar app-level entries (`Pin`, `Settings`, conditional
//! `UpdatePill`, and Windows `☰` App Menu) without duplicating Open File/Folder/URL
//! controls that already live in the sidebar's own action strips.

use gpui::{
    App, Div, Entity, InteractiveElement, MouseButton, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, canvas, div, prelude::FluentBuilder, px,
};
use iris_app::EffectiveShellConfig;

use super::super::WindowShell;
use super::super::actions::{OpenSettings, ToggleAlwaysOnTop};
use super::super::kit::{icon, icon_button, icon_button_disabled, tip};
use super::super::titlebar::render_update_pill_for;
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

/// Computes the maximum width budget for the conditional update pill so narrow `220px`
/// sidebars always keep `Pin`, `Settings`, and Windows `☰` App Menu unclipped (including
/// when `left_inset` reserves `70px` for macOS traffic lights in top-entries `Minimal` mode).
fn update_pill_width_budget(
    sidebar_w: f32,
    show_app_menu: bool,
    control_h_md: f32,
    left_inset: f32,
) -> f32 {
    let btn_count = if show_app_menu { 3.0 } else { 2.0 };
    let reserved = left_inset + 6.0 + btn_count * control_h_md + (btn_count + 1.0) * 4.0;
    (sidebar_w - reserved).clamp(52.0, 168.0)
}

pub(super) fn render_sidebar_entries(
    model: &Entity<WindowShell>,
    at_top: bool,
    floating: bool,
    sidebar_w: f32,
    left_inset: f32,
    cx: &App,
) -> Stateful<Div> {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let loc = m.ui_locale();
    let hide_dividers = m.hide_shell_dividers();
    let modal_open = m.has_active_modal();
    let show_app_menu = !platform::IS_MACOS && !floating;

    let app_menu_btn = show_app_menu.then(|| {
        let open = m.app_menu_visible() && m.chrome.app_menu_from_sidebar;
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
    });

    let pill_max_w = update_pill_width_budget(
        sidebar_w,
        show_app_menu,
        f32::from(t.control_h_md),
        left_inset,
    );
    let update_pill = render_update_pill_for(model, m, modal_open, t, "sb", pill_max_w);

    let pin_btn = {
        let pinned = m.settings().always_on_top;
        let pin_hint = m.key_hint("toggle_always_on_top");
        let tip_label = if pinned {
            loc.pick("取消窗口置顶", "Disable Always on Top")
        } else {
            loc.pick("窗口置顶", "Always on Top")
        };
        div()
            .id(("sb-win-pin", usize::from(pinned)))
            .group("sb-win-pin")
            .h(t.control_h_md)
            .min_w(t.control_h_md)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.radius_sm)
            .when(pinned, |d| {
                d.bg(t.selected).border_1().border_color(t.accent)
            })
            .tooltip(tip(tip_label, pin_hint))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(modal_open, |d| d.opacity(0.45).cursor_default())
            .when(!modal_open, |d| {
                d.cursor_pointer()
                    .hover(move |s| {
                        if pinned {
                            s.bg(t.hover).border_color(t.accent)
                        } else {
                            s.bg(t.hover)
                        }
                    })
                    .active(move |s| s.bg(t.selected))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.close_app_menu();
                        this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
                    }))
            })
            .child(
                icon(Icon::Pin, 14., if pinned { t.accent } else { t.text_dim })
                    .when(!modal_open, |ic| {
                        ic.group_hover("sb-win-pin", move |s| s.text_color(t.text))
                    }),
            )
    };

    let settings_btn = {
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
                this.close_app_menu();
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
    };

    let align_titlebar = at_top && left_inset > 6.;
    let row_h = if align_titlebar {
        f32::from(t.titlebar_h).max(f32::from(t.control_h_md) + 6.)
    } else {
        f32::from(t.control_h_md) + 6.
    };

    div()
        .id(if at_top {
            "sidebar-entries-top"
        } else {
            "sidebar-entries-bottom"
        })
        .w_full()
        .min_h(px(row_h))
        .when(align_titlebar, |d| d.h(px(row_h)))
        .flex_none()
        .pl(px(left_inset))
        .pr(px(6.))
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
                .child(pin_btn)
                .child(settings_btn),
        )
}

#[cfg(test)]
mod tests {
    use iris_api::{SidebarEntryPlacement, TitlebarMode, UiShellSpec, UiThemeSpec};
    use iris_app::EffectiveShellConfig;
    use iris_core::settings::{ChromeStylePreference, ResolvedChromeStyle};

    use super::{
        SidebarEntriesPosition, resolve_sidebar_entries_position, update_pill_width_budget,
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
    fn update_pill_budget_fits_narrow_220px_sidebar_on_both_platforms() {
        let mac_w = update_pill_width_budget(220.0, false, 28.0, 6.0);
        let mac_tl_w = update_pill_width_budget(220.0, false, 28.0, 70.0);
        let win_w = update_pill_width_budget(220.0, true, 28.0, 6.0);
        assert!((52.0..=168.0).contains(&mac_w));
        assert!((52.0..=168.0).contains(&mac_tl_w));
        assert!((52.0..=168.0).contains(&win_w));
        assert!(mac_w > win_w);
        assert!(mac_w > mac_tl_w);
        assert!(mac_tl_w + 76.0 + 2.0 * 28.0 + 12.0 <= 220.0 + 0.01);
        assert!(win_w + 12.0 + 3.0 * 28.0 + 16.0 <= 220.0 + 0.01);
    }
}
