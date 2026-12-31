//! The host title bar: window lights and pin, sidebar, file name and settings.
use super::{Desktop, kit};
use crate::platform::{
    self,
    window_placement::{self as native, WindowLight},
};
use crate::startup;
use gpui::{
    AccessibleAction, App, Context, Div, FocusHandle, FontWeight, MouseButton, MouseMoveEvent,
    Pixels, Point, Rgba, Role, Stateful, Window, WindowControlArea, WindowId, div,
    linear_color_stop, linear_gradient, prelude::*, px, rgb,
};
use iris_app::shortcuts::Command as ShortcutCommand;
use kit::{Glyph, ThemeTokens, icons};
use std::cell::Cell;

/// AppKit's own spacing between the last light and the first control.
const LIGHTS_GAP: f32 = 12.;
/// The end of a bar without window lights: other systems, and macOS in
/// fullscreen.
const EDGE: f32 = 8.;
/// Windows 11 compact caption cells.
const CAPTION_WIDTH: f32 = 40.;
const CAPTION_ICON: f32 = 11.;
/// The top edge of a restored window stays available for resizing.
const RESIZE_EDGE: f32 = 4.;
/// Pointer movement before initiating a macOS titlebar drag.
const DRAG_THRESHOLD: f32 = 4.;
const LIGHT_GROUP: &str = "pin-light";
const CAPTION_GROUP: &str = "caption";

thread_local! {
    static PENDING_DRAG: Cell<Option<(WindowId, Point<Pixels>)>> = const { Cell::new(None) };
}

