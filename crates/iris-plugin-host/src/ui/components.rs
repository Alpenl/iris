//! Explicit users of one provider in one window. GPUI owns mount IDs, never command targets.
use super::{Binding, Capability, ErrorCode, HostEvent, Id, PollReport, WindowSession};
use crate::{
    ComponentStatus,
    actor::component::{Phase, PresetDispatch, Purpose, Session},
    hub::EventOrigin,
    ledger::Resource,
};
use iris_api::{
    ComponentOperation,
    v2::{ComponentChange, ComponentInput, ComponentValue, MESSAGE_LIMIT},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    time::Instant,
};

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct ComponentKey {
    pub plugin: String,
    pub installation: String,
    pub digest: [u8; 32],
    pub contribution: String,
}
#[derive(Clone, Debug)]
pub struct ComponentView {
    pub status: ComponentStatus,
    pub revision: u64,
    pub values: BTreeMap<String, ComponentValue>,
    pub overlay_accepted: bool,
    pub preset: bool,
    pub persistent: bool,
}
struct Mount {
    instance: Id,
    contribution: String,
}

pub(super) struct Use {
    pub(super) session: Arc<Session>,
    binding: Option<Weak<Binding>>,
    mounts: BTreeMap<u64, Mount>,
    native: bool,
    // Desired by this window. Actor admission is recorded separately in Delivery.
    preset: bool,
    preset_cancel: iris_base::net::http_client::HttpCancel,
    overlay: bool,
    revision: u64,
    values: Arc<BTreeMap<String, ComponentValue>>,
    status: ComponentStatus,
    observer: Option<u64>,
}
impl Drop for Use {
    fn drop(&mut self) {
        self.preset_cancel.cancel();
        let mut state = self.session.lock();
        if state.closed {
            return;
        }
        state.closed = true;
        if let Some(r) = &mut state.receipt {
            r.cancel();
        }
    }
}
impl Use {
    fn matches(&self, key: &ComponentKey) -> bool {
        self.session.owner == key.installation && self.session.digest == key.digest
    }
    fn detach(&mut self, generation: u64) {
        self.mounts.remove(&generation);
        if self.observer == Some(generation) {
            self.observer = None;
            let mut state = self.session.lock();
            if let Some(r) = &mut state.receipt
                && r.phase == Phase::Queued
            {
                r.cancel();
                // A queued cancellation no longer has a deadline. Wake the
                // other mounts even when the actor has stopped draining.
                drop(state);
                (self.session.wake)();
            }
        }
    }
    fn idle(&self) -> bool {
        !self.native && !self.preset && !self.overlay && self.mounts.is_empty()
    }
}

impl WindowSession {
    #[cfg(test)]
    pub(crate) fn component_session(&self, plugin: &str) -> &Arc<Session> {
        &self.components[plugin].session
    }

    /// Drive a single timer in the window event loop, even when the actor stops replying.
    pub fn component_deadline(&self) -> Option<Instant> {
        self.components
            .values()
            .filter_map(|u| {
                let s = u.session.lock();
                let retry = s
                    .preset_retry
                    .filter(|_| !u.preset && s.preset_sent && s.preset_in_flight == 0);
                s.receipt
                    .as_ref()
                    .filter(|r| !matches!(r.phase, Phase::Done(_)))
                    .map(|r| r.deadline)
                    .into_iter()
                    .chain(retry)
                    .min()
            })
            .min()
    }

