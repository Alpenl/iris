//! The area on screen: its halves, the row of tabs and what resizes it.
use super::{
    Desktop, Tab,
    layout::{LOWER, UPPER, fitting},
};
use crate::ui::{
    controls::command_button,
    kit::{self, Button, Glyph, ThemeTokens},
    sides::{CARD_EDGE, Form, Seat, TOOLS},
    window_drag,
};
use accesskit::ActionData;
use gpui::{
    AccessibleAction, AnyElement, Context, CursorStyle, Div, DragMoveEvent, EntityId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Orientation, Pixels, Render, Role, SharedString,
    Stateful, TextRun, Window, div, prelude::*, px, relative,
};

const STEP: f32 = 16.;
const ROW: f32 = 34.;
const GAP: f32 = 12.;
const DOT: f32 = 6.;
/// Neither half gets smaller than this while the other has room to give.
const HALF: f32 = 140.;

/// The tab under the pointer.
#[derive(Clone)]
struct Carried {
    owner: EntityId,
    tab: Tab,
    name: SharedString,
    t: ThemeTokens,
}

impl Render for Carried {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let t = self.t;
        div()
            .px(px(10.))
            .py(px(5.))
            .rounded(t.r_md)
            .border_1()
            .border_color(t.line_strong)
            .bg(t.overlay)
            .shadow(t.elevation_shadow())
            .font_family(t.font_ui)
            .text_size(t.text_md)
            .text_color(t.text)
            .child(self.name.clone())
    }
}

pub(super) fn dot(t: ThemeTokens) -> Div {
    div().flex_none().size(px(DOT)).rounded_full().bg(t.accent)
}

fn share(upper: f32, height: f32) -> f32 {
    let least = (HALF / height.max(1.)).min(0.5);
    (upper / height.max(1.)).clamp(least, 1. - least)
}

impl Desktop {
    pub(in crate::ui) fn tools_button(&self, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let open = self.gallery.seats(window)[TOOLS].is_some();
        let label = self.gallery.side_name(TOOLS, a);
        let news = self.tools.layout.any_news();
        let action = if open {
            AccessibleAction::Collapse
        } else {
            AccessibleAction::Expand
        };
        let glyph = if self.gallery.on_right(TOOLS) {
            Glyph::PanelRight
        } else {
            Glyph::PanelLeft
        };
        let weak = cx.weak_entity();
        let button = command_button(
            "tools",
            label,
            &self.tools.trigger,
            cx,
            |view, window, cx| view.toggle_tools(window, cx),
        )
        .aria_expanded(open)
        .when(news, |el| {
            el.aria_description(a.label("有新内容", "Something new"))
        })
        .on_a11y_action(action, move |_, window, cx| {
            _ = weak.update(cx, |view, cx| view.toggle_tools(window, cx));
        });
        kit::style_title_button(button, glyph, open, t)
            .relative()
            .when(news, |el| {
                el.child(dot(t).absolute().top(px(4.)).right(px(4.)))
            })
            .tooltip(kit::tooltip_view(t, label, None))
    }

