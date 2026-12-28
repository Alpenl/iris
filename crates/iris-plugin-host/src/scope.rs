//! Shared generation monotonicity, event/task scope matching, atomic busy guards,
//! and bounded per-window executor scope tracking.
use iris_api::v2::{ErrorCode, Generation, HostCommand, HostEvent, Id};
use iris_base::net::http_client::HttpCancel;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Single source of truth for generation monotonicity across hub, runtime,
/// actor mailboxes, and timed overlays.
pub(crate) trait GenerationExt {
    fn next_media(self) -> Result<Generation, ErrorCode>;
    /// Returns `true` iff `next` strictly advances `self`:
    /// - `media` never decreases,
    /// - `context` never decreases (even across `media` bumps),
    /// - `seek` resets on a `media` bump and never decreases within the same `media`,
    /// - at least one component strictly advances (`next != self`).
    fn can_advance_to(self, next: Generation) -> bool;

    /// Returns `true` iff `next == self` or `self.can_advance_to(next)`.
    fn can_stay_or_advance_to(self, next: Generation) -> bool;
}

impl GenerationExt for Generation {
    fn next_media(self) -> Result<Generation, ErrorCode> {
        Ok(Generation {
            media: Id(self
                .media
                .0
                .checked_add(1)
                .ok_or(ErrorCode::QuotaExceeded)?),
            seek: Id(0),
            context: self.context,
        })
    }

    fn can_advance_to(self, next: Generation) -> bool {
        next != self && self.can_stay_or_advance_to(next)
    }

    fn can_stay_or_advance_to(self, next: Generation) -> bool {
        if next.media < self.media || next.context < self.context {
            return false;
        }
        if next.media == self.media && next.seek < self.seek {
            return false;
        }
        true
    }
}

/// Host-only ownership of a guest turn and any tasks it starts. A form
/// receipt can expire without cancelling independent work in the same turn.
#[derive(Clone)]
pub(crate) enum EventRequest {
    Work(HttpCancel),
    /// Deliver an origin decision even after its source was cancelled.
    /// Follow-up tasks still respect the source's cancellation token.
    Receipt(HttpCancel),
    Modal {
        submission: std::sync::Weak<()>,
        // A dependency receipt also belongs to a revocable delivery.
        cancel: Option<HttpCancel>,
    },
}

impl EventRequest {
    pub(crate) fn modal_submission(&self) -> Option<&std::sync::Weak<()>> {
        match self {
            Self::Modal { submission, .. } => Some(submission),
            _ => None,
        }
    }

    pub(crate) fn token(&self) -> Option<&HttpCancel> {
        match self {
            Self::Work(token) | Self::Receipt(token) => Some(token),
            Self::Modal { cancel, .. } => cancel.as_ref(),
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.token().is_some_and(HttpCancel::is_cancelled)
    }

    pub(crate) fn blocks_delivery(&self) -> bool {
        !matches!(self, Self::Receipt(_)) && self.is_cancelled()
    }
}

/// Generation lifetime scope of a [`HostEvent`] or queued mailbox message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventScope {
    /// Requires exact `(media, seek, context)` match; dropped on any advance.
    Exact,
    /// Survives `seek` advances within the same `(media, context)`.
    MediaScoped,
    /// Survives both `media` and `seek` advances within the same `context`.
    ContextScoped,
}

impl EventScope {
    pub(crate) fn matches(self, expected: Generation, current: Generation) -> bool {
        match self {
            Self::Exact => current == expected,
            Self::MediaScoped => {
                current.media == expected.media && current.context == expected.context
            }
            Self::ContextScoped => current.context == expected.context,
        }
    }

    pub(crate) fn survives_advance(self, media_changed: bool, context_changed: bool) -> bool {
        match self {
            Self::Exact => false,
            Self::MediaScoped => !media_changed && !context_changed,
            Self::ContextScoped => !context_changed,
        }
    }
}

/// Replies whose payload describes the whole media rather than a seek
/// window. Recheck media, context and owner at each asynchronous hand-off.
pub(crate) fn media_update(command: &HostCommand) -> bool {
    matches!(
        command,
        HostCommand::SubmitTranslatedSubtitle { .. }
            | HostCommand::SetTimedText { .. }
            | HostCommand::UpdateManifest { .. }
            | HostCommand::UpdateStreamContext { .. }
    )
}

