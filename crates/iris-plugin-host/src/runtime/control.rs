use super::{Control, LogDecision, events};
use crate::{
    actor::{Actor, EventRequest, Executor, Status, Update, WindowSendOpts},
    diagnostics::DiagnosticSource,
    enhancement::AttachmentRegistry,
    instance::Blob,
    json_error,
    scope::{GenerationExt, event_scope},
};
use iris_api::v2::{ErrorCode, Generation, HostCommand, HostEvent, Id, LogLevel};
use iris_base::net::http_client::HttpCancel;
use iris_core::logging::{self, EventLevel};
use std::sync::Arc;
impl Control {
    pub(crate) fn advance_window(
        &mut self,
        window: Id,
        generation: Generation,
    ) -> Result<(), ErrorCode> {
        self.live()?;
        let state = self
            .windows
            .get_mut(&window)
            .ok_or(ErrorCode::StaleHandle)?;
        let old = state.generation;
        if generation == old {
            return Ok(());
        }
        if !old.can_advance_to(generation) {
            return Err(ErrorCode::StaleHandle);
        }
        if let Some(actor) = &self.actor {
            actor.advance_window(window, generation)?;
        } else {
            self.services.window_changed(window, Some(generation));
        }
        // Advance commands can coalesce. A candidate only survives admission
        // into its intended media and context, never a jump past that media.
        let mut candidate = state.next_media.take();
        if generation.media != old.media {
            let next = if old
                .next_media()
                .is_ok_and(|next| crate::scope::EventScope::MediaScoped.matches(next, generation))
            {
                candidate.take()
            } else {
                None
            };
            std::mem::replace(&mut state.media, next.unwrap_or_default()).cancel();
            state.attachments = Arc::new(AttachmentRegistry::default());
        }
        if let Some(stale) = candidate {
            stale.cancel();
        }
        state.generation = generation;
        Ok(())
    }
    pub(crate) fn close_window(&mut self, window: Id) -> Result<(), ErrorCode> {
        self.windows.remove(&window).ok_or(ErrorCode::StaleHandle)?;
        if let Some(actor) = &self.actor {
            actor.close_window(window)?;
        } else {
            self.services.window_changed(window, None);
        }
        Ok(())
    }
    pub(crate) fn send(
        &self,
        window: Id,
        event: HostEvent<serde_json::Value>,
    ) -> Result<(), ErrorCode> {
        self.send_with_blob(window, event, None, false, None, None)
    }
    pub(crate) fn send_with_blob(
        &self,
        window: Id,
        event: HostEvent<serde_json::Value>,
        cancel: Option<HttpCancel>,
        user_initiated: bool,
        queue_revision: Option<u64>,
        attachment: Option<(Id, Arc<Blob>)>,
    ) -> Result<(), ErrorCode> {
        let opts = WindowSendOpts {
            component: None,
            preset_activation: matches!(event, HostEvent::PresetActivated),
            request_cancel: cancel.map(|token| EventRequest::new(&event, token)),
            user_initiated,
            queue_revision,
            scope: event_scope(&event),
        };
        self.enqueue_event(window, event, opts, attachment)
    }
    pub(crate) fn send_component(
        &self,
        window: Id,
        event: HostEvent<serde_json::Value>,
        turn: crate::actor::component::Turn,
        queue_revision: u64,
    ) -> Result<(), ErrorCode> {
        let opts = WindowSendOpts {
            component: Some(turn),
            preset_activation: false,
            request_cancel: None,
            user_initiated: false,
            queue_revision: Some(queue_revision),
            scope: event_scope(&event),
        };
        self.enqueue_event(window, event, opts, None)
    }
    fn enqueue_event(
        &self,
        window: Id,
        event: HostEvent<serde_json::Value>,
        mut opts: WindowSendOpts,
        attachment: Option<(Id, Arc<Blob>)>,
    ) -> Result<(), ErrorCode> {
        if matches!(
            event,
            HostEvent::ComponentUse { .. } | HostEvent::ComponentCommand { .. }
        ) != opts.component.is_some()
        {
            return Err(ErrorCode::Denied);
        }
        self.live()?;
        let state = self.windows.get(&window).ok_or(ErrorCode::StaleHandle)?;
        // Only direct runtime notifications lack a UI submission revision.
        opts.queue_revision.get_or_insert_with(|| {
            state
                .queue_revision
                .load(std::sync::atomic::Ordering::Relaxed)
        });
        let stale = event_generation_stale(&event, state.generation);
        if stale {
            return Err(ErrorCode::StaleHandle);
        }
        let Some(event) = events::filter(
            event,
            &self.installed.grants,
            &self.sources,
            &self.manifest.subscribe_events,
        )?
        else {
            return Ok(());
        };
        let actor = self.actor.as_ref().ok_or(ErrorCode::Unsupported)?;
        opts.user_initiated = opts.user_initiated
            && matches!(
                event,
                HostEvent::Command { .. }
                    | HostEvent::DockPanelAction { .. }
                    | HostEvent::Action { .. }
                    | HostEvent::ModalSubmit { .. }
                    | HostEvent::SourceEntryAction { .. }
            );
        let bytes = iris_core::bounded_json::encode(&event, iris_api::v2::MESSAGE_LIMIT - 512)
            .map_err(json_error)?;
        actor.send_window_trusted_with_blob(window, state.generation, bytes, opts, attachment)
    }
    pub(crate) fn status(&self) -> Status {
        if let Some(error) = self.quarantined {
            return Status::Failed(error);
        }
        if self.stopped {
            return if self.is_quiescent() {
                Status::Stopped
            } else {
                Status::Stopping
            };
        }
        self.actor
            .as_ref()
            .map_or(Status::Ready, |actor| match actor.status() {
                Status::Ready if !actor.initialized() => Status::Initializing,
                status => status,
            })
    }
    pub(crate) fn poll(&mut self) -> Option<Update> {
        if self.stopped {
            return None;
        }
        if let Some(Status::Failed(
            error @ (ErrorCode::Denied | ErrorCode::InvalidArgument | ErrorCode::BadState),
        )) = self.actor.as_ref().map(Actor::status)
        {
            self.quarantine(error);
            return None;
        }
        let update = self.actor.as_ref()?.poll()?;
        if update.window.is_none() {
            let disallowed: Vec<&'static str> = update
                .commands
                .iter()
                .filter(|command| !events::global_command(command))
                .map(crate::actor::command_name)
                .collect();
            if !disallowed.is_empty() {
                let names = disallowed.join(", ");
                logging::event_kv(
                    EventLevel::Warn,
                    "plugin",
                    "quarantine",
                    &[
                        ("plugin", self.installed.plugin_id.as_str()),
                        ("error", "Denied"),
                        ("reason", "window_command_outside_window_context"),
                        ("commands", names.as_str()),
                    ],
                );
                self.quarantine_with_detail(
                    ErrorCode::Denied,
                    &format!(
                        "Plugin control instance quarantined (Denied): commands disallowed outside window context: {names}"
                    ),
                );
                return None;
            }
        }
        for command in &update.commands {
            match command {
                HostCommand::SetSources { sources } => {
                    self.sources = sources.clone();
                    self.dynamic_sources = true;
                }
                HostCommand::Log { level, message } => {
                    let redacted = logging::redact_text(message);
                    match self
                        .log_limiter
                        .decide(*level, &redacted, std::time::Instant::now())
                    {
                        LogDecision::Emit { suppressed } => {
                            let lvl = match level {
                                LogLevel::Debug => EventLevel::Debug,
                                LogLevel::Info => EventLevel::Info,
                                LogLevel::Warn => EventLevel::Warn,
                                LogLevel::Error => EventLevel::Error,
                            };
                            if suppressed > 0 {
                                let suppressed_str = suppressed.to_string();
                                logging::event_kv(
                                    lvl,
                                    "plugin",
                                    "log",
                                    &[
                                        ("plugin", self.installed.plugin_id.as_str()),
                                        ("message", redacted.as_str()),
                                        ("suppressed_since_last", suppressed_str.as_str()),
                                    ],
                                );
                            } else {
                                logging::event_kv(
                                    lvl,
                                    "plugin",
                                    "log",
                                    &[
                                        ("plugin", self.installed.plugin_id.as_str()),
                                        ("message", redacted.as_str()),
                                    ],
                                );
                            }
                            self.setup.resources.diagnostics.record_log(
                                &self.installed.plugin_id,
                                *level,
                                message,
                            );
                        }
                        LogDecision::SuppressedRepeat => {
                            self.setup.resources.diagnostics.record_log(
                                &self.installed.plugin_id,
                                *level,
                                message,
                            );
                        }
                        LogDecision::RateLimited => {
                            self.setup
                                .resources
                                .diagnostics
                                .record_dropped_log(&self.installed.plugin_id);
                        }
                    }
                }
                _ => {}
            }
        }
        Some(update)
    }
    fn quarantine(&mut self, error: ErrorCode) {
        self.setup.resources.diagnostics.record_fallback_error(
            &self.installed.plugin_id,
            DiagnosticSource::HostError,
            error,
            &format!("Plugin control instance quarantined ({error:?})"),
        );
        self.quarantined = Some(error);
        self.stop();
    }

