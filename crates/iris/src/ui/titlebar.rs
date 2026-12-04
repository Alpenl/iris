//! Windowed and frameless-overlay title bar: permanent immutable host chrome across
//! all `ResolvedChromeStyle` modes and media kinds.
//!
//! macOS (`IS_MACOS`):
//! - Left: 4-control window cluster (traffic-light Close / Minimize / Fullscreen-or-Zoom +
//!   Always-on-Top Pin) | `SidebarToggle` (probed to `anchor_sidebar_toggle`) + `IRIS vX.Y.Z`
//! - Middle: drag area with optional media breadcrumb (`folder / filename`)
//! - Right: conditional `UpdatePill` + permanent `Settings` gear (probed to `anchor_settings`)
//!
//! Windows (`!IS_MACOS`):
//! - Left: `IRIS vX.Y.Z` | `SidebarToggle` (probed to `anchor_sidebar_toggle`) + optional
//!   media breadcrumb (`folder / filename`) inside the drag area
//! - Right: conditional `UpdatePill` + `Settings` gear (probed to `anchor_settings`) |
//!   4 flush full-height Win11 caption controls (Always-on-Top Pin / Minimize / Maximize-or-Restore / Close)

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, Entity, FontWeight, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ParentElement, Rgba, Stateful,
    StatefulInteractiveElement, Styled, Window, canvas, div, prelude::FluentBuilder, px, rgb, rgba,
};
use iris_app::UpdaterState;
use iris_core::locale::UiLocale;
use iris_core::settings::Side;

use super::WindowShell;
use super::actions::{OpenSettings, ToggleAlwaysOnTop, ToggleDirectory, ToggleFullscreen};
use super::kit::{icon, icon_button, tip};
use super::views::model_listener;
use crate::assets::Icon;
use crate::platform;
use crate::theme::{ThemeFonts, ThemeTokens};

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

    let brand_version = render_brand_version(t, cx);
    let sidebar_btn = render_sidebar_button(model, m, t);
    let settings_btn = render_settings_button(model, m, t);
    let update_pill = render_update_pill(model, m.app.updater_state(), modal_open, loc, t);
    let breadcrumb = render_title_breadcrumb(m, t, cx);
    let has_breadcrumb = breadcrumb.is_some();

    let right_tools = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.))
        .children(update_pill)
        .child(settings_btn);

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
        bar.child(mac_controls(model, m, modal_open, t))
            .child(titlebar_divider(t, 4.))
            .child(
                drag_container(model)
                    .gap(px(8.))
                    .pl(px(4.))
                    .pr(px(10.))
                    .child(sidebar_btn)
                    .child(brand_version)
                    .when_some(breadcrumb, |d, bc| {
                        d.child(titlebar_divider(t, 0.)).child(bc)
                    })
                    .when(!has_breadcrumb, |d| d.child(div().flex_1()))
                    .child(right_tools),
            )
    } else {
        bar.child(
            drag_container(model)
                .gap(px(8.))
                .pl(px(12.))
                .pr(px(4.))
                .child(brand_version)
                .child(titlebar_divider(t, 0.))
                .child(sidebar_btn)
                .when_some(breadcrumb, |d, bc| {
                    d.child(titlebar_divider(t, 0.)).child(bc)
                })
                .when(!has_breadcrumb, |d| d.child(div().flex_1()))
                .child(right_tools),
        )
        .child(titlebar_divider(t, 4.))
        .child(win_controls(model, m, modal_open, window, t))
    }
}

fn drag_container(model: &Entity<WindowShell>) -> Stateful<Div> {
    div()
        .id("drag")
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .flex()
        .items_center()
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
}

fn titlebar_divider(t: ThemeTokens, margin_x: f32) -> Div {
    div()
        .flex_none()
        .w(px(1.))
        .h(px(14.))
        .mx(px(margin_x))
        .bg(t.line)
}

fn render_brand_version(t: ThemeTokens, cx: &App) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::BOLD)
                .text_size(t.text_lg)
                .text_color(t.text)
                .whitespace_nowrap()
                .child("IRIS"),
        )
        .child(
            div()
                .flex_none()
                .px(px(5.))
                .py(px(1.))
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
}

