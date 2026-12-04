//! Windowed and frameless-overlay title bar: immutable native platform window buttons
//! (Core) paired with declarative slot-driven titlebar items from [`iris_api::ShellLayoutSpec`].

use gpui::{
    App, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement,
    Stateful, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::TimelineStyle;
use iris_core::locale::UiLocale;

use super::WindowShell;
use super::controls::{BarRenderCtx, render_bar_items};
use super::kit::{icon, tip};
use super::views::model_listener;
use crate::assets::Icon;
use crate::platform;
use crate::theme::ThemeTokens;

pub(super) fn render_titlebar(
    model: &Entity<WindowShell>,
    overlay_mode: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let modal_open = m.has_active_modal();
    let drag_area = drag_area(model, m, modal_open, t, window, cx);

    let bar = div()
        .h(t.titlebar_h)
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .bg(if overlay_mode {
            t.overlay
        } else {
            t.titlebar_bg
        })
        .border_b_1()
        .border_color(t.line)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if platform::IS_MACOS {
        bar.child(mac_buttons(model, loc, t)).child(drag_area)
    } else {
        bar.child(drag_area).child(win_buttons(model, loc, t))
    }
}

/// Draggable middle of the bar: declarative slots from `ShellLayoutSpec.titlebar`.
fn drag_area(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let layout = m.effective_shell_layout();
    let rows = layout.titlebar.map(|b| b.rows).unwrap_or_default();
    let first_row = rows.first().map(Vec::as_slice).unwrap_or(&[]);
    let avail_w = (f32::from(window.viewport_size().width) - 100.).max(240.);
    let bar_ctx = BarRenderCtx {
        avail_w,
        compact: true,
        modal_open,
        timeline_style: TimelineStyle::Seam,
    };
    let items = render_bar_items(model, first_row, bar_ctx, t, Some(window), cx, "tb");

    div()
        .id("drag")
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .flex()
        .items_center()
        .gap(px(8.))
        .pl(px(if platform::IS_MACOS { 12. } else { 14. }))
        .pr(px(10.))
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, ev: &MouseDownEvent, window, _| {
                if ev.click_count >= 2 {
                    this.active_mut().pending_win_drag_origin = None;
                    platform::titlebar_double_click(window);
                } else if platform::IS_MACOS {
                    platform::begin_window_drag(window);
                } else {
                    this.active_mut().pending_win_drag_origin = Some(ev.position);
                }
            }),
        )
        .children(items)
}

/// One 22px window-control button (close / minimize / maximize / fullscreen).
fn win_btn(
    id: &'static str,
    glyph: Icon,
    label: &'static str,
    danger_hover: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .group(id)
        .size(px(22.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.radius_md)
        .border_1()
        .border_color(t.line)
        .cursor_pointer()
        .tooltip(tip(label, None))
        .when(danger_hover, |d| {
            d.hover(|s| s.bg(t.danger).border_color(t.danger))
        })
        .when(!danger_hover, |d| {
            d.hover(|s| s.bg(t.hover).border_color(t.line_strong))
        })
        .child(icon(glyph, 11., t.text_dim).group_hover(id, move |s| s.text_color(t.text)))
}

fn close_btn(model: &Entity<WindowShell>, loc: UiLocale, t: ThemeTokens) -> impl IntoElement {
    win_btn("win-close", Icon::Close, loc.pick("关闭", "Close"), true, t).on_click(model_listener(
        model,
        |this, _, window, _| {
            this.shutdown();
            window.remove_window();
        },
    ))
}

fn minimize_btn(loc: UiLocale, t: ThemeTokens) -> impl IntoElement {
    win_btn(
        "win-min",
        Icon::Minimize,
        loc.pick("最小化", "Minimize"),
        false,
        t,
    )
    .on_click(|_, window, _| window.minimize_window())
}

/// macOS traffic-light order: close, minimize, fullscreen.
fn mac_buttons(model: &Entity<WindowShell>, loc: UiLocale, t: ThemeTokens) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .pl(px(10.))
        .child(close_btn(model, loc, t))
        .child(minimize_btn(loc, t))
        .child(
            win_btn(
                "win-full",
                Icon::Maximize,
                loc.pick("全屏", "Fullscreen"),
                false,
                t,
            )
            .on_click(|_, window, _| window.toggle_fullscreen()),
        )
}

/// Windows / Linux order: minimize, maximize, close.
fn win_buttons(model: &Entity<WindowShell>, loc: UiLocale, t: ThemeTokens) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .pr(px(10.))
        .child(minimize_btn(loc, t))
        .child(
            win_btn(
                "win-max",
                Icon::Maximize,
                loc.pick("最大化 / 还原", "Maximize / Restore"),
                false,
                t,
            )
            .on_click(|_, window, _| platform::toggle_maximize(window)),
        )
        .child(close_btn(model, loc, t))
}
