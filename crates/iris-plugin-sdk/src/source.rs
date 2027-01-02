//! Source directory pagination (with automatic ABI byte-budget enforcement) and
//! stream resolution builders for `MediaSource` / `UrlResolver` plugins.

use iris_api::{
    RemoteResource, SourceEntryKind, SourceErrorKind, StreamVariant,
    v2::{
        ErrorCode, HostCommand, Id, MESSAGE_LIMIT, Reply, WireU64,
        enhance::{Chapter, HeatRange, SkipRange},
        source::{
            BreadcrumbItem, EntryActionSpec, MediaDetails, PlaybackStart, PlaylistEntry,
            ResolvedMedia, SourceEntry, SourceEntrySummary, SourceFilter, SourcePage,
        },
        stream::{
            Attachment, ByteIdentity, ManifestFormat, StreamContext, StreamSource, StreamSpec,
        },
    },
};

// Include the command tag, request id and outer { "ok": [...] } in all
// batching decisions. A batch is sent alone in its own event reply.
pub(crate) fn reply_len(command: HostCommand) -> Result<usize, ErrorCode> {
    serde_json::to_vec(&Reply::Ok { ok: vec![command] })
        .map(|bytes| bytes.len())
        .map_err(|_| ErrorCode::Internal)
}

/// Constructs a structured [`HostCommand::SourceError`] with recovery metadata.
pub fn source_error(
    request_id: Id,
    message: impl Into<String>,
    kind: SourceErrorKind,
    focus_field: Option<String>,
) -> HostCommand {
    HostCommand::SourceError {
        request_id,
        message: message.into(),
        kind,
        focus_field,
    }
}

/// Constructs a lightweight [`SourceEntrySummary`] item for declarative workbench views.
pub fn source_entry_summary(
    entry_id: impl Into<String>,
    display_name: impl Into<String>,
    icon: Option<String>,
) -> SourceEntrySummary {
    SourceEntrySummary {
        entry_id: entry_id.into(),
        display_name: display_name.into(),
        icon,
    }
}

/// Constructs [`HostCommand::PublishSourceSummaries`] for a plugin's own `MediaSource`.
pub fn publish_source_summaries(
    source_id: impl Into<String>,
    folder_id: Option<String>,
    entries: Vec<SourceEntrySummary>,
) -> HostCommand {
    HostCommand::PublishSourceSummaries {
        source_id: source_id.into(),
        folder_id,
        entries,
    }
}

/// Fluent builder for [`HostCommand::PublishSourceSummaries`].
pub struct SourceSummariesBuilder {
    source_id: String,
    folder_id: Option<String>,
    entries: Vec<SourceEntrySummary>,
}

impl SourceSummariesBuilder {
    pub fn new(source_id: impl Into<String>) -> Self {
        Self {
            source_id: source_id.into(),
            folder_id: None,
            entries: Vec::new(),
        }
    }

    pub fn folder_id(mut self, folder_id: Option<String>) -> Self {
        self.folder_id = folder_id;
        self
    }

    pub fn entry(
        mut self,
        entry_id: impl Into<String>,
        display_name: impl Into<String>,
        icon: Option<String>,
    ) -> Self {
        self.entries
            .push(source_entry_summary(entry_id, display_name, icon));
        self
    }

    pub fn push(mut self, summary: SourceEntrySummary) -> Self {
        self.entries.push(summary);
        self
    }

    pub fn build(self) -> Vec<SourceEntrySummary> {
        self.entries
    }

    pub fn into_command(self) -> HostCommand {
        HostCommand::PublishSourceSummaries {
            source_id: self.source_id,
            folder_id: self.folder_id,
            entries: self.entries,
        }
    }
}

/// Default serialized-JSON entry budget per [`SourcePage`], leaving generous
/// envelope headroom below the 64 KiB `MESSAGE_LIMIT`.
pub const DEFAULT_PAGE_JSON_BUDGET: usize = 40 * 1024;
/// Default maximum entries per [`SourcePage`].
pub const DEFAULT_PAGE_ENTRY_LIMIT: usize = 128;

/// Builder for a single [`SourceEntry`].
pub struct SourceEntryBuilder {
    entry: SourceEntry,
}

