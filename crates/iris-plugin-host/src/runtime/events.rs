use iris_api::v2::{
    Capability, ErrorCode, HostCommand, HostEvent,
    source::{PlaybackSnapshot, SourceDescriptor},
};
use std::collections::BTreeSet;

/// Projects a [`PlaybackSnapshot`] strictly according to granted capabilities:
/// - `ReadState` + `ReadChapters`: full snapshot.
/// - `ReadState` only: full snapshot with `chapters` cleared.
/// - `ReadChapters` only: strictly chapter-only `{ duration, chapters }` (zero URI/title/path leakage).
/// - Neither: `None`.
pub(super) fn project_snapshot(
    mut snapshot: PlaybackSnapshot,
    grants: &BTreeSet<Capability>,
) -> Option<PlaybackSnapshot> {
    let read_state = grants.contains(&Capability::ReadState);
    let read_chapters = grants.contains(&Capability::ReadChapters);
    if read_state {
        if !read_chapters {
            snapshot.chapters.clear();
        }
        Some(snapshot)
    } else if read_chapters {
        Some(PlaybackSnapshot {
            duration: snapshot.duration,
            chapters: snapshot.chapters,
            ..PlaybackSnapshot::default()
        })
    } else {
        None
    }
}

fn opt_in_event_name(event: &HostEvent<serde_json::Value>) -> Option<&'static str> {
    match event {
        HostEvent::DockPanelOpened { .. }
        | HostEvent::DockPanelAction { .. }
        | HostEvent::DockPanelClosed { .. } => Some("dock_panel"),
        HostEvent::TextAreaReady { .. }
        | HostEvent::TextAreaClosed { .. }
        | HostEvent::TextAreaSubmit { .. }
        | HostEvent::TextAreaWriteResult { .. } => Some("text_area"),
        HostEvent::MediaClosed { .. } => Some("media_closed"),
        HostEvent::MediaEnded { .. } => Some("media_ended"),
        HostEvent::Seeked { .. } => Some("seeked"),
        HostEvent::WorkspaceChanged { .. } => Some("workspace_changed"),
        HostEvent::QueueChanged { .. } => Some("queue_changed"),
        _ => None,
    }
}

/// Fast pre-filter matching `filter` for broadcast events so `WindowSession::broadcast`
/// avoids cloning, encoding, and waking the coordinator for unsubscribed/ungranted plugins.
pub(crate) fn accepts_broadcast(
    event: &HostEvent<serde_json::Value>,
    grants: &BTreeSet<Capability>,
    subscribe_events: &[String],
) -> bool {
    if let Some(name) = opt_in_event_name(event)
        && !subscribe_events.iter().any(|s| s == name)
    {
        return false;
    }
    match event {
        HostEvent::MediaOpened { .. }
        | HostEvent::StateChanged { .. }
        | HostEvent::MediaClosed { .. } => {
            grants.contains(&Capability::ReadState) || grants.contains(&Capability::ReadChapters)
        }
        HostEvent::MediaEnded { .. }
        | HostEvent::Seeked { .. }
        | HostEvent::WorkspaceChanged { .. }
        | HostEvent::QueueChanged { .. } => grants.contains(&Capability::ReadState),
        HostEvent::Tick { .. } => {
            grants.contains(&Capability::ReadState)
                || grants.contains(&Capability::UiOverlay)
                || grants.contains(&Capability::MediaEnhance)
        }
        _ => true,
    }
}

