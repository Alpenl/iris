//! The column on screen: its name, the row of tabs and the grip for its width.
use super::{Desktop, Tab, layout::fitting};
use crate::ui::{
    controls::{command_button, time_label},
    kit::{self, Button, Glyph, ThemeTokens},
    side::{self, Form, Seat},
    titlebar::drag_region,
    window_drag,
};
use accesskit::ActionData;
use gpui::{
    AccessibleAction, AnyElement, Context, CursorStyle, Div, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Orientation, Pixels, Role, SharedString, Stateful, TextRun,
    Window, div, prelude::*, px,
};

const STEP: f32 = 16.;
const ROW: f32 = 36.;
/// The same row when it leads the column.
const HOME_ROW: f32 = 48.;
const GAP: f32 = 22.;
const DOT: f32 = 6.;
/// Space for a round action and a little clearance beside it.
const ROUND_ACTION: f32 = 40.;
/// Where every line of the column starts.
pub(in crate::ui) const COLUMN_PAD: f32 = 20.;

pub(super) fn dot(t: ThemeTokens) -> Div {
    div().flex_none().size(px(DOT)).rounded_full().bg(t.accent)
}

/// The size of the line that leads the column.
fn title_size(t: ThemeTokens) -> Pixels {
    px((f32::from(t.text_lg) * 1.27).round())
}

