mod find;
mod local;
mod reading;
use local::DocumentInfo;
pub(in crate::ui::plugin_ui) use reading::native_contents;
mod selection;
fn tool(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    selected: bool,
    t: ThemeTokens,
) -> Button {
    Button::ghost(id, t)
        .h(t.control_h_sm)
        .min_w(t.control_h_sm)
        .px(px(7.))
        .rounded(px(5.))
        .text_size(t.text_sm)
        .text_color(t.text_muted)
        .selected(selected)
        .child(label)
}
mod markdown;
mod notebook;
use super::*;
use crate::ui::kit::{text_buffer::TextInputBuffers, text_field::TextInputState};
use iris_api::{
    EditorTarget, TextAreaContent as Content, TextDelivery, TextEdit, TextSubmitCause as Cause,
    TextSubmitOutcome, TextSurface, TextWriteResult as ResultCode,
};
use iris_plugin_host::PanelUpdate;
use std::{
    ops::Range,
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(super) struct Delivery {
    accepted: u64,
    flight: Option<(Id, u64)>,
    error: Option<&'static str>,
    again: bool,
    first: Option<Instant>,
    timer: Option<gpui::Task<()>>,
}
impl Delivery {
    fn resolve(&mut self, id: Id, revision: u64, outcome: Option<TextSubmitOutcome>) -> bool {
        if self.flight != Some((id, revision)) {
            return false;
        }
        self.flight = None;
        self.timer = None;
        self.error = match outcome {
            Some(TextSubmitOutcome::Accepted) => {
                self.accepted = revision;
                None
            }
            Some(TextSubmitOutcome::Rejected) => Some("提交失败"),
            None => Some("结果未知"),
        };
        true
    }
}
pub(in crate::ui::plugin_ui) struct Document {
    pub info: DocumentInfo,
    pub key: String,
    delivery: Delivery,
    orphan: bool,
    selection: Option<Range<usize>>,
    caption_target: Option<selection::SelectionTarget>,
    view_options: bool,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    toolbar: std::rc::Rc<std::cell::Cell<[f32; 4]>>,
    focus_mode: bool,
    preview: markdown::Preview,
    // A narrow preview can keep the document and search bar without mounting the editor.
    editor_mounted: std::cell::Cell<bool>,
    notebook: notebook::Notebook,
}
impl Document {
    fn new(info: DocumentInfo) -> Self {
        Self {
            key: format!("doc:{}", info.id.0),
            info,
            delivery: Default::default(),
            orphan: false,
            selection: None,
            caption_target: None,
            view_options: false,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            toolbar: Default::default(),
            focus_mode: false,
            preview: Default::default(),
            editor_mounted: Default::default(),
            notebook: Default::default(),
        }
    }
    fn show_editor(&self, width: f32) -> bool {
        !self.preview.show || width >= 640.
    }
    fn owns_editor_field(&self, key: &str) -> bool {
        self.key == key || (self.caption_target.is_some() && self.caption_key() == key)
    }
    fn visible_field(&self, key: &str, shell: &WindowShell) -> bool {
        if self.tab() != reading::Tab::Body {
            return self.reader_key() == key;
        }
        if self.editor_mounted.get() && self.owns_editor_field(key) {
            // A caption bar disappears when focus moves to another field.
            // An overlay can temporarily clear the form slot and restore it.
            let active = shell.text_inputs.active_form_key.as_deref();
            return self.key == key || active.is_none_or(|active| active == key);
        }
        self.searching(shell) && self.search_keys().iter().any(|k| k == key)
    }
    fn automatic(&self) -> bool {
        matches!(
            self.info.content,
            Content::Editor {
                delivery: TextDelivery::Changes,
                ..
            }
        )
    }
    fn mount(&self) -> Option<Id> {
        match self.info.surface {
            TextSurface::Sidebar => None,
            TextSurface::DockPanel { mount_id } => Some(mount_id),
        }
    }
    fn revision(&self, shell: &WindowShell) -> u64 {
        shell
            .text_inputs
            .form_fields
            .get(&self.key)
            .and_then(|f| f.area.as_ref())
            .map_or(0, |a| a.revision)
    }
    pub fn dirty(&self, shell: &WindowShell) -> bool {
        matches!(self.info.content, Content::Editor { .. })
            && (self.revision(shell) > self.delivery.accepted
                || shell
                    .text_inputs
                    .form_fields
                    .get(&self.key)
                    .is_some_and(|f| f.marked_range.is_some()))
    }
}
// A plugin can switch the same live document back to plain text.
// Dismiss Markdown tools without replacing its editor buffer or selection.
fn dismiss_markdown_tools(inputs: &mut TextInputBuffers, editor: &str, caption: &str) {
    inputs.form_fields.remove(caption);
    if let Some(area) = inputs
        .form_fields
        .get_mut(editor)
        .and_then(|f| f.area.as_mut())
    {
        area.searching = false;
        area.crop = None;
    }
}
fn insert_selection(
    field: &mut TextInputState,
    base: u64,
    selection: &Range<usize>,
    text: &str,
) -> Result<(), ResultCode> {
    let area = field.area.as_ref().ok_or(ResultCode::StaleHandle)?;
    if base == 0
        || base == u64::MAX
        || area.revision != base
        || field.marked_range.is_some()
        || selection != &field.selected_range
    {
        return Err(ResultCode::StaleHandle);
    }
    if field.text().len() - selection.len() + text.len() > area.limit {
        return Err(ResultCode::QuotaExceeded);
    }
    field.replace_utf16(None, text);
    Ok(())
}
fn apply_edit(
    field: &mut TextInputState,
    content: &Content,
    base: u64,
    edit: TextEdit,
    text: &str,
    selection: Option<Range<usize>>,
) -> Result<(), ResultCode> {
    let a = field.area.as_ref().ok_or(ResultCode::StaleHandle)?;
    if a.revision != base || base == u64::MAX {
        return Err(ResultCode::StaleHandle);
    }
    let len = field.text().len();
    let read = matches!(content, Content::ReadOnly { .. });
    let range = match edit {
        TextEdit::Replace { .. } if base == 0 || read => 0..len,
        TextEdit::Append { .. } if base > 0 && read => len..len,
        TextEdit::Splice { start, end, .. } if base > 0 && read => {
            let range = start as usize..end as usize;
            let boundary =
                |pos| pos == len || field.text().grapheme_indices(true).any(|(i, _)| i == pos);
            if range.start > range.end
                || range.end > len
                || !boundary(range.start)
                || !boundary(range.end)
            {
                return Err(ResultCode::RangeInvalid);
            }
            range
        }
        TextEdit::InsertAtSelection { .. } if !read => {
            return insert_selection(
                field,
                base,
                &selection.ok_or(ResultCode::StaleHandle)?,
                text,
            );
        }
        _ => return Err(ResultCode::Denied),
    };
    if len - range.len() + text.len() > a.limit {
        return Err(ResultCode::QuotaExceeded);
    }
    field.apply_output(
        range,
        text,
        matches!(
            content,
            Content::ReadOnly {
                follow_tail: true,
                ..
            }
        ),
    );
    if !read {
        field.move_end(false);
    }
    Ok(())
}
impl WindowShell {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn debug_panels(&self) {
        let native = self.debug_native_panels();
        let panels=self.panels.deck.entries.iter().filter_map(|(key,p)|{
 let Mounted(id)=key else {return None;};
 let m=&self.panels.mounts[id];
 let mode=match p.mode{Placement::Docked=>"dock",Placement::Floating{..}=>"float",Placement::Detached=>"window"};
 Some(format!(r#"{{"id":{},"panel":"{}","mode":"{}","edge":"{}","width":{},"height":{},"collapsed":{},"revision":{}}}"#,id.0,m.spec.id,mode,edge_key(p.edge),p.width,p.height,p.collapsed,m.revision.0))
 }).collect::<Vec<_>>().join(",");
        let docs=self.panels.docs.values().map(|d|{
 let f=&self.text_inputs.form_fields[&d.key];let a=f.area.as_ref().unwrap();
 let rect=a.scroll.image_rect.get().map(|r|[f32::from(r.origin.x),r.origin.y.into(),r.size.width.into(),r.size.height.into()]).unwrap_or_default();
 format!(r#"{{{},"preview":{},"source":{},"toolbar":{:?},"image":{:?},"cropping":{},"scale":{},"painted":{},"layouts":{},"paints":{},"scroll":{},"session":{},"mount":{},"bytes":{},"revision":{},"accepted":{},"pending":{},"failed":{},"orphan":{},"focused":{},"bounds":{:?}}}"#,d.diagnostics(),d.preview.show,a.source_mode,d.toolbar.get(),rect,a.crop.is_some(),f.selected_frame().map_or(0,|f|f.picture.percent),a.scroll.painted_revision.get(),a.scroll.layouts.get(),a.scroll.paints.get(),a.scroll.y.get(),d.info.id.0,d.mount().unwrap_or_default().0,f.text().len(),a.revision,d.delivery.accepted,d.delivery.flight.is_some(),d.delivery.error.is_some(),d.orphan,self.text_inputs.active_form_key.as_ref()==Some(&d.key),a.scroll.bounds.get())
 }).collect::<Vec<_>>().join(",");
        eprintln!(
            r#"[iris/control] panel-state {{"native":[{native}],"panels":[{panels}],"docs":[{docs}],"page":{},"confirm":{}}}"#,
            self.debug_page(),
            self.panels.confirm.is_some()
        );
    }
    pub(in crate::ui) fn sync_panels(&mut self, cx: &mut Context<Self>) {
        let session = self.plugins().window();
        let mounts = session.panel_mounts();
        let docs = session.text_sessions();
        let updates = session.take_panel_updates();
        self.panels.mounts.retain(|_, m| m.plugin.is_none());
        self.panels
            .mounts
            .extend(mounts.into_iter().map(|m| (m.mount_id, m.into())));
        self.panels.deck.entries.retain(|(key, _)| match key {
            Native(_) => true,
            Mounted(id) => self.panels.mounts.contains_key(id),
        });
        self.text_inputs.form_fields.retain(|k, _| {
            !k.starts_with("dock:")
                || self
                    .panels
                    .mounts
                    .keys()
                    .any(|id| k.starts_with(&format!("dock:{}:", id.0)))
        });
        let gone = self
            .panels
            .docs
            .iter()
            .filter(|(id, d)| {
                d.info.local.is_none() && !d.orphan && !docs.iter().any(|s| s.id == **id)
            })
            .map(|(id, d)| (*id, d.dirty(self)))
            .collect::<Vec<_>>();
        for (id, dirty) in gone {
            if dirty {
                let d = self.panels.docs.get_mut(&id).unwrap();
                d.orphan = true;
                d.notebook = Default::default();
                d.delivery.timer = None;
                d.delivery.flight = None;
                self.panels.confirm = Some(id);
            } else {
                self.remove_document(id);
            }
        }
        for info in docs {
            if let Some(d) = self.panels.docs.get_mut(&info.id)
                && d.info.markdown != info.markdown
            {
                d.info.markdown = info.markdown;
                d.preview = Default::default();
                d.notebook = Default::default();
                if info.markdown.is_none() {
                    d.caption_target = None;
                    dismiss_markdown_tools(&mut self.text_inputs, &d.key, &d.caption_key());
                    self.drop_hidden_field();
                }
            }
            self.panels.docs.entry(info.id).or_insert_with(|| {
                let d = Document::new(info.into());
                self.text_inputs.form_fields.insert(
                    d.key.clone(),
                    TextInputState::document(
                        String::new(),
                        matches!(d.info.content, Content::ReadOnly { .. }),
                        iris_api::TEXT_DOCUMENT_BYTES,
                    ),
                );
                d
            });
        }
        self.update_limits();
        for update in updates {
            match update {
                PanelUpdate::Activate(id) => self.activate_mounted_panel(id, cx),
                PanelUpdate::Close(id) => self.request_panel_close(id, cx),
                PanelUpdate::Write {
                    session,
                    request,
                    base,
                    edit,
                    text,
                } => {
                    let Some(d) = self.panels.docs.get_mut(&session).filter(|d| !d.orphan) else {
                        continue;
                    };
                    let Some(field) = self.text_inputs.form_fields.get_mut(&d.key) else {
                        continue;
                    };
                    let selection = d.selection.take();
                    let result = text
                        .and_then(|s| {
                            apply_edit(field, &d.info.content, base.0, edit, &s, selection)
                        })
                        .err()
                        .unwrap_or(ResultCode::Applied);
                    let revision = field.area.as_ref().unwrap().revision;
                    if base.0 == 0 && result == ResultCode::Applied {
                        d.delivery.accepted = revision;
                    }
                    let _ = self.plugins().window().text_result(
                        session,
                        request,
                        WireU64(revision),
                        result,
                    );
                    self.update_limits();
                    if matches!(edit, TextEdit::InsertAtSelection { .. }) {
                        self.schedule_change(session, cx);
                    }
                }
                PanelUpdate::Receipt {
                    session,
                    delivery,
                    revision,
                    outcome,
                } => self.receipt(session, delivery, revision.0, Some(outcome), cx),
            }
        }
        self.reconcile_page(cx);
        self.reconcile_note_jobs(cx);
        self.notify_ui(cx);
    }
    fn activate_mounted_panel(&mut self, id: Id, cx: &mut Context<Self>) {
        self.activate_panel(Mounted(id), cx);
        // Nothing is playing, so the note has the window to itself.
        if self.playback_view().kind().is_none()
            && !self.panels.page.is_set()
            && !self.media_load_pending()
        {
            self.expand_panel(id, cx);
        }
    }
    fn update_limits(&mut self) {
        let mut sizes = BTreeMap::<&str, (usize, usize)>::new();
        for d in self.panels.docs.values() {
            if let Some(f) = self.text_inputs.form_fields.get(&d.key) {
                let (bytes, editors) = sizes.entry(d.info.owner.as_str()).or_default();
                *bytes += f.text().len();
                *editors += usize::from(matches!(d.info.content, Content::Editor { .. }));
            }
        }
        for d in self.panels.docs.values() {
            let attachments = d
                .info
                .markdown
                .filter(|m| m.video_frame)
                .and_then(|_| notebook::asset_dir(self, d));
            if let Some(f) = self.text_inputs.form_fields.get_mut(&d.key) {
                let len = f.text().len();
                let (size, editors) = sizes[d.info.owner.as_str()];
                if matches!(d.info.content, Content::Editor { .. }) {
                    f.trim_history(2 * iris_api::TEXT_WINDOW_BYTES / editors);
                }
                if let Some(a) = &mut f.area {
                    a.markdown = d.info.markdown.is_some();
                    a.time_links = d.info.markdown.is_some_and(|m| m.time_links);
                    a.attachments = attachments;
                    a.limit = iris_api::TEXT_DOCUMENT_BYTES
                        .min(iris_api::TEXT_WINDOW_BYTES.saturating_sub(size - len));
                }
            }
        }
    }
    fn remove_document(&mut self, id: Id) {
        if self.panels.confirm == Some(id) {
            self.panels.confirm = None;
            self.panels.closing = None;
        }
        if let Some(d) = self.panels.docs.remove(&id) {
            for key in d
                .search_keys()
                .into_iter()
                .chain([d.caption_key(), d.reader_key(), d.key])
            {
                self.text_inputs.form_fields.remove(&key);
                if self.text_inputs.active_form_key.as_ref() == Some(&key) {
                    self.text_inputs.clear_active_form();
                    self.chrome.pending_focus_reconcile = true;
                }
            }
        }
    }
    pub(in crate::ui) fn panel_key_visible(&self, key: &str) -> bool {
        self.visible_field_panel(key).is_some()
    }

    fn panel_input_blocked(&self) -> bool {
        self.panels.confirm.is_some()
            || self.has_trusted_modal()
            || self.overlays.has_menu_or_modal()
            || self.has_floating_plugin_modal()
    }

    // Preview links and pending edits belong to the document even when its
    // text field is absent from the dispatch tree.
    fn visible_document_panel(&self, d: &Document) -> Option<PanelKey> {
        if self.panel_input_blocked() || d.orphan || d.revision(self) == 0 {
            return None;
        }
        match d.mount() {
            Some(id) => self.panel_visible(id).then_some(Mounted(id)),
            None => self
                .is_form_key_visible(&format!("sb:{}:{}", d.info.owner.as_str(), d.info.field))
                .then_some(Native(SidebarMode::Browse)),
        }
    }

    pub(super) fn visible_field_panel(&self, key: &str) -> Option<PanelKey> {
        if key.starts_with("doc:") {
            let d = self
                .panels
                .docs
                .values()
                .find(|d| d.visible_field(key, self))?;
            return self.visible_document_panel(d);
        }
        if !key.starts_with("dock:") || self.panel_input_blocked() {
            return None;
        }
        self.panels
            .mounts
            .keys()
            .copied()
            .find(|id| key.starts_with(&format!("dock:{}:", id.0)) && self.panel_visible(*id))
            .map(Mounted)
    }
    pub(in crate::ui) fn seek_active_document(
        &mut self,
        ms: u64,
        media: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if let Some(key) = self.text_inputs.active_form_key.as_ref()
            && let Some((&id, _)) = self
                .panels
                .docs
                .iter()
                .find(|(_, d)| &d.key == key && d.info.markdown.is_some_and(|m| m.time_links))
        {
            self.note_seek(id, ms, media, cx);
        }
    }
    pub(in crate::ui) fn document_edited(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.text_inputs.active_form_key.as_ref() else {
            return;
        };
        let Some((&id, _)) = self.panels.docs.iter().find(|(_, d)| &d.key == key) else {
            return;
        };
        self.update_limits();
        self.schedule_change(id, cx);
    }
    pub(super) fn resume_changes(&mut self, cx: &mut Context<Self>) {
        for id in self.panels.docs.keys().copied().collect::<Vec<_>>() {
            self.schedule_change(id, cx);
        }
    }
    fn schedule_change(&mut self, id: Id, cx: &mut Context<Self>) {
        let Some(d) = self.panels.docs.get(&id) else {
            return;
        };
        if !d.automatic()
            || !d.dirty(self)
            || d.delivery.flight.is_some()
            || d.delivery.error.is_some()
            || self.visible_document_panel(d).is_none()
            || self.text_inputs.form_fields[&d.key].marked_range.is_some()
        {
            return;
        }
        let d = self.panels.docs.get_mut(&id).unwrap();
        let now = Instant::now();
        let first = *d.delivery.first.get_or_insert(now);
        let wait = Duration::from_millis(500)
            .min((first + Duration::from_secs(3)).saturating_duration_since(now));
        d.delivery.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |shell, cx| {
                if let Some(d) = shell.panels.docs.get(&id)
                    && shell.visible_document_panel(d).is_some()
                {
                    shell.submit_document(id, Cause::Change, cx);
                }
            });
        }));
    }
    pub(in crate::ui) fn submit_document(&mut self, id: Id, cause: Cause, cx: &mut Context<Self>) {
        let Some(d) = self.panels.docs.get(&id).filter(|d| !d.orphan) else {
            return;
        };
        if d.delivery.flight.is_some() {
            self.panels.docs.get_mut(&id).unwrap().delivery.again = true;
            return;
        }
        let revision = d.revision(self);
        let Some(f) = self.text_inputs.form_fields.get(&d.key) else {
            return;
        };
        if f.marked_range.is_some() || revision == 0 {
            return;
        }
        if d.info.local.is_some() {
            self.save_note(id, revision, cx);
            return;
        }
        let result = self
            .plugins()
            .window()
            .submit_text(id, WireU64(revision), cause, f.text());
        let state = &mut self.panels.docs.get_mut(&id).unwrap().delivery;
        state.first = None;
        state.timer = None;
        state.error = None;
        if let Ok(delivery) = result {
            state.flight = Some((delivery, revision));
            state.timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(10))
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.receipt(id, delivery, revision, None, cx)
                });
            }));
        } else {
            state.error = Some("提交繁忙")
        }
        self.notify_ui(cx);
    }
    fn receipt(
        &mut self,
        id: Id,
        delivery: Id,
        rev: u64,
        outcome: Option<TextSubmitOutcome>,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = self.panels.docs.get_mut(&id) else {
            return;
        };
        if !d.delivery.resolve(delivery, rev, outcome) {
            return;
        }
        let again = std::mem::take(&mut d.delivery.again);
        let d = &self.panels.docs[&id];
        if !d.dirty(self) {
            self.finish_document_save(id, cx);
        } else if outcome == Some(TextSubmitOutcome::Accepted) {
            if again {
                self.submit_document(id, Cause::Submit, cx);
            } else {
                self.schedule_change(id, cx);
            }
        }
        self.notify_ui(cx);
    }
    fn finish_document_save(&mut self, id: Id, cx: &mut Context<Self>) {
        if self.panels.confirm == Some(id) {
            self.panels.confirm = None;
            if let Some(mount) = self.panels.closing.take() {
                self.request_panel_close(mount, cx);
            }
        }
    }
    pub(in crate::ui) fn invoke_panel_widget(
        &mut self,
        target: (Id, WireU64),
        action: &str,
        value: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (mount, rev) = target;
        if !self.panel_visible(mount) {
            return;
        }
        let active = self.text_inputs.active_form_key.as_ref();
        let editor = self
            .panels
            .docs
            .values_mut()
            .filter(|d| {
                !d.orphan
                    && d.mount() == Some(mount)
                    && matches!(d.info.content, Content::Editor { .. })
            })
            .max_by_key(|d| Some(&d.key) == active)
            .and_then(|d| {
                let f = self.text_inputs.form_fields.get(&d.key)?;
                d.selection = Some(f.selected_range.clone());
                Some(EditorTarget {
                    session_id: d.info.id,
                    revision: WireU64(f.area.as_ref()?.revision),
                })
            });
        if self
            .app
            .panel_action(mount, rev, action.into(), value, editor)
            .is_err()
        {
            self.show_error_toast("操作未送达", cx);
        }
    }
    pub(in crate::ui) fn unsaved_document(&self) -> Option<Id> {
        self.panels
            .docs
            .iter()
            .find_map(|(&id, d)| d.dirty(self).then_some(id))
    }
    pub(in crate::ui) fn guard_documents(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(id) = self.unsaved_document() {
            self.panels.confirm = Some(id);
            self.panels.closing = None;
            self.notify_ui(cx);
            true
        } else {
            false
        }
    }
    pub(super) fn request_panel_close(&mut self, id: Id, cx: &mut Context<Self>) {
        if let Some((&doc, _)) = self
            .panels
            .docs
            .iter()
            .find(|(_, d)| d.mount() == Some(id) && d.dirty(self))
        {
            self.panels.confirm = Some(doc);
            self.panels.closing = Some(id);
        } else if self
            .panels
            .mounts
            .get(&id)
            .is_some_and(|m| m.plugin.is_none())
        {
            self.close_note(id, cx);
        } else {
            self.plugins().window().close_panel(id);
            self.sync_panels(cx);
        }
        self.notify_ui(cx);
    }
    fn resolve_close(&mut self, id: Id, discard: bool, cx: &mut Context<Self>) {
        self.panels.confirm = None;
        if discard {
            if let Some(d) = self.panels.docs.get(&id) {
                if d.info.local.is_some() {
                    self.close_note(id, cx);
                    self.panels.closing = None;
                } else if d.orphan {
                    self.remove_document(id);
                } else {
                    let key = d.key.clone();
                    let read = matches!(d.info.content, Content::ReadOnly { .. });
                    self.text_inputs.form_fields.insert(
                        key,
                        TextInputState::document(
                            String::new(),
                            read,
                            iris_api::TEXT_DOCUMENT_BYTES,
                        ),
                    );
                    self.panels.docs.get_mut(&id).unwrap().delivery = Default::default();
                    if self.panels.closing.is_none() {
                        let _ = self.plugins().window().retry_text(id);
                    }
                }
            }
            if let Some(mount) = self.panels.closing.take() {
                self.request_panel_close(mount, cx);
            }
        } else {
            self.panels.closing = None;
        }
        if self.panels.confirm.is_none() {
            self.panels.confirm = self
                .panels
                .docs
                .iter()
                .find(|(_, d)| d.orphan)
                .map(|(&k, _)| k);
        }
        self.notify_ui(cx);
    }
}

