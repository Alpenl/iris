//! Notes beside the player: their width, the grip and keeping input apart.
use super::super::NotesView;
use crate::ui::{Desktop, kit};
use accesskit::ActionData;
use gpui::{
    AccessibleAction, Context, CursorStyle, Div, Entity, FocusHandle, MouseButton, MouseDownEvent,
    MouseMoveEvent, Orientation, Role, Stateful, Window, div, prelude::*, px,
};

const DEFAULT: f32 = 440.;
const MIN: f32 = 320.;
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Width {
    wanted: f32,
    drag: Option<(f32, f32)>,
}

impl Default for Width {
    fn default() -> Self {
        Self {
            wanted: DEFAULT,
            drag: None,
        }
    }
}

impl Width {
    pub fn within(self, window: f32) -> Option<f32> {
        let most = (window * 0.5).floor();
        (most >= MIN).then(|| self.wanted.clamp(MIN, most))
    }

    fn set(&mut self, wanted: f32, window: f32) {
        if wanted.is_finite()
            && let Some(w) = (Self { wanted, drag: None }).within(window)
        {
            self.wanted = w;
        }
    }

    fn begin(&mut self, pointer: f32, window: f32) {
        self.drag = self.within(window).map(|w| (pointer, w));
    }

    pub fn cancel_drag(&mut self) {
        self.drag = None;
    }

    fn drag(&mut self, pointer: f32, window: f32) {
        if let Some((from, width)) = self.drag {
            self.set(width + from - pointer, window);
        }
    }
}

fn full_width(window: &Window) -> f32 {
    window.viewport_size().width.into()
}

impl Desktop {
    pub(in crate::ui) fn notes_width(&self, window: &Window) -> f32 {
        self.notes
            .panel
            .is_some()
            .then(|| self.notes.width.within(full_width(window)))
            .flatten()
            .unwrap_or_default()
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

    pub(in crate::ui) fn notes_panel(
        &self,
        a: kit::Appearance,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let panel = self.notes.panel.as_ref()?;
        let width = self.notes.width.within(full_width(window))?;
        let t = a.tokens();
        Some(
            div()
                .id("notes-panel")
                .accessibility_id("notes-panel")
                .role(Role::Group)
                .aria_label(a.label("笔记", "Notes"))
                .track_focus(&panel.focus)
                .relative()
                .flex_none()
                .w(px(width))
                .h_full()
                .overflow_hidden()
                .bg(t.bg)
                .border_l_1()
                .border_color(t.line)
                .occlude()
                .on_any_mouse_down(|_, _, cx| {
                    crate::ui::window_drag::keep_press();
                    cx.stop_propagation();
                })
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(panel.view.clone())
                .child(self.notes_grip(panel, width, a, window, cx)),
        )
    }

    fn resize_notes(&mut self, wanted: f32, window: &Window, cx: &mut Context<Self>) {
        self.notes.width.set(wanted, full_width(window));
        cx.notify();
    }

    fn notes_grip(
        &self,
        panel: &Panel,
        width: f32,
        a: kit::Appearance,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let (t, dragging) = (a.tokens(), self.notes.width.drag.is_some());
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
            .aria_numeric_value(f64::from(width))
            .aria_min_numeric_value(f64::from(MIN))
            .aria_max_numeric_value(f64::from((full_width(window) * 0.5).floor()))
            .aria_numeric_value_step(f64::from(STEP))
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(5.))
            .occlude()
            .cursor(CursorStyle::ResizeLeftRight)
            .when(dragging, |el| el.bg(t.accent_tint))
            .when(!dragging, |el| el.hover(move |el| el.bg(t.line_strong)))
            .focus_visible(move |el| el.bg(t.accent))
            .on_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, w, cx| {
                if e.keystroke.modifiers.modified() {
                    return;
                }
                let wanted = match e.keystroke.key.as_str() {
                    "home" => DEFAULT,
                    "left" | "up" => v.notes_width(w) + STEP,
                    "right" | "down" => v.notes_width(w) - STEP,
                    _ => return,
                };
                v.resize_notes(wanted, w, cx);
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
                        v.notes.width = Width::default();
                    } else {
                        v.notes.width.begin(e.position.x.into(), full_width(w));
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
                _ = weak.update(cx, |v, cx| {
                    let wanted = match (action, value) {
                        (AccessibleAction::Increment, _) => v.notes_width(w) + STEP,
                        (AccessibleAction::Decrement, _) => v.notes_width(w) - STEP,
                        (AccessibleAction::SetValue, Some(ActionData::NumericValue(n))) => {
                            *n as f32
                        }
                        _ => return,
                    };
                    v.resize_notes(wanted, w, cx);
                });
            });
        }
        grip
    }

    pub(in crate::ui) fn notes_drag_layer(&self, cx: &Context<Self>) -> Option<Div> {
        self.notes.panel.as_ref()?;
        self.notes.width.drag?;
        let finish =
            |v: &mut Self, _: &gpui::MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
                v.notes.width.drag = None;
                cx.notify();
            };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .cursor(CursorStyle::ResizeLeftRight)
                .on_mouse_move(cx.listener(|v, e: &MouseMoveEvent, w, cx| {
                    if e.dragging() {
                        v.notes.width.drag(e.position.x.into(), full_width(w));
                    } else {
                        v.notes.width.drag = None;
                    }
                    cx.notify();
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(finish))
                .on_mouse_up_out(MouseButton::Left, cx.listener(finish)),
        )
    }

    pub(in crate::ui) fn notes_no_room(&self, a: kit::Appearance, window: &Window) -> Option<Div> {
        let panel = self.notes.panel.as_ref()?;
        if self.notes.width.within(full_width(window)).is_some() {
            return None;
        }
        let (t, view) = (a.tokens(), panel.view.downgrade());
        Some(
            div()
                .absolute()
                .top(t.sp_3)
                .right(t.sp_3)
                .occlude()
                .flex()
                .items_center()
                .gap(t.sp_2)
                .p(t.sp_2)
                .rounded(t.r_md)
                .bg(t.surface_raised)
                .border_1()
                .border_color(t.line_strong)
                .shadow(t.popover_shadow())
                .text_size(t.text_sm)
                .text_color(t.text)
                .child(a.label("窗口太窄，放不下笔记", "Too narrow for notes"))
                .child(
                    kit::Button::secondary(
                        "notes-pop-out",
                        a.label("单独打开", "Open in a window"),
                        t,
                    )
                    .accessibility_id("notes-pop-out")
                    .on_press(move |_, cx| {
                        _ = view.update(cx, |_, cx| cx.emit(crate::ui::notes::NotesEvent::PopOut))
                    }),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_stays_between_the_minimum_and_half_the_window() {
        let mut width = Width::default();
        assert_eq!(width.within(1280.), Some(440.));
        assert_eq!(width.within(800.), Some(400.));
        assert_eq!(width.within(640.), Some(320.));
        assert_eq!(width.within(639.), None);
        assert_eq!(width.within(1280.), Some(440.));

        width.begin(840., 1280.);
        width.drag(700., 1280.);
        assert_eq!(width.within(1280.), Some(580.));
        width.drag(0., 1280.);
        assert_eq!(width.within(1280.), Some(640.));
        width.drag(1270., 1280.);
        assert_eq!(width.within(1280.), Some(320.));
        width.set(f32::NAN, 1280.);
        assert_eq!(width.within(1280.), Some(320.));
    }
}
