//! One owning thread per bounded Store. No UI caller joins a Store or I/O job.
mod bridge;
pub(crate) mod component;
mod mailbox;
mod operation;
mod read;
use bridge::Bridge;
pub(crate) use operation::{Completion, Operation};
use read::ReadSlot;
pub(crate) use read::{ReadResult, ReadTicket};

use super::{
    diagnostics::{DiagnosticSource, DiagnosticsStore},
    engine::{CompiledModule, RuntimeEngine},
    instance::{Blob, DetachedBlob, Instance, InstanceConfig, next_id},
    json_error,
    ledger::{Ledger, Reservation, Resource},
    pool::IoPool,
};
use crate::scope::EventRequest;
use iris_api::v2::{
    Capability, ErrorCode, Generation, HostCommand, Id, MESSAGE_LIMIT, Reply, Role, task::Task,
};
use iris_base::net::http_client::HttpCancel;
use iris_base::rt::{Deadline, ThreadRole, spawn_thread_named};
use mailbox::{Mailbox, Message};
pub(crate) use mailbox::{WindowSendOpts, command_name, is_global_command};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

pub(crate) struct TaskContext {
    pub instance_id: Id,
    pub window: Option<Id>,
    pub owner: String,
    pub role: Role,
    pub generation: Generation,
    pub cancel: HttpCancel,
    pub ledger: Ledger,
}

pub(crate) struct IoOutcome {
    pub value: serde_json::Value,
    pub blob: Option<Arc<Blob>>,
    pub(crate) pending: Option<Box<dyn Send>>,
    discard: Option<Discard>,
}
impl IoOutcome {
    pub(crate) fn new(value: serde_json::Value, blob: Option<Arc<Blob>>) -> Self {
        Self {
            value,
            blob,
            pending: None,
            discard: None,
        }
    }
    pub(crate) fn on_discard(mut self, cleanup: impl FnOnce() + Send + 'static) -> Self {
        self.discard = Some(Discard(Some(Box::new(cleanup))));
        self
    }
    pub(crate) fn acknowledge(&mut self) {
        if let Some(mut discard) = self.discard.take() {
            discard.0 = None;
        }
    }
}
struct Discard(Option<Box<dyn FnOnce() + Send>>);
impl Drop for Discard {
    fn drop(&mut self) {
        if let Some(cleanup) = self.0.take() {
            cleanup();
        }
    }
}

/// prepare/close only perform bounded validation and state transitions. The
/// returned operation owns all reservations until I/O and delivery are finished.
pub(crate) trait Executor: Send + Sync {
    fn prepare(
        &self,
        task: Task,
        blobs: &BTreeMap<u64, Arc<Blob>>,
        context: TaskContext,
    ) -> Result<Operation, ErrorCode>;
    fn close(&self, handle: u64) -> Result<(), ErrorCode>;
    fn close_in(&self, window: Option<Id>, handle: u64) -> Result<(), ErrorCode> {
        let _ = window;
        self.close(handle)
    }
    fn stop(&self);
    fn generation_changed(&self, _generation: Generation) {}
    fn window_changed(&self, _window: Id, _generation: Option<Generation>) {}
    fn is_quiescent(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Initializing,
    Ready,
    Stopping,
    Stopped,
    Failed(ErrorCode),
}

pub(crate) struct Update {
    pub queue_revision: Option<u64>,
    pub commands: Vec<HostCommand>,
    pub blobs: BTreeMap<Id, DetachedBlob>,
    pub generation: Generation,
    pub window: Option<Id>,
    pub user_initiated: bool,
    request_scope: Option<EventRequest>,
    _memory: Reservation,
}
impl Update {
    pub(crate) fn modal_submission(&self) -> Option<&std::sync::Weak<()>> {
        self.request_scope.as_ref()?.modal_submission()
    }

    pub(crate) fn modal_scope(&self) -> Option<EventRequest> {
        self.request_scope
            .as_ref()
            .filter(|scope| scope.modal_submission().is_some())
            .cloned()
    }

