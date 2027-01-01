//! The media worker has already oriented and decoded these pixels. Only
//! the logical rectangle changes while panning, zooming or changing DPI.
use super::{
    Desktop,
    kit::{
        self, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, command_button, dock_sep,
        hstack, icons,
    },
};
use geometry::{Change, Geometry, View};
use gpui::{
    AccessibleAction, Context, CursorStyle, Div, FocusHandle, KeyDownEvent, KeyUpEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, Point, Role,
    ScrollEvent, TouchPhase, Window, div, prelude::*, px,
};
use iris_app::{Action, LoadId, QueueStep, VideoAction, shortcuts::Command};
use iris_media::Frame;

mod geometry;
mod grid;
mod points;

struct Mounted {
    id: LoadId,
    source: [u32; 2],
    identity: FocusHandle,
    steps: [FocusHandle; 2],
    /// Tab indices 1..=12: 6 zoom/fit buttons followed by scale, rotate, flip_h, slideshow, grid, filmstrip.
    buttons: [FocusHandle; 12],
}

#[derive(Default)]
pub(super) struct Photo {
    frame: Option<Mounted>,
    view: View,
    drag: Option<[f64; 2]>,
    default_actual: bool,
    dblclick_follow: bool,
    zoom_menu: bool,
    grid: Option<grid::Grid>,
    orientation: points::Orientation,
    pick: Option<points::Pick>,
    /// A point of the file to bring into view with the next frame.
    show: Option<[f32; 2]>,
}

impl Photo {
    pub(super) fn prepare(&mut self, same_album: bool) {
        self.frame = None;
        self.drag = None;
        self.zoom_menu = false;
        self.orientation = Default::default();
        self.pick = None;
        self.show = None;
        self.view.prepare(same_album, self.default_actual);
    }

    /// Zoom works in pixels of the file, also when the frame was reduced.
    pub(super) fn mount(
        &mut self,
        id: LoadId,
        frame: Option<&Frame>,
        full_size: Option<(u32, u32)>,
        cx: &Context<Desktop>,
    ) {
        let Some(Frame::Bgra { width, height, .. }) = frame else {
            return;
        };
        let source = full_size.map_or([*width, *height], |(w, h)| [w, h]);
        if let Some(current) = &mut self.frame
            && current.id == id
        {
            current.source = source;
            return;
        }
        self.frame = Some(Mounted {
            id,
            source,
            // Reuse the handles across redraws but never across loads, even
            // if the two images have the same dimensions and title.
            identity: cx.focus_handle(),
            // The arrow keys already turn pages, so Tab starts at the zoom.
            steps: std::array::from_fn(|_| cx.focus_handle()),
            buttons: std::array::from_fn(|i| {
                cx.focus_handle().tab_index(i as isize + 1).tab_stop(true)
            }),
        });
    }

    /// The pointer is moving a zoomed picture inside the window.
    pub(super) fn button_focused(&self, window: &Window) -> bool {
        self.grid.as_ref().is_some_and(|g| g.focused(window))
            || self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.buttons.iter().any(|h| h.is_focused(window)))
    }

    pub(super) fn release(&mut self, cx: &mut Context<Desktop>) {
        let before = self.view;
        self.view.release();
        if self.drag.take().is_some() || self.view != before {
            cx.notify();
        }
    }
}

fn coordinates(point: Point<Pixels>) -> [f64; 2] {
    [point.x, point.y].map(|v| f64::from(f32::from(v)))
}

impl Desktop {
    pub(in crate::ui) fn set_photo_prefs(&mut self, default_actual: bool, dblclick_follow: bool) {
        self.photo.default_actual = default_actual;
        self.photo.dblclick_follow = dblclick_follow;
    }

    #[cfg(feature = "devtools")]
    pub(in crate::ui) fn open_photo_zoom_menu(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.photo.zoom_menu != open {
            self.photo.zoom_menu = open;
            cx.notify();
        }
    }

