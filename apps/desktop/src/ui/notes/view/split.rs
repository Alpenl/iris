//! The text, and the formatted note beside it.
use super::{
    NotesView,
    strip::{focus, hrow, strip_h, vcol},
};
use crate::ui::{kit, kit::Glyph, window_drag};
use gpui::{
    AnyElement, Context, CursorStyle, DragMoveEvent, EmptyView, KeyDownEvent, MouseButton,
    Orientation, Role, Window, div, prelude::*, px, relative,
};
use std::rc::Rc;

const STEP: f32 = 0.05;

struct Divider;

pub(super) fn ratio(at: f32) -> f32 {
    if at.is_finite() {
        at.clamp(0.25, 0.75)
    } else {
        0.5
    }
}

impl NotesView {
    pub(super) fn render_body(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.active() else {
            return div().into_any_element();
        };
        let (a, stacked) = (self.appearance, self.docked);
        let t = a.tokens();
        let text = div()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(tab.editor.clone());
        let body = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .when(stacked, |v| v.flex_col());
        if !self.split {
            return body.child(text.flex_1().h_full()).into_any_element();
        }
        let (share, grip_focus) = (relative(self.ratio), focus(window, "notes-divider", cx));
        let grip = div()
            .id("notes-divider")
            .accessibility_id("notes-divider")
            .track_focus(&grip_focus)
            .role(Role::Slider)
            .aria_label(a.label("编辑和预览的分界", "Divider between text and preview"))
            .aria_orientation(if stacked {
                Orientation::Vertical
            } else {
                Orientation::Horizontal
            })
            .aria_numeric_value(f64::from(self.ratio * 100.))
            .aria_min_numeric_value(25.)
            .aria_max_numeric_value(75.)
            .flex_none()
            .map(|v| {
                if stacked {
                    v.w_full().h(px(5.)).border_t_1()
                } else {
                    v.h_full().w(px(5.)).border_l_1()
                }
            })
            .border_color(t.line)
            .cursor(if stacked {
                CursorStyle::ResizeUpDown
            } else {
                CursorStyle::ResizeLeftRight
            })
            .hover(|v| v.bg(t.line_strong))
            .focus_visible(|v| v.bg(t.accent))
            .on_mouse_down(MouseButton::Left, |_, _, _| window_drag::keep_press())
            .on_drag(Divider, |_, _, _, cx| cx.new(|_| EmptyView))
            .on_key_down(cx.listener(|view, e: &KeyDownEvent, _, cx| {
                if e.keystroke.modifiers.modified() {
                    return;
                }
                let next = match e.keystroke.key.as_str() {
                    "home" => 0.5,
                    "left" | "up" => view.ratio - STEP,
                    "right" | "down" => view.ratio + STEP,
                    _ => return,
                };
                view.ratio = ratio(next);
                cx.stop_propagation();
                cx.notify();
            }));
        let weak = cx.weak_entity();
        let preview = vcol()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                hrow()
                    .flex_none()
                    .h(strip_h(t))
                    .pl(t.sp_3)
                    .pr(t.sp_1)
                    .gap(t.sp_1)
                    .border_b_1()
                    .border_color(t.line)
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(
                        kit::ellipsis_text(format!(
                            "{}{}",
                            a.label("预览：", "Preview: "),
                            self.title(tab)
                        ))
                        .flex_1(),
                    )
                    .child(self.icon(
                        "notes-preview-close",
                        Glyph::Close,
                        ("关闭预览", "Close the preview"),
                        window,
                        cx,
                        |v, _, cx| v.set_split(false, cx),
                    )),
            )
            .child(
                div()
                    .id(("notes-preview", tab.id))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(t.sp_4)
                    .py(t.sp_3)
                    .child(self.pictures.page.render(
                        &self.pictures.ready,
                        t,
                        a.english(),
                        Rc::new(move |target, _, cx| {
                            _ = weak.update(cx, |v, cx| v.follow(target, cx))
                        }),
                    )),
            );
        body.on_drag_move::<Divider>(cx.listener(|view, e: &DragMoveEvent<Divider>, _, cx| {
            let (at, b) = (e.event.position, e.bounds);
            view.ratio = ratio(if view.docked {
                (at.y - b.top()) / b.size.height
            } else {
                (at.x - b.left()) / b.size.width
            });
            cx.notify();
        }))
        .child(text.flex_none().map(|v| {
            if stacked {
                v.w_full().h(share)
            } else {
                v.h_full().w(share)
            }
        }))
        .child(grip)
        .child(preview)
        .into_any_element()
    }
}
