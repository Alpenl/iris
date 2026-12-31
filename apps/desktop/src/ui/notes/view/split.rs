//! The text, and the formatted note beside it.
use super::{NotesView, strip::strip_h};
use crate::ui::{kit, kit::Glyph, window_drag};
use gpui::{
    AnyElement, App, Context, CursorStyle, DragMoveEvent, EmptyView, KeyDownEvent, MouseButton,
    Orientation, Role, Window, div, prelude::*, px, relative,
};
use std::rc::Rc;

type Open = Rc<dyn Fn(&str, &mut Window, &mut App)>;

const STEP: f32 = 0.05;

/// The bar between the two halves while it is being pulled.
struct Divider;

/// Neither half may be squeezed until it cannot be read.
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
        let a = self.appearance;
        let t = a.tokens();
        // Beside a player there is no room for two columns.
        let stacked = self.docked;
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
        let share = relative(self.ratio);
        let grip_focus = super::strip::focus(window, "notes-divider", cx);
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
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                let step = match event.keystroke.key.as_str() {
                    "left" | "up" => -STEP,
                    "right" | "down" => STEP,
                    _ => return,
                };
                view.ratio = ratio(view.ratio + step);
                cx.stop_propagation();
                cx.notify();
            }));
        let weak = cx.weak_entity();
        let open: Open = Rc::new(move |target, _, cx| {
            let _ = weak.update(cx, |view, cx| view.follow(target, cx));
        });
        let close = self.icon(
            "notes-preview-close",
            Glyph::Close,
            a.label("关闭预览", "Close the preview"),
            window,
            cx,
            |view, _, cx| view.set_split(false, cx),
        );
        let title = self.title(tab);
        let title = if a.english() {
            format!("Preview: {title}")
        } else {
            format!("预览：{title}")
        };
        let preview = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .h(strip_h(t))
                    .pl(t.sp_3)
                    .pr(t.sp_1)
                    .flex()
                    .items_center()
                    .gap(t.sp_1)
                    .border_b_1()
                    .border_color(t.line)
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(kit::ellipsis_text(title).flex_1())
                    .child(close),
            )
            .child(
                div()
                    // Each note keeps its own place.
                    .id(("notes-preview", tab.id))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(t.sp_4)
                    .py(t.sp_3)
                    .child(self.page.render(&self.pictures.ready, t, a.english(), open)),
            );
        body.on_drag_move::<Divider>(cx.listener(
            move |view, event: &DragMoveEvent<Divider>, _, cx| {
                let (at, bounds) = (event.event.position, event.bounds);
                view.ratio = ratio(if view.docked {
                    (at.y - bounds.top()) / bounds.size.height
                } else {
                    (at.x - bounds.left()) / bounds.size.width
                });
                cx.notify();
            },
        ))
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
