//! Platform-native windowed and frameless-overlay title bar: shared host
//! chrome across all [`WindowFrame`](iris_core::settings::WindowFrame) / [`DockStyle`](iris_core::settings::DockStyle)
//! layouts and media kinds.
//!
//! macOS (`IS_MACOS`):
//! - Left: runtime-sized native `NSWindow` traffic lights + blue Pin light → (`SidebarToggle` when `Side::Left`)
//! - Middle: pointer-threshold drag area with `folder / file`, empty while nothing is open
//! - Right: safe mode, workbench, update and preset text actions when they apply, then
//!   `[Frameless]` `[Settings]` (`[SidebarToggle]` when `Side::Right`)
//!
//! Windows (`!IS_MACOS`):
//! - Left: compact `☰` in-window App Menu → (`SidebarToggle` when `Side::Left`)
//! - Middle: `WindowControlArea::Drag` (leaving top 4px unobstructed for `HTTOP` when windowed)
//!   containing the same breadcrumb
//! - Right: the same actions, then the compact 40px Win11 caption strip: `[Pin]` + OS trio when
//!   windowed, or `[Minimize]` `[Exit Fullscreen]` `[Close]` in fullscreen.

mod app_menu;
mod chrome;
mod controls;

use gpui::{
    AnyElement, App, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Styled, Window, WindowControlArea, div, prelude::FluentBuilder, px,
};
use iris_core::settings::Side;

use super::WindowShell;
use super::kit::{ellipsis_text, hstack};
use super::views::model_listener;
use crate::platform;
use crate::theme::{SPACE_SM, SPACE_XS, ThemeTokens};

pub(super) use app_menu::render_app_menu;
pub(super) use chrome::LightHover;

/// Shared titlebar layout spacing & geometry metrics.
const HAIRLINE_PX: f32 = 1.;
const TIGHT_GAP: f32 = 2.;
const COMPACT_GAP: f32 = 6.;
const MACOS_TOOLS_TRAIL_PAD: f32 = 10.;
const WINDOWS_DIVIDER_H: f32 = 12.;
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
    let win_w = f32::from(window.viewport_size().width);
    let dir_side = m.settings().directory_side;

    let normal_width = win_w / t.ui_scale.max(1.);
    let hide_dividers = m.hide_shell_dividers();
    let compact = normal_width < 680.;
    let mac = platform::IS_MACOS;
    let drag_pad = if mac { SPACE_SM } else { COMPACT_GAP };

    let workbench = (m.shell_presentation().titlebar == super::chrome::TitlebarState::Docked)
        .then(|| super::workbench_view::render_workbench_header(model, cx))
        .flatten();
    let title = div()
        .id("drag")
        .relative()
        .when(workbench.is_none(), |d| d.flex_1())
        .when(workbench.is_some(), |d| d.w(px(drag_pad * 2.)).flex_none())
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
        .when(workbench.is_none(), |d| {
            d.children(render_title_breadcrumb(m, normal_width, compact, t))
        });

    let sidebar = || controls::render_sidebar_button(model, m, t);
    let tools = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(if mac { SPACE_XS } else { TIGHT_GAP }))
        .when(mac, |d| d.pr(px(MACOS_TOOLS_TRAIL_PAD)))
        .children(controls::render_safe_mode_controls(model, m, compact, t))
        .children(controls::render_workbench_control(model, m, compact, t))
        .children(controls::render_update_button(model, m, t))
        .children(controls::render_preset_button(model, m, compact, t))
        .child(controls::render_frameless_button(model, m, t))
        .child(controls::render_settings_button(model, m, t))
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
        .children(workbench)
        .child(title)
        .child(tools)
        .when(!mac, |d| {
            d.child(caption_divider(hide_dividers, t))
                .child(chrome::win_controls(model, m, window, t))
        })
}

fn caption_divider(hide_dividers: bool, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .w(px(HAIRLINE_PX))
        .h(px(WINDOWS_DIVIDER_H))
        .mx(px(TIGHT_GAP))
        .when(!hide_dividers, |d| d.bg(t.line))
}

fn render_title_breadcrumb(
    m: &WindowShell,
    win_w: f32,
    compact: bool,
    t: ThemeTokens,
) -> Option<AnyElement> {
    if let Some(title) = m.document_viewer.title() {
        return Some(
            ellipsis_text(title)
                .flex_1()
                .text_size(t.text_md)
                .text_color(t.text)
                .into_any_element(),
        );
    }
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
    let folder = session
        .current()
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .or_else(|| {
            m.plugins()
                .active_stream_meta()
                .and_then(|meta| meta.plugin_id.as_deref())
                .map(|pid| m.plugins().display_name(pid))
        })
        // The file name matters more once the window is narrow.
        .filter(|folder| !compact && !folder.is_empty());
    let folder_cap = (win_w * 0.15).clamp(56., 160.);
    Some(
        hstack(COMPACT_GAP)
            .flex_1()
            .min_w_0()
            .text_size(t.text_md)
            .when_some(folder, |d, folder| {
                d.child(
                    ellipsis_text(folder)
                        .flex_shrink_1()
                        .max_w(px(folder_cap))
                        .text_color(t.text_faint),
                )
                .child(div().flex_none().text_color(t.text_faint).child("/"))
            })
            .child(ellipsis_text(file).flex_1().text_color(t.text))
            .into_any_element(),
    )
}
