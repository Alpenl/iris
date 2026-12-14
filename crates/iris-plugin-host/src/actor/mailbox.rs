use super::{
    Blob, DetachedBlob, Executor, IoOutcome, Ledger, PendingOperation, ReadResult, ReadSlot,
    ReadTicket, Reservation, Resource, Status, TaskLease, next_id,
};
use crate::json_error;
use iris_api::v2::{
    CHUNK_LIMIT, Capability, ErrorCode, Generation, HostCommand, Id, MESSAGE_LIMIT, Role,
    task::Task,
};
use iris_base::net::http_client::HttpCancel;
use iris_base::rt::CancelToken;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
mod windows;

pub(super) fn is_context_scoped_task(role: Role, task: &Task) -> bool {
    matches!(
        task,
        Task::StateRead { .. }
            | Task::StateWrite { .. }
            | Task::StateList { .. }
            | Task::SecretRead { .. }
            | Task::SecretWrite { .. }
            | Task::BeginAuth { .. }
            | Task::OpenAuth { .. }
    ) || (role == Role::Control
        && matches!(
            task,
            Task::OriginLookup { .. }
                | Task::HttpStart { .. }
                | Task::HttpRead { .. }
                | Task::HttpWrite { .. }
        ))
}

pub(super) enum Message {
    Sweep,
    Closed {
        window: Id,
        _lease: Reservation,
    },
    Event {
        bytes: Vec<u8>,
        initialization: bool,
        user_initiated: bool,
        seek_tolerant: bool,
        request_cancel: Option<HttpCancel>,
        generation: Generation,
        window: Option<Id>,
        read: Option<Id>,
        attachment: Option<(Id, DetachedBlob)>,
        _memory: Reservation,
    },
    Completed {
        operation: u64,
        result: Result<IoOutcome, ErrorCode>,
        generation: Generation,
        window: Option<Id>,
        context_scoped: bool,
        request_cancel: Option<HttpCancel>,
        read: Option<Id>,
        _lease: TaskLease,
    },
    Cancelled {
        request: Id,
        read: ReadPending,
    },
}
impl Message {
    pub(crate) fn request_cancel(&self) -> Option<HttpCancel> {
        match self {
            Self::Event { request_cancel, .. } | Self::Completed { request_cancel, .. } => {
                request_cancel.clone()
            }
            _ => None,
        }
    }
    pub(crate) fn window(&self) -> Option<Id> {
        match self {
            Self::Event { window, .. } | Self::Completed { window, .. } => *window,
            _ => None,
        }
    }
    pub(crate) fn is_context_scoped(&self) -> bool {
        matches!(
            self,
            Self::Completed {
                context_scoped: true,
                ..
            }
        )
    }
    pub(crate) fn is_user_initiated(&self) -> bool {
        matches!(
            self,
            Self::Event {
                user_initiated: true,
                ..
            }
        )
    }
    pub(crate) fn is_seek_tolerant(&self) -> bool {
        matches!(
            self,
            Self::Event {
                seek_tolerant: true,
                ..
            }
        )
    }
}
struct WindowContext {
    generation: Generation,
    cancel: HttpCancel,
    context_cancel: HttpCancel,
    ready: bool,
    _lease: Reservation,
}

