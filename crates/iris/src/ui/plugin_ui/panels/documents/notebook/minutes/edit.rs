//! Correct a line of the transcript or an action where it stands.
use super::*;
use crate::ui::kit::{
    text_buffer::TextInputState,
    text_field::{AreaOptions, TextFieldSpec, render_text_area, render_text_field},
};
use iris_api::content::SubmitKeys;

/// The fields of an edit in tab order: the text, then who takes an action and by when.
/// They belong to the document, so they outlast a hidden panel and go with a closed one.
pub(in crate::ui::plugin_ui::panels) fn keys(id: Id) -> [String; 3] {
    [0, 1, 2].map(|part| format!("doc:{}:edit:{part}", id.0))
}
/// Every text here is one paragraph, also when several were pasted.
fn tidy(text: &str) -> String {
    text.trim().replace(char::is_control, " ")
}

impl Notebook {
    fn wording(&self, pick: Pick) -> Option<[String; 3]> {
        match pick {
            Pick::Line(i) => Some([tidy(&self.lines.get(i)?.text), String::new(), String::new()]),
            Pick::Decision(_) => None,
            Pick::Action(i) => {
                let item = self.minutes.highlights.as_ref()?.actions.get(i)?;
                Some([&item.text, &item.owner, &item.due].map(|text| tidy(text)))
            }
        }
    }
    /// Whether the new wording differs. One that cannot be saved changes nothing.
    pub(super) fn correct(
        &mut self,
        pick: Pick,
        wording: [String; 3],
    ) -> Result<bool, &'static str> {
        let wording = wording.map(|text| tidy(&text));
        let old = self.wording(pick).ok_or("这一条已经不在了")?;
        if wording == old {
            return Ok(false);
        }
        if wording[0].is_empty() {
            return Err("文字不能空着");
        }
        let mut record = self.record().ok_or("这一条已经不在了")?;
        let [text, owner, due] = wording;
        match (pick, &mut record.highlights) {
            (Pick::Line(i), notes) => {
                record.lines[i].text = text;
                if let Some(notes) = notes {
                    notes.doubt(i);
                }
            }
            (Pick::Action(i), Some(h)) => {
                h.actions[i] = Action {
                    text,
                    owner,
                    due,
                    edited: true,
                    stale: false,
                    sources: std::mem::take(&mut h.actions[i].sources),
                }
            }
            _ => return Ok(false),
        }
        record.validate().map_err(|_| "文字太长了，请改短一些")?;
        self.lines = record.lines;
        self.minutes.highlights = record.highlights;
        Ok(true)
    }
}

impl WindowShell {
    fn begin_edit(&mut self, id: Id, pick: Pick, w: &mut Window, cx: &mut Context<Self>) {
        let Some(n) = self.panels.docs.get_mut(&id).map(|d| &mut d.notebook) else {
            return;
        };
        let Some([text, owner, due]) = n
            .wording(pick)
            .filter(|_| n.job.is_none() && n.minutes.archive().is_some())
        else {
            return;
        };
        n.minutes.edit = Some(pick);
        // Playback must not scroll the text away from under the caret.
        n.minutes.follow.set(false);
        n.minutes.sync_list(n.lines.len());
        let [first, who, when] = keys(id);
        let mut focus = first.clone();
        let fields = &mut self.text_inputs.form_fields;
        fields.insert(first, TextInputState::multiline(&text));
        if matches!(pick, Pick::Action(_)) {
            if owner.is_empty() {
                focus.clone_from(&who);
            }
            fields.insert(who, TextInputState::with_text(owner));
            fields.insert(when, TextInputState::with_text(due));
        }
        self.focus_form_field(focus, None, false, w, cx);
        w.notify_text_input_changed(&self.text_inputs.form_focus);
        self.notify_ui(cx);
    }
    /// Put the typed text into the record on screen, and tell whether that changed it.
    fn take_edit(&mut self, id: Id) -> Result<bool, &'static str> {
        let Some(n) = self.panels.docs.get_mut(&id).map(|d| &mut d.notebook) else {
            return Ok(false);
        };
        let Some(pick) = n.minutes.edit else {
            return Ok(false);
        };
        let fields = keys(id).map(|key| self.text_inputs.form_fields.get(&key));
        if fields.iter().flatten().any(|f| f.marked_range.is_some()) {
            return Err("先选好输入法里的字");
        }
        n.correct(pick, fields.map(|f| f.map_or("", |f| f.text()).into()))
    }
    fn close_edit(&mut self, id: Id) {
        if let Some(n) = self.minutes_mut(id) {
            n.minutes.edit = None;
            n.minutes.sync_list(n.lines.len());
        }
        for key in keys(id) {
            self.text_inputs.form_fields.remove(&key);
            if self.text_inputs.active_form_key.as_ref() == Some(&key) {
                self.text_inputs.active_form_key = None;
                self.text_inputs.reset_text_interaction();
            }
        }
    }
    /// A task would replace the record the edit belongs to.
    pub(super) fn edit_blocks(&mut self, id: Id, cx: &mut Context<Self>) -> bool {
        let open = |d: &Document| d.notebook.minutes.edit.is_some();
        let open = self.panels.docs.get(&id).is_some_and(open);
        if open {
            self.show_error_toast("先把正在改的文字改好，或者取消", cx);
        }
        open
    }
    /// Save the open edit, if any, before something else takes its place. False keeps it open.
    pub(super) fn leave_edit(&mut self, id: Id, cx: &mut Context<Self>) -> bool {
        match self.take_edit(id) {
            Ok(changed) => {
                self.close_edit(id);
                if changed {
                    self.save_minutes(id, cx);
                }
                self.notify_ui(cx);
                true
            }
            Err(reason) => {
                self.show_error_toast(reason, cx);
                false
            }
        }
    }
    /// The recording or the panel goes away. Its record still takes what was typed.
    pub(in crate::ui::plugin_ui::panels) fn flush_edit(&mut self, id: Id, cx: &mut Context<Self>) {
        let open = |d: &Document| d.notebook.minutes.edit.is_some();
        if !self.panels.docs.get(&id).is_some_and(open) {
            return;
        }
        let taken = if self.settings().privacy_mode {
            Ok(false)
        } else {
            self.take_edit(id)
        };
        self.close_edit(id);
        let n = &self.panels.docs[&id].notebook;
        let job = taken.map(|changed| {
            let parts = n.minutes.archive().cloned().zip(n.record());
            parts.filter(|_| changed)
        });
        let Ok(job) = job else {
            self.show_error_toast("刚才改的文字没有存上", cx);
            return;
        };
        let Some((archive, record)) = job else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move { archive.save(&record, &CancelToken::default()) })
                .await;
            if saved.is_err() {
                let _ = this.update(cx, |shell, cx| {
                    shell.show_error_toast("刚才改的文字没有存上", cx);
                });
            }
        })
        .detach();
    }
    /// Escape in one of the fields gives the edit up.
    pub(in crate::ui) fn cancel_edit(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(active) = self.text_inputs.active_form_key.as_ref() else {
            return false;
        };
        let Some(id) = self
            .panels
            .docs
            .keys()
            .copied()
            .find(|&id| keys(id).contains(active))
        else {
            return false;
        };
        self.close_edit(id);
        self.reconcile_input_focus(w, cx);
        self.notify_ui(cx);
        true
    }
}