impl SourceEntryBuilder {
    pub fn folder(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self::media(id, name, SourceEntryKind::Folder)
    }

    pub fn media(id: impl Into<String>, name: impl Into<String>, kind: SourceEntryKind) -> Self {
        Self {
            entry: SourceEntry {
                playback_id: None,
                details: None,
                id: id.into(),
                name: name.into(),
                kind,
                size: None,
                modified_secs: None,
                duration: None,
                subtitle: None,
                variants: Vec::new(),
                thumbnail: None,
                badge: None,
                description: None,
                watched_ratio: None,
                actions: Vec::new(),
                playable_folder: false,
            },
        }
    }

    /// Resolve this directory occurrence through another item in the same source.
    pub fn playback_id(mut self, id: impl Into<String>) -> Self {
        self.entry.playback_id = Some(id.into());
        self
    }

    pub fn details(mut self, details: MediaDetails) -> Self {
        self.entry.details = Some(details);
        self
    }

    pub fn size(mut self, bytes: u64) -> Self {
        self.entry.size = Some(WireU64(bytes));
        self
    }

    pub fn modified_secs(mut self, secs: u64) -> Self {
        self.entry.modified_secs = Some(WireU64(secs));
        self
    }

    pub fn modified_secs_nonzero(mut self, secs: u64) -> Self {
        self.entry.modified_secs = (secs > 0).then_some(WireU64(secs));
        self
    }

    pub fn duration(mut self, seconds: f64) -> Self {
        self.entry.duration = Some(seconds);
        self
    }

    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.entry.subtitle = Some(subtitle.into());
        self
    }

    pub fn variant(mut self, id: impl Into<String>, label: impl Into<String>) -> Self {
        self.entry.variants.push(StreamVariant {
            id: id.into(),
            label: label.into(),
        });
        self
    }

    pub fn variants(mut self, variants: Vec<StreamVariant>) -> Self {
        self.entry.variants = variants;
        self
    }

    pub fn thumbnail(mut self, thumbnail: RemoteResource) -> Self {
        self.entry.thumbnail = Some(thumbnail);
        self
    }

    pub fn badge(mut self, badge: impl Into<String>) -> Self {
        self.entry.badge = Some(badge.into());
        self
    }

    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.entry.description = Some(description.into());
        self
    }

    pub fn watched_ratio(mut self, ratio: f32) -> Self {
        self.entry.watched_ratio = Some(ratio);
        self
    }

    pub fn action(
        mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        icon: Option<String>,
    ) -> Self {
        self.entry.actions.push(EntryActionSpec {
            id: id.into(),
            label: label.into(),
            icon,
        });
        self
    }

    pub fn playable_folder(mut self, playable: bool) -> Self {
        self.entry.playable_folder = playable;
        self
    }

    pub fn build(self) -> SourceEntry {
        self.entry
    }
}

/// Builder for [`SourcePage`] with automatic JSON byte-budget and entry-count
/// capping to guarantee replies fit inside the 64 KiB ABI v2 message limit.
pub struct PageBuilder {
    page: SourcePage,
    bytes: usize,
    envelope_bytes: Option<usize>,
    byte_budget: usize,
    max_entries: usize,
}

