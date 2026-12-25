use super::super::{
    media::Kind,
    modal,
    protocol::{self, WebDavConnection, WebDavEntry, WebDavFolder, WebDavListResult},
};
use iris_plugin_sdk::{
    api::{
        RemoteResource, SourceEntryKind,
        v2::{
            ErrorCode, HostCommand, Id,
            source::{BreadcrumbItem, PlaylistEntry, SourceEntry},
            stream::Attachment,
        },
    },
    source::{PageBuilder, SourceEntryBuilder, StreamBuilder},
};
use std::rc::Rc;

const MAX_BREADCRUMBS: usize = 16;
const MAX_BREADCRUMB_JSON_BYTES: usize = 16 * 1024;

pub(crate) struct Cache {
    pub conn: WebDavConnection,
    pub listing: Rc<WebDavListResult>,
    serial: Id,
    query: Option<String>,
    folder_id: Option<String>,
}
impl Cache {
    pub fn new(
        conn: WebDavConnection,
        listing: Rc<WebDavListResult>,
        serial: Id,
        query: Option<String>,
        folder_id: Option<String>,
    ) -> Result<Self, ErrorCode> {
        let bytes = listing
            .subfolders
            .iter()
            .map(|e| e.path.len() + e.name.len() + 128)
            .sum::<usize>()
            + listing
                .entries
                .iter()
                .map(|e| e.path.len() + e.name.len() + 128)
                .sum::<usize>()
            + listing
                .subtitles
                .iter()
                .map(|e| e.path.len() + e.name.len() + 128)
                .sum::<usize>();
        if bytes > 8 * 1024 * 1024 {
            return Err(ErrorCode::QuotaExceeded);
        }
        Ok(Self {
            conn,
            listing,
            serial,
            query,
            folder_id,
        })
    }
    pub fn page(
        &self,
        request: Id,
        source: &str,
        folder_id: Option<&str>,
        query: Option<&str>,
        cursor: &str,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let path = protocol::normalize_dav_path(folder_id.unwrap_or("/"));
        if source != self.conn.id
            || path != self.listing.path
            || query != self.query.as_deref()
            || folder_id != self.folder_id.as_deref()
        {
            return Err(ErrorCode::StaleHandle);
        }
        let (serial, offset) = cursor.split_once(':').ok_or(ErrorCode::InvalidArgument)?;
        if serial.parse::<u64>().ok() != Some(self.serial.0) {
            return Err(ErrorCode::StaleHandle);
        }
        let offset = offset
            .parse::<usize>()
            .map_err(|_| ErrorCode::InvalidArgument)?;
        if offset == 0 {
            return Err(ErrorCode::InvalidArgument);
        }
        self.page_at(request, folder_id, offset)
    }
    pub fn first_page(
        &self,
        request: Id,
        folder_id: Option<&str>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        self.page_at(request, folder_id, 0)
    }
    fn page_at(
        &self,
        request: Id,
        folder_id: Option<&str>,
        offset: usize,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        enum PageItem<'a> {
            Folder(&'a WebDavFolder),
            Entry(&'a WebDavEntry),
        }
        impl PageItem<'_> {
            fn name(&self) -> &str {
                match self {
                    Self::Folder(f) => &f.name,
                    Self::Entry(e) => &e.name,
                }
            }
            fn into_source_entry(self) -> SourceEntry {
                match self {
                    Self::Folder(f) => SourceEntryBuilder::folder(&f.path, &f.name)
                        .modified_secs_nonzero(f.modified_secs)
                        .build(),
                    Self::Entry(e) => SourceEntryBuilder::media(&e.path, &e.name, kind(e.kind))
                        .size(e.size)
                        .modified_secs_nonzero(e.modified_secs)
                        .build(),
                }
            }
        }
        let query = self.query.as_deref().unwrap_or("").trim().to_lowercase();
        let mut items = self
            .listing
            .subfolders
            .iter()
            .map(PageItem::Folder)
            .chain(self.listing.entries.iter().map(PageItem::Entry))
            .filter(|item| query.is_empty() || item.name().to_lowercase().contains(&query));
        for _ in 0..offset {
            items.next().ok_or(ErrorCode::StaleHandle)?;
        }
        let title = if self.listing.path == "/" {
            modal::display_name(&self.conn)
        } else {
            let seg = self
                .listing
                .path
                .rsplit('/')
                .next()
                .map(|s| modal::clean_descriptor_text(s, 256))
                .filter(|s| !s.trim().is_empty());
            seg.unwrap_or_else(|| modal::display_name(&self.conn))
        };
        let serial = self.serial.0;
        let mut page = PageBuilder::new(&self.conn.id, title)
            // The host binds replies to the exact requested identity. None and
            // Some("/") share a DAV path, but remain distinct browse targets.
            .folder_id(folder_id.map(str::to_owned))
            .parent_id(self.listing.parent_path.clone());
        if self.listing.path != "/" {
            let mut acc = String::new();
            let mut crumbs = Vec::new();
            for seg in self.listing.path.split('/').filter(|s| !s.is_empty()) {
                acc.push('/');
                acc.push_str(seg);
                let label = modal::clean_descriptor_text(seg, 256);
                if acc.len() <= 4096 && !label.trim().is_empty() {
                    crumbs.push(BreadcrumbItem {
                        folder_id: Some(acc.clone()),
                        label,
                    });
                }
            }
            if crumbs.len() > MAX_BREADCRUMBS {
                crumbs.drain(..crumbs.len() - MAX_BREADCRUMBS);
            }
            let mut keep_bytes = 0usize;
            let mut keep_start = crumbs.len();
            while keep_start > 0 {
                let item = &crumbs[keep_start - 1];
                let item_bytes = serde_json::to_vec(item)
                    .map(|v| v.len() + 1)
                    .unwrap_or(usize::MAX);
                if keep_bytes.saturating_add(item_bytes) > MAX_BREADCRUMB_JSON_BYTES {
                    break;
                }
                keep_bytes = keep_bytes.saturating_add(item_bytes);
                keep_start -= 1;
            }
            if keep_start > 0 {
                crumbs.drain(..keep_start);
            }
            page = page.breadcrumbs(crumbs);
        }
        let page = page.push_paged(items.map(PageItem::into_source_entry), offset, |next| {
            format!("{serial}:{next}")
        })?;
        Ok(vec![page.into_command(request)])
    }
    pub fn resolve(
        &self,
        request: Id,
        entry: &str,
        headers: &[(String, String)],
        grant: Option<Id>,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let found = self
            .listing
            .entries
            .iter()
            .find(|e| e.path == entry)
            .ok_or(ErrorCode::InvalidArgument)?;
        let resource = |path: &str| -> Result<RemoteResource, ErrorCode> {
            Ok(RemoteResource {
                url: self
                    .conn
                    .build_url(path, false)
                    .map_err(|_| ErrorCode::InvalidArgument)?
                    .into(),
                headers: headers.to_vec(),
                origin_grant: grant,
            })
        };
        let mut stream = StreamBuilder::direct_http(resource(entry)?)
            .source_entry(&self.conn.id, entry)
            .title(&found.name)
            .kind(kind(found.kind));
        if found.kind == Kind::Video {
            for (i, sub) in self
                .listing
                .matching_subtitles(&found.name)
                .into_iter()
                .take(16)
                .enumerate()
            {
                let attachment = Attachment {
                    id: format!("subtitle-{i}"),
                    label: modal::clean_descriptor_text(&sub.name, 256),
                    lang: None,
                    resource: resource(&sub.path)?,
                    default: i == 0,
                };
                if !stream.try_push_subtitle(attachment, 48 * 1024)? {
                    break;
                }
            }
        }
        // A bounded contiguous playlist includes the selected item and nearby
        // siblings. Larger directories remain available through source paging.
        let siblings: Vec<_> = self
            .listing
            .entries
            .iter()
            .filter(|e| e.kind == found.kind)
            .collect();
        let index = siblings
            .iter()
            .position(|e| e.path == entry)
            .ok_or(ErrorCode::Internal)?;
        let start = index.saturating_sub(16);
        // Deep paths can fill the reply before 16 preceding rows fit. Budget
        // the selected row first, then its nearest neighbors in this window.
        let mut positions: Vec<_> = (start..siblings.len()).take(64).collect();
        positions.sort_unstable_by_key(|&i| (i.abs_diff(index), i < index));
        for &i in &positions {
            let item = siblings[i];
            let entry = PlaylistEntry {
                details: None,
                variants: Vec::new(),
                source_id: self.conn.id.clone(),
                entry_id: item.path.clone(),
                title: item.name.clone(),
                kind: Some(kind(item.kind)),
                duration: None,
                subtitle: None,
            };
            if !stream.try_push_playlist_entry(entry, 56 * 1024)? {
                break;
            }
        }
        // Restore directory order without changing the encoded reply size.
        let mut media = stream.build();
        let mut rows: Vec<_> = positions.into_iter().zip(media.playlist).collect();
        rows.sort_unstable_by_key(|(i, _)| *i);
        media.playlist = rows.into_iter().map(|(_, row)| row).collect();
        Ok(vec![HostCommand::ResolveStream {
            request_id: request,
            media: Box::new(media),
        }])
    }
}
fn kind(value: Kind) -> SourceEntryKind {
    match value {
        Kind::Video => SourceEntryKind::Video,
        Kind::Photo => SourceEntryKind::Photo,
        Kind::Audio => SourceEntryKind::Audio,
    }
}
