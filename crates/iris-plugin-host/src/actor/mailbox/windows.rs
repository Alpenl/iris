use super::{DetachedBlob, Mailbox, Message, WindowContext};
use crate::instance::Blob;
use crate::ledger::Resource;
use iris_api::v2::{ErrorCode, Generation, HostCommand, Id, MESSAGE_LIMIT, Role};
use iris_base::net::http_client::HttpCancel;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn same(a: Generation, b: Generation) -> bool {
    a.media == b.media && a.seek == b.seek
}
impl Mailbox {
    pub(crate) fn contexts(&self) -> (Generation, BTreeMap<Id, Generation>) {
        let state = self.lock();
        (
            state.generation,
            state
                .windows
                .iter()
                .map(|(&id, scope)| (id, scope.generation))
                .collect(),
        )
    }
    pub(crate) fn is_current(&self, window: Option<Id>, generation: Generation) -> bool {
        let state = self.lock();
        if self.cancel.is_cancelled() {
            return false;
        }
        match window {
            Some(id) => state
                .windows
                .get(&id)
                .is_some_and(|scope| scope.ready && scope.generation == generation),
            None => same(state.generation, generation),
        }
    }
    pub(crate) fn current_context_generation(
        &self,
        window: Option<Id>,
        generation: Generation,
    ) -> Option<Generation> {
        let state = self.lock();
        if self.cancel.is_cancelled() {
            return None;
        }
        match window {
            Some(id) => state
                .windows
                .get(&id)
                .filter(|scope| scope.ready && scope.generation.context == generation.context)
                .map(|scope| scope.generation),
            None => (state.generation.context == generation.context).then_some(state.generation),
        }
    }
    pub(crate) fn is_update_deliverable(
        &self,
        window: Option<Id>,
        generation: Generation,
        commands: &[HostCommand],
    ) -> bool {
        if self.is_current(window, generation) {
            return true;
        }
        window.is_some()
            && self
                .current_context_generation(window, generation)
                .is_some()
            && commands.iter().any(is_context_deliverable_command)
    }
    pub(crate) fn is_session_current(&self, generation: Generation) -> Option<Generation> {
        let state = self.lock();
        if self.cancel.is_cancelled() || state.generation.media != generation.media {
            None
        } else {
            Some(state.generation)
        }
    }
    /// Atomically opens `window` and queues its initial `WindowOpened` event.
    /// If admission fails (e.g. mailbox event backpressure or byte quota), rolls
    /// back without queueing a phantom `Message::Closed` notification.
    #[cfg(test)]
    pub(crate) fn open_window_with_event(
        &self,
        window: Id,
        generation: Generation,
        bytes: Vec<u8>,
    ) -> Result<(), ErrorCode> {
        let body: iris_api::v2::HostEvent<serde::de::IgnoredAny> =
            iris_core::bounded_json::decode(&bytes, MESSAGE_LIMIT - 512)
                .map_err(crate::json_error)?;
        if matches!(
            body,
            iris_api::v2::HostEvent::Window { .. }
                | iris_api::v2::HostEvent::Init { .. }
                | iris_api::v2::HostEvent::Shutdown
                | iris_api::v2::HostEvent::WindowClosed { .. }
        ) {
            return Err(ErrorCode::InvalidArgument);
        }
        self.open_window_with_trusted_event(window, generation, bytes)
    }

