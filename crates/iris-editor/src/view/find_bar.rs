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
            field.update(cx, |f, cx| f.set_style(field_style(style), cx));
        }
    }

    pub fn render(&self, editor: &Editor, cx: &Context<Editor>) -> AnyElement {
        let (style, labels) = (&editor.style, &editor.labels);
        let found = editor.model.find.matches().len();
        let count: SharedString = match editor.model.current_match() {
            _ if editor.model.find.query().is_empty() => "".into(),
            _ if found == 0 => labels.no_match.clone(),
            Some(i) => format!("{} / {found}", i + 1).into(),
            None => found.to_string().into(),
        };
        let field = |entity: &Entity<Editor>, hint: &SharedString| {
            let empty = entity.read(cx).text().is_empty();
            let ph = div().absolute().left(px(9.)).top(px(3.));
            let ph = ph.line_height(px(20.)).text_color(style.dim);
            let b = div().relative().flex_1().min_w_0();
            let b = b.h(px(28.)).px(px(8.)).py(px(3.));
            let b = b.rounded(px(5.)).border_1().border_color(style.border);
            b.bg(style.raised)
                .when(empty, |v| v.child(ph.child(hint.clone())))
                .child(entity.clone())
        };
        let btn = |id: &'static str, label: &SharedString, op: u8| {
            let b = div().id(id).role(Role::Button).aria_label(label.clone());
            let b = b.h(px(28.)).px(px(8.)).flex();
            let b = b.flex_none().items_center().rounded(px(5.));
            let b = b.cursor_pointer().hover(|v| v.bg(style.current_line));
            b.child(label.clone())
                .on_click(cx.listener(move |e, _, w, cx| match op {
                    0 => e.step_find(true, w, cx),
                    1 => e.step_find(false, w, cx),
                    2 => e.replace_found(false, w, cx),
                    3 => e.replace_found(true, w, cx),
                    _ => e.close_find(w, cx),
                }))
        };
        let row = || div().flex().items_center().gap(px(4.));
        let side = || row().w(px(190.)).flex_none().justify_end();
        let num = div().flex_1().min_w_0().text_color(style.dim);
        let top = row().child(field(&self.query, &labels.find)).child(
            side()
                .child(num.text_center().child(count))
                .child(btn("previous", &labels.previous, 0))
                .child(btn("next", &labels.next, 1)),
        );
        let bot = row().child(field(&self.with, &labels.replace)).child(
            side()
                .child(btn("replace", &labels.replace, 2))
                .child(btn("replace-all", &labels.replace_all, 3))
                .child(btn("close", &labels.close, 4)),
        );
        let inner = div().id("find").max_w(px(620.)).flex();
        let inner = inner.flex_col().gap(px(6.)).font(style.ui_font.clone());
        let inner = inner.text_size(px(13.)).text_color(style.text);
        let bar = div().flex_none().on_key_down(cx.listener(Editor::find_key));
        let bar = bar.px(px(16.)).py(px(8.)).border_b_1();
        bar.border_color(style.border)
            .child(inner.child(top).child(bot))
            .into_any_element()
    }
}

impl Editor {
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let primary = &self.model.text[self.model.primary().range()];
        let start = if !primary.is_empty() && !primary.contains('\n') {
            primary.to_owned()
        } else if !self.model.find.query().is_empty() {
            self.model.find.query().to_owned()
        } else {
            self.last_query.clone()
        };
        if self.find_bar.is_none() {
            let make = |label: &SharedString, cx: &mut Context<Self>| {
                let mut labels = self.labels.clone();
                labels.editor = label.clone();
                cx.new(|cx| Editor::single_line(field_style(&self.style), labels, cx))
            };
            let (query, with) = (make(&self.labels.find, cx), make(&self.labels.replace, cx));
            let events = [
                cx.subscribe_in(&query, window, |e, field, event, w, cx| match event {
                    EditorEvent::Changed => {
                        let q = field.read(cx).text().to_owned();
                        e.last_query = q.clone();
                        e.step(w, cx, |m| {
                            m.set_query(&q);
                            m.find_step(false, true);
                        });
                    }
                    EditorEvent::Submit { back } => e.step_find(*back, w, cx),
                    EditorEvent::Cancel => e.close_find(w, cx),
                    _ => {}
                }),
                cx.subscribe_in(&with, window, |e, _, event, w, cx| match event {
                    EditorEvent::Submit { .. } => e.replace_found(false, w, cx),
                    EditorEvent::Cancel => e.close_find(w, cx),
                    _ => {}
                }),
            ];
            self.find_bar = Some(FindBar {
                query,
                with,
                _events: events,
            });
        }
        self.last_query = start.clone();
        self.model.set_query(&start);
        if let Some(bar) = &self.find_bar {
            bar.query.update(cx, |f, cx| {
                f.set_text(&start, cx);
                f.model.select_all();
            });
            window.focus(&bar.query.read(cx).focus.clone(), cx);
        }
        cx.notify();
    }

    fn find_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bar) = &self.find_bar else { return };
        let mods = event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "g" if mods.secondary(cx) => self.step_find(mods.shift, window, cx),
            "f" if mods.secondary(cx) => self.open_find(window, cx),
            "tab" => {
                let (q, w) = (
                    bar.query.read(cx).focus.clone(),
                    bar.with.read(cx).focus.clone(),
                );
                window.focus(if q.is_focused(window) { &w } else { &q }, cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn step_find(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.step(window, cx, |m| {
            m.find_step(back, false);
        });
    }

    fn replace_found(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bar) = &self.find_bar else { return };
        let with = bar.with.read(cx).text().to_owned();
        self.edit(window, cx, |m| {
            if all {
                m.replace_all(&with)
            } else {
                m.replace_one(&with)
            }
        });
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide_find(cx);
        window.focus(&self.focus, cx);
    }
}