fn clear_pending_drag(id: WindowId) {
    PENDING_DRAG.with(|slot| {
        if slot.get().is_some_and(|(owner, _)| owner == id) {
            slot.set(None);
        }
    });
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

/// Lets an empty stretch of a title bar move the window after a pointer drag threshold.
pub(super) fn drag_region(area: Stateful<Div>, window: &Window) -> Stateful<Div> {
    if platform::DRAWS_CAPTION {
        // Win32 owns the move, the double click and the system menu.
        return area.relative().when(!window.is_fullscreen(), |v| {
            v.child(caption_area(WindowControlArea::Drag, window))
        });
    }
    let id = window.window_handle().window_id();
    area.on_mouse_down(MouseButton::Left, move |event, window, _| {
        if event.click_count >= 2 {
            clear_pending_drag(id);
            window.titlebar_double_click();
        } else {
            PENDING_DRAG.with(|slot| slot.set(Some((id, event.position))));
        }
    })
    .on_mouse_move(move |event: &MouseMoveEvent, window, _| {
        if event.pressed_button != Some(MouseButton::Left) {
            clear_pending_drag(id);
            return;
        }
        let origin = PENDING_DRAG.with(|slot| slot.get());
        let Some((owner, start)) = origin else {
            return;
        };
        if owner != id {
            return;
        }
        let dx = f32::from(event.position.x - start.x);
        let dy = f32::from(event.position.y - start.y);
        if dx * dx + dy * dy >= DRAG_THRESHOLD * DRAG_THRESHOLD {
            clear_pending_drag(id);
            window.start_window_move();
        }
    })
    .on_mouse_up(MouseButton::Left, move |_, _, _| clear_pending_drag(id))
    .on_mouse_up_out(MouseButton::Left, move |_, _, _| clear_pending_drag(id))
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
    fn settings_button(&self, cx: &Context<Self>) -> Stateful<Div> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let label = a.label("设置", "Settings");
        let button = kit::command_button(
            "settings",
            label,
            &self.settings_focus,
            cx,
            |view, window, cx| view.open_settings(window, cx),
        );
        kit::style_title_button(button, Glyph::Settings, false, t).tooltip(kit::tooltip_view(
            t,
            label,
            self.key_hint(ShortcutCommand::OpenSettings),
        ))
    }

    fn frameless_button(
        &self,
        a: kit::Appearance,
        t: ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = self.frameless();
        let focus = window
            .use_keyed_state::<FocusHandle>("frameless-focus", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let label = if active {
            a.label("恢复窗口边框", "Restore window border")
        } else {
            a.label("切换无边框窗口", "Toggle frameless window")
        };
        let button =
            kit::command_button("frameless-toggle", label, &focus, cx, |view, window, cx| {
                if !view.modal_open() {
                    view.toggle_frameless(window, cx);
                }
            })
            .aria_toggled(active.into());
        kit::style_title_button(button, Glyph::Frameless, active, t).tooltip(kit::tooltip_view(
            t,
            label,
            self.key_hint(ShortcutCommand::ToggleWindowFrame),
        ))
    }

    pub(super) fn render_titlebar(
        &self,
        a: kit::Appearance,
        t: ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let width = f32::from(window.viewport_size().width);
        let narrow = kit::compact(width, a);
        let sidebar_right = self.gallery.dock.right;
        let show_brand = !narrow && width >= 560.;
        let indicator = self
            .mode
            .indicator()
            .or_else(|| self.reference.map(|role| role.indicator(a)));
        let is_safe = self.reference.is_none() && self.mode == startup::Mode::Safe;
        let folder = if self.source_playback.is_some() {
            Some(a.label("远程媒体", "Remote").to_owned())
        } else {
            self.parent_title.clone()
        }
        .filter(|_| !narrow && width >= 680.);
        let bar_bg = if window.is_fullscreen() || self.chrome_over_picture(window) {
            t.overlay
        } else {
            t.titlebar_bg
        };

        let drag_area = div()
            .id("titlebar-drag")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .gap(t.sp_2)
            .px(px(4.))
            .text_size(t.text_sm)
            .overflow_hidden()
            .map(|v| drag_region(v, window))
            .when(show_brand, |v| {
                v.child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .whitespace_nowrap()
                        .child("IRIS"),
                )
                .when(!self.title.is_empty(), |v| {
                    v.child(div().flex_none().text_color(t.text_faint).child("/"))
                })
            })
            .when(!self.title.is_empty(), |v| {
                v.child(
                    div()
                        .id("titlebar-name")
                        .when_some(self.title_status(a), |v, label| {
                            v.role(Role::Status)
                                .accessibility_id("input-status")
                                .aria_label(label)
                        })
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .when_some(folder, |v, folder| {
                            v.child(
                                kit::ellipsis_text(folder)
                                    .flex_shrink_1()
                                    .max_w(px((width * 0.15).clamp(56., 136.)))
                                    .text_color(t.text_dim),
                            )
                            .child(div().flex_none().text_color(t.text_faint).child("/"))
                        })
                        .child(
                            kit::ellipsis_text(self.title.clone())
                                .flex_1()
                                .text_color(t.text),
                        ),
                )
            });

        let status = indicator.map(|label| {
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
                .child(if narrow { short } else { full })
        });

        native::align_lights(window, f32::from(t.titlebar_h));
        native::show_lights(window, !self.hide_chrome(window));
        let light = native::next_light(window);
        let inset = match light {
            Some(light) => light.center[0] + light.diameter / 2. + LIGHTS_GAP,
            None => EDGE,
        };
        div()
            .id("titlebar")
            .relative()
            .flex_none()
            .h(t.titlebar_h)
            .w_full()
            .flex()
            .items_center()
            .gap(px(4.))
            .pl(px(inset))
            .when(!platform::DRAWS_CAPTION, |v| v.pr(px(EDGE)))
            .bg(bar_bg)
            .overflow_hidden()
            // Laid over the bar: a border would push every control off centre.
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(1.))
                    .bg(t.line),
            )
            // macOS reaches commands from the keyboard, so its corner holds
            // only the window lights.
            .when(!platform::IS_MACOS, |v| v.child(self.menu_button(cx)))
            .when(!sidebar_right, |v| v.child(self.gallery_button(cx)))
            .child(drag_area)
            .children(status)
            .child(self.frameless_button(a, t, window, cx))
            .child(self.settings_button(cx))
            .when(sidebar_right, |v| v.child(self.gallery_button(cx)))
            .when_some(light, |v, light| {
                v.child(self.pin_light(light, a, t, window, cx))
            })
            .when(platform::DRAWS_CAPTION, |v| {
                v.child(
                    div()
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .child(div().w(px(1.)).h(px(12.)).mx(px(4.)).bg(t.line))
                        .child(self.pin_caption(a, t, window, cx))
                        .child(self.window_caption(t, window, cx)),
                )
            })
    }

    /// The last control Tab reaches in the title bar. Fullscreen on macOS
    /// takes the pin away together with the window lights.
    pub(super) fn titlebar_end(&self, window: &Window) -> &gpui::FocusHandle {
        if platform::DRAWS_CAPTION || native::next_light(window).is_some() {
            &self.pin_focus
        } else {
            &self.settings_focus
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

    /// The fourth light. Like the unsaved mark in the native close light, the
    /// disc never changes and a pinned window keeps its symbol visible.
    fn pin_light(
        &self,
        light: WindowLight,
        a: kit::Appearance,
        t: ThemeTokens,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let d = light.diameter;
        let [x, y] = light.center;
        let active = window.is_window_active();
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
        self.pin_button(a, cx)
            .group(LIGHT_GROUP)
            .absolute()
            .left(px(x - d / 2.))
            .top(px(y - d / 2.))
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
                icons::render_px(Glyph::PinFill, px((d * 0.7).round()), glyph).when(!pinned, |v| {
                    v.opacity(0.)
                        .group_hover(LIGHT_GROUP, |style| style.opacity(1.))
                }),
            )
            .focus_visible(move |style| {
                style.shadow(vec![gpui::BoxShadow {
                    color: t.text.into(),
                    offset: gpui::point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(1.5),
                    inset: false,
                }])
            })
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
fn caption_buttons(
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

/// A themed bar holding only the window's name and its native controls.
/// Linux keeps the bar of its own decorations.
pub(super) fn plain_titlebar(
    title: &'static str,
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
            .bg(t.titlebar_bg)
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .id("plain-titlebar-drag")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .pl(px(inset))
                    .text_size(t.text_sm)
                    .text_color(if window.is_window_active() {
                        t.text
                    } else {
                        t.text_dim
                    })
                    .map(|v| drag_region(v, window))
                    .child(title),
            )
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