/// Window-scoped presentation slot commands retained across seek/media updates
/// within the same window context.
pub(crate) fn is_slot_command(command: &HostCommand) -> bool {
    matches!(
        command,
        HostCommand::OpenDockPanel { .. }
            | HostCommand::SetDockPanel { .. }
            | HostCommand::CloseDockPanel { .. }
            | HostCommand::WriteTextArea { .. }
            | HostCommand::ResolveTextAreaSubmit { .. }
            | HostCommand::CollectionBatch { .. }
            | HostCommand::CollectionChanged { .. }
            | HostCommand::CollectionError { .. }
            | HostCommand::ContentResult { .. }
            | HostCommand::SetSidebar { .. }
            | HostCommand::SetStatuses { .. }
            | HostCommand::SetToolbar { .. }
            | HostCommand::SetOverlay { .. }
            | HostCommand::OpenModal { .. }
            | HostCommand::CloseModal { .. }
            | HostCommand::SetTheme { .. }
            | HostCommand::SetPreset { .. }
            | HostCommand::SetWorkbenchRegion { .. }
    )
}

/// Check the generation embedded in a notification before caching or forwarding it.
pub(crate) fn event_generation_stale(
    event: &HostEvent<serde_json::Value>,
    current: Generation,
) -> bool {
    match event {
        HostEvent::StateChanged { generation, .. }
        | HostEvent::MediaClosed { generation, .. }
        | HostEvent::MediaEnded { generation, .. }
        | HostEvent::Seeked { generation, .. }
        | HostEvent::Tick { generation, .. }
        | HostEvent::StreamRefreshRequested { generation, .. } => *generation != current,
        // Timed overlays carry an independent inner seek generation so seeking
        // refreshes overlay windows without revoking unrelated ControlStore work.
        HostEvent::OverlayWindowChanged { generation, .. } => {
            generation.media != current.media
                || generation.context != current.context
                || generation.seek < current.seek
        }
        HostEvent::MediaOpened { generation, .. } => {
            generation.seek > current.seek || !event_scope(event).matches(*generation, current)
        }
        HostEvent::WorkbenchRegionRequest { generation, .. }
        | HostEvent::SubtitleTranslateRequest { generation, .. } => {
            generation.media != current.media || generation.context != current.context
        }
        _ => false,
    }
}

/// Single authoritative scope classification for all [`HostEvent`] variants.
pub(crate) fn event_scope<T>(event: &HostEvent<T>) -> EventScope {
    match event {
        HostEvent::DependencyAvailability { .. }
        | HostEvent::ReceiveText { .. }
        | HostEvent::DeliveryResult { .. }
        | HostEvent::CollectionRead { .. }
        | HostEvent::ContentAction { .. }
        | HostEvent::ComponentUse { .. }
        | HostEvent::ComponentCommand { .. }
        | HostEvent::SourceBrowse { .. }
        | HostEvent::SourceEntryAction { .. }
        | HostEvent::Command { .. }
        | HostEvent::DockPanelOpened { .. }
        | HostEvent::DockPanelClosed { .. }
        | HostEvent::TextAreaReady { .. }
        | HostEvent::TextAreaSubmit { .. }
        | HostEvent::TextAreaWriteResult { .. }
        | HostEvent::TextAreaClosed { .. }
        | HostEvent::DockPanelAction { .. }
        | HostEvent::Action { .. }
        | HostEvent::ModalSubmit { .. }
        | HostEvent::ModalCancel { .. }
        | HostEvent::SourceManage { .. }
        | HostEvent::PresetActivated
        | HostEvent::PresetDeactivated
        | HostEvent::OriginGranted { .. }
        | HostEvent::RequestCancelled { .. }
        | HostEvent::WorkspaceChanged { .. }
        | HostEvent::QueueChanged { .. } => EventScope::ContextScoped,

        HostEvent::SubtitleTranslateRequest { .. }
        | HostEvent::SubtitleTransferCompleted { .. }
        | HostEvent::WorkbenchRegionRequest { .. }
        | HostEvent::SelectionGranted { .. }
        | HostEvent::AnnotationResult { .. }
        | HostEvent::MediaOpened { .. }
        | HostEvent::VideoPreloaded { .. }
        | HostEvent::StreamStatus { .. } => EventScope::MediaScoped,

        HostEvent::Window { .. }
        | HostEvent::WindowOpened { .. }
        | HostEvent::WindowClosed { .. }
        | HostEvent::Init { .. }
        | HostEvent::StateChanged { .. }
        | HostEvent::Tick { .. }
        | HostEvent::SourceResolve { .. }
        | HostEvent::ResolveUrl { .. }
        | HostEvent::Completed { .. }
        | HostEvent::StreamInit { .. }
        | HostEvent::StreamRead { .. }
        | HostEvent::StreamReadCancelled { .. }
        | HostEvent::StreamContextChanged { .. }
        | HostEvent::StreamRefreshRequested { .. }
        | HostEvent::OverlayWindowChanged { .. }
        | HostEvent::MediaClosed { .. }
        | HostEvent::MediaEnded { .. }
        | HostEvent::Seeked { .. }
        | HostEvent::Shutdown
        | HostEvent::Unknown => EventScope::Exact,
    }
}