    /// Trusted internal path for callers that already encoded a validated
    /// `HostEvent::WindowOpened` without re-parsing the serialized JSON.
    pub(crate) fn open_window_with_trusted_event(
        &self,
        window: Id,
        generation: Generation,
        bytes: Vec<u8>,
    ) -> Result<(), ErrorCode> {
        if self.role != Role::Control || window.0 == 0 {
            return Err(ErrorCode::Denied);
        }
        if bytes.len() > MESSAGE_LIMIT - 512 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let lease = self.ledger.reserve(
            &self.owner,
            &[(Resource::Handle, 1), (Resource::HostBytes, 4096)],
        )?;
        let memory = self.ledger.reserve(
            &self.owner,
            &[(Resource::HostBytes, (MESSAGE_LIMIT * 32) as u64)],
        )?;
        {
            let mut state = self.lock();
            if self.cancel.is_cancelled() {
                return Err(ErrorCode::Cancelled);
            }
            if state.windows.contains_key(&window) {
                return Err(ErrorCode::BadState);
            }
            if state.windows.len() >= crate::MAX_PLUGIN_WINDOWS {
                return Err(ErrorCode::QuotaExceeded);
            }
            if state.closed.len() >= 8 {
                return Err(ErrorCode::QuotaExceeded);
            }
            if state.events.len() >= 32 {
                return Err(ErrorCode::Backpressure);
            }
            state.windows.insert(
                window,
                WindowContext {
                    generation,
                    cancel: HttpCancel::default(),
                    context_cancel: HttpCancel::default(),
                    ready: false,
                    _lease: lease,
                },
            );
        }
        self.executor.window_changed(window, Some(generation));
        let mut state = self.lock();
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        let Some(scope) = state.windows.get(&window) else {
            drop(state);
            self.executor.window_changed(window, None);
            return Err(ErrorCode::StaleHandle);
        };
        if scope.generation != generation {
            return Err(ErrorCode::StaleHandle);
        }
        if state.events.len() >= 32 {
            let removed = state.windows.remove(&window);
            state.events.retain(|m| m.window() != Some(window));
            state.completions.retain(|m| m.window() != Some(window));
            drop(state);
            if let Some(scope) = removed {
                scope.cancel.cancel();
                scope.context_cancel.cancel();
            }
            self.executor.window_changed(window, None);
            return Err(ErrorCode::Backpressure);
        }
        if let Some(scope) = state.windows.get_mut(&window) {
            scope.ready = true;
        }
        state.events.push_back(Message::Event {
            bytes,
            initialization: false,
            user_initiated: false,
            seek_tolerant: false,
            request_cancel: None,
            generation,
            window: Some(window),
            read: None,
            attachment: None,
            _memory: memory,
        });
        self.changed.notify_one();
        Ok(())
    }
    pub(crate) fn advance_window(
        &self,
        window: Id,
        generation: Generation,
    ) -> Result<(), ErrorCode> {
        let (cancel, context_cancel) = {
            let mut state = self.lock();
            if self.cancel.is_cancelled() {
                return Err(ErrorCode::Cancelled);
            }
            let scope = state
                .windows
                .get_mut(&window)
                .ok_or(ErrorCode::StaleHandle)?;
            if !scope.ready {
                return Err(ErrorCode::Backpressure);
            }
            let old = scope.generation;
            // A new medium starts its own seek/context counters. Within one
            // medium both counters remain monotonic.
            if generation.media < old.media
                || generation == old
                || (generation.media == old.media
                    && (generation.seek < old.seek || generation.context < old.context))
            {
                return Err(ErrorCode::StaleHandle);
            }
            let media_changed = generation.media != old.media;
            let context_changed = generation.context != old.context;
            scope.generation = generation;
            scope.ready = false;
            let cancel = std::mem::take(&mut scope.cancel);
            let context_cancel = if context_changed {
                Some(std::mem::take(&mut scope.context_cancel))
            } else {
                None
            };
            state.events.retain(|m| {
                m.window() != Some(window)
                    || (!media_changed && !context_changed && m.is_seek_tolerant())
            });
            state.completions.retain(|m| {
                m.window() != Some(window) || (!context_changed && m.is_context_scoped())
            });
            state.sweep = true;
            (cancel, context_cancel)
        };
        cancel.cancel();
        if let Some(context_cancel) = context_cancel {
            context_cancel.cancel();
        }
        self.executor.window_changed(window, Some(generation));
        let mut state = self.lock();
        let Some(scope) = state.windows.get_mut(&window) else {
            drop(state);
            self.executor.window_changed(window, None);
            return Err(ErrorCode::StaleHandle);
        };
        if scope.generation != generation {
            return Err(ErrorCode::StaleHandle);
        }
        scope.ready = true;
        self.changed.notify_one();
        Ok(())
    }
    pub(crate) fn close_window(&self, window: Id) -> Result<(), ErrorCode> {
        let (cancel, context_cancel) = {
            let mut state = self.lock();
            let Some(scope) = state.windows.remove(&window) else {
                return Err(ErrorCode::StaleHandle);
            };
            state.events.retain(|m| m.window() != Some(window));
            state.completions.retain(|m| m.window() != Some(window));
            state.sweep = true;
            // The window's existing reservation pays for its final notification.
            // New windows are backpressured while close callbacks accumulate.
            state.closed.push_back(Message::Closed {
                window,
                _lease: scope._lease,
            });
            (scope.cancel, scope.context_cancel)
        };
        cancel.cancel();
        context_cancel.cancel();
        self.executor.window_changed(window, None);
        self.changed.notify_one();
        (self.wake)();
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn send_window(
        &self,
        window: Id,
        generation: Generation,
        bytes: Vec<u8>,
    ) -> Result<(), ErrorCode> {
        self.send_cancellable(window, generation, bytes, None, false)
    }
    #[cfg(test)]
    pub(crate) fn send_window_user(
        &self,
        window: Id,
        generation: Generation,
        bytes: Vec<u8>,
        user_initiated: bool,
    ) -> Result<(), ErrorCode> {
        self.send_cancellable(window, generation, bytes, None, user_initiated)
    }
    #[cfg(test)]
    pub(crate) fn send_cancellable(
        &self,
        window: Id,
        generation: Generation,
        bytes: Vec<u8>,
        request_cancel: Option<HttpCancel>,
        user_initiated: bool,
    ) -> Result<(), ErrorCode> {
        if request_cancel
            .as_ref()
            .is_some_and(HttpCancel::is_cancelled)
        {
            return Err(ErrorCode::Cancelled);
        }
        let body: iris_api::v2::HostEvent<serde::de::IgnoredAny> =
            iris_core::bounded_json::decode(&bytes, MESSAGE_LIMIT - 512)
                .map_err(crate::json_error)?;
        if matches!(
            body,
            iris_api::v2::HostEvent::Window { .. }
                | iris_api::v2::HostEvent::Init { .. }
                | iris_api::v2::HostEvent::Shutdown
                | iris_api::v2::HostEvent::WindowClosed { .. }
        ) {
            return Err(ErrorCode::InvalidArgument);
        }
        let user_initiated = user_initiated
            && matches!(
                body,
                iris_api::v2::HostEvent::Command { .. }
                    | iris_api::v2::HostEvent::Action { .. }
                    | iris_api::v2::HostEvent::ModalSubmit { .. }
                    | iris_api::v2::HostEvent::SourceEntryAction { .. }
            );
        self.send_window_trusted(window, generation, bytes, request_cancel, user_initiated)
    }

    /// Trusted internal path for host callers (`runtime::Control`) that already
    /// filtered and serialized a typed `HostEvent` and computed `user_initiated`.
    #[cfg(test)]
    pub(crate) fn send_window_trusted(
        &self,
        window: Id,
        generation: Generation,
        bytes: Vec<u8>,
        request_cancel: Option<HttpCancel>,
        user_initiated: bool,
    ) -> Result<(), ErrorCode> {
        self.send_window_trusted_with_attachment(
            window,
            generation,
            bytes,
            request_cancel,
            user_initiated,
            false,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_window_trusted_with_attachment(
        &self,
        window: Id,
        generation: Generation,
        bytes: Vec<u8>,
        request_cancel: Option<HttpCancel>,
        user_initiated: bool,
        seek_tolerant: bool,
        attachment: Option<(Id, DetachedBlob)>,
    ) -> Result<(), ErrorCode> {
        if request_cancel
            .as_ref()
            .is_some_and(HttpCancel::is_cancelled)
        {
            return Err(ErrorCode::Cancelled);
        }
        if bytes.len() > MESSAGE_LIMIT - 512 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let memory = self.ledger.reserve(
            &self.owner,
            &[(Resource::HostBytes, (MESSAGE_LIMIT * 32) as u64)],
        )?;
        let mut state = self.lock();
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        let scope = state.windows.get(&window).ok_or(ErrorCode::StaleHandle)?;
        let gen_ok = if seek_tolerant {
            scope.generation.media == generation.media
                && scope.generation.context == generation.context
        } else {
            scope.generation == generation
        };
        if !gen_ok {
            return Err(ErrorCode::StaleHandle);
        }
        if !scope.ready || state.events.len() >= 32 {
            return Err(ErrorCode::Backpressure);
        }
        state.events.push_back(Message::Event {
            bytes,
            initialization: false,
            user_initiated,
            seek_tolerant,
            request_cancel,
            generation,
            window: Some(window),
            read: None,
            attachment,
            _memory: memory,
        });
        self.changed.notify_one();
        Ok(())
    }

    pub(crate) fn pending_work_count(&self) -> usize {
        let state = self.lock();
        state.events.len()
            + state.completions.len()
            + state.closed.len()
            + state.reads.len()
            + self.outstanding.load(Ordering::Acquire)
            + usize::from(self.in_callback.load(Ordering::Acquire))
    }
}

fn is_context_deliverable_command(command: &HostCommand) -> bool {
    matches!(
        command,
        HostCommand::RequestOrigin { .. }
            | HostCommand::ProvideSourcePage { .. }
            | HostCommand::SourceError { .. }
            | HostCommand::SetSidebar { .. }
            | HostCommand::SetStatuses { .. }
            | HostCommand::SetToolbar { .. }
            | HostCommand::SetOverlay { .. }
            | HostCommand::OpenModal { .. }
            | HostCommand::CloseModal { .. }
            | HostCommand::SetTheme { .. }
            | HostCommand::SetPreset { .. }
            | HostCommand::SetWorkbenchRegion { .. }
            | HostCommand::SetSources { .. }
            | HostCommand::PublishSourceSummaries { .. }
            | HostCommand::ExecuteScopedSubtitleTransfer { .. }
            | HostCommand::SubmitTranslatedSubtitle { .. }
            | HostCommand::Log { .. }
    )
}

impl super::super::Actor {
    pub(crate) fn open_window_with_trusted_event(
        &self,
        window: Id,
        generation: Generation,
        bytes: Vec<u8>,
    ) -> Result<(), ErrorCode> {
        self.shared
            .open_window_with_trusted_event(window, generation, bytes)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_window_trusted_with_blob(
        &self,
        window: Id,
        generation: Generation,
        bytes: Vec<u8>,
        request_cancel: Option<HttpCancel>,
        user_initiated: bool,
        seek_tolerant: bool,
        attachment: Option<(Id, Arc<Blob>)>,
    ) -> Result<(), ErrorCode> {
        let detached = match attachment {
            Some((id, blob)) => Some((
                id,
                DetachedBlob::reserve(&self.shared.ledger, &self.shared.owner, blob)?,
            )),
            None => None,
        };
        self.shared.send_window_trusted_with_attachment(
            window,
            generation,
            bytes,
            request_cancel,
            user_initiated,
            seek_tolerant,
            detached,
        )
    }

    pub(crate) fn pending_work_count(&self) -> usize {
        // Read `in_callback` (Acquire) before locking `updates` so a callback
        // finishing after `push_update` cannot hide an unpolled update.
        let mailbox = self.shared.pending_work_count();
        let updates = self
            .updates
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .len();
        mailbox + updates
    }
}

#[cfg(test)]
mod tests {
    use super::{ErrorCode, Generation, HttpCancel, Id, Mailbox, Resource, Role, WindowContext};

    impl Mailbox {
        pub(crate) fn open_window(
            &self,
            window: Id,
            generation: Generation,
        ) -> Result<(), ErrorCode> {
            if self.role != Role::Control || window.0 == 0 {
                return Err(ErrorCode::Denied);
            }
            let lease = self.ledger.reserve(
                &self.owner,
                &[(Resource::Handle, 1), (Resource::HostBytes, 4096)],
            )?;
            {
                let mut state = self.lock();
                if self.cancel.is_cancelled() {
                    return Err(ErrorCode::Cancelled);
                }
                if state.windows.contains_key(&window) {
                    return Err(ErrorCode::BadState);
                }
                if state.windows.len() >= crate::MAX_PLUGIN_WINDOWS {
                    return Err(ErrorCode::QuotaExceeded);
                }
                if state.closed.len() >= 8 {
                    return Err(ErrorCode::QuotaExceeded);
                }
                state.windows.insert(
                    window,
                    WindowContext {
                        generation,
                        cancel: HttpCancel::default(),
                        context_cancel: HttpCancel::default(),
                        ready: false,
                        _lease: lease,
                    },
                );
            }
            self.executor.window_changed(window, Some(generation));
            let mut state = self.lock();
            let Some(scope) = state.windows.get_mut(&window) else {
                drop(state);
                self.executor.window_changed(window, None);
                return Err(ErrorCode::StaleHandle);
            };
            if scope.generation != generation {
                return Err(ErrorCode::StaleHandle);
            }
            scope.ready = true;
            Ok(())
        }
    }
}
