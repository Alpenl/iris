use iris_api::v2::{Capability, ErrorCode, HostCommand, HostEvent, source::SourceDescriptor};
use std::collections::BTreeSet;

fn opt_in_event_name(event: &HostEvent<serde_json::Value>) -> Option<&'static str> {
    match event {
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
        | HostEvent::MediaClosed { .. }
        | HostEvent::MediaEnded { .. }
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
    let required = match &mut event {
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
        HostEvent::MediaOpened { .. }
        | HostEvent::StateChanged { .. }
        | HostEvent::MediaClosed { .. }
        | HostEvent::MediaEnded { .. }
        | HostEvent::Seeked { .. }
        | HostEvent::WorkspaceChanged { .. }
        | HostEvent::QueueChanged { .. }
            if !read =>
        {
            return Ok(None);
        }
        HostEvent::MediaOpened { snapshot, .. } | HostEvent::StateChanged { snapshot, .. } => {
            if !grants.contains(&Capability::ReadChapters) {
                snapshot.chapters.clear();
            }
            None
        }
        HostEvent::MediaClosed { .. }
        | HostEvent::MediaEnded { .. }
        | HostEvent::Seeked { .. }
        | HostEvent::WorkspaceChanged { .. }
        | HostEvent::QueueChanged { .. } => None,
        HostEvent::Command { snapshot, .. } | HostEvent::Action { snapshot, .. } => {
            if !read {
                *snapshot = None;
            } else if !grants.contains(&Capability::ReadChapters)
                && let Some(snap) = snapshot
            {
                snap.chapters.clear();
            }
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
