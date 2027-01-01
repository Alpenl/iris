//! The row above the picture: window lights and pin, file name, the menu and
//! the switch of the column. It has no ground of its own.
use super::{
    Desktop, kit,
    window_drag::{grip_window, pull_window},
};
use crate::platform::{
    self,
    window_placement::{self as native, WindowLight},
};
use crate::startup;
use gpui::{
    AccessibleAction, AnyElement, App, Context, Div, FocusHandle, MouseButton, MouseMoveEvent,
    Rgba, Role, SharedString, Stateful, Window, WindowControlArea, div, linear_color_stop,
    linear_gradient, prelude::*, px, rgb,
};
use iris_app::shortcuts::Command as ShortcutCommand;
use kit::{Glyph, ThemeTokens, icons};
use std::time::Instant;

/// AppKit's own spacing between the last light and the first control.
const LIGHTS_GAP: f32 = 12.;
/// The end of a bar without window lights: other systems, and macOS in
/// fullscreen.
const EDGE: f32 = 8.;
/// Windows 11 compact caption cells.
const CAPTION_WIDTH: f32 = 40.;
const CAPTION_ICON: f32 = 11.;
/// Height of the row above the picture at the standard size.
pub(in crate::ui) const TOP_ROW: f32 = 48.;
/// The top edge of a restored window stays available for resizing.
const RESIZE_EDGE: f32 = 4.;
const LIGHT_GROUP: &str = "pin-light";
const CAPTION_GROUP: &str = "caption";

/// One rollover shared by the native lights and the pin.
#[derive(Default)]
struct LightHover {
    /// The pointer is over the pin's end of the row.
    pin: bool,
    hovered: bool,
    transition: Option<(Instant, f32)>,
}

impl LightHover {
    /// Whether the point is over the row, and over the pin's end of it. The
    /// gap after the last native light belongs to the pin, so crossing it
    /// never drops the rollover.
    fn hit(light: WindowLight, x: f32, y: f32) -> (bool, bool) {
        let right = light.center[0] + light.diameter / 2.;
        let top = light.center[1] - light.diameter / 2.;
        let left = right - 3. * light.spacing - light.diameter;
        let row = (left..right).contains(&x) && (top..top + light.diameter).contains(&y);
        (row, row && x >= right - light.spacing)
    }