pub(in crate::ui) fn confirmation(model: &Entity<WindowShell>, cx: &App) -> Option<AnyElement> {
    let shell = model.read(cx);
    let id = shell.panels.confirm?;
    let d = shell.panels.docs.get(&id)?;
    let t = ThemeTokens::of(cx);
    let title = if d.orphan {
        "文档已失效，请复制保留草稿"
    } else {
        "有尚未保存的编辑"
    };
    let key = d.key.clone();
    Some(
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(gpui::rgba(0x00000080))
            .flex()
            .items_center()
            .justify_center()
            .child(
                vstack(12.)
                    .w(px(376.))
                    .max_w_full()
                    .rounded(t.radius_md)
                    .bg(t.panel)
                    .p(px(16.))
                    .text_color(t.text)
                    .child(title)
                    .child(format!(
                        "{} / {} · {} B",
                        d.info.owner.as_str(),
                        d.info.field,
                        shell.text_inputs.form_fields[&key].text().len()
                    ))
                    .child(
                        hstack(5.)
                            .flex_wrap()
                            .child(chip_button("draft-copy", "复制", false, t).on_click(
                                model_listener(model, move |s, _, _, cx| {
                                    if let Some(f) = s.text_inputs.form_fields.get(&key) {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            f.text().into(),
                                        ));
                                    }
                                }),
                            ))
                            .child(chip_button("draft-discard", "放弃", false, t).on_click(
                                model_listener(model, move |s, _, _, cx| {
                                    s.resolve_close(id, true, cx)
                                }),
                            ))
                            .when(!d.orphan, |row| {
                                row.child(
                                    chip_button("draft-cancel", "继续编辑", false, t).on_click(
                                        model_listener(model, move |s, _, _, cx| {
                                            s.resolve_close(id, false, cx)
                                        }),
                                    ),
                                )
                                .child(
                                    chip_button("draft-submit", "保存", true, t).on_click(
                                        model_listener(model, move |s, _, _, cx| {
                                            s.submit_document(id, Cause::Save, cx)
                                        }),
                                    ),
                                )
                            }),
                    )
                    .when_some(d.delivery.error, |el, msg| el.child(msg)),
            )
            .into_any_element(),
    )
}