fn render_sidebar_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let dir_open = m.sidebar_is_visible();
    let left_side = m.settings().directory_side == Side::Left;
    let sidebar_slot = m.chrome.probes.anchor_sidebar_toggle.clone();
    div()
        .relative()
        .flex_none()
        .child(
            icon_button(
                ("tb-dir", usize::from(dir_open)),
                if left_side {
                    Icon::PanelLeft
                } else {
                    Icon::PanelRight
                },
                dir_open,
                t,
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(tip(
                if dir_open {
                    loc.pick("收起侧栏", "Hide Sidebar")
                } else {
                    loc.pick("展开侧栏", "Show Sidebar")
                },
                m.key_hint("toggle_directory"),
            ))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_directory(&ToggleDirectory, w, cx);
            })),
        )
        .child(
            canvas(move |b, _, _| sidebar_slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .size_full(),
        )
}

fn render_settings_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let settings_slot = m.chrome.probes.anchor_settings.clone();
    let settings_open = m.overlays.settings_open;
    div()
        .relative()
        .flex_none()
        .child(
            icon_button(
                ("tb-settings", usize::from(settings_open)),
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
            })),
        )
        .child(
            canvas(move |b, _, _| settings_slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .size_full(),
        )
}

fn render_title_breadcrumb(m: &WindowShell, t: ThemeTokens, cx: &App) -> Option<AnyElement> {
    let session = m.playback_view();
    let file = session
        .current()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .or_else(|| session.current_title().map(str::to_string))?;
    let remote_badge = !m.catalog().active_source().is_local();
    let folder = m
        .catalog()
        .titlebar_folder_label(session.current_uri().is_some());
    Some(
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(px(6.))
            .font_family(ThemeFonts::of(cx).mono)
            .text_size(t.text_sm)
            .when(!folder.is_empty(), |d| {
                d.child(
                    div()
                        .flex_shrink()
                        .min_w(px(0.))
                        .max_w(px(140.))
                        .line_clamp(1)
                        .text_ellipsis()
                        .text_color(if remote_badge { t.accent } else { t.text_dim })
                        .child(folder),
                )
                .child(div().flex_none().text_color(t.text_faint).child("/"))
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .line_clamp(1)
                    .text_ellipsis()
                    .text_color(t.text)
                    .child(file),
            )
            .into_any_element(),
    )
}

fn render_update_pill(
    model: &Entity<WindowShell>,
    state: &UpdaterState,
    modal_open: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> Option<AnyElement> {
    #[derive(Clone, Copy)]
    enum PillAction {
        Restart,
        Download,
        OpenSettings,
    }

    let (id, glyph, label, tooltip_text, highlight, action) = match state {
        UpdaterState::ReadyToRestart {
            info,
            can_replace_in_place,
            ..
        } => {
            if *can_replace_in_place {
                let lbl = match loc {
                    UiLocale::ZhHans => format!("v{} 就绪 · 重启更新", info.version),
                    UiLocale::En => format!("v{} Ready · Restart", info.version),
                };
                (
                    "win-upd-ready",
                    Icon::ArrowUp,
                    lbl,
                    loc.pick(
                        "新版本已完成 SHA-256 校验，点击立即替换并重启 Iris",
                        "SHA-256 verified — click to replace and restart Iris",
                    ),
                    true,
                    PillAction::Restart,
                )
            } else {
                let lbl = match loc {
                    UiLocale::ZhHans => format!("新版本 v{}", info.version),
                    UiLocale::En => format!("Update v{}", info.version),
                };
                (
                    "win-upd-staged",
                    Icon::ArrowUp,
                    lbl,
                    loc.pick(
                        "新版本已下载完成，点击定位更新包",
                        "Update downloaded — click to reveal package",
                    ),
                    true,
                    PillAction::Restart,
                )
            }
        }
        UpdaterState::Available {
            info,
            can_replace_in_place,
            ..
        } => {
            let lbl = match loc {
                UiLocale::ZhHans => format!("新版本 v{}", info.version),
                UiLocale::En => format!("Update v{}", info.version),
            };
            (
                "win-upd-avail",
                Icon::ArrowUp,
                lbl,
                if *can_replace_in_place {
                    loc.pick(
                        "发现新版本，点击后台下载并准备更新",
                        "Update available — click to download in background",
                    )
                } else {
                    loc.pick(
                        "发现新版本，点击打开更新设置",
                        "Update available — click to open Update Settings",
                    )
                },
                true,
                if *can_replace_in_place {
                    PillAction::Download
                } else {
                    PillAction::OpenSettings
                },
            )
        }
        UpdaterState::Downloading {
            info,
            downloaded_bytes,
            total_bytes,
        } => {
            let label = if let Some(total) = total_bytes.filter(|&tot| tot > 0) {
                let pct = (downloaded_bytes.saturating_mul(100) / total).min(100);
                match loc {
                    UiLocale::ZhHans => format!("更新 {pct}%"),
                    UiLocale::En => format!("Updating {pct}%"),
                }
            } else {
                match loc {
                    UiLocale::ZhHans => format!("下载 v{}…", info.version),
                    UiLocale::En => format!("Downloading v{}…", info.version),
                }
            };
            (
                "win-upd-dl",
                Icon::Refresh,
                label,
                loc.pick(
                    "正在后台下载并校验更新包，点击查看进度",
                    "Downloading and verifying update — click for details",
                ),
                false,
                PillAction::OpenSettings,
            )
        }
        _ => return None,
    };

    Some(
        div()
            .id(id)
            .group(id)
            .flex_shrink()
            .min_w(px(0.))
            .max_w(px(168.))
            .h(px((f32::from(t.control_h_sm) - 2.).max(22.)))
            .px(px(7.))
            .flex()
            .items_center()
            .gap(px(5.))
            .rounded(t.radius_md)
            .border_1()
            .border_color(if highlight { t.accent } else { t.line_strong })
            .bg(if highlight { t.selected } else { t.panel })
            .tooltip(tip(tooltip_text, None))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(!modal_open, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(t.hover).border_color(t.accent))
                    .on_click(model_listener(model, move |this, _, _, cx| match action {
                        PillAction::Restart => this.apply_ready_update_and_restart(cx),
                        PillAction::Download => this.trigger_update_download(cx),
                        PillAction::OpenSettings => this.open_update_settings(cx),
                    }))
            })
            .child(icon(glyph, 11., t.accent))
            .child(
                div()
                    .min_w(px(0.))
                    .line_clamp(1)
                    .text_ellipsis()
                    .text_size(t.text_sm)
                    .text_color(if highlight { t.text } else { t.text_muted })
                    .child(label),
            )
            .into_any_element(),
    )
}