    // The input bar, chrome visibility and a docked gallery may change without a
    // new photo. Layout and pointer conversion must use the same live stage bounds.
    fn photo_geometry(&self, window: &Window) -> Option<Geometry> {
        let room = self.tools.room(window);
        // Bars that lie on the picture take no room from it.
        let (title, inputs, dock) = if self.chrome_over_picture(window) {
            (0., 0., 0.)
        } else {
            (
                self.appearance.tokens().titlebar_h.into(),
                self.input_bar_height(),
                self.dock_height(false),
            )
        };
        Geometry::new(
            room.map(f64::from),
            self.photo.frame.as_ref()?.source,
            f64::from(window.scale_factor()),
            [title, inputs, dock].map(f64::from),
        )
    }

    fn photo_anchor(&self, window: &Window, position: Point<Pixels>) -> Option<[f64; 2]> {
        self.photo_geometry(window)?.anchor(coordinates(position))
    }

    pub(super) fn photo_current(&self, id: LoadId) -> bool {
        self.jump.is_none()
            && self.player.is_current(id)
            && self.player.state().still_image
            && self
                .photo
                .frame
                .as_ref()
                .is_some_and(|frame| frame.id == id)
    }

    fn change_photo(
        &mut self,
        id: LoadId,
        change: Change,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.photo_current(id) {
            return;
        }
        let Some(g) = self.photo_geometry(window) else {
            return;
        };
        let before = self.photo.view;
        self.photo.view.change(change, g);
        if before != self.photo.view {
            cx.notify();
        }
    }

