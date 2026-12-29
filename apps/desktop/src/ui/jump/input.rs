use super::draft::Draft;
use crate::ui::{ACCENT, LINE, SECONDARY, TEXT};
use gpui::{
    Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, FocusHandle,
    KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, Role, ShapedLine, TextRun,
    UTF16Selection, Window, canvas, div, fill, point, prelude::*, px, rgb, rgba, size,
};
use std::ops::Range;

pub(crate) struct TimeField {
    pub focus: FocusHandle,
    pub draft: Draft,
    layout: Option<(ShapedLine, Point<Pixels>)>,
}

impl TimeField {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            draft: Draft::default(),
            layout: None,
        }
    }

    fn change(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.layout = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Return marked keys to the input method. In particular, space, arrows
        // and enter must never reach transport while a composition is active.
        let key = &event.keystroke;
        let mods = key.modifiers;
        if self.draft.mark.is_some() || mods.alt {
            return;
        }
        let command = mods.control || mods.platform;
        let mut edited = false;
        match (command, key.key.as_str()) {
            (true, "a") => self.draft.set_selection(0..self.draft.text.len()),
            (true, "c" | "x") => {
                let selection = self.draft.selection();
                if !selection.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        self.draft.text[selection].to_owned(),
                    ));
                    if key.key == "x" {
                        self.draft.edit(None, "", false, None);
                        edited = true;
                    }
                }
            }
            (true, "v") => {
                if let Some(value) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.draft.edit(None, &value, false, None);
                    edited = true;
                }
            }
            (_, "left" | "right" | "home" | "end") => self.draft.navigate(
                matches!(key.key.as_str(), "right" | "end"),
                mods.shift,
                command || matches!(key.key.as_str(), "home" | "end"),
            ),
            (_, "backspace" | "delete") => {
                if self.draft.selection().is_empty() {
                    self.draft.navigate(key.key == "delete", true, command);
                }
                self.draft.edit(None, "", false, None);
                edited = true;
            }
            _ => return,
        }
        if edited {
            self.change(window, cx);
        } else {
            window.notify_text_selection_changed(&self.focus);
            cx.notify();
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn index(&self, mouse: Point<Pixels>) -> Option<usize> {
        let (line, origin) = self.layout.as_ref()?;
        Some(line.closest_index_for_x(mouse.x - origin.x))
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        window.handle_input(
            &self.focus,
            ElementInputHandler::new(bounds, cx.entity()),
            cx,
        );
        let style = window.text_style();
        let text = &self.draft.text;
        let run = TextRun {
            len: text.len(),
            font: style.font(),
            color: rgb(TEXT).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(text.clone().into(), px(15.), &[run], None);
        let at = line.x_for_index(self.draft.caret);
        let offset = (at + px(2.) - bounds.size.width).max(px(0.));
        let origin = point(bounds.left() - offset, bounds.top());
        let selection = self.draft.selection();
        let span = |range: Range<usize>, y, height| {
            let x = line.x_for_index(range.start);
            let width = (line.x_for_index(range.end) - x).max(px(1.));
            Bounds::new(point(origin.x + x, y), size(width, height))
        };
        let height = bounds.size.height;
        if !selection.is_empty() {
            window.paint_quad(fill(span(selection, origin.y, height), rgba(0xeb713f55)));
        }
        if !text.is_empty() {
            let _ = line.paint(origin, height, gpui::TextAlign::Left, None, window, cx);
        }
        if let Some(mark) = self.draft.mark.clone() {
            window.paint_quad(fill(
                span(mark, bounds.bottom() - px(1.), px(1.)),
                rgb(ACCENT),
            ));
        }
        if self.focus.is_focused(window) {
            window.paint_quad(fill(
                Bounds::new(point(origin.x + at, origin.y), size(px(1.), height)),
                rgb(TEXT),
            ));
        }
        self.layout = Some((line, origin));
    }
}

impl Render for TimeField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = cx.entity();
        let message = self.draft.error.unwrap_or("示例  01:30、90、45%、+30、-15");
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .id("seek-field")
                    .role(Role::TextInput)
                    .accessibility_id("seek-field")
                    .aria_label("跳转时间")
                    .aria_value(self.draft.text.clone())
                    .aria_description(message)
                    .track_focus(&self.focus)
                    .h(px(34.))
                    .px(px(8.))
                    .py(px(5.))
                    .border_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(0x101113))
                    .focus(|v| v.border_color(rgb(ACCENT)))
                    .cursor_text()
                    .on_key_down(cx.listener(Self::key))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, event: &MouseDownEvent, window, cx| {
                            window.focus(&view.focus, cx);
                            if view.draft.mark.is_none()
                                && let Some(index) = view.index(event.position)
                            {
                                view.draft.set_selection(index..index);
                                window.notify_text_selection_changed(&view.focus);
                                cx.notify();
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div().size_full().overflow_hidden().child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, (), window, cx| {
                                    field.update(cx, |field, cx| field.paint(bounds, window, cx))
                                },
                            )
                            .size_full(),
                        ),
                    ),
            )
            .child(
                div()
                    .id("time-hint")
                    .role(Role::Status)
                    .aria_label(message)
                    .text_size(px(12.))
                    .text_color(rgb(if self.draft.error.is_some() {
                        ACCENT
                    } else {
                        SECONDARY
                    }))
                    .child(message),
            )
    }
}

impl EntityInputHandler for TimeField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.draft.bytes(range);
        *adjusted = Some(self.draft.units(range.clone()));
        Some(self.draft.text[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.draft.units(self.draft.selection()),
            reversed: self.draft.caret < self.draft.anchor,
        })
    }

    fn set_selected_text_range(
        &mut self,
        units: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft.set_selection(self.draft.bytes(units));
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.draft.text.encode_utf16().count())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.draft.mark.clone().map(|mark| self.draft.units(mark))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft.mark.take().is_some() {
            self.change(window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft.edit(range, text, false, None);
        self.change(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft.edit(range, text, true, selection);
        self.change(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        units: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, origin) = self.layout.as_ref()?;
        let r = self.draft.bytes(units);
        let x = |index| (origin.x + line.x_for_index(index)).clamp(bounds.left(), bounds.right());
        Some(Bounds::from_corners(
            point(x(r.start), bounds.top()),
            point(x(r.end), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let index = self.index(point)?;
        Some(self.draft.units(0..index).end)
    }
}
