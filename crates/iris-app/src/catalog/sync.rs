//! Catalog row rebuilding, filtering, sorting, monotonic local-refresh & favorite
//! scan fencing, filmstrip window prioritization, and header/counter projections.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use iris_core::archive::{self, ArchiveDirectory, ArchiveError};
use iris_core::catalog::{
    CatalogItem, CatalogItemKind, LocalDirectory, MediaFilter, sort_catalog_items_with_order,
};
use iris_core::library::{self, Kind, ScanResult, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_core::player::PreparedDirectory;
use iris_core::text::CaseInsensitiveNeedle;
use iris_plugin_host::catalog_item_from_source_entry;

use super::{
    CatalogController, CatalogItems, CatalogPage, CatalogRows, DirParent, FilterGap, PhotoFilter,
    PlaySourceOrigin, StepAction, favorite_record_key,
};
use crate::playback::{MediaOpenIntent, SessionPort};
use crate::plugins::{ActiveSource, PluginController};

#[derive(Clone, Copy, Debug)]
pub(super) struct CatalogItemSlot {
    item_index: usize,
    pub(super) playable_pos: Option<usize>,
    pub(super) photo_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BuiltSourceBase {
    Local,
    Archive,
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
    // Text and media filters rebuild immediately in their setters. The photo
    // filter and plugin view can also change between catalog rebuilds.
    photo_filter: PhotoFilter,
    plugin_folder: Option<String>,
    plugin_parent: Option<String>,
    next_page: Option<String>,
    remote_search_matched: bool,
}

/// Background favorite-URI metadata resolution job fenced by monotonic `generation`.
#[derive(Clone, Debug)]
pub struct FavoriteScanJob {
    generation: u64,
    uris: Arc<[MediaUri]>,
}

/// Stable metadata paired with the originating `generation`. The receiving
/// window applies its live recent titles in [`CatalogController::finish_favorite_scan`].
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
        let items = self
            .uris
            .iter()
            .map(|uri| fav_uri_to_catalog_item((uri.clone(), None)))
            .collect();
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
    let mut name = uri.display_name();
    let (mut size, mut modified_secs) = (0, 0);
    let mut unavailable = false;
    let kind = if let MediaUri::Local(path) = &uri {
        let meta = path.metadata();
        // A missing file stays in Favorites for restoration or removal, but
        // must not become a slideshow or autoplay target after a rescan.
        unavailable = meta
            .as_ref()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        let meta = meta.ok();
        if archive::is_archive(path) || meta.as_ref().is_some_and(|m| m.is_dir()) {
            CatalogItemKind::Folder { folder_id: None }
        } else {
            let media = library::kind_of(path);
            if media.is_some() && !library::is_slow_network_path(path) {
                (size, modified_secs) = library::meta_size_and_mtime(meta);
            }
            CatalogItemKind::Media(media.unwrap_or(Kind::Video))
        }
    } else {
        let mut media = library::kind_of(Path::new(&name));
        if let Some(title) = known_title.filter(|t| !t.trim().is_empty()) {
            media = media.or_else(|| library::kind_of(Path::new(&title)));
            name = title;
        }
        CatalogItemKind::Media(media.unwrap_or(Kind::Video))
    };
    CatalogItem {
        uri,
        source_row: None,
        unavailable,
        name,
        kind,
        subtitle: None,
        size,
        modified_secs,
        duration: None,
        is_live: false,
        variants: Vec::new(),
    }
}

fn is_catalog_name_asc_sorted(items: &[CatalogItem]) -> bool {
    items.is_sorted_by(|a, b| match (a.is_folder(), b.is_folder()) {
        (true, false) => true,
        (false, true) => false,
        _ => library::natural_cmp(&a.name, &b.name).is_le(),
    })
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

fn same_occurrence(a: &CatalogItem, b: &CatalogItem) -> bool {
    a.uri == b.uri && a.source_row == b.source_row
}

fn same_favorite_records<'a>(
    saved: &'a [MediaUri],
    incoming: impl ExactSizeIterator<Item = &'a MediaUri>,
) -> bool {
    saved.len() == incoming.len()
        && saved
            .iter()
            .map(favorite_record_key)
            .eq(incoming.map(favorite_record_key))
}

impl CatalogRows {
    fn new(items: CatalogItems, filter: MediaFilter) -> Self {
        let mut rows = Self {
            items,
            ..Default::default()
        };
        rows.reindex(filter);
        rows
    }

    fn reindex(&mut self, filter: MediaFilter) {
        self.photo_indices.clear();
        self.local_photo_count = 0;
        self.photo_uris.take();
        self.counts = Default::default();
        let indices = &mut self.playable_indices;
        if Arc::get_mut(indices).is_none() {
            *indices = Arc::default();
        }
        let indices = Arc::make_mut(indices);
        indices.clear();
        indices.reserve(self.items.len());
        // Favorites are keyed by their saved strings. Two different spellings
        // can refer to one URI, which must have only one navigation position.
        let mut seen = HashSet::new();
        for ix in self.items.indices() {
            let item = &self.items.all[ix];
            let kind = item.media_kind();
            match kind {
                Some(Kind::Video) => self.counts.video += 1,
                Some(Kind::Audio) => self.counts.audio += 1,
                Some(Kind::Photo) => self.counts.photo += 1,
                None => continue,
            }
            if item.is_playable()
                && (filter != MediaFilter::FavoritesOnly || seen.insert(&item.uri))
            {
                indices.push(ix);
                if kind == Some(Kind::Photo) && (item.uri.is_local() || item.uri.is_archive()) {
                    self.local_photo_count += usize::from(item.uri.is_local());
                    self.photo_indices.push(ix);
                }
            }
        }
    }

    pub(super) fn playable_at(&self, index: usize) -> &CatalogItem {
        &self.items.all[self.playable_indices[index]]
    }

    fn same_playables(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
            || self.playable_indices.len() == other.playable_indices.len()
                && self
                    .playable_indices
                    .iter()
                    .zip(other.playable_indices.iter())
                    .all(|(&a, &b)| same_occurrence(&self.items.all[a], &other.items.all[b]))
    }
}

impl CatalogController {
    pub(super) fn reorder_source(&mut self, sort: impl FnOnce(&mut [CatalogItem])) {
        self.cache.filtered = None;
        let source = &mut self.cache.source;
        let items = &mut source.items;
        // Detach a filtered playlist before sorting. If an EXIF reader
        // also owns the snapshot, sorting already needs its own buffer.
        if let Some(src) = &mut self.play_source
            && Arc::ptr_eq(&src.items.all, &items.all)
            && Arc::strong_count(&items.all) == 2
        {
            src.items.compact();
        }
        sort(Arc::make_mut(&mut items.all).as_mut_slice());
        items.by_row.take();
        source.reindex(MediaFilter::All);
        self.catalog_shuffle.clear();
    }

    /// Synchronizes favorite count and invalidates cached `favorite_items` when `Store::favorites()` changed.
    pub(super) fn sync_favorites_from_store(&mut self) -> bool {
        let favorites = self.store.favorites();
        if Arc::ptr_eq(&self.favorite_uris, favorites) {
            return false;
        }
        let changed = !same_favorite_records(&self.favorite_uris, favorites.iter());
        self.favorite_uris = Arc::clone(favorites);
        if changed {
            self.invalidate_favorite_items();
        }
        changed
    }

    pub fn invalidate_favorite_items(&mut self) {
        self.favorite_rows = Arc::default();
        self.jobs.favorite_scan.invalidate();
        if self.filter == MediaFilter::FavoritesOnly {
            self.filter_rows_with_key(None, None, None);
        }
    }

    fn current_source_key(&self, plugins: &PluginController) -> BuiltSourceKey {
        let base = match &self.active_source {
            ActiveSource::Local => BuiltSourceBase::Local,
            ActiveSource::Archive => BuiltSourceBase::Archive,
            ActiveSource::Plugin(view) => BuiltSourceBase::Plugin {
                plugin_id: view.plugin_id.clone(),
                source_id: view.source_id.clone(),
                pages_rev: plugins.browse_pages_rev(),
            },
        };
        BuiltSourceKey {
            base,
            sort: self.active_sort(),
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

    fn parent_row(&self, photo_filter: PhotoFilter) -> Option<DirParent> {
        if !self.search_query.trim().is_empty() || photo_filter.active() {
            return None;
        }
        if let Some(ps) = self.visible_plugin_source() {
            let subfolder = ps.parent_id.is_some()
                || ps
                    .folder_id
                    .as_deref()
                    .is_some_and(|f| !f.is_empty() && f != "/");
            return subfolder.then(|| DirParent::Plugin {
                plugin_id: ps.plugin_id.clone(),
                source_id: ps.source_id.clone(),
                folder_id: ps.parent_id.clone(),
            });
        }
        Some(DirParent::Local(
            self.visible_directory_path()?.parent()?.to_owned(),
        ))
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
        if let Some(origin) = self
            .play_source
            .as_ref()
            .and_then(|src| src.origin.as_ref())
            && self.current_play_source_origin().as_ref() == Some(origin)
        {
            self.play_source = None;
            self.play_source_revision = self.play_source_revision.wrapping_add(1);
        }
    }

    fn current_rows_key(&self) -> BuiltRowsKey {
        let photo_filter = self.row_photo_filter();
        let trimmed = self.search_query.trim();
        let plugin = self.visible_plugin_source();
        BuiltRowsKey {
            photo_filter,
            plugin_folder: plugin.and_then(|ps| ps.folder_id.clone()),
            plugin_parent: plugin.and_then(|ps| ps.parent_id.clone()),
            next_page: plugin.and_then(|ps| ps.next_page.clone()),
            remote_search_matched: !trimmed.is_empty()
                && plugin.is_some_and(|ps| ps.remote_search_query.as_deref() == Some(trimmed)),
        }
    }

    pub(super) fn current_slot(&self, uri: &MediaUri) -> Option<CatalogItemSlot> {
        let rows = self.cache.visible();
        let row = self.catalog_row_uri(uri);
        if let Some(slot) = self.cache.current {
            let item = &rows.items[slot.item_index];
            if &item.uri == uri && item.row_uri() == row {
                return Some(slot);
            }
        }
        let candidates = rows.items.occurrences(row);
        let item_index = candidates.clone().find_map(|i| rows.items.rank(i))?;
        // A provider may reuse a row for a different target.
        (&rows.items[item_index].uri == uri).then(|| CatalogItemSlot {
            item_index,
            playable_pos: candidates
                .clone()
                .find_map(|i| super::ordered_position(&rows.playable_indices, i)),
            photo_index: candidates
                .clone()
                .find_map(|i| super::ordered_position(&rows.photo_indices, i)),
        })
    }

    /// Reuse the directory index and the ordered positions of its visible rows.
    pub(super) fn sync_current_selection(&mut self, current_uri: Option<&MediaUri>) {
        self.update_current_positions(current_uri);
        self.sync_play_source(current_uri);
    }

    fn update_current_positions(&mut self, current_uri: Option<&MediaUri>) {
        self.cache.current_favorite = current_uri
            .filter(|_| self.filter == MediaFilter::FavoritesOnly)
            .and_then(|uri| self.favorite_rows.items.position(uri));
        self.cache.current = current_uri.and_then(|uri| self.current_slot(uri));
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

    /// Rebuilds sorted source items, media counts, photo filmstrip paths, and the filtered view.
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
        let previous = self.cache.built_source_key.as_ref();
        if previous != Some(&next_source_key) {
            self.jobs.capture_sort.reset();
            if let Some((by, order)) = next_source_key
                .sort
                .filter(|_| previous.is_some_and(|key| key.base == next_source_key.base))
            {
                self.reorder_source(|items| sort_catalog_items_with_order(items, by, order));
            } else {
                self.rebuild_sorted_source_items(plugins, next_source_key.sort);
            }
            self.cache.built_source_key = Some(next_source_key);
            self.cache.built_rows_key = None;
        }

        let next_rows_key = self.current_rows_key();
        if self.cache.built_rows_key.as_ref() == Some(&next_rows_key) {
            self.update_current_positions(effective_uri);
        } else {
            self.filter_rows_with_key(effective_uri, Some(next_rows_key), None);
        }
        // A peer's history edit can change which names match the search.
        // Explicit changes go through filter_rows and recapture the list.
        if self.filter == MediaFilter::FavoritesOnly
            && !self.favorite_items().is_empty()
            && let Some(src) = &self.play_source
            && src.origin == Some(PlaySourceOrigin::Favorites)
            && effective_uri
                .and_then(|uri| src.items.position(uri))
                .is_some()
        {
            return;
        }
        self.sync_play_source(effective_uri);
    }

    fn rebuild_sorted_source_items(
        &mut self,
        plugins: &PluginController,
        sort: Option<(SortBy, SortOrder)>,
    ) {
        let mut source_items: Vec<CatalogItem> = match &self.active_source {
            ActiveSource::Local => self
                .local_dir
                .subfolders
                .iter()
                .map(CatalogItem::from_local_folder)
                .chain(
                    self.local_dir
                        .entries
                        .iter()
                        .map(CatalogItem::from_local_entry),
                )
                .collect(),
            ActiveSource::Archive => self
                .archive_dir
                .iter()
                .flat_map(|dir| {
                    dir.entries
                        .iter()
                        .map(|entry| CatalogItem::from_archive_entry(dir.archive_path(), entry))
                })
                .collect(),
            ActiveSource::Plugin(view) => plugins
                .source_entries(&view.source_id)
                .map(|entry| {
                    catalog_item_from_source_entry(&view.plugin_id, &view.source_id, entry)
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

        self.cache.source = CatalogRows::new(CatalogItems::new(source_items), MediaFilter::All);
        self.catalog_shuffle.clear();
    }

    /// A key repeat may move the requested URI before the next filter pass.
    pub(super) fn source_gap(&self, current: &MediaUri) -> Option<FilterGap> {
        let rows = self.cache.visible();
        let source = if self.filter == MediaFilter::FavoritesOnly {
            &self.favorite_rows.items
        } else {
            &self.cache.source.items
        };
        let ix = source
            .occurrences(self.catalog_row_uri(current))
            .find(|&i| &source.all[i].uri == current)?;
        Some(FilterGap {
            playable: rows.playable_indices.partition_point(|&i| i < ix),
            photo: rows.photo_indices.partition_point(|&i| i < ix),
        })
    }

    /// Recompute the visible rows, playing position and filmstrip in one pass.
    pub fn filter_rows(&mut self, current_uri: Option<&MediaUri>) {
        self.refilter(current_uri, None);
    }

    fn refilter(&mut self, current_uri: Option<&MediaUri>, previous: Option<&str>) {
        let next_rows_key = self
            .cache
            .built_source_key
            .as_ref()
            .map(|_| self.current_rows_key());
        self.filter_rows_with_key(current_uri, next_rows_key, previous);
        self.sync_play_source(current_uri);
    }

    fn filtered_rows(
        &self,
        photo_filter: PhotoFilter,
        remote: bool,
        previous: Option<&str>,
    ) -> Option<Arc<CatalogRows>> {
        let needle = CaseInsensitiveNeedle::new(if remote { "" } else { self.search_query.trim() });
        // Adding text can only remove local matches. A server result or a new
        // photo selection can introduce rows outside the previous projection.
        let refine = !remote
            && !photo_filter.active()
            && self
                .cache
                .built_rows_key
                .as_ref()
                .is_some_and(|key| !key.photo_filter.active())
            && previous.is_some_and(|q| self.search_query.trim().contains(q.trim()));
        let favorites = self.filter == MediaFilter::FavoritesOnly;
        let base = if refine {
            self.cache.filtered.as_ref()
        } else {
            favorites.then_some(&self.favorite_rows)
        };
        let source = &base.map_or(&self.cache.source, |rows| rows.as_ref()).items;
        let mut scratch = String::new();
        let mut matches = |ix: &usize| {
            let item = &source.all[*ix];
            self.filter.matches_item(item, |_| favorites)
                && (!photo_filter.active()
                    || item.media_kind() == Some(Kind::Photo)
                        && photo_filter.matches(&item.uri, &self.store))
                && (needle.is_empty()
                    || needle.matches_with_scratch(&item.name, &mut scratch)
                    || item
                        .subtitle
                        .as_deref()
                        .is_some_and(|sub| needle.matches_with_scratch(sub, &mut scratch)))
        };
        // Copy a prefix only after finding an omitted row. Directory indices
        // remain absolute even when the input was already a subset.
        let mut rest = source.indices();
        let omitted = ((!favorites && self.filter != MediaFilter::All)
            || photo_filter.active()
            || !needle.is_empty())
            && rest.any(|i| !matches(&i));
        if omitted {
            let prefix = source.len() - rest.len() - 1;
            let cap = if needle.is_empty() {
                source.len()
            } else {
                (source.len() / 8).max(16).min(source.len())
            };
            let mut kept = Vec::with_capacity(cap.max(prefix));
            kept.extend(source.indices().take(prefix));
            kept.extend(rest.filter(matches));
            Some(Arc::new(CatalogRows::new(
                source.subset(Arc::new(kept)),
                self.filter,
            )))
        } else {
            base.cloned()
        }
    }

    fn filter_rows_with_key(
        &mut self,
        current_uri: Option<&MediaUri>,
        rows_key: Option<BuiltRowsKey>,
        previous: Option<&str>,
    ) {
        let photo_filter = self.row_photo_filter();
        let remote = rows_key
            .as_ref()
            .is_some_and(|key| key.remote_search_matched);
        let filtered = self.filtered_rows(photo_filter, remote, previous);
        let load_more_row = self.visible_plugin_source().and_then(|ps| {
            Some(CatalogPage {
                next_page: ps.next_page.clone()?,
                plugin_id: ps.plugin_id.clone(),
                source_id: ps.source_id.clone(),
                folder_id: ps.folder_id.clone(),
            })
        });
        if !self.catalog_shuffle.is_empty()
            && !self
                .cache
                .visible()
                .same_playables(filtered.as_deref().unwrap_or(&self.cache.source))
        {
            self.catalog_shuffle.clear();
        }
        // All three cursor positions belong to the outgoing projection.
        self.cache.current = None;
        self.cache.filtered = filtered;
        self.cache.up_row = self.parent_row(photo_filter);
        self.cache.load_more_row = load_more_row;
        self.cache.built_rows_key = rows_key;
        self.update_current_positions(current_uri);
    }

    /// Preserve the interrupted list while browsing another source or playing a cut-in.
    fn sync_play_source(&mut self, current: Option<&MediaUri>) {
        // A decoder can expose a new directory before Loaded. Filters and
        // refreshes may update visible rows but cannot replace the playing list.
        if self.opening_native().is_some() {
            return;
        }
        if self.queue_return.is_some()
            || current.is_none()
            || self.current_playable_number().is_none()
        {
            if self.queue_return.is_none() && current.is_some() {
                self.clear_stale_play_source_for_current_origin();
            }
            if let Some(src) = &mut self.play_source
                && !Arc::ptr_eq(&src.items.all, &self.cache.source.items.all)
                && !Arc::ptr_eq(&src.items.all, &self.favorite_rows.items.all)
            {
                src.items.compact();
            }
            return;
        }
        let origin = self.current_play_source_origin();
        let visible = self.cache.visible();
        let items = visible.items.subset(Arc::clone(&visible.playable_indices));
        let mut shuffle = None;
        if let Some(src) = &mut self.play_source
            && src.origin == origin
        {
            if matches!(origin, Some(PlaySourceOrigin::PluginFolder { .. }))
                && let ActiveSource::Plugin(view) = &self.active_source
                && src.title.as_ref() != Some(&view.title)
            {
                src.title = Some(view.title.clone());
            }
            if (Arc::ptr_eq(&src.items.all, &items.all) && src.items.positions == items.positions)
                || src.items.iter().eq(items.iter())
            {
                src.items = items;
                return;
            }
            // A title or thumbnail change does not restart the shuffle round.
            if src.items.len() == items.len()
                && src
                    .items
                    .iter()
                    .zip(items.iter())
                    .all(|(old, new)| same_occurrence(old, new))
            {
                shuffle = Some(std::mem::take(&mut src.shuffle));
            }
        }
        self.play_source_revision = self.play_source_revision.wrapping_add(1);
        let mut shuffle = shuffle.unwrap_or_else(|| self.catalog_shuffle.clone());
        shuffle.prepare(items.len());
        self.play_source = Some(super::PlaySource {
            title: self.source_name(),
            origin,
            shuffle,
            items,
            ..Default::default()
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
        // A switch to or from the saved list changes the owner of row actions,
        // even if both lists happen to contain the same URI.
        if (self.filter == MediaFilter::FavoritesOnly) != (filter == MediaFilter::FavoritesOnly) {
            self.bump_dir_generation();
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
        let previous = std::mem::replace(&mut self.search_query, query);
        self.refilter(current_uri, Some(&previous));
    }

    pub fn clear_search_query(&mut self, current_uri: Option<&MediaUri>) {
        self.set_search_query(String::new(), current_uri);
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
            let (by, order) = self.active_sort()?;
            let next = next_sort_mode(by, order);
            let (next_by, next_ord) = if next.0 == SortBy::DateTaken
                && (self.active_source.is_archive()
                    || self.cache.source.counts.photo == 0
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

    // A replaced directory has no reusable order or projection. A same-folder
    // open can keep both, even though it always fences a pending refresh.
    fn directory_changed(&mut self) {
        self.jobs.capture_sort.reset();
        self.cache.built_source_key = None;
        self.cache.built_rows_key = None;
    }

    /// Installs either a scanned local folder or an indexed read-only archive.
    pub fn install_prepared_directory(&mut self, dir: PreparedDirectory) {
        self.bump_dir_generation();
        self.plugin_sort_override = None;
        match dir {
            PreparedDirectory::Local(dir) => {
                if self.active_source.is_local() && self.local_dir == dir {
                    return;
                }
                self.active_source = ActiveSource::Local;
                self.local_dir = dir;
            }
            PreparedDirectory::Archive(dir) => {
                self.photo_filter = PhotoFilter::default();
                if self.active_source.is_archive() && self.archive_dir.as_ref() == Some(&dir) {
                    return;
                }
                self.active_source = ActiveSource::Archive;
                self.archive_dir = Some(dir);
            }
        }
        self.directory_changed();
    }

    /// Installs a read-only archive and fences any in-flight refresh.
    pub fn install_archive_directory(&mut self, dir: impl Into<Arc<ArchiveDirectory>>) {
        self.install_prepared_directory(PreparedDirectory::Archive(dir.into()));
    }

    /// Installs a local directory and fences any in-flight refresh.
    pub fn install_local_directory(&mut self, dir: impl Into<Arc<LocalDirectory>>) {
        self.install_prepared_directory(PreparedDirectory::Local(dir.into()));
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
        let folder = self.visible_directory_path()?.to_owned();
        let generation = self.jobs.local_refresh.start(folder.clone());
        Some(LocalRefreshTicket {
            generation,
            folder,
            is_archive: self.active_source.is_archive(),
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
        // A foreign result must not retire the matching window's request.
        let matches_ticket = match &outcome {
            LocalRefreshOutcome::Local(_) => !ticket.is_archive,
            LocalRefreshOutcome::Archive(Ok(dir)) => {
                ticket.is_archive && dir.archive_path() == ticket.folder
            }
            LocalRefreshOutcome::Archive(Err(_)) => ticket.is_archive,
        };
        let Some(folder) = self
            .jobs
            .local_refresh
            .finish_if(ticket.generation, |path| {
                matches_ticket && path == &ticket.folder
            })
        else {
            return false;
        };
        // Media loading and genuine scan failures still retire this request.
        if media_load_pending
            || self.active_source.is_archive() != ticket.is_archive
            || self.visible_directory_path() != Some(&folder)
        {
            return false;
        }
        match outcome {
            LocalRefreshOutcome::Local(scan) => {
                self.local_dir = Arc::new(LocalDirectory {
                    folder: Some(folder),
                    entries: scan.entries,
                    subfolders: scan.subfolders,
                });
            }
            LocalRefreshOutcome::Archive(Ok(dir)) => self.archive_dir = Some(Arc::new(dir)),
            LocalRefreshOutcome::Archive(Err(_)) => return false,
        }
        self.directory_changed();
        self.rebuild_rows(plugins, current_uri, current_local);
        true
    }

    // Refresh every occurrence in the browser and the captured playlist.
    // Skip local entries: resolving them here would perform filesystem I/O.
    fn project_favorite_titles(&mut self, mut favorites: CatalogItems) -> bool {
        let rows = &mut favorites.all;
        let mut titled = HashSet::new();
        let mut update = |items: &mut Arc<Vec<CatalogItem>>| {
            let mut changed = false;
            for i in 0..items.len() {
                let item = &items[i];
                if item.uri.is_local() {
                    continue;
                }
                let title = self.store.recent_title(&item.uri);
                if let Some(title) = title {
                    titled.insert(item.uri.clone());
                    if item.name == title {
                        continue;
                    }
                } else if !self.favorite_title_uris.contains(&item.uri) {
                    continue;
                }
                let updated = fav_uri_to_catalog_item((item.uri.clone(), title.map(str::to_owned)));
                Arc::make_mut(items)[i] = updated;
                changed = true;
            }
            changed
        };
        if !self.favorite_title_uris.is_empty()
            || self
                .store
                .recent()
                .iter()
                .any(|uri| !uri.is_local() && self.store.recent_title(uri).is_some())
        {
            let source = self
                .play_source
                .as_mut()
                .filter(|s| s.origin == Some(PlaySourceOrigin::Favorites));
            let shared = source
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(&s.items.all, rows));
            let changed = update(rows);
            if let Some(src) = source {
                // Names affect episode labels, not positions, shuffle or cut-in identity.
                if shared && changed {
                    src.items.all = Arc::clone(rows);
                    src.episode_grid.take();
                } else if !shared && update(&mut src.items.all) {
                    src.episode_grid.take();
                }
            }
        }
        self.favorite_title_uris = titled;
        if Arc::ptr_eq(rows, &self.favorite_rows.items.all) {
            return false;
        }
        self.favorite_rows = Arc::new(CatalogRows::new(favorites, MediaFilter::FavoritesOnly));
        true
    }

    pub(super) fn refresh_favorite_titles(&mut self) {
        if !self.project_favorite_titles(self.favorite_rows.items.clone())
            || self.filter != MediaFilter::FavoritesOnly
        {
            return;
        }
        let current = self
            .cache
            .current_favorite
            .and_then(|ix| self.favorite_items().get(ix))
            .map(|item| item.uri.clone());
        let key = self.cache.built_rows_key.take();
        self.filter_rows_with_key(current.as_ref(), key, None);
    }

    /// Prepares a background [`FavoriteScanJob`] when `FavoritesOnly` is active and uncached.
    pub fn begin_favorite_scan(&mut self) -> Option<FavoriteScanJob> {
        if self.filter != MediaFilter::FavoritesOnly
            || !self.favorite_items().is_empty()
            || self.favorite_uris.is_empty()
        {
            return None;
        }
        Some(FavoriteScanJob {
            generation: self.jobs.favorite_scan.start_at_current(())?,
            uris: Arc::clone(&self.favorite_uris),
        })
    }

    /// A generation is local to one window. Check the ordered URI snapshot as
    /// well before retiring the ticket or making the result a filter source.
    pub fn finish_favorite_scan(
        &mut self,
        completed: CompletedFavoriteScan,
        current_uri: Option<&MediaUri>,
    ) -> bool {
        if self
            .jobs
            .favorite_scan
            .finish_if(completed.generation, |_| {
                same_favorite_records(
                    &self.favorite_uris,
                    completed.items.iter().map(|item| &item.uri),
                )
            })
            .is_none()
        {
            return false;
        }
        self.project_favorite_titles(CatalogItems::new(completed.items));
        if self.filter == MediaFilter::FavoritesOnly {
            self.filter_rows(current_uri);
        }
        true
    }

    /// Returns the row index matching `current_uri` for scroll-to-current navigation.
    pub fn current_row_index(&self, current_uri: Option<&MediaUri>) -> Option<usize> {
        Some(self.current_slot(current_uri?)?.item_index + usize::from(self.cache.up_row.is_some()))
    }

    /// The visible photo index may lead the committed selection during key repeat.
    pub(crate) fn photo_index(&self, uri: &MediaUri) -> Option<usize> {
        let current = self.filmstrip_index();
        if self.photos_from(current).next() == Some(uri) {
            return Some(current);
        }
        let rows = self.cache.visible();
        rows.items
            .occurrences(uri)
            .find_map(|ix| super::ordered_position(&rows.photo_indices, ix))
    }

    /// Computes the adjacent photo URI to display after `uri` is moved to Trash:
    /// prefers the next photo in viewing order, falls back to the previous photo if `uri`
    /// was the last item (never wrapping), and returns `None` when no remaining photos exist.
    fn next_photo_after_trash(&self, uri: &MediaUri) -> Option<MediaUri> {
        if self.is_queue_active(Some(uri)) {
            // A hidden current photo still anchors the step in the original queue.
            return [1, -1].into_iter().find_map(|dir| {
                self.queue_photo_step(uri, dir, false)
                    .map(|item| item.uri.clone())
            });
        }

        let neighbors = |pos: usize, len| (pos + 1..len).chain((0..pos).rev());
        if let Some(pos) = self.photo_index(uri) {
            return neighbors(pos, self.photos_from(0).len())
                .filter_map(|i| self.photos_from(i).next())
                .find(|&candidate| candidate != uri)
                .cloned();
        }

        if let Some(index) = [1, -1]
            .into_iter()
            .find_map(|dir| self.step_from_excluded_photo(uri, dir, false))
        {
            return self.photos_from(index).next().cloned();
        }

        // While browsing elsewhere the captured source can predate the current filter.
        if let Some((_, items, Some(pos))) = self.play_source_view(Some(uri)) {
            return neighbors(pos, items.len())
                .map(|i| &items[i])
                .find(|item| {
                    &item.uri != uri
                        && item.media_kind() == Some(Kind::Photo)
                        && self.photo_filter.matches(&item.uri, &self.store)
                })
                .map(|item| item.uri.clone());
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
            self.take_played_item(pos);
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
            // A scan started before Trash can still contain the removed file.
            self.bump_dir_generation();
            let dir = Arc::make_mut(&mut self.local_dir);
            dir.entries
                .retain(|e| e.path != canonical_path && e.path != path);
            if matches!(
                self.cache.built_source_key.as_ref().map(|k| &k.base),
                Some(BuiltSourceBase::Local)
            ) {
                self.directory_changed();
            }
            catalog_changed = true;
        }

        if self.favorite_uris.contains(&uri) {
            // A pre-trash scan has the same ordered keys, but obsolete metadata.
            self.jobs.favorite_scan.invalidate();
            if !self.favorite_items().is_empty() {
                let mut items = self.favorite_rows.items.clone();
                for item in Arc::make_mut(&mut items.all) {
                    if item.uri == uri {
                        item.unavailable = true;
                    }
                }
                self.favorite_rows = Arc::new(CatalogRows::new(items, MediaFilter::FavoritesOnly));
                if self.filter == MediaFilter::FavoritesOnly {
                    self.cache.built_rows_key = None;
                }
            }
            catalog_changed = true;
        }

        if let Some(src) = self.play_source.as_mut()
            && src.items.iter().any(|item| item.uri == uri)
        {
            let filtered = src
                .items
                .iter()
                .filter(|item| item.uri != uri)
                .cloned()
                .collect::<Vec<_>>();
            self.play_source_revision = self.play_source_revision.wrapping_add(1);
            if filtered.is_empty() {
                self.play_source = None;
            } else {
                src.shuffle.clear();
                src.shuffle.prepare(filtered.len());
                src.items = CatalogItems::new(filtered);
                src.episode_grid.take();
            }
            catalog_changed = true;
        }

        if still_viewing {
            self.rebuild_rows(plugins, next_photo.as_ref(), None);
        } else {
            self.rebuild_rows(plugins, current_uri, current_local);
        }

        TrashedPhotoOutcome {
            next_photo,
            queue_changed,
            catalog_changed,
        }
    }

    /// Manual navigation and prefetch use the same borrowed target. Only
    /// committing an open needs an owned title or a full catalog action.
    pub(super) fn photo_neighbor(
        &self,
        current: &MediaUri,
        dir: isize,
        queued: bool,
    ) -> Option<(&MediaUri, Option<&str>)> {
        if queued {
            let next = self.queue_photo_step(current, dir, true)?;
            return Some((&next.uri, Some(&next.title)));
        }
        let len = self.photos_from(0).len();
        let next = match self.photo_index(current) {
            Some(pos) if len > 1 => (pos as isize + dir).rem_euclid(len as isize) as usize,
            Some(_) => return None,
            None => self.step_from_excluded_photo(current, dir, true)?,
        };
        Some((self.photos_from(next).next()?, None))
    }

    pub(crate) fn photo_turn_intent(&self, current: &MediaUri) -> MediaOpenIntent {
        if self.opening_manual_queue(current) {
            MediaOpenIntent::ManualQueue
        } else {
            MediaOpenIntent::Select
        }
    }

    /// A photo-only step never consumes a pending queue insertion or changes the user's filter.
    /// Use the in-flight URI for rapid key repeats, which can be ahead of the displayed selection.
    pub(crate) fn photo_step_target(&self, current: &MediaUri, delta: isize) -> Option<StepAction> {
        let dir = delta.signum();
        if dir == 0 {
            return None;
        }
        let queued = self.navigates_queue(current);
        if queued || current.is_local() || current.is_archive() {
            let (uri, title) = self.photo_neighbor(current, dir, queued)?;
            return Some(StepAction::OpenMediaUri {
                intent: self.photo_turn_intent(current),
                uri: uri.clone(),
                title: title.map(str::to_owned),
            });
        }
        // Only catalog entries advertise a trustworthy media kind and stream variants.
        // Never guess from a plugin playlist title or fall through to another source.
        let pos = self.current_slot(current)?.playable_pos?;
        let len = self.playable_count();
        (1..len).find_map(|distance| {
            let ix = (pos as isize + dir * distance as isize).rem_euclid(len as isize) as usize;
            let item = self.cache.visible().playable_at(ix);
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
        let len = self.photos_from(0).len();
        let Some(cur) = selection.filter(|&i| filmstrip_enabled && len >= 2 && i < len) else {
            return Vec::new();
        };
        let count = len.min(13);
        let start = cur.saturating_sub(count / 2).min(len - count);
        let end = start + count;
        let mut prioritized = Vec::with_capacity(count);
        let mut push = |i| prioritized.extend(self.photos_from(i).next().cloned());
        push(cur);
        for d in 1..count {
            if cur + d < end {
                push(cur + d);
            }
            if d <= cur - start {
                push(cur - d);
            }
        }
        prioritized
    }

    // Only real names belong in a captured playlist. Generic labels follow
    // language changes even while another directory is visible.
    fn source_name(&self) -> Option<String> {
        match self.visible_source()? {
            ActiveSource::Local => self
                .local_dir
                .folder()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned()),
            ActiveSource::Archive => Some(
                self.archive_dir
                    .as_ref()
                    .map(|dir| dir.display_name())
                    .unwrap_or_else(|| self.locale.pick("压缩包", "Archive").into()),
            ),
            ActiveSource::Plugin(ps) => Some(ps.title.clone()),
        }
    }

    pub(super) fn default_source_title(&self, favorites: bool) -> &'static str {
        if favorites {
            self.locale.pick("收藏", "Favorites")
        } else {
            self.locale.pick("本地目录", "Local Folder")
        }
    }

    pub fn sidebar_header_title(&self) -> String {
        self.source_name().unwrap_or_else(|| {
            self.default_source_title(self.filter == MediaFilter::FavoritesOnly)
                .into()
        })
    }

    pub fn photo_counter_strings(
        &self,
        current_uri: Option<&MediaUri>,
        has_local_current: bool,
        has_any_session_uri: bool,
    ) -> (String, String) {
        if let (true, index) = self.queue_playback(current_uri) {
            let pos = index.map_or_else(|| "—".to_string(), |i| (i + 1).to_string());
            return (pos, self.queue.len().to_string());
        }
        let has_local_or_archive =
            has_local_current || current_uri.is_some_and(MediaUri::is_archive);
        let standalone_remote = self.current_playable_number().is_none()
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
                .current_playable_number()
                .map_or_else(|| "—".to_string(), |number| number.to_string());
            (pos, self.playable_count().to_string())
        }
    }
}
