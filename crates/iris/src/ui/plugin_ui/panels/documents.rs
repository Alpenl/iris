#[cfg(any(debug_assertions, feature = "devtools"))]
mod probes;

// Leave the production element tree untouched, including the control's hit handlers.
macro_rules! note_control {
    ($doc:expr, $key:expr, $element:expr $(,)?) => {{
        let element = $element;
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let element = $doc.measure($key, element);
        element
    }};
}

mod find;
mod menu;
use crate::ui::kit::{ButtonSize, ButtonVariant};
use crate::ui::{draft, window_manager::draft_close::Closing};
use iris_core::locale::UiLocale;
pub(super) use menu::Menu;
mod local;
mod reading;
use local::DocumentInfo;
pub(in crate::ui::plugin_ui) use reading::{history_list, native_contents};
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

/// Reopening even the same draft creates a new decision. A painted button in
/// another window cannot consume the new request or discard a newer revision.
#[derive(Clone)]
pub(super) struct CloseRequest {
    document: Id,
    after: Option<Closing>,
    panel: Option<Id>,
}

#[derive(Clone)]
struct DraftPrompt {
    request: Rc<CloseRequest>,
    revision: u64,
    flight: Option<(Id, u64)>,
}

impl DraftPrompt {
    fn current(
        &self,
        request: Option<&Rc<CloseRequest>>,
        revision: u64,
        flight: Option<(Id, u64)>,
    ) -> bool {
        request.is_some_and(|r| Rc::ptr_eq(&self.request, r))
            && self.revision == revision
            && self.flight == flight
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeliveryError {
    Conflict,
    Save,
    Privacy,
    Rejected,
    Unknown,
    Busy,
}
impl DeliveryError {
    fn label(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Conflict => loc.pick("这篇笔记在别处改过", "This note changed elsewhere"),
            Self::Save => loc.pick(
                "没保存成功，内容还在",
                "Couldn’t save. Your edits are here.",
            ),
            Self::Privacy => loc.pick(
                "隐私模式下暂停保存媒体笔记",
                "Media note saving is paused in private mode",
            ),
            Self::Rejected => loc.pick(
                "没有提交成功，内容还在",
                "Submission rejected. Your edits are here.",
            ),
            Self::Unknown => loc.pick(
                "结果未知，请先核对再提交",
                "Check the result before resubmitting",
            ),
            Self::Busy => loc.pick("提交繁忙，请重试", "Busy. Try again."),
        }
    }
}

#[derive(Default)]
pub(super) struct Delivery {
    accepted: u64,
    flight: Option<(Id, u64)>,
    error: Option<DeliveryError>,
    queued: Option<(u64, Cause)>,
    first: Option<Instant>,
    timer: Option<gpui::Task<()>>,
}

#[derive(Debug, PartialEq, Eq)]
enum Receipt {
    Stale,
    Failed,
    Saved,
    Edited,
    Submit(Cause),
}

fn ready_revision(field: &TextInputState) -> Option<u64> {
    let revision = field.area.as_ref()?.revision;
    (revision > 0 && field.marked_range.is_none()).then_some(revision)
}

impl Delivery {
    fn debounce(&mut self, now: Instant) -> Duration {
        let first = *self.first.get_or_insert(now);
        Duration::from_millis(500)
            .min((first + Duration::from_secs(3)).saturating_duration_since(now))
    }

    // A second explicit save applies only to the revision the user requested.
    // Automatic edits are debounced separately once the active request ends.
    fn defer(&mut self, revision: u64, cause: Cause) -> bool {
        let Some((_, pending)) = self.flight else {
            return false;
        };
        if pending != revision && cause != Cause::Change {
            self.queued = Some((revision, cause));
        }
        true
    }