impl PageBuilder {
    pub fn new(source_id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            page: SourcePage {
                siblings: Vec::new(),
                revision: None,
                source_id: source_id.into(),
                folder_id: None,
                parent_id: None,
                title: title.into(),
                entries: Vec::new(),
                next_page: None,
                authenticated: true,
                auth_hint: None,
                filters: Vec::new(),
                breadcrumbs: Vec::new(),
            },
            bytes: 0,
            envelope_bytes: None,
            byte_budget: DEFAULT_PAGE_JSON_BUDGET,
            max_entries: DEFAULT_PAGE_ENTRY_LIMIT,
        }
    }

    pub fn folder_id(mut self, folder_id: Option<String>) -> Self {
        self.page.folder_id = folder_id;
        self.envelope_bytes = None;
        self
    }

    /// Use the same revision for every page of one immutable snapshot.
    pub fn revision(mut self, revision: impl Into<String>) -> Self {
        self.page.revision = Some(revision.into());
        self.envelope_bytes = None;
        self
    }

    pub fn parent_id(mut self, parent_id: Option<String>) -> Self {
        self.page.parent_id = parent_id;
        self.envelope_bytes = None;
        self
    }

    pub fn next_page(mut self, cursor: Option<String>) -> Self {
        self.page.next_page = cursor;
        self.envelope_bytes = None;
        self
    }

    pub fn authenticated(mut self, authenticated: bool, auth_hint: Option<String>) -> Self {
        self.page.authenticated = authenticated;
        self.page.auth_hint = auth_hint;
        self.envelope_bytes = None;
        self
    }

    pub fn siblings(mut self, folders: Vec<SourceEntry>) -> Self {
        self.page.siblings = folders;
        self.envelope_bytes = None;
        self
    }

    pub fn filter(mut self, filter: SourceFilter) -> Self {
        self.page.filters.push(filter);
        self.envelope_bytes = None;
        self
    }

    pub fn breadcrumb(mut self, folder_id: Option<String>, label: impl Into<String>) -> Self {
        self.page.breadcrumbs.push(BreadcrumbItem {
            folder_id,
            label: label.into(),
        });
        self.envelope_bytes = None;
        self
    }

    pub fn breadcrumbs(mut self, breadcrumbs: Vec<BreadcrumbItem>) -> Self {
        self.page.breadcrumbs = breadcrumbs;
        self.envelope_bytes = None;
        self
    }

    pub fn max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries.min(2000);
        self
    }

    pub fn byte_budget(mut self, byte_budget: usize) -> Self {
        self.byte_budget = byte_budget.min(MESSAGE_LIMIT);
        self
    }

    pub fn len(&self) -> usize {
        self.page.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.page.entries.is_empty()
    }

    fn envelope_len(&mut self) -> Result<usize, ErrorCode> {
        if let Some(len) = self.envelope_bytes {
            return Ok(len);
        }
        let entries = std::mem::take(&mut self.page.entries);
        let res = reply_len(HostCommand::ProvideSourcePage {
            request_id: Id(u64::MAX),
            page: Box::new(self.page.clone()),
        });
        self.page.entries = entries;
        let len = res?;
        self.envelope_bytes = Some(len);
        Ok(len)
    }

    /// Push `entry` if both the entry-count cap and JSON byte budget (including the
    /// serialized page envelope: `folder_id`, `parent_id`, `breadcrumbs`, `filters`, etc.)
    /// allow it. Returns `Ok(false)` when adding `entry` would exceed either limit.
    pub fn try_push(&mut self, entry: SourceEntry) -> Result<bool, ErrorCode> {
        if self.page.entries.len() >= self.max_entries {
            return Ok(false);
        }
        let envelope = self.envelope_len()?;
        let len = serde_json::to_vec(&entry)
            .map_err(|_| ErrorCode::Internal)?
            .len();
        let separator = usize::from(!self.page.entries.is_empty());
        if envelope
            .saturating_add(self.bytes)
            .saturating_add(separator)
            .saturating_add(len)
            > self.byte_budget
        {
            return Ok(false);
        }
        self.bytes = self.bytes.saturating_add(separator).saturating_add(len);
        self.page.entries.push(entry);
        Ok(true)
    }

    /// Fill entries starting at logical `offset`, setting `next_page` via
    /// `next_cursor(next_offset)` if additional entries remain. The callback may
    /// run again with a smaller offset to make room for its own encoded cursor. Returns
    /// `Err(ErrorCode::QuotaExceeded)` if a single entry alone exceeds the budget.
    pub fn push_paged(
        mut self,
        entries: impl IntoIterator<Item = SourceEntry>,
        offset: usize,
        next_cursor: impl Fn(usize) -> String,
    ) -> Result<Self, ErrorCode> {
        let mut more = false;
        for entry in entries {
            if !self.try_push(entry)? {
                more = true;
                break;
            }
        }
        loop {
            if more {
                if self.is_empty() {
                    return Err(ErrorCode::QuotaExceeded);
                }
                let next = offset
                    .checked_add(self.len())
                    .ok_or(ErrorCode::QuotaExceeded)?;
                self = self.next_page(Some(next_cursor(next)));
            }
            if self.envelope_len()?.saturating_add(self.bytes) <= self.byte_budget {
                break;
            }
            let last = self.page.entries.pop().ok_or(ErrorCode::QuotaExceeded)?;
            let len = serde_json::to_vec(&last)
                .map_err(|_| ErrorCode::Internal)?
                .len();
            self.bytes -= len + usize::from(!self.is_empty());
            more = true;
        }
        Ok(self)
    }

    pub fn build(self) -> SourcePage {
        self.page
    }

    pub fn into_command(self, request_id: Id) -> HostCommand {
        HostCommand::ProvideSourcePage {
            request_id,
            page: Box::new(self.page),
        }
    }
}

