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
//!   compact 40px Win11 caption strip: `[Pin]` + OS trio (`WindowControlArea::{Min, Max, Close}`)
//!   with shared inactive dimming & `#C42B1C` Close hover

use super::kit::icon_px;
use crate::ui::kit::IconSize;
use gpui::{
    AnyElement, App, Context, Div, ElementId, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, Rgba, Stateful, StatefulInteractiveElement, Styled,
    Window, WindowControlArea, canvas, div, prelude::FluentBuilder, px, rgb,
};
use iris_app::UpdaterState;
use iris_core::locale::UiLocale;
use iris_core::settings::{Side, WindowFrame};

use super::WindowShell;
use super::actions::{
    NewWindow, OpenCommandPalette, OpenFile, OpenFolder, OpenSettings, OpenStreamUrl,
    ToggleAlwaysOnTop, TogglePrivacyMode, ToggleWindowFrame,
};
use super::controls::anchor_wrap;
use super::kit::list_row::with_kb_focus_ring;
use super::kit::modal::{menu_divider, menu_panel, menu_row};
use super::kit::{
    compact_icon_button, compact_icon_button_disabled, ellipsis_text, icon, icon_button,
    icon_button_disabled, tip,
};
use super::nav::ListCursor;
use super::popover::presets::render_preset_icon;
use super::state::{PopoverKind, SettingsTab};
use super::strings::{actions::action_title, chrome, presets as p_str};
use super::views::model_listener;
use crate::assets::Icon;
use crate::platform::{self, NativeLightSlot};
use crate::theme::{ThemeFonts, ThemeTokens};

// macOS 27 measured fallback: 12 + 3 × 23 + 7 = 88 window points.
const MACOS_FALLBACK_LIGHT_SLOT: NativeLightSlot = NativeLightSlot {
    center_x: 88.0,
    // Default 36px titlebar center; overridden at runtime.
    center_y: 18.0,
    diameter: 14.0,
    spacing: 23.0,
    flat: false,
};
const MACOS_LIGHTS_TRAILING_PAD: f32 = 12.0;

/// The gap after green belongs to the extended hit area. Moving within the
/// group must not restart the glyph animation or dismiss the native rollover.
fn light_hit(slot: NativeLightSlot, x: f32, y: f32) -> (bool, bool) {
    let right = slot.center_x + slot.diameter / 2.;
    let top = slot.center_y - slot.diameter / 2.;
    let left = right - 3. * slot.spacing - slot.diameter;
    let group = (left..right).contains(&x) && (top..top + slot.diameter).contains(&y);
    (group, group && x >= right - slot.spacing)
}

#[derive(Default)]
pub(super) struct LightHover {
    extension: bool,
    hovered: bool,
    transition: Option<(std::time::Instant, f32)>,
}

impl LightHover {
    pub(super) fn update(&mut self, window: &mut Window, enabled: bool) -> f32 {
        let pos = window.mouse_position();
        let (hovered, extension) = enabled
            .then(|| platform::next_traffic_light_slot(window))
            .flatten()
            .map(|slot| light_hit(slot, pos.x.into(), pos.y.into()))
            .unwrap_or_default();
        if std::mem::replace(&mut self.extension, extension) != extension && (extension || !hovered)
        {
            platform::sync_pin_hover(window, extension);
        }
        let now = std::time::Instant::now();
        let opacity = self.opacity(now);
        if hovered != self.hovered {
            self.hovered = hovered;
            self.transition = Some((now, opacity));
        }
        if self.transition.is_some() {
            window.request_animation_frame();
        }
        opacity
    }

    fn opacity(&mut self, now: std::time::Instant) -> f32 {
        let target = f32::from(self.hovered);
        let Some((start, from)) = self.transition else {
            return target;
        };
        // Match AppKit's brief hover delay and fast exponential fade measured
        // on macOS 27. A rapid reversal starts from the currently visible alpha.
        let ms = now.duration_since(start).as_secs_f32() * 1000.;
        if ms >= 170. || from == target {
            self.transition = None;
            return target;
        }
        let delay = if self.hovered { 27. } else { 42. };
        target + (from - target) * (-(ms - delay).max(0.) / 17.).exp2()
    }
}