impl Desktop {
    /// Opens and closes the column.
    pub(in crate::ui) fn tools_button(
        &self,
        a: kit::Appearance,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let t = a.tokens();
        let open = self.tools.seat(window).is_some();
        let label = if open {
            a.label("收起右栏", "Hide the column")
        } else {
            a.label("展开右栏", "Show the column")
        };
        let news = self.tools.layout.any_news();
        let action = if open {
            AccessibleAction::Collapse
        } else {
            AccessibleAction::Expand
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
            _ = weak.update(cx, |view, cx| {
                // Native Collapse and Expand are requests for a specific
                // state, even when delivered after the next keyboard action.
                if !view.at_home() && view.tools.open() == open {
                    view.toggle_tools(window, cx);
                }
            });
        });
        kit::style_title_button(button, Glyph::PanelRight, open, t)
            .relative()
            .when(news, |el| {
                el.child(dot(t).absolute().top(px(3.)).right(px(3.)))
            })
            .tooltip(kit::tooltip_view(t, label, None))
    }

    /// The column stands next to the picture and never on it.
    pub(in crate::ui) fn tools_panel(
        &mut self,
        seat: Seat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let beside = seat.form == Form::Beside;
        let body = match self.tools.front() {
            Some(Tab::Notes) => self.notes_body(),
            Some(Tab::Script(key)) => self.script_panel_body(key, cx),
            Some(Tab::Files) | None => self.files_body(window, cx),
        };
        div()
            .id("tools-panel")
            .accessibility_id("tools-panel")
            .role(Role::Group)
            .aria_label(a.label("内容栏", "Content column"))
            .track_focus(&self.tools.focus)
            .relative()
            .flex_none()
            .map(|el| {
                if beside {
                    el.h_full().w(px(seat.size)).border_l_1()
                } else {
                    el.w_full().h(px(seat.size)).border_t_1()
                }
            })
            .border_color(t.line)
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(t.bg)
            .text_color(t.text)
            .font_family(t.font_ui)
            .occlude()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .when(!self.tools.home, |el| {
                el.child(self.column_head(a, window, cx))
            })
            .children(self.tools_tabs(
                f32::from(window.viewport_size().width).min(if beside {
                    seat.size
                } else {
                    f32::MAX
                }),
                a,
                window,
                cx,
            ))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    // The note editor owns text selection. Empty header space
                    // and buttons still use the same drag as the title bar.
                    .when(self.tools.shows(&Tab::Notes), |el| {
                        el.on_any_mouse_down(|_, _, _| window_drag::keep_press())
                    })
                    .children(body),
            )
            .when(beside, |el| el.child(self.tools_grip(seat, a, cx)))
    }

    /// The way out of the column for the panel in view.
    fn apart_button(&self, a: kit::Appearance, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let t = a.tokens();
        self.tools
            .front()
            .filter(|tab| **tab != Tab::Files)
            .cloned()
            .map(|tab| {
                let label = a.label("单独打开", "Open in its own window");
                let button = command_button(
                    "tools-apart",
                    label,
                    &self.tools.away,
                    cx,
                    move |view, window, cx| view.pop_out(&tab, window, cx),
                );
                kit::style_round_button(button, Glyph::Expand, t)
                    .tooltip(kit::tooltip_view(t, label, None))
            })
    }

    /// What is open now, and the way out for the panel in view.
    fn column_head(&self, a: kit::Appearance, window: &Window, cx: &Context<Self>) -> Div {
        let t = a.tokens();
        let scale = t.ui_scale.max(1.);
        let title = self.shown_title();
        let folder = if self.source_playback.is_some() {
            Some(a.label("远程媒体", "Remote").to_owned())
        } else {
            self.parent_title.clone()
        };
        let state = self.player.state();
        let extent = if state.still_image {
            self.gallery_position()
        } else {
            state.duration.map(time_label)
        };
        let meta: Vec<String> = folder.into_iter().chain(extent).collect();
        let text = div()
            .id("tools-head")
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .map(|el| drag_region(el, window))
            .child(
                kit::ellipsis_text(title)
                    .text_size(title_size(t))
                    .line_height(px(26. * scale))
                    .map(|el| kit::strong(el, a)),
            )
            .when(!meta.is_empty(), |el| {
                el.child(
                    kit::ellipsis_text(meta.join(" · "))
                        .text_size(t.text_md)
                        .line_height(px(20. * scale))
                        .text_color(t.text_dim),
                )
            });
        div()
            .flex_none()
            .w_full()
            .pt(px(14.))
            .pb(px(10.))
            .pl(px(COLUMN_PAD))
            .pr(px(12.))
            .flex()
            .items_start()
            .gap(px(4.))
            .child(text)
            .children(self.apart_button(a, cx))
    }

    fn tools_tabs(
        &mut self,
        width: f32,
        a: kit::Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let t = a.tokens();
        let scale = t.ui_scale.max(1.);
        let front = self.tools.front();
        let mut tabs: Vec<_> = self
            .tools
            .layout
            .tabs()
            .map(|tab| (self.tab_name(tab, a), tab.clone()))
            .collect();
        // With nothing playing there is no title above, so the names are it.
        let home = self.tools.home;
        let size = if home { title_size(t) } else { t.text_lg };
        let actions = match front {
            Some(Tab::Files) if home => Some(div().flex().child(self.home_search(a, cx))),
            Some(Tab::Files) => self.files_actions(a, cx),
            Some(Tab::Notes) => self.notes_actions(window, cx),
            _ => None,
        };
        let apart = home.then(|| self.apart_button(a, cx)).flatten();
        // Allow for the border, row padding and every gap on either side
        // of the flexible drag region, including when it shrinks to zero.
        let compact = f32::from(t.control_h_sm);
        let round = ROUND_ACTION * scale;
        let mut room = width - COLUMN_PAD - 12. - 1.;
        let mut gaps = 1.;
        if actions.is_some() {
            room -= if home && front == Some(&Tab::Files) {
                round
            } else {
                2. * compact + 4.
            };
            gaps += 1.;
        }
        if apart.is_some() {
            room -= round;
            gaps += 1.;
        }
        // At the largest text size the narrowest home column can require
        // all three actions. Leave at least two glyphs before More.
        let gap = ((room - 2. * f32::from(size) - 2. - compact) / (gaps + 1.)).clamp(4., GAP);
        let widths: Vec<f32> = tabs
            .iter()
            .map(|(name, tab)| {
                let dot = if self.tools.layout.news(tab) {
                    DOT + 5.
                } else {
                    0.
                };
                f32::from(text_width(name, size, window)) + 2. + dot
            })
            .collect();
        let active = tabs.iter().position(|(_, tab)| Some(tab) == front)?;
        let fit = fitting(&widths, active, gap, room - gaps * gap, compact);
        // The tab in view always has its place in the row.
        if active >= fit {
            let chosen = tabs.remove(active);
            tabs.insert(fit - 1, chosen);
        }
        let hidden: Vec<Tab> = tabs.drain(fit..).map(|(_, tab)| tab).collect();
        self.sync_tools_menu(&hidden, window, cx);
        let anchor = self.tools.anchor.clone();
        let more = (!hidden.is_empty()).then(|| {
            let label = a.label("更多面板", "More panels");
            let news = hidden.iter().any(|tab| self.tools.layout.news(tab));
            let open = self.tools.menu.is_some();
            let button = Button::compact_icon("tools-more", Glyph::More, label, t)
                .accessibility_id("tools-more")
                .focus_handle(&self.tools.more)
                .tooltip(kit::tooltip_view(t, label, None))
                .selected(open)
                .on_activate(cx, move |view: &mut Self, window, cx| {
                    view.show_tools_menu(hidden.clone(), window, cx);
                });
            div()
                .flex_none()
                .relative()
                .on_children_prepainted(move |bounds, _, _| {
                    if let Some(bounds) = bounds.first() {
                        anchor.set(*bounds);
                    }
                })
                .child(button)
                .when(news, |el| {
                    el.child(dot(t).absolute().top(px(2.)).right(px(2.)))
                })
        });
        Some(
            div()
                .flex_none()
                .w_full()
                .h(px(if home { HOME_ROW } else { ROW } * scale))
                .when(home, |el| el.mt(px(8.)))
                .pl(px(COLUMN_PAD))
                .pr(px(12.))
                .flex()
                .items_center()
                .gap(px(gap))
                .children(
                    tabs.into_iter()
                        .filter_map(|(name, tab)| self.tools_tab(name, tab, size, a, cx)),
                )
                .children(more)
                .child(drag_region(
                    div().id("tools-tabs-drag").flex_1().h_full(),
                    window,
                ))
                .children(actions)
                .children(apart),
        )
    }

    fn tools_tab(
        &self,
        name: SharedString,
        tab: Tab,
        size: Pixels,
        a: kit::Appearance,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let t = a.tokens();
        let focus = self.tools.handles.get(&tab)?;
        let active = self.tools.front() == Some(&tab);
        let news = self.tools.layout.news(&tab);
        let origin = focus.clone();
        let button = command_button(
            tab.control_id(),
            name.clone(),
            focus,
            cx,
            move |view, window, cx| {
                if view.tools.handles.get(&tab) == Some(&origin)
                    && view.tools.front().is_some()
                    && !view.modal_open()
                    && !view.choosing
                {
                    view.choose_tab(&tab, window, cx);
                }
            },
        )
        .role(Role::Tab)
        .aria_selected(active)
        .when(news, |el| {
            el.aria_description(a.label("有新内容", "Something new"))
        })
        .min_w_0()
        .flex_shrink_1()
        .max_w_full()
        .h_full()
        .flex()
        .items_center()
        .gap(px(5.))
        .border_1()
        .border_color(gpui::rgba(0))
        .rounded(t.r_sm)
        .cursor_pointer()
        .whitespace_nowrap()
        .text_size(size)
        .text_color(if active { t.text } else { t.text_dim })
        .map(|el| {
            if active {
                kit::strong(el, a)
            } else {
                el.hover(move |s| s.text_color(t.text))
            }
        })
        .focus_visible(move |s| s.border_color(t.accent))
        .child(kit::ellipsis_text(name))
        .when(news, |el| el.child(dot(t)));
        Some(button.into_any_element())
    }

    fn tools_grip(&self, seat: Seat, a: kit::Appearance, cx: &Context<Self>) -> Stateful<Div> {
        let (t, dragging) = (a.tokens(), self.tools.width.resizing());
        let mut grip = div()
            .id("tools-width")
            .track_focus(&self.tools.grip)
            .accessibility_id("tools-width")
            .role(Role::Slider)
            .aria_label(a.label("内容栏宽度", "Width of the content column"))
            .aria_description(a.label(
                "用方向键调整，按 Home 或双击恢复默认宽度。",
                "Use arrow keys to resize. Press Home or double-click to reset.",
            ))
            .aria_orientation(Orientation::Horizontal)
            .aria_numeric_value(f64::from(seat.size))
            .aria_min_numeric_value(f64::from(side::MINIMUM))
            .aria_max_numeric_value(f64::from(seat.maximum))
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
            .on_key_down(cx.listener(|view, e: &gpui::KeyDownEvent, window, cx| {
                if e.keystroke.modifiers.modified() {
                    return;
                }
                let Some(seat) = view.tools.seat(window) else {
                    return;
                };
                let width = &mut view.tools.width;
                match e.keystroke.key.as_str() {
                    "home" => width.auto(),
                    "up" | "left" => {
                        width.set(seat.size + STEP, seat);
                    }
                    "down" | "right" => {
                        width.set(seat.size - STEP, seat);
                    }
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, e: &MouseDownEvent, window, cx| {
                    window_drag::keep_press();
                    window.focus(&view.tools.grip, cx);
                    if e.click_count == 2 {
                        view.tools.width.auto();
                    } else if let Some(seat) = view.tools.seat(window) {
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
                    let Some(seat) = view.tools.seat(window) else {
                        return;
                    };
                    let wanted = match (action, value) {
                        (AccessibleAction::Increment, _) => seat.size + STEP,
                        (AccessibleAction::Decrement, _) => seat.size - STEP,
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

    /// Keeps the pointer while the width follows it.
    pub(in crate::ui) fn tools_drag_layer(&self, cx: &Context<Self>) -> Option<Div> {
        if !self.tools.width.resizing() {
            return None;
        }
        let finish = |view: &mut Self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
            view.tools.width.finish();
            cx.notify();
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .cursor(CursorStyle::ResizeLeftRight)
                .on_mouse_move(cx.listener(|view, e: &MouseMoveEvent, _, cx| {
                    if e.dragging() {
                        view.tools.width.drag(e.position.x.into());
                    } else {
                        view.tools.width.finish();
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
        font: window.text_style().font().bold(),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let system = window.text_system();
    system.shape_line(text.clone(), size, &[run], None).width
}