/// Builder for [`ResolvedMedia`] (`HostCommand::ResolveStream`).
pub struct StreamBuilder {
    media: ResolvedMedia,
}

impl StreamBuilder {
    fn from_source(source: StreamSource) -> Self {
        Self {
            media: ResolvedMedia {
                playlist_index: None,
                details: None,
                default_start: None,
                stream: StreamSpec {
                    source_id: None,
                    entry_id: None,
                    title: None,
                    kind: None,
                    is_live: false,
                    source,
                    variants: Vec::new(),
                    active_variant: None,
                    audio_tracks: Vec::new(),
                    subtitles: Vec::new(),
                },
                playlist: Vec::new(),
                start_position_secs: None,
                chapters: Vec::new(),
                heat: Vec::new(),
                skip: Vec::new(),
            },
        }
    }

    pub fn direct_http(primary: RemoteResource) -> Self {
        Self::from_source(StreamSource::DirectHttp {
            primary,
            fallback_urls: Vec::new(),
            identity: None,
        })
    }

    pub fn random_access(
        resource_id: impl Into<String>,
        size: Option<u64>,
        context: StreamContext,
    ) -> Self {
        Self::from_source(StreamSource::RandomAccess {
            resource_id: resource_id.into(),
            size: size.map(WireU64),
            context,
        })
    }

    pub fn virtual_manifest(
        format: ManifestFormat,
        document: Id,
        context: Option<StreamContext>,
    ) -> Self {
        Self::from_source(StreamSource::VirtualManifest {
            format,
            document,
            context,
        })
    }

    pub fn source_entry(
        mut self,
        source_id: impl Into<String>,
        entry_id: impl Into<String>,
    ) -> Self {
        self.media.stream.source_id = Some(source_id.into());
        self.media.stream.entry_id = Some(entry_id.into());
        self
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.media.stream.title = Some(title.into());
        self
    }

    pub fn kind(mut self, kind: SourceEntryKind) -> Self {
        self.media.stream.kind = Some(kind);
        self
    }

    pub fn live(mut self, is_live: bool) -> Self {
        self.media.stream.is_live = is_live;
        self
    }

    pub fn variants(mut self, variants: Vec<StreamVariant>, active: Option<String>) -> Self {
        self.media.stream.variants = variants;
        self.media.stream.active_variant = active;
        self
    }

    pub fn audio_track(mut self, track: Attachment) -> Self {
        self.media.stream.audio_tracks.push(track);
        self
    }

    pub fn subtitle(mut self, sub: Attachment) -> Self {
        self.media.stream.subtitles.push(sub);
        self
    }

    /// Appends a fallback URL when the stream uses `StreamSource::DirectHttp`.
    ///
    /// The host requires a verified [`ByteIdentity`] (set via [`Self::byte_identity`])
    /// whenever `fallback_urls` is non-empty; otherwise `ResolveStream` is rejected
    /// with [`ErrorCode::InvalidArgument`].
    pub fn fallback_url(mut self, resource: RemoteResource) -> Self {
        if let StreamSource::DirectHttp { fallback_urls, .. } = &mut self.media.stream.source {
            fallback_urls.push(resource);
        }
        self
    }

    /// Attaches a chunk-hash [`ByteIdentity`] when the stream uses `StreamSource::DirectHttp`.
    ///
    /// Required whenever one or more fallback URLs are configured via [`Self::fallback_url`].
    pub fn byte_identity(mut self, identity: ByteIdentity) -> Self {
        if let StreamSource::DirectHttp { identity: slot, .. } = &mut self.media.stream.source {
            *slot = Some(identity);
        }
        self
    }

    pub fn details(mut self, details: MediaDetails) -> Self {
        self.media.details = Some(details);
        self
    }