/// Exclusive single-operation busy flag with RAII release.
#[derive(Clone, Default)]
pub(crate) struct AtomicBusy(Arc<AtomicBool>);

pub(crate) struct BusyGuard(Arc<AtomicBool>);

impl AtomicBusy {
    pub(crate) fn try_acquire(&self) -> Result<BusyGuard, ErrorCode> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| ErrorCode::BadState)?;
        Ok(BusyGuard(self.0.clone()))
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Shared single-scope lifecycle state for per-window / per-store executors
/// (`FileExecutor`, `NetworkExecutor`).
pub(crate) struct SingleScopeTracker {
    stopped: bool,
    instance: Option<Id>,
    generation: Option<Generation>,
    cancel: HttpCancel,
}

impl SingleScopeTracker {
    pub(crate) fn new() -> Self {
        Self {
            stopped: false,
            instance: None,
            generation: None,
            cancel: HttpCancel::default(),
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped
    }

    pub(crate) fn generation(&self) -> Option<Generation> {
        self.generation
    }

    pub(crate) fn cancel_token(&self) -> &HttpCancel {
        &self.cancel
    }

    pub(crate) fn bind_with(
        &mut self,
        instance_id: Id,
        generation: Generation,
        task_cancel: &HttpCancel,
        link_stop_cancel: bool,
        generation_matches: impl FnOnce(Generation, Generation) -> bool,
    ) -> Result<(), ErrorCode> {
        if self.stopped || task_cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if self.instance.is_some_and(|id| id != instance_id) {
            return Err(ErrorCode::Denied);
        }
        if self
            .generation
            .is_some_and(|g| !generation_matches(g, generation))
        {
            return Err(ErrorCode::StaleHandle);
        }
        self.instance = Some(instance_id);
        self.generation.get_or_insert(generation);
        if link_stop_cancel {
            self.cancel
                .link(task_cancel)
                .map_err(|_| ErrorCode::Cancelled)?;
        }
        Ok(())
    }

    pub(crate) fn set_generation(&mut self, generation: Generation) -> Option<Generation> {
        self.generation.replace(generation)
    }

    /// Marks stopped and returns the stop cancel token to cancel outside locks.
    pub(crate) fn stop(&mut self) -> Option<HttpCancel> {
        if self.stopped {
            return None;
        }
        self.stopped = true;
        Some(self.cancel.clone())
    }
}

pub(crate) struct TrackedWindow<T> {
    pub generation: Generation,
    pub cancel: HttpCancel,
    pub data: T,
}

pub(crate) enum WindowChangeOutcome<T> {
    Noop,
    Advanced {
        context_changed: bool,
        old_cancel: Option<HttpCancel>,
    },
    Closed(TrackedWindow<T>),
}

/// Shared multi-window scope tracker for installation-wide executors
/// (`AuthExecutor`, `StorageExecutor`, `ControlServices`).
pub(crate) struct WindowScopeTracker<T> {
    stopped: bool,
    instance: Option<Id>,
    global_generation: Option<Generation>,
    global_cancel: HttpCancel,
    windows: BTreeMap<Id, TrackedWindow<T>>,
}

impl<T> WindowScopeTracker<T> {
    pub(crate) fn new() -> Self {
        Self {
            stopped: false,
            instance: None,
            global_generation: None,
            global_cancel: HttpCancel::default(),
            windows: BTreeMap::new(),
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped
    }

    pub(crate) fn global_generation(&self) -> Option<Generation> {
        self.global_generation
    }

    pub(crate) fn get(&self, window: Id) -> Option<&TrackedWindow<T>> {
        self.windows.get(&window)
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &TrackedWindow<T>> {
        self.windows.values()
    }

    pub(crate) fn open_window(
        &mut self,
        window: Id,
        generation: Generation,
        data: T,
    ) -> Result<(), ErrorCode> {
        if window.0 == 0 {
            return Err(ErrorCode::InvalidArgument);
        }
        if self.stopped {
            return Err(ErrorCode::Cancelled);
        }
        if self.windows.contains_key(&window) {
            return Err(ErrorCode::BadState);
        }
        if self.windows.len() >= crate::MAX_PLUGIN_WINDOWS {
            return Err(ErrorCode::QuotaExceeded);
        }
        self.windows.insert(
            window,
            TrackedWindow {
                generation,
                cancel: HttpCancel::default(),
                data,
            },
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn bind_instance_and_scope(
        &mut self,
        instance_id: Id,
        window: Option<Id>,
        generation: Generation,
        task_cancel: &HttpCancel,
        scope: EventScope,
        link_cancel: bool,
        auto_insert: impl FnOnce() -> Option<T>,
    ) -> Result<(), ErrorCode> {
        if self.stopped || task_cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if self.instance.is_some_and(|id| id != instance_id) {
            return Err(ErrorCode::Denied);
        }
        self.instance = Some(instance_id);
        match window {
            None => {
                if self
                    .global_generation
                    .is_some_and(|g| !scope.matches(g, generation))
                {
                    return Err(ErrorCode::StaleHandle);
                }
                self.global_generation = Some(generation);
                if link_cancel {
                    self.global_cancel
                        .link(task_cancel)
                        .map_err(|_| ErrorCode::Cancelled)?;
                }
            }
            Some(win) => match self.windows.get_mut(&win) {
                Some(entry) => {
                    if !scope.matches(entry.generation, generation) {
                        return Err(ErrorCode::StaleHandle);
                    }
                    entry.generation = generation;
                    if link_cancel {
                        entry
                            .cancel
                            .link(task_cancel)
                            .map_err(|_| ErrorCode::Cancelled)?;
                    }
                }
                None => {
                    let Some(data) = auto_insert() else {
                        return Err(ErrorCode::StaleHandle);
                    };
                    if win.0 == 0 {
                        return Err(ErrorCode::InvalidArgument);
                    }
                    if self.windows.len() >= crate::MAX_PLUGIN_WINDOWS {
                        return Err(ErrorCode::QuotaExceeded);
                    }
                    let cancel = HttpCancel::default();
                    if link_cancel {
                        cancel.link(task_cancel).map_err(|_| ErrorCode::Cancelled)?;
                    }
                    self.windows.insert(
                        win,
                        TrackedWindow {
                            generation,
                            cancel,
                            data,
                        },
                    );
                }
            },
        }
        Ok(())
    }

    pub(crate) fn check_window_scope(
        &self,
        window: Option<Id>,
        generation: Option<Generation>,
        scope: EventScope,
    ) -> Result<Option<&T>, ErrorCode> {
        if self.stopped {
            return Err(ErrorCode::Cancelled);
        }
        match window {
            None => Ok(None),
            Some(id) => {
                let entry = self.windows.get(&id).ok_or(ErrorCode::StaleHandle)?;
                if let Some(expected) = generation
                    && !scope.matches(entry.generation, expected)
                {
                    return Err(ErrorCode::StaleHandle);
                }
                Ok(Some(&entry.data))
            }
        }
    }

    /// Updates global generation and rotates `global_cancel` on context change.
    /// Returns `(context_changed, old_cancel)` for cancelling outside the lock.
    pub(crate) fn advance_global(&mut self, generation: Generation) -> (bool, Option<HttpCancel>) {
        if self.stopped {
            return (false, None);
        }
        let context_changed = self
            .global_generation
            .is_some_and(|old| old.context != generation.context);
        self.global_generation = Some(generation);
        let old_cancel = if context_changed {
            Some(std::mem::take(&mut self.global_cancel))
        } else {
            None
        };
        (context_changed, old_cancel)
    }

    /// Advances or closes a window scope while enforcing `!stopped` and `MAX_PLUGIN_WINDOWS`.
    /// Callers must cancel any returned `HttpCancel` OUTSIDE the lock.
    pub(crate) fn advance_or_close_window(
        &mut self,
        window: Id,
        generation: Option<Generation>,
        create_if_missing: impl FnOnce() -> Option<T>,
    ) -> WindowChangeOutcome<T> {
        if self.stopped {
            return WindowChangeOutcome::Noop;
        }
        match generation {
            Some(next) => {
                if let Some(entry) = self.windows.get_mut(&window) {
                    let context_changed = entry.generation.context != next.context;
                    entry.generation = next;
                    let old_cancel = if context_changed {
                        Some(std::mem::take(&mut entry.cancel))
                    } else {
                        None
                    };
                    WindowChangeOutcome::Advanced {
                        context_changed,
                        old_cancel,
                    }
                } else if window.0 != 0
                    && self.windows.len() < crate::MAX_PLUGIN_WINDOWS
                    && let Some(data) = create_if_missing()
                {
                    self.windows.insert(
                        window,
                        TrackedWindow {
                            generation: next,
                            cancel: HttpCancel::default(),
                            data,
                        },
                    );
                    WindowChangeOutcome::Advanced {
                        context_changed: false,
                        old_cancel: None,
                    }
                } else {
                    WindowChangeOutcome::Noop
                }
            }
            None => match self.windows.remove(&window) {
                Some(entry) => WindowChangeOutcome::Closed(entry),
                None => WindowChangeOutcome::Noop,
            },
        }
    }

    /// Marks stopped and returns `(global_cancel, windows)` to tear down outside locks.
    pub(crate) fn stop(&mut self) -> Option<(HttpCancel, BTreeMap<Id, TrackedWindow<T>>)> {
        if self.stopped {
            return None;
        }
        self.stopped = true;
        Some((
            std::mem::take(&mut self.global_cancel),
            std::mem::take(&mut self.windows),
        ))
    }
}

#[cfg(test)]
pub(crate) const fn test_generation(media: u64, seek: u64, context: u64) -> Generation {
    Generation {
        media: Id(media),
        seek: Id(seek),
        context: Id(context),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_can_advance_to_enforces_monotonic_media_and_context_with_seek_reset_on_media() {
        let base = test_generation(2, 5, 3);
        assert!(!base.can_advance_to(base));
        assert!(base.can_stay_or_advance_to(base));
        // Seek advance within same media/context.
        assert!(base.can_advance_to(Generation {
            seek: Id(6),
            ..base
        }));
        // Context advance within same media/seek.
        assert!(base.can_advance_to(Generation {
            context: Id(4),
            ..base
        }));
        // Media advance resets seek to 0 while keeping context monotonic.
        assert!(base.can_advance_to(test_generation(3, 0, 3)));
        // Context decrease is rejected even on media advance!
        assert!(!base.can_advance_to(test_generation(3, 0, 2)));
        // Seek decrease within same media is rejected.
        assert!(!base.can_advance_to(Generation {
            seek: Id(4),
            ..base
        }));
        // Media decrease is rejected.
        assert!(!base.can_advance_to(test_generation(1, 10, 10)));
    }

    #[test]
    fn event_scope_classifies_context_media_and_exact_events_consistently() {
        assert_eq!(
            event_scope(&HostEvent::<()>::OriginGranted {
                request_id: Id(1),
                origin: "https://example.com".into(),
                grant: Some(Id(2)),
                insecure_auth: false,
            }),
            EventScope::ContextScoped
        );
        assert_eq!(
            event_scope(&HostEvent::<()>::RequestCancelled { request_id: Id(1) }),
            EventScope::ContextScoped
        );
        assert_eq!(
            event_scope(&HostEvent::<()>::SourceBrowse {
                request_id: Id(1),
                source_id: "s".into(),
                folder_id: None,
                page: None,
                query: None,
                filters: Default::default(),
            }),
            EventScope::ContextScoped
        );
        assert_eq!(
            event_scope(&HostEvent::<()>::SelectionGranted {
                selection: Id(1),
                media: Id(1),
                count: 1,
            }),
            EventScope::MediaScoped
        );
        assert_eq!(
            event_scope(&HostEvent::<()>::Tick {
                generation: Generation::default(),
                position: 0.0,
                duration: 0.0,
                paused: false,
            }),
            EventScope::Exact
        );
    }
}
