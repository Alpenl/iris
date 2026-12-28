//! Platform-native windowed and frameless-overlay title bar: shared host
//! chrome across all [`WindowFrame`](iris_core::settings::WindowFrame) / [`DockStyle`](iris_core::settings::DockStyle)
//! layouts and media kinds.
//!
//! macOS (`IS_MACOS`):
//! - Left: runtime-sized native `NSWindow` traffic lights + blue Pin light → (`SidebarToggle` when `Side::Left`)
//! - Middle: pointer-threshold drag area with `IRIS` (responsive `vX.Y.Z`) + filename-prioritized breadcrumb
//! - Right: `[UpdatePill?]` `[PresetPill]` `[Frameless]` `[Settings]` (`[SidebarToggle]` when `Side::Right`)
//!
//! Windows (`!IS_MACOS`):
//! - Left: compact `☰` in-window App Menu → (`SidebarToggle` when `Side::Left`)
//! - Middle: `WindowControlArea::Drag` (leaving top 4px unobstructed for `HTTOP` when windowed)
//!   containing `IRIS` (responsive `vX.Y.Z`) + divider + filename-prioritized breadcrumb
//! - Right: `[UpdatePill?]` `[PresetPill]` `[Frameless]` `[Settings]` (`[SidebarToggle]` when `Side::Right`) |
//!   compact 40px Win11 caption strip: `[Pin]` + OS trio when windowed, or
//!   `[Minimize]` `[Exit Fullscreen]` `[Close]` in fullscreen.

mod app_menu;
mod chrome;
mod controls;

use gpui::{
    AnyElement, App, Div, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, Styled, Window, WindowControlArea, div, prelude::FluentBuilder,
    px,
};
use iris_core::settings::Side;

use super::WindowShell;
use super::kit::{ellipsis_text, hstack};
use super::views::model_listener;
use crate::platform;
use crate::theme::{SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

pub(super) use app_menu::render_app_menu;
pub(super) use chrome::LightHover;

/// Shared titlebar layout spacing & geometry metrics.
const HAIRLINE_PX: f32 = 1.;
const TIGHT_GAP: f32 = 2.;
const COMPACT_GAP: f32 = 6.;
const MACOS_TOOLS_TRAIL_PAD: f32 = 10.;
const MACOS_DIVIDER_H: f32 = 14.;
const WINDOWS_DIVIDER_H: f32 = 12.;
const VERSION_PAD_X: f32 = 5.;
/// Unmaximized Windows top non-client resize edge (`HTTOP`) kept clear of drag/caption areas.
pub(super) const WIN_TOP_RESIZE_EDGE: f32 = SPACE_XS;

pub(super) fn render_titlebar(
    model: &Entity<WindowShell>,
    overlay_mode: bool,
    pin_opacity: f32,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let modal_open = m.has_active_modal();
    let win_w = f32::from(window.viewport_size().width);
    let dir_side = m.settings().directory_side;

    let normal_width = win_w / t.ui_scale.max(1.);
    let breadcrumb = render_title_breadcrumb(m, normal_width, t, cx);
    let show_version = breadcrumb.is_none() && !m.page_names_media() && normal_width >= 640.;
    let hide_dividers = m.hide_shell_dividers();
    let compact = normal_width < 680.;
    let mac = platform::IS_MACOS;
    let drag_pad = if mac { SPACE_SM } else { COMPACT_GAP };

    let title = div()
        .id("drag")
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .flex()
        .items_center()
        .gap(px(drag_pad))
        .px(px(drag_pad))
        .when(mac, |d| {
            d.on_mouse_down(
                MouseButton::Left,
                model_listener(model, |this, ev: &MouseDownEvent, window, _| {
                    if ev.click_count >= 2 {
                        this.active_mut().pending_win_drag_origin = None;
                        platform::titlebar_double_click(window);
                    } else {
                        this.active_mut().pending_win_drag_origin = Some(ev.position);
                    }
                }),
            )
        })
        .when(!mac && !m.is_fullscreen(), |d| {
            let maximized = crate::ui::state::is_window_maximized(window);
            d.child(
                // Leave the native top resize edge above the Windows drag area.
                div()
                    .absolute()
                    .inset_0()
                    .when(maximized, |d| d.top_0())
                    .when(!maximized, |d| d.top(px(WIN_TOP_RESIZE_EDGE)))
                    .window_control_area(WindowControlArea::Drag),
            )
        })
        .when(!compact && breadcrumb.is_some(), |d| {
            d.when_some(m.theme_illustration.as_ref(), |d, art| {
                d.child(
                    gpui::img(art.clone())
                        .flex_none()
                        .size(t.titlebar_h * 0.68)
                        .rounded_full(),
                )
            })
        })
        .child(render_brand_version(show_version, t, cx))
        .when_some(breadcrumb, |d, bc| {
            d.child(titlebar_divider(hide_dividers, t, 0.))
                .child(bc)
                .when(normal_width >= 900., |d| {
                    d.children(m.playback().media_info().map(|info| {
                        ellipsis_text(info)
                            .max_w(px(win_w * 0.21))
                            .font_family(ThemeFonts::of(cx).mono)
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                    }))
                })
        });

    let sidebar = || controls::render_sidebar_button(model, m, t);
    let tools = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(if mac { SPACE_XS } else { TIGHT_GAP }))
        .when(mac, |d| d.pr(px(MACOS_TOOLS_TRAIL_PAD)))
        .when(m.is_portrait_window() && !m.is_fullscreen(), |d| {
            d.child(controls::render_restore_button(model, m, t))
        })
        .when(!m.is_portrait_window(), |d| {
            d.children(controls::render_safe_mode_controls(
                model, m, modal_open, compact, t,
            ))
            .children(controls::render_fullscreen_display_controls(
                model, m, compact, t, cx,
            ))
            .children(controls::render_workbench_controls(
                model, m, modal_open, compact, t,
            ))
            .children(controls::render_update_pill(
                model, m, modal_open, compact, t,
            ))
            .child(controls::render_preset_pill(
                model, m, modal_open, compact, t,
            ))
            .child(controls::render_frameless_button(model, m, t))
            .child(controls::render_settings_button(model, m, t))
        })
        .when(dir_side == Side::Right, |d| d.child(sidebar()));

    div()
        .id("titlebar")
        .h(t.titlebar_h)
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .overflow_hidden()
        .bg(if overlay_mode {
            t.overlay
        } else {
            t.titlebar_bg
        })
        .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
        .when(mac, |d| {
            let slot = chrome::macos_light_slot(window, f32::from(t.titlebar_h));
            d.child(chrome::macos_window_controls(
                model,
                m,
                slot,
                pin_opacity,
                window,
                t,
            ))
        })
        .when(!mac, |d| {
            d.pl(px(SPACE_XS))
                .child(controls::render_app_menu_button(model, m, t))
        })
        .when(dir_side == Side::Left, |d| d.child(sidebar()))
        .child(title)
        .child(tools)
        .when(!mac, |d| {
            d.child(titlebar_divider(hide_dividers, t, TIGHT_GAP))
                .child(chrome::win_controls(model, m, window, t))
        })
}