fn mac_traffic_light(
    id: &'static str,
    fill: Rgba,
    hover_fill: Rgba,
    glyph: Icon,
    glyph_color: Rgba,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(12.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(99.))
        .bg(fill)
        .border_1()
        .border_color(rgba(0x0000001F))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_fill).border_color(rgba(0xFFFFFF33)))
        .active(|s| s.opacity(0.82))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            icon(glyph, 8., rgba(0x00000000))
                .group_hover("mac-win-ctrls", move |s| s.text_color(glyph_color)),
        )
}

fn mac_pin_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let pinned = m.settings().always_on_top;
    let pin_hint = m.key_hint("toggle_always_on_top");
    div()
        .id(("win-pin", usize::from(pinned)))
        .group("win-pin")
        .size(px(20.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(99.))
        .when(pinned, |d| {
            d.bg(t.selected).border_1().border_color(t.accent)
        })
        .when(!pinned && !modal_open, |d| d.hover(|s| s.bg(t.hover)))
        .tooltip(tip(
            if pinned {
                loc.pick("取消窗口置顶", "Disable Always on Top")
            } else {
                loc.pick("窗口置顶", "Always on Top")
            },
            pin_hint,
        ))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!modal_open, |d| {
            d.cursor_pointer()
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
                }))
        })
        .child(
            icon(Icon::Pin, 11., if pinned { t.accent } else { t.text_dim })
                .group_hover("win-pin", move |s| {
                    s.text_color(if pinned { t.accent } else { t.text })
                }),
        )
}