fn macos_light_slot(window: &Window, titlebar_h: f32) -> NativeLightSlot {
    platform::next_traffic_light_slot(window).unwrap_or(NativeLightSlot {
        center_y: titlebar_h / 2.0,
        ..MACOS_FALLBACK_LIGHT_SLOT
    })
}

fn macos_lights_cluster_width(slot: NativeLightSlot) -> f32 {
    slot.center_x + slot.diameter / 2.0 + MACOS_LIGHTS_TRAILING_PAD
}
/// Width of each Windows compact caption cell (`Pin`, `Minimize`, `Maximize/Restore`, `Close`).
const WIN_CAPTION_BTN_W: f32 = 40.;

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
    let show_version = breadcrumb.is_none() && normal_width >= 640.;
    let hide_dividers = m.hide_shell_dividers();
    let compact = normal_width < 680.;
    let mac = platform::IS_MACOS;
    let title = div()
        .id("drag")
        .relative()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .overflow_hidden()
        .flex()
        .items_center()
        .gap(px(if mac { 8. } else { 6. }))
        .px(px(if mac { 8. } else { 6. }))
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
        .when(!mac, |d| {
            d.child(
                // Leave the native top resize edge above the Windows drag area.
                div()
                    .absolute()
                    .inset_0()
                    .top(if platform::is_window_maximized(window) {
                        px(0.)
                    } else {
                        px(4.)
                    })
                    .window_control_area(WindowControlArea::Drag),
            )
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

    let sidebar = || render_sidebar_button(model, m, modal_open, t);
    let tools = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(if mac { 4. } else { 2. }))
        .when(mac, |d| d.pr(px(10.)))
        .children(render_update_pill(model, m, modal_open, compact, t))
        .child(render_preset_pill(model, m, modal_open, compact, t))
        .child(render_frameless_button(model, m, modal_open, t))
        .child(render_settings_button(model, m, modal_open, t))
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
            let slot = macos_light_slot(window, f32::from(t.titlebar_h));
            d.child(macos_window_controls(
                model,
                m,
                slot,
                pin_opacity,
                window,
                t,
            ))
        })
        .when(!mac, |d| {
            d.pl(px(4.))
                .child(render_app_menu_button(model, m, modal_open, t))
        })
        .when(dir_side == Side::Left, |d| d.child(sidebar()))
        .child(title)
        .child(tools)
        .when(!mac, |d| {
            d.child(titlebar_divider(hide_dividers, t, 2.))
                .child(win_controls(model, m, window, t))
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppMenuAction {
    NewWindow,
    OpenFile,
    OpenFolder,
    OpenUrl,
    Palette,
    PrivacyMode,
    Shortcuts,
    ResetAppearance,
    Settings,
    Quit,
}

const APP_MENU_LAYOUT: &[Option<AppMenuAction>] = &[
    Some(AppMenuAction::NewWindow),
    None,
    Some(AppMenuAction::OpenFile),
    Some(AppMenuAction::OpenFolder),
    Some(AppMenuAction::OpenUrl),
    None,
    Some(AppMenuAction::Palette),
    Some(AppMenuAction::PrivacyMode),
    Some(AppMenuAction::Shortcuts),
    Some(AppMenuAction::ResetAppearance),
    None,
    Some(AppMenuAction::Settings),
    Some(AppMenuAction::Quit),
];

impl WindowShell {
    pub(in crate::ui) fn toggle_app_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.app_menu_visible() {
            self.overlays.open_app_menu();
            self.text_inputs.active_form_key = None;
            self.focus.focus(window);
        } else {
            self.overlays.close_menus();
            self.reconcile_dock_hover(window, cx);
        }
        self.reconcile_input_focus(window, cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    fn execute_app_menu_action(
        &mut self,
        action: AppMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.close_app_menu();
        self.reconcile_dock_hover(window, cx);
        match action {
            AppMenuAction::NewWindow => {
                self.new_window(&NewWindow, window, cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            AppMenuAction::OpenFile => {
                self.open_file(&OpenFile, window, cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            AppMenuAction::OpenFolder => {
                self.open_folder(&OpenFolder, window, cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            AppMenuAction::OpenUrl => {
                self.open_stream_url_action(&OpenStreamUrl, window, cx);
                self.notify_ui(cx);
            }
            AppMenuAction::Palette => {
                self.open_command_palette(&OpenCommandPalette, window, cx);
            }
            AppMenuAction::PrivacyMode => {
                self.toggle_privacy_mode(&TogglePrivacyMode, window, cx);
            }
            AppMenuAction::Shortcuts => {
                self.open_settings_tab(Some(SettingsTab::Shortcuts), Some(window), cx);
                self.focus.focus(window);
                self.reconcile_input_focus(window, cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            AppMenuAction::ResetAppearance => {
                self.reset_appearance(window, cx);
            }
            AppMenuAction::Settings => {
                self.open_settings(&OpenSettings, window, cx);
            }
            AppMenuAction::Quit => {
                cx.quit();
            }
        }
    }

    pub(in crate::ui) fn handle_app_menu_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.app_menu_visible() {
            return false;
        }
        let len = APP_MENU_LAYOUT.len();
        let current_idx = self.overlays.app_menu.and_then(|menu| menu.index);
        match key {
            "escape" => {
                self.overlays.close_app_menu();
                self.reconcile_dock_hover(window, cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
                true
            }
            "up" | "down" => {
                let delta = if key == "down" { 1 } else { -1 };
                if let Some(idx) = ListCursor::skip_non_selectable(current_idx, delta, len, |i| {
                    APP_MENU_LAYOUT[i].is_some()
                }) {
                    if let Some(menu) = self.overlays.app_menu.as_mut() {
                        menu.index = Some(idx);
                    }
                    self.overlays.menu_scroll.scroll_to_item(idx);
                    self.notify_ui(cx);
                    return true;
                }
                false
            }
            "home" | "end" => {
                if let Some(idx) =
                    ListCursor::edge_selectable(key == "end", len, |i| APP_MENU_LAYOUT[i].is_some())
                {
                    if let Some(menu) = self.overlays.app_menu.as_mut() {
                        menu.index = Some(idx);
                    }
                    self.overlays.menu_scroll.scroll_to_item(idx);
                    self.notify_ui(cx);
                    return true;
                }
                false
            }
            "enter" | "space" => {
                let Some(idx) = current_idx else {
                    return key == "space";
                };
                if let Some(Some(action)) = APP_MENU_LAYOUT.get(idx).copied() {
                    self.execute_app_menu_action(action, window, cx);
                    return true;
                }
                false
            }
            _ => false,
        }
    }
}

pub(super) fn render_app_menu(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let vp = window.viewport_size();
    let vw = f32::from(vp.width);
    let menu_w = (264. * t.ui_scale).min((vw - 12.).max(180.));
    let top = f32::from(t.titlebar_h) + 2.;
    let max_h = (f32::from(vp.height) - top - 8.).clamp(96., 420.);
    let focused_idx = m.overlays.app_menu.and_then(|menu| menu.index);

    let rows: Vec<AnyElement> = APP_MENU_LAYOUT
        .iter()
        .copied()
        .enumerate()
        .map(|(idx, entry)| {
            let Some(action) = entry else {
                return menu_divider(t).into_any_element();
            };
            let (id, glyph, label, shortcut, active_accent) = match action {
                AppMenuAction::NewWindow => (
                    "app-menu-new-window",
                    Icon::Plus,
                    action_title(loc, "new_window"),
                    m.key_hint("new_window"),
                    false,
                ),
                AppMenuAction::OpenFile => (
                    "app-menu-open-file",
                    Icon::FolderOpen,
                    action_title(loc, "open_file"),
                    m.key_hint("open_file"),
                    false,
                ),
                AppMenuAction::OpenFolder => (
                    "app-menu-open-folder",
                    Icon::Folder,
                    action_title(loc, "open_folder"),
                    m.key_hint("open_folder"),
                    false,
                ),
                AppMenuAction::OpenUrl => (
                    "app-menu-open-url",
                    Icon::Globe,
                    chrome::open_stream_label(loc),
                    m.key_hint("open_url"),
                    false,
                ),
                AppMenuAction::Palette => (
                    "app-menu-palette",
                    Icon::Command,
                    action_title(loc, "open_palette"),
                    m.key_hint("open_palette"),
                    false,
                ),
                AppMenuAction::PrivacyMode => {
                    let on = m.settings().privacy_mode;
                    (
                        "app-menu-privacy-mode",
                        if on { Icon::Check } else { Icon::Info },
                        if on {
                            loc.pick("隐私模式（已开启）", "Privacy Mode (On)")
                        } else {
                            loc.pick("隐私模式", "Privacy Mode")
                        },
                        m.key_hint("toggle_privacy_mode"),
                        on,
                    )
                }
                AppMenuAction::Shortcuts => (
                    "app-menu-shortcuts",
                    Icon::Sliders,
                    loc.pick("快捷键设置…", "Keyboard Shortcuts…"),
                    None,
                    false,
                ),
                AppMenuAction::ResetAppearance => (
                    "app-menu-reset-appearance",
                    Icon::Refresh,
                    chrome::reset_appearance_label(loc),
                    m.key_hint("reset_appearance"),
                    false,
                ),
                AppMenuAction::Settings => (
                    "app-menu-settings",
                    Icon::Settings,
                    action_title(loc, "open_settings"),
                    m.key_hint("open_settings"),
                    false,
                ),
                AppMenuAction::Quit => (
                    "app-menu-quit",
                    Icon::Close,
                    action_title(loc, "quit"),
                    m.key_hint("quit"),
                    false,
                ),
            };
            with_kb_focus_ring(
                menu_row(id, Some(glyph), label, shortcut, active_accent, t, cx),
                focused_idx == Some(idx),
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.execute_app_menu_action(action, w, cx);
            }))
            .into_any_element()
        })
        .collect();

    div()
        .id("app-menu-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, _, window, cx| {
                this.overlays.close_app_menu();
                this.reconcile_dock_hover(window, cx);
                cx.stop_propagation();
                this.wake_cursor(cx);
                this.notify_ui(cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            model_listener(model, |this, _, window, cx| {
                this.overlays.close_app_menu();
                this.reconcile_dock_hover(window, cx);
                cx.stop_propagation();
                this.wake_cursor(cx);
                this.notify_ui(cx);
            }),
        )
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(
            menu_panel("app-menu", menu_w, max_h, &m.overlays.menu_scroll, t)
                .left(px(6.))
                .top(px(top))
                .children(rows),
        )
}

fn titlebar_divider(hide_dividers: bool, t: ThemeTokens, margin_x: f32) -> Div {
    div()
        .flex_none()
        .w(px(1.))
        .h(px(if platform::IS_MACOS { 14. } else { 12. }))
        .mx(px(margin_x))
        .when(!hide_dividers, |d| d.bg(t.line))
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

fn title_button(
    id: impl Into<ElementId>,
    glyph: Icon,
    active: bool,
    disabled: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    match (platform::IS_MACOS, disabled) {
        (true, true) => icon_button_disabled(id, glyph, active, t),
        (true, false) => icon_button(id, glyph, active, t),
        (false, true) => compact_icon_button_disabled(id, glyph, active, false, t),
        (false, false) => compact_icon_button(id, glyph, active, false, t),
    }
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

fn render_app_menu_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    disabled: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let open = m.app_menu_visible();
    let btn = title_button(
        ("tb-app-menu", usize::from(open)),
        Icon::Menu,
        open,
        disabled,
        t,
    )
    .when(!disabled, |d| {
        d.tooltip(tip(m.ui_locale().pick("应用菜单", "App Menu"), None))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_app_menu(w, cx)
            }))
    });
    anchor_wrap(m.chrome.probes.anchor_titlebar_app_menu.clone(), btn)
}

fn render_sidebar_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    disabled: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let open = m.sidebar_is_visible();
    let left = m.settings().directory_side == Side::Left;
    let glyph = if left {
        Icon::PanelLeft
    } else {
        Icon::PanelRight
    };
    let id = ("tb-dir", usize::from(open) * 2 + usize::from(!left));
    let btn = title_button(id, glyph, open, disabled, t).when(!disabled, |d| {
        d.tooltip(tip(
            if open {
                loc.pick("收起侧栏", "Hide Sidebar")
            } else {
                loc.pick("展开侧栏", "Show Sidebar")
            },
            m.key_hint("toggle_directory"),
        ))
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_directory_with_kb(false, w, cx)
        }))
    });
    anchor_wrap(m.chrome.probes.anchor_sidebar_toggle.clone(), btn)
}

fn render_settings_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    disabled: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let open = m.overlays.settings_open;
    let btn = title_button(
        ("tb-settings", usize::from(open)),
        Icon::Settings,
        open,
        disabled,
        t,
    )
    .when(!disabled, |d| {
        d.tooltip(m.act_tip(m.ui_locale().pick("设置", "Settings"), "open_settings"))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.open_settings(&OpenSettings, w, cx)
            }))
    });
    anchor_wrap(m.chrome.probes.anchor_settings.clone(), btn)
}