fn pop_ready(
    queue: &mut VecDeque<Message>,
    windows: &BTreeMap<Id, WindowContext>,
) -> Option<Message> {
    let idx = queue.iter().position(|message| {
        message
            .window()
            .and_then(|id| windows.get(&id))
            .is_none_or(|scope| scope.ready)
    })?;
    queue.remove(idx)
}
pub(super) struct ReadPending {
    // This marker shares the request's lifetime and bounded reservation. A
    // cancelled request carries it to the actor instead of retaining history.
    pub delivered: bool,
    pub offset: u64,
    pub len: u32,
    pub size: Option<u64>,
    pub generation: Generation,
    pub slot: Arc<ReadSlot>,
    pub cancel: HttpCancel,
    pub lease: Arc<ReadLease>,
}
pub(super) struct ReadLease {
    reservation: Option<Reservation>,
    slots: Arc<AtomicUsize>,
}
impl Drop for ReadLease {
    fn drop(&mut self) {
        // Release Ledger quota before freeing the slot counter so a caller
        // observing `slots` drop never races with still-held `StreamRead`.
        drop(self.reservation.take());
        self.slots.fetch_sub(1, Ordering::AcqRel);
    }
}
pub(super) struct IoContext {
    pub generation: Generation,
    pub cancel: HttpCancel,
    pub read: Option<Arc<ReadLease>>,
}
struct State {
    status: Status,
    generation: Generation,
    io_cancel: HttpCancel,
    context_io_cancel: HttpCancel,
    events: VecDeque<Message>,
    completions: VecDeque<Message>,
    reads: BTreeMap<u64, ReadPending>,
    prefer_completion: bool,
    windows: BTreeMap<Id, WindowContext>,
    sweep: bool,
    closed: VecDeque<Message>,
}
pub(super) struct Mailbox {
    pub id: u64,
    pub owner: String,
    pub role: Role,
    pub ledger: Ledger,
    pub executor: Arc<dyn Executor>,
    pub cancel: CancelToken,
    pub done: AtomicBool,
    pub initialized: AtomicBool,
    pub in_callback: AtomicBool,
    pub outstanding: Arc<AtomicUsize>,
    pub operations: Arc<Mutex<BTreeMap<u64, PendingOperation>>>,
    reads: Arc<AtomicUsize>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
    grants: BTreeSet<Capability>,
    state: Mutex<State>,
    changed: Condvar,
}