    pub fn has_dynamic_components(&self, plugin: &str) -> bool {
        self.workbench_bundle(plugin)
            .is_some_and(|b| b.derived_scope.component.dynamic())
    }
    /// Native buttons can point at the same public command as a mounted tool.
    /// Never infer that an unrelated action with a private ID is part of this operation.
    pub(crate) fn component_command_busy(&self, plugin: &str, command: &str) -> bool {
        self.components.get(plugin).is_some_and(|usage| {
            self.workbench_bundle(plugin).is_some_and(|bundle| {
                bundle
                    .derived_scope
                    .component
                    .commands
                    .contains_key(command)
            }) && usage
                .session
                .lock()
                .receipt
                .as_ref()
                .is_some_and(|r| matches!(r.purpose, Purpose::Command | Purpose::Switch(_)))
        })
    }
    pub fn component_native(&self, plugin: &str) -> bool {
        self.components.get(plugin).is_some_and(|u| u.native)
    }
    pub fn component_active(&self, plugin: &str) -> bool {
        self.components.contains_key(plugin)
    }
    fn send_use(
        &self,
        plugin: &str,
        session: &Arc<Session>,
        change: ComponentChange,
    ) -> Result<(), ErrorCode> {
        let turn = session.turn(Purpose::Use(change))?;
        self.client.send_workbench(
            plugin,
            HostEvent::ComponentUse {
                use_id: session.id,
                change,
            },
            EventOrigin::Component(turn),
        )
    }
    fn begin_use(&mut self, plugin: &str) -> Result<(), ErrorCode> {
        let info = self
            .list()
            .iter()
            .find(|i| i.id == plugin && self.is_info_available(i) && !i.runtime_auto_paused)
            .ok_or(ErrorCode::Denied)?;
        let installed = info.installed.as_ref().ok_or(ErrorCode::StaleHandle)?;
        let scope = &info
            .workbench
            .as_ref()
            .filter(|b| b.derived_scope.component.dynamic())
            .ok_or(ErrorCode::Unsupported)?
            .derived_scope
            .component;
        if scope
            .fields
            .values()
            .any(|t| *t == iris_api::ComponentField::Bool)
            && !info.has_capability(Capability::UiOverlay)
        {
            return Err(ErrorCode::Denied);
        }
        if let Some(usage) = self.components.get(plugin) {
            if usage.session.owner != installed.installation_id
                || usage.session.digest != installed.digest
            {
                return Err(ErrorCode::StaleHandle);
            }
            // After the last user leaves, only an in-flight overlay activation
            // can still establish an independent use. Do not expose its previous
            // projection to a new mount until the window has consumed the result.
            if usage.idle() {
                return Err(ErrorCode::Backpressure);
            }
            // A sibling mount or native consumer may still own the session.
            // An explicit retry must refresh that same object without replaying a command.
            if usage.status == ComponentStatus::Unavailable {
                self.send_use(plugin, &usage.session, ComponentChange::Refresh)?;
                (usage.session.wake)();
                let usage = self
                    .components
                    .get_mut(plugin)
                    .ok_or(ErrorCode::StaleHandle)?;
                usage.status = ComponentStatus::Loading;
                usage.observer = None;
            }
            return Ok(());
        }
        let owner = installed.installation_id.clone();
        let memory = self.client.ledger().ok_or(ErrorCode::BadState)?.reserve(
            &owner,
            &[
                (Resource::Handle, 1),
                (Resource::HostBytes, (MESSAGE_LIMIT * 4) as u64),
            ],
        )?;
        let session = Arc::new(Session {
            id: Id(crate::instance::next_id()?),
            owner,
            digest: installed.digest,
            fields: scope.fields.clone(),
            wake: self.client.waker().ok_or(ErrorCode::BadState)?,
            delivery: Default::default(),
            _memory: memory,
        });
        self.send_use(plugin, &session, ComponentChange::Begin)?;
        (session.wake)();
        self.components.insert(
            plugin.into(),
            Use {
                session,
                binding: info.binding.as_ref().map(Arc::downgrade),
                mounts: BTreeMap::new(),
                native: false,
                preset: false,
                preset_cancel: Default::default(),
                overlay: false,
                revision: 0,
                values: Default::default(),
                status: ComponentStatus::Loading,
                observer: None,
            },
        );
        self.sync_retained_dependencies();
        Ok(())
    }
    pub fn set_component_native(&mut self, plugin: &str, active: bool) -> Result<(), ErrorCode> {
        if active {
            self.begin_use(plugin)?;
        }
        if let Some(usage) = self.components.get_mut(plugin) {
            usage.native = active;
        }
        self.end_idle_components();
        Ok(())
    }
    pub fn set_component_preset(&mut self, plugin: &str, active: bool) -> Result<(), ErrorCode> {
        if active {
            self.begin_use(plugin)?;
        }
        let Some(usage) = self.components.get_mut(plugin) else {
            return Ok(());
        };
        {
            let state = usage.session.lock();
            if (state.preset_in_flight == 0 && state.preset_sent == active)
                || (state.preset_in_flight != 0 && usage.preset == active)
            {
                usage.preset = active;
                drop(state);
                self.end_idle_components();
                return Ok(());
            }
        }
        let result = self.client.send_workbench(
            plugin,
            if active {
                HostEvent::PresetActivated
            } else {
                HostEvent::PresetDeactivated
            },
            EventOrigin::Bound {
                preset: Some(PresetDispatch::new(&usage.session, active)),
                installation: usage.session.owner.clone(),
                digest: usage.session.digest,
                request_scope: crate::scope::EventRequest::Work(usage.preset_cancel.clone()),
            },
        );
        usage.preset = active && result.is_ok();
        // Begin may have used the final queue slot. A rejected activation must
        // close that temporary use immediately, even before the next poll.
        self.end_idle_components();
        match result {
            Err(ErrorCode::Backpressure) if !active => Ok(()),
            other => other,
        }
    }

