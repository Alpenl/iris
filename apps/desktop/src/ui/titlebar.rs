//! The host title bar: window lights and pin, sidebar, file name and settings.
use super::{Desktop, kit};
use crate::platform::{
    self,
    window_placement::{self as native, WindowLight},
};
use crate::startup;
use gpui::{
    AccessibleAction, App, Context, Div, Entity, FocusHandle, FontWeight, MouseButton,
    MouseMoveEvent, Pixels, Point, Rgba, Role, Stateful, Window, WindowControlArea, WindowId, div,
    linear_color_stop, linear_gradient, prelude::*, px, rgb,
};
use iris_app::shortcuts::Command as ShortcutCommand;
use kit::{Glyph, ThemeTokens, icons};
use std::{cell::Cell, time::Instant};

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

    fn preset_pill(
        &self,
        a: kit::Appearance,
        t: ThemeTokens,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let snapshot = self.presets_snapshot(a);
        let label = snapshot
            .active_name
            .unwrap_or_else(|| a.label("默认", "Default").to_owned());
        let menu_open = window.use_keyed_state::<bool>("titlebar-preset-menu", cx, |_, _| false);
        let open = *menu_open.read(cx);
        let focus = window
            .use_keyed_state::<FocusHandle>("preset-pill-focus", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let non_default = snapshot
            .items
            .iter()
            .any(|item| item.active && item.id != "default");
        let disabled = self.modal_open();
        let icon_color = if open || non_default {
            t.accent
        } else {
            t.text_dim
        };
        let toggle_menu = menu_open.clone();
        let tip_label = if a.english() {
            format!("Workspace preset · {label}")
        } else {
            format!("工作区预设 · {label}")
        };
        let h = px((f32::from(t.control_h_sm) - 2.).max(20.));
        div()
            .id("win-preset-pill")
            .track_focus(&focus)
            .accessibility_id("win-preset-pill")
            .role(Role::Button)
            .aria_label(tip_label.clone())
            .aria_expanded(open)
            .flex_none()
            .h(h)
            .max_w(px(if narrow { 56. } else { 128. }))
            .px(px(if narrow { 5. } else { 7. }))
            .flex()
            .items_center()
            .gap(px(4.))
            .rounded(t.r_sm)
            .border_1()
            .border_color(if open {
                t.accent
            } else if non_default {
                t.line_strong
            } else {
                t.line
            })
            .bg(if open { t.selected } else { t.surface })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(kit::tooltip_view(t, tip_label, None))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(t.hover).border_color(t.accent))
                    .active(move |s| s.bg(t.selected))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.modal_open() {
                            return;
                        }
                        toggle_menu.update(cx, |state, cx| {
                            *state = !*state;
                            cx.notify();
                        });
                        cx.notify();
                    }))
            })
            .when(disabled, |el| el.opacity(0.45))
            .child(icons::render(
                Glyph::Layers,
                kit::IconSize::Sm,
                icon_color,
                t,
            ))
            .when(!narrow, |el| {
                el.child(kit::ellipsis_text(label).text_size(t.text_xs).text_color(
                    if open || non_default {
                        t.text
                    } else {
                        t.text_muted
                    },
                ))
            })
    }

    pub(in crate::ui) fn titlebar_preset_overlay(
        &self,
        t: ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let menu_open: Entity<bool> =
            window.use_keyed_state("titlebar-preset-menu", cx, |_, _| false);
        if !*menu_open.read(cx) {
            return None;
        }
        let a = self.workspace_appearance(cx);
        let snapshot = self.presets_snapshot(a);
        let close_bg = menu_open.clone();
        let right = px(if platform::DRAWS_CAPTION { 172. } else { 88. });
        let weak = cx.weak_entity();
        Some(
            div()
                .id("titlebar-preset-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_, _, _, cx| {
                        close_bg.update(cx, |open, cx| {
                            *open = false;
                            cx.notify();
                        });
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .id("titlebar-preset-menu")
                        .role(Role::Menu)
                        .aria_label(a.label("工作区预设", "Workspace presets"))
                        .absolute()
                        .top(t.titlebar_h + px(4.))
                        .right(right)
                        .w(px(220.))
                        .p(px(4.))
                        .rounded(t.r_md)
                        .bg(t.surface_raised)
                        .border_1()
                        .border_color(t.line_strong)
                        .shadow(t.popover_shadow())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .children(snapshot.items.into_iter().map(|item| {
                            let id = item.id.clone();
                            let close = menu_open.clone();
                            let weak = weak.clone();
                            div()
                                .id(kit::stable_element_id("titlebar-preset", &item.id))
                                .role(Role::MenuItem)
                                .aria_label(item.label.clone())
                                .w_full()
                                .px(px(8.))
                                .py(px(6.))
                                .rounded(t.r_sm)
                                .cursor_pointer()
                                .bg(if item.active {
                                    t.selected
                                } else {
                                    gpui::rgba(0)
                                })
                                .hover(move |s| s.bg(t.hover))
                                .on_click(move |_, window, cx| {
                                    let _ = weak.update(cx, |view, cx| {
                                        view.select_preset_id(&id, window, cx);
                                        close.update(cx, |open, cx| {
                                            *open = false;
                                            cx.notify();
                                        });
                                        cx.notify();
                                    });
                                })
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            kit::ellipsis_text(item.label)
                                                .text_size(t.text_sm)
                                                .text_color(if item.active {
                                                    t.accent
                                                } else {
                                                    t.text
                                                }),
                                        )
                                        .child(
                                            kit::ellipsis_text(item.desc)
                                                .text_size(t.text_xs)
                                                .text_color(t.text_dim),
                                        ),
                                )
                                .when(item.active, |el| {
                                    el.child(icons::render(
                                        Glyph::Check,
                                        kit::IconSize::Sm,
                                        t.accent,
                                        t,
                                    ))
                                })
                        })),
                ),
        )
    }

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

        let media_info = (!narrow && width >= 900.)
            .then(|| self.titlebar_media_info())
            .flatten();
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
            })
            .when_some(media_info, |v, info| {
                v.child(
                    kit::ellipsis_text(info)
                        .flex_none()
                        .max_w(px((width * 0.21).round()))
                        .font_family(a.mono())
                        .text_size(t.text_xs)
                        .text_color(t.text_dim),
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
        let fs_displays = self.fullscreen_display_buttons(a, t, window, cx);
        let preset_pill = self.preset_pill(a, t, narrow, window, cx);
        let hover = window.use_keyed_state("light-hover", cx, |_, _| LightHover::default());
        let shown = light.filter(|_| !self.hide_chrome(window) && !window.is_fullscreen());
        let symbols = hover.update(cx, |hover, _| hover.update(shown, window));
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
            .children(fs_displays)
            .child(preset_pill)
            .child(self.frameless_button(a, t, window, cx))
            .child(self.settings_button(cx))
            .when(sidebar_right, |v| v.child(self.gallery_button(cx)))
            .when_some(light, |v, light| {
                v.child(self.pin_light(light, symbols, a, t, window, cx))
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