fn render_frameless_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    disabled: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let active = m.settings().window_frame == WindowFrame::Frameless;
    let label = chrome::frame_toggle_label(loc, active);
    let btn = title_button(
        ("win-frameless", usize::from(active)),
        Icon::Frameless,
        active,
        disabled,
        t,
    )
    .when(!disabled, |d| {
        d.tooltip(m.act_tip(label, "toggle_window_frame"))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_window_frame_action(&ToggleWindowFrame, w, cx);
            }))
    });
    anchor_wrap(m.chrome.probes.anchor_frame_toggle.clone(), btn)
}

/// Disc colors measured from both native traffic light styles on macOS 27.
struct PinLightShade {
    fill: (Rgba, Rgba),
    rim: Rgba,
    /// Shaded rims only catch light at two opposite ends: bright top and bottom
    /// in dark mode, dark left and right in light mode. Flat rims are even.
    rim_angle: Option<f32>,
    glyph: Rgba,
}

fn pin_light_shade(flat: bool, dark: bool, colored: bool) -> PinLightShade {
    let (top, bottom, rim) = match (flat, dark, colored) {
        (false, true, true) => (0x3388FF, 0x5CA0FF, 0xB4D2FF),
        (false, false, true) => (0x4794FF, 0x7AB2FF, 0x1E5FBF),
        (false, true, false) => (0x3C3D3F, 0x323334, 0xB3B3B3),
        (false, false, false) => (0xE9EAEF, 0xEFF1F3, 0xA7A8AD),
        (true, true, true) => (0x3D8FFF, 0x3D8FFF, 0x3D8FFF),
        (true, false, true) => (0x3D8FFF, 0x3D8FFF, 0x2C73DB),
        (true, true, false) => (0x303133, 0x303133, 0x303133),
        (true, false, false) => (0xE0E0E1, 0xE0E0E1, 0xBFC0C1),
    };
    let glyph = match (dark, colored) {
        (_, true) => 0x092F67,
        (true, false) => 0x9A9A9C,
        (false, false) => 0x8A8B8F,
    };
    PinLightShade {
        fill: (rgb(top), rgb(bottom)),
        rim: rgb(rim),
        rim_angle: (!flat).then_some(if dark { 180. } else { 90. }),
        glyph: rgb(glyph),
    }
}