    fn quarantine_with_detail(&mut self, error: ErrorCode, detail: &str) {
        self.setup.resources.diagnostics.record_error(
            &self.installed.plugin_id,
            DiagnosticSource::HostError,
            error,
            detail,
        );
        self.quarantined = Some(error);
        self.stop();
    }
    pub(crate) fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.standby_gate.mark_stopped();
        if self.telemetry_counted {
            self.telemetry_counted = false;
            self.setup
                .resources
                .telemetry
                .dec_active_control_instances();
        }
        self.network.revoke();
        self.windows.clear();
        if let Some(actor) = &self.actor {
            actor.stop();
        }
        self.services.stop();
        self.sources.clear();
        (self.setup.wake)();
    }
    pub(crate) fn is_quiescent(&self) -> bool {
        self.actor.as_ref().is_none_or(Actor::is_quiescent) && self.services.is_quiescent()
    }
}

fn event_generation_stale(event: &HostEvent<serde_json::Value>, current: Generation) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use iris_api::v2::{WireU64, enhance::OverlayWindow};

    #[test]
    fn opened_describes_the_media_even_if_the_backend_just_restored_position() {
        let current = Generation {
            media: Id(9),
            seek: Id(3),
            context: Id(4),
        };
        let opened = |generation| HostEvent::MediaOpened {
            generation,
            snapshot: Default::default(),
        };
        assert!(!event_generation_stale(
            &opened(Generation {
                seek: Id(2),
                ..current
            }),
            current
        ));
        for other in [
            Generation {
                seek: Id(4),
                ..current
            },
            Generation {
                media: Id(8),
                ..current
            },
            Generation {
                context: Id(3),
                ..current
            },
        ] {
            assert!(event_generation_stale(&opened(other), current));
        }
    }

    #[test]
    fn overlay_window_accepts_inner_seek_advance_without_stale_handle() {
        let current = Generation {
            media: Id(2),
            seek: Id(0),
            context: Id(1),
        };
        let win = OverlayWindow {
            revision: Id(2),
            start_ms: WireU64(0),
            end_ms: WireU64(120_000),
        };
        let sought = HostEvent::OverlayWindowChanged {
            media: Id(2),
            generation: Generation {
                seek: Id(3),
                ..current
            },
            window: win.clone(),
        };
        assert!(!event_generation_stale(&sought, current));

        let wrong_media = HostEvent::OverlayWindowChanged {
            media: Id(1),
            generation: Generation {
                media: Id(1),
                seek: Id(3),
                context: Id(1),
            },
            window: win.clone(),
        };
        assert!(event_generation_stale(&wrong_media, current));

        let stale_tick = HostEvent::Tick {
            generation: Generation {
                seek: Id(1),
                ..current
            },
            position: 0.0,
            duration: 10.0,
            paused: false,
        };
        assert!(event_generation_stale(&stale_tick, current));
    }
}