    /// Zero-based occurrence selected in the accompanying playlist.
    pub fn playlist_index(mut self, index: u32) -> Self {
        self.media.playlist_index = Some(index);
        self
    }

    pub fn default_start(mut self, start: PlaybackStart) -> Self {
        self.media.default_start = Some(start);
        self
    }

    pub fn start_position(mut self, seconds: f64) -> Self {
        self.media.start_position_secs = Some(seconds);
        self
    }

    pub fn chapters(mut self, chapters: Vec<Chapter>) -> Self {
        self.media.chapters = chapters;
        self
    }

    pub fn heat(mut self, heat: Vec<HeatRange>) -> Self {
        self.media.heat = heat;
        self
    }

    pub fn skip(mut self, skip: Vec<SkipRange>) -> Self {
        self.media.skip = skip;
        self
    }

    fn reply_fits(&self, max_json_bytes: usize) -> Result<bool, ErrorCode> {
        let len = reply_len(HostCommand::ResolveStream {
            request_id: Id(u64::MAX),
            media: Box::new(self.media.clone()),
        })?;
        Ok(len <= max_json_bytes.min(MESSAGE_LIMIT))
    }

    /// Append a subtitle attachment only if the complete reply stays
    /// within `max_json_bytes`.
    pub fn try_push_subtitle(
        &mut self,
        sub: Attachment,
        max_json_bytes: usize,
    ) -> Result<bool, ErrorCode> {
        if self.media.stream.subtitles.len() >= 32 {
            return Ok(false);
        }
        self.media.stream.subtitles.push(sub);
        let fits = self.reply_fits(max_json_bytes);
        if fits != Ok(true) {
            self.media.stream.subtitles.pop();
            return fits;
        }
        Ok(true)
    }

    /// Append a [`PlaylistEntry`] only if the complete reply stays
    /// within `max_json_bytes`.
    pub fn try_push_playlist_entry(
        &mut self,
        entry: PlaylistEntry,
        max_json_bytes: usize,
    ) -> Result<bool, ErrorCode> {
        if self.media.playlist.len() >= 1000 {
            return Ok(false);
        }
        self.media.playlist.push(entry);
        let fits = self.reply_fits(max_json_bytes);
        if fits != Ok(true) {
            self.media.playlist.pop();
            return fits;
        }
        Ok(true)
    }

    pub fn build(self) -> ResolvedMedia {
        self.media
    }

    pub fn into_command(self, request_id: Id) -> HostCommand {
        HostCommand::ResolveStream {
            request_id,
            media: Box::new(self.media),
        }
    }
}

/// Pack counts without assigning heat. Bounded to leave space for other UI commands
/// in the same reply. Each tuple is (media time in milliseconds, likes, public text).
pub fn audience_activity<'a>(
    duration_secs: f64,
    comments: impl IntoIterator<Item = (u64, u64, &'a str)>,
) -> Vec<iris_api::v2::enhance::ActivitySample> {
    use iris_api::v2::enhance::ActivitySample;
    let mut bins = std::collections::BTreeMap::new();
    let duration = (duration_secs * 1000.).round() as u64;
    let width = duration.div_ceil(128).max(1);
    for (ms, likes, text) in comments {
        if ms >= duration || ms >= 604_800_000 {
            continue;
        }
        let (sample, best) = bins.entry(ms / width).or_insert_with(|| {
            (
                ActivitySample {
                    start_ms: WireU64(ms / width * width),
                    count: 0,
                    likes: 0,
                    preview: String::new(),
                },
                0,
            )
        });
        sample.count = sample.count.saturating_add(1);
        sample.likes = sample
            .likes
            .saturating_add(likes.min(u32::MAX as u64) as u32);
        if likes > *best || sample.preview.is_empty() {
            *best = likes;
            let prefix = &text[..text.floor_char_boundary(48.min(text.len()))];
            sample.preview = prefix
                .chars()
                .filter(|c| {
                    !c.is_control()
                        && !iris_api::is_bidi_control(*c)
                        && !matches!(c, '\u{2028}' | '\u{2029}')
                })
                .collect::<String>()
                .trim()
                .to_owned();
        }
    }
    bins.into_values().map(|(sample, _)| sample).collect()
}

