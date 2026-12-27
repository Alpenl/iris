//! One bounded result cell and one coalescing projection per provider/window.
//! The only executable payload travels in the normal Hub -> mailbox message.
use super::{Mailbox, Update};
use crate::ledger::{Reservation, Resource};
use iris_api::{
    ComponentField,
    v2::{
        ComponentChange, ComponentOutcome, ComponentValue, ErrorCode, Generation, HostCommand, Id,
        MESSAGE_LIMIT,
    },
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentStatus {
    Loading,
    Ready,
    Pending,
    Confirmed(ComponentOutcome),
    Cancelled,
    Unavailable,
    Unknown,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose {
    Use(ComponentChange),
    Command,
    Switch(bool),
}
impl Purpose {
    fn command(self) -> bool {
        !matches!(self, Self::Use(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Queued,
    Running,
    Done(ComponentStatus),
}

pub(crate) struct Receipt {
    pub id: Id,
    pub purpose: Purpose,
    pub phase: Phase,
    pub deadline: Instant,
}
impl Receipt {
    pub(crate) fn expire(&mut self, now: Instant) {
        if self.deadline <= now {
            self.phase = match self.phase {
                Phase::Queued => Phase::Done(ComponentStatus::Cancelled),
                Phase::Running => Phase::Done(ComponentStatus::Unknown),
                done => done,
            };
        }
    }
    pub(crate) fn cancel(&mut self) {
        if self.phase == Phase::Queued {
            self.phase = Phase::Done(ComponentStatus::Cancelled);
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Checkpoint {
    Dispatch,
    Claim,
    GuestReturned,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Surface {
    Sidebar,
    Status,
    Overlay,
}

#[derive(Default)]
pub(crate) struct Delivery {
    #[cfg(test)]
    pub probe: Option<Arc<dyn Fn(Checkpoint, Id) + Send + Sync>>,
    pub closed: bool,
    pub receipt: Option<Receipt>,
    pub revision: u64,
    pub values: Arc<BTreeMap<String, ComponentValue>>,
    // One pending replacement per native surface, including explicit clears.
    pub slots: BTreeMap<Surface, (Arc<Update>, usize)>,
    pub refresh: bool,
    // The Hub and Actor have independent capacity limits. Only a successful
    // hand-off to the actor changes the last admitted preset state.
    pub preset_sent: bool,
    pub preset_changed: bool,
    pub preset_in_flight: usize,
    pub preset_retry: Option<Instant>,
    pub overlay_requested: bool,
}

impl Delivery {
    pub(crate) fn take_live_slots(&mut self) -> impl Iterator<Item = (Arc<Update>, usize)> {
        std::mem::take(&mut self.slots)
            .into_values()
            .filter(|(update, _)| !update.is_cancelled())
    }

    pub(crate) fn awaiting_overlay(&self) -> bool {
        self.receipt
            .as_ref()
            .is_some_and(|r| r.purpose == Purpose::Switch(true) && r.phase == Phase::Running)
            || (self.overlay_requested && self.slots.contains_key(&Surface::Overlay))
    }
}

pub(crate) struct Session {
    pub id: Id,
    pub owner: String,
    pub digest: [u8; 32],
    pub fields: BTreeMap<String, ComponentField>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
    pub delivery: Mutex<Delivery>,
    pub _memory: Reservation,
}
impl Session {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Delivery> {
        self.delivery.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub(crate) fn turn(self: &Arc<Self>, purpose: Purpose) -> Result<Turn, ErrorCode> {
        let mut state = self.lock();
        if state.receipt.is_some() {
            return Err(ErrorCode::Backpressure);
        }
        let id = Id(super::next_id()?);
        state.receipt = Some(Receipt {
            id,
            purpose,
            phase: Phase::Queued,
            deadline: Instant::now() + Duration::from_secs(30),
        });
        Ok(Turn {
            session: self.clone(),
            switch_field: None,
            id,
            purpose,
        })
    }
}

pub(crate) struct PresetDispatch {
    session: Arc<Session>,
    active: bool,
    pub admitted: bool,
}

impl PresetDispatch {
    pub(crate) fn new(session: &Arc<Session>, active: bool) -> Self {
        let mut state = session.lock();
        state.preset_in_flight += 1;
        state.preset_retry = None;
        Self {
            session: session.clone(),
            active,
            admitted: false,
        }
    }
}

impl Drop for PresetDispatch {
    fn drop(&mut self) {
        let mut state = self.session.lock();
        state.preset_in_flight -= 1;
        if self.admitted {
            state.preset_changed |= state.preset_sent != self.active;
            state.preset_sent = self.active;
        } else if !self.active {
            state.preset_retry = Some(Instant::now() + std::time::Duration::from_millis(100));
        }
        if !state.closed && state.preset_in_flight == 0 {
            drop(state);
            (self.session.wake)();
        }
    }
}

pub(crate) struct Turn {
    pub switch_field: Option<String>,
    pub session: Arc<Session>,
    id: Id,
    pub purpose: Purpose,
}
impl Turn {
    #[cfg(test)]
    pub(crate) fn checkpoint(&self, at: Checkpoint, window: Id) {
        if self.purpose.command() {
            // Test waits must not hold the delivery lock needed to cancel or unmount.
            let probe = self.session.lock().probe.clone();
            if let Some(probe) = probe {
                probe(at, window);
            }
        }
    }

    pub(crate) fn eligible(&self) -> bool {
        let state = self.session.lock();
        state.closed == matches!(self.purpose, Purpose::Use(ComponentChange::End))
            && state.receipt.as_ref().is_some_and(|r| {
                r.id == self.id && r.phase == Phase::Queued && r.deadline > Instant::now()
            })
    }
    pub(crate) fn claim(&self, actor_cancel: &iris_base::rt::CancelToken) -> bool {
        let mut state = self.session.lock();
        if state.closed != matches!(self.purpose, Purpose::Use(ComponentChange::End)) {
            return false;
        }
        let Some(r) = state.receipt.as_mut().filter(|r| r.id == self.id) else {
            return false;
        };
        r.expire(Instant::now());
        // Revocation may have stopped the actor after it dequeued this event.
        // A slow window need not poll the new catalog to prevent execution.
        if r.phase != Phase::Queued || actor_cancel.is_cancelled() {
            return false;
        }
        r.phase = Phase::Running;
        true
    }
}
impl Drop for Turn {
    fn drop(&mut self) {
        let mut state = self.session.lock();
        if let Some(r) = state.receipt.as_mut().filter(|r| r.id == self.id) {
            r.phase = match r.phase {
                Phase::Queued => Phase::Done(ComponentStatus::Unavailable),
                Phase::Running => Phase::Done(ComponentStatus::Unknown),
                Phase::Done(_) => return,
            };
            drop(state);
            (self.session.wake)();
        }
    }
}

pub(super) type Subscriptions = BTreeMap<Id, Weak<Session>>;

pub(super) fn discard_projection(commands: &mut Vec<HostCommand>) {
    commands.retain(|c| surface(c).is_none() && !matches!(c, HostCommand::ComponentState { .. }));
}

fn surface(c: &HostCommand) -> Option<Surface> {
    match c {
        HostCommand::SetSidebar { .. } => Some(Surface::Sidebar),
        HostCommand::SetStatuses { .. } => Some(Surface::Status),
        HostCommand::SetOverlay { .. } => Some(Surface::Overlay),
        _ => None,
    }
}

fn valid_values(
    fields: &BTreeMap<String, ComponentField>,
    values: &BTreeMap<String, ComponentValue>,
) -> bool {
    fields.len() == values.len()
        && fields.iter().all(|(k, t)| {
            matches!(
                (t, values.get(k)),
                (
                    ComponentField::DurationMs,
                    Some(ComponentValue::DurationMs(_))
                ) | (ComponentField::Bool, Some(ComponentValue::Bool(_)))
            )
        })
}

pub(super) fn receive(
    shared: &Mailbox,
    window: Id,
    generation: Generation,
    session: &Session,
    turn: Option<&Turn>,
    commands: &mut Vec<HostCommand>,
    message: Option<&super::Message>,
) -> Result<(), ErrorCode> {
    let user = message.is_some_and(super::Message::is_user_initiated);
    let preset = matches!(
        message,
        Some(super::Message::Event {
            preset_activation: true,
            ..
        })
    );
    let purpose = turn.map(|t| t.purpose);
    let mut outcome = None;
    let mut snapshot = None;
    let mut surfaces = Vec::new();
    let mut rest = Vec::new();
    for c in std::mem::take(commands) {
        match c {
            HostCommand::ComponentResult { outcome: value }
                if purpose.is_some_and(Purpose::command) && outcome.is_none() =>
            {
                outcome = Some(value)
            }
            HostCommand::ComponentState {
                use_id,
                revision,
                values,
            } if use_id == session.id && snapshot.is_none() => {
                snapshot = Some((revision.0, values))
            }
            HostCommand::ComponentState { .. } | HostCommand::ComponentResult { .. } => {
                return Err(ErrorCode::Denied);
            }
            HostCommand::SetSidebar {
                panel: Some(ref panel),
            } if panel.sections.iter().any(|s| {
                let mut found = false;
                crate::validation::visit_documents(&s.widgets, &mut |_, _, _| found = true);
                found
            }) =>
            {
                return Err(ErrorCode::Denied);
            }
            c if surface(&c).is_some() => surfaces.push(c),
            _ if turn.is_some() => return Err(ErrorCode::Denied),
            _ => rest.push(c),
        }
    }
    // Validate the entire response before publishing any part of it.
    shared
        .validate_commands_detailed(&surfaces, Some(window), false)
        .map_err(|(code, _)| code)?;
    shared
        .validate_commands_detailed(&rest, Some(window), user)
        .map_err(|(code, _)| code)?;
    if matches!(purpose, Some(Purpose::Use(ComponentChange::End))) {
        return if snapshot.is_none() && surfaces.is_empty() {
            Ok(())
        } else {
            Err(ErrorCode::Denied)
        };
    }
    let needs_state = !session.fields.is_empty()
        && (matches!(purpose, Some(Purpose::Use(_)))
            || outcome == Some(ComponentOutcome::Applied)
            || !surfaces.is_empty());
    let mut state = session.lock();
    let request_cancel = message.and_then(super::Message::request_cancel);
    if state.closed || request_cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
        *commands = rest;
        return Ok(());
    }
    let mut invalid = purpose.is_some_and(Purpose::command) && outcome.is_none()
        || needs_state && snapshot.is_none();
    let stale = snapshot
        .as_ref()
        .is_some_and(|(revision, _)| *revision < state.revision);
    if let Some((revision, values)) = &snapshot {
        invalid |= *revision == 0
            || !valid_values(&session.fields, values)
            || (*revision == state.revision && values != state.values.as_ref());
    }
    let overlay = surfaces.iter().rev().find_map(|c| {
        if let HostCommand::SetOverlay { nodes } = c {
            Some(!nodes.is_empty())
        } else {
            None
        }
    });
    if let Some(Purpose::Switch(desired)) = purpose
        && outcome == Some(ComponentOutcome::Applied)
    {
        let value = turn
            .and_then(|t| t.switch_field.as_ref())
            .and_then(|field| snapshot.as_ref()?.1.get(field));
        invalid |= value != Some(&ComponentValue::Bool(desired))
            || overlay.unwrap_or(state.overlay_requested) != desired;
    }
    if !user
        && !preset
        && overlay == Some(true)
        && !state.overlay_requested
        && !(purpose == Some(Purpose::Switch(true)) && outcome == Some(ComponentOutcome::Applied))
    {
        return Err(ErrorCode::Denied);
    }
    if invalid {
        state.refresh = true;
    } else if !stale {
        if !surfaces.is_empty() {
            let update_bytes = (crate::json_len(&surfaces, MESSAGE_LIMIT).unwrap_or(MESSAGE_LIMIT)
                * 8
                + 1024) as u64;
            let memory = shared
                .ledger
                .reserve(&shared.owner, &[(Resource::HostBytes, update_bytes)])?;
            let update = Arc::new(Update {
                queue_revision: None,
                commands: surfaces,
                blobs: BTreeMap::new(),
                generation,
                window: Some(window),
                user_initiated: false,
                request_cancel,
                _memory: memory,
            });
            for (index, c) in update.commands.iter().enumerate() {
                if let Some(key) = surface(c) {
                    state.slots.insert(key, (update.clone(), index));
                }
            }
        }
        if let Some((revision, values)) = snapshot {
            state.revision = revision;
            state.values = Arc::new(values);
        }
        if let Some(enabled) = overlay {
            state.overlay_requested = enabled;
        }
    }
    if let Some(t) = turn
        && let Some(r) = state.receipt.as_mut().filter(|r| r.id == t.id)
    {
        r.expire(Instant::now());
        if r.phase == Phase::Running {
            r.phase = Phase::Done(if invalid || stale {
                ComponentStatus::Unknown
            } else {
                outcome.map_or(ComponentStatus::Ready, ComponentStatus::Confirmed)
            });
        }
    }
    if !invalid {
        *commands = rest;
    }
    drop(state);
    (session.wake)();
    Ok(())
}