    fn resolve(
        &mut self,
        id: Id,
        revision: u64,
        outcome: Option<TextSubmitOutcome>,
        current: Option<u64>,
    ) -> Receipt {
        if self.flight != Some((id, revision)) {
            return Receipt::Stale;
        }
        self.flight = None;
        self.timer = None;
        let queued = self.queued.take();
        self.error = match outcome {
            Some(TextSubmitOutcome::Accepted) => None,
            Some(TextSubmitOutcome::Rejected) => Some(DeliveryError::Rejected),
            None => Some(DeliveryError::Unknown),
        };
        if self.error.is_some() {
            return Receipt::Failed;
        }
        self.accepted = revision;
        if current == Some(revision) {
            Receipt::Saved
        } else if let Some((requested, cause)) = queued
            && current == Some(requested)
        {
            Receipt::Submit(cause)
        } else {
            Receipt::Edited
        }
    }
}

pub(in crate::ui::plugin_ui) struct Document {
    pub info: DocumentInfo,
    pub key: String,
    delivery: Delivery,
    orphan: bool,
    selection: Option<Range<usize>>,
    caption_target: Option<(selection::SelectionTarget, f32)>,
    pub(super) menu: Option<Menu>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    controls: probes::Controls,
    focus_mode: bool,
    preview: markdown::Preview,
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
            menu: None,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            controls: Default::default(),
            focus_mode: false,
            preview: Default::default(),
            editor_mounted: Default::default(),
            notebook: Default::default(),
        }
    }
    fn show_editor(&self) -> bool {
        !self.preview.show
    }
    fn owns_editor_field(&self, key: &str) -> bool {
        self.key == key || (self.caption_target.is_some() && self.caption_key() == key)
    }
    fn visible_field(&self, key: &str, shell: &WindowShell) -> bool {
        if self.info.local.is_some() && self.history_key() == key {
            return self.menu == Some(Menu::Notes) || shell.page_lists_notes(self.info.id);
        }
        if self.tab() != reading::Tab::Body {
            return self.reader_key() == key;
        }
        if self.editor_mounted.get() && self.owns_editor_field(key) {
            return true;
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
    pub(super) fn has_panel_menu(&self, shell: &WindowShell) -> bool {
        self.info.markdown.is_some() && self.revision(shell) != 0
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
        self.caption_target.is_some() || self.body_dirty(shell)
    }
    fn body_dirty(&self, shell: &WindowShell) -> bool {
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
fn dismiss_markdown_tools(inputs: &mut TextInputBuffers, editor: &str) {
    // If the plugin drops Markdown support mid-edit, keep the pending
    // caption visible for copying or cancellation.
    if let Some(area) = inputs
        .form_fields
        .get_mut(editor)
        .and_then(|f| f.area.as_mut())
    {
        area.searching = false;
        area.clear_frame_selection();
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
    field.insert_paste(text);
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
 format!(r#"{{{},"preview":{},"source":{},{},"image":{:?},"cropping":{},"scale":{},"painted":{},"layouts":{},"paints":{},"scroll":{},"session":{},"mount":{},"bytes":{},"revision":{},"accepted":{},"pending":{},"failed":{},"orphan":{},"focused":{},"bounds":{:?}}}"#,d.diagnostics(),d.preview.show,a.source_mode,d.probe_state(self, f),rect,a.crop.is_some(),f.selected_frame().map_or(0,|f|f.picture.percent),a.scroll.painted_revision.get(),a.scroll.layouts.get(),a.scroll.paints.get(),a.scroll.y.get(),d.info.id.0,d.mount().unwrap_or_default().0,f.text().len(),a.revision,d.delivery.accepted,d.delivery.flight.is_some(),d.delivery.error.is_some(),d.orphan,self.text_inputs.active_form_key()==Some(&d.key),a.scroll.bounds.get())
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
        self.panels.prune_unmounted();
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
                self.ask_document_close(id, None);
            } else {
                self.remove_document(id);
            }
        }
        for info in docs {
            if let Some(d) = self.panels.docs.get_mut(&info.id)
                && d.info.markdown != info.markdown
            {
                d.info.markdown = info.markdown;
                d.menu = None;
                d.preview = Default::default();
                d.notebook = Default::default();
                if info.markdown.is_none() {
                    dismiss_markdown_tools(&mut self.text_inputs, &d.key);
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
                *bytes += f.reserved_bytes();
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
                let len = f.reserved_bytes();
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
        self.panels
            .confirm
            .take_if(|request| request.document == id);
        if let Some(d) = self.panels.docs.remove(&id) {
            for key in d.search_keys().into_iter().chain([
                d.caption_key(),
                d.reader_key(),
                d.history_key(),
                d.key,
            ]) {
                self.text_inputs.form_fields.remove(&key);
                if self.text_inputs.active_form_key() == Some(&key) {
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
        self.prompt_covers_forms()
            || self.overlays.has_menu_or_modal()
            || self.has_floating_plugin_modal()
    }

    // Preview links and pending edits belong to the document even when its
    // text field is absent from the dispatch tree.
    fn visible_document_panel(&self, d: &Document) -> Option<PanelKey> {
        if self.panel_input_blocked()
            || d.orphan
            || (d.revision(self) == 0 && d.info.local.is_none())
        {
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
            if d.revision(self) == 0 && d.history_key() != key {
                return None;
            }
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
        if let Some(key) = self.text_inputs.active_form_key()
            && let Some((&id, _)) = self
                .panels
                .docs
                .iter()
                .find(|(_, d)| d.key == key && d.info.markdown.is_some_and(|m| m.time_links))
        {
            self.note_seek(id, ms, media, cx);
        }
    }
    pub(in crate::ui) fn document_edited(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.text_inputs.active_form_key() else {
            return;
        };
        let Some((&id, _)) = self.panels.docs.iter().find(|(_, d)| d.key == key) else {
            return;
        };
        if let Some(d) = self.panels.docs.get_mut(&id) {
            d.menu = None;
        }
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
        let local = d.info.local.is_some();
        if !d.body_dirty(self)
            || d.orphan
            || d.delivery.flight.is_some()
            || d.delivery.error == Some(DeliveryError::Conflict)
            || (!local
                && (!d.automatic()
                    || d.delivery.error.is_some()
                    || self.visible_document_panel(d).is_none()))
            || self.text_inputs.form_fields[&d.key].marked_range.is_some()
        {
            return;
        }
        let revision = d.revision(self);
        let d = self.panels.docs.get_mut(&id).unwrap();
        let wait = d.delivery.debounce(Instant::now());
        d.delivery.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |shell, cx| {
                if let Some(d) = shell.panels.docs.get(&id)
                    && d.revision(shell) == revision
                    && d.body_dirty(shell)
                    && (d.info.local.is_some() || shell.visible_document_panel(d).is_some())
                {
                    shell.submit_document(id, Cause::Change, cx);
                }
            });
        }));
    }
    pub(in crate::ui) fn submit_document(&mut self, id: Id, cause: Cause, cx: &mut Context<Self>) {
        if cause != Cause::Change && !self.finish_caption_for(id, true, None, cx) {
            return;
        }
        let Some(d) = self.panels.docs.get_mut(&id).filter(|d| !d.orphan) else {
            return;
        };
        let Some(f) = self.text_inputs.form_fields.get(&d.key) else {
            return;
        };
        let Some(revision) = ready_revision(f) else {
            return;
        };
        if d.delivery.defer(revision, cause) {
            return;
        }
        if d.info.local.is_some() {
            self.save_note(id, revision, cause == Cause::Change, cx);
            return;
        }
        if d.delivery.error == Some(DeliveryError::Unknown) {
            if cause == Cause::Change || self.draft_dialog.is_some() {
                return;
            }
            // A retry from the close sheet is bound to that exact request.
            let request = self.panels.confirm.clone();
            let version = f.area.as_ref().map(|area| area.version());
            let dialog = draft::Dialog::repeat(self.ui_locale(), move |s, _, cx| {
                let current = match (&request, &s.panels.confirm) {
                    (Some(a), Some(b)) => Rc::ptr_eq(a, b) && a.document == id,
                    (None, None) => true,
                    _ => false,
                };
                if current
                    && let Some(doc) = s.panels.docs.get(&id)
                    && !doc.orphan
                    && doc.delivery.flight.is_none()
                    && doc.delivery.error == Some(DeliveryError::Unknown)
                    && let Some(field) = s.text_inputs.form_fields.get(&doc.key)
                    && ready_revision(field) == Some(revision)
                    && field.area.as_ref().map(|area| area.version()) == version
                {
                    s.send_document(id, revision, cause, cx);
                }
            });
            self.show_draft_dialog(dialog, cx);
            return;
        }
        self.send_document(id, revision, cause, cx);
    }

    fn send_document(&mut self, id: Id, revision: u64, cause: Cause, cx: &mut Context<Self>) {
        let f = &self.text_inputs.form_fields[&self.panels.docs[&id].key];
        let result = self
            .plugins()
            .window()
            .submit_text(id, WireU64(revision), cause, f.text());
        let state = &mut self.panels.docs.get_mut(&id).unwrap().delivery;
        state.first = None;
        state.timer = None;
        if let Ok(delivery) = result {
            state.error = None;
            state.flight = Some((delivery, revision));
            state.timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(10))
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.receipt(id, delivery, revision, None, cx)
                });
            }));
        } else if state.error != Some(DeliveryError::Unknown) {
            state.error = Some(DeliveryError::Busy)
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
        let current = self
            .text_inputs
            .form_fields
            .get(&d.key)
            .and_then(ready_revision);
        match d.delivery.resolve(delivery, rev, outcome, current) {
            Receipt::Stale => return,
            Receipt::Failed => {}
            Receipt::Saved => self.finish_document_save(id, cx),
            Receipt::Edited => self.schedule_change(id, cx),
            Receipt::Submit(cause) => self.submit_document(id, cause, cx),
        }
        self.notify_ui(cx);
    }
    fn finish_document_save(&mut self, id: Id, cx: &mut Context<Self>) {
        if let Some(request) = self
            .panels
            .confirm
            .take_if(|request| request.document == id)
        {
            if let Some(mount) = request.panel {
                self.request_panel_close(mount, cx);
            } else if let Some(intent) = request.after.clone() {
                intent.resume(self, cx);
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
        let active = self.text_inputs.active_form_key();
        let editor = self
            .panels
            .docs
            .values_mut()
            .filter(|d| {
                !d.orphan
                    && d.mount() == Some(mount)
                    && matches!(d.info.content, Content::Editor { .. })
            })
            .max_by_key(|d| Some(d.key.as_str()) == active)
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
    pub(in crate::ui) fn has_document_confirmation(&self) -> bool {
        self.draft_dialog.is_some() || self.panels.confirm.is_some()
    }

    fn ask_document_close(&mut self, document: Id, panel: Option<Id>) {
        if let Some(d) = self.panels.docs.get(&document)
            && let Some(field) = self.text_inputs.form_fields.get_mut(&d.key)
        {
            field.finish_composition();
        }
        self.panels.confirm = Some(Rc::new(CloseRequest {
            document,
            panel,
            after: None,
        }));
    }

    // Window close, app quit, updater restart and the panel close button all use
    // the same synchronous check. Only local files may be written by a close.
    fn flush_notes(&mut self, mount: Option<Id>, cx: &mut Context<Self>) -> bool {
        let captions: Vec<_> = self
            .panels
            .docs
            .iter()
            .filter_map(|(&id, d)| {
                (d.caption_target.is_some()
                    && !d.orphan
                    && mount.is_none_or(|m| self.owns_note(m, d)))
                .then_some(id)
            })
            .collect();
        for id in captions {
            if !self.finish_caption_for(id, true, None, cx) {
                return false;
            }
        }
        let dirty = self
            .panels
            .docs
            .iter()
            .filter(|(_, d)| {
                d.info.local.is_some()
                    && mount.is_none_or(|id| self.owns_note(id, d))
                    && d.dirty(self)
            })
            .map(|(&id, _)| id)
            .collect::<Vec<_>>();
        for id in dirty {
            let d = &self.panels.docs[&id];
            let Some(revision) = ready_revision(&self.text_inputs.form_fields[&d.key]) else {
                self.show_error_toast(
                    self.ui_locale()
                        .pick("请先结束输入法组字", "Finish composing before closing"),
                    cx,
                );
                return false;
            };
            self.save_note(id, revision, false, cx);
            if self.panels.docs.get(&id).is_some_and(|d| d.dirty(self)) {
                if self.panels.deck.get(Mounted(id)).is_none() {
                    self.activate_note(id, cx);
                }
                self.ask_document_close(id, mount.map(|_| id));
                self.notify_ui(cx);
                return false;
            }
        }
        true
    }

    pub(in crate::ui) fn guard_documents(
        &mut self,
        intent: &Closing,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.has_document_confirmation() {
            return true;
        }
        if self.flush_notes(None, cx) {
            let Some(id) = self.unsaved_document() else {
                return false;
            };
            self.ask_document_close(id, None);
            self.notify_ui(cx);
        }
        // Only a newly created request may inherit a close/quit/restart.
        // In particular, cancelling an existing panel prompt never quits Iris.
        if let Some(request) = self.panels.confirm.as_mut() {
            Rc::make_mut(request).after = Some(intent.clone());
        }
        true
    }
    pub(super) fn request_panel_close(&mut self, id: Id, cx: &mut Context<Self>) {
        if self.has_document_confirmation() || !self.flush_notes(Some(id), cx) {
            return;
        }
        if let Some((&doc, _)) = self
            .panels
            .docs
            .iter()
            .find(|(_, d)| d.mount() == Some(id) && d.dirty(self))
        {
            self.ask_document_close(doc, Some(id));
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
    pub(in crate::ui) fn capture_document_prompt_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let escape = event.keystroke.key == "escape" && !event.keystroke.modifiers.modified();
        if self.has_trusted_modal() {
            return false;
        }
        if self.has_document_confirmation() {
            if escape && !event.is_held {
                self.cancel_document_close(window, cx);
            }
        } else if !escape || !self.guard_plugin_form_escape(event.is_held, window, cx) {
            return false;
        }
        cx.stop_propagation();
        true
    }

    pub(in crate::ui) fn cancel_document_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draft_dialog.take().is_some() {
            self.reconcile_input_focus(window, cx);
            self.notify_ui(cx);
            return;
        }
        let Some(request) = self.panels.confirm.as_ref() else {
            return;
        };
        let Some(doc) = self
            .panels
            .docs
            .get_mut(&request.document)
            .filter(|d| !d.orphan)
        else {
            return;
        };
        if doc
            .delivery
            .queued
            .is_some_and(|(_, cause)| cause == Cause::Save)
        {
            doc.delivery.queued = None;
        }
        let key = doc.key.clone();
        self.panels.confirm = None;
        self.offer_orphaned_draft();
        if self.is_player_window(window) {
            self.reconcile_input_focus(window, cx);
        }
        // The close button may have blurred the editor before the prompt
        // captured focus. Resume only an editor mounted in this native window.
        if !self.text_inputs.is_any_focused(window)
            && self.text_inputs.active_form_key().is_none()
            && let Some(panel) = self.visible_field_panel(&key)
            && match self.detached_owner(panel) {
                None => self.is_player_window(window),
                Some(child) => self
                    .detached_window(child, cx)
                    .is_some_and(|h| h.window_id() == window.window_handle().window_id()),
            }
        {
            self.text_inputs.focus_form(key, window, cx);
        }
        self.notify_ui(cx);
    }

    fn discard_document(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.panels.confirm.take() else {
            return;
        };
        let id = request.document;
        if let Some(d) = self.panels.docs.get_mut(&id) {
            if d.info.local.is_some() {
                let next = self.panels.docs.iter().find_map(|(&other, doc)| {
                    (other != id && self.owns_note(id, doc) && doc.dirty(self)).then_some(other)
                });
                self.close_note(id, cx);
                if let Some(next) = next {
                    self.activate_note(next, cx);
                    if request.panel.is_some() {
                        self.request_panel_close(next, cx);
                    }
                }
            } else if d.orphan {
                self.remove_document(id);
            } else {
                let key = d.key.clone();
                let read = matches!(d.info.content, Content::ReadOnly { .. });
                if self.text_inputs.active_form_key() == Some(&key) {
                    self.text_inputs.clear_active_form();
                }
                self.text_inputs.form_fields.insert(
                    key,
                    TextInputState::document(String::new(), read, iris_api::TEXT_DOCUMENT_BYTES),
                );
                d.delivery = Default::default();
                if let Some(mount) = request.panel {
                    self.request_panel_close(mount, cx);
                } else {
                    let _ = self.plugins().window().retry_text(id);
                }
            }
        }
        self.offer_orphaned_draft();
        self.notify_ui(cx);
        if let Some(intent) = request.after.clone() {
            intent.resume(self, cx);
        }
    }

    fn offer_orphaned_draft(&mut self) {
        if self.panels.confirm.is_none()
            && let Some((&id, _)) = self.panels.docs.iter().find(|(_, d)| d.orphan)
        {
            self.ask_document_close(id, None);
        }
    }
}

pub(in crate::ui) fn confirmation(model: &Entity<WindowShell>, cx: &App) -> Option<AnyElement> {
    let shell = model.read(cx);
    if let Some(dialog) = &shell.draft_dialog {
        return Some(dialog.render(model, cx));
    }
    let request = shell.panels.confirm.as_ref()?;
    let id = request.document;
    let d = shell.panels.docs.get(&id)?;
    let prompt = DraftPrompt {
        request: Rc::clone(request),
        revision: d.revision(shell),
        flight: d.delivery.flight,
    };
    let guarded = |action: fn(&mut WindowShell, Id, &mut Window, &mut Context<WindowShell>)| {
        let prompt = prompt.clone();
        model_listener(model, move |s, _: &gpui::ClickEvent, window, cx| {
            if s.top_overlay_layer()
                == Some(crate::ui::state::ActiveOverlayLayer::DocumentConfirmation)
                && s.draft_dialog.is_none()
                && let Some(doc) = s.panels.docs.get(&id)
                && prompt.current(
                    s.panels.confirm.as_ref(),
                    doc.revision(s),
                    doc.delivery.flight,
                )
            {
                action(s, id, window, cx);
            }
        })
    };
    let t = ThemeTokens::of(cx);
    let loc = shell.ui_locale();
    let local = d.info.local.is_some();
    let busy = d.delivery.flight.is_some();
    let failed = d.delivery.error.is_some();
    let (title, message) = if d.orphan {
        let name = shell.app.plugins().display_name(&d.info.owner);
        let count = shell.text_inputs.form_fields[&d.key]
            .text()
            .graphemes(true)
            .count();
        if loc.is_zh() {
            (
                format!("「{name}」已无法接收草稿"),
                format!("未提交的 {count} 个字留不住，需要的话先复制。"),
            )
        } else {
            (
                format!("{name} can no longer receive this draft"),
                format!("Copy the {count} unsent characters before discarding."),
            )
        }
    } else if local {
        (
            loc.pick("这篇笔记还没保存成功", "Couldn’t save this note")
                .to_owned(),
            loc.pick(
                "现在关闭，刚写的内容会丢。",
                "Closing now will lose your changes.",
            )
            .to_owned(),
        )
    } else {
        let name = d
            .mount()
            .and_then(|mount| shell.panels.mounts.get(&mount))
            .map(|m| m.spec.title.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| shell.app.plugins().display_name(&d.info.owner));
        if failed {
            (
                if loc.is_zh() {
                    format!("「{name}」没存上")
                } else {
                    format!("Couldn’t save “{name}”")
                },
                loc.pick(
                    "你写的还在。可以重试，或回去把它复制出来。",
                    "Your changes are still here. Retry or return to the document to copy them.",
                )
                .to_owned(),
            )
        } else {
            (
                if loc.is_zh() {
                    format!("保存对「{name}」的修改")
                } else {
                    format!("Save changes to “{name}”")
                },
                loc.pick(
                    "不保存的话，这次写的会丢掉。",
                    "You’ll lose your changes if you don’t save.",
                )
                .to_owned(),
            )
        }
    };
    let body = vstack(8.)
        .w_full()
        .child(message)
        .when_some(d.delivery.error.filter(|_| !d.orphan), |body, error| {
            body.child(div().text_color(t.danger).child(error.label(loc)))
        })
        .when(local || d.orphan, |body| {
            body.child(
                tool("draft-copy", loc.pick("复制全文", "Copy all"), false, t)
                    .on_click(guarded(|s, id, _, cx| s.copy_document(id, cx))),
            )
        });
    let discard = Button::text(
        "draft-discard",
        if local {
            loc.pick("不保存并关闭", "Close without saving")
        } else if d.orphan {
            loc.pick("丢掉草稿", "Discard draft")
        } else if failed {
            loc.pick("丢掉", "Discard")
        } else {
            loc.pick("不保存", "Don’t Save")
        },
        ButtonVariant::Danger,
        ButtonSize::Md,
        t,
    )
    .disabled(busy)
    .on_click(guarded(|s, _, _, cx| s.discard_document(cx)));
    let cancel = Button::text(
        "draft-cancel",
        loc.pick("继续编辑", "Keep Editing"),
        ButtonVariant::Secondary,
        ButtonSize::Md,
        t,
    )
    .on_click(guarded(|s, _, w, cx| s.cancel_document_close(w, cx)));
    let row = hstack(8.).w_full().flex_none().flex_wrap().justify_end();
    let actions = if d.orphan {
        // With no live editor, keep standalone Copy available for verification
        // before the user decides to close. GPUI cannot confirm clipboard writes.
        row.child(discard).child(div().flex_1()).child(
            Button::text(
                "draft-copy-close",
                loc.pick("复制并关闭", "Copy and Close"),
                ButtonVariant::Primary,
                ButtonSize::Md,
                t,
            )
            .on_click(guarded(|s, id, _, cx| {
                if let Some(text) = s.document_copy_text(id) {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    s.discard_document(cx);
                }
            })),
        )
    } else if local {
        row.child(cancel).child(discard)
    } else {
        row.child(discard)
            .child(div().flex_1())
            .child(cancel)
            .child(
                Button::text(
                    "draft-submit",
                    if failed {
                        loc.pick("重试", "Retry")
                    } else {
                        loc.pick("保存", "Save")
                    },
                    ButtonVariant::Primary,
                    ButtonSize::Md,
                    t,
                )
                .busy(busy)
                .on_click(guarded(|s, id, _, cx| {
                    s.submit_document(id, Cause::Save, cx)
                })),
            )
    };
    Some(draft::card(
        (Rc::as_ptr(request), prompt.revision, busy, failed),
        title,
        body,
        actions,
        t,
    ))
}

impl WindowShell {
    fn document_copy_text(&self, id: Id) -> Option<String> {
        let d = self.panels.docs.get(&id)?;
        let mut text = self.text_inputs.form_fields.get(&d.key)?.text().to_owned();
        if let Some(caption) = self.text_inputs.form_fields.get(&d.caption_key()) {
            text.push_str("\n\n");
            text.push_str(caption.text());
        }
        Some(text)
    }

    fn copy_document(&self, id: Id, cx: &mut Context<Self>) {
        if let Some(text) = self.document_copy_text(id) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
    }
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
        !d.orphan
            && d.mount() == Some(mount)
            && d.info.field == *id
            && (d.revision(shell) > 0 || d.info.local.is_some())
    })
}
pub(in crate::ui::plugin_ui) fn footer(
    model: &Entity<WindowShell>,
    d: &Document,
    extra: Option<AnyElement>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let s = model.read(cx);
    let id = d.info.id;
    if d.revision(s) == 0 {
        return extra;
    }
    let local = d.info.local.is_some();
    let loc = s.ui_locale();
    let t = ThemeTokens::of(cx);
    let mut section = vstack(4.).w_full().flex_none();
    let mut visible = false;
    if !d.preview.show || d.notebook.busy() {
        let selection = (d.tab() == reading::Tab::Body && !d.notebook.busy())
            .then(|| selection::toolbar(model, d, window, cx))
            .flatten();
        if let Some(tools) = selection.or_else(|| notebook::tools(model, d, cx)) {
            section = section.child(tools);
            visible = true;
        }
    }
    if !local
        && matches!(d.info.content, Content::Editor { .. })
        && (!d.automatic() || d.delivery.error.is_some())
    {
        let busy = d.delivery.flight.is_some();
        let label = if busy {
            loc.pick("提交中", "Submitting")
        } else if d.delivery.error.is_some() {
            loc.pick("再次提交", "Resubmit")
        } else {
            loc.pick("提交", "Submit")
        };
        let field = &s.text_inputs.form_fields[&d.key];
        section = section.child(
            hstack(6.)
                .w_full()
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(div().flex_1().when(d.dirty(s) && !busy, |v| {
                    v.child(loc.pick("还没提交", "Not submitted"))
                }))
                .child(
                    Button::text(
                        ("submit", id.0),
                        label,
                        ButtonVariant::Primary,
                        ButtonSize::Sm,
                        t,
                    )
                    .disabled(field.marked_range.is_some())
                    .busy(busy)
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.submit_document(id, Cause::Submit, cx)
                    })),
                ),
        );
        visible = true;
    }
    if let Some(group) = extra {
        section = section.child(group);
        visible = true;
    }
    visible.then(|| section.into_any_element())
}

