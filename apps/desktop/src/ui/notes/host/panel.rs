//! Notes beside the player: the panel, its grip and keeping input apart.
use crate::ui::{
    Desktop, kit,
    sides::{CARD_EDGE, Form, Seat, TOOLS},
};
use accesskit::ActionData;
use gpui::{
    AccessibleAction, Context, CursorStyle, Div, Entity, FocusHandle, MouseButton, MouseDownEvent,
    MouseMoveEvent, Orientation, Role, Stateful, Window, div, prelude::*, px,
};

use super::super::NotesView;

const STEP: f32 = 16.;

pub(super) struct Panel {
    pub view: Entity<NotesView>,
    pub focus: FocusHandle,
    grip: FocusHandle,
}

impl Panel {
    pub fn new(view: Entity<NotesView>, cx: &Context<Desktop>) -> Self {
        Self {
            view,
            focus: cx.focus_handle(),
            grip: cx.focus_handle().tab_index(0).tab_stop(true),
        }
    }
}

impl Desktop {
    fn notes_seat(&self, window: &Window) -> Option<Seat> {
        self.gallery.seats(window)[TOOLS]
    }

    /// Keys typed into docked notes never reach the player, except for the
    /// shortcuts that work while typing anywhere.
    pub(in crate::ui) fn notes_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.notes
            .panel
            .as_ref()
            .is_some_and(|panel| panel.focus.contains_focused(window, cx))
    }

    pub(in crate::ui) fn draw_notes_focus(&mut self, window: &Window, cx: &gpui::App) {
        self.notes.typing = self.notes_focused(window, cx);
    }

    /// On a picture without a frame the notes are a card that leaves its edges
    /// free. Elsewhere they run along the side of the window.
    pub(in crate::ui) fn notes_panel(
        &self,
        seat: Seat,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let panel = self.notes.panel.as_ref()?;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let right = self.gallery.on_right(TOOLS);
        let over = seat.form == Form::Over;
        let card = over && self.gallery.unframed(window);
        let edge = if card { CARD_EDGE } else { 0. };
        Some(
            div()
                .id("notes-panel")
                .accessibility_id("notes-panel")
                .role(Role::Group)
                .aria_label(a.label("笔记", "Notes"))
                .track_focus(&panel.focus)
                .absolute()
                .top(px(if card && self.gallery.header_side(window) == 0. {
                    edge + self.floating_header(window)
                } else {
                    edge
                }))
                .bottom(px(edge + self.panel_clearance(TOOLS, window)))
                .map(|el| {
                    if right {
                        el.right(px(edge))
                    } else {
                        el.left(px(edge))
                    }
                })
                .w(px(seat.width))
                .overflow_hidden()
                .bg(t.bg)
                .border_color(if over { t.line_strong } else { t.line })
                .map(|el| match (card, right) {
                    (true, _) => el.border_1().rounded(px(10.)),
                    (false, true) => el.border_l_1(),
                    (false, false) => el.border_r_1(),
                })
                .when(over, |el| el.shadow(t.elevation_shadow()))
                .occlude()
                // A press here must neither pull the window nor reach the player.
                .on_any_mouse_down(|_, _, cx| {
                    crate::ui::window_drag::keep_press();
                    cx.stop_propagation();
                })
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(panel.view.clone())
                .child(self.notes_grip(panel, seat, a, cx)),
        )
    }

    fn notes_grip(
        &self,
        panel: &Panel,
        seat: Seat,
        a: kit::Appearance,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let t = a.tokens();
        let right = self.gallery.on_right(TOOLS);
        let dragging = self.notes.width.resizing();
        let mut grip = div()
            .id("notes-width")
            .track_focus(&panel.grip)
            .accessibility_id("notes-width")
            .role(Role::Slider)
            .aria_label(a.label("笔记宽度", "Notes width"))
            .aria_description(a.label(
                "用方向键调整，按 Home 或双击恢复默认宽度。",
                "Use arrow keys to resize. Press Home or double-click to reset.",
            ))
            .aria_orientation(Orientation::Horizontal)
            .aria_numeric_value(f64::from(seat.width))
            .aria_min_numeric_value(f64::from(self.notes.width.minimum))
            .aria_max_numeric_value(f64::from(seat.maximum))
            .aria_numeric_value_step(f64::from(STEP))
            .absolute()
            .top_0()
            .bottom_0()
            .when(right, |el| el.left_0())
            .when(!right, |el| el.right_0())
            .w(px(5.))
            .occlude()
            .cursor(CursorStyle::ResizeLeftRight)
            .when(dragging, |el| el.bg(t.accent_tint))
            .when(!dragging, |el| el.hover(move |el| el.bg(t.line_strong)))
            .focus_visible(move |el| el.bg(t.accent))
            .on_key_down(
                cx.listener(move |view, event: &gpui::KeyDownEvent, window, cx| {
                    let stroke = &event.keystroke;
                    if stroke.modifiers.modified() {
                        return;
                    }
                    let Some(seat) = view.notes_seat(window) else {
                        return;
                    };
                    let width = &mut view.notes.width;
                    match (stroke.key.as_str(), right) {
                        ("home", _) => width.auto(),
                        ("up", _) | ("left", true) | ("right", false) => {
                            width.set(seat.width + STEP, seat);
                        }
                        ("down", _) | ("right", true) | ("left", false) => {
                            width.set(seat.width - STEP, seat);
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    crate::ui::window_drag::keep_press();
                    if let Some(panel) = &view.notes.panel {
                        window.focus(&panel.grip, cx);
                    }
                    if event.click_count == 2 {
                        view.notes.width.auto();
                    } else if let Some(seat) = view.notes_seat(window) {
                        view.notes.width.begin(event.position.x.into(), seat);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        for action in [
            AccessibleAction::Increment,
            AccessibleAction::Decrement,
            AccessibleAction::SetValue,
        ] {
            let weak = cx.weak_entity();
            grip = grip.on_a11y_action(action, move |value, window, cx| {
                let _ = weak.update(cx, |view, cx| {
                    let Some(seat) = view.notes_seat(window) else {
                        return;
                    };
                    let wanted = match (action, value) {
                        (AccessibleAction::Increment, _) => seat.width + STEP,
                        (AccessibleAction::Decrement, _) => seat.width - STEP,
                        (AccessibleAction::SetValue, Some(ActionData::NumericValue(v))) => {
                            *v as f32
                        }
                        _ => return,
                    };
                    view.notes.width.set(wanted, seat);
                    cx.notify();
                });
            });
        }
        grip
    }

    /// Follows the pointer over the whole window while the grip is held.
    pub(in crate::ui) fn notes_drag_layer(&self, cx: &Context<Self>) -> Option<Div> {
        if !self.notes.width.resizing() {
            return None;
        }
        let finish =
            |view: &mut Self, _: &gpui::MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
                view.notes.width.finish();
                cx.notify();
            };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .cursor(CursorStyle::ResizeLeftRight)
                .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                    if event.dragging() {
                        let right = view.gallery.on_right(TOOLS);
                        view.notes.width.drag(event.position.x.into(), right);
                    } else {
                        view.notes.width.finish();
                    }
                    cx.notify();
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(finish))
                .on_mouse_up_out(MouseButton::Left, cx.listener(finish)),
        )
    }

    pub(in crate::ui) fn notes_button(&self, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let open = self.notes_seat(window).is_some() || Self::notes_window_shows(cx);
        let label = a.label("笔记", "Notes");
        let action = if open {
            AccessibleAction::Collapse
        } else {
            AccessibleAction::Expand
        };
        let weak = cx.weak_entity();
        let button =
            kit::command_button("notes", label, &self.notes_focus, cx, |view, window, cx| {
                view.open_notes(window, cx)
            })
            .aria_expanded(open)
            .on_a11y_action(action, move |_, window, cx| {
                let _ = weak.update(cx, |view, cx| view.open_notes(window, cx));
            });
        kit::style_title_button(button, kit::Glyph::Notes, open, t)
            .tooltip(kit::tooltip_view(t, label, None))
    }
}
