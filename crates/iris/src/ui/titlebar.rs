//! Platform-native windowed and frameless-overlay title bar: permanent immutable host
//! chrome across all `ResolvedChromeStyle` modes and media kinds.
//!
//! macOS (`IS_MACOS`):
//! - Left: ~70px native `NSWindow` traffic-light spacer → `SidebarToggle` (probed to
//!   `anchor_sidebar_toggle`) → `IRIS` (responsive `vX.Y.Z`)
//! - Middle: pointer-threshold drag area with filename-prioritized media breadcrumb
//! - Right: `[UpdatePill?]` `[Pin]` `[Settings]` (probed to `anchor_settings`)
//!
//! Windows (`!IS_MACOS`):
//! - Left: compact `☰` in-window App Menu → `SidebarToggle` (probed to `anchor_sidebar_toggle`)
//! - Middle: `WindowControlArea::Drag` (leaving top 4px unobstructed for `HTTOP` when windowed)
//!   containing `IRIS` (responsive `vX.Y.Z`) + divider + filename-prioritized breadcrumb
//! - Right: `[UpdatePill?]` `[Settings]` `[Pin]` | uniform 46px Win11 OS caption trio
//!   (`WindowControlArea::{Min, Max, Close}` with inactive dimming & `#C42B1C` Close hover)

use gpui::{
    AnyElement, App, Div, ElementId, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, Rgba, Stateful, StatefulInteractiveElement, Styled,
    Window, WindowControlArea, canvas, div, prelude::FluentBuilder, px, rgb,
};
use iris_app::UpdaterState;
use iris_core::locale::UiLocale;
use iris_core::settings::Side;

use super::WindowShell;
use super::actions::{
    OpenCommandPalette, OpenFile, OpenFolder, OpenSettings, OpenStreamUrl, ToggleAlwaysOnTop,
    ToggleDirectory,
};
use super::kit::modal::{menu_divider, menu_row};
use super::kit::{icon, icon_button, icon_button_disabled, tip};
use super::state::SettingsTab;
use super::strings::{actions::action_title, chrome};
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
    let win_w = f32::from(window.viewport_size().width);

    let breadcrumb = render_title_breadcrumb(m, win_w, t, cx);
    let has_breadcrumb = breadcrumb.is_some();
    let show_version = !has_breadcrumb && win_w >= 640.;

    let brand_version = render_brand_version(show_version, t, cx);
    let sidebar_btn = render_sidebar_button(model, m, modal_open, t);
    let settings_btn = render_settings_button(model, m, modal_open, t);
    let pin_btn = render_pin_button(model, m, modal_open, t);
    let update_pill = render_update_pill(model, m.app.updater_state(), modal_open, loc, t);

    let bar = div()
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
        .border_b_1()
        .border_color(t.line);

    if platform::IS_MACOS {
        let right_tools = div()
            .flex_shrink()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(px(4.))
            .pr(px(10.))
            .children(update_pill)
            .child(pin_btn)
            .child(settings_btn);

        bar.child(div().w(px(70.)).h_full().flex_none())
            .child(sidebar_btn)
            .child(
                mac_drag_region(model)
                    .gap(px(8.))
                    .pl(px(8.))
                    .pr(px(8.))
                    .child(brand_version)
                    .when_some(breadcrumb, |d, bc| {
                        d.child(titlebar_divider(t, 0.)).child(bc)
                    })
                    .when(!has_breadcrumb, |d| d.child(div().flex_1())),
            )
            .child(right_tools)
    } else {
        let app_menu_btn = render_app_menu_button(model, m, modal_open, t);
        let right_tools = div()
            .flex_shrink()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(px(4.))
            .pr(px(4.))
            .children(update_pill)
            .child(settings_btn)
            .child(pin_btn);

        bar.child(
            div()
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .gap(px(4.))
                .pl(px(6.))
                .child(app_menu_btn)
                .child(sidebar_btn),
        )
        .child(win_drag_region(
            window,
            brand_version,
            breadcrumb,
            has_breadcrumb,
            t,
        ))
        .child(right_tools)
        .child(titlebar_divider(t, 4.))
        .child(win_controls(m, window, t))
    }
}