    pub fn mount_component(
        &mut self,
        instance: Id,
        generation: u64,
        key: &ComponentKey,
    ) -> Result<(), ErrorCode> {
        if !self.alive_workbenches.contains(&instance) || generation == 0 {
            return Err(ErrorCode::StaleHandle);
        }
        let info = self
            .list()
            .iter()
            .find(|i| {
                i.id == key.plugin
                    && i.installed.as_ref().is_some_and(|i| {
                        i.installation_id == key.installation && i.digest == key.digest
                    })
            })
            .ok_or(ErrorCode::StaleHandle)?;
        if !info
            .workbench
            .as_ref()
            .and_then(|b| b.component_scopes.get(&key.contribution))
            .is_some_and(|s| s.component.dynamic())
        {
            return Err(ErrorCode::Denied);
        }
        // Unmount only carries the window-local generation. It must identify
        // exactly one live owner, including across different providers.
        for (plugin, usage) in &self.components {
            if let Some(m) = usage.mounts.get(&generation)
                && (plugin != &key.plugin
                    || !usage.matches(key)
                    || m.instance != instance
                    || m.contribution != key.contribution)
            {
                return Err(ErrorCode::StaleHandle);
            }
        }
        self.begin_use(&key.plugin)?;
        let usage = self
            .components
            .get_mut(&key.plugin)
            .ok_or(ErrorCode::StaleHandle)?;
        usage.mounts.insert(
            generation,
            Mount {
                instance,
                contribution: key.contribution.clone(),
            },
        );
        Ok(())
    }
    pub fn unmount_component(&mut self, generation: u64) {
        if let Some(usage) = self
            .components
            .values_mut()
            .find(|u| u.mounts.contains_key(&generation))
        {
            usage.detach(generation);
        } else {
            return;
        }
        self.end_idle_components();
    }
    pub(super) fn close_components(&mut self, instance: Id) {
        for usage in self.components.values_mut() {
            let removed = usage
                .mounts
                .iter()
                .filter_map(|(g, m)| (m.instance == instance).then_some(*g))
                .collect::<Vec<_>>();
            for g in removed {
                usage.detach(g);
            }
        }
        self.end_idle_components();
    }
    pub fn component_view(&self, generation: u64, key: &ComponentKey) -> Option<ComponentView> {
        let usage = self.components.get(&key.plugin)?;
        if !usage.matches(key) || usage.mounts.get(&generation)?.contribution != key.contribution {
            return None;
        }
        let bundle = self.workbench_bundle(&key.plugin)?;
        let scope = &bundle.component_scopes.get(&key.contribution)?.component;
        let status = if matches!(
            usage.status,
            ComponentStatus::Confirmed(_) | ComponentStatus::Cancelled | ComponentStatus::Unknown
        ) && usage.observer != Some(generation)
        {
            ComponentStatus::Ready
        } else {
            usage.status
        };
        Some(ComponentView {
            status,
            revision: usage.revision,
            values: scope
                .fields
                .keys()
                .filter_map(|f| Some((f.clone(), *usage.values.get(f)?)))
                .collect(),
            overlay_accepted: self
                .slots
                .get(&key.plugin)
                .is_some_and(|s| !s.overlay().is_empty()),
            preset: usage.preset || usage.session.lock().preset_sent,
            persistent: usage.native,
        })
    }
    pub fn invoke_component(
        &mut self,
        generation: u64,
        key: &ComponentKey,
        command: &str,
        input: ComponentInput,
    ) -> Result<(), ErrorCode> {
        let view = self
            .component_view(generation, key)
            .ok_or(ErrorCode::StaleHandle)?;
        if matches!(
            view.status,
            ComponentStatus::Loading | ComponentStatus::Pending
        ) {
            return Err(ErrorCode::Backpressure);
        }
        if !self.enabled(&key.plugin) || view.status == ComponentStatus::Unavailable {
            return Err(ErrorCode::StaleHandle);
        }
        let bundle = self
            .workbench_bundle(&key.plugin)
            .ok_or(ErrorCode::StaleHandle)?;
        let operation = bundle
            .component_scopes
            .get(&key.contribution)
            .and_then(|s| s.component.commands.get(command))
            .ok_or(ErrorCode::Denied)?;
        let purpose = match (operation, &input) {
            (ComponentOperation::Trigger, ComponentInput::Trigger) => Purpose::Command,
            (
                ComponentOperation::SetBool { field },
                ComponentInput::SetBool {
                    field: name,
                    expected,
                    desired,
                },
            ) if !view.preset
                && field == name
                && expected != desired
                && view.values.get(field) == Some(&ComponentValue::Bool(*expected)) =>
            {
                Purpose::Switch(*desired)
            }
            _ => return Err(ErrorCode::Denied),
        };
        let usage = self
            .components
            .get_mut(&key.plugin)
            .ok_or(ErrorCode::StaleHandle)?;
        let mut turn = usage.session.turn(purpose)?;
        if let ComponentInput::SetBool { field, .. } = &input {
            turn.switch_field = Some(field.clone());
        }
        let event = HostEvent::ComponentCommand {
            use_id: usage.session.id,
            component_id: key.contribution.clone(),
            command_id: command.to_owned(),
            input,
        };
        if let Err(code) =
            self.client
                .send_workbench(&key.plugin, event, EventOrigin::Component(turn))
        {
            usage.session.lock().receipt = None;
            return Err(code);
        }
        usage.observer = Some(generation);
        usage.status = ComponentStatus::Pending;
        (usage.session.wake)();
        Ok(())
    }

