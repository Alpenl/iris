//! Semantic validation before any returned command changes host state.
pub(crate) mod collection;
#[cfg(test)]
mod playback_tests;
pub(crate) mod text;
mod ui;
use iris_api::v2::{ErrorCode, HostCommand, source::SourcePage};
use std::collections::BTreeSet;
pub(crate) use ui::{
    overlay, overlay_with_limit, theme, validate_safe_svg, widgets, widgets_in_sections,
};

// A catalog name may also be the stream and playlist title. Apply one UTF-8
// byte budget from listing through playback, including direct stream preparation.
const MEDIA_TITLE_BYTES: usize = 1024;

pub(crate) fn media_title(value: &str) -> Result<(), ErrorCode> {
    single_line(value, MEDIA_TITLE_BYTES)
}

pub(crate) fn text(value: &str, limit: usize) -> Result<(), ErrorCode> {
    if value.len() > limit {
        return Err(ErrorCode::QuotaExceeded);
    }
    if value.is_ascii() {
        if value
            .bytes()
            .any(|b| (b < 0x20 && b != b'\n' && b != b'\t') || b == 0x7f)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        return Ok(());
    }
    if value
        .chars()
        .any(|c| (c.is_control() && c != '\n' && c != '\t') || iris_api::is_bidi_control(c))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}
pub(crate) fn single_line(value: &str, limit: usize) -> Result<(), ErrorCode> {
    if value.len() > limit {
        return Err(ErrorCode::QuotaExceeded);
    }
    if value.is_ascii() {
        if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(ErrorCode::InvalidArgument);
        }
        return Ok(());
    }
    if value
        .chars()
        .any(|c| c.is_control() || iris_api::is_bidi_control(c))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}