    pub(crate) fn is_scoped_to(&self, cancel: &HttpCancel) -> bool {
        self.request_scope
            .as_ref()
            .and_then(EventRequest::token)
            .is_some_and(|scope| scope.same_token(cancel))
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.request_scope
            .as_ref()
            .is_some_and(EventRequest::is_cancelled)
    }
}

#[derive(Default)]
struct UpdateQueue {
    items: VecDeque<Update>,
    closed: bool,
}

type SharedUpdates = Arc<(Mutex<UpdateQueue>, Condvar)>;

pub(crate) struct Actor {
    shared: Arc<Mailbox>,
    updates: SharedUpdates,
}

pub(crate) struct Spawn {
    pub engine: RuntimeEngine,
    pub module: Arc<CompiledModule>,
    pub role: Role,
    pub owner: String,
    pub grants: BTreeSet<Capability>,
    pub ledger: Ledger,
    pub io: IoPool,
    pub executor: Arc<dyn Executor>,
    pub generation: Generation,
    /// Called after state/output changes; it must only wake the UI/event loop.
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

type ActorDiag = Option<(String, DiagnosticsStore)>;

fn record_actor_error(diag: &ActorDiag, code: ErrorCode, detail: &str) {
    if let Some((plugin_id, store)) = diag {
        store.record_error(plugin_id, DiagnosticSource::HostError, code, detail);
    }
}

impl Actor {
    pub(crate) fn spawn(config: Spawn) -> Result<Self, ErrorCode> {
        Self::spawn_inner(config, None, false)
    }

    pub(crate) fn spawn_with_diagnostics(
        config: Spawn,
        plugin_id: String,
        diagnostics: DiagnosticsStore,
        content: bool,
    ) -> Result<Self, ErrorCode> {
        Self::spawn_inner(config, Some((plugin_id, diagnostics)), content)
    }