    fn end_idle_components(&mut self) {
        let mut done = Vec::new();
        for (id, usage) in &self.components {
            if !usage.idle() {
                continue;
            }
            let mut state = usage.session.lock();
            if let Some(r) = &mut state.receipt {
                r.cancel();
            }
            // A reset or refresh can finish in the actor without keeping
            // temporary state alive. Only a pending HUD can outlive its mount.
            if state.awaiting_overlay() {
                continue;
            }
            state.closed = true;
            state.receipt = None;
            done.push(id.clone());
        }
        for id in done {
            if let Some(usage) = self.components.remove(&id) {
                if let Some(slots) = self.slots.get_mut(&id) {
                    slots.clear_component();
                }
                if self.enabled(&id) {
                    let _ = self.send_use(&id, &usage.session, ComponentChange::End);
                }
            }
        }
        self.sync_retained_dependencies();
    }

    pub(super) fn poll_components(&mut self, report: &mut PollReport) {
        if self.components.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut retry = Vec::new();
        let mut revoke = Vec::new();
        let mut exits = Vec::new();
        for (id, usage) in &mut self.components {
            let info = self.catalog.plugins.iter().find(|i| {
                i.id == *id
                    && i.enabled
                    && !i.runtime_auto_paused
                    && matches!(
                        i.status,
                        super::PluginStatus::Dormant
                            | super::PluginStatus::Loading
                            | super::PluginStatus::Ready
                    )
                    && i.installed.as_ref().is_some_and(|i| {
                        i.installation_id == usage.session.owner && i.digest == usage.session.digest
                    })
            });
            let Some(info) = info else {
                revoke.push(id.clone());
                continue;
            };
            if let Some(live) = info.binding.as_ref().filter(|b| b.is_live()) {
                if let Some(binding) = &usage.binding
                    && !binding.ptr_eq(&Arc::downgrade(live))
                {
                    revoke.push(id.clone());
                    continue;
                }
                usage.binding = Some(Arc::downgrade(live));
            } else if usage.binding.is_some() {
                revoke.push(id.clone());
                continue;
            }
            let mut state = usage.session.lock();
            report.dirty.component |= std::mem::take(&mut state.preset_changed);
            if state.preset_in_flight == 0 && usage.preset != state.preset_sent {
                if usage.preset {
                    // An activation rejected by either queue is never replayed.
                    usage.preset = false;
                    report.dirty.component = true;
                } else if state.preset_retry.is_none_or(|at| now >= at) {
                    exits.push(id.clone());
                }
            }
            if let Some(r) = &mut state.receipt {
                r.expire(now);
            }
            let done = state.receipt.as_ref().and_then(|r| {
                if let Phase::Done(status) = r.phase {
                    Some((r.purpose, status))
                } else {
                    None
                }
            });
            // A global binding can be live before this window is attached.
            // Keep the successful receipt until commands can use that binding.
            if let Some(slots) = self
                .slots
                .get_mut(id)
                .filter(|s| Self::binding_ready(&self.ready, &s.binding))
            {
                if state.revision != usage.revision {
                    usage.revision = state.revision;
                    usage.values = state.values.clone();
                    report.dirty.component = true;
                }
                for (update, index) in state.take_live_slots() {
                    slots.apply(&update, index, 0, false, &mut report.dirty, |_, _| false);
                }
                usage.overlay = state.overlay_requested && !slots.overlay().is_empty();
            } else if !matches!(
                done,
                Some((
                    _,
                    ComponentStatus::Unavailable
                        | ComponentStatus::Cancelled
                        | ComponentStatus::Unknown
                ))
            ) {
                continue;
            }
            if let Some((purpose, status)) = done {
                state.receipt = None;
                usage.status = match (purpose, status) {
                    (Purpose::Use(ComponentChange::Refresh), result) => {
                        // A recovery read is itself the last attempt for this incident.
                        // Future, independent gaps each get their own single refresh.
                        if result != ComponentStatus::Ready || state.refresh {
                            state.refresh = false;
                            ComponentStatus::Unavailable
                        } else if usage.status == ComponentStatus::Unknown {
                            ComponentStatus::Unknown
                        } else {
                            ComponentStatus::Ready
                        }
                    }
                    (Purpose::Use(_), ComponentStatus::Unknown) if state.refresh => {
                        ComponentStatus::Loading
                    }
                    (Purpose::Use(_), ComponentStatus::Unknown | ComponentStatus::Cancelled) => {
                        ComponentStatus::Unavailable
                    }
                    _ => status,
                };
                report.dirty.component = true;
            }
            if state.refresh && state.receipt.is_none() {
                state.refresh = false;
                if usage.status != ComponentStatus::Unavailable {
                    retry.push((id.clone(), usage.session.clone()));
                }
                report.dirty.component = true;
            }
        }
        for id in revoke {
            self.components.remove(&id);
            if let Some(slots) = self.slots.get_mut(&id) {
                slots.clear_component();
            }
            report.dirty.merge(super::DirtySlots::all());
        }
        for id in exits {
            let result = self.set_component_preset(&id, false);
            report.notices.extend(Self::sent(Some(&id), result).notices);
            report.dirty.component = true;
        }
        for (id, session) in retry {
            if self
                .send_use(&id, &session, ComponentChange::Refresh)
                .is_err()
                && let Some(usage) = self.components.get_mut(&id)
            {
                usage.status = ComponentStatus::Unavailable;
            }
        }
        self.end_idle_components();
    }
}