/// Both window frames mount exactly the same cluster. Keep the trailing spacer and
/// titlebar padding outside the hover rectangle, just like AppKit's three lights.
fn macos_window_controls(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    slot: NativeLightSlot,
    pin_opacity: f32,
    window: &Window,
    t: ThemeTokens,
) -> Stateful<Div> {
    let d = slot.diameter;
    let span = 3. * slot.spacing;
    let group = div()
        .id("mac-traffic-lights")
        .absolute()
        .left(px(slot.center_x - span - d / 2.))
        .top(px(slot.center_y - d / 2.))
        .w(px(span + d))
        .h(px(d))
        // Repaint on enter and leave so `LightHover` can start its fade.
        .hover(|s| s);
    // Also invalidate on transitions between green and the extended area,
    // where the group itself stays hovered.
    let extension = div()
        .id("mac-pin-slot")
        .absolute()
        .right_0()
        .h_full()
        .w(px(slot.spacing))
        .hover(|s| s);
    let mut controls = div()
        .id("mac-window-controls")
        .relative()
        .flex_none()
        .h(t.titlebar_h)
        .w(px(macos_lights_cluster_width(slot)));
    // The slot is measured from the window top. Centering inside the bar's
    // bottom border would lift the pin half a point above the native lights.
    controls.style().align_self = Some(gpui::AlignSelf::FlexStart);
    controls.child(group.child(extension.child(render_pin_light(
        model,
        m,
        slot,
        pin_opacity,
        window,
        t,
    ))))
}