    fn spawn_inner(config: Spawn, diag: ActorDiag, content: bool) -> Result<Self, ErrorCode> {
        let reservation = Instance::reserve(&config.ledger, &config.owner, config.role)?;
        let mut mailbox = Mailbox::new(
            config.owner.clone(),
            config.role,
            config.generation,
            config.grants.clone(),
            config.ledger.clone(),
            config.executor.clone(),
            config.wake,
        )?;
        mailbox.content = content;
        let shared = Arc::new(mailbox);
        let updates: SharedUpdates = Arc::new((Mutex::new(UpdateQueue::default()), Condvar::new()));
        let thread_updates = updates.clone();
        let thread_shared = shared.clone();
        spawn_thread_named(
            ThreadRole::PluginStoreActor,
            &format!("{:?}", config.role),
            move || {
                let bridge = Bridge {
                    queue_revision: None,
                    shared: thread_shared.clone(),
                    io: config.io,
                    generation: config.generation,
                    read: None,
                    window: None,
                    request_scope: None,
                };
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut instance = match Instance::with_reservation(
                        InstanceConfig {
                            engine: config.engine,
                            module: config.module,
                            role: config.role,
                            owner: config.owner,
                            grants: config.grants,
                            ledger: config.ledger,
                            cancel: thread_shared.cancel.clone(),
                        },
                        Some(Box::new(bridge)),
                        reservation,
                    ) {
                        Ok(instance) => instance,
                        Err(code) => {
                            if code != ErrorCode::Cancelled {
                                record_actor_error(
                                    &diag,
                                    code,
                                    &format!("Wasm instantiation failed ({code:?})"),
                                );
                            }
                            return Err(code);
                        }
                    };
                    thread_shared.set_status(Status::Ready);
                    run(&mut instance, &thread_shared, &thread_updates, &diag)
                }))
                .unwrap_or_else(|_| {
                    record_actor_error(
                        &diag,
                        ErrorCode::Internal,
                        "Internal error during plugin host execution",
                    );
                    Err(ErrorCode::Internal)
                });
                thread_shared.stop();
                thread_shared.set_status(match result {
                    Ok(()) | Err(ErrorCode::Cancelled) => Status::Stopped,
                    Err(error) => Status::Failed(error),
                });
                thread_shared.done.store(true, Ordering::Release);
                (thread_shared.wake)();
            },
        )
        .map_err(|_| ErrorCode::Internal)?;
        Ok(Self { shared, updates })
    }

    pub(crate) fn send_init(&self, bytes: Vec<u8>) -> Result<(), ErrorCode> {
        self.shared.send_trusted(bytes, true, None)
    }
    #[cfg(test)]
    pub(crate) fn send(&self, bytes: Vec<u8>) -> Result<(), ErrorCode> {
        self.shared.send(bytes, None)
    }
    pub(crate) fn advance_window(
        &self,
        window: Id,
        generation: Generation,
    ) -> Result<(), ErrorCode> {
        self.shared.advance_window(window, generation)
    }
    pub(crate) fn close_window(&self, window: Id) -> Result<(), ErrorCode> {
        self.shared.close_window(window)
    }
    /// Bytes contain an unwrapped HostEvent. Only the host can select a window.
    #[cfg(test)]
    pub(crate) fn send_window(
        &self,
        window: Id,
        generation: Generation,
        bytes: Vec<u8>,
    ) -> Result<(), ErrorCode> {
        self.shared.send_window(window, generation, bytes)
    }
    #[cfg(test)]
    pub(crate) fn send_cancellable(
        &self,
        window: Id,
        generation: Generation,
        bytes: Vec<u8>,
        cancel: HttpCancel,
    ) -> Result<(), ErrorCode> {
        self.shared
            .send_cancellable(window, generation, bytes, Some(cancel), false)
    }
    /// Host-controlled attachment field, never a guest-selected destination.
    /// A fresh handle is reserved before queueing; cancellation drops it with
    /// the event. The original Blob bytes remain charged through all owners.
    pub(crate) fn send_context(
        &self,
        mut event: serde_json::Value,
        blob: Arc<Blob>,
    ) -> Result<(), ErrorCode> {
        if self.shared.role != Role::Stream {
            return Err(ErrorCode::Denied);
        }
        let object = event.as_object_mut().ok_or(ErrorCode::InvalidArgument)?;
        if !matches!(
            object.get("event").and_then(|v| v.as_str()),
            Some("stream_init" | "stream_context_changed")
        ) {
            return Err(ErrorCode::InvalidArgument);
        }
        let id = Id(next_id()?);
        let blob = DetachedBlob::reserve(&self.shared.ledger, &self.shared.owner, blob)?;
        object.insert("context_blob".into(), serde_json::json!(id));
        let bytes = iris_core::bounded_json::encode(&event, MESSAGE_LIMIT).map_err(json_error)?;
        self.shared.send_trusted(bytes, false, Some((id, blob)))
    }
    pub(crate) fn poll(&self) -> Option<Update> {
        let (lock, cv) = &*self.updates;
        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(update) = queue.items.pop_front() {
            cv.notify_one();
            if !self.shared.cancel.is_cancelled()
                && self.shared.is_update_deliverable(
                    update.window,
                    update.generation,
                    &update.commands,
                )
                && !update.is_cancelled()
            {
                return Some(update);
            }
        }
        None
    }
    pub(crate) fn refresh_context(
        &self,
        session: Id,
        expected: Generation,
        generation: Generation,
        blob: Arc<Blob>,
    ) -> Result<(), ErrorCode> {
        if self.shared.role != Role::Stream {
            return Err(ErrorCode::Denied);
        }
        let id = Id(next_id()?);
        let blob = DetachedBlob::reserve(&self.shared.ledger, &self.shared.owner, blob)?;
        let bytes = iris_core::bounded_json::encode(
            &serde_json::json!({"event":"stream_context_changed","session":session,"generation":generation,"context_blob":id}),
            MESSAGE_LIMIT,
        )
        .map_err(json_error)?;
        self.shared
            .refresh_context(expected, generation, bytes, (id, blob))
    }
    pub(crate) fn status(&self) -> Status {
        self.shared.status()
    }
    pub(crate) fn initialized(&self) -> bool {
        self.shared.initialized.load(Ordering::Acquire)
    }
    pub(crate) fn stop(&self) {
        self.shared.stop();
        let (lock, cv) = &*self.updates;
        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
        queue.closed = true;
        queue.items.clear();
        cv.notify_all();
    }
    pub(crate) fn is_quiescent(&self) -> bool {
        if self.shared.cancel.is_cancelled() {
            let (lock, cv) = &*self.updates;
            let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
            queue.items.clear();
            cv.notify_all();
        }
        self.shared.done.load(Ordering::Acquire)
            && self.shared.outstanding.load(Ordering::Acquire) == 0
            && self.shared.executor.is_quiescent()
    }
    pub(crate) fn advance(&self, generation: Generation) -> Result<(), ErrorCode> {
        self.shared.advance(generation)
    }

    pub(crate) fn read(
        &self,
        resource: String,
        offset: u64,
        len: u32,
        size: Option<u64>,
    ) -> Result<ReadTicket, ErrorCode> {
        self.shared.read(resource, offset, len, size)
    }
}
impl Drop for Actor {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) struct TaskLease {
    reservation: Option<Reservation>,
    _read: Option<Arc<mailbox::ReadLease>>,
    outstanding: Arc<AtomicUsize>,
    operation: u64,
    operations: Arc<Mutex<BTreeMap<u64, PendingOperation>>>,
}
#[derive(Clone)]
pub(super) struct PendingOperation {
    pub(super) cancel: HttpCancel,
    pub(super) window: Option<Id>,
}
impl Drop for TaskLease {
    fn drop(&mut self) {
        self.operations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.operation);
        // Release quota before the actor can report itself quiescent, so a
        // caller that waits for quiescence never still sees this task's quota.
        drop(self.reservation.take());
        drop(self._read.take());
        self.outstanding.fetch_sub(1, Ordering::AcqRel);
    }
}