pub(super) fn filter(
    mut event: HostEvent<serde_json::Value>,
    grants: &BTreeSet<Capability>,
    sources: &[SourceDescriptor],
    subscribe_events: &[String],
) -> Result<Option<HostEvent<serde_json::Value>>, ErrorCode> {
    if let Some(name) = opt_in_event_name(&event)
        && !subscribe_events.iter().any(|s| s == name)
    {
        return Ok(None);
    }
    let read = grants.contains(&Capability::ReadState);
    let read_chapters = grants.contains(&Capability::ReadChapters);
    let required = match &mut event {
        HostEvent::DependencyAvailability { .. }
        | HostEvent::ReceiveText { .. }
        | HostEvent::DeliveryResult { .. } => None,
        HostEvent::CollectionRead { .. } | HostEvent::ContentAction { .. } => {
            if !subscribe_events.iter().any(|e| e == "content") {
                return Err(ErrorCode::Denied);
            }
            match &event {
                HostEvent::ContentAction { action }
                    if matches!(
                        action.target,
                        iris_api::content::ContentTarget::Modal { .. }
                            | iris_api::content::ContentTarget::Editor {
                                modal_id: Some(_),
                                ..
                            }
                    ) =>
                {
                    Some(Capability::UiModal)
                }
                // The window already checked which of the two shows the list.
                HostEvent::CollectionRead { .. }
                | HostEvent::ContentAction {
                    action:
                        iris_api::content::ContentAction {
                            target: iris_api::content::ContentTarget::Row { .. },
                            ..
                        },
                } if grants.contains(&Capability::UiDockPanel) => None,
                _ => Some(Capability::UiSidebar),
            }
        }
        HostEvent::ComponentUse { .. } | HostEvent::ComponentCommand { .. } => {
            if !subscribe_events.iter().any(|e| e == "component_use") {
                return Err(ErrorCode::Denied);
            }
            None
        }
        HostEvent::Init { .. }
        | HostEvent::Window { .. }
        | HostEvent::WindowOpened { .. }
        | HostEvent::WindowClosed { .. }
        | HostEvent::Completed { .. }
        | HostEvent::Shutdown
        | HostEvent::StreamInit { .. }
        | HostEvent::StreamRead { .. }
        | HostEvent::StreamReadCancelled { .. }
        | HostEvent::StreamContextChanged { .. }
        | HostEvent::Unknown => return Err(ErrorCode::Denied),
        HostEvent::MediaOpened { snapshot, .. } | HostEvent::StateChanged { snapshot, .. } => {
            if !read && !read_chapters {
                return Ok(None);
            }
            if !read {
                let chapters = std::mem::take(&mut snapshot.chapters);
                let duration = snapshot.duration;
                *snapshot = PlaybackSnapshot {
                    duration,
                    chapters,
                    ..PlaybackSnapshot::default()
                };
            } else if !read_chapters {
                snapshot.chapters.clear();
            }
            None
        }
        HostEvent::MediaClosed { .. } => {
            if !read && !read_chapters {
                return Ok(None);
            }
            None
        }
        HostEvent::MediaEnded { .. }
        | HostEvent::Seeked { .. }
        | HostEvent::WorkspaceChanged { .. }
        | HostEvent::QueueChanged { .. } => {
            if !read {
                return Ok(None);
            }
            None
        }
        HostEvent::DockPanelOpened { .. } | HostEvent::DockPanelClosed { .. } => {
            Some(Capability::UiDockPanel)
        }
        HostEvent::DockPanelAction { snapshot, .. } => {
            *snapshot = snapshot.take().and_then(|s| project_snapshot(s, grants));
            Some(Capability::UiDockPanel)
        }
        HostEvent::TextAreaSubmit {
            cause: iris_api::TextSubmitCause::Change,
            ..
        } => Some(Capability::UiTextChanges),
        HostEvent::TextAreaReady { .. }
        | HostEvent::TextAreaClosed { .. }
        | HostEvent::TextAreaSubmit { .. }
        | HostEvent::TextAreaWriteResult { .. } => None,
        HostEvent::Command { snapshot, .. } | HostEvent::Action { snapshot, .. } => {
            *snapshot = snapshot
                .take()
                .and_then(|snap| project_snapshot(snap, grants));
            None
        }
        HostEvent::PresetActivated | HostEvent::PresetDeactivated => None,
        HostEvent::Tick { .. } => {
            if !read
                && !grants.contains(&Capability::UiOverlay)
                && !grants.contains(&Capability::MediaEnhance)
            {
                return Ok(None);
            }
            None
        }
        HostEvent::ModalSubmit { id, action, .. } => {
            crate::validation::identifier(id)?;
            if let Some(action_id) = action {
                crate::validation::identifier(action_id)?;
            }
            Some(Capability::UiModal)
        }
        HostEvent::ModalCancel { id } => {
            crate::validation::identifier(id)?;
            Some(Capability::UiModal)
        }
        HostEvent::SourceBrowse { source_id, .. }
        | HostEvent::SourceResolve { source_id, .. }
        | HostEvent::SourceEntryAction { source_id, .. } => {
            if !sources.iter().any(|source| source.id == *source_id) {
                return Err(ErrorCode::StaleHandle);
            }
            Some(Capability::MediaSource)
        }
        HostEvent::SourceManage { .. } => Some(Capability::MediaSource),
        HostEvent::ResolveUrl { .. } => Some(Capability::UrlResolver),
        HostEvent::OverlayWindowChanged { .. } => Some(Capability::UiOverlay),
        HostEvent::SelectionGranted { .. } | HostEvent::AnnotationResult { .. } => {
            Some(Capability::Annotations)
        }
        HostEvent::OriginGranted { .. } => {
            if !grants.contains(&Capability::NetHttp)
                && !grants.contains(&Capability::NetWs)
                && !grants.contains(&Capability::NetTcp)
            {
                return Err(ErrorCode::Denied);
            }
            None
        }
        HostEvent::WorkbenchRegionRequest {
            region_id,
            width,
            height,
            duration,
            ..
        } => {
            crate::validation::identifier(region_id)?;
            if !width.is_finite()
                || !height.is_finite()
                || *width <= 0.0
                || *height <= 0.0
                || !duration.is_finite()
                || *duration < 0.0
            {
                return Err(ErrorCode::InvalidArgument);
            }
            None
        }
        HostEvent::SubtitleTranslateRequest { .. }
        | HostEvent::SubtitleTransferCompleted { .. } => Some(Capability::SubtitleTranslate),
        HostEvent::StreamRefreshRequested { .. }
        | HostEvent::StreamStatus { .. }
        | HostEvent::RequestCancelled { .. } => {
            if !grants.contains(&Capability::MediaSource)
                && !grants.contains(&Capability::UrlResolver)
            {
                return Err(ErrorCode::Denied);
            }
            None
        }
    };
    if required.is_some_and(|cap| !grants.contains(&cap)) {
        return Err(ErrorCode::Denied);
    }
    Ok(Some(event))
}
pub(super) fn global_command(command: &HostCommand) -> bool {
    crate::actor::is_global_command(command)
}