    pub(super) fn photo_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.photo_grid_key(event, window, cx) {
            return true;
        }
        if self.photo.zoom_menu && event.keystroke.key == "escape" {
            self.photo.zoom_menu = false;
            cx.notify();
            return true;
        }
        let Some(frame) = &self.photo.frame else {
            return false;
        };
        let stroke = &event.keystroke;
        let mods = stroke.modifiers;
        if mods.platform
            || mods.control
            || !self.photo_current(frame.id)
            || (self.photo.button_focused(window)
                && matches!(stroke.key.as_str(), "space" | "enter"))
        {
            return false;
        }
        let Some(change) = Change::shortcut(
            &stroke.key,
            mods.alt,
            mods.shift,
            event.is_held,
            self.photo_anchor(window, window.mouse_position()),
        ) else {
            return false;
        };
        self.change_photo(frame.id, change, window, cx);
        true
    }

    pub(super) fn photo_key_up(
        &mut self,
        event: &KeyUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "z" {
            self.photo.release(cx);
        }
    }

    pub(super) fn photo_stage(&self, stage: Div, window: &Window, cx: &Context<Self>) -> Div {
        let Some(frame) = &self.photo.frame else {
            return stage;
        };
        let Some(g) = self.photo_geometry(window) else {
            return stage;
        };
        let id = frame.id;
        let layout = self.photo.view.layout(g);
        let [x, y] = layout.origin.map(|n| px(n as f32));
        let [width, height] = layout.size.map(|n| px(n as f32));
        let [stage_width, stage_height] = g.size.map(|n| px(n as f32));
        let movable = width > stage_width || height > stage_height;
        let pixels = self
            .video
            .compose(div().absolute().left(x).top(y).w(width).h(height));
        let end_drag =
            move |view: &mut Self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
                if view.photo_current(id) && view.photo.drag.take().is_some() {
                    cx.notify();
                }
            };
        let [w, h] = frame.source;
        let a = self.stage_appearance(cx);
        let t = a.tokens();
        let label = photo_aria_label(a, [w, h], self.details.embedded_sensor);
        let help =
            super::shortcuts::photo_help(&self.keymap, self.details.embedded_sensor.is_some(), a);
        let mut area = div()
            .id(&frame.identity)
            .accessibility_id("photo-image")
            .role(Role::Image)
            .aria_label(label)
            .when_some(help, |v, text| v.aria_description(text))
            .absolute()
            .inset_0()
            .overflow_hidden()
            .when(self.photo.picking(), |v| v.cursor(CursorStyle::Crosshair))
            .when(movable && !self.photo.picking(), |v| {
                v.cursor(if self.photo.drag.is_some() {
                    CursorStyle::ClosedHand
                } else {
                    CursorStyle::OpenHand
                })
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    if !view.photo_current(id) || view.pick_press(event, window, cx) {
                        return;
                    }
                    let Some(at) = view.photo_anchor(window, event.position) else {
                        return;
                    };
                    window.focus(&view.focus, cx);
                    if event.click_count == 2 {
                        view.photo.drag = None;
                        if !view.photo.dblclick_follow {
                            view.change_photo(id, Change::Actual(Some(at)), window, cx);
                            cx.stop_propagation();
                        }
                    } else if movable {
                        crate::ui::window_drag::keep_press();
                        view.photo.drag = Some(at);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(
                cx.listener(move |view, event: &MouseMoveEvent, window, cx| {
                    if !view.photo_current(id) || view.photo.drag.is_none() {
                        return;
                    }
                    if !event.dragging() {
                        view.photo.drag = None;
                        cx.notify();
                    } else if let Some(at) = view.photo_anchor(window, event.position)
                        && let Some(previous) = view.photo.drag.replace(at)
                    {
                        view.change_photo(
                            id,
                            Change::Pan([at[0] - previous[0], at[1] - previous[1]]),
                            window,
                            cx,
                        );
                    }
                }),
            )
            .on_mouse_up(MouseButton::Left, cx.listener(end_drag))
            .on_mouse_up_out(MouseButton::Left, cx.listener(end_drag))
            .on_scroll(cx.listener(move |view, event: &ScrollEvent, window, cx| {
                let modified = event.control || event.platform;
                if event.touch_phase == TouchPhase::Cancelled || event.shift && !modified {
                    return;
                }
                if let Some(at) = view.photo_anchor(window, event.position) {
                    let delta = coordinates(event.delta.pixel_delta(px(20.)));
                    let change =
                        view.photo
                            .view
                            .wheel(delta[1], event.delta.precise(), modified, at);
                    view.change_photo(id, change, window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_pinch(cx.listener(move |view, event: &PinchEvent, window, cx| {
                if event.phase != TouchPhase::Cancelled
                    && let Some(at) = view.photo_anchor(window, event.position)
                {
                    let stops = pinch_zoom_stops(event.delta);
                    view.change_photo(id, Change::Zoom(stops, Some(at)), window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(pixels)
            .children(self.note_points(g, a));
        for (action, available, pan) in [
            (AccessibleAction::ScrollUp, y < px(0.), [0., 64.]),
            (
                AccessibleAction::ScrollDown,
                y + height > stage_height,
                [0., -64.],
            ),
            (AccessibleAction::ScrollLeft, x < px(0.), [64., 0.]),
            (
                AccessibleAction::ScrollRight,
                x + width > stage_width,
                [-64., 0.],
            ),
        ] {
            if available {
                let weak = cx.weak_entity();
                area = area.on_a11y_action(action, move |_, window, cx| {
                    let _ = weak.update(cx, |view, cx| {
                        view.change_photo(id, Change::Pan(pan), window, cx)
                    });
                });
            }
        }
        stage
            .child(area)
            .children(self.pick_hint(a))
            .when_some(self.photo_zoom_overlay(id, g, a, t, cx), |s, el| {
                s.child(el)
            })
            .when_some(self.photo_grid_overlay(window, cx), |s, el| s.child(el))
    }

    fn photo_zoom_overlay(
        &self,
        id: LoadId,
        g: Geometry,
        a: kit::Appearance,
        t: kit::ThemeTokens,
        cx: &Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        if !self.photo.zoom_menu {
            return None;
        }
        let view = self.photo.view;
        let entries = [
            (
                "photo-zoom-fit",
                a.label("适应窗口", "Fit to window"),
                view.fits(),
                Change::Fit,
            ),
            (
                "photo-zoom-actual",
                a.label("1:1 原始大小", "1:1 Actual size"),
                view.actual(g),
                Change::Actual(None),
            ),
            (
                "photo-zoom-width",
                a.label("适应宽度", "Fit width"),
                view.fits_width(),
                Change::Width,
            ),
            ("photo-zoom-50", "50%", false, Change::ZoomTo(0.5)),
            ("photo-zoom-100", "100%", false, Change::ZoomTo(1.0)),
            ("photo-zoom-200", "200%", false, Change::ZoomTo(2.0)),
        ];
        let weak_dismiss = cx.weak_entity();
        Some(
            kit::menu_backdrop("photo-zoom-backdrop", move |_, cx| {
                let _ = weak_dismiss.update(cx, |view, cx| {
                    view.photo.zoom_menu = false;
                    cx.notify();
                });
            })
            .child(
                div()
                    .id("photo-zoom-menu")
                    .role(Role::Menu)
                    .aria_label(a.label("缩放预设", "Zoom presets"))
                    .absolute()
                    .right(px(14.))
                    .bottom(px(8.))
                    .w(px(176.))
                    .p(px(4.))
                    .rounded(t.r_md)
                    .bg(t.surface_raised)
                    .border_1()
                    .border_color(t.line_strong)
                    .shadow(t.popover_shadow())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(entries.into_iter().map(|(item_id, label, active, change)| {
                        let weak_ax = cx.weak_entity();
                        div()
                            .id(item_id)
                            .role(Role::MenuItem)
                            .aria_label(label)
                            .w_full()
                            .px(px(8.))
                            .py(px(5.))
                            .rounded(t.r_sm)
                            .cursor_pointer()
                            .bg(if active { t.selected } else { gpui::rgba(0) })
                            .hover(move |s| s.bg(t.hover))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.photo.zoom_menu = false;
                                view.change_photo(id, change, window, cx);
                                cx.notify();
                            }))
                            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                                let _ = weak_ax.update(cx, |view, cx| {
                                    view.photo.zoom_menu = false;
                                    view.change_photo(id, change, window, cx);
                                    cx.notify();
                                });
                            })
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(t.text_sm)
                            .text_color(if active { t.accent } else { t.text })
                            .child(label)
                            .when(active, |el| {
                                el.child(icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
                            })
                    })),
            ),
        )
    }

    pub(super) fn photo_toolbar(&self, window: &Window, cx: &Context<Self>) -> Div {
        use Change::*;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let width = self.tools.room(window)[0];
        let logical_w = width / t.ui_scale.max(1.);
        let compact = kit::compact(width, a);
        let tight = compact || logical_w < 840.;
        let ultra_tight = logical_w < 580.;
        let mut toolbar = div()
            .h(t.dock_h)
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .px(px(if ultra_tight {
                4.
            } else if tight {
                6.
            } else {
                10.
            }))
            .gap(px(if ultra_tight {
                1.
            } else if tight {
                2.
            } else {
                4.
            }))
            .text_size(t.text_sm)
            .text_color(t.text);
        let Some(frame) = &self.photo.frame else {
            return toolbar.child(div().flex_1().min_w_0());
        };
        let Some(g) = self.photo_geometry(window) else {
            return toolbar.child(div().flex_1().min_w_0());
        };
        let id = frame.id;
        let view = self.photo.view;
        let is_actual = view.actual(g);

        // Left side: non-focusable queue counter and RAW preview badge,
        // matching main's photo dock layout (`photos-zh.webp`).
        let queue_total = self.player.queue_order().len();
        let mut has_left_counter = false;
        if queue_total > 1
            && let Some(row) = self.player.queue_row()
            && let Some(pos) = self.player.queue_order().position(|entry| entry == row)
        {
            has_left_counter = true;
            let [previous, next] = &frame.steps;
            let count = hstack(if compact { 4. } else { 6. })
                .flex_none()
                .whitespace_nowrap()
                .px(px(4.))
                .font_family(t.font_mono)
                .text_size(t.text_sm)
                .child(div().text_color(t.text).child((pos + 1).to_string()))
                .child(div().text_color(t.text_faint).child("/"))
                .child(div().text_color(t.text_dim).child(queue_total.to_string()));
            toolbar = toolbar
                .child(self.step_dock_button(QueueStep::Previous, previous, cx))
                .child(count)
                .child(self.step_dock_button(QueueStep::Next, next, cx));
        }
        if let Some(sensor) = self.details.embedded_sensor {
            let (aria, badge) = embedded_preview_labels(a, frame.source, sensor.format);
            let compact_badge = format!(
                "{} {}×{}",
                sensor.format.label(),
                frame.source[0],
                frame.source[1]
            );
            if has_left_counter {
                toolbar = toolbar.child(dock_sep(t));
            }
            toolbar = toolbar.child(
                div()
                    .id("photo-embedded")
                    .role(Role::Status)
                    .accessibility_id("photo-embedded")
                    .aria_label(aria)
                    .flex_none()
                    .h(t.control_h_sm)
                    .px(px(if ultra_tight {
                        5.
                    } else if tight {
                        6.
                    } else {
                        8.
                    }))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .rounded(t.r_sm)
                    .bg(t.surface)
                    .border_1()
                    .border_color(t.line_strong)
                    .font_family(t.font_mono)
                    .text_size(t.text_xs)
                    .text_color(t.text_muted)
                    .whitespace_nowrap()
                    .tooltip(kit::tooltip_view(t, badge.clone(), None))
                    .child(icons::render(Glyph::Preview, IconSize::Sm, t.text_dim, t))
                    .when(!ultra_tight, |el| {
                        el.child(if tight { compact_badge } else { badge })
                    }),
            );
        }
        toolbar = toolbar.child(div().flex_1().min_w_0());

        // Right cluster (exact Tab order `buttons[0..6]` preserved):
        // [ − | scale% | + ] | [ Fit | 1:1 | Width | Keep view ] | (animation + fullscreen in controls.rs)
        let buttons = [
            (
                "photo-out",
                None,
                Some(Glyph::Minus),
                a.label("缩小", "Zoom out"),
                Some(Command::ZoomOut),
                Zoom(-0.25, None),
            ),
            (
                "photo-in",
                None,
                Some(Glyph::Plus),
                a.label("放大", "Zoom in"),
                Some(Command::ZoomIn),
                Zoom(0.25, None),
            ),
            (
                "photo-fit",
                Some(a.label("适窗", "Fit")),
                Some(Glyph::Fit),
                a.label("适应窗口", "Fit to window"),
                Some(Command::FitImage),
                Fit,
            ),
            (
                "photo-actual",
                Some("1:1"),
                None,
                a.label("切换实际大小", "Toggle actual size"),
                Some(Command::ToggleImageSize),
                Actual(None),
            ),
            (
                "photo-width",
                Some(a.label("适宽", "Width")),
                Some(Glyph::Expand),
                a.label("适应宽度，从顶部阅读", "Fit width from top"),
                None,
                Width,
            ),
            (
                "photo-keep",
                Some(a.label("保持视图", "Keep view")),
                Some(if view.keeping() {
                    Glyph::PinFill
                } else {
                    Glyph::Pin
                }),
                a.label("翻页保持缩放和位置", "Keep zoom and pan across photos"),
                Some(Command::PhotoKeepView),
                Keep,
            ),
        ];
        let scale_min_w = (f32::from(t.text_sm) * 4.0 + 4.).ceil().max(46.);
        for ((name, caption, glyph, label, command, change), focus) in
            buttons.into_iter().zip(&frame.buttons[..6])
        {
            if matches!(change, Fit) {
                toolbar = toolbar.child(dock_sep(t));
            }
            let selected = match change {
                Fit => Some(view.fits()),
                Actual(_) => Some(is_actual),
                Width => Some(view.fits_width()),
                Keep => Some(view.keeping()),
                _ => None,
            };
            let is_selected = selected.unwrap_or(false);
            let enabled = !matches!(change, Zoom(step, _) if !view.can_zoom(g, step > 0.));
            let tip_text = if enabled {
                label
            } else {
                a.label("已达到缩放边界", "Zoom limit reached")
            };
            let base = command_button(name, label, focus, cx, move |view, window, cx| {
                view.change_photo(id, change, window, cx);
            })
            .when_some(command.filter(|_| enabled), |v, command| {
                self.with_shortcut_hint(v, command)
            })
            .when_some(selected, |v, on| v.aria_toggled(on.into()))
            .when(!enabled, |v| {
                v.aria_description(a.label("已达到缩放边界", "Zoom limit reached"))
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .tooltip(kit::tooltip_view(t, tip_text, None));

            let button = match (glyph, caption) {
                (Some(glyph), None) => {
                    kit::style_icon_button(base, glyph, false, is_selected, !enabled, t)
                        .h(t.icon_hit)
                        .min_w(t.icon_hit)
                }
                (None, Some(caption)) => kit::style_mono_button(base, false, !enabled, t)
                    .when(is_selected, |el| el.text_color(t.text))
                    .h(t.icon_hit)
                    .px(px(6.))
                    .child(caption),
                (Some(glyph), Some(caption)) => {
                    let fg = if is_selected { t.text } else { t.text_dim };
                    let glyph_el = if is_selected || !enabled {
                        icons::render(glyph, IconSize::Sm, fg, t)
                    } else {
                        kit::icon_on_ghost(glyph, IconSize::Sm, fg, t)
                    };
                    let styled = kit::style_button(
                        base,
                        ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Sm).disabled(!enabled),
                        t,
                    )
                    .h(t.icon_hit)
                    .px(px(if tight { 5. } else { 7. }))
                    .gap(px(4.))
                    .child(glyph_el);
                    if tight {
                        styled.min_w(t.icon_hit)
                    } else {
                        styled.child(caption)
                    }
                }
                (None, None) => base,
            };
            toolbar = toolbar.child(button);
            if matches!(change, Zoom(step, _) if step < 0.) {
                let zoom = view.layout(g).zoom_label();
                let scale_label = zoom_status_label(a, &zoom);
                let weak = cx.weak_entity();
                // Keep Role::Status so Linux AT-SPI and Windows UIA status probes
                // continue matching `photo-scale` while allowing click to open
                // the zoom presets popover.
                let scale_btn = div()
                    .id(&frame.buttons[6])
                    .track_focus(&frame.buttons[6])
                    .accessibility_id("photo-scale")
                    .role(Role::Status)
                    .aria_label(scale_label)
                    .aria_expanded(self.photo.zoom_menu)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.photo.zoom_menu = !view.photo.zoom_menu;
                        cx.notify();
                    }))
                    .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                        let _ = weak.update(cx, |view, cx| {
                            view.photo.zoom_menu = !view.photo.zoom_menu;
                            cx.notify();
                        });
                    })
                    .flex_none()
                    .min_w(px(scale_min_w))
                    .h(t.icon_hit)
                    .px(px(4.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(t.r_sm)
                    .cursor_pointer()
                    .bg(if self.photo.zoom_menu {
                        t.selected
                    } else {
                        gpui::rgba(0)
                    })
                    .hover(move |s| s.bg(t.hover))
                    .font_family(t.font_mono)
                    .text_size(t.text_sm)
                    .text_color(if self.photo.zoom_menu {
                        t.accent
                    } else {
                        t.text_muted
                    })
                    .whitespace_nowrap()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, _, window, cx| {
                            view.photo.zoom_menu = false;
                            view.change_photo(id, Fit, window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .tooltip(kit::tooltip_view(
                        t,
                        a.label(
                            "缩放预设 · 右键适应窗口",
                            "Zoom presets · right-click to fit",
                        ),
                        None,
                    ))
                    .child(zoom);
                toolbar = toolbar.child(scale_btn);
            }
        }
        for (btn_id, glyph, label, cmd, action, focus) in [
            (
                "photo-rotate-cw",
                Glyph::Rotate,
                a.label("顺时针旋转 90°", "Rotate 90° CW"),
                Command::RotateCw,
                VideoAction::RotateClockwise,
                &frame.buttons[7],
            ),
            (
                "photo-flip-h",
                Glyph::FlipH,
                a.label("水平镜像翻转", "Flip horizontally"),
                Command::ToggleHflip,
                VideoAction::FlipHorizontal,
                &frame.buttons[8],
            ),
        ] {
            let btn = command_button(btn_id, label, focus, cx, move |view, _, cx| {
                if view.photo_current(id) {
                    view.perform(Action::Video(action), cx);
                }
            })
            .tooltip(kit::tooltip_view(t, label, self.key_hint(cmd)));
            toolbar = toolbar.child(
                kit::style_icon_button(btn, glyph, false, false, false, t)
                    .h(t.icon_hit)
                    .min_w(t.icon_hit),
            );
        }
        if self.slideshow_available() {
            let active = self.gallery.slideshow_active();
            let (label, glyph) = if active {
                (a.label("停止幻灯片", "Stop slideshow"), Glyph::Pause)
            } else {
                (a.label("播放幻灯片", "Start slideshow"), Glyph::Play)
            };
            let btn = command_button(
                "photo-slideshow-toggle",
                label,
                &frame.buttons[9],
                cx,
                move |view, window, cx| {
                    if view.gallery.slideshow_active() {
                        view.stop_slideshow(window, cx);
                    } else {
                        view.slideshow_command(false, window, cx);
                    }
                },
            )
            .aria_toggled(active.into())
            .tooltip(kit::tooltip_view(t, label, None));
            toolbar = toolbar.child(
                kit::style_icon_button(btn, glyph, false, active, false, t)
                    .h(t.icon_hit)
                    .min_w(t.icon_hit),
            );
        }
        if self.filmstrip_available() {
            let grid_on = self.photo_grid_open();
            let grid_label = if grid_on {
                a.label("关闭照片网格", "Close photo grid")
            } else {
                a.label("照片网格", "Photo grid")
            };
            let grid_ink = if grid_on { t.accent } else { t.text_dim };
            let grid_icon = div()
                .size(px(12.))
                .flex()
                .flex_col()
                .justify_between()
                .children([0, 1].map(|_| {
                    div()
                        .flex()
                        .justify_between()
                        .child(div().size(px(5.)).bg(grid_ink))
                        .child(div().size(px(5.)).bg(grid_ink))
                }));
            let grid_btn = command_button(
                "photo-grid-toggle",
                grid_label,
                &frame.buttons[10],
                cx,
                |view, window, cx| view.toggle_photo_grid(window, cx),
            )
            .aria_toggled(grid_on.into())
            .flex_none()
            .h(t.icon_hit)
            .min_w(t.icon_hit)
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.r_sm)
            .cursor_pointer()
            .bg(if grid_on { t.selected } else { gpui::rgba(0) })
            .hover(move |s| s.bg(t.hover))
            .tooltip(kit::tooltip_view(t, grid_label, None))
            .child(grid_icon);
            toolbar = toolbar.child(grid_btn);

            let strip_on = self.filmstrip_open();
            let label = if strip_on {
                a.label("隐藏缩略图条", "Hide filmstrip")
            } else {
                a.label("显示缩略图条", "Show filmstrip")
            };
            let btn = command_button(
                "photo-filmstrip-toggle",
                label,
                &frame.buttons[11],
                cx,
                |view, window, cx| view.toggle_filmstrip(window, cx),
            )
            .aria_toggled(strip_on.into())
            .tooltip(kit::tooltip_view(
                t,
                label,
                self.key_hint(Command::ToggleFilmstrip),
            ));
            toolbar = toolbar.child(
                kit::style_icon_button(btn, Glyph::Filmstrip, false, false, false, t)
                    .h(t.icon_hit)
                    .min_w(t.icon_hit),
            );
        }
        toolbar.child(dock_sep(t))
    }
}

fn photo_aria_label(
    a: super::kit::Appearance,
    [w, h]: [u32; 2],
    sensor: Option<iris_media::EmbeddedSensor>,
) -> String {
    if let Some(sensor) = sensor {
        let (sensor_w, sensor_h) = sensor.size;
        let format = sensor.format.label();
        if a.english() {
            format!("{format} embedded preview, {w} × {h} px, sensor {sensor_w} × {sensor_h} px")
        } else {
            format!("{format} 内嵌预览，{w} × {h} 像素，传感器 {sensor_w} × {sensor_h} 像素")
        }
    } else if a.english() {
        format!("Image, {w} × {h} px")
    } else {
        format!("图片，{w} × {h} 像素")
    }
}

fn zoom_status_label(a: super::kit::Appearance, zoom: &str) -> String {
    if a.english() {
        format!("Zoom {zoom}")
    } else {
        format!("缩放比例 {zoom}")
    }
}

fn pinch_zoom_stops(delta: f32) -> f64 {
    if !delta.is_finite() {
        return 0.0;
    }
    (1. + f64::from(delta)).max(0.05).log2()
}

fn embedded_preview_labels(
    a: super::kit::Appearance,
    [w, h]: [u32; 2],
    format: iris_media::RawFormat,
) -> (String, String) {
    let format = format.label();
    if a.english() {
        (
            format!("{format} embedded preview {w} × {h} px"),
            format!("Embedded preview {w} × {h}"),
        )
    } else {
        (
            format!("{format} 内嵌预览 {w} × {h} 像素"),
            format!("内嵌预览 {w} × {h}"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::kit::Appearance;

    #[test]
    fn photo_labels_preserve_default_chinese_and_provide_english() {
        use iris_media::{EmbeddedSensor, RawFormat};
        let zh = Appearance::default();
        let en = Appearance::default().with_english(true);
        let dng = EmbeddedSensor {
            format: RawFormat::Dng,
            size: (256, 384),
        };

        assert_eq!(
            photo_aria_label(zh, [4096, 3072], None),
            "图片，4096 × 3072 像素"
        );
        assert_eq!(
            photo_aria_label(en, [4096, 3072], None),
            "Image, 4096 × 3072 px"
        );
        assert_eq!(
            photo_aria_label(zh, [128, 192], Some(dng)),
            "DNG 内嵌预览，128 × 192 像素，传感器 256 × 384 像素"
        );
        assert_eq!(
            photo_aria_label(en, [128, 192], Some(dng)),
            "DNG embedded preview, 128 × 192 px, sensor 256 × 384 px"
        );
        assert_eq!(zoom_status_label(zh, "100%"), "缩放比例 100%");
        assert_eq!(zoom_status_label(en, "100%"), "Zoom 100%");
        assert_eq!(
            embedded_preview_labels(zh, [128, 192], dng.format),
            (
                "DNG 内嵌预览 128 × 192 像素".into(),
                "内嵌预览 128 × 192".into()
            )
        );
        assert_eq!(
            embedded_preview_labels(en, [128, 192], dng.format),
            (
                "DNG embedded preview 128 × 192 px".into(),
                "Embedded preview 128 × 192".into()
            )
        );
        for format in [RawFormat::Nef, RawFormat::Arw, RawFormat::Cr2] {
            let sensor = EmbeddedSensor { format, ..dng };
            for language in [zh, en] {
                assert!(
                    photo_aria_label(language, [128, 192], Some(sensor))
                        .starts_with(format.label())
                );
                assert!(
                    embedded_preview_labels(language, [128, 192], format)
                        .0
                        .starts_with(format.label())
                );
            }
        }
    }

    #[test]
    fn pinch_zoom_stops_clamps_extreme_outward_pinch_and_non_finite_delta() {
        assert_eq!(pinch_zoom_stops(0.0), 0.0);
        assert!((pinch_zoom_stops(1.0) - 1.0).abs() < 1e-9);
        assert!(pinch_zoom_stops(-1.0).is_finite());
        assert!(pinch_zoom_stops(-2.5).is_finite());
        assert_eq!(pinch_zoom_stops(-1.0), pinch_zoom_stops(-2.5));
        assert_eq!(pinch_zoom_stops(f32::NAN), 0.0);
        assert_eq!(pinch_zoom_stops(f32::NEG_INFINITY), 0.0);
        assert_eq!(pinch_zoom_stops(f32::INFINITY), 0.0);
    }
}