impl Mailbox {
    pub(crate) fn new(
        owner: String,
        role: Role,
        generation: Generation,
        grants: BTreeSet<Capability>,
        ledger: Ledger,
        executor: Arc<dyn Executor>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, ErrorCode> {
        Ok(Self {
            id: next_id()?,
            owner,
            role,
            ledger,
            executor,
            wake,
            grants,
            cancel: CancelToken::new(),
            done: AtomicBool::new(false),
            initialized: AtomicBool::new(false),
            in_callback: AtomicBool::new(false),
            outstanding: Arc::new(AtomicUsize::new(0)),
            operations: Arc::new(Mutex::new(BTreeMap::new())),
            reads: Arc::new(AtomicUsize::new(0)),
            changed: Condvar::new(),
            state: Mutex::new(State {
                status: Status::Initializing,
                generation,
                io_cancel: HttpCancel::default(),
                context_io_cancel: HttpCancel::default(),
                events: VecDeque::new(),
                completions: VecDeque::new(),
                reads: BTreeMap::new(),
                prefer_completion: true,
                windows: BTreeMap::new(),
                sweep: false,
                closed: VecDeque::new(),
            }),
        })
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(crate) fn status(&self) -> Status {
        self.lock().status
    }
    pub(crate) fn set_status(&self, status: Status) {
        self.lock().status = status;
        (self.wake)();
    }
    pub(crate) fn has_read(&self, id: Id) -> bool {
        self.lock().reads.contains_key(&id.0)
    }
    pub(crate) fn deliver_read(&self, id: Id) -> bool {
        let mut state = self.lock();
        let Some(read) = state.reads.get_mut(&id.0) else {
            return false;
        };
        read.delivered = true;
        true
    }
    #[cfg(test)]
    pub(crate) fn active_read_slots(&self) -> usize {
        self.reads.load(Ordering::Acquire)
    }
    #[cfg(test)]
    pub(crate) fn io_context(
        &self,
        read: Option<Id>,
        window: Option<Id>,
    ) -> Result<IoContext, ErrorCode> {
        self.io_context_scoped(read, window, false)
    }

    pub(crate) fn io_context_scoped(
        &self,
        read: Option<Id>,
        window: Option<Id>,
        context_scoped: bool,
    ) -> Result<IoContext, ErrorCode> {
        let state = self.lock();
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if let Some(window) = window {
            if read.is_some() || self.role != Role::Control {
                return Err(ErrorCode::Denied);
            }
            let scope = state.windows.get(&window).ok_or(ErrorCode::StaleHandle)?;
            if !scope.ready {
                return Err(ErrorCode::Backpressure);
            }
            let parent = if context_scoped {
                &scope.context_cancel
            } else {
                &scope.cancel
            };
            return Ok(IoContext {
                generation: scope.generation,
                cancel: parent.child().map_err(|_| ErrorCode::Cancelled)?,
                read: None,
            });
        }
        let (parent, read) = match read {
            Some(id) => {
                let read = state.reads.get(&id.0).ok_or(ErrorCode::Cancelled)?;
                (&read.cancel, Some(read.lease.clone()))
            }
            None => (
                if context_scoped {
                    &state.context_io_cancel
                } else {
                    &state.io_cancel
                },
                None,
            ),
        };
        Ok(IoContext {
            generation: state.generation,
            cancel: parent.child().map_err(|_| ErrorCode::Cancelled)?,
            read,
        })
    }

    pub(crate) fn send(
        &self,
        bytes: Vec<u8>,
        attachment: Option<(Id, DetachedBlob)>,
    ) -> Result<(), ErrorCode> {
        let memory = self.ledger.reserve(
            &self.owner,
            &[(Resource::HostBytes, (MESSAGE_LIMIT * 32) as u64)],
        )?;
        let initialization = iris_core::bounded_json::decode::<IsInitEvent>(&bytes, MESSAGE_LIMIT)
            .map_err(json_error)?
            .0;
        let mut state = self.lock();
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if state.events.len() >= 32 {
            return Err(ErrorCode::Backpressure);
        }
        let generation = state.generation;
        state.events.push_back(Message::Event {
            bytes,
            initialization,
            user_initiated: false,
            seek_tolerant: false,
            request_cancel: None,
            generation,
            window: None,
            read: None,
            attachment,
            _memory: memory,
        });
        self.changed.notify_one();
        Ok(())
    }
    pub(crate) fn refresh_context(
        &self,
        expected: Generation,
        generation: Generation,
        bytes: Vec<u8>,
        attachment: (Id, DetachedBlob),
    ) -> Result<(), ErrorCode> {
        let memory = self.ledger.reserve(
            &self.owner,
            &[(Resource::HostBytes, (MESSAGE_LIMIT * 32) as u64)],
        )?;
        let mut state = self.lock();
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if state.generation.media != expected.media
            || expected.media != generation.media
            || generation.context.0 <= expected.context.0
            || generation.context.0 <= state.generation.context.0
        {
            return Err(ErrorCode::StaleHandle);
        }
        let mut updated = state.generation;
        updated.context = generation.context;
        let generation = updated;
        if state.events.len() >= 32 {
            return Err(ErrorCode::Backpressure);
        }
        // Commit queue admission and version together. A concurrent read cannot
        // observe the new version before the context event is queued.
        state.events.push_back(Message::Event {
            bytes,
            initialization: false,
            user_initiated: false,
            seek_tolerant: false,
            request_cancel: None,
            generation,
            window: None,
            read: None,
            attachment: Some(attachment),
            _memory: memory,
        });
        state.generation = generation;
        self.changed.notify_one();
        Ok(())
    }
    pub(crate) fn next(&self) -> Option<Message> {
        let mut state = self.lock();
        loop {
            if self.cancel.is_cancelled() {
                return None;
            }
            if std::mem::take(&mut state.sweep) {
                return Some(Message::Sweep);
            }
            if let Some(message) = state.closed.pop_front() {
                self.in_callback.store(true, Ordering::Release);
                return Some(message);
            }
            let s = &mut *state;
            let message = if s.prefer_completion {
                pop_ready(&mut s.completions, &s.windows)
                    .or_else(|| pop_ready(&mut s.events, &s.windows))
            } else {
                pop_ready(&mut s.events, &s.windows)
                    .or_else(|| pop_ready(&mut s.completions, &s.windows))
            };
            s.prefer_completion = !s.prefer_completion;
            if message.is_some() {
                self.in_callback.store(true, Ordering::Release);
                return message;
            }
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
    pub(crate) fn complete(&self, message: Message) {
        let mut state = self.lock();
        if self.cancel.is_cancelled() {
            return;
        }
        // Every accepted task already owns one of 32 per-plugin task slots;
        // ordinary events cannot occupy its terminal delivery capacity.
        state.completions.push_back(message);
        self.changed.notify_one();
    }
    pub(crate) fn advance(&self, generation: Generation) -> Result<(), ErrorCode> {
        let (cancel, context_cancel, reads) = {
            let mut state = self.lock();
            if self.cancel.is_cancelled() {
                return Err(ErrorCode::Cancelled);
            }
            let old = state.generation;
            if generation.media.0 < old.media.0
                || generation.seek.0 < old.seek.0
                || generation.context.0 < old.context.0
                || generation == old
            {
                return Err(ErrorCode::StaleHandle);
            }
            state.generation = generation;
            if generation.media == old.media && generation.seek == old.seek {
                // Context refresh alone permits in-flight reads bound to the old
                // version. Explicit revocation must use stop/seek cancellation.
                return Ok(());
            }
            let context_changed = generation.context != old.context;
            let context_cancel = if context_changed {
                Some(std::mem::take(&mut state.context_io_cancel))
            } else {
                None
            };
            state
                .events
                .retain(|m| m.window().is_some() || matches!(m, Message::Event { read: None, .. }));
            state
                .completions
                .retain(|m| m.window().is_some() || (!context_changed && m.is_context_scoped()));
            state.sweep = true;
            (
                std::mem::take(&mut state.io_cancel),
                context_cancel,
                std::mem::take(&mut state.reads),
            )
        };
        cancel.cancel();
        if let Some(context_cancel) = context_cancel {
            context_cancel.cancel();
        }
        self.executor.generation_changed(generation);
        for (_, read) in reads {
            read.slot.deliver(Err(ErrorCode::Cancelled));
        }
        self.changed.notify_one();
        Ok(())
    }
    pub(crate) fn stop(&self) {
        if !self.cancel.cancel() {
            return;
        }
        let (cancel, context_cancel, reads, windows) = {
            let mut state = self.lock();
            state.status = Status::Stopping;
            state.events.clear();
            state.completions.clear();
            state.closed.clear();
            (
                std::mem::take(&mut state.io_cancel),
                std::mem::take(&mut state.context_io_cancel),
                std::mem::take(&mut state.reads),
                std::mem::take(&mut state.windows),
            )
        };
        cancel.cancel();
        context_cancel.cancel();
        for (_, scope) in windows {
            scope.cancel.cancel();
            scope.context_cancel.cancel();
        }
        for (_, read) in reads {
            read.slot.deliver(Err(ErrorCode::Cancelled));
        }
        self.executor.stop();
        self.changed.notify_one();
        (self.wake)();
    }
    pub(crate) fn read(
        self: &Arc<Self>,
        resource: String,
        offset: u64,
        len: u32,
        size: Option<u64>,
    ) -> Result<ReadTicket, ErrorCode> {
        if self.role != Role::Stream {
            return Err(ErrorCode::Denied);
        }
        if len == 0
            || len as usize > CHUNK_LIMIT
            || resource.is_empty()
            || resource.len() > 512
            || offset.checked_add(u64::from(len)).is_none()
            || size.is_some_and(|n| offset > n)
        {
            return Err(ErrorCode::RangeInvalid);
        }
        let reservation = self.ledger.reserve(
            &self.owner,
            &[(Resource::StreamRead, 1), (Resource::HostBytes, 4096)],
        )?;
        self.reads
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < 4).then_some(n + 1)
            })
            .map_err(|_| ErrorCode::Backpressure)?;
        let lease = Arc::new(ReadLease {
            reservation: Some(reservation),
            slots: self.reads.clone(),
        });
        let memory = self.ledger.reserve(
            &self.owner,
            &[(Resource::HostBytes, (MESSAGE_LIMIT * 32) as u64)],
        )?;
        let mut state = self.lock();
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if state.reads.len() >= 4 || state.events.len() >= 32 {
            return Err(ErrorCode::Backpressure);
        }
        let request = next_id()?;
        let generation = state.generation;
        let bytes = serde_json::to_vec(
            &serde_json::json!({"event":"stream_read","request_id":Id(request),
            "generation":generation,"resource_id":resource,"offset":iris_api::v2::WireU64(offset),"len":len}),
        )
        .map_err(|_| ErrorCode::Internal)?;
        let slot = ReadSlot::new();
        let cancel = state.io_cancel.child().map_err(|_| ErrorCode::Cancelled)?;
        state.reads.insert(
            request,
            ReadPending {
                delivered: false,
                offset,
                len,
                size,
                generation,
                slot: slot.clone(),
                cancel,
                lease,
            },
        );
        state.events.push_back(Message::Event {
            bytes,
            initialization: false,
            user_initiated: false,
            seek_tolerant: false,
            request_cancel: None,
            generation,
            read: Some(Id(request)),
            window: None,
            attachment: None,
            _memory: memory,
        });
        self.changed.notify_one();
        Ok(ReadTicket::new(request, self.clone(), slot))
    }
    pub(crate) fn reply(
        &self,
        request: u64,
        blob: Arc<Blob>,
        eof: bool,
    ) -> Result<usize, ErrorCode> {
        let mut state = self.lock();
        let read = state.reads.get(&request).ok_or(ErrorCode::StaleHandle)?;
        let count = blob.bytes.len();
        if read.generation.media != state.generation.media
            || read.generation.seek != state.generation.seek
        {
            return Err(ErrorCode::StaleHandle);
        }
        if count > read.len as usize || (count == 0 && !eof) {
            return Err(ErrorCode::RangeInvalid);
        }
        let end = read
            .offset
            .checked_add(count as u64)
            .ok_or(ErrorCode::RangeInvalid)?;
        if read
            .size
            .is_some_and(|size| end > size || (eof && end != size))
        {
            return Err(ErrorCode::RangeInvalid);
        }
        let read = state.reads.remove(&request).ok_or(ErrorCode::StaleHandle)?;
        drop(state);
        read.cancel.cancel();
        if !read.slot.deliver(Ok(ReadResult { blob, eof })) {
            return Err(ErrorCode::Cancelled);
        }
        Ok(count)
    }
    pub(crate) fn fail(&self, request: u64, error: ErrorCode) -> Result<(), ErrorCode> {
        let read = self
            .lock()
            .reads
            .remove(&request)
            .ok_or(ErrorCode::StaleHandle)?;
        read.cancel.cancel();
        if !read.slot.deliver(Err(error)) {
            return Err(ErrorCode::Cancelled);
        }
        Ok(())
    }
    pub(crate) fn cancel_read(&self, request: u64) {
        let read = self.lock().reads.remove(&request);
        if let Some(read) = read {
            read.cancel.cancel();
            read.slot.deliver(Err(ErrorCode::Cancelled));
            // Cancellation delivery keeps the read reservation. A guest that
            // never drains it cannot create an unbounded notification queue.
            self.complete(Message::Cancelled {
                request: Id(request),
                read,
            });
        }
    }

    pub(crate) fn validate_commands_detailed(
        &self,
        commands: &[HostCommand],
        window: Option<Id>,
        user_initiated: bool,
    ) -> Result<(), (ErrorCode, String)> {
        if self.role != Role::Control {
            return Err((
                ErrorCode::Denied,
                "非控制实例禁止返回宿主控制指令".to_owned(),
            ));
        }
        for command in commands {
            if window.is_none() && !is_global_command(command) {
                return Err((
                    ErrorCode::Denied,
                    format!("非窗口上下文禁止返回指令 {}", command_name(command)),
                ));
            }
            if matches!(command, HostCommand::CopyToClipboard { .. }) && !user_initiated {
                return Err((
                    ErrorCode::Denied,
                    "CopyToClipboard 仅允许在用户主动交互事件中调用".to_owned(),
                ));
            }
            if matches!(command, HostCommand::ActivatePreset { .. }) && !user_initiated {
                return Err((
                    ErrorCode::Denied,
                    "ActivatePreset 仅允许在用户主动交互事件中调用".to_owned(),
                ));
            }
            if !command.authorized(&self.grants) {
                return Err((
                    ErrorCode::Denied,
                    format!("指令 {} 缺少所需权限", command_name(command)),
                ));
            }
            if let Err(code) = crate::validation::command(command) {
                return Err((
                    code,
                    format!("指令 {} 参数校验失败 ({code:?})", command_name(command)),
                ));
            }
        }
        Ok(())
    }
}

pub(crate) fn is_global_command(command: &HostCommand) -> bool {
    matches!(
        command,
        HostCommand::SetSources { .. }
            | HostCommand::SetSidebar { .. }
            | HostCommand::SetToolbar { .. }
            | HostCommand::SetStatuses { .. }
            | HostCommand::SetOverlay { .. }
            | HostCommand::SetTheme { .. }
            | HostCommand::SetPreset { .. }
            | HostCommand::PublishSourceSummaries { .. }
            | HostCommand::Log { .. }
    )
}

pub(crate) fn command_name(command: &HostCommand) -> &'static str {
    match command {
        HostCommand::TogglePlayback => "TogglePlayback",
        HostCommand::SetPaused { .. } => "SetPaused",
        HostCommand::StopPlayback => "StopPlayback",
        HostCommand::SeekRelative { .. } => "SeekRelative",
        HostCommand::SeekAbsolute { .. } => "SeekAbsolute",
        HostCommand::SeekPercent { .. } => "SeekPercent",
        HostCommand::FrameStep => "FrameStep",
        HostCommand::FrameBackStep => "FrameBackStep",
        HostCommand::NextChapter => "NextChapter",
        HostCommand::PrevChapter => "PrevChapter",
        HostCommand::SelectChapter { .. } => "SelectChapter",
        HostCommand::SubSeekPrev => "SubSeekPrev",
        HostCommand::SubSeekNext => "SubSeekNext",
        HostCommand::SetSpeed { .. } => "SetSpeed",
        HostCommand::SetVolume { .. } => "SetVolume",
        HostCommand::ToggleMute => "ToggleMute",
        HostCommand::OpenNext => "OpenNext",
        HostCommand::OpenPrevious => "OpenPrevious",
        HostCommand::ToggleFavorite => "ToggleFavorite",
        HostCommand::SetAbLoop { .. } => "SetAbLoop",
        HostCommand::ClearAbLoop => "ClearAbLoop",
        HostCommand::SelectSubtitleTrack { .. } => "SelectSubtitleTrack",
        HostCommand::SelectSecondarySubtitleTrack { .. } => "SelectSecondarySubtitleTrack",
        HostCommand::SelectAudioTrack { .. } => "SelectAudioTrack",
        HostCommand::ToggleSubtitles => "ToggleSubtitles",
        HostCommand::ToggleSecondarySubtitles => "ToggleSecondarySubtitles",
        HostCommand::SetSubtitleDelay { .. } => "SetSubtitleDelay",
        HostCommand::SetSubtitlePosition { .. } => "SetSubtitlePosition",
        HostCommand::SetAudioDelay { .. } => "SetAudioDelay",
        HostCommand::SetAudioEqPreset { .. } => "SetAudioEqPreset",
        HostCommand::SetAudioChannels { .. } => "SetAudioChannels",
        HostCommand::SetLoop { .. } => "SetLoop",
        HostCommand::CycleAspect => "CycleAspect",
        HostCommand::SetAspect { .. } => "SetAspect",
        HostCommand::RotateMedia { .. } => "RotateMedia",
        HostCommand::ToggleHFlip => "ToggleHFlip",
        HostCommand::ToggleVFlip => "ToggleVFlip",
        HostCommand::SetVideoEq { .. } => "SetVideoEq",
        HostCommand::ResetVideoEq => "ResetVideoEq",
        HostCommand::SetDeinterlace { .. } => "SetDeinterlace",
        HostCommand::TakeScreenshot => "TakeScreenshot",
        HostCommand::ToggleFullscreen => "ToggleFullscreen",
        HostCommand::SetAlwaysOnTop { .. } => "SetAlwaysOnTop",
        HostCommand::QueueRemove { .. } => "QueueRemove",
        HostCommand::QueueClear => "QueueClear",
        HostCommand::QueuePlayIndex { .. } => "QueuePlayIndex",
        HostCommand::SetQueueOrder { .. } => "SetQueueOrder",
        HostCommand::OpenSourceEntry { .. } => "OpenSourceEntry",
        HostCommand::OpenSourceFolder { .. } => "OpenSourceFolder",
        HostCommand::QueueAdd { .. } => "QueueAdd",
        HostCommand::SwitchVariant { .. } => "SwitchVariant",
        HostCommand::ShowToast { .. } => "ShowToast",
        HostCommand::ShowOsd { .. } => "ShowOsd",
        HostCommand::SetSidebar { .. } => "SetSidebar",
        HostCommand::FocusSidebar { .. } => "FocusSidebar",
        HostCommand::SetStatuses { .. } => "SetStatuses",
        HostCommand::SetOverlay { .. } => "SetOverlay",
        HostCommand::SetToolbar { .. } => "SetToolbar",
        HostCommand::OpenModal { .. } => "OpenModal",
        HostCommand::CloseModal { .. } => "CloseModal",
        HostCommand::SetTheme { .. } => "SetTheme",
        HostCommand::SetPreset { .. } => "SetPreset",
        HostCommand::ActivatePreset { .. } => "ActivatePreset",
        HostCommand::SetSources { .. } => "SetSources",
        HostCommand::RefreshSource { .. } => "RefreshSource",
        HostCommand::ProvideSourcePage { .. } => "ProvideSourcePage",
        HostCommand::ResolveStream { .. } => "ResolveStream",
        HostCommand::SourceError { .. } => "SourceError",
        HostCommand::UpdateStreamContext { .. } => "UpdateStreamContext",
        HostCommand::UpdateManifest { .. } => "UpdateManifest",
        HostCommand::AttachSubtitle { .. } => "AttachSubtitle",
        HostCommand::AttachAudioTrack { .. } => "AttachAudioTrack",
        HostCommand::SetMonitorLut { .. } => "SetMonitorLut",
        HostCommand::SetTimelineMeta { .. } => "SetTimelineMeta",
        HostCommand::SetTimedOverlay { .. } => "SetTimedOverlay",
        HostCommand::AppendTimedCues { .. } => "AppendTimedCues",
        HostCommand::ClearTimedOverlay { .. } => "ClearTimedOverlay",
        HostCommand::EditAnnotation { .. } => "EditAnnotation",
        HostCommand::ReadAnnotation { .. } => "ReadAnnotation",
        HostCommand::RequestOrigin { .. } => "RequestOrigin",
        HostCommand::CopyToClipboard { .. } => "CopyToClipboard",
        HostCommand::SetWorkbenchRegion { .. } => "SetWorkbenchRegion",
        HostCommand::PublishSourceSummaries { .. } => "PublishSourceSummaries",
        HostCommand::ExecuteScopedSubtitleTransfer { .. } => "ExecuteScopedSubtitleTransfer",
        HostCommand::SubmitTranslatedSubtitle { .. } => "SubmitTranslatedSubtitle",
        HostCommand::Log { .. } => "Log",
    }
}