fn render_pin_light(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    slot: NativeLightSlot,
    pin_opacity: f32,
    window: &Window,
    t: ThemeTokens,
) -> Stateful<Div> {
    let d = slot.diameter;
    let pinned = m.settings().always_on_top;
    // Native lights regain their color while the group is hovered.
    let shade = pin_light_shade(
        slot.flat,
        t.is_dark(),
        window.is_window_active() || pin_opacity > 0.,
    );
    let clear = Rgba { a: 0., ..shade.rim };
    let fill = gpui::linear_gradient(
        180.,
        gpui::linear_color_stop(shade.fill.0, if t.is_dark() { 0.35 } else { 0. }),
        gpui::linear_color_stop(shade.fill.1, 1.),
    );
    let disc = |inset: f32, bg: gpui::Background| {
        div()
            .absolute()
            .top(px(inset))
            .left(px(inset))
            .size(px(d - 2. * inset))
            .rounded_full()
            .bg(bg)
    };
    let rim = |angle: f32, from: Rgba, to: Rgba, start: f32| {
        gpui::linear_gradient(
            angle,
            gpui::linear_color_stop(from, start),
            gpui::linear_color_stop(to, start + 0.5),
        )
    };
    let loc = m.ui_locale();
    div()
        .id(("mac-pin-light", usize::from(pinned)))
        .absolute()
        .right_0()
        .top_0()
        .size(px(d))
        .flex()
        .items_center()
        .justify_center()
        // Do not occlude: blocking hit tests here prevents the parent group's hover state.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .when(!m.has_blocking_overlay(), |d| {
            d.tooltip(tip(
                if pinned {
                    loc.pick("取消窗口置顶", "Disable Always on Top")
                } else {
                    loc.pick("窗口置顶", "Always on Top")
                },
                m.key_hint("toggle_always_on_top"),
            ))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
            }))
        })
        .map(|el| match shade.rim_angle {
            Some(angle) => el
                .child(disc(0., fill))
                .child(disc(0., rim(angle, shade.rim, clear, 0.)))
                .child(disc(0., rim(angle, clear, shade.rim, 0.5))),
            None => el.child(disc(0., shade.rim.into())),
        })
        .child(disc(0.5, fill))
        // Like the native close button's unsaved dot: the disc never changes,
        // and a pinned window just keeps its symbol visible.
        .child(
            icon_px(Icon::PinFill, px((d * 0.7).round()), shade.glyph).opacity(if pinned {
                1.
            } else {
                pin_opacity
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
                    ellipsis_text(folder)
                        .flex_shrink()
                        .max_w(px(folder_cap))
                        .text_color(if remote_badge { t.accent } else { t.text_dim }),
                )
                .child(div().flex_none().text_color(t.text_faint).child("/"))
            })
            .child(ellipsis_text(file).flex_1().text_color(t.text))
            .into_any_element(),
    )
}