    /// On a picture without a frame the area is a card that leaves its edges
    /// free. Elsewhere it runs along the side of the window.
    pub(in crate::ui) fn tools_panel(
        &self,
        seat: Seat,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let right = self.gallery.on_right(TOOLS);
        let over = seat.form == Form::Over;
        let card = over && self.gallery.unframed(window);
        let edge = if card { CARD_EDGE } else { 0. };
        let split = self.tools.layout.split();
        let owner = cx.entity_id();
        let frame = self.tools.frame.clone();
        let upper = self.tools_half(UPPER, seat.width, a, window, cx);
        let halves = div()
            .size_full()
            .flex()
            .flex_col()
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(first) = bounds.first() {
                    frame.set(bounds.iter().fold(*first, |all, part| all.union(part)));
                }
            })
            .map(|el| {
                if split {
                    el.child(upper.flex_none().h(relative(self.tools.share)))
                        .child(
                            self.tools_half(LOWER, seat.width, a, window, cx)
                                .flex_1()
                                .border_t_1()
                                .border_color(t.line),
                        )
                } else {
                    el.child(upper.flex_1())
                }
            });
        div()
            .id("tools-panel")
            .accessibility_id("tools-panel")
            .role(Role::Group)
            .aria_label(self.gallery.side_name(TOOLS, a))
            .track_focus(&self.tools.focus)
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
                window_drag::keep_press();
                cx.stop_propagation();
            })
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_drag_move(cx.listener(move |view, e: &DragMoveEvent<Carried>, _, cx| {
                let carried = e.drag(cx);
                let half = (carried.owner == owner && e.bounds.contains(&e.event.position))
                    .then(|| {
                        let share = if view.tools.layout.split() {
                            view.tools.share
                        } else {
                            0.5
                        };
                        let middle = e.bounds.top() + e.bounds.size.height * share;
                        if e.event.position.y < middle {
                            UPPER
                        } else {
                            LOWER
                        }
                    })
                    .filter(|half| view.tools.layout.takes(&carried.tab, *half));
                if view.tools.drop != half {
                    view.tools.drop = half;
                    cx.notify();
                }
            }))
            .child(halves)
            .when(split, |el| el.child(self.tools_divider(a, cx)))
            .child(self.tools_grip(seat, a, cx))
            .when_some(
                self.tools.drop.filter(|_| cx.has_active_drag()),
                |el, half| el.child(self.tools_target(half, a, cx)),
            )
    }

    /// Where the dragged tab would go.
    fn tools_target(&self, half: usize, a: kit::Appearance, cx: &Context<Self>) -> Div {
        let t = a.tokens();
        let edge = if self.tools.layout.split() {
            self.tools.share
        } else {
            0.5
        };
        let (top, height, label) = if half == UPPER {
            (0., edge, a.label("放在上半部分", "Move to the top"))
        } else {
            (
                edge,
                1. - edge,
                a.label("放在下半部分", "Move to the bottom"),
            )
        };
        div()
            .absolute()
            .inset_0()
            .on_drop(cx.listener(move |view, carried: &Carried, _, cx| {
                view.tools.drop = None;
                if carried.owner == cx.entity_id() {
                    view.tools.layout.place(&carried.tab, half);
                }
                cx.notify();
            }))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(relative(top))
                    .h(relative(height))
                    .p(px(6.))
                    .child(
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(t.r_lg)
                            .border_1()
                            .border_color(t.accent)
                            .bg(t.accent_tint)
                            .child(
                                div()
                                    .px(px(10.))
                                    .py(px(5.))
                                    .rounded(t.r_md)
                                    .bg(t.overlay)
                                    .text_size(t.text_md)
                                    .text_color(t.text)
                                    .child(label),
                            ),
                    ),
            )
    }

    fn tools_half(
        &self,
        half: usize,
        width: f32,
        a: kit::Appearance,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let shown = self.tools.layout.shown(half);
        let body = shown.and_then(|tab| match tab {
            Tab::Notes => self.notes_body(),
            Tab::Script(key) => self.script_panel_body(key, cx),
        });
        div()
            .w_full()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(self.tools_tabs(half, width, a, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .children(body),
            )
    }

    fn tools_tabs(
        &self,
        half: usize,
        width: f32,
        a: kit::Appearance,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let t = a.tokens();
        let scale = t.ui_scale.max(1.);
        let shown = self.tools.layout.shown(half);
        let mut tabs: Vec<_> = self
            .tools
            .layout
            .group(half)
            .into_iter()
            .map(|tab| (self.tab_name(&tab, a), tab))
            .collect();
        let widths: Vec<f32> = tabs
            .iter()
            .map(|(name, tab)| {
                let dot = if self.tools.layout.news(tab) {
                    DOT + 5.
                } else {
                    0.
                };
                f32::from(text_width(name, t.text_md, window)) + 8. + dot
            })
            .collect();
        // Padding at both ends and the button that opens a window.
        let room = width - 18. - 30. * scale;
        let fit = fitting(&widths, GAP, room, 28. * scale);
        // The tab in view always has its place in the row.
        if let Some(at) = tabs.iter().position(|(_, tab)| Some(tab) == shown)
            && at >= fit
        {
            let chosen = tabs.remove(at);
            tabs.insert(fit - 1, chosen);
        }
        let hidden: Vec<Tab> = tabs.drain(fit..).map(|(_, tab)| tab).collect();
        let anchor = self.tools.anchors[half].clone();
        let more = (!hidden.is_empty()).then(|| {
            let label = a.label("更多面板", "More panels");
            let news = hidden.iter().any(|tab| self.tools.layout.news(tab));
            let open = self.tools.menu.as_ref().is_some_and(|m| m.half == half);
            let button = command_button(
                ["tools-more", "tools-more-lower"][half],
                label,
                &self.tools.more[half],
                cx,
                move |view, window, cx| {
                    view.show_tools_menu(half, hidden.clone(), window, cx);
                },
            )
            .aria_expanded(open);
            let button = kit::style_icon_button(button, Glyph::More, true, open, false, t)
                .relative()
                .when(news, |el| {
                    el.child(dot(t).absolute().top(px(2.)).right(px(2.)))
                })
                .tooltip(kit::tooltip_view(t, label, None));
            div()
                .flex_none()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(bounds) = bounds.first() {
                        anchor.set(*bounds);
                    }
                })
                .child(button)
        });
        let apart = shown.cloned().map(|tab| {
            let label = a.label("单独打开", "Open in its own window");
            let id = ["tools-apart", "tools-apart-lower"][half];
            Button::compact_icon(id, Glyph::Expand, label, t)
                .accessibility_id(id)
                .focus_handle(&self.tools.away[half])
                .tooltip(kit::tooltip_view(t, label, None))
                .on_activate(cx, move |view, window, cx| view.pop_out(&tab, window, cx))
        });
        div()
            .flex_none()
            .w_full()
            .h(px(ROW * scale))
            .pl(px(10.))
            .pr(px(8.))
            .flex()
            .items_center()
            .gap(px(GAP))
            .border_b_1()
            .border_color(t.line)
            .children(
                tabs.into_iter()
                    .filter_map(|(name, tab)| self.tools_tab(name, tab, half, a, cx)),
            )
            .children(more)
            .child(div().flex_1())
            .children(apart)
    }

    fn tools_tab(
        &self,
        name: SharedString,
        tab: Tab,
        half: usize,
        a: kit::Appearance,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let t = a.tokens();
        let focus = self.tools.handles.get(&tab)?;
        let active = self.tools.layout.shown(half) == Some(&tab);
        let news = self.tools.layout.news(&tab);
        let id = match &tab {
            Tab::Notes => "tool-notes".to_owned(),
            Tab::Script(key) => format!("tool-{key}"),
        };
        let carried = Carried {
            owner: cx.entity_id(),
            tab: tab.clone(),
            name: name.clone(),
            t,
        };
        let button = command_button(id, name.clone(), focus, cx, move |view, window, cx| {
            view.choose_tab(&tab, window, cx)
        })
        .role(Role::Tab)
        .aria_selected(active)
        .when(news, |el| {
            el.aria_description(a.label("有新内容", "Something new"))
        })
        .on_drag(carried, |carried, _, _, cx| cx.new(|_| carried.clone()))
        .flex_none()
        .max_w_full()
        .h_full()
        .px(px(3.))
        .flex()
        .items_center()
        .gap(px(5.))
        .border_1()
        .border_color(gpui::rgba(0))
        .relative()
        .cursor_pointer()
        .whitespace_nowrap()
        .text_size(t.text_md)
        .text_color(if active { t.text } else { t.text_dim })
        .when(!active, |el| el.hover(move |s| s.text_color(t.text)))
        .focus_visible(move |s| s.border_color(t.accent))
        .child(kit::ellipsis_text(name))
        .when(news, |el| el.child(dot(t)))
        .when(active, |el| {
            el.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(2.))
                    .bg(t.accent),
            )
        });
        Some(button.into_any_element())
    }

    fn tools_divider(&self, a: kit::Appearance, cx: &Context<Self>) -> Stateful<Div> {
        let (t, dragging) = (a.tokens(), self.tools.sharing);
        let mut divider = div()
            .id("tools-share")
            .track_focus(&self.tools.divider)
            .accessibility_id("tools-share")
            .role(Role::Slider)
            .aria_label(a.label("上半部分高度", "Height of the top"))
            .aria_description(a.label(
                "用方向键调整，按 Home 或双击平分。",
                "Use arrow keys to resize. Press Home or double-click for equal halves.",
            ))
            .aria_orientation(Orientation::Vertical)
            .aria_numeric_value(f64::from((self.tools.share * 100.).round()))
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(100.)
            .absolute()
            .left_0()
            .right_0()
            .top(relative(self.tools.share))
            .mt(px(-2.))
            .h(px(5.))
            .occlude()
            .cursor(CursorStyle::ResizeUpDown)
            .when(dragging, |el| el.bg(t.accent_tint))
            .when(!dragging, |el| el.hover(move |el| el.bg(t.line_strong)))
            .focus_visible(move |el| el.bg(t.accent))
            .on_key_down(cx.listener(|view, e: &gpui::KeyDownEvent, _, cx| {
                if e.keystroke.modifiers.modified() {
                    return;
                }
                match e.keystroke.key.as_str() {
                    "home" => view.tools.share = 0.5,
                    "up" | "left" => view.nudge_share(-STEP),
                    "down" | "right" => view.nudge_share(STEP),
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, e: &MouseDownEvent, window, cx| {
                    window_drag::keep_press();
                    window.focus(&view.tools.divider, cx);
                    if e.click_count == 2 {
                        view.tools.share = 0.5;
                    } else {
                        view.tools.sharing = true;
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        for (action, by) in [
            (AccessibleAction::Increment, STEP),
            (AccessibleAction::Decrement, -STEP),
        ] {
            let weak = cx.weak_entity();
            divider = divider.on_a11y_action(action, move |_, _, cx| {
                _ = weak.update(cx, |view, cx| {
                    view.nudge_share(by);
                    cx.notify();
                });
            });
        }
        divider
    }

    fn nudge_share(&mut self, by: f32) {
        let height = f32::from(self.tools.frame.get().size.height);
        self.tools.share = share(self.tools.share * height + by, height);
    }

    fn tools_grip(&self, seat: Seat, a: kit::Appearance, cx: &Context<Self>) -> Stateful<Div> {
        let (t, dragging) = (a.tokens(), self.tools.width.resizing());
        let right = self.gallery.on_right(TOOLS);
        let mut grip = div()
            .id("tools-width")
            .track_focus(&self.tools.grip)
            .accessibility_id("tools-width")
            .role(Role::Slider)
            .aria_label(a.label("面板宽度", "Panel width"))
            .aria_description(a.label(
                "用方向键调整，按 Home 或双击恢复默认宽度。",
                "Use arrow keys to resize. Press Home or double-click to reset.",
            ))
            .aria_orientation(Orientation::Horizontal)
            .aria_numeric_value(f64::from(seat.width))
            .aria_min_numeric_value(f64::from(self.tools.width.minimum))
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
                cx.listener(move |view, e: &gpui::KeyDownEvent, window, cx| {
                    if e.keystroke.modifiers.modified() {
                        return;
                    }
                    let Some(seat) = view.gallery.seats(window)[TOOLS] else {
                        return;
                    };
                    let width = &mut view.tools.width;
                    match (e.keystroke.key.as_str(), right) {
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
                cx.listener(|view, e: &MouseDownEvent, window, cx| {
                    window_drag::keep_press();
                    window.focus(&view.tools.grip, cx);
                    if e.click_count == 2 {
                        view.tools.width.auto();
                    } else if let Some(seat) = view.gallery.seats(window)[TOOLS] {
                        view.tools.width.begin(e.position.x.into(), seat);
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
                _ = weak.update(cx, |view, cx| {
                    let Some(seat) = view.gallery.seats(window)[TOOLS] else {
                        return;
                    };
                    let wanted = match (action, value) {
                        (AccessibleAction::Increment, _) => seat.width + STEP,
                        (AccessibleAction::Decrement, _) => seat.width - STEP,
                        (AccessibleAction::SetValue, Some(ActionData::NumericValue(n))) => {
                            *n as f32
                        }
                        _ => return,
                    };
                    view.tools.width.set(wanted, seat);
                    cx.notify();
                });
            });
        }
        grip
    }

    /// Keeps the pointer while the width or the halves follow it.
    pub(in crate::ui) fn tools_drag_layer(&self, cx: &Context<Self>) -> Option<Div> {
        let sharing = self.tools.sharing;
        if !sharing && !self.tools.width.resizing() {
            return None;
        }
        let finish = |view: &mut Self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
            view.tools.width.finish();
            view.tools.sharing = false;
            cx.notify();
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .cursor(if sharing {
                    CursorStyle::ResizeUpDown
                } else {
                    CursorStyle::ResizeLeftRight
                })
                .on_mouse_move(cx.listener(move |view, e: &MouseMoveEvent, _, cx| {
                    if !e.dragging() {
                        view.tools.width.finish();
                        view.tools.sharing = false;
                    } else if sharing {
                        let frame = view.tools.frame.get();
                        view.tools.share = share(
                            (e.position.y - frame.top()).into(),
                            frame.size.height.into(),
                        );
                    } else {
                        let right = view.gallery.on_right(TOOLS);
                        view.tools.width.drag(e.position.x.into(), right);
                    }
                    cx.notify();
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(finish))
                .on_mouse_up_out(MouseButton::Left, cx.listener(finish)),
        )
    }
}

fn text_width(text: &SharedString, size: Pixels, window: &Window) -> Pixels {
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let system = window.text_system();
    system.shape_line(text.clone(), size, &[run], None).width
}

#[cfg(test)]
mod tests {
    use super::share;

    #[test]
    fn both_halves_keep_enough_height() {
        assert!((share(300., 600.) - 0.5).abs() < 0.001);
        assert!((share(0., 700.) - 0.2).abs() < 0.001);
        assert!((share(700., 700.) - 0.8).abs() < 0.001);
        assert!((share(10., 200.) - 0.5).abs() < 0.001);
        assert!((share(10., 0.) - 0.5).abs() < 0.001);
    }
}