    /// Returns how visible the symbols are.
    fn update(&mut self, light: Option<WindowLight>, window: &mut Window) -> f32 {
        let at = window.mouse_position();
        let (hovered, pin) = light
            .map(|light| Self::hit(light, at.x.into(), at.y.into()))
            .unwrap_or_default();
        // Moving on to a native light hands the rollover back to AppKit.
        if std::mem::replace(&mut self.pin, pin) != pin && (pin || !hovered) {
            native::hover_lights(window, pin);
        }
        let now = Instant::now();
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

    /// AppKit's short delay and quick fade, measured on macOS 27.
    fn opacity(&mut self, now: Instant) -> f32 {
        let target = f32::from(self.hovered);
        let Some((start, from)) = self.transition else {
            return target;
        };
        let ms = now.duration_since(start).as_secs_f32() * 1000.;
        if ms >= 170. || from == target {
            self.transition = None;
            return target;
        }
        let delay = if self.hovered { 27. } else { 42. };
        target + (from - target) * (-(ms - delay).max(0.) / 17.).exp2()
    }
}

/// Fill from top to bottom, then the rim, sampled from the native lights.
fn light_colors(flat: bool, dark: bool, active: bool) -> [Rgba; 3] {
    match (flat, dark, active) {
        (false, true, true) => [0x3388ff, 0x5ca0ff, 0xb4d2ff],
        (false, false, true) => [0x4794ff, 0x7ab2ff, 0x1e5fbf],
        (false, true, false) => [0x3c3d3f, 0x323334, 0xb3b3b3],
        (false, false, false) => [0xe9eaef, 0xeff1f3, 0xa7a8ad],
        (true, true, true) => [0x3d8fff, 0x3d8fff, 0x3d8fff],
        (true, false, true) => [0x3d8fff, 0x3d8fff, 0x2c73db],
        (true, true, false) => [0x303133, 0x303133, 0x303133],
        (true, false, false) => [0xe0e0e1, 0xe0e0e1, 0xbfc0c1],
    }
    .map(rgb)
}

pub(in crate::ui) fn top_row_height(t: ThemeTokens) -> f32 {
    (TOP_ROW * t.ui_scale.max(1.)).round()
}

/// Lets an empty stretch of a title bar move the window after a pointer drag threshold.
pub(in crate::ui) fn drag_region(area: Stateful<Div>, window: &Window) -> Stateful<Div> {
    if platform::DRAWS_CAPTION {
        // Win32 owns the move, the double click and the system menu.
        return area.relative().when(!window.is_fullscreen(), |v| {
            v.child(caption_area(WindowControlArea::Drag, window))
        });
    }
    area.on_mouse_down(MouseButton::Left, |event, window, _| {
        if event.click_count >= 2 {
            window.titlebar_double_click();
        }
        grip_window(event, window);
    })
    .on_mouse_up(MouseButton::Left, |_, _, _| {
        crate::ui::window_drag::keep_press();
    })
    .on_mouse_move(|event: &MouseMoveEvent, window, cx| pull_window(event, window, cx))
}

fn caption_area(area: WindowControlArea, window: &Window) -> Div {
    let top = if window.is_maximized() {
        0.
    } else {
        RESIZE_EDGE
    };
    div()
        .absolute()
        .top(px(top))
        .left_0()
        .right_0()
        .bottom_0()
        .window_control_area(area)
}

#[derive(Clone, Copy)]
enum Caption {
    Minimize,
    Size,
    Close,
}

impl Desktop {
    fn fullscreen_display_buttons(
        &self,
        a: kit::Appearance,
        t: ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        if !native::CAN_PRESENT || cx.displays().len() < 2 {
            return Vec::new();
        }
        let disabled = self.modal_open();
        let h = px((f32::from(t.control_h_sm) - 2.).max(20.));
        (0..2usize)
            .map(|display_index| {
                let num = display_index + 1;
                let id = if display_index == 0 {
                    "tb-fullscreen-display-1"
                } else {
                    "tb-fullscreen-display-2"
                };
                let label = if a.english() {
                    format!("Fullscreen on display {num}")
                } else {
                    format!("在显示器 {num} 全屏")
                };
                let focus = window
                    .use_keyed_state::<FocusHandle>(id, cx, |_, cx| cx.focus_handle())
                    .read(cx)
                    .clone();
                kit::command_button(id, label.clone(), &focus, cx, move |view, window, cx| {
                    if !view.modal_open() {
                        view.fullscreen_on_display(display_index, window, cx);
                    }
                })
                .h(h)
                .px(px(5.))
                .flex()
                .items_center()
                .gap(px(3.))
                .rounded(t.r_sm)
                .border_1()
                .border_color(t.line)
                .bg(t.surface)
                .text_size(t.text_xs)
                .text_color(t.text_muted)
                .when(!disabled, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(t.hover).border_color(t.accent).text_color(t.text))
                })
                .when(disabled, |el| el.opacity(0.45))
                .tooltip(kit::tooltip_view(t, label, None))
                .child(icons::render(
                    Glyph::Fullscreen,
                    kit::IconSize::Sm,
                    t.text_dim,
                    t,
                ))
                .child(num.to_string())
            })
            .collect()
    }

    /// The mode of this window, when it is not the ordinary one.
    fn launch_mode(&self, a: kit::Appearance, narrow: bool) -> Option<Stateful<Div>> {
        let t = a.tokens();
        let is_safe = self.reference.is_none() && self.mode == startup::Mode::Safe;
        let label = self
            .mode
            .indicator()
            .or_else(|| self.reference.map(|role| role.indicator(a)))?;
        let (full, short) = if self.reference.is_some() {
            (label, label)
        } else if is_safe {
            (
                a.label("安全模式 · 插件已停用", "Safe mode · Plugins are off"),
                a.label("安全模式", "Safe mode"),
            )
        } else {
            (
                a.label(label, "Private window (experimental)"),
                a.label("隐私窗口", "Private"),
            )
        };
        Some(
            div()
                .id("launch-mode")
                .accessibility_id("launch-mode")
                .role(Role::Status)
                .aria_label(full)
                .flex_none()
                .px(px(4.))
                .text_size(t.text_sm)
                .text_color(if is_safe { t.danger } else { t.accent })
                .whitespace_nowrap()
                .child(if narrow { short } else { full }),
        )
    }

    /// The row lies at the top of the picture, `a` being the look of the
    /// stage. The column names the file while it is open.
    pub(super) fn top_row(
        &self,
        a: kit::Appearance,
        shown: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = a.tokens();
        let height = top_row_height(t);
        let seat = self.tools.seat(window);
        let home = self.at_home();
        let narrow = kit::compact(self.tools.room(window)[0], a);
        let named = seat.is_none() && !self.title.is_empty();
        let drag_area = div()
            .id("titlebar-drag")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .px(px(4.))
            .text_size(t.text_md)
            .text_color(t.text)
            .overflow_hidden()
            .map(|v| drag_region(v, window))
            .child(
                div()
                    .id("titlebar-name")
                    .when_some(self.title_status(a), |v, label| {
                        v.role(Role::Status)
                            .accessibility_id("input-status")
                            .aria_label(label)
                    })
                    .flex_1()
                    .min_w_0()
                    .when(named, |v| v.child(kit::ellipsis_text(self.shown_title()))),
            );
        native::align_lights(window, height);
        native::show_lights(window, shown);
        let light = native::next_light(window);
        let inset = match light {
            Some(light) => light.center[0] + light.diameter / 2. + LIGHTS_GAP,
            None => EDGE,
        };
        let displays = self.fullscreen_display_buttons(a, t, window, cx);
        let hover = window.use_keyed_state("light-hover", cx, |_, _| LightHover::default());
        let lit = light.filter(|_| shown && !window.is_fullscreen());
        let symbols = hover.update(cx, |hover, _| hover.update(lit, window));
        let captions = platform::DRAWS_CAPTION
            && seat.is_none_or(|seat| seat.form == super::side::Form::Below);
        div()
            .id("titlebar")
            .relative()
            .flex_none()
            .h(px(height))
            .w_full()
            .flex()
            .items_center()
            .gap(px(6.))
            .pl(px(inset))
            .when(!captions, |v| v.pr(px(EDGE)))
            // macOS reaches commands from the keyboard, so its corner holds
            // only the window lights.
            .when(!platform::IS_MACOS, |v| v.child(self.menu_button(a, cx)))
            .child(drag_area)
            .children(self.launch_mode(a, narrow))
            .children(displays)
            // Without a file the column holds the menu and always stays.
            .when(!home, |v| {
                v.child(self.more_button(a, window, cx))
                    .child(self.tools_button(a, window, cx))
            })
            .when_some(light, |v, light| {
                v.child(self.pin_light(light, symbols, a, t, window, cx))
            })
            .when(captions, |v| v.child(self.captions(a, window, cx)))
    }

    fn captions(&self, a: kit::Appearance, window: &Window, cx: &Context<Self>) -> Div {
        let t = a.tokens();
        div()
            .flex_none()
            .h_full()
            .flex()
            .child(self.pin_caption(a, t, window, cx))
            .child(self.window_caption(t, window, cx))
    }

    /// Window controls that are not native stand at the corner of the window,
    /// and there the column is when it is open.
    pub(super) fn caption_row(
        &self,
        a: kit::Appearance,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        div()
            .flex_none()
            .w_full()
            .h(a.tokens().titlebar_h)
            .flex()
            .child(
                div()
                    .id("column-drag")
                    .flex_1()
                    .h_full()
                    .map(|v| drag_region(v, window)),
            )
            .child(self.captions(a, window, cx))
    }

    /// The last control Tab reaches in the title bar. Fullscreen on macOS
    /// takes the pin away together with the window lights.
    pub(super) fn titlebar_end(&self, window: &Window) -> &gpui::FocusHandle {
        if platform::DRAWS_CAPTION || native::next_light(window).is_some() {
            &self.pin_focus
        } else if self.at_home() {
            self.more_focus()
        } else {
            &self.tools.trigger
        }
    }

    fn pin_button(&self, a: kit::Appearance, cx: &Context<Self>) -> Stateful<Div> {
        let pinned = self.pinned();
        let label = if pinned {
            a.label("取消置顶", "Unpin window")
        } else {
            a.label("窗口置顶", "Keep window on top")
        };
        kit::command_button(
            "pin-window",
            label,
            &self.pin_focus,
            cx,
            |view, window, cx| view.press_pin(window, cx),
        )
        .aria_toggled(pinned.into())
        .cursor_pointer()
        .tooltip(kit::tooltip_view(
            a.tokens(),
            label,
            self.key_hint(ShortcutCommand::ToggleAlwaysOnTop),
        ))
    }

    /// The fourth light. It shares the rollover of the native three, and like
    /// the unsaved mark in the close light a pinned window keeps its symbol.
    fn pin_light(
        &self,
        light: WindowLight,
        symbols: f32,
        a: kit::Appearance,
        t: ThemeTokens,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let d = light.diameter;
        let [x, y] = light.center;
        // Native lights regain their colour under the pointer.
        let active = window.is_window_active() || symbols > 0.;
        let [top, bottom, rim] = light_colors(light.flat, t.is_dark(), active);
        let glyph = rgb(match (active, t.is_dark()) {
            (true, _) => 0x092f67,
            (false, true) => 0x9a9a9c,
            (false, false) => 0x8a8b8f,
        });
        let disc = |inset: f32| {
            div()
                .absolute()
                .top(px(inset))
                .left(px(inset))
                .size(px(d - 2. * inset))
                .rounded_full()
        };
        // Shaded rims only catch light at two opposite ends.
        let clear = Rgba { a: 0., ..rim };
        let angle = if t.is_dark() { 180. } else { 90. };
        let edge = |from, to, start: f32| {
            disc(0.).bg(linear_gradient(
                angle,
                linear_color_stop(from, start),
                linear_color_stop(to, start + 0.5),
            ))
        };
        let fill = linear_gradient(
            180.,
            linear_color_stop(top, if t.is_dark() { 0.35 } else { 0. }),
            linear_color_stop(bottom, 1.),
        );
        let pinned = self.pinned();
        let button =
            self.pin_button(a, cx)
                .group(LIGHT_GROUP)
                .absolute()
                .right_0()
                .top_0()
                .size(px(d))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .map(|v| {
                    if light.flat {
                        v.child(disc(0.).bg(rim))
                    } else {
                        v.child(disc(0.).bg(fill))
                            .child(edge(rim, clear, 0.))
                            .child(edge(clear, rim, 0.5))
                    }
                })
                .child(disc(0.5).bg(fill))
                .child(
                    icons::render_px(Glyph::PinFill, px((d * 0.7).round()), glyph)
                        .opacity(if pinned { 1. } else { symbols }),
                )
                // Native lights darken while pressed.
                .child(
                    disc(0.)
                        .id("pin-light-press")
                        .group_active(LIGHT_GROUP, |style| style.bg(gpui::rgba(0x00000033))),
                )
                .focus_visible(move |style| {
                    style.shadow(vec![gpui::BoxShadow {
                        color: t.text.into(),
                        offset: gpui::point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: px(1.5),
                        inset: false,
                    }])
                });
        // Repaint when the pointer enters or leaves the row, and when it
        // crosses between the native lights and the pin.
        let span = 3. * light.spacing;
        div()
            .id("window-lights")
            .absolute()
            .left(px(x - span - d / 2.))
            .top(px(y - d / 2.))
            .w(px(span + d))
            .h(px(d))
            .hover(|style| style)
            .child(
                div()
                    .id("pin-light-end")
                    .absolute()
                    .right_0()
                    .top_0()
                    .w(px(light.spacing))
                    .h_full()
                    .hover(|style| style)
                    .child(button),
            )
    }

    fn pin_caption(
        &self,
        a: kit::Appearance,
        t: ThemeTokens,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let glyph = if self.pinned() {
            Glyph::PinFill
        } else {
            Glyph::Pin
        };
        caption_cell(self.pin_button(a, cx), glyph, false, t, window)
            .border_1()
            .border_color(gpui::rgba(0))
            .focus_visible(move |style| style.border_color(t.accent))
    }

    pub(super) fn window_caption(
        &self,
        t: ThemeTokens,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let weak = cx.weak_entity();
        caption_buttons(
            self.workspace_appearance(cx),
            t,
            window,
            move |window, cx| {
                let _ = weak.update(cx, |view, cx| view.request_close(window, cx));
            },
        )
    }
}

