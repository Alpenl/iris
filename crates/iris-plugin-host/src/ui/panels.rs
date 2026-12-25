//! Window-local mount and document capabilities. Buffers live in native controls.
use super::*;
use crate::{
    hub::EventOrigin,
    instance::{Blob, next_id},
};
use iris_api::{
    DockPanelSpec, EditorTarget, TextAreaContent, TextEdit, TextSubmitCause, TextSubmitOutcome,
    TextSurface, TextWriteResult, Widget, v2::WireU64,
};
use std::sync::Weak;

#[derive(Clone)]
struct Owner {
    plugin: String,
    installation: String,
    digest: [u8; 32],
    binding: Option<Weak<Binding>>,
}
impl Owner {
    fn matches(&self, b: &Arc<Binding>) -> bool {
        b.is_live()
            && self.plugin == b.installed.plugin_id
            && self.installation == b.installed.installation_id
            && self.digest == b.installed.digest
            && self
                .binding
                .as_ref()
                .is_none_or(|w| w.ptr_eq(&Arc::downgrade(b)))
    }
    fn send(
        &self,
        client: &Client,
        event: Event,
        blob: Option<(Id, Arc<Blob>)>,
    ) -> Result<(), ErrorCode> {
        client.send_panel(
            &self.plugin,
            event,
            EventOrigin::Panel {
                installation: self.installation.clone(),
                digest: self.digest,
                binding: self.binding.clone(),
            },
            blob,
        )
    }
}
#[derive(Clone)]
pub struct PanelMount {
    pub mount_id: Id,
    pub spec: DockPanelSpec,
    pub revision: WireU64,
    pub widgets: Arc<[Widget]>,
    pub layout_file: Option<std::path::PathBuf>,
    owner: Owner,
    generation: iris_api::v2::Generation,
}
impl PanelMount {
    pub(super) fn declare(
        &mut self,
        b: &Arc<Binding>,
        revision: WireU64,
        widgets: &[Widget],
        generation: iris_api::v2::Generation,
    ) {
        self.owner.binding = Some(Arc::downgrade(b));
        self.revision = revision;
        self.generation = generation;
        self.widgets = widgets.into();
    }
    /// The generation of the current widget tree, for its own plugin only.
    pub(super) fn declared_in(&self, b: &Arc<Binding>) -> Option<iris_api::v2::Generation> {
        self.owner.matches(b).then_some(self.generation)
    }
    pub fn plugin(&self) -> &str {
        &self.owner.plugin
    }
}
#[derive(Clone)]
pub struct TextSession {
    pub id: Id,
    pub field: String,
    pub surface: TextSurface,
    pub content: TextAreaContent,
    pub markdown: Option<iris_api::MarkdownOptions>,
    owner: Owner,
}
impl TextSession {
    pub fn plugin(&self) -> &str {
        &self.owner.plugin
    }
    fn ready(&self, client: &Client) -> Result<(), ErrorCode> {
        let (document_id, _) = self.content.document().ok_or(ErrorCode::InvalidArgument)?;
        self.owner.send(
            client,
            HostEvent::TextAreaReady {
                session_id: self.id,
                field_id: self.field.clone(),
                document_id: document_id.into(),
                surface: self.surface,
            },
            None,
        )
    }
}
pub enum PanelUpdate {
    Activate(Id),
    Close(Id),
    Write {
        session: Id,
        request: Id,
        base: WireU64,
        edit: TextEdit,
        text: Result<String, TextWriteResult>,
    },
    Receipt {
        session: Id,
        delivery: Id,
        revision: WireU64,
        outcome: TextSubmitOutcome,
    },
}
#[derive(Default)]
pub(super) struct Panels {
    pub(super) mounts: BTreeMap<Id, PanelMount>,
    documents: BTreeMap<Id, TextSession>,
    pending: Vec<PanelUpdate>,
    media: Id,
}
impl Panels {
    pub(super) fn owners(&self) -> impl Iterator<Item = String> + '_ {
        self.mounts.values().map(|m| m.owner.installation.clone())
    }
    fn open(
        &mut self,
        client: &Client,
        owner: Owner,
        spec: DockPanelSpec,
    ) -> Result<Id, ErrorCode> {
        let mount_id = if let Some(m) = self.mounts.values().find(|m| {
            m.owner.installation == owner.installation
                && m.owner.digest == owner.digest
                && m.spec.id == spec.id
        }) {
            if m.revision.0 == 0 {
                owner.send(
                    client,
                    HostEvent::DockPanelOpened {
                        panel_id: spec.id,
                        mount_id: m.mount_id,
                    },
                    None,
                )?;
            }
            m.mount_id
        } else {
            if self.mounts.len() >= 16 {
                return Err(ErrorCode::QuotaExceeded);
            }
            let mount_id = Id(next_id()?);
            owner.send(
                client,
                HostEvent::DockPanelOpened {
                    panel_id: spec.id.clone(),
                    mount_id,
                },
                None,
            )?;
            self.mounts.insert(
                mount_id,
                PanelMount {
                    mount_id,
                    layout_file: client.panel_layout_path(&owner.installation, &spec.id),
                    spec,
                    owner,
                    generation: Default::default(),
                    revision: WireU64(0),
                    widgets: Arc::from([]),
                },
            );
            mount_id
        };
        self.pending.push(PanelUpdate::Activate(mount_id));
        Ok(mount_id)
    }
    pub(super) fn apply(
        &mut self,
        client: &Client,
        b: &Arc<Binding>,
        update: &crate::actor::Update,
        command: &HostCommand,
    ) -> bool {
        let change = match command {
            HostCommand::OpenDockPanel { panel_id } => {
                let Some(spec) = b.manifest.dock_panels.iter().find(|s| s.id == *panel_id) else {
                    return false;
                };
                return self.open(client, owner(b), spec.clone()).is_ok();
            }
            HostCommand::SetDockPanel {
                mount_id,
                revision,
                widgets,
            } => {
                let Some(m) = self
                    .mounts
                    .get_mut(mount_id)
                    .filter(|m| m.owner.matches(b) && m.revision.0 < revision.0)
                else {
                    return false;
                };
                let mut needs_service = false;
                crate::validation::visit_documents(widgets, &mut |_, _, md| {
                    needs_service |= md.is_some_and(|options| options.transcription);
                });
                if needs_service && m.spec.speech.is_none() {
                    return false;
                }
                m.declare(b, *revision, widgets, update.generation);
                return true;
            }
            HostCommand::CloseDockPanel { mount_id }
                if self
                    .mounts
                    .get(mount_id)
                    .is_some_and(|m| m.owner.matches(b)) =>
            {
                PanelUpdate::Close(*mount_id)
            }
            HostCommand::WriteTextArea {
                session_id,
                request_id,
                base_revision,
                edit,
            } if self
                .documents
                .get(session_id)
                .is_some_and(|s| s.owner.matches(b)) =>
            {
                let Some(blob) = update.blobs.get(&edit.blob()) else {
                    return false;
                };
                let bytes = &blob.data.bytes;
                let limit = if matches!(edit, TextEdit::Replace { .. }) {
                    iris_api::TEXT_DOCUMENT_BYTES
                } else {
                    iris_api::TEXT_EDIT_BYTES
                };
                let text = if bytes.len() > limit {
                    Err(TextWriteResult::QuotaExceeded)
                } else {
                    std::str::from_utf8(bytes)
                        .ok()
                        .filter(|t| crate::validation::text(t, limit).is_ok())
                        .map(str::to_owned)
                        .ok_or(TextWriteResult::InvalidArgument)
                };
                PanelUpdate::Write {
                    session: *session_id,
                    request: *request_id,
                    base: *base_revision,
                    edit: *edit,
                    text,
                }
            }
            HostCommand::ResolveTextAreaSubmit {
                session_id,
                delivery_id,
                revision,
                outcome,
            } if self
                .documents
                .get(session_id)
                .is_some_and(|s| s.owner.matches(b)) =>
            {
                PanelUpdate::Receipt {
                    session: *session_id,
                    delivery: *delivery_id,
                    revision: *revision,
                    outcome: *outcome,
                }
            }
            _ => return false,
        };
        self.pending.push(change);
        true
    }
    fn close_docs(&mut self, client: &Client, keep: impl Fn(&TextSession) -> bool) {
        self.documents.retain(|_, s| {
            if keep(s) {
                return true;
            }
            let _ = s
                .owner
                .send(client, HostEvent::TextAreaClosed { session_id: s.id }, None);
            false
        })
    }
}
fn owner(b: &Arc<Binding>) -> Owner {
    Owner {
        plugin: b.installed.plugin_id.clone(),
        installation: b.installed.installation_id.clone(),
        digest: b.installed.digest,
        binding: Some(Arc::downgrade(b)),
    }
}

