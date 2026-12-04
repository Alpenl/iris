//! Source directory pagination (with automatic ABI byte-budget enforcement) and
//! stream resolution builders for `MediaSource` / `UrlResolver` plugins.

use iris_api::{
    RemoteResource, SourceEntryKind, StreamVariant,
    v2::{
        ErrorCode, HostCommand, Id, WireU64,
        source::{PlaylistEntry, ResolvedMedia, SourceEntry, SourceFilter, SourcePage},
        stream::{Attachment, ManifestFormat, StreamContext, StreamSource, StreamSpec},
    },
};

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
                id: id.into(),
                name: name.into(),
                kind,
                size: None,
                modified_secs: None,
                duration: None,
                subtitle: None,
                variants: Vec::new(),
                thumbnail: None,
            },
        }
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

    pub fn build(self) -> SourceEntry {
        self.entry
    }
}

/// Builder for [`SourcePage`] with automatic JSON byte-budget and entry-count
/// capping to guarantee replies fit inside the 64 KiB ABI v2 message limit.
pub struct PageBuilder {
    page: SourcePage,
    bytes: usize,
    byte_budget: usize,
    max_entries: usize,
}

impl PageBuilder {
    pub fn new(source_id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            page: SourcePage {
                source_id: source_id.into(),
                folder_id: None,
                parent_id: None,
                title: title.into(),
                entries: Vec::new(),
                next_page: None,
                authenticated: true,
                auth_hint: None,
                filters: Vec::new(),
            },
            bytes: 0,
            byte_budget: DEFAULT_PAGE_JSON_BUDGET,
            max_entries: DEFAULT_PAGE_ENTRY_LIMIT,
        }
    }

    pub fn folder_id(mut self, folder_id: Option<String>) -> Self {
        self.page.folder_id = folder_id;
        self
    }

    pub fn parent_id(mut self, parent_id: Option<String>) -> Self {
        self.page.parent_id = parent_id;
        self
    }

    pub fn next_page(mut self, cursor: Option<String>) -> Self {
        self.page.next_page = cursor;
        self
    }

    pub fn authenticated(mut self, authenticated: bool, auth_hint: Option<String>) -> Self {
        self.page.authenticated = authenticated;
        self.page.auth_hint = auth_hint;
        self
    }

    pub fn filter(mut self, filter: SourceFilter) -> Self {
        self.page.filters.push(filter);
        self
    }

    pub fn max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }

    pub fn byte_budget(mut self, byte_budget: usize) -> Self {
        self.byte_budget = byte_budget;
        self
    }

    pub fn len(&self) -> usize {
        self.page.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.page.entries.is_empty()
    }

    /// Push `entry` if both the entry-count cap and JSON byte budget allow it.
    /// Returns `Ok(false)` when adding `entry` would exceed either limit.
    pub fn try_push(&mut self, entry: SourceEntry) -> Result<bool, ErrorCode> {
        if self.page.entries.len() >= self.max_entries {
            return Ok(false);
        }
        let len = serde_json::to_vec(&entry)
            .map_err(|_| ErrorCode::Internal)?
            .len();
        if self.bytes + len > self.byte_budget {
            return Ok(false);
        }
        self.bytes += len + 1;
        self.page.entries.push(entry);
        Ok(true)
    }

    /// Fill entries starting at logical `offset`, setting `next_page` via
    /// `next_cursor(next_offset)` if additional entries remain. Returns
    /// `Err(ErrorCode::QuotaExceeded)` if a single entry alone exceeds the budget.
    pub fn push_paged(
        mut self,
        entries: impl IntoIterator<Item = SourceEntry>,
        offset: usize,
        next_cursor: impl FnOnce(usize) -> String,
    ) -> Result<Self, ErrorCode> {
        let mut more = false;
        for entry in entries {
            if !self.try_push(entry)? {
                more = true;
                break;
            }
        }
        if more && self.page.entries.is_empty() {
            return Err(ErrorCode::QuotaExceeded);
        }
        if more {
            self.page.next_page = Some(next_cursor(offset + self.page.entries.len()));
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

    /// Append a subtitle attachment only if the encoded [`ResolvedMedia`] stays
    /// within `max_json_bytes`.
    pub fn try_push_subtitle(
        &mut self,
        sub: Attachment,
        max_json_bytes: usize,
    ) -> Result<bool, ErrorCode> {
        self.media.stream.subtitles.push(sub);
        if serde_json::to_vec(&self.media)
            .map_err(|_| ErrorCode::Internal)?
            .len()
            > max_json_bytes
        {
            self.media.stream.subtitles.pop();
            return Ok(false);
        }
        Ok(true)
    }

    /// Append a [`PlaylistEntry`] only if the encoded [`ResolvedMedia`] stays
    /// within `max_json_bytes`.
    pub fn try_push_playlist_entry(
        &mut self,
        entry: PlaylistEntry,
        max_json_bytes: usize,
    ) -> Result<bool, ErrorCode> {
        self.media.playlist.push(entry);
        if serde_json::to_vec(&self.media)
            .map_err(|_| ErrorCode::Internal)?
            .len()
            > max_json_bytes
        {
            self.media.playlist.pop();
            return Ok(false);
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

#[cfg(test)]
mod tests {
    use super::{PageBuilder, SourceEntryBuilder, StreamBuilder};
    use iris_api::{
        SourceEntryKind,
        v2::{ErrorCode, HostCommand, Id, stream::StreamContext},
    };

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
    }
}