pub(super) fn document_actions(
    header: gpui::Div,
    model: &Entity<WindowShell>,
    d: &Document,
    cx: &App,
) -> gpui::Div {
    menu::header(header, model, d, cx)
}

fn error_bar(model: &Entity<WindowShell>, d: &Document, cx: &App) -> Option<AnyElement> {
    let error = d.delivery.error?;
    let shell = model.read(cx);
    let loc = shell.ui_locale();
    let t = ThemeTokens::of(cx);
    let id = d.info.id;
    let revision = d.revision(shell);
    let conflict = error == DeliveryError::Conflict;
    let mut row = hstack(4.)
        .w_full()
        .flex_none()
        .flex_wrap()
        .text_size(t.text_sm)
        .child(div().size(px(6.)).bg(t.danger))
        .child(div().flex_1().min_w_0().child(error.label(loc)));
    if d.info.local.is_some() && !conflict {
        row = row.child(
            note_control!(
                d,
                "retry",
                tool(("retry-note", id.0), loc.pick("重试", "Retry"), false, t)
            )
            .on_click(model_listener(model, move |s, _, _, cx| {
                s.save_note(id, revision, false, cx)
            })),
        );
    }
    let copy = if conflict {
        loc.pick("复制我的", "Copy mine")
    } else {
        loc.pick("复制全文", "Copy all")
    };
    row = row.child(
        note_control!(d, "copy", tool(("copy-note", id.0), copy, false, t)).on_click(
            model_listener(model, move |s, _, _, cx| s.copy_document(id, cx)),
        ),
    );
    if conflict {
        let armed = shell.is_confirming(&format!("reopen-note:{}:{revision}", id.0));
        let label = if armed {
            loc.pick("确认载入磁盘版本", "Use disk version")
        } else {
            loc.pick("重新打开", "Reopen")
        };
        row = row.child(
            note_control!(
                d,
                if armed { "confirm-reopen" } else { "reopen" },
                tool(("reopen-note", id.0), label, armed, t)
            )
            .tooltip(tip(
                loc.pick(
                    "载入磁盘版本，可撤销恢复草稿",
                    "Load disk version. Undo restores your draft.",
                ),
                None,
            ))
            .on_click(model_listener(model, move |s, _, _, cx| {
                s.reload_note(id, revision, cx)
            })),
        );
    }
    Some(row.into_any_element())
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
    let loc = shell.ui_locale();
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
        let Some((owner, m, session)) = shell.plugins().window().active_modal_session() else {
            return div().into_any_element();
        };
        submit = Some(super::super::submit_callback(session, None));
        format!("modal:{owner}:{}:{id}", m.id)
    } else {
        let Some(d) = doc else {
            return header
                .child(loc.pick("文档不可用", "Document unavailable"))
                .into_any_element();
        };
        let session = d.info.id;
        if d.revision(shell) == 0 {
            return header
                .child(
                    chip_button(
                        format!("retry-{}", session.0),
                        loc.pick("重新读取", "Reload"),
                        false,
                        t,
                    )
                    .on_click(model_listener(model, move |s, _, _, _| {
                        let _ = s.plugins().window().retry_text(session);
                    })),
                )
                .into_any_element();
        }
        if !merged {
            header = document_actions(header, model, d, cx);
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
                chip_button(
                    format!("tail-{}", session.0),
                    loc.pick("回到底部", "Back to bottom"),
                    false,
                    t,
                )
                .on_click(model_listener(model, move |s, _, _, cx| {
                    scroll.y.set(scroll.max.get());
                    s.notify_ui(cx);
                })),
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
    let mut spec = TextFieldSpec::form(
        key,
        None,
        if doc.is_some_and(|d| d.info.local.is_some()) {
            loc.pick("写点什么", "Write something").into()
        } else {
            placeholder.clone().unwrap_or_default()
        },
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
    if let Some(d) = doc {
        d.editor_mounted.set(d.show_editor());
    }
    let body = if let Some(d) = doc.filter(|d| d.preview.show && markdown) {
        hstack(0.)
            .w_full()
            .min_w_0()
            .min_h_0()
            .when(fill, |v| v.flex_1())
            .when(!fill, |v| v.h(size))
            .child(markdown::render(model, d, width, cx))
            .into_any_element()
    } else {
        render_text_field(model, spec, Some(window), cx)
    };
    vstack(5.)
        .relative()
        .w_full()
        .min_w_0()
        .text_size(t.text_sm)
        .text_color(t.text)
        .when(fill, |d| d.flex_1().min_h(px(54.)))
        .when(!merged, |v| v.child(header))
        .children(doc.and_then(|d| error_bar(model, d, cx)))
        .when_some(doc.filter(|d| d.automatic()), |v, d| {
            let name = shell.app.plugins().display_name(&d.info.owner);
            let label = if loc.is_zh() {
                format!("写的内容会自动发给「{name}」")
            } else {
                format!("Your edits are sent to {name} automatically")
            };
            v.child(
                div()
                    .text_size(t.text_xs)
                    .text_color(t.text_muted)
                    .child(label),
            )
        })
        .children(
            doc.filter(|d| d.searching(shell) && !d.preview.show)
                .map(|d| find::bar(model, d, window, cx)),
        )
        .child(body)
        .children(
            doc.filter(|d| d.caption_target.is_some() && d.show_editor())
                .map(|d| selection::caption_bar(model, d, window, cx)),
        )
        .children(
            doc.filter(|_| !merged)
                .and_then(|d| footer(model, d, None, window, cx)),
        )
        .when(error, |v| {
            v.child(loc.pick(
                "超过文本容量，本次输入未写入",
                "Input too long. Nothing was inserted.",
            ))
        })
        .children(
            doc.filter(|d| d.info.local.is_none())
                .and_then(|d| menu::overlay(model, d, window, cx)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_blur_delivers_one_revision_without_submitting_an_active_preedit() {
        let mut inputs = TextInputBuffers::default();
        let owner = gpui::WindowId::from(1_u64);
        let other = gpui::WindowId::from(2_u64);
        let key = "doc:1";
        let mut field = TextInputState::document("草稿".into(), false, 64);
        field.area.as_mut().unwrap().revision = 1;
        field.replace_and_mark_utf16(None, "pin", None);
        inputs.form_fields.insert(key.into(), field);
        inputs.select_form(key.into(), Some(owner));

        // A submit button or another native window can run before blur.
        assert_eq!(ready_revision(&inputs.form_fields[key]), None);
        assert!(!inputs.clear_form_in_window(other));
        let editor = inputs.active_form_mut().unwrap();
        editor.replace_and_mark_utf16(None, "拼", None);
        assert_eq!(ready_revision(editor), None);

        assert!(inputs.finish_document_composition());
        assert_eq!(inputs.active_form_key(), Some(key));
        assert_eq!(ready_revision(&inputs.form_fields[key]), Some(2));
        assert!(inputs.clear_active_form());
        let editor = inputs.form_fields.get_mut(key).unwrap();
        assert!(!editor.finish_composition());
        assert_eq!(ready_revision(editor), Some(2));
        assert_eq!(editor.text(), "草稿拼");
        assert!(editor.undo());
        assert_eq!(editor.text(), "草稿");
    }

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
        dismiss_markdown_tools(&mut inputs, "doc:1");
        assert_eq!(inputs.form_fields["doc:1:caption"].text(), "草稿");
        let editor = &inputs.form_fields["doc:1"];
        assert_eq!(editor.text(), "正文");
        assert_eq!(editor.selected_range, 0.."正文".len());
        let area = editor.area.as_ref().unwrap();
        assert!(!area.searching);
        assert!(area.crop.is_none());
    }
    #[test]
    fn document_close_confirmation_expires_on_edit_save_or_cancel() {
        let open = || {
            Rc::new(CloseRequest {
                document: Id(3),
                after: None,
                panel: Some(Id(4)),
            })
        };
        let request = open();
        let prompt = DraftPrompt {
            request: Rc::clone(&request),
            revision: 2,
            flight: None,
        };
        assert!(prompt.current(Some(&request), 2, None));
        assert!(!prompt.current(Some(&request), 3, None));
        assert!(!prompt.current(Some(&request), 2, Some((Id(7), 2))));
        assert!(!prompt.current(None, 2, None));
        assert!(!prompt.current(Some(&open()), 2, None));
    }

    #[test]
    fn autosave_waits_for_a_pause_but_bounds_continuous_typing() {
        let mut state = Delivery::default();
        let start = Instant::now();
        assert_eq!(state.debounce(start), Duration::from_millis(500));
        assert_eq!(
            state.debounce(start + Duration::from_millis(2800)),
            Duration::from_millis(200)
        );
        assert_eq!(
            state.debounce(start + Duration::from_secs(4)),
            Duration::ZERO
        );
    }

    #[test]
    fn unknown_receipt_does_not_authorize_a_queued_resubmission() {
        let mut state = Delivery {
            flight: Some((Id(10), 3)),
            accepted: 2,
            ..Default::default()
        };
        assert!(state.defer(4, Cause::Save));
        assert_eq!(state.resolve(Id(10), 3, None, Some(4)), Receipt::Failed);
        assert_eq!(state.error, Some(DeliveryError::Unknown));
        assert_eq!(state.accepted, 2);
        assert!(state.queued.is_none());
        assert_eq!(
            state.resolve(Id(10), 3, Some(TextSubmitOutcome::Accepted), Some(4)),
            Receipt::Stale
        );
        assert_eq!(state.error, Some(DeliveryError::Unknown));
    }

    #[test]
    fn stale_receipts_cannot_acknowledge_new_edits() {
        let mut d = Delivery {
            accepted: 1,
            flight: Some((Id(5), 2)),
            ..Default::default()
        };
        let ok = Some(TextSubmitOutcome::Accepted);
        assert_eq!(d.resolve(Id(4), 2, ok, Some(2)), Receipt::Stale);
        assert_eq!(d.resolve(Id(5), 3, ok, Some(2)), Receipt::Stale);
        assert_eq!(d.accepted, 1);
        assert_eq!(d.resolve(Id(5), 2, None, Some(2)), Receipt::Failed);
        assert_eq!(d.accepted, 1);
        assert_eq!(d.resolve(Id(5), 2, ok, Some(2)), Receipt::Stale);
    }

    #[test]
    fn document_save_receipt_keeps_later_draft_and_retries_only_requested_revision() {
        let ok = Some(TextSubmitOutcome::Accepted);
        let mut field = TextInputState::document(String::new(), false, 100);
        field.replace_utf16(None, "甲");
        let mut d = Delivery {
            flight: Some((Id(10), 1)),
            ..Default::default()
        };
        assert_eq!(ready_revision(&field), Some(1));
        assert!(d.defer(1, Cause::Submit));
        field.replace_utf16(None, "乙");
        assert_eq!(
            d.resolve(Id(10), 1, ok, ready_revision(&field)),
            Receipt::Edited
        );
        assert_eq!(d.accepted, 1);
        assert_eq!(field.text(), "甲乙");
        assert_eq!(ready_revision(&field), Some(2));

        d.flight = Some((Id(11), 2));
        let rejected = Some(TextSubmitOutcome::Rejected);
        assert_eq!(
            d.resolve(Id(11), 2, rejected, ready_revision(&field)),
            Receipt::Failed
        );
        assert_eq!(d.accepted, 1);
        assert!(d.error.is_some());
        d.flight = Some((Id(12), 2));
        assert_eq!(
            d.resolve(Id(11), 2, ok, ready_revision(&field)),
            Receipt::Stale
        );
        assert_eq!(
            d.resolve(Id(12), 2, ok, ready_revision(&field)),
            Receipt::Saved
        );
        assert_eq!(d.accepted, 2);
        assert!(d.error.is_none());
        assert_eq!(field.text(), "甲乙");
    }

    #[test]
    fn document_queued_save_preserves_the_cause_and_does_not_follow_newer_typing() {
        for (current, expected) in [
            (Some(2), Receipt::Submit(Cause::Save)),
            (Some(3), Receipt::Edited),
            (None, Receipt::Edited), // Composition is still in progress.
        ] {
            let mut d = Delivery {
                flight: Some((Id(7), 1)),
                ..Default::default()
            };
            assert!(d.defer(2, Cause::Save));
            assert_eq!(
                d.resolve(Id(7), 1, Some(TextSubmitOutcome::Accepted), current),
                expected
            );
            assert!(d.queued.is_none());
            assert_eq!(d.accepted, 1);
        }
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