/// The Markdown editor that fills a panel on its own.
fn filling_document(m: &PanelMount) -> Option<&String> {
    match m.widgets.first()? {
        Widget::Document {
            id,
            markdown: Some(_),
            height: iris_api::TextAreaHeight::Fill,
            content: Content::Editor { .. },
            ..
        } => Some(id),
        _ => None,
    }
}
/// Only a panel that is one document can expand to the whole window.
pub(super) fn fills_panel(m: &PanelMount) -> bool {
    filling_document(m).is_some()
}
pub(in crate::ui::plugin_ui) fn primary(shell: &WindowShell, mount: Id) -> Option<&Document> {
    let m = shell.panels.mounts.get(&mount)?;
    let id = filling_document(m)?;
    shell.panels.docs.values().find(|d| {
        !d.orphan && d.mount() == Some(mount) && d.info.field == *id && d.revision(shell) > 0
    })
}
pub(in crate::ui::plugin_ui) fn footer(
    model: &Entity<WindowShell>,
    d: &Document,
    extra: Option<AnyElement>,
    cx: &App,
) -> Option<AnyElement> {
    notebook::tools(model, d, extra, cx)
}
pub(super) fn document_actions(
    mut header: gpui::Div,
    model: &Entity<WindowShell>,
    d: &Document,
    width: f32,
    cx: &App,
) -> gpui::Div {
    let shell = model.read(cx);
    let t = ThemeTokens::of(cx);
    if d.tab() != reading::Tab::Body {
        return header;
    }
    let markdown = d.info.markdown.is_some();
    let session = d.info.id;
    if matches!(d.info.content, Content::Editor { .. }) {
        let status = if d.delivery.flight.is_some() {
            "提交中"
        } else if let Some(e) = d.delivery.error {
            e
        } else if d.dirty(shell) {
            if d.info.local.is_some() {
                "未保存"
            } else {
                "未提交"
            }
        } else if d.delivery.accepted > 1 {
            if d.info.local.is_some() {
                "已保存"
            } else {
                "已提交"
            }
        } else {
            ""
        };
        header = header.when(
            !markdown || width >= 280. || d.delivery.error.is_some(),
            |h| {
                h.child(
                    div()
                        .max_w(px(80.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(status),
                )
            },
        );
    }
    if d.info.markdown.is_some() {
        let preview = d.preview.show;
        if !preview && width >= 240. && matches!(d.info.content, Content::Editor { .. }) {
            header = header.child(
                Button::compact_icon(format!("md-find-{}", session.0), Icon::Search, t)
                    .selected(d.searching(shell))
                    .tooltip(tip("查找", None))
                    .on_click(model_listener(model, move |s, _, w, cx| {
                        if let Some(doc) = s.panels.docs.get(&session) {
                            let key = doc.key.clone();
                            s.open_note_find(&key, w, cx);
                        }
                    })),
            );
        }
        if matches!(d.info.content, Content::Editor { .. }) && d.show_editor(width) {
            header = header.child(
                tool(
                    format!("view-options-{}", session.0),
                    "Aa",
                    d.view_options,
                    t,
                )
                .tooltip(tip("阅读与源码", None))
                .on_click(model_listener(model, move |s, _, _, cx| {
                    if let Some(d) = s.panels.docs.get_mut(&session) {
                        d.view_options = !d.view_options;
                        s.notify_ui(cx);
                    }
                })),
            );
        }
        header = header.child(
            Button::compact_icon(format!("md-preview-{}", session.0), Icon::Preview, t)
                .selected(preview)
                .tooltip(tip(if preview { "原文" } else { "预览" }, None))
                .on_click(model_listener(model, move |shell, _, window, cx| {
                    if let Some(doc) = shell.panels.docs.get_mut(&session) {
                        if shell.text_inputs.form_fields[&doc.key]
                            .marked_range
                            .is_some()
                        {
                            return;
                        }
                        doc.preview.show = !doc.preview.show;
                        if !doc.show_editor(width)
                            && shell
                                .text_inputs
                                .active_form_key
                                .as_deref()
                                .is_some_and(|key| doc.owns_editor_field(key))
                        {
                            shell.text_inputs.clear_active_form();
                            shell.focus.focus(window, cx);
                        }
                        shell.notify_ui(cx);
                    }
                })),
        );
    }
    if matches!(d.info.content, Content::Editor { .. }) {
        let save = if markdown {
            Button::ghost(format!("submit-{}", session.0), t)
                .h(t.control_h_sm)
                .min_w(t.control_h_sm)
                .rounded(px(6.))
                .when(d.dirty(shell), |b| b.bg(t.hover))
                .child(icon_px(
                    Icon::Check,
                    px(16.),
                    if d.dirty(shell) { t.text } else { t.text_dim },
                ))
                .tooltip(tip(
                    if d.info.local.is_some() {
                        "保存笔记"
                    } else {
                        "提交笔记"
                    },
                    None,
                ))
        } else {
            chip_button(format!("submit-{}", session.0), "提交", true, t)
        };
        header = header.child(save.on_click(model_listener(model, move |s, _, _, cx| {
            s.submit_document(session, Cause::Submit, cx)
        })));
    }
    header
}

pub(in crate::ui) fn text_area(
    model: &Entity<WindowShell>,
    pid: Option<&str>,
    surface: TextSurface,
    widget: &Widget,
    window: &Window,
    width: f32,
    cx: &App,
) -> AnyElement {
    use crate::ui::kit::text_field::{FormEnterCallback, TextFieldSpec, render_text_field};
    let Widget::Document {
        id,
        label,
        placeholder,
        height,
        content,
        ..
    } = widget
    else {
        unreachable!()
    };
    let shell = model.read(cx);
    let t = ThemeTokens::of(cx);
    let doc = shell.panels.docs.values().find(|d| {
        !matches!(content, Content::Form { .. })
            && !d.orphan
            && d.info.local.is_none().then_some(d.info.owner.as_str()) == pid
            && d.info.surface == surface
            && d.info.field == *id
    });
    let merged = doc.is_some_and(|d| {
        d.mount()
            .and_then(|id| primary(shell, id))
            .is_some_and(|main| main.info.id == d.info.id)
    });
    let markdown = doc.is_some_and(|d| d.info.markdown.is_some());
    let mut header = hstack(3.)
        .w_full()
        .min_w_0()
        .flex_none()
        .when(markdown, |h| h.pl(px(8.)).h(px(34.)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .when(markdown, |h| {
                    h.text_size(t.text_lg + px(3.))
                        .font_weight(gpui::FontWeight::BOLD)
                })
                .child(crate::ui::kit::ellipsis_text(label.clone())),
        );
    let mut submit: Option<FormEnterCallback> = None;
    let key = if let Content::Form { .. } = content {
        let Some((owner, m)) = shell.plugins().window().active_modal() else {
            return div().into_any_element();
        };
        submit = Some(Rc::new(|s, w, cx| {
            s.submit_active_plugin_modal(None, w, cx)
        }));
        format!("modal:{owner}:{}:{id}", m.id)
    } else {
        let Some(d) = doc else {
            return header.child("文档不可用").into_any_element();
        };
        let session = d.info.id;
        if d.revision(shell) == 0 {
            return header
                .child(
                    chip_button(format!("retry-{}", session.0), "重试载入", false, t).on_click(
                        model_listener(model, move |s, _, _, _| {
                            let _ = s.plugins().window().retry_text(session);
                        }),
                    ),
                )
                .into_any_element();
        }
        if !merged {
            header = document_actions(header, model, d, width, cx);
        }
        if matches!(content, Content::Editor { .. }) {
            let callback: FormEnterCallback =
                Rc::new(move |s, _, cx| s.submit_document(session, Cause::Submit, cx));
            submit = Some(callback);
        } else if let Some(a) = shell.text_inputs.form_fields[&d.key].area.as_ref()
            && a.scroll.max.get() > a.scroll.y.get() + 1.
        {
            let scroll = a.scroll.clone();
            header = header.child(
                chip_button(format!("tail-{}", session.0), "回到底部", false, t).on_click(
                    model_listener(model, move |s, _, _, cx| {
                        scroll.y.set(scroll.max.get());
                        s.notify_ui(cx);
                    }),
                ),
            );
        }
        d.key.clone()
    };
    let error = shell
        .text_inputs
        .form_fields
        .get(&key)
        .and_then(|f| f.area.as_ref())
        .is_some_and(|a| a.overflow);
    let fill = matches!(height, iris_api::TextAreaHeight::Fill);
    let slash = (shell.text_inputs.active_form_key.as_ref() == Some(&key))
        .then(|| shell.text_inputs.form_fields.get(&key)?.slash_menu())
        .flatten();
    let mut spec = TextFieldSpec::form(
        key,
        None,
        placeholder.clone().unwrap_or_default(),
        false,
        submit,
    );
    spec.borderless = markdown && !error;
    spec.height = match height {
        iris_api::TextAreaHeight::Rows { count } => {
            px(14. + f32::from(*count) * (f32::from(t.text_md) * 1.5).ceil())
        }
        _ => px(0.),
    };
    let size = spec.height;
    let show_editor = doc.is_none_or(|d| d.show_editor(width));
    if let Some(d) = doc {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        d.toolbar.set([0.; 4]);
        d.editor_mounted.set(show_editor);
    }
    let editor = || {
        let field = render_text_field(model, spec, Some(window), cx);
        if !markdown {
            return field;
        }
        div()
            .relative()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .when(fill, |v| v.flex_1().min_h(px(54.)))
            .when(!fill, |v| v.h(size))
            .child(field)
            .children(doc.and_then(|d| selection::toolbar(model, d, window, cx)))
            .into_any_element()
    };
    let body = if let Some(doc) = doc.filter(|d| d.preview.show && d.info.markdown.is_some()) {
        let preview =
            markdown::render(model, doc, if show_editor { width / 2. } else { width }, cx);
        hstack(8.)
            .w_full()
            .min_w_0()
            .min_h_0()
            .when(fill, |b| b.flex_1())
            .when(!fill, |b| b.h(size))
            .when(show_editor, |b| {
                b.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(editor()),
                )
            })
            .child(preview)
            .into_any_element()
    } else {
        editor()
    };
    vstack(5.)
        .w_full()
        .min_w_0()
        .text_size(t.text_sm)
        .text_color(t.text)
        .when(fill, |d| d.h_full().min_h(px(92.)))
        .when(!merged, |v| v.child(header))
        .children(
            doc.filter(|d| d.searching(shell))
                .map(|d| find::bar(model, d, window, cx)),
        )
        .when_some(doc.filter(|d| d.automatic()), |v, d| {
            v.child(format!("编辑内容会自动发给 {}", d.info.owner))
        })
        .children(
            doc.filter(|d| {
                (d.view_options || slash.is_some()) && d.info.markdown.is_some() && show_editor
            })
            .map(|d| {
                use crate::ui::kit::text_buffer::markdown::FORMATS;
                let session = d.info.id;
                let mut row = hstack(2.).w_full().flex_wrap();
                if let Some(selected) = slash {
                    for (index, (label, action)) in FORMATS.into_iter().enumerate() {
                        row = row.child(
                            tool(
                                format!("md-{}-{label}", session.0),
                                label,
                                selected == index,
                                t,
                            )
                            .tooltip(crate::ui::kit::tip(label, None))
                            .on_click(model_listener(
                                model,
                                move |s, _, w, cx| {
                                    let Some(doc) = s.panels.docs.get(&session) else {
                                        return;
                                    };
                                    let key = doc.key.clone();
                                    let Some(input) = s.text_inputs.form_fields.get_mut(&key)
                                    else {
                                        return;
                                    };
                                    if input.marked_range.is_some() {
                                        return;
                                    }
                                    input.format_markdown(action);
                                    s.focus_form_field(key, None, false, w, cx);
                                    w.notify_text_input_changed(&s.text_inputs.form_focus);
                                    s.document_edited(cx);
                                    s.notify_ui(cx);
                                },
                            )),
                        );
                    }
                } else if let Some(a) = shell.text_inputs.form_fields[&d.key].area.as_ref() {
                    #[derive(Clone, Copy)]
                    enum Mode {
                        Source,
                        Focus,
                        Dim,
                        Center,
                        Zoom(i8),
                    }

                    for (label, mode, active) in [
                        ("源码", Mode::Source, a.source_mode),
                        ("专注", Mode::Focus, d.focus_mode),
                        ("段落", Mode::Dim, a.paragraph_focus),
                        ("打字机", Mode::Center, a.typewriter),
                        ("A−", Mode::Zoom(-1), false),
                        ("A+", Mode::Zoom(1), false),
                    ] {
                        row = row.child(
                            tool(format!("view-{}-{label}", session.0), label, active, t).on_click(
                                model_listener(model, move |s, _, w, cx| {
                                    let Some(doc) = s.panels.docs.get_mut(&session) else {
                                        return;
                                    };
                                    let key = doc.key.clone();
                                    let Some(input) = s.text_inputs.form_fields.get_mut(&key)
                                    else {
                                        return;
                                    };
                                    if input.marked_range.is_some() {
                                        return;
                                    }
                                    let Some(area) = input.area.as_mut() else {
                                        return;
                                    };
                                    match mode {
                                        Mode::Source => area.source_mode = !area.source_mode,
                                        Mode::Focus => {
                                            doc.focus_mode = !doc.focus_mode;
                                            doc.view_options = false;
                                        }
                                        Mode::Dim => area.paragraph_focus = !area.paragraph_focus,
                                        Mode::Center => area.typewriter = !area.typewriter,
                                        Mode::Zoom(by) => area.zoom = (area.zoom + by).clamp(-2, 6),
                                    }
                                    area.scroll.reveal.set(true);
                                    s.focus_form_field(key, None, false, w, cx);
                                    s.notify_ui(cx);
                                }),
                            ),
                        );
                    }
                }
                row
            }),
        )
        .child(body)
        .children(
            doc.filter(|_| !merged)
                .and_then(|d| notebook::tools(model, d, None, cx)),
        )
        .when(error, |v| v.child("超过文本容量，本次输入未写入"))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plain_text_refresh_dismisses_markdown_tools_without_changing_the_document() {
        let mut inputs = TextInputBuffers::default();
        let mut field = TextInputState::document("正文".into(), false, 4096);
        field.select_all();
        let area = field.area.as_mut().unwrap();
        area.searching = true;
        area.crop = Some((0, Default::default()));
        inputs.form_fields.insert("doc:1".into(), field);
        inputs
            .form_fields
            .insert("doc:1:caption".into(), TextInputState::with_text("草稿"));
        dismiss_markdown_tools(&mut inputs, "doc:1", "doc:1:caption");
        assert!(!inputs.form_fields.contains_key("doc:1:caption"));
        let editor = &inputs.form_fields["doc:1"];
        assert_eq!(editor.text(), "正文");
        assert_eq!(editor.selected_range, 0.."正文".len());
        let area = editor.area.as_ref().unwrap();
        assert!(!area.searching);
        assert!(area.crop.is_none());
    }
    #[test]
    fn stale_receipts_cannot_acknowledge_new_edits() {
        let mut d = Delivery {
            accepted: 1,
            flight: Some((Id(5), 2)),
            ..Default::default()
        };
        assert!(!d.resolve(Id(4), 2, Some(TextSubmitOutcome::Accepted)));
        assert!(!d.resolve(Id(5), 3, Some(TextSubmitOutcome::Accepted)));
        assert_eq!(d.accepted, 1);
        assert!(d.resolve(Id(5), 2, None));
        assert_eq!(d.accepted, 1);
        assert!(!d.resolve(Id(5), 2, Some(TextSubmitOutcome::Accepted)));
    }
    #[test]
    fn document_edits_are_atomic_and_grapheme_aligned() {
        let content = Content::ReadOnly {
            document_id: "d".into(),
            media: None,
            follow_tail: true,
        };
        let mut f = TextInputState::document(String::new(), true, 30);
        let edit = TextEdit::Replace { text_blob: Id(1) };
        apply_edit(&mut f, &content, 0, edit, "e\u{301}\n汉字", None).unwrap();
        f.insert_paste("invalid");
        assert_eq!(f.text(), "e\u{301}\n汉字");
        assert_eq!(
            apply_edit(
                &mut f,
                &content,
                1,
                TextEdit::Splice {
                    start: 0,
                    end: 1,
                    text_blob: Id(2)
                },
                "",
                None
            ),
            Err(ResultCode::RangeInvalid)
        );
        assert_eq!(
            apply_edit(&mut f, &content, 0, edit, "", None),
            Err(ResultCode::StaleHandle)
        );
        apply_edit(
            &mut f,
            &content,
            1,
            TextEdit::Append { text_blob: Id(3) },
            "。",
            None,
        )
        .unwrap();
        assert_eq!(f.text(), "e\u{301}\n汉字。");
    }
}