struct CallbackGuard<'a>(&'a AtomicBool);
impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn run(
    instance: &mut Instance,
    shared: &Arc<Mailbox>,
    updates: &SharedUpdates,
    diag: &ActorDiag,
) -> Result<(), ErrorCode> {
    let mut subscriptions = component::Subscriptions::new();
    while let Some(mut message) = shared.next() {
        let _in_callback =
            (!matches!(message, Message::Sweep)).then_some(CallbackGuard(&shared.in_callback));
        let (global, windows) = shared.contexts();
        instance.retain_contexts(global, &windows);
        // Keep the expired weak entry until the next Begin or window close.
        // Standby replay can reach the guest before Begin, even if End was dropped.
        subscriptions.retain(|window, _| windows.contains_key(window));
        if matches!(message, Message::Sweep) {
            continue;
        }
        if let Message::Cancelled { read, .. } = &message
            && !read.delivered
        {
            continue;
        }
        let _scratch = shared.ledger.reserve(
            &shared.owner,
            &[(Resource::HostBytes, (MESSAGE_LIMIT * 32) as u64)],
        )?;
        let generation = match &message {
            Message::Event { generation, .. } | Message::Completed { generation, .. } => {
                *generation
            }
            Message::Closed { .. } => global,
            Message::Cancelled { read, .. } => read.generation,
            Message::Sweep => unreachable!(),
        };
        let read = match &message {
            Message::Event { read, .. } | Message::Completed { read, .. } => *read,
            Message::Cancelled { .. } | Message::Closed { .. } => None,
            Message::Sweep => unreachable!(),
        };
        let window = message.window();
        let request_scope = message.request_scope();
        let user_initiated = message.is_user_initiated();
        let delivery_scope = message.delivery_scope();
        let is_closed = matches!(&message, Message::Closed { .. });
        let session_event =
            window.is_none() && matches!(&message, Message::Event { read: None, .. });
        // Terminal `Message::Closed` is only gated on actor cancellation, never global generation.
        let generation = if is_closed {
            if shared.cancel.is_cancelled() {
                continue;
            }
            global
        } else if session_event {
            let Some(current) = shared.is_session_current(generation) else {
                continue;
            };
            current
        } else {
            let Some(current) = shared.callback_generation(window, generation, delivery_scope)
            else {
                continue;
            };
            current
        };
        if read.is_some_and(|id| !shared.has_read(id)) || message.delivery_cancelled() {
            continue;
        }
        instance.select_context(window, generation);
        instance.request_scope(request_scope.clone());
        if let Message::Event { attachment, .. } = &mut message
            && let Some((id, blob)) = attachment.take()
        {
            instance.adopt_blob(id, blob)?;
        }
        if let Message::Completed {
            operation, result, ..
        } = &mut message
            && shared
                .operations
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(operation)
                .is_some_and(|pending| pending.cancel.is_cancelled())
        {
            *result = Err(ErrorCode::Cancelled);
        }
        let bytes = match &mut message {
            Message::Event { bytes, .. } => std::mem::take(bytes),
            Message::Closed { window, .. } => {
                serde_json::to_vec(&serde_json::json!({"event":"window_closed","window":window}))
                    .map_err(|_| ErrorCode::Internal)?
            }
            Message::Cancelled { request, .. } => serde_json::to_vec(&serde_json::json!({
                "event":"stream_read_cancelled", "request_id":request, "generation":generation
            }))
            .map_err(|_| ErrorCode::Internal)?,
            Message::Sweep => unreachable!(),
            Message::Completed {
                operation, result, ..
            } => {
                let result = match result {
                    Ok(outcome) => {
                        let mut value = std::mem::take(&mut outcome.value);
                        let size = crate::json_fits(&value, MESSAGE_LIMIT - 1024);
                        let delivered = if let Err(error) = size {
                            Err(error)
                        } else if let Some(blob) = &outcome.blob {
                            match value.as_object_mut() {
                                Some(obj) => instance.deliver_blob(blob.clone()).map(|id| {
                                    obj.insert("blob".into(), serde_json::json!(Id(id)));
                                }),
                                None => Err(ErrorCode::InvalidArgument),
                            }
                        } else {
                            Ok(())
                        };
                        match delivered {
                            Ok(()) => {
                                outcome.acknowledge();
                                serde_json::json!({"ok":value})
                            }
                            Err(code) => serde_json::json!({"error":{"code":code as i32}}),
                        }
                    }
                    Err(error) => serde_json::json!({"error":{"code":*error as i32}}),
                };
                serde_json::to_vec(&serde_json::json!({"event":"completed","operation_id":Id(*operation),"generation":generation,"result":result}))
                    .map_err(|_| ErrorCode::Internal)?
            }
        };
        let bytes = if let Some(window) = window {
            wrap_window_event(window, generation, &bytes)?
        } else {
            bytes
        };
        if let Message::Completed {
            result: Ok(outcome),
            ..
        } = &mut message
        {
            drop(outcome.pending.take());
        }
        if let Message::Completed { operation, .. } = &message {
            shared
                .operations
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(operation);
        }
        if let Some(id) = read
            && matches!(&message, Message::Event { .. })
            && !shared.deliver_read(id)
        {
            continue;
        }
        let queue_revision = match &message {
            Message::Event { queue_revision, .. } | Message::Completed { queue_revision, .. } => {
                *queue_revision
            }
            _ => None,
        };
        instance.begin_event(generation, read, queue_revision);
        let initialization = matches!(
            &message,
            Message::Event {
                initialization: true,
                ..
            }
        );
        let turn = match &message {
            Message::Event { component, .. } => component.as_ref(),
            _ => None,
        };
        if let Some(t) = turn {
            let Some(w) = window else {
                continue;
            };
            #[cfg(test)]
            t.checkpoint(component::Checkpoint::Claim, w);
            let begin = t.purpose == component::Purpose::Use(iris_api::v2::ComponentChange::Begin);
            let session = Arc::downgrade(&t.session);
            // A stale subscription has not entered the guest. Do not claim
            // execution and then report a possibly applied write.
            if !begin && !subscriptions.get(&w).is_some_and(|s| s.ptr_eq(&session)) {
                continue;
            }
            if !t.claim(&shared.cancel) {
                continue;
            }
            if begin {
                subscriptions.insert(w, session);
            }
        }
        instance.component_call(turn.is_some());
        let mut reply = match if initialization {
            instance.call(&bytes, Duration::from_secs(5))
        } else {
            instance.on_event(&bytes)
        } {
            Ok(reply) => reply,
            Err(code) => {
                if code != ErrorCode::Cancelled {
                    let phase = if initialization {
                        "Init callback"
                    } else {
                        "Event callback"
                    };
                    let detail = match code {
                        ErrorCode::Timeout => format!("{phase} timed out (Timeout)"),
                        ErrorCode::QuotaExceeded => {
                            format!("{phase} exceeded memory or message quota (QuotaExceeded)")
                        }
                        _ => format!("{phase} trapped or failed ABI codec ({code:?})"),
                    };
                    record_actor_error(diag, code, &detail);
                }
                return Err(code);
            }
        };
        instance.component_call(false);
        #[cfg(test)]
        if let Some(t) = turn {
            t.checkpoint(component::Checkpoint::GuestReturned, window.unwrap());
        }
        if let Reply::Ok { ok } = &mut reply
            && let Some(code) = crate::validation::prepare_content(
                ok,
                shared.content,
                shared.grants.contains(&Capability::UploadSelection),
            )
            .inspect_err(|&code| {
                record_actor_error(diag, code, "Invalid or undeclared content control");
            })?
        {
            // Only discard a bad document in an otherwise valid, display-only
            // refresh. Never mask a missing permission, invalid control, failed
            // initialization, or a reply that could acknowledge an effect.
            if let Err((error, detail)) =
                shared.validate_commands_detailed(ok, window, user_initiated)
            {
                record_actor_error(diag, error, &detail);
                return Err(error);
            }
            record_actor_error(diag, code, "Rejected rich text document");
            if initialization
                || !shared.initialized.load(Ordering::Acquire)
                || turn.is_some()
                || window.is_some_and(|w| subscriptions.contains_key(&w))
                || !ok.iter().all(|c| {
                    matches!(
                        c,
                        HostCommand::SetSidebar { .. }
                            | HostCommand::SetDockPanel { .. }
                            | HostCommand::OpenModal { .. }
                            | HostCommand::CollectionBatch { .. }
                    )
                })
            {
                return Err(code);
            }
            // Resolve pending reads through the ordinary failure path, without
            // publishing any part of the rejected document or waiting for expiry.
            ok.retain_mut(|command| {
                let HostCommand::CollectionBatch { batch } = command else {
                    return false;
                };
                *command = HostCommand::CollectionError {
                    mount_id: batch.mount_id,
                    request_id: batch.request_id,
                    retryable: true,
                };
                true
            });
        }
        if let Reply::Ok { ok } = &mut reply
            && let Some(w) = window
            && let Some(channel) = subscriptions.get(&w)
            && (turn.is_some() || !ok.is_empty())
        {
            if let Some(session) = channel.upgrade() {
                if let Err(code) =
                    component::receive(shared, w, generation, &session, turn, ok, Some(&message))
                {
                    record_actor_error(diag, code, "Invalid component reply or forbidden effect");
                    return Err(code);
                }
            } else {
                component::discard_projection(ok);
            }
        }
        match reply {
            Reply::Ok { ok } if !ok.is_empty() => {
                if let Err((code, detail)) =
                    shared.validate_commands_detailed(&ok, window, user_initiated)
                {
                    record_actor_error(diag, code, &detail);
                    return Err(code);
                }
                // An insertion is a one-shot capability on the exact editor selected when the user clicked.
                let mut inserts = ok.iter().filter_map(|cmd| match cmd {
                    HostCommand::WriteTextArea {
                        session_id,
                        base_revision,
                        edit: iris_api::TextEdit::InsertAtSelection { .. },
                        ..
                    } => Some(iris_api::EditorTarget {
                        session_id: *session_id,
                        revision: *base_revision,
                    }),
                    _ => None,
                });
                if let Some(target) = inserts.next()
                    && (!user_initiated
                        || inserts.next().is_some()
                        || !matches!(serde_json::from_slice::<iris_api::v2::HostEvent<serde_json::Value>>(&bytes),Ok(iris_api::v2::HostEvent::Window{body,..}) if matches!(*body,iris_api::v2::HostEvent::DockPanelAction{editor:Some(issued),..} if issued==target)))
                {
                    return Err(ErrorCode::Denied);
                }
                let mut ids = BTreeSet::new();
                for id in ok.iter().flat_map(HostCommand::blobs) {
                    if !ids.insert(id) {
                        record_actor_error(
                            diag,
                            ErrorCode::InvalidArgument,
                            "Returned commands referenced the same Blob handle more than once",
                        );
                        return Err(ErrorCode::InvalidArgument);
                    }
                }
                let blobs = match instance.detach_blobs(&ids) {
                    Ok(blobs) => blobs,
                    Err(code) => {
                        record_actor_error(
                            diag,
                            code,
                            &format!(
                                "Failed to detach Blob handle for returned command ({code:?})"
                            ),
                        );
                        return Err(code);
                    }
                };
                if !shared.is_update_deliverable(window, generation, &ok)
                    || request_scope
                        .as_ref()
                        .is_some_and(EventRequest::is_cancelled)
                {
                    continue;
                }
                let update_bytes = (crate::json_len(&ok, MESSAGE_LIMIT).unwrap_or(MESSAGE_LIMIT)
                    * 8
                    + 1024) as u64;
                let memory = shared
                    .ledger
                    .reserve(&shared.owner, &[(Resource::HostBytes, update_bytes)])?;
                let update = Update {
                    queue_revision,
                    commands: ok,
                    blobs,
                    generation,
                    window,
                    user_initiated,
                    request_scope,
                    _memory: memory,
                };
                if push_update(updates, shared, update, window, generation)? {
                    (shared.wake)();
                }
            }
            Reply::Error { error } => {
                let code = ErrorCode::from_i32(error.code).unwrap_or(ErrorCode::Internal);
                // A demuxer may abandon a range while the guest is still filling it.
                // An expired read's reply is local to that request. Terminating the
                // stream actor here would also cancel the replacement range.
                if matches!(code, ErrorCode::StaleHandle | ErrorCode::Cancelled)
                    && read.is_some_and(|id| !shared.has_read(id))
                {
                    continue;
                }
                let detail = if error.message.trim().is_empty() {
                    format!("Plugin returned error ({code:?})")
                } else {
                    format!("Plugin returned error ({code:?}): {}", error.message)
                };
                record_actor_error(diag, code, &detail);
                return Err(code);
            }
            _ => {}
        }
        if initialization && !shared.initialized.swap(true, Ordering::AcqRel) {
            (shared.wake)();
        }
    }
    Ok(())
}