fn titlebar_divider(hide_dividers: bool, t: ThemeTokens, margin_x: f32) -> Div {
    let divider_h = if platform::IS_MACOS {
        MACOS_DIVIDER_H
    } else {
        WINDOWS_DIVIDER_H
    };
    div()
        .flex_none()
        .w(px(HAIRLINE_PX))
        .h(px(divider_h))
        .mx(px(margin_x))
        .when(!hide_dividers, |d| d.bg(t.line))
}

fn render_brand_version(show_version: bool, t: ThemeTokens, cx: &App) -> Div {
    hstack(COMPACT_GAP)
        .flex_none()
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::BOLD)
                .text_size(if platform::IS_MACOS {
                    t.text_lg
                } else {
                    t.text_md
                })
                .text_color(t.text)
                .whitespace_nowrap()
                .child("IRIS"),
        )
        .when(show_version, |d| {
            d.child(
                div()
                    .flex_none()
                    .px(px(VERSION_PAD_X))
                    .py(px(HAIRLINE_PX))
                    .rounded(t.radius_sm)
                    .bg(t.panel)
                    .border_1()
                    .border_color(t.line)
                    .font_family(ThemeFonts::of(cx).mono)
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .whitespace_nowrap()
                    .child(concat!("v", env!("CARGO_PKG_VERSION"))),
            )
        })
}

fn render_title_breadcrumb(
    m: &WindowShell,
    win_w: f32,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    if m.page_names_media() {
        return None;
    }
    let session = m.playback_view();
    let file = session
        .current()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .or_else(|| session.current_title().map(str::to_string))?;
    // Name where the playing item comes from, not what the sidebar happens to browse.
    let local_parent = session
        .current()
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned());
    let remote_badge = local_parent.is_none();
    let folder = local_parent.unwrap_or_else(|| {
        m.plugins()
            .active_stream_meta()
            .and_then(|meta| meta.plugin_id.as_deref())
            .map(|pid| m.plugins().display_name(pid))
            .unwrap_or_else(|| m.ui_locale().pick("远程媒体", "Remote Media").to_string())
    });
    // Prioritize filename on narrow windows by collapsing the folder prefix below 680px.
    let show_folder = !folder.is_empty() && win_w >= 680.;
    let folder_cap = (win_w * 0.15).clamp(56., 128.);
    Some(
        hstack(COMPACT_GAP)
            .flex_1()
            .min_w_0()
            .font_family(ThemeFonts::of(cx).mono)
            .text_size(t.text_sm)
            .when(show_folder, |d| {
                d.child(
                    ellipsis_text(folder)
                        .flex_shrink_1()
                        .max_w(px(folder_cap))
                        .text_color(if remote_badge { t.accent } else { t.text_dim }),
                )
                .child(div().flex_none().text_color(t.text_faint).child("/"))
            })
            .child(ellipsis_text(file).flex_1().text_color(t.text))
            .into_any_element(),
    )
}
