//! Platform-native window chrome controls: macOS traffic-light Pin disc + rollover fade,
//! and Windows 11 compact caption strip (`Pin`, `Minimize`, `Maximize/Restore`, `Close`).

use gpui::{
    AccessibleAction, AnyElement, Context, Div, Entity, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Rgba, Role, Stateful, StatefulInteractiveElement, StyleRefinement,
    Styled, Window, WindowControlArea, div, prelude::FluentBuilder, px, rgb,
};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::actions::{ToggleAlwaysOnTop, ToggleFullscreen};
use super::super::kit::{Button, icon_px, tip};
use super::super::views::model_listener;
use super::WIN_TOP_RESIZE_EDGE;
use crate::assets::Icon;
use crate::platform::{self, NativeLightSlot};
use crate::theme::ThemeTokens;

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

/// Width of each Windows compact caption cell (`Pin`, `Minimize`, `Maximize/Restore`, `Close`).
const WIN_CAPTION_BTN_W: f32 = 40.;
/// Glyph size inside Windows 11 compact caption buttons.
const WIN_CAPTION_ICON_SIZE: f32 = 11.;

/// One macOS traffic-light disc fill/rim RGB triplet sampled from AppKit native lights.
#[derive(Clone, Copy)]
struct MacosPinColorSet {
    top: u32,
    bottom: u32,
    rim: u32,
}

/// Complete macOS 27 native traffic-light color table for Iris's companion Pin disc.
///
/// Values are sampled directly from AppKit's shaded and flat `NSWindow` traffic lights
/// across Dark/Light appearances and active/inactive window states so the fourth (blue)
/// pin disc visually matches the three native lights beside it.
struct MacosPinPalette {
    shaded_dark_active: MacosPinColorSet,
    shaded_light_active: MacosPinColorSet,
    shaded_dark_inactive: MacosPinColorSet,
    shaded_light_inactive: MacosPinColorSet,
    flat_dark_active: MacosPinColorSet,
    flat_light_active: MacosPinColorSet,
    flat_dark_inactive: MacosPinColorSet,
    flat_light_inactive: MacosPinColorSet,
    glyph_active: u32,
    glyph_dark_inactive: u32,
    glyph_light_inactive: u32,
}

const MACOS_PIN_PALETTE: MacosPinPalette = MacosPinPalette {
    shaded_dark_active: MacosPinColorSet {
        top: 0x3388FF,
        bottom: 0x5CA0FF,
        rim: 0xB4D2FF,
    },
    shaded_light_active: MacosPinColorSet {
        top: 0x4794FF,
        bottom: 0x7AB2FF,
        rim: 0x1E5FBF,
    },
    shaded_dark_inactive: MacosPinColorSet {
        top: 0x3C3D3F,
        bottom: 0x323334,
        rim: 0xB3B3B3,
    },
    shaded_light_inactive: MacosPinColorSet {
        top: 0xE9EAEF,
        bottom: 0xEFF1F3,
        rim: 0xA7A8AD,
    },
    flat_dark_active: MacosPinColorSet {
        top: 0x3D8FFF,
        bottom: 0x3D8FFF,
        rim: 0x3D8FFF,
    },
    flat_light_active: MacosPinColorSet {
        top: 0x3D8FFF,
        bottom: 0x3D8FFF,
        rim: 0x2C73DB,
    },
    flat_dark_inactive: MacosPinColorSet {
        top: 0x303133,
        bottom: 0x303133,
        rim: 0x303133,
    },
    flat_light_inactive: MacosPinColorSet {
        top: 0xE0E0E1,
        bottom: 0xE0E0E1,
        rim: 0xBFC0C1,
    },
    glyph_active: 0x092F67,
    glyph_dark_inactive: 0x9A9A9C,
    glyph_light_inactive: 0x8A8B8F,
};

/// WinUI 3 / Windows 11 native close caption button glyph and destructive hover/pressed fills.
const WINDOWS_CLOSE_HOVER_FG: u32 = 0xFFFFFF;
const WINDOWS_CLOSE_HOVER_BG: u32 = 0xC42B1C;
const WINDOWS_CLOSE_ACTIVE_BG: u32 = 0xB32719;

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
pub(in crate::ui) struct LightHover {
    extension: bool,
    hovered: bool,
    transition: Option<(std::time::Instant, f32)>,
}