fn push_update(
    updates: &SharedUpdates,
    shared: &Arc<Mailbox>,
    update: Update,
    window: Option<Id>,
    generation: Generation,
) -> Result<bool, ErrorCode> {
    let (lock, cv) = &**updates;
    let deadline = Deadline::after(Duration::from_secs(5));
    let mut woke = false;
    let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
    while queue.items.len() >= 32 {
        if queue.closed || shared.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if !shared.is_update_deliverable(window, generation, &update.commands)
            || update.is_cancelled()
        {
            return Ok(false);
        }
        let remaining = deadline
            .remaining_capped(Duration::from_millis(50))
            .map_err(|_| ErrorCode::Backpressure)?;
        if !woke {
            woke = true;
            drop(queue);
            (shared.wake)();
            queue = lock.lock().unwrap_or_else(|e| e.into_inner());
            continue;
        }
        queue = cv
            .wait_timeout(queue, remaining)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    if queue.closed || shared.cancel.is_cancelled() {
        return Err(ErrorCode::Cancelled);
    }
    queue.items.push_back(update);
    Ok(true)
}

fn wrap_window_event(
    window: Id,
    generation: Generation,
    body: &[u8],
) -> Result<Vec<u8>, ErrorCode> {
    use std::io::Write;
    let mut out = Vec::with_capacity(body.len().saturating_add(128));
    let _ = write!(
        out,
        "{{\"event\":\"window\",\"window\":\"{}\",\"generation\":{{\"media\":\"{}\",\"seek\":\"{}\",\"context\":\"{}\"}},\"body\":",
        window.0, generation.media.0, generation.seek.0, generation.context.0
    );
    if out.len().saturating_add(body.len()).saturating_add(1) > MESSAGE_LIMIT {
        return Err(ErrorCode::QuotaExceeded);
    }
    out.extend_from_slice(body);
    out.push(b'}');
    Ok(out)
}

#[cfg(test)]
mod tests;