impl View<'_> {
    pub(super) fn editor(&self, pick: Pick, w: &Window, cx: &App) -> gpui::Div {
        let id = self.id;
        let [text, who, when] = keys(id);
        let spec = |key, label| {
            let done: crate::ui::kit::text_field::FormEnterCallback = Rc::new(move |s, w, cx| {
                if s.leave_edit(id, cx) {
                    s.reconcile_input_focus(w, cx);
                }
            });
            TextFieldSpec::form(key, None, label, false, Some(done))
        };
        let area = AreaOptions {
            owner: None,
            min_rows: 1,
            max_rows: 10,
            submit_keys: SubmitKeys::Enter,
        };
        let label = if matches!(pick, Pick::Line(_)) {
            "改这句原文"
        } else {
            "改这条待办"
        };
        let text = render_text_area(self.model, spec(text, label), area, w, cx);
        let short = |name, key, label| {
            let field = render_text_field(self.model, spec(key, label), Some(w), cx);
            self.named(name, div().flex_1().min_w_0(), field)
        };
        vstack(6.)
            .flex_1()
            .min_w_0()
            .child(self.named("edit-text", div().w_full(), text))
            .when(matches!(pick, Pick::Action(_)), |v| {
                v.child(
                    hstack(6.)
                        .w_full()
                        .child(short("edit-owner", who, "负责人"))
                        .child(short("edit-due", when, "时间")),
                )
            })
    }
    pub(super) fn tool(&self, name: &str, glyph: Option<Icon>, label: &'static str) -> Button {
        let t = self.t;
        Button::ghost(self.key(name), t)
            .px(px(SPACE_SM))
            .gap(px(6.))
            .text_size(t.text_sm)
            .text_color(t.text_muted)
            .children(glyph.map(|glyph| icon(glyph, IconSize::Sm, t.text_muted, t)))
            .child(label)
    }
    /// Saves or gives up the open edit.
    pub(super) fn edit_buttons(&self) -> [gpui::Div; 2] {
        let done = self
            .tool("edit-done", Some(Icon::Check), "改好了")
            .on_click(self.on(|s, id, cx| {
                s.leave_edit(id, cx);
            }));
        let cancel = self
            .tool("edit-cancel", None, "取消")
            .on_click(self.on(|s, id, cx| {
                s.close_edit(id);
                s.notify_ui(cx);
            }));
        [
            self.named("edit-done", div().flex_none(), done),
            self.named("edit-cancel", div().flex_none(), cancel),
        ]
    }
    /// Opens the picked line or action for editing, unless a task is using the record.
    pub(super) fn edit_button(&self) -> Option<gpui::Div> {
        let pick = self
            .m
            .pick
            .filter(|&pick| self.n.job.is_none() && self.n.wording(pick).is_some())?;
        self.m.archive()?;
        let id = self.id;
        let edit = self
            .tool("edit", Some(Icon::Edit), "改文字")
            .on_click(model_listener(
                self.model,
                move |s, _: &gpui::ClickEvent, w, cx| {
                    s.begin_edit(id, pick, w, cx);
                },
            ));
        Some(self.named("edit", div().flex_none(), edit))
    }
}
