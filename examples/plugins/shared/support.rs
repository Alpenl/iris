//! Offline fixtures shared by the three content examples. No URLs, credentials,
//! user input or media paths are recorded in the simulated service's journal.
use iris_plugin_sdk::{
    api::{
        Widget,
        content::{
            CollectionChange, CollectionRead, CollectionReason, CollectionRow, ContentAction,
            ContentOutcome, ContentScope, ContentTarget,
        },
        v2::{Generation, HostCommand, HostEvent, Id, SidebarTab, WireU64},
    },
    serde_json::Value,
    ui,
    window::WindowMap,
};

pub fn route<S: Default>(
    windows: &mut WindowMap<S>,
    event: HostEvent<Value>,
    scope: ContentScope,
    handle: impl FnOnce(&mut S, Generation, HostEvent<Value>) -> Vec<HostCommand>,
) -> Vec<HostCommand> {
    match event {
        HostEvent::Window {
            window,
            generation,
            body,
        } => windows
            .route(
                window,
                generation,
                |session, old, new| {
                    if old.context != new.context
                        || (scope == ContentScope::Media && old.media != new.media)
                    {
                        *session = S::default();
                    }
                },
                |session| handle(session, generation, *body),
            )
            .unwrap_or_default(),
        HostEvent::WindowClosed { window } => {
            windows.remove(window);
            vec![]
        }
        HostEvent::Shutdown => {
            windows.clear();
            vec![]
        }
        _ => vec![],
    }
}

pub fn open(panel: HostCommand) -> Vec<HostCommand> {
    vec![
        panel,
        ui::playback::focus_sidebar(Some(true), Some(SidebarTab::Browse)),
    ]
}

pub fn editor(key: &str, action: &str, hint: &str) -> Widget {
    let mut area = ui::text_area("editor", key, action);
    if let Widget::TextArea {
        max_chars,
        placeholder,
        ..
    } = &mut area
    {
        *max_chars = 240;
        *placeholder = hint.to_owned();
    }
    area
}

pub fn submission<'a>(action: &'a ContentAction, key: &str) -> Option<&'a str> {
    let ContentTarget::Editor {
        id,
        draft_key,
        modal_id: None,
    } = &action.target
    else {
        return None;
    };
    let input = action.input.as_ref()?;
    (id == "editor"
        && draft_key == key
        && input.attachments.is_empty()
        && !input.text.trim().is_empty()
        && input.text.chars().count() <= 240
        && iris_plugin_sdk::api::manifest::validate_text(&input.text, 1024).is_ok())
    .then_some(input.text.as_str())
}

pub fn rejected(action: &ContentAction) -> Vec<HostCommand> {
    vec![ui::content_result(
        action,
        ContentOutcome::Rejected,
        Some("请核对目标和内容，或先核对上次写入。示例最多保存 16 条内容。".into()),
    )]
}

/// Small ordered results, with no reordering inside a query. A new sort or
/// filter gets a new data key and thus a new mount. Store identities only.
#[derive(Default)]
pub struct Rows {
    mount: Option<Id>,
    revision: WireU64,
    keys: Vec<(String, WireU64)>,
}

impl Rows {
    pub fn refresh(&self) -> Option<HostCommand> {
        self.mount
            .map(|mount_id| HostCommand::CollectionChanged { mount_id })
    }

    pub fn read(&mut self, read: &CollectionRead, rows: Vec<CollectionRow>) -> HostCommand {
        let next = rows
            .iter()
            .map(|r| (r.key.clone(), r.revision))
            .collect::<Vec<_>>();
        let changes = if self.mount != Some(read.mount_id)
            || self.revision != read.base_revision
            || read.reason == CollectionReason::Restore
        {
            if rows.is_empty() && read.base_revision.0 == 0 {
                vec![]
            } else {
                vec![CollectionChange::Reset { rows }]
            }
        } else {
            let mut edits = Vec::new();
            for (key, _) in &self.keys {
                if next.iter().all(|(k, _)| k != key) {
                    edits.push(CollectionChange::Remove { key: key.clone() });
                }
            }
            for (index, row) in rows.into_iter().enumerate() {
                match self.keys.iter().find(|(key, _)| *key == row.key) {
                    None => edits.push(CollectionChange::Insert {
                        after: index.checked_sub(1).map(|i| next[i].0.clone()),
                        rows: vec![row],
                    }),
                    Some((_, version)) if *version != row.revision => {
                        edits.push(CollectionChange::Replace { row })
                    }
                    _ => {}
                }
            }
            edits
        };
        let reply = ui::collection_batch(read, changes, false, false);
        if matches!(reply, HostCommand::CollectionError { .. }) {
            return reply;
        }
        self.mount = Some(read.mount_id);
        self.keys = next;
        if let HostCommand::CollectionBatch { batch } = &reply {
            self.revision = batch.revision;
        }
        reply
    }
}

#[cfg(test)]
pub fn submit(id: u64, action_id: &str, key: &str, text: &str) -> ContentAction {
    ContentAction {
        invocation_id: Id(id),
        action_id: action_id.into(),
        target: ContentTarget::Editor {
            id: "editor".into(),
            draft_key: key.into(),
            modal_id: None,
        },
        input: Some(iris_plugin_sdk::api::content::ContentInput {
            text: text.into(),
            revision: WireU64(1),
            attachments: vec![],
        }),
    }
}
