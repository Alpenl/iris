use crate::client::Host;
pub use iris_api::{
    DockEdge, DockPanelSpec, EditorTarget, MarkdownOptions, SpeechService, TextAreaContent,
    TextAreaHeight, TextDelivery, TextEdit, TextSubmitCause, TextSubmitOutcome, TextSurface,
    TextWriteResult,
};
use iris_api::{
    FieldCondition, Widget,
    v2::{ErrorCode, HostCommand, Id, WireU64},
};

/// A tree revision of a host-issued panel mount. Layout belongs to the user.
pub struct DockPanel {
    mount_id: Id,
    revision: WireU64,
    widgets: Vec<Widget>,
}
impl DockPanel {
    pub fn new(mount_id: Id, revision: WireU64) -> Self {
        Self {
            mount_id,
            revision,
            widgets: vec![],
        }
    }
    pub fn widget(mut self, widget: Widget) -> Self {
        self.widgets.push(widget);
        self
    }
    pub fn build_command(self) -> HostCommand {
        HostCommand::SetDockPanel {
            mount_id: self.mount_id,
            revision: self.revision,
            widgets: self.widgets,
        }
    }
    pub fn open(panel_id: impl Into<String>) -> HostCommand {
        HostCommand::OpenDockPanel {
            panel_id: panel_id.into(),
        }
    }
    pub fn close(mount_id: Id) -> HostCommand {
        HostCommand::CloseDockPanel { mount_id }
    }
}

pub struct Document {
    id: String,
    label: String,
    placeholder: Option<String>,
    height: TextAreaHeight,
    content: TextAreaContent,
    markdown: Option<MarkdownOptions>,
    visible_when: Option<FieldCondition>,
}
impl Document {
    fn new(id: String, content: TextAreaContent) -> Self {
        Self {
            label: id.clone(),
            id,
            content,
            markdown: None,
            placeholder: None,
            height: TextAreaHeight::default(),
            visible_when: None,
        }
    }
    pub fn editor(id: impl Into<String>, document_id: impl Into<String>) -> Self {
        Self::new(
            id.into(),
            TextAreaContent::Editor {
                document_id: document_id.into(),
                media: None,
                delivery: TextDelivery::Submit,
            },
        )
    }
    pub fn read_only(id: impl Into<String>, document_id: impl Into<String>) -> Self {
        Self::new(
            id.into(),
            TextAreaContent::ReadOnly {
                document_id: document_id.into(),
                media: None,
                follow_tail: false,
            },
        )
    }
    pub fn form(id: impl Into<String>, value: impl Into<String>) -> Self {
        Self::new(
            id.into(),
            TextAreaContent::Form {
                value: value.into(),
            },
        )
    }
    pub fn label(mut self, value: impl Into<String>) -> Self {
        self.label = value.into();
        self
    }
    pub fn placeholder(mut self, value: impl Into<String>) -> Self {
        self.placeholder = Some(value.into());
        self
    }
    pub fn visible_when(mut self, condition: FieldCondition) -> Self {
        self.visible_when = Some(condition);
        self
    }
    /// Enable native Markdown preview, keeping the source in this editor.
    pub fn markdown(self) -> Self {
        self.markdown_with(MarkdownOptions::default())
    }
    pub fn markdown_with(mut self, options: MarkdownOptions) -> Self {
        self.markdown = Some(options);
        self
    }
    pub fn rows(mut self, count: u8) -> Self {
        self.height = TextAreaHeight::Rows { count };
        self
    }
    pub fn fill(mut self) -> Self {
        self.height = TextAreaHeight::Fill;
        self
    }
    pub fn media(mut self, id: Id) -> Self {
        if let TextAreaContent::Editor { media, .. } | TextAreaContent::ReadOnly { media, .. } =
            &mut self.content
        {
            *media = Some(id);
        }
        self
    }
    pub fn follow_tail(mut self, enabled: bool) -> Self {
        if let TextAreaContent::ReadOnly { follow_tail, .. } = &mut self.content {
            *follow_tail = enabled;
        }
        self
    }
    pub fn on_submit(self) -> Self {
        self.delivery(TextDelivery::Submit)
    }
    pub fn on_change(self) -> Self {
        self.delivery(TextDelivery::Changes)
    }
    fn delivery(mut self, mode: TextDelivery) -> Self {
        if let TextAreaContent::Editor { delivery, .. } = &mut self.content {
            *delivery = mode;
        }
        self
    }
    pub fn build(self) -> Widget {
        Widget::Document {
            id: self.id,
            label: self.label,
            placeholder: self.placeholder,
            height: self.height,
            content: self.content,
            markdown: self.markdown,
            visible_when: self.visible_when,
        }
    }
}

/// Consumes the submission attachment exactly once.
pub fn take_text(host: &mut impl Host, text_blob: Id) -> Result<String, ErrorCode> {
    String::from_utf8(host.take_blob(text_blob)?).map_err(|_| ErrorCode::InvalidArgument)
}
pub fn write_text(
    host: &mut impl Host,
    session_id: Id,
    request_id: Id,
    base_revision: WireU64,
    text: &str,
    edit: impl FnOnce(Id) -> TextEdit,
) -> Result<HostCommand, ErrorCode> {
    if text.len() > iris_api::TEXT_DOCUMENT_BYTES {
        return Err(ErrorCode::QuotaExceeded);
    }
    let text_blob = host.blob(text.as_bytes())?;
    Ok(HostCommand::WriteTextArea {
        session_id,
        request_id,
        base_revision,
        edit: edit(text_blob),
    })
}
pub fn initialize_text(
    host: &mut impl Host,
    session_id: Id,
    request_id: Id,
    text: &str,
) -> Result<HostCommand, ErrorCode> {
    write_text(
        host,
        session_id,
        request_id,
        WireU64(0),
        text,
        |text_blob| TextEdit::Replace { text_blob },
    )
}
pub fn resolve_text(
    session_id: Id,
    delivery_id: Id,
    revision: WireU64,
    outcome: TextSubmitOutcome,
) -> HostCommand {
    HostCommand::ResolveTextAreaSubmit {
        session_id,
        delivery_id,
        revision,
        outcome,
    }
}