/// Renders the anchored Windows in-window App Menu popup below the top-left `☰` button.
pub(super) fn render_app_menu(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let vh = f32::from(window.viewport_size().height);
    let top_y = f32::from(t.titlebar_h) + 2.;
    let max_h = (vh - top_y - 8.).clamp(96., 420.);

    let open_file_row = menu_row(
        "app-menu-open-file",
        Some(Icon::FolderOpen),
        action_title(loc, "open_file"),
        m.key_hint("open_file"),
        false,
        t,
        cx,
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        this.app_menu_open = false;
        this.open_file(&OpenFile, w, cx);
        this.notify_ui(cx);
    }));

    let open_folder_row = menu_row(
        "app-menu-open-folder",
        Some(Icon::Folder),
        action_title(loc, "open_folder"),
        m.key_hint("open_folder"),
        false,
        t,
        cx,
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        this.app_menu_open = false;
        this.open_folder(&OpenFolder, w, cx);
        this.notify_ui(cx);
    }));

    let open_url_row = menu_row(
        "app-menu-open-url",
        Some(Icon::Globe),
        chrome::open_stream_label(loc),
        m.key_hint("open_url"),
        false,
        t,
        cx,
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        this.app_menu_open = false;
        this.open_stream_url_action(&OpenStreamUrl, w, cx);
        this.notify_ui(cx);
    }));

    let palette_row = menu_row(
        "app-menu-palette",
        Some(Icon::Command),
        action_title(loc, "open_palette"),
        m.key_hint("open_palette"),
        false,
        t,
        cx,
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        this.app_menu_open = false;
        this.open_command_palette(&OpenCommandPalette, w, cx);
    }));

    let shortcuts_row = menu_row(
        "app-menu-shortcuts",
        Some(Icon::Sliders),
        loc.pick("快捷键设置…", "Keyboard Shortcuts…"),
        None,
        false,
        t,
        cx,
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        this.app_menu_open = false;
        this.open_settings_tab(Some(SettingsTab::Shortcuts));
        this.focus.focus(w);
        this.reconcile_input_focus(w, cx);
        this.bump_activity(cx);
        this.notify_ui(cx);
    }));

    let reset_row = menu_row(
        "app-menu-reset-appearance",
        Some(Icon::Refresh),
        chrome::reset_appearance_label(loc),
        m.key_hint("reset_appearance"),
        false,
        t,
        cx,
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        this.app_menu_open = false;
        this.reset_appearance(w, cx);
    }));

    let settings_row = menu_row(
        "app-menu-settings",
        Some(Icon::Settings),
        action_title(loc, "open_settings"),
        m.key_hint("open_settings"),
        false,
        t,
        cx,
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        this.app_menu_open = false;
        this.open_settings(&OpenSettings, w, cx);
    }));

    let quit_row = menu_row(
        "app-menu-quit",
        Some(Icon::Close),
        action_title(loc, "quit"),
        m.key_hint("quit"),
        false,
        t,
        cx,
    )
    .on_click(model_listener(model, |this, _, _, cx| {
        this.app_menu_open = false;
        cx.quit();
    }));

    div()
        .id("app-menu-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, _, _, cx| {
                this.app_menu_open = false;
                cx.stop_propagation();
                this.notify_ui(cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            model_listener(model, |this, _, _, cx| {
                this.app_menu_open = false;
                cx.stop_propagation();
                this.notify_ui(cx);
            }),
        )
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id("app-menu")
                .absolute()
                .left(px(6.))
                .top(px(top_y))
                .w(px(236.))
                .max_h(px(max_h))
                .overflow_y_scroll()
                .p(px(4.))
                .flex()
                .flex_col()
                .rounded(t.radius_md)
                .bg(t.panel)
                .border_1()
                .border_color(t.line_strong)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(open_file_row)
                .child(open_folder_row)
                .child(open_url_row)
                .child(menu_divider(t))
                .child(palette_row)
                .child(shortcuts_row)
                .child(reset_row)
                .child(menu_divider(t))
                .child(settings_row)
                .child(quit_row),
        )
}