/// Minimize, size and close, for title bars that replace the native one.
pub(in crate::ui) fn caption_buttons(
    a: kit::Appearance,
    t: ThemeTokens,
    window: &Window,
    close: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> Div {
    let full = window.is_fullscreen();
    let size = if full {
        (
            Glyph::FullscreenExit,
            a.label("退出全屏", "Exit full screen"),
        )
    } else if window.is_maximized() {
        (Glyph::Restore, a.label("还原", "Restore"))
    } else {
        (Glyph::Maximize, a.label("最大化", "Maximize"))
    };
    let cells = [
        (
            Caption::Minimize,
            "window-minimize",
            WindowControlArea::Min,
            (Glyph::Minimize, a.label("最小化", "Minimize")),
        ),
        (Caption::Size, "window-size", WindowControlArea::Max, size),
        (
            Caption::Close,
            "window-close",
            WindowControlArea::Close,
            (Glyph::Close, a.label("关闭", "Close")),
        ),
    ];
    div()
        .flex_none()
        .h_full()
        .flex()
        .children(cells.map(|(kind, id, area, (glyph, label))| {
            let close = close.clone();
            let run = move |window: &mut Window, cx: &mut App| match kind {
                Caption::Minimize => window.minimize_window(),
                Caption::Size if window.is_fullscreen() => window.toggle_fullscreen(),
                Caption::Size => window.zoom_window(),
                Caption::Close => close(window, cx),
            };
            let press = run.clone();
            let cell = div()
                .id(id)
                .role(Role::Button)
                .accessibility_id(id)
                .aria_label(label)
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    press(window, cx)
                });
            let is_close = matches!(kind, Caption::Close);
            caption_cell(cell, glyph, is_close, t, window)
                // Win32 handles the pointer, including Snap Layouts. It
                // sends no hit tests in fullscreen, where the cell is
                // ordinary client space.
                .when(!full, |v| v.child(caption_area(area, window)))
                .when(full, |v| v.on_click(move |_, window, cx| run(window, cx)))
        }))
}