fn render_preset_pill(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    compact: bool,
    t: ThemeTokens,
) -> AnyElement {
    let loc = m.ui_locale();
    let active_id = m.settings().active_preset.as_str();
    let active_preset = m.app.find_preset(active_id);
    let label = active_preset
        .as_ref()
        .map(|p| p_str::preset_display_name(loc, p))
        .unwrap_or_else(|| p_str::default_preset_name(loc).to_owned());
    let modified = m.app.is_preset_modified();
    let open = m.overlays.popover == Some(PopoverKind::Presets);
    let non_default = active_id != "default";
    let icon_el = active_preset.as_ref().map_or_else(
        || {
            icon(
                Icon::Layers,
                IconSize::Sm,
                if open || non_default {
                    t.accent
                } else {
                    t.text_dim
                },
                t,
            )
            .into_any_element()
        },
        |p| {
            render_preset_icon(
                &p.origin,
                IconSize::Sm,
                if open || non_default {
                    t.accent
                } else {
                    t.text_dim
                },
                t,
            )
        },
    );
    let tooltip_text = p_str::pill_tooltip(loc, &label, modified);
    let cycle_hint = m.key_hint("cycle_preset");
    let slot = m.chrome.probes.anchor_presets.clone();
    let interactive = !modal_open;

    let scale = t.ui_scale.max(1.0);
    let pill =
        div()
            .id(("win-preset-pill", usize::from(open)))
            .flex_shrink()
            .min_w(px(0.))
            .max_w(px(if compact {
                (52. * scale).round()
            } else {
                (148. * scale).round()
            }))
            .h(px(
                (f32::from(t.control_h_sm) - 2.).max(if platform::IS_MACOS { 22. } else { 20. })
            ))
            .px(px(if compact { 6. } else { 7. }))
            .flex()
            .items_center()
            .gap(px(5.))
            .rounded(t.radius_md)
            .border_1()
            .border_color(if open {
                t.accent
            } else if non_default || modified {
                t.line_strong
            } else {
                t.line
            })
            .bg(if open { t.selected } else { t.panel })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .when(modal_open, |d| d.opacity(0.45).cursor_default())
            .when(interactive, |d| {
                d.cursor_pointer()
                    .tooltip(tip(tooltip_text, cycle_hint))
                    .hover(move |s| s.bg(t.hover).border_color(t.accent))
                    .active(move |s| s.bg(t.selected))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_popover(PopoverKind::Presets, w, cx);
                    }))
            })
            .child(icon_el)
            .when(!compact, |d| {
                d.child(ellipsis_text(label).text_size(t.text_sm).text_color(
                    if open || non_default {
                        t.text
                    } else {
                        t.text_muted
                    },
                ))
            })
            .when(modified, |d| {
                d.child(div().size(px(5.)).flex_none().rounded_full().bg(t.accent))
            })
            .child(
                div()
                    .flex_none()
                    .text_size(t.text_xs)
                    .text_color(if open { t.accent } else { t.text_faint })
                    .child("▾"),
            );

    div()
        .relative()
        .flex_shrink()
        .min_w(px(0.))
        .child(pill)
        .child(
            canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        )
        .into_any_element()
}