/// Zero-allocation detector for `{"event":"init", ...}` that still accepts any
/// valid JSON value (matching `serde_json::Value::get("event")`) while
/// `bounded_json::decode` enforces byte/depth/duplicate-key invariants.
struct IsInitEvent(bool);

impl<'de> serde::Deserialize<'de> for IsInitEvent {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct InitVisitor;
        impl<'de> serde::de::Visitor<'de> for InitVisitor {
            type Value = IsInitEvent;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(IsInitEvent(false))
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(IsInitEvent(false))
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(IsInitEvent(false))
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(IsInitEvent(false))
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(IsInitEvent(false))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(IsInitEvent(false))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(IsInitEvent(false))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                struct IsInitValue(bool);
                impl<'de> serde::Deserialize<'de> for IsInitValue {
                    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                        struct StrVisitor;
                        impl<'de> serde::de::Visitor<'de> for StrVisitor {
                            type Value = IsInitValue;
                            fn expecting(
                                &self,
                                f: &mut std::fmt::Formatter<'_>,
                            ) -> std::fmt::Result {
                                f.write_str("any JSON value")
                            }
                            fn visit_str<E: serde::de::Error>(
                                self,
                                v: &str,
                            ) -> Result<Self::Value, E> {
                                Ok(IsInitValue(v == "init"))
                            }
                            fn visit_bool<E: serde::de::Error>(
                                self,
                                _: bool,
                            ) -> Result<Self::Value, E> {
                                Ok(IsInitValue(false))
                            }
                            fn visit_i64<E: serde::de::Error>(
                                self,
                                _: i64,
                            ) -> Result<Self::Value, E> {
                                Ok(IsInitValue(false))
                            }
                            fn visit_u64<E: serde::de::Error>(
                                self,
                                _: u64,
                            ) -> Result<Self::Value, E> {
                                Ok(IsInitValue(false))
                            }
                            fn visit_f64<E: serde::de::Error>(
                                self,
                                _: f64,
                            ) -> Result<Self::Value, E> {
                                Ok(IsInitValue(false))
                            }
                            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                                Ok(IsInitValue(false))
                            }
                            fn visit_seq<S: serde::de::SeqAccess<'de>>(
                                self,
                                mut s: S,
                            ) -> Result<Self::Value, S::Error> {
                                while s.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                                Ok(IsInitValue(false))
                            }
                            fn visit_map<M: serde::de::MapAccess<'de>>(
                                self,
                                mut m: M,
                            ) -> Result<Self::Value, M::Error> {
                                while m
                                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                                    .is_some()
                                {}
                                Ok(IsInitValue(false))
                            }
                        }
                        d.deserialize_any(StrVisitor)
                    }
                }
                struct KeyIsEvent(bool);
                impl<'de> serde::Deserialize<'de> for KeyIsEvent {
                    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                        struct KeyVisitor;
                        impl serde::de::Visitor<'_> for KeyVisitor {
                            type Value = KeyIsEvent;
                            fn expecting(
                                &self,
                                f: &mut std::fmt::Formatter<'_>,
                            ) -> std::fmt::Result {
                                f.write_str("object key")
                            }
                            fn visit_str<E: serde::de::Error>(
                                self,
                                v: &str,
                            ) -> Result<Self::Value, E> {
                                Ok(KeyIsEvent(v == "event"))
                            }
                        }
                        d.deserialize_str(KeyVisitor)
                    }
                }
                let mut is_init = false;
                while let Some(KeyIsEvent(is_event_key)) = map.next_key()? {
                    if is_event_key {
                        is_init = map.next_value::<IsInitValue>()?.0;
                    } else {
                        let _: serde::de::IgnoredAny = map.next_value()?;
                    }
                }
                Ok(IsInitEvent(is_init))
            }
        }
        deserializer.deserialize_any(InitVisitor)
    }
}
