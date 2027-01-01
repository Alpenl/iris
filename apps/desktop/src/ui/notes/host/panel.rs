//! Notes beside the player: the panel, its grip and keeping input apart.
use super::super::NotesView;
use crate::ui::{
    Desktop, kit,
    sides::{CARD_EDGE, Form, Seat, TOOLS},
};
use accesskit::ActionData;
use gpui::{
    AccessibleAction, Context, CursorStyle, Div, Entity, FocusHandle, MouseButton, MouseDownEvent,
    MouseMoveEvent, Orientation, Role, Stateful, Window, div, prelude::*, px,
};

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

    pub(in crate::ui) fn notes_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.notes
            .panel
            .as_ref()
            .is_some_and(|p| p.focus.contains_focused(window, cx))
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
                .on_any_mouse_down(|_, _, cx| {
                    crate::ui::window_drag::keep_press();
                    cx.stop_propagation();
                })
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(panel.view.clone())
                .child(self.notes_grip(panel, seat, a, cx)),
        )
    }

    fn set_notes_width(
        &mut self,
        window: &Window,
        delta: Option<f32>,
        exact: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        if let Some(seat) = self.notes_seat(window) {
            match (delta, exact) {
                (Some(d), _) => self.notes.width.set(seat.width + d, seat),
                (_, Some(w)) => self.notes.width.set(w, seat),
                _ => self.notes.width.auto(),
            }
            cx.notify();
        }
    }

    fn notes_grip(
        &self,
        panel: &Panel,
        seat: Seat,
        a: kit::Appearance,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let (t, dragging, right) = (
            a.tokens(),
            self.notes.width.resizing(),
            self.gallery.on_right(TOOLS),
        );
        let desc = a.label(
            "用方向键调整，按 Home 或双击恢复默认宽度。",
            "Use arrow keys to resize. Press Home or double-click to reset.",
        );
        let mut grip = div()
            .id("notes-width")
            .track_focus(&panel.grip)
            .accessibility_id("notes-width")
            .role(Role::Slider)
            .aria_label(a.label("笔记宽度", "Notes width"))
            .aria_description(desc)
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
            .on_key_down(cx.listener(move |v, e: &gpui::KeyDownEvent, w, cx| {
                if e.keystroke.modifiers.modified() {
                    return;
                }
                let delta = match (e.keystroke.key.as_str(), right) {
                    ("home", _) => None,
                    ("up", _) | ("left", true) | ("right", false) => Some(STEP),
                    ("down", _) | ("right", true) | ("left", false) => Some(-STEP),
                    _ => return,
                };
                v.set_notes_width(w, delta, None, cx);
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, e: &MouseDownEvent, w, cx| {
                    crate::ui::window_drag::keep_press();
                    if let Some(panel) = &v.notes.panel {
                        w.focus(&panel.grip, cx);
                    }
                    if e.click_count == 2 {
                        v.notes.width.auto();
                    } else if let Some(seat) = v.notes_seat(w) {
                        v.notes.width.begin(e.position.x.into(), seat);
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
            grip = grip.on_a11y_action(action, move |value, w, cx| {
                _ = weak.update(cx, |v, cx| match (action, value) {
                    (AccessibleAction::Increment, _) => v.set_notes_width(w, Some(STEP), None, cx),
                    (AccessibleAction::Decrement, _) => v.set_notes_width(w, Some(-STEP), None, cx),
                    (AccessibleAction::SetValue, Some(ActionData::NumericValue(n))) => {
                        v.set_notes_width(w, None, Some(*n as f32), cx)
                    }
                    _ => {}
                });
            });
        }
        grip
    }

    pub(in crate::ui) fn notes_drag_layer(&self, cx: &Context<Self>) -> Option<Div> {
        self.notes.panel.as_ref()?;
        if !self.notes.width.resizing() {
            return None;
        }
        let finish =
            |v: &mut Self, _: &gpui::MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
                v.notes.width.finish();
                cx.notify();
            };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .cursor(CursorStyle::ResizeLeftRight)
                .on_mouse_move(cx.listener(|v, e: &MouseMoveEvent, _, cx| {
                    if e.dragging() {
                        let right = v.gallery.on_right(TOOLS);
                        v.notes.width.drag(e.position.x.into(), right);
                    } else {
                        v.notes.width.finish();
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
        let button = kit::command_button("notes", label, &self.notes_focus, cx, |v, w, cx| {
            v.open_notes(w, cx)
        })
        .aria_expanded(open)
        .on_a11y_action(action, move |_, w, cx| {
            _ = weak.update(cx, |v, cx| v.open_notes(w, cx))
        });
        kit::style_title_button(button, kit::Glyph::Notes, open, t)
            .tooltip(kit::tooltip_view(t, label, None))
    }
}