pub(crate) fn manifest(manifest: &iris_api::v2::Manifest) -> Result<(), ErrorCode> {
    single_line(&manifest.name, 256)?;
    single_line(&manifest.version, 64)?;
    text(&manifest.author, 256)?;
    text(&manifest.description, 2048)?;
    for cmd in &manifest.commands {
        single_line(&cmd.title, 256)?;
        if let Some(sub) = &cmd.subtitle {
            single_line(sub, 512)?;
        }
        if let Some(hint) = &cmd.shortcut_hint {
            single_line(hint, 64)?;
        }
    }
    if let Some(provider) = &manifest.source_provider {
        single_line(&provider.label, 256)?;
        if let Some(short_name) = &provider.short_name {
            single_line(short_name, 64)?;
            if short_name.trim().is_empty() {
                return Err(ErrorCode::InvalidArgument);
            }
        }
        identifier(&provider.add_command_id)?;
        if provider.label.trim().is_empty()
            || !manifest
                .commands
                .iter()
                .any(|c| c.id == provider.add_command_id)
        {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    if let Some(value) = &manifest.theme {
        theme(value)?;
    }
    if let Some(value) = &manifest.preset {
        preset(value)?;
    }
    super::url_resolver::validate_declaration(&mut manifest.network.clone())?;
    if let Some(spec) = &manifest.subtitle_transfer {
        super::url_resolver::canonicalize_subtitle_transfer_spec(spec)?;
    }
    for pattern in &manifest.url_patterns {
        if !super::url_resolver::valid_pattern(pattern) {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    Ok(())
}
pub(crate) fn identifier(value: &str) -> Result<(), ErrorCode> {
    if !iris_api::is_valid_id(value) || value.len() > 256 {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}
fn finite(value: f64, min: f64, max: f64) -> Result<(), ErrorCode> {
    if !value.is_finite() || !(min..=max).contains(&value) {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}
fn nonblank(value: &str, limit: usize) -> Result<(), ErrorCode> {
    single_line(value, limit)?;
    if value.trim().is_empty() {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

fn details(value: Option<&iris_api::v2::source::MediaDetails>) -> Result<(), ErrorCode> {
    let Some(d) = value else { return Ok(()) };
    for field in [&d.creator, &d.collection, &d.unavailable_reason]
        .into_iter()
        .flatten()
    {
        nonblank(field, 512)?;
    }
    if let Some(resource) = &d.cover {
        remote(resource)?;
    }
    if let Some(revision) = &d.cover_revision {
        if d.cover.is_none() {
            return Err(ErrorCode::InvalidArgument);
        }
        nonblank(revision, 256)?;
    }
    Ok(())
}

fn start_policy(start: Option<iris_api::v2::source::PlaybackStart>) -> Result<(), ErrorCode> {
    if let Some(iris_api::v2::source::PlaybackStart::At { seconds }) = start {
        finite(seconds, 0., 7. * 86400.)?;
    }
    Ok(())
}

pub(crate) fn requires_playback_api(command: &HostCommand) -> bool {
    use HostCommand::*;
    let extended = |row: &iris_api::v2::source::PlaylistEntry| {
        row.details.is_some() || !row.variants.is_empty()
    };
    match command {
        SetTimedText { .. } => true,
        OpenSourceEntry { start, .. } => start.is_some(),
        ProvideSourcePage { page, .. } => {
            page.revision.is_some()
                || page
                    .entries
                    .iter()
                    .any(|e| e.playback_id.is_some() || e.details.is_some())
        }
        ResolveStream { media, .. } => {
            media.default_start.is_some()
                || media.playlist_index.is_some()
                || media.details.is_some()
                || media.playlist.iter().any(extended)
        }
        QueueAdd { items, .. } => items.iter().any(extended),
        _ => false,
    }
}

pub(crate) fn page(page: &SourcePage) -> Result<(), ErrorCode> {
    identifier(&page.source_id)?;
    if let Some(revision) = &page.revision {
        nonblank(revision, 256)?;
    }
    text(&page.title, 1024)?;
    for value in page
        .folder_id
        .iter()
        .chain(page.parent_id.iter())
        .chain(page.next_page.iter())
    {
        text(value, 4096)?;
    }
    if page.next_page.as_ref().is_some_and(String::is_empty) {
        return Err(ErrorCode::InvalidArgument);
    }
    if let Some(hint) = &page.auth_hint {
        text(hint, 1024)?;
    }
    if page.entries.len() > 2000 || page.filters.len() > 16 || page.breadcrumbs.len() > 16 {
        return Err(ErrorCode::QuotaExceeded);
    }
    for crumb in &page.breadcrumbs {
        single_line(&crumb.label, 256)?;
        if let Some(fid) = &crumb.folder_id {
            text(fid, 4096)?;
        }
    }
    // Duplicate entry IDs within a page are deduplicated gracefully by `RequestTable::accept_page`
    // rather than quarantining the plugin.
    if !page.siblings.is_empty() {
        let mut ids = std::collections::BTreeSet::new();
        if page.siblings.len() > 64
            || page
                .siblings
                .iter()
                .any(|e| e.kind != iris_api::SourceEntryKind::Folder || !ids.insert(&e.id))
            || page.folder_id.as_ref().is_none_or(|id| !ids.contains(id))
        {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    for entry in page.entries.iter().chain(&page.siblings) {
        text(&entry.id, 4096)?;
        details(entry.details.as_ref())?;
        if let Some(id) = &entry.playback_id {
            nonblank(id, 4096)?;
            if id.contains("://")
                || id.contains(['/', '\\'])
                || matches!(id.as_str(), "." | "..")
                || entry.kind == iris_api::SourceEntryKind::Folder
            {
                return Err(ErrorCode::InvalidArgument);
            }
        }
        text(&entry.name, MEDIA_TITLE_BYTES)?;
        if entry.id.is_empty() || entry.name.trim().is_empty() {
            return Err(ErrorCode::InvalidArgument);
        }
        if let Some(value) = entry.duration {
            finite(value, 0., 7. * 86400.)?;
        }
        if let Some(value) = &entry.subtitle {
            text(value, 1024)?;
        }
        if let Some(badge) = &entry.badge {
            single_line(badge, 32)?;
        }
        if let Some(desc) = &entry.description {
            text(desc, 512)?;
        }
        if let Some(ratio) = entry.watched_ratio {
            finite(f64::from(ratio), 0., 1.)?;
        }
        if entry.actions.len() > 8 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let mut action_ids = BTreeSet::new();
        for action in &entry.actions {
            identifier(&action.id)?;
            single_line(&action.label, 128)?;
            if !action_ids.insert(&action.id) {
                return Err(ErrorCode::InvalidArgument);
            }
            if let Some(icon) = &action.icon {
                identifier(icon)?;
            }
        }
        variants(&entry.variants)?;
        if let Some(resource) = &entry.thumbnail {
            remote(resource)?;
        }
    }
    let mut ids = BTreeSet::new();
    for filter in &page.filters {
        identifier(&filter.id)?;
        text(&filter.label, 256)?;
        if !ids.insert(&filter.id) || filter.options.len() > 64 {
            return Err(ErrorCode::InvalidArgument);
        }
        let mut values = BTreeSet::new();
        for option in &filter.options {
            text(&option.value, 1024)?;
            text(&option.label, 256)?;
            if !values.insert(&option.value) {
                return Err(ErrorCode::InvalidArgument);
            }
        }
        if filter
            .selected
            .as_ref()
            .is_some_and(|s| !values.contains(s))
        {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    Ok(())
}
fn variants(values: &[iris_api::StreamVariant]) -> Result<(), ErrorCode> {
    if values.len() > 32 {
        return Err(ErrorCode::QuotaExceeded);
    }
    let mut ids = BTreeSet::new();
    for value in values {
        text(&value.id, 256)?;
        text(&value.label, 256)?;
        if value.id.is_empty() || !ids.insert(&value.id) {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    Ok(())
}
pub(crate) fn remote(resource: &iris_api::v2::stream::RemoteResource) -> Result<(), ErrorCode> {
    super::url_resolver::normalize_url(&resource.url, super::url_resolver::TransportKind::Http)?;
    super::url_resolver::validate_headers(&resource.headers)
}
pub(crate) fn visit_documents(
    nodes: &[iris_api::Widget],
    visit: &mut impl FnMut(&str, &iris_api::TextAreaContent, Option<iris_api::MarkdownOptions>),
) {
    use iris_api::Widget;
    for w in nodes {
        match w {
            Widget::Document {
                id,
                content,
                markdown,
                ..
            } => visit(id, content, *markdown),
            Widget::Row { children, .. }
            | Widget::Column { children, .. }
            | Widget::Card { children, .. } => visit_documents(children, visit),
            _ => {}
        }
    }
}

pub(crate) fn valid_panel_contract(
    c: &HostCommand,
    m: &iris_api::v2::Manifest,
    grants: &BTreeSet<iris_api::v2::Capability>,
    window: bool,
) -> bool {
    use iris_api::{TextAreaContent as Content, TextDelivery, v2::Capability};
    let text = m.subscribe_events.iter().any(|e| e == "text_area");
    let mut valid = true;
    let mut check = |_: &str, content: &Content, markdown: Option<iris_api::MarkdownOptions>| {
        if let Some(md) = markdown {
            valid &= (!md.time_links
                || (grants.contains(&Capability::ReadState)
                    && grants.contains(&Capability::ControlPlayback)))
                && (!md.video_frame || grants.contains(&Capability::InsertVideoFrame))
                && (!md.subtitle_cue || grants.contains(&Capability::ReadSubtitleCue))
                && (!md.transcription || grants.contains(&Capability::TranscribeAudio));
        }
        valid &= window && m.supports_documents();
        if let Some((_, media)) = content.document() {
            valid &= text
                && (media.is_none() || grants.contains(&Capability::ReadState))
                && (!matches!(
                    content,
                    Content::Editor {
                        delivery: TextDelivery::Changes,
                        ..
                    }
                ) || grants.contains(&Capability::UiTextChanges));
        }
    };
    match c {
        HostCommand::OpenDockPanel { panel_id } => {
            return m.dock_panels.iter().any(|p| &p.id == panel_id);
        }
        HostCommand::SetDockPanel { widgets, .. } => visit_documents(widgets, &mut check),
        HostCommand::OpenModal { modal } => visit_documents(&modal.widgets, &mut check),
        HostCommand::SetSidebar { panel: Some(panel) } => {
            for s in &panel.sections {
                visit_documents(&s.widgets, &mut check)
            }
        }
        HostCommand::WriteTextArea { .. } | HostCommand::ResolveTextAreaSubmit { .. } => {
            return text && window;
        }
        _ => {}
    }
    valid
}

/// Normalize the untrusted response before an actor can project or coalesce it.
/// A returned document error rejects the entire refresh. The actor still
/// checks command permissions and shape before deciding whether to continue.
/// Authorization and other hard failures always propagate as Err.
pub(crate) fn prepare_content(
    commands: &mut [HostCommand],
    enabled: bool,
    uploads: bool,
) -> Result<Option<ErrorCode>, ErrorCode> {
    use iris_api::{Widget, content::CollectionChange};
    fn prepare_widgets(
        expansion: &mut text::Expansion,
        widgets: &mut [Widget],
        enabled: bool,
        uploads: bool,
        depth: usize,
    ) -> Result<(), ErrorCode> {
        if depth > 4 {
            return Err(ErrorCode::InvalidArgument);
        }
        for widget in widgets {
            match widget {
                Widget::RichText { .. } | Widget::Collection { .. } | Widget::TextArea { .. }
                    if !enabled =>
                {
                    return Err(ErrorCode::Denied);
                }
                Widget::TextArea {
                    attachments: Some(_),
                    ..
                } if !uploads => return Err(ErrorCode::Denied),
                Widget::RichText { content, .. } => expansion.admit(content)?,
                Widget::Card { children, .. }
                | Widget::Column { children, .. }
                | Widget::Row { children, .. } => {
                    prepare_widgets(expansion, children, enabled, uploads, depth + 1)?
                }
                _ => (),
            }
        }
        Ok(())
    }
    let mut expansion = text::Expansion::new();
    for command in commands {
        match command {
            HostCommand::SetSidebar { panel: Some(panel) } => {
                for section in &mut panel.sections {
                    prepare_widgets(&mut expansion, &mut section.widgets, enabled, uploads, 0)?;
                }
            }
            HostCommand::SetDockPanel { widgets, .. } => {
                prepare_widgets(&mut expansion, widgets, enabled, uploads, 0)?
            }
            HostCommand::OpenModal { modal } => {
                prepare_widgets(&mut expansion, &mut modal.widgets, enabled, uploads, 0)?
            }
            HostCommand::CollectionBatch { .. }
            | HostCommand::CollectionChanged { .. }
            | HostCommand::CollectionError { .. }
            | HostCommand::ContentResult { .. }
                if !enabled =>
            {
                return Err(ErrorCode::Denied);
            }
            HostCommand::CollectionBatch { batch } => {
                for change in &mut batch.changes {
                    let rows = match change {
                        CollectionChange::Reset { rows }
                        | CollectionChange::Insert { rows, .. } => rows.as_mut_slice(),
                        CollectionChange::Replace { row } => std::slice::from_mut(row),
                        CollectionChange::Remove { .. } => continue,
                    };
                    for row in rows {
                        prepare_widgets(&mut expansion, &mut row.widgets, enabled, uploads, 0)?;
                    }
                }
            }
            _ => (),
        }
    }
    Ok(expansion.rejected)
}
pub(crate) fn command(command: &HostCommand) -> Result<(), ErrorCode> {
    use HostCommand::*;
    match command {
        CollectionBatch { batch } => collection::validate_batch(batch),
        CollectionChanged { mount_id } if mount_id.0 > 0 => Ok(()),
        CollectionError {
            mount_id,
            request_id,
            ..
        } if mount_id.0 > 0 && request_id.0 > 0 => Ok(()),
        ContentResult {
            invocation_id,
            message,
            ..
        } if invocation_id.0 > 0 => message
            .as_deref()
            .map_or(Ok(()), |value| single_line(value, 512)),
        CollectionChanged { .. } | CollectionError { .. } | ContentResult { .. } => {
            Err(ErrorCode::InvalidArgument)
        }
        ComponentResult { .. } | ComponentState { .. } => Err(ErrorCode::Denied),
        ApplyAutoRule { rule_id, value } => {
            if !iris_api::is_valid_id(rule_id) {
                return Err(ErrorCode::InvalidArgument);
            }
            self::command(&value.command())
        }
        RequestOrigin { request_id, origin } => {
            if request_id.0 == 0 || request_id.0 > i64::MAX as u64 {
                return Err(ErrorCode::InvalidArgument);
            }
            super::url_resolver::parse_consent_origin_url(origin).map(|_| ())
        }
        SeekRelative { .. }
        | SeekAbsolute { .. }
        | SeekPercent { .. }
        | SelectChapter { .. }
        | SetSpeed { .. }
        | SetVolume { .. }
        | SetAbLoop { .. }
        | SelectSubtitleTrack { .. }
        | SelectSecondarySubtitleTrack { .. }
        | SelectAudioTrack { .. }
        | SetSubtitleDelay { .. }
        | SetAudioDelay { .. }
        | SetSubtitlePosition { .. }
        | RotateMedia { .. }
        | SetVideoEq { .. }
        | QueueRemove { .. }
        | QueuePlayIndex { .. }
        | QueueAdd { .. }
        | SwitchVariant { .. } => validate_playback_command(command),
        OpenSourceEntry { .. }
        | OpenSourceFolder { .. }
        | SetSources { .. }
        | RefreshSource { .. }
        | ProvideSourcePage { .. }
        | SourceError { .. }
        | ResolveStream { .. }
        | PublishSourceSummaries { .. } => validate_source_command(command),
        ShowToast { .. }
        | ShowOsd { .. }
        | CheckDependency { .. }
        | DeliverText { .. }
        | ResolveDelivery { .. }
        | CopyToClipboard { .. }
        | SetOverlay { .. }
        | OpenDockPanel { .. }
        | SetDockPanel { .. }
        | CloseDockPanel { .. }
        | WriteTextArea { .. }
        | ResolveTextAreaSubmit { .. }
        | SetSidebar { .. }
        | SetStatuses { .. }
        | SetToolbar { .. }
        | OpenModal { .. }
        | CloseModal { .. }
        | SetTheme { .. }
        | SetPreset { .. }
        | ActivatePreset { .. }
        | SetWorkbenchRegion { .. }
        | Log { .. } => validate_ui_command(command),
        AttachSubtitle { .. }
        | AttachAudioTrack { .. }
        | SetTimelineMeta { .. }
        | SetTimedText { .. }
        | SetTimedOverlay { .. }
        | AppendTimedCues { .. }
        | ClearTimedOverlay { .. }
        | EditAnnotation { .. }
        | ReadAnnotation { .. }
        | ExecuteScopedSubtitleTransfer { .. }
        | SubmitTranslatedSubtitle { .. } => validate_enhancement_command(command),
        // These commands carry simple flags or opaque capabilities; consuming
        // services check instance/session ownership and current generation.
        TogglePlayback
        | SetPaused { .. }
        | StopPlayback
        | FrameStep
        | FrameBackStep
        | NextChapter
        | PrevChapter
        | SubSeekPrev
        | SubSeekNext
        | ToggleMute
        | OpenNext
        | OpenPrevious
        | ToggleFavorite
        | ClearAbLoop
        | ToggleSubtitles
        | ToggleSecondarySubtitles
        | SetAudioEqPreset { .. }
        | SetAudioChannels { .. }
        | SetLoop { .. }
        | CycleAspect
        | SetAspect { .. }
        | ToggleHFlip
        | ToggleVFlip
        | ResetVideoEq
        | SetDeinterlace { .. }
        | TakeScreenshot
        | ToggleFullscreen
        | SetAlwaysOnTop { .. }
        | QueueClear
        | SetQueueOrder { .. }
        | FocusSidebar { .. }
        | UpdateStreamContext { .. }
        | UpdateManifest { .. }
        | SetMonitorLut { .. } => Ok(()),
    }
}

fn validate_playback_command(command: &HostCommand) -> Result<(), ErrorCode> {
    use HostCommand::*;
    match command {
        SeekRelative { seconds } => finite(*seconds, -86400., 86400.),
        SeekAbsolute { seconds } => finite(*seconds, 0., 7. * 86400.),
        SeekPercent { percent } => finite(*percent, 0., 100.),
        SelectChapter { index } => (*index <= 10_000)
            .then_some(())
            .ok_or(ErrorCode::InvalidArgument),
        SetSpeed { speed } => finite(
            *speed,
            iris_core::settings::MIN_SPEED,
            iris_core::settings::MAX_SPEED,
        ),
        SetVolume { volume } => finite(*volume, 0., iris_core::settings::BOOST_MAX_VOLUME),
        SetAbLoop { start, end } => {
            finite(*start, 0., 7. * 86400.)?;
            finite(*end, 0., 7. * 86400.)?;
            (start < end)
                .then_some(())
                .ok_or(ErrorCode::InvalidArgument)
        }
        SelectSubtitleTrack { id }
        | SelectSecondarySubtitleTrack { id }
        | SelectAudioTrack { id } => {
            if let Some(id) = id
                && !(1..=1024).contains(id)
            {
                return Err(ErrorCode::InvalidArgument);
            }
            Ok(())
        }
        SetSubtitleDelay { seconds } | SetAudioDelay { seconds } => finite(*seconds, -60., 60.),
        SetSubtitlePosition { pos } => (iris_core::settings::MIN_SUB_POS
            ..=iris_core::settings::MAX_SUB_POS)
            .contains(pos)
            .then_some(())
            .ok_or(ErrorCode::InvalidArgument),
        RotateMedia { delta_deg } => matches!(*delta_deg, 0 | 90 | -90 | 180 | -180 | 270 | -270)
            .then_some(())
            .ok_or(ErrorCode::InvalidArgument),
        SetVideoEq {
            brightness,
            contrast,
            saturation,
            gamma,
        } => [*brightness, *contrast, *saturation, *gamma]
            .into_iter()
            .all(|v| (-100..=100).contains(&v))
            .then_some(())
            .ok_or(ErrorCode::InvalidArgument),
        QueueRemove { index } | QueuePlayIndex { index } => (*index < 100_000)
            .then_some(())
            .ok_or(ErrorCode::InvalidArgument),
        QueueAdd { items, .. } => {
            if items.len() > 200 {
                return Err(ErrorCode::QuotaExceeded);
            }
            for item in items {
                validate_playlist_entry(item)?;
            }
            Ok(())
        }
        SwitchVariant { variant_id } => {
            text(variant_id, 256)?;
            if variant_id.is_empty() {
                return Err(ErrorCode::InvalidArgument);
            }
            Ok(())
        }
        _ => unreachable!("validate_playback_command called with non-playback command"),
    }
}

fn validate_source_command(command: &HostCommand) -> Result<(), ErrorCode> {
    use HostCommand::*;
    match command {
        OpenSourceEntry {
            start,
            source_id,
            entry_id,
            variant,
            title,
        } => {
            start_policy(*start)?;
            identifier(source_id)?;
            text(entry_id, 4096)?;
            if entry_id.is_empty() {
                return Err(ErrorCode::InvalidArgument);
            }
            if let Some(variant) = variant {
                text(variant, 256)?;
                if variant.is_empty() {
                    return Err(ErrorCode::InvalidArgument);
                }
            }
            if let Some(title) = title {
                media_title(title)?;
            }
            Ok(())
        }
        OpenSourceFolder {
            source_id,
            folder_id,
        } => {
            identifier(source_id)?;
            if let Some(folder_id) = folder_id {
                text(folder_id, 4096)?;
            }
            Ok(())
        }
        SetSources { sources } => iris_api::v2::source::SourceDescriptor::validate_all(sources)
            .map_err(|_| ErrorCode::InvalidArgument),
        RefreshSource { source_id } => identifier(source_id),
        ProvideSourcePage { page: value, .. } => page(value),
        SourceError {
            message,
            focus_field,
            ..
        } => {
            text(message, 1024)?;
            if let Some(field) = focus_field {
                identifier(field)?;
            }
            Ok(())
        }
        ResolveStream { media, .. } => validate_resolved_media(media),
        PublishSourceSummaries {
            source_id,
            folder_id,
            entries,
        } => {
            identifier(source_id)?;
            if let Some(folder_id) = folder_id {
                text(folder_id, 4096)?;
            }
            iris_api::v2::SourceEntrySummary::validate_all(entries)
                .map_err(|_| ErrorCode::InvalidArgument)
        }
        _ => unreachable!("validate_source_command called with non-source command"),
    }
}

/// A source may resolve a parent into a distinct child. Fill omitted coordinates
/// only from a stable source ticket, never from a private URL or a playlist row.
pub(crate) fn playlist_selection(
    media: &iris_api::v2::source::ResolvedMedia,
    target: Option<&crate::RequestTarget>,
) -> Result<(), ErrorCode> {
    let Some(index) = media.playlist_index else {
        return Ok(());
    };
    let item = media
        .playlist
        .get(index as usize)
        .ok_or(ErrorCode::InvalidArgument)?;
    let (source, entry) = match target {
        Some(crate::RequestTarget::Resolve { source, entry, .. }) => (Some(source), Some(entry)),
        _ => (None, None),
    };
    let source = media.stream.source_id.as_ref().or(source);
    let entry = media.stream.entry_id.as_ref().or(entry);
    if target.is_some() && (source.is_none() || entry.is_none())
        || source.is_some_and(|id| *id != item.source_id)
        || entry.is_some_and(|id| *id != item.entry_id)
        || item
            .details
            .as_ref()
            .is_some_and(|d| d.unavailable_reason.is_some())
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

fn validate_resolved_media(media: &iris_api::v2::source::ResolvedMedia) -> Result<(), ErrorCode> {
    let stream = &media.stream;
    start_policy(media.default_start)?;
    details(media.details.as_ref())?;
    playlist_selection(media, None)?;
    for value in stream.source_id.iter() {
        identifier(value)?;
    }
    for value in stream.entry_id.iter() {
        text(value, 4096)?;
    }
    if let Some(value) = &stream.title {
        media_title(value)?;
    }
    variants(&stream.variants)?;
    if stream
        .active_variant
        .as_ref()
        .is_some_and(|id| !stream.variants.iter().any(|v| &v.id == id))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    if stream.audio_tracks.len() > 16 || stream.subtitles.len() > 32 || media.playlist.len() > 1000
    {
        return Err(ErrorCode::QuotaExceeded);
    }
    for attachments in [&stream.audio_tracks, &stream.subtitles] {
        let mut ids = BTreeSet::new();
        for attachment in attachments {
            identifier(&attachment.id)?;
            single_line(&attachment.label, 256)?;
            if !ids.insert(&attachment.id) {
                return Err(ErrorCode::InvalidArgument);
            }
            if let Some(lang) = &attachment.lang
                && (lang.len() > 48
                    || !lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
            {
                return Err(ErrorCode::InvalidArgument);
            }
            remote(&attachment.resource)?;
        }
    }
    for entry in &media.playlist {
        validate_playlist_entry(entry)?;
    }
    if let Some(start) = media.start_position_secs {
        finite(start, 0., 7. * 86400.)?;
    }
    validate_timeline_meta(&media.chapters, &media.heat, &media.skip)
}

fn validate_clipboard_text(value: &str) -> Result<(), ErrorCode> {
    if value.len() > 65_536 {
        return Err(ErrorCode::QuotaExceeded);
    }
    if value.is_ascii() {
        if value
            .bytes()
            .any(|b| (b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t')) || b == 0x7f)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        return Ok(());
    }
    if value.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\r' | '\t')) || iris_api::is_bidi_control(c)
    }) {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

fn validate_modal_command(modal: &iris_api::PluginModal) -> Result<(), ErrorCode> {
    identifier(&modal.id)?;
    single_line(&modal.title, 256)?;
    if let Some(subtitle) = &modal.subtitle {
        text(subtitle, 512)?;
    }
    if let Some(submit) = &modal.submit_label {
        single_line(submit, 128)?;
    }
    if let Some(cancel) = &modal.cancel_label {
        single_line(cancel, 128)?;
    }
    if modal.secondary_actions.len() > 8 {
        return Err(ErrorCode::QuotaExceeded);
    }
    let mut action_ids = BTreeSet::new();
    for action in &modal.secondary_actions {
        identifier(&action.id)?;
        single_line(&action.label, 128)?;
        if action.label.trim().is_empty() || !action_ids.insert(&action.id) {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    if let Some(status) = &modal.status {
        text(&status.text, 512)?;
        ui::validate_opt_color(status.color.as_ref())?;
    }
    if let Some(width) = modal.width {
        finite(f64::from(width), 320., 920.)?;
    }
    if let Some(max_height) = modal.max_height {
        finite(f64::from(max_height), 240., 820.)?;
    }
    if let Some(timer) = &modal.timer {
        view_timer(timer)?;
    }
    widgets(&modal.widgets)
}

fn validate_ui_command(command: &HostCommand) -> Result<(), ErrorCode> {
    use HostCommand::*;
    match command {
        ShowToast { message } | ShowOsd { message } => text(message, 512),
        CheckDependency {
            request_id,
            dependency,
        } => {
            if request_id.0 == 0 {
                return Err(ErrorCode::InvalidArgument);
            }
            identifier(dependency)
        }
        DeliverText {
            request_id,
            dependency,
            text: value,
        } => {
            identifier(dependency)?;
            if request_id.0 == 0 || value.trim().is_empty() || value.len() > 16 * 1024 {
                return Err(ErrorCode::InvalidArgument);
            }
            validate_clipboard_text(value)
        }
        ResolveDelivery { delivery_id, .. } => {
            if delivery_id.0 > 0 {
                Ok(())
            } else {
                Err(ErrorCode::InvalidArgument)
            }
        }
        CopyToClipboard { text: value } => validate_clipboard_text(value),
        CopyImageToClipboard { image } if image.0 > 0 => Ok(()),
        CopyImageToClipboard { .. } => Err(ErrorCode::InvalidArgument),
        SetOverlay { nodes } => overlay(nodes, true),
        OpenDockPanel { panel_id } => identifier(panel_id),
        SetDockPanel {
            mount_id,
            revision,
            widgets,
        } if mount_id.0 > 0 && revision.0 > 0 => ui::panel(widgets),
        CloseDockPanel { mount_id } if mount_id.0 > 0 => Ok(()),
        WriteTextArea {
            session_id,
            request_id,
            edit,
            ..
        } if session_id.0 > 0 && request_id.0 > 0 && edit.blob().0 > 0 => Ok(()),
        ResolveTextAreaSubmit {
            session_id,
            delivery_id,
            revision,
            ..
        } if session_id.0 > 0 && delivery_id.0 > 0 && revision.0 > 0 => Ok(()),
        SetDockPanel { .. }
        | CloseDockPanel { .. }
        | WriteTextArea { .. }
        | ResolveTextAreaSubmit { .. } => Err(ErrorCode::InvalidArgument),
        SetSidebar { panel } => {
            if let Some(panel) = panel {
                text(&panel.title, 256)?;
                if let Some(timer) = &panel.timer {
                    view_timer(timer)?;
                }
                if panel.sections.len() > 64 {
                    return Err(ErrorCode::QuotaExceeded);
                }
                for section in &panel.sections {
                    text(&section.heading, 256)?;
                }
                // IDs, nesting depth, and expanded widget/button/option counts apply
                // across the entire panel, not independently per section.
                widgets_in_sections(&panel.sections)?;
            }
            Ok(())
        }
        SetStatuses { badges } => {
            if badges.len() > 8 {
                return Err(ErrorCode::QuotaExceeded);
            }
            let mut ids = BTreeSet::new();
            for badge in badges {
                validate_status_badge(badge)?;
                if !ids.insert(&badge.id) {
                    return Err(ErrorCode::InvalidArgument);
                }
            }
            Ok(())
        }
        SetToolbar { buttons } => {
            if buttons.len() > 32 {
                return Err(ErrorCode::QuotaExceeded);
            }
            let mut ids = BTreeSet::new();
            for button in buttons {
                identifier(&button.id)?;
                identifier(&button.action_id)?;
                single_line(&button.label, 256)?;
                if !ids.insert(&button.id) {
                    return Err(ErrorCode::InvalidArgument);
                }
                if let Some(tip) = &button.tooltip {
                    text(tip, 512)?;
                }
                if let Some(icon) = &button.icon {
                    identifier(icon)?;
                }
            }
            Ok(())
        }
        OpenModal { modal } => validate_modal_command(modal),
        CloseModal { id } => {
            if let Some(id) = id {
                identifier(id)?;
            }
            Ok(())
        }
        SetTheme { theme: value } => {
            if let Some(value) = value {
                theme(value)?;
            }
            Ok(())
        }
        SetPreset { preset: value } => {
            if let Some(value) = value {
                preset(value)?;
            }
            Ok(())
        }
        ActivatePreset { .. } => Ok(()),
        SetWorkbenchRegion {
            region_id, nodes, ..
        } => {
            identifier(region_id)?;
            iris_api::validate_decor_nodes(nodes).map_err(|_| ErrorCode::InvalidArgument)
        }
        Log { message, .. } => single_line(message, 512),
        _ => unreachable!("validate_ui_command called with non-UI command"),
    }
}

fn validate_enhancement_command(command: &HostCommand) -> Result<(), ErrorCode> {
    use HostCommand::*;
    match command {
        AttachSubtitle {
            id,
            label,
            lang,
            resource,
            ..
        } => validate_attachment_meta(id, label, lang.as_deref(), resource, true),
        AttachAudioTrack {
            id,
            label,
            lang,
            resource,
            ..
        } => validate_attachment_meta(id, label, lang.as_deref(), resource, false),
        SetTimelineMeta {
            chapters,
            heat,
            skip,
            ..
        } => validate_timeline_meta(chapters, heat, skip),
        SetTimedText {
            track,
            revision,
            media,
            generation,
            ..
        } => {
            if revision.0 == 0 || *media != generation.media {
                return Err(ErrorCode::InvalidArgument);
            }
            identifier(track)
        }
        SetTimedOverlay { track, .. }
        | AppendTimedCues { track, .. }
        | ClearTimedOverlay { track, .. } => identifier(track),
        EditAnnotation { edit, .. } => annotation(edit),
        ReadAnnotation {
            index,
            marker_offset,
            ..
        } => (*index < 1000 && *marker_offset <= 1000)
            .then_some(())
            .ok_or(ErrorCode::InvalidArgument),
        ExecuteScopedSubtitleTransfer {
            request_id,
            transfer_id,
            endpoint,
            content_type,
            headers,
            ..
        } => {
            if request_id.0 == 0 || transfer_id.0 == 0 || endpoint.is_empty() {
                return Err(ErrorCode::InvalidArgument);
            }
            single_line(endpoint, 2048)?;
            if let Some(ct) = content_type {
                single_line(ct, 128)?;
                if ct.trim().is_empty() {
                    return Err(ErrorCode::InvalidArgument);
                }
            }
            super::url_resolver::validate_headers(headers)
        }
        SubmitTranslatedSubtitle {
            request_id,
            label,
            lang,
            ..
        } => {
            if request_id.0 == 0 {
                return Err(ErrorCode::InvalidArgument);
            }
            single_line(label, 256)?;
            if label.trim().is_empty()
                || lang.is_empty()
                || lang.len() > 48
                || !lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return Err(ErrorCode::InvalidArgument);
            }
            Ok(())
        }
        _ => unreachable!("validate_enhancement_command called with non-enhancement command"),
    }
}

pub(crate) fn preset(preset: &iris_api::PresetSpec) -> Result<(), ErrorCode> {
    single_line(&preset.name, 64)?;
    if let Some(desc) = &preset.description {
        single_line(desc, 160)?;
    }
    iris_api::validate_preset_spec(preset).map_err(|_| ErrorCode::InvalidArgument)
}

fn validate_status_badge(badge: &iris_api::StatusBadge) -> Result<(), ErrorCode> {
    identifier(&badge.id)?;
    single_line(&badge.text, 512)?;
    if let Some(tip) = &badge.tooltip {
        text(tip, 512)?;
    }
    if let Some(action) = &badge.action_id {
        identifier(action)?;
    }
    Ok(())
}

fn validate_playlist_entry(entry: &iris_api::v2::source::PlaylistEntry) -> Result<(), ErrorCode> {
    identifier(&entry.source_id)?;
    details(entry.details.as_ref())?;
    variants(&entry.variants)?;
    text(&entry.entry_id, 4096)?;
    if entry.entry_id.is_empty() {
        return Err(ErrorCode::InvalidArgument);
    }
    media_title(&entry.title)?;
    if let Some(dur) = entry.duration {
        finite(dur, 0., 7. * 86400.)?;
    }
    if let Some(sub) = &entry.subtitle {
        text(sub, 512)?;
    }
    Ok(())
}

fn validate_attachment_meta(
    id: &str,
    label: &str,
    lang: Option<&str>,
    resource: &iris_api::v2::enhance::EnhancementResource,
    allow_inline_blob: bool,
) -> Result<(), ErrorCode> {
    identifier(id)?;
    single_line(label, 256)?;
    if let Some(lang) = lang
        && (lang.len() > 48 || !lang.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    match resource {
        iris_api::v2::enhance::EnhancementResource::Remote { request } => remote(request)?,
        iris_api::v2::enhance::EnhancementResource::Blob { .. } if !allow_inline_blob => {
            return Err(ErrorCode::Unsupported);
        }
        iris_api::v2::enhance::EnhancementResource::Artifact { .. }
        | iris_api::v2::enhance::EnhancementResource::Blob { .. } => {}
    }
    Ok(())
}

fn validate_timeline_meta(
    chapters: &[iris_api::v2::enhance::Chapter],
    heat: &[iris_api::v2::enhance::HeatRange],
    skip: &[iris_api::v2::enhance::SkipRange],
) -> Result<(), ErrorCode> {
    if chapters.len() > 1000 || heat.len() > 256 || skip.len() > 64 {
        return Err(ErrorCode::QuotaExceeded);
    }
    let mut previous = None;
    for chapter in chapters {
        if previous.is_some_and(|n| chapter.start_ms <= n) {
            return Err(ErrorCode::InvalidArgument);
        }
        text(&chapter.title, 256)?;
        previous = Some(chapter.start_ms);
    }
    for range in heat {
        if range.intensity > 100 {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    for range in skip {
        text(&range.label, 128)?;
    }
    timeline_ranges(heat.iter().map(|r| (r.start_ms.0, r.end_ms.0)))?;
    timeline_ranges(skip.iter().map(|r| (r.start_ms.0, r.end_ms.0)))?;
    Ok(())
}

fn view_timer(timer: &iris_api::ViewTimer) -> Result<(), ErrorCode> {
    if !(250..=300_000).contains(&timer.interval_ms) {
        return Err(ErrorCode::InvalidArgument);
    }
    identifier(&timer.action_id)
}

fn timeline_ranges(ranges: impl Iterator<Item = (u64, u64)>) -> Result<(), ErrorCode> {
    let mut previous_end = 0;
    for (start, end) in ranges {
        if start < previous_end || start >= end || end > 7 * 24 * 60 * 60 * 1000 {
            return Err(ErrorCode::InvalidArgument);
        }
        previous_end = end;
    }
    Ok(())
}
pub(crate) fn annotation(edit: &iris_api::v2::enhance::AnnotationEdit) -> Result<(), ErrorCode> {
    use iris_api::v2::enhance::AnnotationEdit::*;
    match edit {
        Rating { rating } if *rating > 5 => Err(ErrorCode::InvalidArgument),
        UpsertMarker { marker } => {
            identifier(&marker.id)?;
            text(&marker.label, 256)
        }
        RemoveMarker { id } => identifier(id),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn automatic_changes_validate_identity_and_playback_arguments() {
        let speed = |rule_id: &str, speed| HostCommand::ApplyAutoRule {
            rule_id: rule_id.to_owned(),
            value: iris_api::v2::AutoRuleValue::SetSpeed { speed },
        };
        assert!(command(&speed("rule", 1.25)).is_ok());
        assert!(command(&speed("", 1.25)).is_err());
        assert!(command(&speed("rule", f64::INFINITY)).is_err());
    }

    #[test]
    fn timeline_ranges_reject_overlap_reversal_and_excessive_horizon() {
        assert_eq!(timeline_ranges([(0, 10), (10, 20)].into_iter()), Ok(()));
        for ranges in [
            vec![(3, 3)],
            vec![(4, 2)],
            vec![(0, 10), (9, 20)],
            vec![(0, u64::MAX)],
        ] {
            assert_eq!(
                timeline_ranges(ranges.into_iter()),
                Err(ErrorCode::InvalidArgument)
            );
        }
        let valid = br#"{"command":"set_timeline_meta","media":"1","generation":{"media":"1","seek":"0","context":"0"},"chapters":[],"heat":[{"start_ms":"0","end_ms":"10","intensity":101}],"skip":[]}"#;
        let parsed: HostCommand = serde_json::from_slice(valid).unwrap();
        assert_eq!(command(&parsed), Err(ErrorCode::InvalidArgument));
    }
    #[test]
    fn untrusted_ui_cannot_inject_links_coordinates_or_playback_values() {
        let bad = iris_api::Widget::Link {
            label: "open".into(),
            url: "file:///C:/secret.txt".into(),
            button_text: None,
        };
        assert!(widgets(&[bad]).is_err());
        assert!(
            command(&HostCommand::SetSpeed {
                speed: f64::INFINITY
            })
            .is_err()
        );
        assert!(command(&HostCommand::SetAbLoop { start: 2., end: 1. }).is_err());
        assert_eq!(
            command(&HostCommand::SelectSubtitleTrack { id: Some(1) }),
            Ok(())
        );
        assert_eq!(
            command(&HostCommand::SelectSubtitleTrack { id: Some(0) }),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            command(&HostCommand::SelectAudioTrack { id: Some(2000) }),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            command(&HostCommand::SetSubtitleDelay { seconds: -12.5 }),
            Ok(())
        );
        assert_eq!(
            command(&HostCommand::SetSubtitleDelay { seconds: 90.0 }),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            command(&HostCommand::SetTheme {
                theme: Some(Box::new(iris_api::UiThemeSpec {
                    danger: Some("#F87171".into()),
                    shell: Some(iris_api::UiShellSpec {
                        hide_dividers: Some(true),
                        floating_dock_max_width: Some(840.0),
                        dock_margin: Some(12.0),
                    }),
                    ..Default::default()
                })),
            }),
            Ok(())
        );
        assert_eq!(
            command(&HostCommand::SetTheme {
                theme: Some(Box::new(iris_api::UiThemeSpec {
                    danger: Some("red".into()),
                    ..Default::default()
                })),
            }),
            Err(ErrorCode::InvalidArgument)
        );
        let bad = iris_api::OverlayNode::Crosshair {
            x: f32::NAN,
            y: 0.5,
            size: 0.1,
            color: Default::default(),
            opacity: 1.,
        };
        assert!(overlay(&[bad], true).is_err());
        let button = iris_api::OverlayNode::Button {
            id: "x".into(),
            x: 0.,
            y: 0.,
            label: "x".into(),
            icon: None,
            accent: false,
            action_id: "x".into(),
            color: None,
            bg: None,
            border: None,
            opacity: None,
            radius: None,
            tooltip: None,
            align: iris_api::TextAlign::Left,
        };
        assert_eq!(overlay(&[button], false), Err(ErrorCode::Denied));
    }

    #[test]
    fn request_origin_accepts_http_and_websocket_schemes_only() {
        for origin in [
            "https://example.com/path",
            "http://192.168.1.50:5244/dav",
            "ws://192.168.1.50:8080/live",
            "wss://chat.example.com/socket",
        ] {
            assert_eq!(
                command(&HostCommand::RequestOrigin {
                    request_id: iris_api::v2::Id(1),
                    origin: origin.into(),
                }),
                Ok(()),
                "origin `{origin}` should be valid"
            );
        }
        for origin in ["ftp://example.com/file", "file:///etc/passwd", "not-a-url"] {
            assert!(
                command(&HostCommand::RequestOrigin {
                    request_id: iris_api::v2::Id(1),
                    origin: origin.into(),
                })
                .is_err(),
                "origin `{origin}` should be rejected"
            );
        }
    }

    #[test]
    fn p2_command_and_timer_bounds_allow_boost_max_volume_250ms_timer_and_eight_statuses() {
        assert_eq!(
            command(&HostCommand::SetVolume {
                volume: iris_core::settings::BOOST_MAX_VOLUME,
            }),
            Ok(())
        );
        assert_eq!(
            command(&HostCommand::SetVolume {
                volume: iris_core::settings::BOOST_MAX_VOLUME + 0.5,
            }),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(command(&HostCommand::SeekPercent { percent: 50.0 }), Ok(()));
        assert_eq!(
            command(&HostCommand::SeekPercent { percent: 101.0 }),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(command(&HostCommand::RotateMedia { delta_deg: 90 }), Ok(()));
        assert_eq!(
            command(&HostCommand::RotateMedia { delta_deg: 45 }),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            command(&HostCommand::SetVideoEq {
                brightness: -100,
                contrast: 0,
                saturation: 100,
                gamma: 20,
            }),
            Ok(())
        );
        assert_eq!(
            command(&HostCommand::SetVideoEq {
                brightness: 101,
                contrast: 0,
                saturation: 0,
                gamma: 0,
            }),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            view_timer(&iris_api::ViewTimer {
                interval_ms: 250,
                action_id: "tick".into(),
            }),
            Ok(())
        );
        assert_eq!(
            view_timer(&iris_api::ViewTimer {
                interval_ms: 249,
                action_id: "tick".into(),
            }),
            Err(ErrorCode::InvalidArgument)
        );
        let badges: Vec<_> = (0..8)
            .map(|i| iris_api::StatusBadge {
                id: format!("b{i}"),
                text: "ok".into(),
                tooltip: None,
                accent: false,
                action_id: None,
                color: None,
            })
            .collect();
        assert_eq!(
            command(&HostCommand::SetStatuses {
                badges: badges.clone(),
            }),
            Ok(())
        );
        let mut too_many = badges;
        too_many.push(iris_api::StatusBadge {
            id: "b8".into(),
            text: "ok".into(),
            tooltip: None,
            accent: false,
            action_id: None,
            color: None,
        });
        assert_eq!(
            command(&HostCommand::SetStatuses { badges: too_many }),
            Err(ErrorCode::QuotaExceeded)
        );
        assert_eq!(
            command(&HostCommand::CopyToClipboard {
                text: "a".repeat(65_536),
            }),
            Ok(())
        );
        assert_eq!(
            command(&HostCommand::CopyToClipboard {
                text: "a".repeat(65_537),
            }),
            Err(ErrorCode::QuotaExceeded)
        );
        assert_eq!(
            command(&HostCommand::AttachAudioTrack {
                media: iris_api::v2::Id(1),
                generation: iris_api::v2::Generation::default(),
                id: "aud".into(),
                label: "Audio".into(),
                lang: None,
                resource: iris_api::v2::enhance::EnhancementResource::Blob {
                    blob: iris_api::v2::Id(2),
                },
            }),
            Err(ErrorCode::Unsupported)
        );
    }

    #[test]
    fn api_0_0_2_modal_source_error_and_provider_short_name_validation_boundaries() {
        use iris_api::{
            Color, CommandSpec, FieldCondition, ModalAction, ModalStatus, PluginModal,
            SourceErrorKind, SourceProviderSpec, Widget,
            v2::{Id, Manifest},
        };

        // 1. OpenModal validates secondary_actions, status, and visible_when.
        let valid_modal = PluginModal {
            id: "webdav.add".into(),
            title: "Add Server".into(),
            subtitle: None,
            widgets: vec![Widget::Input {
                id: "secret".into(),
                label: Some("Password".into()),
                value: String::new(),
                placeholder: String::new(),
                secret: true,
                action_id: None,
                visible_when: Some(FieldCondition::equals_any("auth", ["basic", "bearer"])),
            }],
            submit_label: Some("Save".into()),
            cancel_label: Some("Cancel".into()),
            secondary_actions: vec![ModalAction {
                id: "test_conn".into(),
                label: "Test Connection".into(),
            }],
            status: Some(ModalStatus {
                text: "Connected (200 OK)".into(),
                color: Some(Color::Accent),
            }),
            timer: None,
            width: None,
            max_height: None,
            hide_footer: false,
        };
        assert_eq!(
            command(&HostCommand::OpenModal {
                modal: Box::new(valid_modal.clone()),
            }),
            Ok(())
        );

        let mut dup_actions = valid_modal.clone();
        dup_actions.secondary_actions.push(ModalAction {
            id: "test_conn".into(),
            label: "Duplicate".into(),
        });
        assert_eq!(
            command(&HostCommand::OpenModal {
                modal: Box::new(dup_actions),
            }),
            Err(ErrorCode::InvalidArgument)
        );

        let mut blank_action_label = valid_modal.clone();
        blank_action_label.secondary_actions[0].label = "   ".into();
        assert_eq!(
            command(&HostCommand::OpenModal {
                modal: Box::new(blank_action_label),
            }),
            Err(ErrorCode::InvalidArgument)
        );

        let mut too_many_actions = valid_modal.clone();
        too_many_actions.secondary_actions = (0..9)
            .map(|i| ModalAction {
                id: format!("act_{i}"),
                label: format!("Action {i}"),
            })
            .collect();
        assert_eq!(
            command(&HostCommand::OpenModal {
                modal: Box::new(too_many_actions),
            }),
            Err(ErrorCode::QuotaExceeded)
        );

        let mut bad_status_color = valid_modal.clone();
        bad_status_color.status = Some(ModalStatus {
            text: "Bad".into(),
            color: Some(Color::Hex("not-hex".into())),
        });
        assert_eq!(
            command(&HostCommand::OpenModal {
                modal: Box::new(bad_status_color),
            }),
            Err(ErrorCode::InvalidArgument)
        );

        let mut bad_visible_when = valid_modal;
        bad_visible_when.widgets = vec![Widget::Label {
            text: "Hint".into(),
            muted: true,
            mono: false,
            color: None,
            size: None,
            bold: false,
            visible_when: Some(FieldCondition {
                field: "auth".into(),
                equals_any: Vec::new(),
            }),
        }];
        assert_eq!(
            command(&HostCommand::OpenModal {
                modal: Box::new(bad_visible_when),
            }),
            Err(ErrorCode::InvalidArgument)
        );

        // 2. HostCommand::SourceError validates focus_field identifier.
        assert_eq!(
            command(&HostCommand::SourceError {
                request_id: Id(1),
                message: "Unauthorized".into(),
                kind: SourceErrorKind::Auth,
                focus_field: Some("secret".into()),
            }),
            Ok(())
        );
        assert_eq!(
            command(&HostCommand::SourceError {
                request_id: Id(1),
                message: "Unauthorized".into(),
                kind: SourceErrorKind::Auth,
                focus_field: Some("bad field!".into()),
            }),
            Err(ErrorCode::InvalidArgument)
        );

        // 3. Manifest validates SourceProviderSpec.short_name (including bidi control chars).
        let mut m: Manifest = serde_json::from_value(serde_json::json!({
            "id": "vendor.dav",
            "name": "WebDAV",
            "version": "1.0.0",
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm"
        }))
        .unwrap();
        m.commands.push(CommandSpec {
            id: "add_server".into(),
            title: "Add Server".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        });
        m.source_provider = Some(SourceProviderSpec {
            label: "WebDAV 远程存储".into(),
            short_name: Some("WebDAV".into()),
            add_command_id: "add_server".into(),
        });
        assert_eq!(manifest(&m), Ok(()));
        assert_eq!(
            m.source_provider.as_ref().unwrap().display_short_name(),
            "WebDAV"
        );
        m.source_provider.as_mut().unwrap().short_name = Some("WebDAV\u{202E}".into());
        assert_eq!(manifest(&m), Err(ErrorCode::InvalidArgument));
        m.source_provider.as_mut().unwrap().short_name = Some("   ".into());
        assert_eq!(manifest(&m), Err(ErrorCode::InvalidArgument));
    }

    #[test]
    fn manifest_rejects_non_public_traversal_malformed_and_colliding_subtitle_transfer_urls() {
        let make_manifest = |endpoints: &[&str]| -> iris_api::v2::Manifest {
            serde_json::from_value(serde_json::json!({
                "id": "vendor.sub",
                "name": "Subtitle Translator",
                "version": "1.0.0",
                "api_version": iris_api::PLUGIN_API_VERSION,
                "protocol": 2,
                "abi": 2,
                "entry": null,
                "permissions": ["subtitle_translate"],
                "subtitle_transfer": {
                    "mode": "host_mediated",
                    "endpoints": endpoints,
                    "disclosure": "Test"
                }
            }))
            .unwrap()
        };

        // Valid public HTTPS endpoints succeed.
        assert_eq!(
            manifest(&make_manifest(&[
                "https://translate.example.com/v1/sub",
                "https://[2606:4700:4700::1111]:8443/v1/sub",
                "https://93.184.216.34/v1/sub",
            ])),
            Ok(())
        );

        // Non-public, loopback, RFC1918, local/internal/single-label, numeric TLD,
        // percent-encoded traversal, raw dot segments, malformed IPv6, and bad DNS labels fail.
        for bad in [
            "https://127.0.0.1/v1",
            "https://127.0.0.1:8443/v1",
            "https://[::1]/v1",
            "https://[::ffff:127.0.0.1]/v1",
            "https://localhost/v1",
            "https://api.localhost/v1",
            "https://10.0.0.1/v1",
            "https://192.168.1.10/v1",
            "https://172.16.0.1/v1",
            "https://169.254.169.254/latest/meta-data",
            "https://printer.local/v1",
            "https://svc.internal/v1",
            "https://intranet/v1",
            "https://foo.123/v1",
            "https://foo.0x10/v1",
            "https://translate.example.com/v1/%2e%2e/admin",
            "https://translate.example.com/v1/%2E%2E/admin",
            "https://translate.example.com/v1/%2fadmin",
            "https://translate.example.com/v1/%5cadmin",
            "https://translate.example.com/v1/../admin",
            "https://translate.example.com/v1/./admin",
            "https://[::::]/v1",
            "https://---.example.com/v1",
            "http://translate.example.com/v1",
        ] {
            assert!(
                manifest(&make_manifest(&[bad])).is_err(),
                "manifest validation must reject invalid subtitle_transfer endpoint: {bad}"
            );
        }

        // Endpoints that collide after stripping default :443 / case folding must be rejected.
        assert!(
            manifest(&make_manifest(&[
                "https://translate.example.com:443/v1/sub",
                "https://TRANSLATE.EXAMPLE.COM/v1/sub",
            ]))
            .is_err(),
            "colliding canonical endpoints must be rejected"
        );
    }
}