impl WindowSession {
    pub fn panel_specs(&self) -> Vec<(&str, &str, &DockPanelSpec)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.is_info_available(p) && p.has_capability(Capability::UiDockPanel))
            .flat_map(|p| {
                p.manifest.iter().flat_map(move |m| {
                    m.dock_panels
                        .iter()
                        .map(move |s| (p.id.as_str(), m.name.as_str(), s))
                })
            })
            .collect()
    }
    pub fn open_panel(&self, plugin: &str, panel: &str) -> Result<Id, ErrorCode> {
        let p = self
            .catalog
            .plugins
            .iter()
            .find(|p| {
                p.id == plugin
                    && self.is_info_available(p)
                    && p.has_capability(Capability::UiDockPanel)
            })
            .ok_or(ErrorCode::Denied)?;
        let spec = p
            .manifest
            .as_ref()
            .and_then(|m| m.dock_panels.iter().find(|s| s.id == panel))
            .ok_or(ErrorCode::InvalidArgument)?;
        let i = p
            .binding
            .as_ref()
            .map(|b| &b.installed)
            .or(p.installed.as_ref())
            .ok_or(ErrorCode::StaleHandle)?;
        let id = self.panels.borrow_mut().open(
            &self.client,
            Owner {
                plugin: plugin.into(),
                installation: i.installation_id.clone(),
                digest: i.digest,
                binding: p.binding.as_ref().map(Arc::downgrade),
            },
            spec.clone(),
        )?;
        self.sync_retained_dependencies();
        Ok(id)
    }
    pub fn close_panel(&self, id: Id) {
        let mut panels = self.panels.borrow_mut();
        if let Some(m) = panels.mounts.remove(&id) {
            panels.close_docs(&self.client, |s| {
                s.surface != (TextSurface::DockPanel { mount_id: id })
            });
            let _ = m.owner.send(
                &self.client,
                HostEvent::DockPanelClosed { mount_id: id },
                None,
            );
        }
        drop(panels);
        self.sync_retained_dependencies();
    }
    pub fn panel_action(
        &self,
        mount_id: Id,
        revision: WireU64,
        id: String,
        value: Option<String>,
        editor: Option<EditorTarget>,
        snapshot: Option<PlaybackSnapshot>,
    ) -> Result<(), ErrorCode> {
        let panels = self.panels.borrow();
        let m = panels
            .mounts
            .get(&mount_id)
            .filter(|m| m.revision == revision)
            .ok_or(ErrorCode::StaleHandle)?;
        if let Some(e) = editor
            && !panels.documents.get(&e.session_id).is_some_and(|s| {
                s.surface == (TextSurface::DockPanel { mount_id })
                    && matches!(s.content, TextAreaContent::Editor { .. })
            })
        {
            return Err(ErrorCode::Denied);
        }
        m.owner.send(
            &self.client,
            HostEvent::DockPanelAction {
                mount_id,
                revision,
                id,
                value,
                editor,
                snapshot,
            },
            None,
        )
    }
    pub fn has_panel(&self, id: Id) -> bool {
        self.panels.borrow().mounts.contains_key(&id)
    }
    pub fn panel_mounts(&self) -> Vec<PanelMount> {
        self.panels.borrow().mounts.values().cloned().collect()
    }
    pub fn text_sessions(&self) -> Vec<TextSession> {
        self.panels.borrow().documents.values().cloned().collect()
    }
    pub fn take_panel_updates(&self) -> Vec<PanelUpdate> {
        std::mem::take(&mut self.panels.borrow_mut().pending)
    }
    pub fn document(&self, id: Id) -> Result<TextSession, ErrorCode> {
        let doc = self
            .panels
            .borrow()
            .documents
            .get(&id)
            .cloned()
            .ok_or(ErrorCode::StaleHandle)?;
        if !self
            .binding(doc.plugin())
            .is_some_and(|b| doc.owner.matches(b))
            || doc
                .content
                .document()
                .and_then(|d| d.1)
                .is_some_and(|media| media != self.generation().media)
        {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(doc)
    }
    pub fn retry_text(&self, id: Id) -> Result<(), ErrorCode> {
        self.document(id)?.ready(&self.client)
    }
    pub fn text_result(
        &self,
        session_id: Id,
        request_id: Id,
        revision: WireU64,
        result: TextWriteResult,
    ) -> Result<(), ErrorCode> {
        self.document(session_id)?.owner.send(
            &self.client,
            HostEvent::TextAreaWriteResult {
                session_id,
                request_id,
                revision,
                result,
            },
            None,
        )
    }
    pub fn submit_text(
        &self,
        session_id: Id,
        revision: WireU64,
        cause: TextSubmitCause,
        text: &str,
    ) -> Result<Id, ErrorCode> {
        let doc = self.document(session_id)?;
        let TextAreaContent::Editor { delivery, .. } = doc.content else {
            return Err(ErrorCode::Denied);
        };
        if cause == TextSubmitCause::Change && delivery != iris_api::TextDelivery::Changes {
            return Err(ErrorCode::Denied);
        }
        if text.len() > iris_api::TEXT_DOCUMENT_BYTES {
            return Err(ErrorCode::QuotaExceeded);
        }
        let delivery_id = Id(next_id()?);
        let text_blob = Id(next_id()?);
        let blob = Blob::new(
            &self.client.ledger().ok_or(ErrorCode::Cancelled)?,
            &doc.owner.installation,
            text.as_bytes().to_vec(),
        )?;
        doc.owner.send(
            &self.client,
            HostEvent::TextAreaSubmit {
                session_id,
                delivery_id,
                revision,
                cause,
                text_blob,
            },
            Some((text_blob, Arc::new(blob))),
        )?;
        Ok(delivery_id)
    }

    pub(super) fn reconcile_panels(&self, dirty: &mut DirtySlots) {
        let mut p = self.panels.borrow_mut();
        let media = self.generation().media;
        if p.media != media {
            p.media = media;
            dirty.panels |= !p.documents.is_empty();
        }
        if !dirty.panels && !dirty.sidebar && p.pending.is_empty() {
            return;
        }
        let before = p.mounts.len();
        p.mounts.retain(|_, m| {
            let Some(info) = self
                .catalog
                .plugins
                .iter()
                .find(|i| i.id == m.owner.plugin && self.is_info_available(i))
            else {
                return false;
            };
            if let Some(b) = &info.binding {
                if !m.owner.matches(b) {
                    return false;
                }
                m.owner.binding = Some(Arc::downgrade(b));
                true
            } else {
                m.owner.binding.is_none()
                    && info.installed.as_ref().is_some_and(|i| {
                        i.installation_id == m.owner.installation && i.digest == m.owner.digest
                    })
            }
        });
        dirty.panels |= before != p.mounts.len() || !p.pending.is_empty();
        let mut fields = Vec::new();
        let mut scan = |owner: &Owner, surface: TextSurface, nodes: &[Widget]| {
            crate::validation::visit_documents(nodes, &mut |field, content, markdown| {
                if content
                    .document()
                    .is_some_and(|(_, generation)| generation.is_none_or(|g| g == media))
                {
                    fields.push((
                        owner.clone(),
                        surface,
                        field.to_owned(),
                        content.clone(),
                        markdown,
                    ));
                }
            })
        };
        for m in p.mounts.values() {
            scan(
                &m.owner,
                TextSurface::DockPanel {
                    mount_id: m.mount_id,
                },
                &m.widgets,
            );
        }
        for (pid, panel) in self.sidebar_panels() {
            if let Some(b) = self.binding(pid) {
                for section in &panel.sections {
                    scan(&owner(b), TextSurface::Sidebar, &section.widgets);
                }
            }
        }
        let count = p.documents.len();
        p.close_docs(&self.client, |s| {
            fields.iter().any(|(o, surface, field, content, _)| {
                s.surface == *surface
                    && s.field == *field
                    && s.content == *content
                    && s.owner.plugin == o.plugin
                    && self.binding(s.plugin()).is_some_and(|b| s.owner.matches(b))
            })
        });
        dirty.panels |= count != p.documents.len();
        for (owner, surface, field, content, markdown) in fields {
            if let Some(session) = p.documents.values_mut().find(|s| {
                s.surface == surface && s.field == field && s.owner.plugin == owner.plugin
            }) {
                session.markdown = markdown;
                continue;
            }
            if p.documents
                .values()
                .filter(|s| s.owner.plugin == owner.plugin)
                .count()
                >= 32
            {
                continue;
            }
            let Ok(id) = next_id().map(Id) else { break };
            let session = TextSession {
                id,
                owner,
                surface,
                field,
                content,
                markdown,
            };
            let _ = session.ready(&self.client);
            p.documents.insert(id, session);
            dirty.panels = true;
        }
    }
}
