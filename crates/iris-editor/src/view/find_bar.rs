//! Find and replace for the open text. The fields are editors themselves.
use super::{Editor, EditorEvent, Style};
use gpui::{
    AnyElement, App, Context, Entity, KeyDownEvent, Role, SharedString, Subscription, Window, div,
    prelude::*, px,
};

pub(super) struct FindBar {
    query: Entity<Editor>,
    with: Entity<Editor>,
    _events: [Subscription; 2],
}

fn field_style(style: &Style) -> Style {
    Style {
        font: style.ui_font.clone(),
        size: px(13.),
        line_height: px(20.),
        ..style.clone()
    }
}

impl FindBar {
    pub fn set_style(&self, style: &Style, cx: &mut App) {
        for field in [&self.query, &self.with] {
            field.update(cx, |field, cx| field.set_style(field_style(style), cx));
        }
    }

    pub fn render(&self, editor: &Editor, cx: &Context<Editor>) -> AnyElement {
        let style = &editor.style;
        let labels = &editor.labels;
        let found = editor.model.find.matches().len();
        let count: SharedString = match editor.model.current_match() {
            _ if editor.model.find.query().is_empty() => "".into(),
            _ if found == 0 => labels.no_match.clone(),
            Some(index) => format!("{} / {found}", index + 1).into(),
            None => found.to_string().into(),
        };
        let field = |entity: &Entity<Editor>, hint: &SharedString, cx: &Context<Editor>| {
            let empty = entity.read(cx).text().is_empty();
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .h(px(28.))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(5.))
                .border_1()
                .border_color(style.border)
                .bg(style.raised)
                .when(empty, |v| {
                    v.child(
                        div()
                            .absolute()
                            .left(px(9.))
                            .top(px(3.))
                            .line_height(px(20.))
                            .text_color(style.dim)
                            .child(hint.clone()),
                    )
                })
                .child(entity.clone())
        };
        let button = |id: &'static str, label: &SharedString| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label.clone())
                .h(px(28.))
                .px(px(8.))
                .flex()
                .flex_none()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|v| v.bg(style.current_line))
                .child(label.clone())
        };
        let row = || div().flex().items_center().gap(px(4.));
        // Both fields end at the same edge whatever stands beside them.
        let side = || row().w(px(190.)).flex_none().justify_end();
        // Above the text, never over it, so a match is always visible.
        div()
            .flex_none()
            .on_key_down(cx.listener(Editor::find_key))
            .px(px(16.))
            .py(px(8.))
            .border_b_1()
            .border_color(style.border)
            .child(
                div()
                    .id("find")
                    .max_w(px(620.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .font(style.ui_font.clone())
                    .text_size(px(13.))
                    .text_color(style.text)
                    .child(
                        row().child(field(&self.query, &labels.find, cx)).child(
                            side()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_color(style.dim)
                                        .text_center()
                                        .child(count),
                                )
                                .child(button("previous", &labels.previous).on_click(
                                    cx.listener(|e, _, window, cx| e.step_find(true, window, cx)),
                                ))
                                .child(button("next", &labels.next).on_click(
                                    cx.listener(|e, _, window, cx| e.step_find(false, window, cx)),
                                )),
                        ),
                    )
                    .child(
                        row().child(field(&self.with, &labels.replace, cx)).child(
                            side()
                                .child(button("replace", &labels.replace).on_click(cx.listener(
                                    |e, _, window, cx| e.replace_found(false, window, cx),
                                )))
                                .child(button("replace-all", &labels.replace_all).on_click(
                                    cx.listener(|e, _, window, cx| {
                                        e.replace_found(true, window, cx)
                                    }),
                                ))
                                .child(button("close", &labels.close).on_click(
                                    cx.listener(|e, _, window, cx| e.close_find(window, cx)),
                                )),
                        ),
                    ),
            )
            .into_any_element()
    }
}

impl Editor {
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.model.copied();
        let start = if chosen.contains('\n') || chosen.is_empty() {
            self.model.find.query().to_owned()
        } else {
            chosen
        };
        if self.find_bar.is_none() {
            let make = |label: &SharedString, cx: &mut Context<Self>| {
                let style = field_style(&self.style);
                let mut labels = self.labels.clone();
                labels.editor = label.clone();
                cx.new(|cx| Editor::single_line(style, labels, cx))
            };
            let query = make(&self.labels.find, cx);
            let with = make(&self.labels.replace, cx);
            let events = [
                cx.subscribe_in(
                    &query,
                    window,
                    |editor, field, event, window, cx| match event {
                        EditorEvent::Changed => {
                            let query = field.read(cx).text().to_owned();
                            editor.model.set_query(&query);
                            editor.model.find_step(false, true);
                            editor.moved(window, cx);
                        }
                        EditorEvent::Submit { back } => editor.step_find(*back, window, cx),
                        EditorEvent::Cancel => editor.close_find(window, cx),
                        _ => {}
                    },
                ),
                cx.subscribe_in(&with, window, |editor, _, event, window, cx| match event {
                    EditorEvent::Submit { .. } => editor.replace_found(false, window, cx),
                    EditorEvent::Cancel => editor.close_find(window, cx),
                    _ => {}
                }),
            ];
            self.find_bar = Some(FindBar {
                query,
                with,
                _events: events,
            });
        }
        self.model.set_query(&start);
        if let Some(bar) = &self.find_bar {
            bar.query.update(cx, |field, cx| {
                field.set_text(&start, cx);
                field.model.select_all();
            });
            window.focus(&bar.query.read(cx).focus.clone(), cx);
        }
        cx.notify();
    }

    /// Keys the fields leave alone; the text itself is not focused then.
    fn find_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bar) = &self.find_bar else { return };
        let mods = event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "g" if mods.secondary(cx) => self.step_find(mods.shift, window, cx),
            "f" if mods.secondary(cx) => self.open_find(window, cx),
            "tab" => {
                let query = bar.query.read(cx).focus.clone();
                let with = bar.with.read(cx).focus.clone();
                let next = if query.is_focused(window) {
                    with
                } else {
                    query
                };
                window.focus(&next, cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn step_find(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.model.find_step(back, false);
        self.moved(window, cx);
    }

    fn replace_found(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bar) = &self.find_bar else { return };
        let with = bar.with.read(cx).text().to_owned();
        self.edit(window, cx, |model| {
            if all {
                model.replace_all(&with)
            } else {
                model.replace_one(&with)
            }
        });
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_bar = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }
}