impl LightHover {
    pub(in crate::ui) fn update(&mut self, window: &mut Window, enabled: bool) -> f32 {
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

pub(super) fn macos_light_slot(window: &Window, titlebar_h: f32) -> NativeLightSlot {
    platform::next_traffic_light_slot(window).unwrap_or(NativeLightSlot {
        center_y: titlebar_h / 2.0,
        ..MACOS_FALLBACK_LIGHT_SLOT
    })
}

fn macos_lights_cluster_width(slot: NativeLightSlot) -> f32 {
    slot.center_x + slot.diameter / 2.0 + MACOS_LIGHTS_TRAILING_PAD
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
    let colors = match (flat, dark, colored) {
        (false, true, true) => MACOS_PIN_PALETTE.shaded_dark_active,
        (false, false, true) => MACOS_PIN_PALETTE.shaded_light_active,
        (false, true, false) => MACOS_PIN_PALETTE.shaded_dark_inactive,
        (false, false, false) => MACOS_PIN_PALETTE.shaded_light_inactive,
        (true, true, true) => MACOS_PIN_PALETTE.flat_dark_active,
        (true, false, true) => MACOS_PIN_PALETTE.flat_light_active,
        (true, true, false) => MACOS_PIN_PALETTE.flat_dark_inactive,
        (true, false, false) => MACOS_PIN_PALETTE.flat_light_inactive,
    };
    let glyph = match (dark, colored) {
        (_, true) => MACOS_PIN_PALETTE.glyph_active,
        (true, false) => MACOS_PIN_PALETTE.glyph_dark_inactive,
        (false, false) => MACOS_PIN_PALETTE.glyph_light_inactive,
    };
    PinLightShade {
        fill: (rgb(colors.top), rgb(colors.bottom)),
        rim: rgb(colors.rim),
        rim_angle: (!flat).then_some(if dark { 180. } else { 90. }),
        glyph: rgb(glyph),
    }
}

/// Both window frames mount exactly the same cluster. Keep the trailing spacer and
/// titlebar padding outside the hover rectangle, just like AppKit's three lights.
pub(super) fn macos_window_controls(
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

fn bind_pin(model: &Entity<WindowShell>, m: &WindowShell, button: Button) -> AnyElement {
    let loc = m.ui_locale();
    let blocked = |shell: &WindowShell| {
        if platform::IS_MACOS {
            shell.has_blocking_overlay()
        } else {
            shell.has_active_modal()
        }
    };
    let label = if m.always_on_top_target() {
        loc.pick("取消窗口置顶", "Disable Always on Top")
    } else {
        loc.pick("窗口置顶", "Always on Top")
    };
    button
        .stop_mouse_down(MouseButton::Left)
        .stop_mouse_down(MouseButton::Right)
        .disabled_with_tip(
            blocked(m),
            loc.pick(
                "请先关闭当前菜单或对话框",
                "Close the current menu or dialog first",
            ),
            tip(label, m.key_hint("toggle_always_on_top")),
        )
        .on_click(model_listener(model, move |this, _, w, cx| {
            if !blocked(this) {
                this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
            }
        }))
}

fn render_pin_light(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    slot: NativeLightSlot,
    pin_opacity: f32,
    window: &Window,
    t: ThemeTokens,
) -> AnyElement {
    let d = slot.diameter;
    let pinned = m.always_on_top_target();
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
    // Do not occlude: the parent group still owns the native hover fade.
    let light = Button::surface(("mac-pin-light", usize::from(pinned)), None, None, t)
        .absolute()
        .right_0()
        .top_0()
        .size(px(d))
        .flex()
        .items_center()
        .justify_center()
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
        );
    bind_pin(model, m, light)
}

#[derive(Clone, Copy)]
struct WinCaptionStyle {
    rest_fg: Rgba,
    hover_fg: Rgba,
    hover_bg: Rgba,
    active_bg: Rgba,
    maximized: bool,
    fullscreen: bool,
}

#[derive(Clone, Copy)]
enum WinCaption {
    Minimize,
    Size,
    Close,
}

impl WinCaption {
    fn native_area(self, fullscreen: bool) -> Option<WindowControlArea> {
        (!fullscreen).then_some(match self {
            Self::Minimize => WindowControlArea::Min,
            Self::Size => WindowControlArea::Max,
            Self::Close => WindowControlArea::Close,
        })
    }

    fn glyph(self, fullscreen: bool, maximized: bool) -> Icon {
        match self {
            Self::Minimize => Icon::Minimize,
            Self::Size if fullscreen => Icon::FullscreenExit,
            Self::Size if maximized => Icon::Restore,
            Self::Size => Icon::Maximize,
            Self::Close => Icon::Close,
        }
    }

    fn activate_fullscreen(
        self,
        shell: &mut WindowShell,
        window: &mut Window,
        cx: &mut Context<WindowShell>,
    ) {
        if !window.is_fullscreen() {
            return;
        }
        match self {
            Self::Minimize => {
                shell.chrome.titlebar_hover = false;
                shell.chrome.cursor_visible = true;
                shell.notify_ui(cx);
                window.minimize_window();
            }
            Self::Size => shell.toggle_fullscreen(&ToggleFullscreen, window, cx),
            Self::Close => shell.close_window(window, cx),
        }
    }
}

fn win_caption_btn(
    model: &Entity<WindowShell>,
    button: WinCaption,
    style: WinCaptionStyle,
    loc: UiLocale,
) -> Stateful<Div> {
    let (group, label) = match button {
        WinCaption::Minimize => ("win-min", loc.pick("最小化", "Minimize")),
        WinCaption::Size if style.fullscreen => (
            "win-exit-fullscreen",
            loc.pick("退出全屏", "Exit Fullscreen"),
        ),
        WinCaption::Size if style.maximized => ("win-max", loc.pick("还原", "Restore")),
        WinCaption::Size => ("win-max", loc.pick("最大化", "Maximize")),
        WinCaption::Close => ("win-close", loc.pick("关闭", "Close")),
    };
    let glyph = button.glyph(style.fullscreen, style.maximized);
    let control = div()
        .id((group, glyph as usize))
        .group(group)
        .relative()
        .w(px(WIN_CAPTION_BTN_W))
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .hover(move |s| s.bg(style.hover_bg))
        .active(move |s| s.bg(style.active_bg))
        .child(
            icon_px(glyph, px(WIN_CAPTION_ICON_SIZE), style.rest_fg)
                .group_hover(group, move |s| s.text_color(style.hover_fg)),
        );
    if let Some(area) = button.native_area(style.fullscreen) {
        // Let Win32 handle non-client clicks and Snap Layouts. Keep the top
        // 4px free for HTTOP/HTTOPRIGHT when the window can be resized.
        return control
            .when(area != WindowControlArea::Max, |d| {
                d.tooltip(tip(label, None))
            })
            .child(
                div()
                    .absolute()
                    .when(style.maximized, |d| d.top_0())
                    .when(!style.maximized, |d| d.top(px(WIN_TOP_RESIZE_EDGE)))
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .window_control_area(area),
            );
    }
    // GPUI 0.3 skips WM_NCHITTEST in fullscreen. The entire strip is client
    // space, including the top screen pixel, so dispatch the same shell actions.
    let weak = model.downgrade();
    control
        .role(Role::Button)
        .aria_label(label)
        .tooltip(tip(label, None))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, move |this, _, window, cx| {
            button.activate_fullscreen(this, window, cx);
        }))
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            let _ = weak.update(cx, |this, cx| button.activate_fullscreen(this, window, cx));
        })
}