/// macOS top-left 4-control cluster: Close, Minimize, Fullscreen/Zoom, and Always-on-Top Pin.
fn mac_controls(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let close_btn = mac_traffic_light(
        "win-close",
        rgb(0xFF5F57),
        rgb(0xFF736B),
        Icon::Close,
        rgba(0x4D0000D9),
    )
    .tooltip(tip(loc.pick("关闭", "Close"), None))
    .on_click(model_listener(model, |this, _, window, _| {
        this.close_window(window);
    }));

    let minimize_btn = mac_traffic_light(
        "win-min",
        rgb(0xFEBC2E),
        rgb(0xFFCA4B),
        Icon::Minimize,
        rgba(0x5C3A00D9),
    )
    .tooltip(tip(loc.pick("最小化", "Minimize"), None))
    .on_click(|_, window, _| window.minimize_window());

    let zoom_btn = mac_traffic_light(
        "win-full",
        rgb(0x28C840),
        rgb(0x3AD652),
        Icon::Fullscreen,
        rgba(0x004D12D9),
    )
    .tooltip(tip(
        loc.pick(
            "全屏（Option+点击缩放）",
            "Fullscreen (Option-click to Zoom)",
        ),
        m.key_hint("toggle_fullscreen"),
    ))
    .on_click(model_listener(
        model,
        |this, ev: &ClickEvent, window, cx| {
            if ev.modifiers().alt {
                platform::toggle_maximize(window);
            } else {
                this.toggle_fullscreen(&ToggleFullscreen, window, cx);
            }
        },
    ));

    div()
        .flex_none()
        .h_full()
        .flex()
        .items_center()
        .gap(px(4.))
        .pr(px(2.))
        .child(
            div()
                .group("mac-win-ctrls")
                .flex_none()
                .flex()
                .items_center()
                .gap(px(8.))
                .pl(px(12.))
                .pr(px(4.))
                .child(close_btn)
                .child(minimize_btn)
                .child(zoom_btn),
        )
        .child(mac_pin_button(model, m, modal_open, t))
}

fn win_caption_btn(
    id: impl Into<ElementId>,
    group: &'static str,
    width: f32,
    glyph: Icon,
    label: &'static str,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .group(group)
        .w(px(width))
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(t.hover))
        .active(move |s| s.bg(t.selected))
        .tooltip(tip(label, None))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(icon(glyph, 11., t.text_dim).group_hover(group, move |s| s.text_color(t.text)))
}

/// Windows top-right 4 flush full-height caption controls:
/// Always-on-Top Pin, Minimize, Maximize/Restore, and Close.
fn win_controls(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    window: &Window,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let pinned = m.settings().always_on_top;
    let pin_hint = m.key_hint("toggle_always_on_top");
    let maximized = platform::is_window_maximized(window);

    let pin_btn = div()
        .id(("win-pin", usize::from(pinned)))
        .group("win-pin")
        .relative()
        .w(px(38.))
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .when(pinned, |d| d.bg(t.selected))
        .when(!pinned && !modal_open, |d| d.hover(|s| s.bg(t.hover)))
        .tooltip(tip(
            if pinned {
                loc.pick("取消窗口置顶", "Disable Always on Top")
            } else {
                loc.pick("窗口置顶", "Always on Top")
            },
            pin_hint,
        ))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!modal_open, |d| {
            d.cursor_pointer()
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
                }))
        })
        .child(
            icon(Icon::Pin, 12., if pinned { t.accent } else { t.text_dim })
                .group_hover("win-pin", move |s| {
                    s.text_color(if pinned { t.accent } else { t.text })
                }),
        )
        .when(pinned, |d| {
            d.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(px(8.))
                    .right(px(8.))
                    .h(px(2.))
                    .bg(t.accent),
            )
        });

    let min_btn = win_caption_btn(
        "win-min",
        "win-min",
        40.,
        Icon::Minimize,
        loc.pick("最小化", "Minimize"),
        t,
    )
    .on_click(|_, window, _| window.minimize_window());

    let max_btn = win_caption_btn(
        ("win-max", usize::from(maximized)),
        "win-max",
        40.,
        if maximized {
            Icon::Restore
        } else {
            Icon::Maximize
        },
        if maximized {
            loc.pick("还原窗口", "Restore Window")
        } else {
            loc.pick("最大化窗口", "Maximize Window")
        },
        t,
    )
    .on_click(|_, window, _| platform::toggle_maximize(window));

    let close_btn = div()
        .id("win-close")
        .group("win-close")
        .w(px(42.))
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(0xE81123)))
        .active(|s| s.bg(rgb(0xC50F1F)))
        .tooltip(tip(loc.pick("关闭", "Close"), None))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, |this, _, window, _| {
            this.close_window(window);
        }))
        .child(
            icon(Icon::Close, 11., t.text_dim)
                .group_hover("win-close", |s| s.text_color(rgb(0xFFFFFF))),
        );

    div()
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .child(pin_btn)
        .child(min_btn)
        .child(max_btn)
        .child(close_btn)
}