fn mac_drag_region(model: &Entity<WindowShell>) -> Stateful<Div> {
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
                } else {
                    // Use a small pointer-move threshold so fast double-click zoom isn't swallowed.
                    this.active_mut().pending_win_drag_origin = Some(ev.position);
                }
            }),
        )
}

fn win_drag_region(
    window: &Window,
    brand_version: Div,
    breadcrumb: Option<AnyElement>,
    has_breadcrumb: bool,
    t: ThemeTokens,
) -> Div {
    let maximized = platform::is_window_maximized(window);
    div()
        .relative()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .flex()
        .items_center()
        .child(
            // Leave top ~4px outside `WindowControlArea::Drag` when unmaximized so `HTTOP` resize works.
            div()
                .absolute()
                .top(if maximized { px(0.) } else { px(4.) })
                .left_0()
                .right_0()
                .bottom_0()
                .window_control_area(WindowControlArea::Drag),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(6.))
                .child(brand_version)
                .when_some(breadcrumb, |d, bc| {
                    d.child(titlebar_divider(t, 0.)).child(bc)
                })
                .when(!has_breadcrumb, |d| d.child(div().flex_1())),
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

fn render_brand_version(show_version: bool, t: ThemeTokens, cx: &App) -> Div {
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
        .when(show_version, |d| {
            d.child(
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
        })
}

fn render_app_menu_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let open = m.app_menu_open;
    if modal_open {
        icon_button_disabled("tb-app-menu", Icon::Menu, false, t)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    } else {
        icon_button(("tb-app-menu", usize::from(open)), Icon::Menu, open, t)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(tip(loc.pick("应用菜单", "App Menu"), None))
            .on_click(model_listener(model, |this, _, _, cx| {
                this.overlays.close_menus();
                this.app_menu_open = !this.app_menu_open;
                this.bump_activity(cx);
                this.notify_ui(cx);
            }))
    }
}

fn render_sidebar_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let dir_open = m.sidebar_is_visible();
    let left_side = m.settings().directory_side == Side::Left;
    let sidebar_slot = m.chrome.probes.anchor_sidebar_toggle.clone();
    let glyph = if left_side {
        Icon::PanelLeft
    } else {
        Icon::PanelRight
    };
    let btn = if modal_open {
        icon_button_disabled(("tb-dir", usize::from(dir_open)), glyph, dir_open, t)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    } else {
        icon_button(("tb-dir", usize::from(dir_open)), glyph, dir_open, t)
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
                this.app_menu_open = false;
                this.toggle_directory(&ToggleDirectory, w, cx);
            }))
    };
    div().relative().flex_none().child(btn).child(
        canvas(move |b, _, _| sidebar_slot.set(Some(b)), |_, _, _, _| {})
            .absolute()
            .size_full(),
    )
}

fn render_settings_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let settings_slot = m.chrome.probes.anchor_settings.clone();
    let settings_open = m.overlays.settings_open;
    let btn = if modal_open {
        icon_button_disabled(
            ("tb-settings", usize::from(settings_open)),
            Icon::Settings,
            settings_open,
            t,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    } else {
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
            this.app_menu_open = false;
            this.open_settings(&OpenSettings, w, cx);
        }))
    };
    div().relative().flex_none().child(btn).child(
        canvas(move |b, _, _| settings_slot.set(Some(b)), |_, _, _, _| {})
            .absolute()
            .size_full(),
    )
}

fn render_pin_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let pinned = m.settings().always_on_top;
    let pin_hint = m.key_hint("toggle_always_on_top");
    let tip_label = if pinned {
        loc.pick("取消窗口置顶", "Disable Always on Top")
    } else {
        loc.pick("窗口置顶", "Always on Top")
    };
    div()
        .id(("win-pin", usize::from(pinned)))
        .group("win-pin")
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
                    this.app_menu_open = false;
                    this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
                }))
        })
        .child(
            icon(Icon::Pin, 14., if pinned { t.accent } else { t.text_dim })
                .when(!modal_open, |ic| {
                    ic.group_hover("win-pin", move |s| s.text_color(t.text))
                }),
        )
}

