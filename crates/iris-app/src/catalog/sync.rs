//! Catalog row rebuilding, filtering, sorting, monotonic local-refresh & favorite
//! scan fencing, filmstrip window prioritization, and header/counter projections.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use iris_core::archive::{self, ArchiveDirectory, ArchiveError};
use iris_core::catalog::{
    CatalogItem, CatalogItemKind, LocalDirectory, MediaFilter, sort_catalog_items_with_order,
};
use iris_core::library::{self, FolderEntry, Kind, ScanResult, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_core::player::PreparedDirectory;
use iris_plugin_host::catalog_item_from_source_entry;

use super::{CatalogController, DirRow, FilteredItems, PhotoFilter, PlaySourceOrigin, StepAction};
use crate::playback::SessionPort;
use crate::plugins::{ActiveSource, PluginController};
use crate::text_match::CaseInsensitiveNeedle;

#[derive(Clone, Copy, Debug)]
pub(super) struct CatalogItemSlot {
    pub(super) row_index: usize,
    pub(super) playable_pos: Option<usize>,
    pub(super) photo_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BuiltSourceBase {
    Local(u64),
    Archive(u64),
    Plugin {
        plugin_id: String,
        source_id: String,
        pages_rev: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BuiltSourceKey {
    pub(super) base: BuiltSourceBase,
    pub(super) sort: Option<(SortBy, SortOrder)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BuiltRowsKey {
    pub(super) source_key: BuiltSourceKey,
    pub(super) filter: MediaFilter,
    pub(super) photo_filter: PhotoFilter,
    pub(super) search_query: String,
    pub(super) has_up_row: bool,
    pub(super) up_parent: Option<String>,
    pub(super) load_more_folder: Option<String>,
    pub(super) load_more_token: Option<String>,
    pub(super) remote_search_matched: bool,
    pub(super) favorite_gen: u64,
    pub(super) favorite_items_len: usize,
}

/// Background favorite-URI metadata resolution job fenced by monotonic `generation`.
#[derive(Clone, Debug)]
pub struct FavoriteScanJob {
    generation: u64,
    uris: Vec<(MediaUri, Option<String>)>,
}

/// Completed favorite scan output paired with the originating `generation` token.
#[derive(Clone, Debug)]
pub struct CompletedFavoriteScan {
    pub generation: u64,
    pub items: Vec<CatalogItem>,
}

impl FavoriteScanJob {
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn run(self) -> CompletedFavoriteScan {
        let items = self.uris.into_iter().map(fav_uri_to_catalog_item).collect();
        CompletedFavoriteScan {
            generation: self.generation,
            items,
        }
    }
}

/// Completed background refresh output for either a local folder or an open archive.
#[derive(Debug)]
pub enum LocalRefreshOutcome {
    Local(ScanResult),
    Archive(Result<ArchiveDirectory, ArchiveError>),
}

/// Monotonic ticket for an asynchronous local/SMB folder or archive refresh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalRefreshTicket {
    pub generation: u64,
    pub folder: PathBuf,
    pub is_archive: bool,
}

/// Result of removing a trashed local photo from the active catalog, queue, and play source.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrashedPhotoOutcome {
    /// Adjacent photo URI to display next (the next item, or the previous item when the
    /// trashed photo was last), or `None` if no photos remain or the viewer already moved on.
    pub next_photo: Option<MediaUri>,
    /// True when the active `PlayQueue` was modified and must be persisted & broadcast.
    pub queue_changed: bool,
    /// True when local directory, favorites cache, or play source entries changed.
    pub catalog_changed: bool,
}

impl LocalRefreshTicket {
    pub fn run_scan(&self) -> LocalRefreshOutcome {
        if self.is_archive {
            LocalRefreshOutcome::Archive(archive::index_archive(&self.folder))
        } else {
            LocalRefreshOutcome::Local(library::scan_local_or_share(&self.folder))
        }
    }
}

/// Maps a persisted favorite `(MediaUri, optional recent_title)` into a [`CatalogItem`].
pub fn fav_uri_to_catalog_item((uri, known_title): (MediaUri, Option<String>)) -> CatalogItem {
    match &uri {
        MediaUri::Local(p) if p.is_dir() => CatalogItem::from_local_folder(&FolderEntry {
            name: uri.display_name(),
            path: p.clone(),
        }),
        MediaUri::Local(p) if archive::is_archive(p) => {
            CatalogItem::from_local_folder(&FolderEntry {
                name: uri.display_name(),
                path: p.clone(),
            })
        }
        MediaUri::Local(p) => {
            let fallback_kind = CatalogItemKind::Media(library::kind_of(p).unwrap_or(Kind::Video));
            library::entry_from_path(p.clone())
                .map(|e| CatalogItem::from_local_entry(&e))
                .unwrap_or_else(|| CatalogItem {
                    source_row: None,
                    unavailable: false,
                    name: uri.display_name(),
                    uri,
                    kind: fallback_kind,
                    subtitle: None,
                    size: 0,
                    modified_secs: 0,
                    duration: None,
                    is_live: false,
                    variants: Vec::new(),
                })
        }
        _ => {
            let fallback_name = uri.display_name();
            let name = known_title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| fallback_name.clone());
            let kind = CatalogItemKind::Media(
                library::kind_of(Path::new(&fallback_name))
                    .or_else(|| library::kind_of(Path::new(&name)))
                    .unwrap_or(Kind::Video),
            );
            CatalogItem {
                uri,
                source_row: None,
                unavailable: false,
                name,
                kind,
                subtitle: None,
                size: 0,
                modified_secs: 0,
                duration: None,
                is_live: false,
                variants: Vec::new(),
            }
        }
    }
}

fn is_catalog_name_asc_sorted(items: &[CatalogItem]) -> bool {
    let mut seen_media = false;
    let mut prev_name: Option<&str> = None;
    for item in items {
        if item.is_folder() {
            if seen_media {
                return false;
            }
        } else if !seen_media {
            seen_media = true;
            prev_name = None;
        }
        if let Some(prev) = prev_name
            && library::natural_cmp(prev, &item.name) == std::cmp::Ordering::Greater
        {
            return false;
        }
        prev_name = Some(&item.name);
    }
    true
}

/// Reverses a `natural_cmp`-sorted slice in-place while restoring original relative order
/// inside any adjacent `Ordering::Equal` runs so the output matches a stable opposite-order sort.
/// Returns `true` if any equal-name tie run was encountered.
fn reverse_name_partition_stable<T>(slice: &mut [T], mut name_of: impl FnMut(&T) -> &str) -> bool {
    if slice.len() <= 1 {
        return false;
    }
    slice.reverse();
    let mut had_ties = false;
    let mut i = 0;
    while i + 1 < slice.len() {
        if library::natural_cmp(name_of(&slice[i]), name_of(&slice[i + 1]))
            == std::cmp::Ordering::Equal
        {
            had_ties = true;
            let start = i;
            i += 2;
            while i < slice.len()
                && library::natural_cmp(name_of(&slice[start]), name_of(&slice[i]))
                    == std::cmp::Ordering::Equal
            {
                i += 1;
            }
            slice[start..i].reverse();
        } else {
            i += 1;
        }
    }
    had_ties
}

fn rows_key_matches_except_sort(prev: &BuiltRowsKey, next: &BuiltRowsKey) -> bool {
    prev.source_key.base == next.source_key.base
        && prev.filter == next.filter
        && prev.photo_filter == next.photo_filter
        && prev.search_query == next.search_query
        && prev.has_up_row == next.has_up_row
        && prev.up_parent == next.up_parent
        && prev.load_more_folder == next.load_more_folder
        && prev.load_more_token == next.load_more_token
        && prev.remote_search_matched == next.remote_search_matched
        && prev.favorite_gen == next.favorite_gen
        && prev.favorite_items_len == next.favorite_items_len
}

fn next_sort_mode(by: SortBy, order: SortOrder) -> (SortBy, SortOrder) {
    match (by, order) {
        (SortBy::Name, SortOrder::Asc) => (SortBy::Name, SortOrder::Desc),
        (SortBy::Name, SortOrder::Desc) => (SortBy::Modified, SortOrder::Desc),
        (SortBy::Modified, SortOrder::Desc) => (SortBy::Modified, SortOrder::Asc),
        (SortBy::Modified, SortOrder::Asc) => (SortBy::Size, SortOrder::Desc),
        (SortBy::Size, SortOrder::Desc) => (SortBy::Size, SortOrder::Asc),
        (SortBy::Size, SortOrder::Asc) => (SortBy::DateTaken, SortOrder::Desc),
        (SortBy::DateTaken, SortOrder::Desc) => (SortBy::DateTaken, SortOrder::Asc),
        (SortBy::DateTaken, SortOrder::Asc) => (SortBy::Name, SortOrder::Asc),
    }
}

impl CatalogController {
    /// Synchronizes favorite count and invalidates cached `favorite_items` when `Store::favorites()` changed.
    pub(super) fn sync_favorites_from_store(&mut self) -> bool {
        let favorites = self.store.favorites();
        self.cache.counts.favorite = favorites.len();
        if self.favorite_uris != favorites {
            self.favorite_uri_set = favorites.iter().cloned().collect();
            self.favorite_uris = favorites;
            self.favorite_items.clear();
            self.jobs.favorite_scan.invalidate();
            if self.filter == MediaFilter::FavoritesOnly {
                self.cache.built_rows_key = None;
            }
            return true;
        }
        false
    }

    fn current_source_key(&self, plugins: &PluginController) -> BuiltSourceKey {
        match &self.active_source {
            ActiveSource::Local => BuiltSourceKey {
                base: BuiltSourceBase::Local(self.cache.local_source_rev),
                sort: Some((self.sort_by, self.sort_order)),
            },
            ActiveSource::Archive => {
                let by = if self.sort_by == SortBy::DateTaken {
                    SortBy::Name
                } else {
                    self.sort_by
                };
                BuiltSourceKey {
                    base: BuiltSourceBase::Archive(self.cache.archive_source_rev),
                    sort: Some((by, self.sort_order)),
                }
            }
            ActiveSource::Plugin(view) => BuiltSourceKey {
                base: BuiltSourceBase::Plugin {
                    plugin_id: view.plugin_id.clone(),
                    source_id: view.source_id.clone(),
                    pages_rev: plugins.browse_pages_rev(),
                },
                sort: self.plugin_sort_override,
            },
        }
    }

    // A local queue can keep playing while the sidebar browses a plugin.
    // Queue marks cannot classify plugin entries or their parent folders.
    fn row_photo_filter(&self) -> PhotoFilter {
        if self.active_source.is_local()
            && !matches!(self.filter, MediaFilter::Video | MediaFilter::Audio)
        {
            self.photo_filter
        } else {
            PhotoFilter::default()
        }
    }

    fn shows_parent_row(&self, trimmed_query: &str, photo_filter: PhotoFilter) -> bool {
        trimmed_query.is_empty()
            && self.filter != MediaFilter::FavoritesOnly
            && !photo_filter.active()
    }

    fn current_play_source_origin(&self) -> Option<PlaySourceOrigin> {
        if self.filter == MediaFilter::FavoritesOnly {
            return Some(PlaySourceOrigin::Favorites);
        }
        match &self.active_source {
            ActiveSource::Local => self
                .local_dir
                .folder()
                .map(|p| PlaySourceOrigin::LocalFolder(p.to_path_buf())),
            ActiveSource::Archive => self
                .archive_dir
                .as_ref()
                .map(|dir| PlaySourceOrigin::Archive(dir.archive_path().to_path_buf())),
            ActiveSource::Plugin(ps) => Some(PlaySourceOrigin::PluginFolder {
                plugin_id: ps.plugin_id.clone(),
                source_id: ps.source_id.clone(),
                folder_id: ps.folder_id.clone(),
            }),
        }
    }

    /// Drops a captured `play_source` when it belongs to the currently active directory
    /// and the current item was excluded by the active directory filter/search.
    /// Leaves `play_source` intact when browsing a different folder or during queue cut-in.
    fn clear_stale_play_source_for_current_origin(&mut self) {
        if self.queue_return.is_some() {
            return;
        }
        let Some(origin) = self.current_play_source_origin() else {
            return;
        };
        if self
            .play_source
            .as_ref()
            .is_some_and(|src| src.origin.as_ref() == Some(&origin))
        {
            self.play_source = None;
            self.play_source_revision = self.play_source_revision.wrapping_add(1);
        }
    }

    fn current_rows_key(&self, source_key: BuiltSourceKey) -> BuiltRowsKey {
        let photo_filter = self.row_photo_filter();
        let trimmed = self.search_query.trim();
        let remote_search_matched = self.filter != MediaFilter::FavoritesOnly
            && !trimmed.is_empty()
            && matches!(
                &self.active_source,
                ActiveSource::Plugin(ps)
                    if ps.remote_search_query.as_deref() == Some(trimmed)
            );
        let (has_up_row, up_parent) = if self.shows_parent_row(trimmed, photo_filter) {
            match &self.active_source {
                ActiveSource::Local => (
                    self.local_dir.folder().and_then(Path::parent).is_some(),
                    None,
                ),
                ActiveSource::Archive => (
                    self.archive_dir
                        .as_ref()
                        .and_then(|dir| dir.archive_path().parent())
                        .is_some(),
                    None,
                ),
                ActiveSource::Plugin(ps) => {
                    let at_sub = ps.parent_id.is_some()
                        || ps
                            .folder_id
                            .as_deref()
                            .is_some_and(|f| !f.is_empty() && f != "/");
                    (at_sub, ps.parent_id.clone())
                }
            }
        } else {
            (false, None)
        };
        let (load_more_folder, load_more_token) = match &self.active_source {
            ActiveSource::Plugin(ps) if self.filter != MediaFilter::FavoritesOnly => {
                if let Some(np) = &ps.next_page {
                    (ps.folder_id.clone(), Some(np.clone()))
                } else {
                    (None, None)
                }
            }
            _ => (None, None),
        };
        BuiltRowsKey {
            source_key,
            filter: self.filter,
            photo_filter,
            search_query: self.search_query.clone(),
            has_up_row,
            up_parent,
            load_more_folder,
            load_more_token,
            remote_search_matched,
            favorite_gen: if self.filter == MediaFilter::FavoritesOnly {
                self.jobs.favorite_scan.generation()
            } else {
                0
            },
            favorite_items_len: if self.filter == MediaFilter::FavoritesOnly {
                self.favorite_items.len()
            } else {
                0
            },
        }
    }

    /// Lazily builds the URI -> slot index once per rebuilt row list so search keystrokes and
    /// sorts pay zero HashMap overhead while repeated `step` / `current_row_index` calls are O(1).
    pub(super) fn uri_slots(&self) -> &HashMap<MediaUri, CatalogItemSlot> {
        self.cache.uri_slots.get_or_init(|| {
            let items = self.items();
            let row_offset = usize::from(self.cache.up_row.is_some());
            let mut map: HashMap<MediaUri, CatalogItemSlot> = HashMap::with_capacity(items.len());
            let mut playable_pos = 0usize;
            let mut photo_index = 0usize;
            for (item_ix, item) in items.iter().enumerate() {
                let row_index = row_offset + item_ix;
                let (p_pos, ph_ix) = if item.is_playable() {
                    let pp = playable_pos;
                    playable_pos += 1;
                    let ph = if item.media_kind() == Some(Kind::Photo)
                        && (item.uri.as_local_path().is_some() || item.uri.is_archive())
                    {
                        let idx = photo_index;
                        photo_index += 1;
                        Some(idx)
                    } else {
                        None
                    };
                    (Some(pp), ph)
                } else {
                    (None, None)
                };
                map.entry(item.row_uri().clone())
                    .and_modify(|slot| {
                        if slot.playable_pos.is_none() {
                            slot.playable_pos = p_pos;
                        }
                        if slot.photo_index.is_none() {
                            slot.photo_index = ph_ix;
                        }
                    })
                    .or_insert(CatalogItemSlot {
                        row_index,
                        playable_pos: p_pos,
                        photo_index: ph_ix,
                    });
            }
            map
        })
    }

    /// Updates `current_playable_number` and `filmstrip_index` in O(1) without rebuilding rows.
    pub(super) fn sync_current_selection(&mut self, current_uri: Option<&MediaUri>) {
        let Some(cur) = current_uri else {
            self.cache.current_playable_number = None;
            self.cache.filmstrip_index = 0;
            return;
        };
        if let Some(&slot) = self.uri_slots().get(self.catalog_row_uri(cur)) {
            self.cache.current_playable_number = slot.playable_pos.map(|p| p + 1);
            self.cache.filmstrip_index = slot.photo_index.unwrap_or(0);
            if slot.playable_pos.is_some() {
                self.capture_play_source(cur);
            } else {
                self.clear_stale_play_source_for_current_origin();
            }
        } else {
            self.cache.current_playable_number = None;
            self.cache.filmstrip_index = 0;
            self.clear_stale_play_source_for_current_origin();
        }
    }

    /// Convenience wrapper rebuilding rows from a [`SessionPort`] reference.
    pub fn rebuild_rows_for_player<S: SessionPort>(
        &mut self,
        plugins: &PluginController,
        player: &S,
    ) {
        let current_uri = player.current_media_uri();
        let current_local = player.current();
        if self.photo_filter.active()
            && (player.kind() != Some(Kind::Photo)
                || current_local.is_none()
                || !player.may_share_current_identity()
                || !self.store.annotations_available())
        {
            self.photo_filter = PhotoFilter::default();
        }
        self.rebuild_rows(plugins, current_uri.as_ref(), current_local);
    }

    /// Rebuilds sorted source items, media counts, photo filmstrip paths, and filtered `DirRow`s.
    pub fn rebuild_rows(
        &mut self,
        plugins: &PluginController,
        current_uri: Option<&MediaUri>,
        current_local: Option<&Path>,
    ) {
        self.sync_favorites_from_store();
        if !self.active_source.is_local() && !self.is_queue_active(current_uri) {
            self.photo_filter = PhotoFilter::default();
        }

        let fallback_uri = current_uri
            .is_none()
            .then(|| current_local.map(|p| MediaUri::Local(p.to_path_buf())))
            .flatten();
        let effective_uri = current_uri.or(fallback_uri.as_ref());

        let next_source_key = self.current_source_key(plugins);
        let source_unchanged = self.cache.built_source_key.as_ref() == Some(&next_source_key);

        if !source_unchanged {
            self.jobs.capture_sort.reset();
            let can_resort_in_place = self.cache.built_source_base.as_ref()
                == Some(&next_source_key.base)
                && next_source_key.sort.is_some();
            if can_resort_in_place {
                if self.try_flip_name_sort_in_place(&next_source_key, effective_uri) {
                    return;
                }
                if let Some((by, order)) = next_source_key.sort {
                    sort_catalog_items_with_order(
                        Arc::make_mut(&mut self.cache.sorted_source_items).as_mut_slice(),
                        by,
                        order,
                    );
                    self.catalog_shuffle.clear();
                }
            } else {
                self.rebuild_sorted_source_items(plugins, next_source_key.sort);
            }
            self.cache.built_source_base = Some(next_source_key.base.clone());
            self.cache.built_source_key = Some(next_source_key.clone());
            self.cache.built_rows_key = None;
        }

        let next_rows_key = self.current_rows_key(next_source_key);
        if self.cache.built_rows_key.as_ref() == Some(&next_rows_key) {
            self.sync_current_selection(effective_uri);
            return;
        }
        self.filter_rows_with_key(effective_uri, Some(next_rows_key));
    }

    /// Fast O(n) in-place reversal when flipping `SortBy::Name` direction on unchanged source items.
    /// Returns `true` when rows and photo paths were updated in place without full re-filtering.
    fn try_flip_name_sort_in_place(
        &mut self,
        next_source_key: &BuiltSourceKey,
        effective_uri: Option<&MediaUri>,
    ) -> bool {
        let is_name_flip = matches!(
            (
                self.cache.built_source_key.as_ref().and_then(|k| k.sort),
                next_source_key.sort,
            ),
            (Some((SortBy::Name, old_ord)), Some((SortBy::Name, new_ord))) if old_ord != new_ord
        );
        if !is_name_flip {
            return false;
        }
        let source = Arc::make_mut(&mut self.cache.sorted_source_items);
        let split = source.partition_point(CatalogItem::is_folder);
        reverse_name_partition_stable(&mut source[..split], |item| &item.name);
        let source_media_ties =
            reverse_name_partition_stable(&mut source[split..], |item| &item.name);
        self.catalog_shuffle.clear();

        let next_rows_key = self.current_rows_key(next_source_key.clone());
        if self.filter == MediaFilter::FavoritesOnly
            || !self
                .cache
                .built_rows_key
                .as_ref()
                .is_some_and(|prev| rows_key_matches_except_sort(prev, &next_rows_key))
        {
            return false;
        }

        let (item_split, had_media_ties) = match &mut self.cache.filtered {
            FilteredItems::Source => (split, source_media_ties),
            FilteredItems::Owned(items) => {
                let s = items.partition_point(CatalogItem::is_folder);
                reverse_name_partition_stable(&mut items[..s], |it| it.name.as_str());
                let ties = reverse_name_partition_stable(&mut items[s..], |it| it.name.as_str());
                (s, ties)
            }
        };

        if let Some(rows) = self.cache.rows.get_mut() {
            let row_start = usize::from(self.cache.up_row.is_some());
            let row_end = rows.len() - usize::from(self.cache.load_more_row.is_some());
            let item_rows = &mut rows[row_start..row_end];
            fn row_item_name(row: &DirRow) -> &str {
                match row {
                    DirRow::Item(it) => it.name.as_str(),
                    _ => "",
                }
            }
            reverse_name_partition_stable(&mut item_rows[..item_split], row_item_name);
            reverse_name_partition_stable(&mut item_rows[item_split..], row_item_name);
        }

        let media_items: &[CatalogItem] = match &self.cache.filtered {
            FilteredItems::Source => &self.cache.sorted_source_items[item_split..],
            FilteredItems::Owned(items) => &items[item_split..],
        };
        if self.cache.playable_indices.len() != media_items.len() {
            self.cache.playable_indices.clear();
            for (offset, item) in media_items.iter().enumerate() {
                if item.is_playable() {
                    self.cache.playable_indices.push(item_split + offset);
                }
            }
            self.cache.playable_count = self.cache.playable_indices.len();
        }
        if !had_media_ties {
            self.cache.photo_uris.reverse();
        } else {
            self.rebuild_photo_uris_from_slice(item_split);
        }
        self.cache.invalidate_uri_slots();
        self.cache.built_source_base = Some(next_source_key.base.clone());
        self.cache.built_source_key = Some(next_source_key.clone());
        self.cache.built_rows_key = Some(next_rows_key);
        self.sync_current_selection(effective_uri);
        true
    }

    fn rebuild_photo_uris_from_slice(&mut self, row_split: usize) {
        self.cache.photo_uris.clear();
        let media_items: &[CatalogItem] = match &self.cache.filtered {
            FilteredItems::Source => &self.cache.sorted_source_items[row_split..],
            FilteredItems::Owned(items) => &items[row_split..],
        };
        for item in media_items {
            if item.is_playable()
                && item.media_kind() == Some(Kind::Photo)
                && (item.uri.as_local_path().is_some() || item.uri.is_archive())
            {
                self.cache.photo_uris.push(item.uri.clone());
            }
        }
    }

    fn rebuild_sorted_source_items(
        &mut self,
        plugins: &PluginController,
        sort: Option<(SortBy, SortOrder)>,
    ) {
        let (mut videos, mut audio, mut photos) = (0, 0, 0);
        let mut source_items: Vec<CatalogItem> = match &self.active_source {
            ActiveSource::Local => {
                let mut out = Vec::with_capacity(
                    self.local_dir.subfolders.len() + self.local_dir.entries.len(),
                );
                for folder in &self.local_dir.subfolders {
                    out.push(CatalogItem::from_local_folder(folder));
                }
                for entry in &self.local_dir.entries {
                    match entry.kind {
                        Kind::Video => videos += 1,
                        Kind::Audio => audio += 1,
                        Kind::Photo => photos += 1,
                    }
                    out.push(CatalogItem::from_local_entry(entry));
                }
                out
            }
            ActiveSource::Archive => match self.archive_dir.as_ref() {
                None => Vec::new(),
                Some(dir) => {
                    let mut out = Vec::with_capacity(dir.entries.len());
                    for entry in &dir.entries {
                        match entry.kind {
                            Kind::Video => videos += 1,
                            Kind::Audio => audio += 1,
                            Kind::Photo => photos += 1,
                        }
                        out.push(CatalogItem::from_archive_entry(dir.archive_path(), entry));
                    }
                    out
                }
            },
            ActiveSource::Plugin(view) => plugins
                .source_entries(&view.source_id)
                .map(|entry| {
                    let item =
                        catalog_item_from_source_entry(&view.plugin_id, &view.source_id, entry);
                    match item.media_kind() {
                        Some(Kind::Video) => videos += 1,
                        Some(Kind::Audio) => audio += 1,
                        Some(Kind::Photo) => photos += 1,
                        None => {}
                    }
                    item
                })
                .collect(),
        };
        if let Some((by, order)) = sort {
            let already_sorted = matches!(
                (by, order),
                (SortBy::Name, SortOrder::Asc) | (SortBy::DateTaken, _)
            ) && is_catalog_name_asc_sorted(&source_items);
            if !already_sorted {
                sort_catalog_items_with_order(&mut source_items, by, order);
            }
        }

        self.cache.counts.video = videos;
        self.cache.counts.audio = audio;
        self.cache.counts.photo = photos;
        self.cache.sorted_source_items = Arc::new(source_items);
        self.catalog_shuffle.clear();
    }

    /// Re-filters `rows`, `items`, `playable_count`, and `current_playable_number` using the
    /// active `filter` and `search_query`.
    pub fn filter_rows(&mut self, current_uri: Option<&MediaUri>) {
        let next_rows_key = self
            .cache
            .built_source_key
            .clone()
            .map(|sk| self.current_rows_key(sk));
        self.filter_rows_with_key(current_uri, next_rows_key);
    }

    fn filter_rows_with_key(
        &mut self,
        current_uri: Option<&MediaUri>,
        rows_key: Option<BuiltRowsKey>,
    ) {
        let photo_filter = self.row_photo_filter();
        let query = self.search_query.as_str();
        let trimmed = query.trim();
        let remote_search_matched = self.filter != MediaFilter::FavoritesOnly
            && !trimmed.is_empty()
            && matches!(
                &self.active_source,
                ActiveSource::Plugin(ps)
                    if ps.remote_search_query.as_deref() == Some(trimmed)
            );
        let effective_query = if remote_search_matched { "" } else { trimmed };
        let needle = CaseInsensitiveNeedle::new(effective_query);
        let has_query = !needle.is_empty();

        let use_source = self.filter == MediaFilter::All && !photo_filter.active() && !has_query;
        let raw_items: &[CatalogItem] = if self.filter == MediaFilter::FavoritesOnly {
            &self.favorite_items
        } else {
            self.cache.sorted_source_items.as_slice()
        };

        let est_cap = if has_query {
            (raw_items.len() / 8).max(16).min(raw_items.len())
        } else {
            raw_items.len()
        };
        let mut items = if use_source {
            Vec::new()
        } else {
            Vec::with_capacity(est_cap)
        };
        let up_row = if self.shows_parent_row(trimmed, photo_filter) {
            match &self.active_source {
                ActiveSource::Local => {
                    self.local_dir
                        .folder()
                        .and_then(Path::parent)
                        .map(|parent| DirRow::Up {
                            parent_local: Some(parent.to_path_buf()),
                            parent_plugin: None,
                        })
                }
                ActiveSource::Archive => self
                    .archive_dir
                    .as_ref()
                    .and_then(|dir| dir.archive_path().parent())
                    .map(|parent| DirRow::Up {
                        parent_local: Some(parent.to_path_buf()),
                        parent_plugin: None,
                    }),
                ActiveSource::Plugin(ps) => {
                    let at_sub = ps.parent_id.is_some()
                        || ps
                            .folder_id
                            .as_deref()
                            .is_some_and(|f| !f.is_empty() && f != "/");
                    at_sub.then(|| DirRow::Up {
                        parent_local: None,
                        parent_plugin: Some((
                            ps.plugin_id.clone(),
                            ps.source_id.clone(),
                            ps.parent_id.clone(),
                        )),
                    })
                }
            }
        } else {
            None
        };

        let store = &self.store;
        let fav_set = &self.favorite_uri_set;
        let media_filter = self.filter;
        let current_row = current_uri.map(|uri| self.catalog_row_uri(uri));
        let mut playable_indices = Vec::with_capacity(est_cap);
        let mut current_playable_number = None;
        let photo_cap = if (self.active_source.is_local() || self.active_source.is_archive())
            && matches!(media_filter, MediaFilter::All | MediaFilter::Photo)
            && !has_query
            && !photo_filter.active()
        {
            self.cache.counts.photo
        } else {
            0
        };
        let mut photo_uris = Vec::with_capacity(photo_cap);
        let mut filmstrip_index = 0;

        if use_source {
            for (item_ix, item) in raw_items.iter().enumerate() {
                if item.is_playable() {
                    let p_ix = playable_indices.len();
                    playable_indices.push(item_ix);
                    if current_playable_number.is_none()
                        && current_uri == Some(&item.uri)
                        && current_row == Some(item.row_uri())
                    {
                        current_playable_number = Some(p_ix + 1);
                    }
                    if item.media_kind() == Some(Kind::Photo)
                        && (item.uri.as_local_path().is_some() || item.uri.is_archive())
                    {
                        let px = photo_uris.len();
                        if current_uri == Some(&item.uri) {
                            filmstrip_index = px;
                        }
                        photo_uris.push(item.uri.clone());
                    }
                }
            }
        } else {
            let mut scratch = String::new();
            for item in raw_items {
                if !media_filter.matches_item(item, |uri| fav_set.contains(uri))
                    || (photo_filter.active()
                        && (item.media_kind() != Some(Kind::Photo)
                            || !photo_filter.matches(&item.uri, store)))
                {
                    continue;
                }
                if has_query
                    && !needle.matches_with_scratch(&item.name, &mut scratch)
                    && !item
                        .subtitle
                        .as_deref()
                        .is_some_and(|sub| needle.matches_with_scratch(sub, &mut scratch))
                {
                    continue;
                }

                let item_ix = items.len();
                if item.is_playable() {
                    let p_ix = playable_indices.len();
                    playable_indices.push(item_ix);
                    if current_playable_number.is_none()
                        && current_uri == Some(&item.uri)
                        && current_row == Some(item.row_uri())
                    {
                        current_playable_number = Some(p_ix + 1);
                    }
                    if item.media_kind() == Some(Kind::Photo)
                        && (item.uri.as_local_path().is_some() || item.uri.is_archive())
                    {
                        let px = photo_uris.len();
                        if current_uri == Some(&item.uri) {
                            filmstrip_index = px;
                        }
                        photo_uris.push(item.uri.clone());
                    }
                }
                items.push(item.clone());
            }
        }

        let load_more_row = if let ActiveSource::Plugin(ps) = &self.active_source
            && let Some(np) = &ps.next_page
            && self.filter != MediaFilter::FavoritesOnly
        {
            Some(DirRow::LoadMore {
                plugin_id: ps.plugin_id.clone(),
                source_id: ps.source_id.clone(),
                folder_id: ps.folder_id.clone(),
                next_page: np.clone(),
            })
        } else {
            None
        };
        if !self.catalog_shuffle.is_empty() {
            let old_items = self.items();
            let new_items: &[CatalogItem] = if use_source {
                self.cache.sorted_source_items.as_slice()
            } else {
                items.as_slice()
            };
            let same_playables = self.cache.playable_indices.len() == playable_indices.len()
                && self
                    .cache
                    .playable_indices
                    .iter()
                    .zip(playable_indices.iter())
                    .all(|(&old_ix, &new_ix)| old_items[old_ix].uri == new_items[new_ix].uri);
            if !same_playables {
                self.catalog_shuffle.clear();
            }
        }
        self.cache.playable_count = playable_indices.len();
        self.cache.playable_indices = playable_indices;
        self.cache.invalidate_uri_slots();
        self.cache.filtered = if use_source {
            FilteredItems::Source
        } else {
            FilteredItems::Owned(items)
        };
        self.cache.current_playable_number = current_playable_number;
        self.cache.photo_uris = photo_uris;
        self.cache.filmstrip_index = filmstrip_index;
        self.cache.up_row = up_row;
        self.cache.load_more_row = load_more_row;
        self.cache.rows = OnceLock::new();
        self.cache.built_rows_key = rows_key;
        if let (Some(_), Some(cur)) = (self.cache.current_playable_number, current_uri) {
            self.capture_play_source(cur);
        } else if current_uri.is_some() {
            self.clear_stale_play_source_for_current_origin();
        }
    }

    /// Remembers the active view's playable list as the source `Next` follows, once the
    /// current item is found in it. Re-captures only when the list actually changed.
    fn capture_play_source(&mut self, current: &MediaUri) {
        // Opening a cut-in can refresh the browser (even onto the very same URI).
        // The interrupted playback list remains independent of that browser.
        if self.queue_return.is_some() {
            return;
        }
        let origin = self.current_play_source_origin();
        let cur_items = self.items();
        let same = self.play_source.as_ref().is_some_and(|src| {
            let slice = src.slice();
            src.origin == origin
                && src.positions.contains_key(self.catalog_row_uri(current))
                && slice.len() == self.cache.playable_indices.len()
                && slice
                    .iter()
                    .zip(&self.cache.playable_indices)
                    .all(|(a, &ix)| {
                        a.uri == cur_items[ix].uri && a.row_uri() == cur_items[ix].row_uri()
                    })
        });
        if same {
            return;
        }
        let contiguous_source_tail = matches!(self.cache.filtered, FilteredItems::Source)
            && self
                .cache
                .playable_indices
                .first()
                .copied()
                .is_some_and(|start| {
                    start + self.cache.playable_indices.len()
                        == self.cache.sorted_source_items.len()
                });
        let (items, offset) = if contiguous_source_tail {
            (
                Arc::clone(&self.cache.sorted_source_items),
                self.cache.playable_indices[0],
            )
        } else {
            (
                Arc::new(
                    self.cache
                        .playable_indices
                        .iter()
                        .map(|&ix| cur_items[ix].clone())
                        .collect(),
                ),
                0,
            )
        };
        let slice = &items[offset..];
        let mut positions = HashMap::with_capacity(slice.len());
        for (pos, item) in slice.iter().enumerate() {
            positions.entry(item.row_uri().clone()).or_insert(pos);
        }
        self.play_source_revision = self.play_source_revision.wrapping_add(1);
        let mut shuffle = self.catalog_shuffle.clone();
        shuffle.prepare(slice.len());
        self.play_source = Some(super::PlaySource {
            title: self.sidebar_header_title(),
            origin,
            items,
            offset,
            positions,
            shuffle,
            episode_grid: OnceLock::new(),
        });
    }

    pub fn set_filter(&mut self, filter: MediaFilter, current_uri: Option<&MediaUri>) {
        if !self.photo_filter.active()
            && self.filter == filter
            && self.cache.built_rows_key.is_some()
        {
            self.sync_current_selection(current_uri);
            return;
        }
        self.filter = filter;
        if self.active_source.is_local() || !self.is_queue_active(current_uri) {
            self.photo_filter = PhotoFilter::default();
        }
        self.filter_rows(current_uri);
    }

    pub fn set_search_query(&mut self, query: impl Into<String>, current_uri: Option<&MediaUri>) {
        let query = query.into();
        if self.search_query == query && self.cache.built_rows_key.is_some() {
            self.sync_current_selection(current_uri);
            return;
        }
        self.search_query = query;
        self.filter_rows(current_uri);
    }

    pub fn clear_search_query(&mut self, current_uri: Option<&MediaUri>) {
        if self.search_query.is_empty() && self.cache.built_rows_key.is_some() {
            self.sync_current_selection(current_uri);
            return;
        }
        self.search_query.clear();
        self.filter_rows(current_uri);
    }

    pub fn set_sort(
        &mut self,
        by: SortBy,
        order: SortOrder,
        plugins: &PluginController,
        current_uri: Option<&MediaUri>,
        current_local: Option<&Path>,
    ) {
        self.sort_by = by;
        self.sort_order = order;
        self.rebuild_rows(plugins, current_uri, current_local);
    }

    /// Cycles the active sort mode and rebuilds rows.
    ///
    /// Local photo folders add capture date after size. Plugins cycle through
    /// the six ordinary modes and back to native order without changing this preference.
    pub fn cycle_sort(
        &mut self,
        plugins: &PluginController,
        current_uri: Option<&MediaUri>,
        current_local: Option<&Path>,
    ) -> Option<(SortBy, SortOrder)> {
        if self.active_source.is_local() || self.active_source.is_archive() {
            let cur_by = if self.active_source.is_archive() && self.sort_by == SortBy::DateTaken {
                SortBy::Name
            } else {
                self.sort_by
            };
            let next = next_sort_mode(cur_by, self.sort_order);
            let (next_by, next_ord) = if next.0 == SortBy::DateTaken
                && (self.active_source.is_archive()
                    || self.cache.counts.photo == 0
                    || self.local_dir.folder().is_none()
                    || !matches!(self.filter, MediaFilter::All | MediaFilter::Photo))
            {
                (SortBy::Name, SortOrder::Asc)
            } else {
                next
            };
            self.set_sort(next_by, next_ord, plugins, current_uri, current_local);
            Some((next_by, next_ord))
        } else {
            let next = match self.plugin_sort_override {
                None => Some((SortBy::Name, SortOrder::Asc)),
                Some((SortBy::Size, SortOrder::Asc)) => None,
                Some((by, ord)) => Some(next_sort_mode(by, ord)),
            };
            self.plugin_sort_override = next;
            self.rebuild_rows(plugins, current_uri, current_local);
            next
        }
    }

    /// Installs either a scanned local folder or an indexed read-only archive.
    pub fn install_prepared_directory(&mut self, dir: PreparedDirectory) {
        match dir {
            PreparedDirectory::Local(dir) => self.install_local_directory(dir),
            PreparedDirectory::Archive(dir) => self.install_archive_directory(dir),
        }
    }

    /// Installs an indexed read-only [`ArchiveDirectory`] and switches `active_source` to
    /// [`ActiveSource::Archive`], bumping `dir_generation` to fence any in-flight refresh.
    pub fn install_archive_directory(&mut self, dir: impl Into<Arc<ArchiveDirectory>>) {
        let dir = dir.into();
        self.bump_dir_generation();
        self.plugin_sort_override = None;
        self.photo_filter = PhotoFilter::default();
        let unchanged = self.active_source.is_archive()
            && self
                .archive_dir
                .as_ref()
                .is_some_and(|existing| Arc::ptr_eq(existing, &dir) || *existing == dir);
        self.active_source = ActiveSource::Archive;
        if !unchanged {
            self.jobs.capture_sort.reset();
            self.archive_dir = Some(dir);
            self.cache.archive_source_rev = self.cache.archive_source_rev.wrapping_add(1);
            self.cache.built_rows_key = None;
        }
    }

    /// Installs a newly opened [`LocalDirectory`] and bumps `dir_generation` to invalidate any
    /// in-flight folder refresh scan (caller may follow with [`Self::rebuild_rows`]).
    pub fn install_local_directory(&mut self, dir: impl Into<Arc<LocalDirectory>>) {
        let dir = dir.into();
        self.bump_dir_generation();
        self.plugin_sort_override = None;
        let unchanged = self.active_source.is_local()
            && (Arc::ptr_eq(&self.local_dir, &dir) || self.local_dir == dir);
        self.active_source = ActiveSource::Local;
        if !unchanged {
            self.jobs.capture_sort.reset();
            self.local_dir = dir;
            self.cache.local_source_rev = self.cache.local_source_rev.wrapping_add(1);
            self.cache.built_rows_key = None;
        }
    }

    /// Installs a newly opened [`LocalDirectory`], bumping `dir_generation` to invalidate any
    /// in-flight folder refresh scan before rebuilding rows.
    pub fn set_local_directory(
        &mut self,
        dir: LocalDirectory,
        plugins: &PluginController,
        current_uri: Option<&MediaUri>,
        current_local: Option<&Path>,
    ) {
        self.install_local_directory(dir);
        self.rebuild_rows(plugins, current_uri, current_local);
    }

    /// Issues a monotonic [`LocalRefreshTicket`] if a local folder or archive is currently active.
    pub fn begin_local_directory_refresh(&mut self) -> Option<LocalRefreshTicket> {
        let (target, is_archive) = match self.active_source {
            ActiveSource::Local => (self.local_dir.folder()?.to_path_buf(), false),
            ActiveSource::Archive => (
                self.archive_dir.as_ref()?.archive_path().to_path_buf(),
                true,
            ),
            ActiveSource::Plugin(_) => return None,
        };
        let generation = self.jobs.local_refresh.start(target.clone());
        Some(LocalRefreshTicket {
            generation,
            folder: target,
            is_archive,
        })
    }

    /// Returns whether a local folder scan is still the current refresh request.
    ///
    /// A completed scan can be rejected because media loading started while it was in
    /// flight. The caller uses this state to release its UI task handle without
    /// accidentally clearing a newer refresh request.
    pub fn is_local_directory_refresh_in_flight(&self) -> bool {
        self.jobs.local_refresh.is_active()
    }

    /// Commits a completed background folder or archive scan if and only if its `ticket` still
    /// matches the current `dir_generation`, active path, and non-pending media state.
    /// Late/stale scans are silently discarded (`false`).
    pub fn finish_local_directory_refresh(
        &mut self,
        ticket: &LocalRefreshTicket,
        outcome: LocalRefreshOutcome,
        media_load_pending: bool,
        plugins: &PluginController,
        current_uri: Option<&MediaUri>,
        current_local: Option<&Path>,
    ) -> bool {
        // A matching scan has reached a terminal state even when media loading
        // fences its result. Release the request slot so a later refresh can start.
        let ticket_is_current = self
            .jobs
            .local_refresh
            .finish_if(ticket.generation, |folder| folder == &ticket.folder)
            .is_some();
        if media_load_pending || !ticket_is_current {
            return false;
        }
        match outcome {
            LocalRefreshOutcome::Local(scan) => {
                if !self.active_source.is_local()
                    || self.local_dir.folder() != Some(ticket.folder.as_path())
                {
                    return false;
                }
                self.local_dir = Arc::new(LocalDirectory {
                    folder: Some(ticket.folder.clone()),
                    entries: scan.entries,
                    subfolders: scan.subfolders,
                });
                self.cache.local_source_rev = self.cache.local_source_rev.wrapping_add(1);
                self.cache.built_rows_key = None;
                self.rebuild_rows(plugins, current_uri, current_local);
                true
            }
            LocalRefreshOutcome::Archive(Ok(dir)) => {
                if !self.active_source.is_archive()
                    || self.archive_dir.as_ref().map(|d| d.archive_path())
                        != Some(ticket.folder.as_path())
                {
                    return false;
                }
                self.archive_dir = Some(Arc::new(dir));
                self.cache.archive_source_rev = self.cache.archive_source_rev.wrapping_add(1);
                self.cache.built_rows_key = None;
                self.rebuild_rows(plugins, current_uri, current_local);
                true
            }
            LocalRefreshOutcome::Archive(Err(_)) => false,
        }
    }

    /// Prepares a background [`FavoriteScanJob`] when `FavoritesOnly` is active and uncached.
    pub fn begin_favorite_scan(&mut self) -> Option<FavoriteScanJob> {
        if self.filter != MediaFilter::FavoritesOnly
            || !self.favorite_items.is_empty()
            || self.favorite_uris.is_empty()
        {
            return None;
        }
        let generation = self.jobs.favorite_scan.start_at_current(())?;
        let uris = self
            .favorite_uris
            .iter()
            .map(|u| (u.clone(), self.store.recent_title(u).map(str::to_owned)))
            .collect();
        Some(FavoriteScanJob { generation, uris })
    }

    /// Accepts a completed favorite scan if its `generation` matches `favorite_scan_generation`.
    /// Stale results from superseded favorite sets are silently discarded (`false`).
    pub fn finish_favorite_scan(
        &mut self,
        completed: CompletedFavoriteScan,
        current_uri: Option<&MediaUri>,
    ) -> bool {
        if self
            .jobs
            .favorite_scan
            .finish_if(completed.generation, |_| true)
            .is_none()
        {
            return false;
        }
        self.favorite_items = completed.items;
        if self.filter == MediaFilter::FavoritesOnly {
            self.filter_rows(current_uri);
        }
        true
    }

    /// Returns the row index matching `current_uri` for scroll-to-current navigation in O(1).
    pub fn current_row_index(&self, current_uri: Option<&MediaUri>) -> Option<usize> {
        let cur = current_uri?;
        self.uri_slots()
            .get(self.catalog_row_uri(cur))
            .map(|slot| slot.row_index)
    }

    /// The visible photo index may lead the committed selection during key repeat.
    pub(crate) fn photo_index(&self, uri: &MediaUri) -> Option<usize> {
        let current = self.filmstrip_index();
        if self.cache.photo_uris.get(current) == Some(uri) {
            return Some(current);
        }
        self.uri_slots().get(uri)?.photo_index
    }

    /// Computes the adjacent photo URI to display after `uri` is moved to Trash:
    /// prefers the next photo in viewing order, falls back to the previous photo if `uri`
    /// was the last item (never wrapping), and returns `None` when no remaining photos exist.
    fn next_photo_after_trash(&self, uri: &MediaUri) -> Option<MediaUri> {
        if self.is_queue_active(Some(uri)) {
            let mut ordered: Vec<MediaUri> = Vec::new();
            let items = self.queue.items();
            let push_if_matching = |item: &iris_core::catalog::QueueItem,
                                    out: &mut Vec<MediaUri>| {
                if item.kind == Kind::Photo && self.photo_filter.matches(&item.uri, &self.store) {
                    out.push(item.uri.clone());
                }
            };
            if let Some(order) = self.queue.shuffle_order() {
                for &ix in order.iter() {
                    if let Some(item) = items.get(ix) {
                        push_if_matching(item, &mut ordered);
                    }
                }
            } else {
                for item in items {
                    push_if_matching(item, &mut ordered);
                }
            }
            let pos = ordered.iter().position(|u| u == uri)?;
            return if pos + 1 < ordered.len() {
                Some(ordered[pos + 1].clone())
            } else if pos > 0 {
                Some(ordered[pos - 1].clone())
            } else {
                None
            };
        }

        let photos = &self.cache.photo_uris;
        if let Some(pos) = self.photo_index(uri) {
            return if pos + 1 < photos.len() {
                Some(photos[pos + 1].clone())
            } else if pos > 0 {
                Some(photos[pos - 1].clone())
            } else {
                None
            };
        }

        // Photo was excluded by an active photo filter (e.g. hide_rejected): pick the first
        // surviving photo after its original sorted slot, else the last surviving photo before it.
        if self.photo_filter.active() && !photos.is_empty() {
            let source = if self.filter == MediaFilter::FavoritesOnly {
                self.favorite_items.as_slice()
            } else {
                self.cache.sorted_source_items.as_slice()
            };
            if let Some(anchor) = source.iter().position(|item| &item.uri == uri) {
                let slots = self.uri_slots();
                let next_ix = ((anchor + 1)..source.len())
                    .find_map(|i| slots.get(&source[i].uri)?.photo_index)
                    .or_else(|| {
                        (0..anchor)
                            .rev()
                            .find_map(|i| slots.get(&source[i].uri)?.photo_index)
                    });
                return next_ix.and_then(|ix| photos.get(ix).cloned());
            }
        }

        if let Some((_, items, Some(pos))) = self.play_source_view(Some(uri)) {
            let photo_uri = |item: &CatalogItem| {
                (item.media_kind() == Some(Kind::Photo)).then(|| item.uri.clone())
            };
            return ((pos + 1)..items.len())
                .find_map(|i| photo_uri(&items[i]))
                .or_else(|| (0..pos).rev().find_map(|i| photo_uri(&items[i])));
        }
        None
    }

    /// Removes a local photo that was already moved to the OS Recycle Bin / Trash from the
    /// active directory listing, queue, favorites view cache, and captured play source, then
    /// rebuilds rows and returns the next photo to display (if `still_viewing`).
    pub fn remove_trashed_local_photo(
        &mut self,
        path: &Path,
        plugins: &PluginController,
        current_uri: Option<&MediaUri>,
        current_local: Option<&Path>,
        still_viewing: bool,
    ) -> TrashedPhotoOutcome {
        let uri = MediaUri::from(path);
        let canonical_path = uri.as_local_path().unwrap_or(path);
        let next_photo = if still_viewing {
            self.next_photo_after_trash(&uri)
        } else {
            None
        };

        let queue_changed = self.remove_queue_uri(&uri);
        if let Some(pos) = self.queue_played.iter().position(|q| q.item.uri == uri) {
            self.queue_played.remove(pos);
            if let Some(ret) = self.queue_return.as_mut()
                && pos < ret.played_base
            {
                ret.played_base = ret.played_base.saturating_sub(1);
            }
        }
        if let Some(ret) = self.queue_return.as_mut()
            && ret.removed.as_ref().is_some_and(|r| r.item.uri == uri)
        {
            ret.removed = None;
        }
        if self
            .queue_return
            .as_ref()
            .is_some_and(|ret| ret.anchor == uri)
        {
            self.queue_return = None;
        }
        if self
            .selected_source
            .as_ref()
            .is_some_and(|sel| sel.uri == uri)
        {
            self.selected_source = None;
        }

        let mut catalog_changed = false;
        if self
            .local_dir
            .entries
            .iter()
            .any(|e| e.path == canonical_path || e.path == path)
        {
            let dir = Arc::make_mut(&mut self.local_dir);
            dir.entries
                .retain(|e| e.path != canonical_path && e.path != path);
            self.cache.local_source_rev = self.cache.local_source_rev.wrapping_add(1);
            self.jobs.capture_sort.reset();
            self.cache.built_rows_key = None;
            catalog_changed = true;
        }

        if self.favorite_items.iter().any(|item| item.uri == uri) {
            self.favorite_items.retain(|item| item.uri != uri);
            if self.filter == MediaFilter::FavoritesOnly {
                self.cache.built_rows_key = None;
            }
            catalog_changed = true;
        }

        if let Some(src) = self.play_source.as_mut()
            && src.slice().iter().any(|item| item.uri == uri)
        {
            let filtered: Vec<CatalogItem> = src
                .slice()
                .iter()
                .filter(|item| item.uri != uri)
                .cloned()
                .collect();
            self.play_source_revision = self.play_source_revision.wrapping_add(1);
            if filtered.is_empty() {
                self.play_source = None;
            } else {
                let mut positions = HashMap::with_capacity(filtered.len());
                for (pos, item) in filtered.iter().enumerate() {
                    positions.entry(item.row_uri().clone()).or_insert(pos);
                }
                src.items = Arc::new(filtered);
                src.offset = 0;
                src.positions = positions;
                src.shuffle.clear();
                src.episode_grid = OnceLock::new();
            }
            catalog_changed = true;
        }

        let (anchor_uri_owned, anchor_local): (Option<MediaUri>, Option<PathBuf>) = if still_viewing
        {
            let local = next_photo
                .as_ref()
                .and_then(MediaUri::as_local_path)
                .map(Path::to_path_buf);
            (next_photo.clone(), local)
        } else {
            (current_uri.cloned(), current_local.map(Path::to_path_buf))
        };
        self.rebuild_rows(plugins, anchor_uri_owned.as_ref(), anchor_local.as_deref());

        TrashedPhotoOutcome {
            next_photo,
            queue_changed,
            catalog_changed,
        }
    }

    /// A photo-only step never consumes a pending queue insertion or changes the user's filter.
    /// Use the in-flight URI for rapid key repeats, which can be ahead of the displayed selection.
    pub(crate) fn photo_step_target(&self, current: &MediaUri, delta: isize) -> Option<StepAction> {
        let dir = delta.signum();
        if dir == 0 {
            return None;
        }
        if self.is_queue_active(Some(current)) {
            let next = self.queue.step_photo_matching(current, dir, |uri| {
                self.photo_filter.matches(uri, &self.store)
            })?;
            return Some(StepAction::OpenMediaUri {
                replay: None,
                uri: next.uri.clone(),
                title: Some(next.title.clone()),
            });
        }
        if current.as_local_path().is_some() || current.is_archive() {
            let photos = &self.cache.photo_uris;
            let next = match self.photo_index(current) {
                Some(pos) if photos.len() > 1 => {
                    (pos as isize + dir).rem_euclid(photos.len() as isize) as usize
                }
                Some(_) => return None,
                None => self.step_from_excluded_photo(current, dir)?,
            };
            return Some(StepAction::OpenMediaUri {
                replay: None,
                uri: photos[next].clone(),
                title: None,
            });
        }
        // Only catalog entries advertise a trustworthy media kind and stream variants.
        // Never guess from a plugin playlist title or fall through to another source.
        let pos = self.uri_slots().get(current)?.playable_pos?;
        let len = self.cache.playable_indices.len();
        (1..len).find_map(|distance| {
            let ix = (pos as isize + dir * distance as isize).rem_euclid(len as isize) as usize;
            let item = &self.items()[self.cache.playable_indices[ix]];
            (item.media_kind() == Some(Kind::Photo) && &item.uri != current)
                .then(|| StepAction::OpenCatalogItem(item.clone()))
        })
    }

    /// A full, center-outward decode window even when the visible slice is pinned to either end.
    pub(crate) fn prioritized_filmstrip_window(
        &self,
        selection: Option<usize>,
        filmstrip_enabled: bool,
    ) -> Vec<MediaUri> {
        let len = self.cache.photo_uris.len();
        let Some(cur) = selection.filter(|&i| filmstrip_enabled && len >= 2 && i < len) else {
            return Vec::new();
        };
        let count = len.min(13);
        let start = cur.saturating_sub(count / 2).min(len - count);
        let end = start + count;
        let mut prioritized = Vec::with_capacity(count);
        prioritized.push(self.cache.photo_uris[cur].clone());
        for d in 1..count {
            if cur + d < end {
                prioritized.push(self.cache.photo_uris[cur + d].clone());
            }
            if d <= cur - start {
                prioritized.push(self.cache.photo_uris[cur - d].clone());
            }
        }
        prioritized
    }

    pub fn sidebar_header_title(&self) -> String {
        match &self.active_source {
            ActiveSource::Local => self
                .local_dir
                .folder()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.locale.pick("本地目录", "Local Folder").into()),
            ActiveSource::Archive => self
                .archive_dir
                .as_ref()
                .map(|d| d.display_name())
                .unwrap_or_else(|| self.locale.pick("压缩包", "Archive").into()),
            ActiveSource::Plugin(ps) => ps.title.clone(),
        }
    }

    pub fn photo_counter_strings(
        &self,
        current_uri: Option<&MediaUri>,
        has_local_current: bool,
        has_any_session_uri: bool,
    ) -> (String, String) {
        if self.is_queue_active(current_uri) {
            let pos = current_uri
                .and_then(|u| self.current_queue_index(u))
                .map_or_else(|| "—".to_string(), |i| (i + 1).to_string());
            return (pos, self.queue.len().to_string());
        }
        let has_local_or_archive =
            has_local_current || current_uri.is_some_and(MediaUri::is_archive);
        let standalone_remote = self.cache.current_playable_number.is_none()
            && !has_local_or_archive
            && (self.active_source.is_local() || self.active_source.is_archive())
            && self.filter != MediaFilter::FavoritesOnly;
        if standalone_remote {
            if has_any_session_uri {
                ("1".to_string(), "1".to_string())
            } else {
                ("—".to_string(), "0".to_string())
            }
        } else {
            let pos = self
                .cache
                .current_playable_number
                .map_or_else(|| "—".to_string(), |number| number.to_string());
            (pos, self.cache.playable_count.to_string())
        }
    }
}