#[cfg(test)]
mod tests {
    use super::{PageBuilder, SourceEntryBuilder, StreamBuilder, source_error};
    use iris_api::{
        SourceEntryKind, SourceErrorKind,
        v2::{ErrorCode, HostCommand, Id, stream::StreamContext},
    };

    #[test]
    fn activity_groups_counts_and_clips_preview_on_utf8_boundaries() {
        let samples = super::audience_activity(
            128.,
            [(502, 2, "a"), (389, 9, "最高赞"), (128000, 1, "ignored")],
        );
        assert_eq!(samples.len(), 1);
        assert_eq!((samples[0].count, samples[0].likes), (2, 11));
        assert_eq!(samples[0].preview, "最高赞");
        let long = "弹幕".repeat(80);
        let full = super::audience_activity(
            128.,
            (0..128000).step_by(100).map(|i| (i, 0, long.as_str())),
        );
        assert_eq!(full.len(), 128);
        assert!(full.iter().all(|v| v.preview.len() <= 48));
    }

    #[test]
    fn audience_activity_strips_bidi_and_line_separator_controls() {
        let forbidden = [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{FEFF}', '\u{2028}',
            '\u{2029}', '\n', '\r', '\x07',
        ];
        for ch in forbidden {
            let text = format!("剧透{ch}OK");
            let samples = super::audience_activity(128., [(100, 5, text.as_str())]);
            assert_eq!(samples.len(), 1);
            assert_eq!(
                samples[0].preview, "剧透OK",
                "expected U+{:04X} to be stripped",
                ch as u32
            );
            assert!(iris_api::validate_single_line(&samples[0].preview, 96).is_ok());
        }

        // Bidi-only comment strips to empty so a clean comment in the same bin can populate preview.
        let fallback = super::audience_activity(
            128.,
            [(100, 10, " \u{202E}\u{FEFF} "), (200, 1, "干净弹幕")],
        );
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].preview, "干净弹幕");
        assert!(iris_api::validate_single_line(&fallback[0].preview, 96).is_ok());
    }

    #[test]
    fn page_builder_enforces_entry_cap_and_json_byte_budget() {
        let entries = (0..10).map(|i| {
            SourceEntryBuilder::media(
                format!("/ep{i}.mp4"),
                format!("Episode {i}"),
                SourceEntryKind::Video,
            )
            .size(1024)
            .build()
        });
        let page = PageBuilder::new("nas", "Root")
            .max_entries(4)
            .push_paged(entries, 0, |next| format!("cursor:{next}"))
            .unwrap()
            .build();
        assert_eq!(page.entries.len(), 4);
        assert_eq!(page.next_page.as_deref(), Some("cursor:4"));

        // Tight byte budget stops before overflowing and rejects an oversized first entry.
        let huge = SourceEntryBuilder::folder("/huge", "x".repeat(512)).build();
        let err = PageBuilder::new("nas", "Root")
            .byte_budget(64)
            .push_paged([huge], 0, |_| "next".into())
            .err();
        assert_eq!(err, Some(ErrorCode::QuotaExceeded));

        // [UI-9] Page envelope (folder_id + parent_id + breadcrumbs) counts toward byte_budget.
        let deep_folder = format!("/{}", "segment".repeat(60));
        let make_builder = |budget| {
            let mut b = PageBuilder::new("nas", "Deep")
                .folder_id(Some(deep_folder.clone()))
                .parent_id(Some("/parent".into()))
                .byte_budget(budget);
            for i in 0..4 {
                b = b.breadcrumb(Some(format!("{deep_folder}/{i}")), format!("dir-{i}"));
            }
            b
        };
        // Envelope (~2.4 KiB) exceeds a 2048B budget -> first entry is rejected cleanly.
        let tiny_entry =
            SourceEntryBuilder::media("/ep0.mp4", "Episode 0", SourceEntryKind::Video).build();
        assert_eq!(
            make_builder(2048)
                .push_paged([tiny_entry], 0, |_| "next".into())
                .err(),
            Some(ErrorCode::QuotaExceeded)
        );
        // With a 3072B budget, entries fill only the remaining headroom after envelope overhead.
        let mut builder = make_builder(3072);
        let mut pushed = 0usize;
        for i in 0..20 {
            let entry = SourceEntryBuilder::media(
                format!("/ep{i}.mp4"),
                format!("Episode {i}"),
                SourceEntryKind::Video,
            )
            .build();
            if builder.try_push(entry).unwrap() {
                pushed += 1;
            } else {
                break;
            }
        }
        let page = builder.build();
        let encoded_len = serde_json::to_vec(&page).unwrap().len();
        assert!(
            pushed > 0 && pushed < 20,
            "envelope overhead should cap entries before 20 (pushed={pushed}, len={encoded_len})"
        );
        assert!(
            encoded_len <= 3072,
            "full serialized SourcePage ({encoded_len}B) must not exceed byte_budget (3072B)"
        );
    }

    #[test]
    fn paged_replies_reserve_the_actual_escaped_cursor_and_command() {
        let row = SourceEntryBuilder::media("one", "Track", SourceEntryKind::Audio)
            .playback_id("shared")
            .build();
        let page = || {
            PageBuilder::new("album", "Album")
                .revision("stable")
                .max_entries(2)
        };
        let without_cursor = page()
            .push_paged([row.clone(), row.clone()], 0, |_| unreachable!())
            .unwrap()
            .into_command(Id(u64::MAX));
        let limit = super::reply_len(without_cursor).unwrap();
        let cursor = |n| format!("{n}{}", "\"".repeat(32));
        let limited = page()
            .byte_budget(limit)
            .push_paged([row.clone(), row.clone(), row.clone()], 17, cursor)
            .unwrap();
        assert_eq!(limited.len(), 1);
        assert_eq!(limited.page.next_page, Some(cursor(18)));
        assert!(super::reply_len(limited.into_command(Id(u64::MAX))).unwrap() <= limit);
        assert_eq!(
            page()
                .byte_budget(limit)
                .push_paged([row.clone(), row.clone(), row], 17, |_| "x".repeat(limit))
                .err(),
            Some(ErrorCode::QuotaExceeded)
        );
    }

    #[test]
    fn queue_batches_fit_individual_replies_and_preserve_next_up_order() {
        use crate::ui::playback::queue_add_batches;
        use iris_api::v2::MESSAGE_LIMIT;
        let item = |n: usize, len: usize| {
            SourceEntryBuilder::media(n.to_string(), "曲".repeat(len), SourceEntryKind::Audio)
                .build()
                .as_playlist_entry("album")
        };
        for (play_next, len) in [(false, 8), (true, 300)] {
            let mut commands =
                queue_add_batches((0..479).map(|n| item(n, len)), play_next).unwrap();
            assert!(commands.len() >= 3);
            if play_next {
                commands.reverse();
            }
            let mut seen = 0;
            for cmd in commands {
                assert!(super::reply_len(cmd.clone()).unwrap() <= MESSAGE_LIMIT);
                let HostCommand::QueueAdd { items, .. } = cmd else {
                    unreachable!()
                };
                assert!((1..=200).contains(&items.len()));
                for entry in items {
                    assert_eq!(entry.entry_id, seen.to_string());
                    seen += 1;
                }
            }
            assert_eq!(seen, 479);
        }
        assert_eq!(
            queue_add_batches([item(0, MESSAGE_LIMIT)], false).err(),
            Some(ErrorCode::QuotaExceeded)
        );
    }

    #[test]
    fn stream_budget_includes_reply_and_occurrence_and_rolls_back_on_overflow() {
        use iris_api::v2::source::{MediaDetails, PlaybackStart};
        let details = MediaDetails {
            creator: Some("歌手".into()),
            ..Default::default()
        };
        let entry = SourceEntryBuilder::media("row", "Track", SourceEntryKind::Audio)
            .details(details.clone())
            .playback_id("song")
            .build()
            .as_playlist_entry("src");
        let stream = || {
            StreamBuilder::direct_http(iris_api::RemoteResource {
                url: "https://example.org/song".into(),
                headers: Vec::new(),
                origin_grant: None,
            })
            .details(details.clone())
            .playlist_index(0)
            .default_start(PlaybackStart::Beginning)
        };
        let mut full = stream();
        assert!(
            full.try_push_playlist_entry(entry.clone(), usize::MAX)
                .unwrap()
        );
        let limit = super::reply_len(full.into_command(Id(u64::MAX))).unwrap();
        let mut checked = stream();
        assert!(
            !checked
                .try_push_playlist_entry(entry.clone(), limit - 1)
                .unwrap()
        );
        assert!(checked.try_push_playlist_entry(entry, limit).unwrap());
        let media = checked.build();
        assert_eq!(media.playlist.len(), 1);
        assert_eq!(media.playlist[0].entry_id, "song");
        assert_eq!(media.playlist[0].details, Some(details));
        assert_eq!(media.playlist_index, Some(0));
        assert_eq!(media.default_start, Some(PlaybackStart::Beginning));
    }

    #[test]
    fn stream_builder_constructs_random_access_command() {
        let cmd = StreamBuilder::random_access(
            "tone",
            Some(48044),
            StreamContext {
                version: Id(1),
                blob: Id(7),
                origin_grants: Vec::new(),
                transports: Vec::new(),
                expires_unix_ms: None,
            },
        )
        .source_entry("audio", "tone")
        .title("Test Audio")
        .kind(SourceEntryKind::Audio)
        .into_command(Id(9));
        assert!(matches!(
            cmd,
            HostCommand::ResolveStream {
                request_id: Id(9),
                ..
            }
        ));

        let rich_entry = SourceEntryBuilder::folder("/season1", "Season 1")
            .badge("4K")
            .description("Complete season")
            .watched_ratio(0.75)
            .action("copy", "Copy Link", Some("link".into()))
            .playable_folder(true)
            .build();
        assert_eq!(rich_entry.badge.as_deref(), Some("4K"));
        assert_eq!(rich_entry.description.as_deref(), Some("Complete season"));
        assert_eq!(rich_entry.watched_ratio, Some(0.75));
        assert_eq!(rich_entry.actions.len(), 1);
        assert!(rich_entry.playable_folder);

        let page = PageBuilder::new("bili", "Season 1")
            .breadcrumb(None, "Root")
            .breadcrumb(Some("/season1".into()), "Season 1")
            .build();
        assert_eq!(page.breadcrumbs.len(), 2);

        let direct = StreamBuilder::direct_http(iris_api::RemoteResource {
            url: "https://cdn1.example/v.mp4".into(),
            headers: Vec::new(),
            origin_grant: None,
        })
        .fallback_url(iris_api::RemoteResource {
            url: "https://cdn2.example/v.mp4".into(),
            headers: Vec::new(),
            origin_grant: None,
        })
        .byte_identity(iris_api::v2::stream::ByteIdentity {
            size: iris_api::v2::WireU64(65536),
            chunk_bytes: 65536,
            hashes: Id(11),
        })
        .start_position(30.0)
        .chapters(vec![iris_api::v2::enhance::Chapter {
            start_ms: iris_api::v2::WireU64(0),
            title: "Intro".into(),
        }])
        .build();
        assert_eq!(direct.start_position_secs, Some(30.0));
        assert_eq!(direct.chapters.len(), 1);
        assert!(matches!(
            direct.stream.source,
            iris_api::v2::stream::StreamSource::DirectHttp {
                ref fallback_urls,
                identity: Some(iris_api::v2::stream::ByteIdentity {
                    size: iris_api::v2::WireU64(65536),
                    chunk_bytes: 65536,
                    hashes: Id(11),
                }),
                ..
            } if fallback_urls.len() == 1
        ));

        let err_cmd = source_error(
            Id(12),
            "Invalid password",
            SourceErrorKind::Auth,
            Some("password".into()),
        );
        assert!(matches!(
            err_cmd,
            HostCommand::SourceError {
                request_id: Id(12),
                kind: SourceErrorKind::Auth,
                focus_field: Some(ref field),
                ..
            } if field == "password"
        ));

        let summaries_cmd = super::SourceSummariesBuilder::new("nas")
            .folder_id(Some("/movies".into()))
            .entry("m1", "Movie 1", Some("film".into()))
            .entry("m2", "Movie 2", None)
            .into_command();
        assert!(matches!(
            summaries_cmd,
            HostCommand::PublishSourceSummaries {
                ref source_id,
                folder_id: Some(ref folder),
                ref entries,
            } if source_id == "nas" && folder == "/movies" && entries.len() == 2
        ));
    }
}