fn render_update_pill(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    compact: bool,
    t: ThemeTokens,
) -> Option<AnyElement> {
    let state = m.app.updater_state();
    let loc = m.ui_locale();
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
            is_delta,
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
                if *is_delta {
                    loc.pick(
                        "正在后台下载并校验增量更新包，点击查看进度",
                        "Downloading and verifying incremental update — click for details",
                    )
                } else {
                    loc.pick(
                        "正在后台下载并校验更新包，点击查看进度",
                        "Downloading and verifying update — click for details",
                    )
                },
                false,
                PillAction::OpenSettings,
            )
        }
        _ => return None,
    };

    Some(
        div()
            .id(id)
            .flex_shrink()
            .min_w(px(0.))
            .max_w(px(if compact { 40. } else { 168. }))
            .h(px(
                (f32::from(t.control_h_sm) - 2.).max(if platform::IS_MACOS { 22. } else { 20. })
            ))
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
                        this.overlays.close_app_menu();
                        match action {
                            PillAction::Restart => this.apply_ready_update_and_restart(cx),
                            PillAction::Download => this.trigger_update_download(cx),
                            PillAction::OpenSettings => this.open_update_settings(cx),
                        }
                    }))
            })
            .child(icon(glyph, IconSize::Sm, t.accent, t))
            .when(!compact, |d| {
                d.child(
                    ellipsis_text(label)
                        .text_size(t.text_sm)
                        .text_color(if highlight { t.text } else { t.text_muted }),
                )
            })
            .into_any_element(),
    )
}

#[derive(Clone, Copy)]
struct WinCaptionStyle {
    rest_fg: Rgba,
    hover_fg: Rgba,
    hover_bg: Rgba,
    active_bg: Rgba,
    maximized: bool,
    dimmed: bool,
    interactive: bool,
}

fn win_caption_btn(
    id: impl Into<ElementId>,
    group: &'static str,
    area: Option<WindowControlArea>,
    glyph: Icon,
    style: WinCaptionStyle,
    tooltip_label: Option<&'static str>,
) -> Stateful<Div> {
    // With an `area`, do NOT call `stop_propagation()` or attach `on_click`: GPUI's Win32 NC
    // handlers dispatch SW_MINIMIZE, SW_MAXIMIZE/SW_NORMAL, Win11 Snap Layouts, and WM_CLOSE natively.
    // Inset the `WindowControlArea` top by 4px when unmaximized so Win32 `HTTOP`/`HTTOPRIGHT`
    // top-edge resize works over the caption strip while keeping maximized `(max_x, 0)` flush.
    div()
        .id(id)
        .group(group)
        .relative()
        .w(px(WIN_CAPTION_BTN_W))
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .when(style.dimmed, |d| d.opacity(0.45))
        .when(!style.interactive, |d| d.cursor_default())
        .when(style.interactive, |d| {
            d.hover(move |s| s.bg(style.hover_bg))
                .active(move |s| s.bg(style.active_bg))
                .when_some(tooltip_label, |d, label| d.tooltip(tip(label, None)))
                .when_some(area, |d, area| {
                    d.child(
                        div()
                            .absolute()
                            .top(if style.maximized { px(0.) } else { px(4.) })
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .window_control_area(area),
                    )
                })
        })
        .child(
            icon_px(glyph, px(11.), style.rest_fg).when(style.interactive, |ic| {
                ic.group_hover(group, move |s| s.text_color(style.hover_fg))
            }),
        )
}