/// Windows 11 compact 40px caption strip shared by every window presentation.
/// All four share size, hover and inactive-window dimming; pinning only fills the symbol.
pub(super) fn win_controls(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    window: &Window,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let maximized = WindowShell::is_window_maximized(window);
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
        fullscreen: m.is_fullscreen(),
    };
    let close_style = WinCaptionStyle {
        rest_fg,
        hover_fg: rgb(WINDOWS_CLOSE_HOVER_FG),
        hover_bg: rgb(WINDOWS_CLOSE_HOVER_BG),
        active_bg: rgb(WINDOWS_CLOSE_ACTIVE_BG),
        ..neutral
    };

    let pinned = m.always_on_top_target();
    // No WindowControlArea: the unmaximized top 4 px remain a native resize edge.
    let pin_btn = bind_pin(
        model,
        m,
        Button::surface(
            ("win-pin", usize::from(pinned)),
            Some(StyleRefinement::default().bg(neutral.hover_bg)),
            Some(StyleRefinement::default().bg(neutral.active_bg)),
            t,
        )
        .w(px(WIN_CAPTION_BTN_W))
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(
            icon_px(
                if pinned { Icon::PinFill } else { Icon::Pin },
                px(WIN_CAPTION_ICON_SIZE),
                rest_fg,
            )
            .group_hover("ghost", |s| s.text_color(neutral.hover_fg)),
        ),
    );

    div()
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .child(pin_btn)
        .child(win_caption_btn(model, WinCaption::Minimize, neutral, loc))
        .child(win_caption_btn(model, WinCaption::Size, neutral, loc))
        .child(win_caption_btn(model, WinCaption::Close, close_style, loc))
}

#[cfg(test)]
mod tests {
    use super::{
        Icon, LightHover, MACOS_FALLBACK_LIGHT_SLOT, WinCaption, WindowControlArea, light_hit,
    };

    #[test]
    fn fullscreen_caption_uses_client_clicks_and_exits_even_when_previously_maximized() {
        for (button, area, glyph) in [
            (WinCaption::Minimize, WindowControlArea::Min, Icon::Minimize),
            (
                WinCaption::Size,
                WindowControlArea::Max,
                Icon::FullscreenExit,
            ),
            (WinCaption::Close, WindowControlArea::Close, Icon::Close),
        ] {
            assert_eq!(button.native_area(false), Some(area));
            assert_eq!(button.native_area(true), None);
            for maximized in [false, true] {
                assert_eq!(button.glyph(true, maximized), glyph);
            }
        }
        assert_eq!(WinCaption::Size.glyph(false, false), Icon::Maximize);
        assert_eq!(WinCaption::Size.glyph(false, true), Icon::Restore);
    }

    #[test]
    fn pin_rollover_is_contiguous_and_excludes_padding() {
        let hit = |x, y| light_hit(MACOS_FALLBACK_LIGHT_SLOT, x, y);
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
        let mut hover = LightHover::default();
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