fn render_title_breadcrumb(
    m: &WindowShell,
    win_w: f32,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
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
    // Prioritize filename on narrow windows by collapsing the folder prefix below 680px.
    let show_folder = !folder.is_empty() && win_w >= 680.;
    let folder_cap = (win_w * 0.15).clamp(56., 128.);
    Some(
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(px(6.))
            .font_family(ThemeFonts::of(cx).mono)
            .text_size(t.text_sm)
            .when(show_folder, |d| {
                d.child(
                    div()
                        .flex_shrink()
                        .min_w(px(0.))
                        .max_w(px(folder_cap))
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
            .when(modal_open, |d| d.opacity(0.45).cursor_default())
            .when(!modal_open, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(t.hover).border_color(t.accent))
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        this.app_menu_open = false;
                        match action {
                            PillAction::Restart => this.apply_ready_update_and_restart(cx),
                            PillAction::Download => this.trigger_update_download(cx),
                            PillAction::OpenSettings => this.open_update_settings(cx),
                        }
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

#[derive(Clone, Copy)]
struct WinCaptionStyle {
    rest_fg: Rgba,
    hover_fg: Rgba,
    hover_bg: Rgba,
    active_bg: Rgba,
}

fn win_caption_btn(
    id: impl Into<ElementId>,
    group: &'static str,
    area: WindowControlArea,
    glyph: Icon,
    style: WinCaptionStyle,
    tooltip_label: Option<&'static str>,
) -> Stateful<Div> {
    // Do NOT call `stop_propagation()` or attach `on_click`: GPUI's Win32 NC handlers
    // dispatch SW_MINIMIZE, SW_MAXIMIZE/SW_NORMAL, Win11 Snap Layouts, and WM_CLOSE natively.
    div()
        .id(id)
        .group(group)
        .w(px(46.))
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .window_control_area(area)
        .hover(move |s| s.bg(style.hover_bg))
        .active(move |s| s.bg(style.active_bg))
        .when_some(tooltip_label, |d, label| d.tooltip(tip(label, None)))
        .child(
            icon(glyph, 11., style.rest_fg)
                .group_hover(group, move |s| s.text_color(style.hover_fg)),
        )
}

/// Windows 11 uniform 46px OS caption trio (`Minimize`, `Maximize/Restore`, `Close`)
/// bound to GPUI `WindowControlArea` with inactive-window glyph dimming.
fn win_controls(m: &WindowShell, window: &Window, t: ThemeTokens) -> impl IntoElement {
    let loc = m.ui_locale();
    let maximized = platform::is_window_maximized(window);
    let rest_fg = if window.is_window_active() {
        t.text_muted
    } else {
        t.text_faint
    };
    let neutral = WinCaptionStyle {
        rest_fg,
        hover_fg: t.text,
        hover_bg: t.hover,
        active_bg: t.selected,
    };
    let close_style = WinCaptionStyle {
        rest_fg,
        hover_fg: rgb(0xFFFFFF),
        hover_bg: rgb(0xC42B1C),
        active_bg: rgb(0xB32719),
    };

    let min_btn = win_caption_btn(
        "win-min",
        "win-min",
        WindowControlArea::Min,
        Icon::Minimize,
        neutral,
        Some(loc.pick("最小化", "Minimize")),
    );

    let max_btn = win_caption_btn(
        ("win-max", usize::from(maximized)),
        "win-max",
        WindowControlArea::Max,
        if maximized {
            Icon::Restore
        } else {
            Icon::Maximize
        },
        neutral,
        None,
    );

    let close_btn = win_caption_btn(
        "win-close",
        "win-close",
        WindowControlArea::Close,
        Icon::Close,
        close_style,
        Some(loc.pick("关闭", "Close")),
    );

    div()
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .child(min_btn)
        .child(max_btn)
        .child(close_btn)
}