/// Windows 11 compact 40px caption strip shared by both window frames: `Pin`, then the OS
/// trio (`Minimize`, `Maximize/Restore`, `Close`) bound to GPUI `WindowControlArea`.
/// All four share size, hover and inactive-window dimming; pinning only fills the symbol.
fn win_controls(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    window: &Window,
    t: ThemeTokens,
) -> impl IntoElement {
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
        maximized,
        dimmed: false,
        interactive: true,
    };
    let close_style = WinCaptionStyle {
        rest_fg,
        hover_fg: rgb(0xFFFFFF),
        hover_bg: rgb(0xC42B1C),
        active_bg: rgb(0xB32719),
        maximized,
        dimmed: false,
        interactive: true,
    };

    let pinned = m.settings().always_on_top;
    let modal_open = m.has_active_modal();
    let pin_style = WinCaptionStyle {
        dimmed: modal_open,
        interactive: !modal_open,
        ..neutral
    };
    // No `WindowControlArea`: `WM_NCHITTEST` then still yields `HTTOP` on the unmaximized
    // top 4px resize edge, and GPUI handles clicks below it.
    let pin_btn = win_caption_btn(
        ("win-pin", usize::from(pinned)),
        "win-pin",
        None,
        if pinned { Icon::PinFill } else { Icon::Pin },
        pin_style,
        None,
    )
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
    .when(pin_style.interactive, |d| {
        d.tooltip(tip(
            if pinned {
                loc.pick("取消窗口置顶", "Disable Always on Top")
            } else {
                loc.pick("窗口置顶", "Always on Top")
            },
            m.key_hint("toggle_always_on_top"),
        ))
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
        }))
    });

    let min_btn = win_caption_btn(
        "win-min",
        "win-min",
        Some(WindowControlArea::Min),
        Icon::Minimize,
        neutral,
        Some(loc.pick("最小化", "Minimize")),
    );

    let max_btn = win_caption_btn(
        ("win-max", usize::from(maximized)),
        "win-max",
        Some(WindowControlArea::Max),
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
        Some(WindowControlArea::Close),
        Icon::Close,
        close_style,
        Some(loc.pick("关闭", "Close")),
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

#[cfg(test)]
mod tests {
    #[test]
    fn pin_rollover_is_contiguous_and_excludes_padding() {
        let hit = |x, y| super::light_hit(super::MACOS_FALLBACK_LIGHT_SLOT, x, y);
        assert_eq!(hit(11., 18.), (false, false));
        assert_eq!(hit(12., 18.), (true, false));
        assert_eq!(hit(71., 18.), (true, false));
        assert_eq!(hit(72., 18.), (true, true));
        assert_eq!(hit(88., 11.), (true, true));
        assert_eq!(hit(95., 18.), (false, false));
        assert_eq!(hit(88., 25.), (false, false));
    }

    #[test]
    fn pin_fade_starts_hidden_and_reverses_without_flashing() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut hover = super::LightHover::default();
        assert_eq!(hover.opacity(start), 0.);
        hover.hovered = true;
        hover.transition = Some((start, 0.));
        let mid = start + Duration::from_millis(75);
        let opacity = hover.opacity(mid);
        assert!(opacity > 0. && opacity < 1.);
        hover.hovered = false;
        hover.transition = Some((mid, opacity));
        assert_eq!(hover.opacity(mid), opacity);
        assert_eq!(hover.opacity(mid + Duration::from_millis(200)), 0.);
        assert!(hover.transition.is_none());
    }
}