/// A themed bar holding the window's name, what it is about, a few buttons and
/// its native controls.
/// Linux keeps the bar of its own decorations.
pub(super) fn plain_titlebar(
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    buttons: Option<AnyElement>,
    a: kit::Appearance,
    window: &Window,
    close: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> Option<Stateful<Div>> {
    if !platform::IS_MACOS && !platform::DRAWS_CAPTION {
        return None;
    }
    let t = a.tokens();
    native::align_lights(window, f32::from(t.titlebar_h));
    let inset = if platform::IS_MACOS && !window.is_fullscreen() {
        platform::TITLE_INSET
    } else {
        EDGE + 4.
    };
    Some(
        div()
            .id("plain-titlebar")
            .flex_none()
            .h(t.titlebar_h)
            .w_full()
            .flex()
            .items_center()
            .bg(t.bg)
            .child(
                div()
                    .id("plain-titlebar-drag")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(t.sp_3)
                    .pl(px(inset))
                    .pr(t.sp_3)
                    .text_size(t.text_sm)
                    .text_color(if window.is_window_active() {
                        t.text
                    } else {
                        t.text_dim
                    })
                    .map(|v| drag_region(v, window))
                    .child(div().flex_none().child(title.into()))
                    .children(
                        detail.map(|text| kit::ellipsis_text(text).flex_1().text_color(t.text_dim)),
                    ),
            )
            .children(buttons)
            .when(platform::DRAWS_CAPTION, |v| {
                v.child(caption_buttons(a, t, window, close))
            }),
    )
}

fn caption_cell(
    cell: Stateful<Div>,
    glyph: Glyph,
    close: bool,
    t: ThemeTokens,
    window: &Window,
) -> Stateful<Div> {
    let ink = if window.is_window_active() {
        t.text_muted
    } else {
        t.text_faint
    };
    let (hover, pressed, hover_ink) = if close {
        (rgb(0xc42b1c), rgb(0xb32719), rgb(0xffffff))
    } else {
        (t.hover, t.selected, t.text)
    };
    cell.group(CAPTION_GROUP)
        .relative()
        .flex_none()
        .w(px(CAPTION_WIDTH))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .hover(move |style| style.bg(hover))
        .active(move |style| style.bg(pressed))
        .child(
            icons::render_px(glyph, px(CAPTION_ICON), ink)
                .group_hover(CAPTION_GROUP, move |style| style.text_color(hover_ink)),
        )
}

#[cfg(test)]
mod tests {
    use super::{LightHover, WindowLight};
    use std::time::{Duration, Instant};

    #[test]
    fn four_lights_share_one_rollover() {
        let light = WindowLight {
            center: [85., 16.],
            diameter: 14.,
            spacing: 23.,
            flat: false,
        };
        // Close, the gap before the pin, the pin, then outside the row.
        assert_eq!(LightHover::hit(light, 16., 16.), (true, false));
        assert_eq!(LightHover::hit(light, 72., 16.), (true, true));
        assert_eq!(LightHover::hit(light, 85., 16.), (true, true));
        assert_eq!(LightHover::hit(light, 95., 16.), (false, false));
        assert_eq!(LightHover::hit(light, 85., 25.), (false, false));
    }

    #[test]
    fn rollover_fades_in_and_settles() {
        let start = Instant::now();
        let mut hover = LightHover {
            hovered: true,
            transition: Some((start, 0.)),
            ..Default::default()
        };
        assert_eq!(hover.opacity(start + Duration::from_millis(20)), 0.);
        let middle = hover.opacity(start + Duration::from_millis(44));
        assert!((0.4..0.6).contains(&middle));
        assert_eq!(hover.opacity(start + Duration::from_millis(200)), 1.);
        assert!(hover.transition.is_none());
    }
}
