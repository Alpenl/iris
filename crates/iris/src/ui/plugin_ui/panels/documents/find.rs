use super::*;
use crate::ui::kit::text_field::{TextFieldSpec, render_text_field};

impl Document {
    pub(super) fn search_keys(&self) -> [String; 2] {
        [
            format!("{}:find", self.key),
            format!("{}:replace", self.key),
        ]
    }
    pub(super) fn searching(&self, s: &WindowShell) -> bool {
        s.text_inputs
            .form_fields
            .get(&self.key)
            .and_then(|f| f.area.as_ref())
            .is_some_and(|a| a.searching)
    }
}
impl WindowShell {
    pub(in crate::ui) fn open_note_find(
        &mut self,
        key: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = self.panels.docs.values().find(|d| d.key == key) else {
            return;
        };
        let [find, replace] = d.search_keys();
        let Some(f) = self.text_inputs.form_fields.get_mut(key) else {
            return;
        };
        if !f.is_markdown() || f.marked_range.is_some() {
            return;
        }
        let a = f.area.as_mut().unwrap();
        a.searching = !a.searching;
        let field = if a.searching {
            let selected = f.text()[f.selected_range.clone()].to_owned();
            if !selected.is_empty() && !selected.contains('\n') && selected.len() <= 512 {
                self.text_inputs
                    .form_fields
                    .insert(find.clone(), TextInputState::with_text(selected));
            }
            self.text_inputs.form_fields.entry(replace).or_default();
            self.text_inputs
                .form_fields
                .entry(find.clone())
                .or_default()
                .select_all();
            find
        } else if d.editor_mounted.get() {
            key.to_string()
        } else {
            self.text_inputs.clear_active_form();
            self.focus_surface(w, cx);
            self.notify_ui(cx);
            return;
        };
        self.focus_form_field(field, None, false, w, cx);
        self.notify_ui(cx);
    }
    pub(in crate::ui) fn close_note_find(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(active) = self.text_inputs.active_form_key() else {
            return false;
        };
        let Some(d) = self.panels.docs.values().find(|d| {
            d.searching(self)
                && (d.key == active || d.search_keys().iter().any(|key| key == active))
        }) else {
            return false;
        };
        let key = d.key.clone();
        self.open_note_find(&key, w, cx);
        true
    }
    fn search_note(&mut self, id: Id, back: bool, replace_all: bool, cx: &mut Context<Self>) {
        let Some(d) = self.panels.docs.get(&id) else {
            return;
        };
        let [find, replace] = d.search_keys();
        let fields = &mut self.text_inputs.form_fields;
        let Some(query) = fields
            .get(&find)
            .filter(|f| f.marked_range.is_none())
            .map(|f| f.text().to_owned())
        else {
            return;
        };
        let Some(replace) = fields
            .get(&replace)
            .filter(|f| f.marked_range.is_none())
            .map(|f| f.text().to_owned())
        else {
            return;
        };
        let Some(f) = fields.get_mut(&d.key) else {
            return;
        };
        if !f.find_text(&query, replace_all.then_some(replace.as_str()), back) {
            self.show_error_toast(
                self.ui_locale().pick(
                    "未找到文字或替换后超过容量",
                    "No match or replacement too long",
                ),
                cx,
            );
        } else if replace_all {
            self.update_limits();
            self.schedule_change(id, cx);
        }
        self.notify_ui(cx);
    }
}
pub(super) fn bar(model: &Entity<WindowShell>, doc: &Document, w: &Window, cx: &App) -> AnyElement {
    let id = doc.info.id;
    let t = ThemeTokens::of(cx);
    let loc = model.read(cx).ui_locale();
    let [find, replace] = doc.search_keys();
    let input = |key: String, label| {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let name = if key == doc.search_keys()[0] {
            "query"
        } else {
            "replacement"
        };
        let spec = TextFieldSpec::form(
            key,
            None,
            label,
            false,
            Some(Rc::new(move |s, _, cx| s.search_note(id, false, false, cx))),
        );
        note_control!(doc, name, div())
            .flex_1()
            .min_w_0()
            .child(render_text_field(model, spec, Some(w), cx))
    };
    vstack(3.)
        .w_full()
        .child(
            hstack(4.)
                .w_full()
                .child(input(find, loc.pick("查找", "Find")))
                .child(
                    tool(format!("prev-{}", id.0), "↑", false, t)
                        .on_click(model_listener(model, move |s, _, _, cx| {
                            s.search_note(id, true, false, cx)
                        })),
                )
                .child(
                    tool(format!("next-{}", id.0), "↓", false, t)
                        .on_click(model_listener(model, move |s, _, _, cx| {
                            s.search_note(id, false, false, cx)
                        })),
                )
                .child(
                    Button::compact_icon(("end-find", id.0), Icon::Close, t)
                        .tooltip(tip(loc.pick("关闭查找", "Close find"), None))
                        .on_click(model_listener(model, move |s, _, w, cx| {
                            if let Some(d) = s.panels.docs.get(&id).filter(|d| d.searching(s)) {
                                let key = d.key.clone();
                                s.open_note_find(&key, w, cx);
                            }
                        })),
                ),
        )
        .child(
            hstack(4.)
                .w_full()
                .child(input(replace, loc.pick("替换为", "Replace with")))
                .child(
                    note_control!(
                        doc,
                        "replace-all",
                        tool(
                            format!("all-{}", id.0),
                            loc.pick("全部替换", "Replace all"),
                            false,
                            t,
                        )
                    )
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.search_note(id, false, true, cx)
                    })),
                ),
        )
        .into_any_element()
}
