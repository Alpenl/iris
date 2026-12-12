//! Catalog row rebuilding, filtering, sorting, monotonic local-refresh & favorite
//! scan fencing, filmstrip window prioritization, and header/counter projections.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use iris_core::catalog::{
    CatalogItem, CatalogItemKind, LocalDirectory, MediaFilter, sort_catalog_items_with_order,
};
use iris_core::library::{self, FolderEntry, Kind, ScanResult, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_plugin_host::catalog_item_from_source_entry;

use super::{CatalogController, DirRow, PhotoFilter, StepAction};
use crate::playback::SessionPort;
use crate::plugins::{ActiveSource, PluginController};

#[derive(Clone, Copy, Debug)]
pub(super) struct CatalogItemSlot {
    pub(super) row_index: usize,
    pub(super) playable_pos: Option<usize>,
    pub(super) photo_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BuiltSourceBase {
    Local(u64),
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

fn contains_ascii_ignore_case_raw(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let nlen = needle_lower.len();
    if nlen == 0 {
        return true;
    }
    if nlen > haystack.len() {
        return false;
    }
    let first = needle_lower[0];
    let first_upper = first.to_ascii_uppercase();
    let last = haystack.len() - nlen;
    let mut i = 0;
    while i <= last {
        let b = haystack[i];
        if (b == first || b == first_upper)
            && haystack[i..i + nlen].eq_ignore_ascii_case(needle_lower)
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Zero-allocation case-insensitive substring matcher when ASCII (including mixed CJK+ASCII
/// haystacks with an ASCII needle), or using a reusable scratch buffer for Unicode needles.
/// Exact parity with `haystack.to_lowercase().contains(needle_lower)` across all Unicode scalars.
fn contains_case_insensitive(
    haystack: &str,
    needle_lower: &str,
    ascii_needle: bool,
    may_fold_non_ascii: bool,
    scratch: &mut String,
) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if ascii_needle {
        if contains_ascii_ignore_case_raw(haystack.as_bytes(), needle_lower.as_bytes()) {
            return true;
        }
        // Only U+0130 ('İ' -> "i\u{0307}") and U+212A ('K' -> "k") lowercase from non-ASCII to ASCII.
        if haystack.is_ascii()
            || !may_fold_non_ascii
            || (!haystack.contains('\u{0130}') && !haystack.contains('\u{212A}'))
        {
            return false;
        }
    } else if haystack.is_ascii() {
        return false;
    }
    if haystack.contains('\u{03A3}') {
        return haystack.to_lowercase().contains(needle_lower);
    }
    scratch.clear();
    for ch in haystack.chars() {
        for lc in ch.to_lowercase() {
            scratch.push(lc);
        }
    }
    scratch.contains(needle_lower)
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

/// Monotonic ticket for an asynchronous local/SMB folder refresh (`scan_local_or_share`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalRefreshTicket {
    pub generation: u64,
    pub folder: PathBuf,
}

impl LocalRefreshTicket {
    pub fn run_scan(&self) -> ScanResult {
        library::scan_local_or_share(&self.folder)
    }
}

/// Maps a persisted favorite `(MediaUri, optional recent_title)` into a [`CatalogItem`].
pub fn fav_uri_to_catalog_item((uri, known_title): (MediaUri, Option<String>)) -> CatalogItem {
    match &uri {
        MediaUri::Local(p) if p.is_dir() => CatalogItem::from_local_folder(&FolderEntry {
            name: uri.display_name(),
            path: p.clone(),
        }),
        MediaUri::Local(p) => {
            let fallback_kind = CatalogItemKind::Media(library::kind_of(p).unwrap_or(Kind::Video));
            library::entry_from_path(p.clone())
                .map(|e| CatalogItem::from_local_entry(&e))
                .unwrap_or_else(|| CatalogItem {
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
        self.counts.favorite = favorites.len();
        if self.favorite_uris != favorites {
            self.favorite_uris = favorites;
            self.favorite_items.clear();
            self.favorite_scan_generation = self.favorite_scan_generation.wrapping_add(1);
            self.favorite_scan_in_flight = None;
            if self.filter == MediaFilter::FavoritesOnly {
                self.built_rows_key = None;
            }
            return true;
        }
        false
    }

    fn current_source_key(&self, plugins: &PluginController) -> BuiltSourceKey {
        match &self.active_source {
            ActiveSource::Local => BuiltSourceKey {
                base: BuiltSourceBase::Local(self.local_source_rev),
                sort: Some((self.sort_by, self.sort_order)),
            },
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
        let (has_up_row, up_parent) =
            if trimmed.is_empty() && self.filter == MediaFilter::All && !photo_filter.active() {
                match &self.active_source {
                    ActiveSource::Local => (
                        self.local_dir.folder().and_then(Path::parent).is_some(),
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
                self.favorite_scan_generation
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
        self.uri_slots.get_or_init(|| {
            let mut map: HashMap<MediaUri, CatalogItemSlot> =
                HashMap::with_capacity(self.items.len());
            let mut playable_pos = 0usize;
            let mut photo_index = 0usize;
            for (row_index, row) in self.rows.iter().enumerate() {
                let DirRow::Item(item) = row else {
                    continue;
                };
                let (p_pos, ph_ix) = if !item.is_folder() {
                    let pp = playable_pos;
                    playable_pos += 1;
                    let ph = if item.media_kind() == Some(Kind::Photo)
                        && item.uri.as_local_path().is_some()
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
                map.entry(item.uri.clone())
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
            self.current_playable_number = None;
            self.filmstrip_index = 0;
            return;
        };
        if let Some(&slot) = self.uri_slots().get(cur) {
            self.current_playable_number = slot.playable_pos.map(|p| p + 1);
            self.filmstrip_index = slot.photo_index.unwrap_or(0);
            if slot.playable_pos.is_some() {
                self.capture_play_source(cur);
            }
        } else {
            self.current_playable_number = None;
            self.filmstrip_index = 0;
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
        let source_unchanged = self.built_source_key.as_ref() == Some(&next_source_key);

        if !source_unchanged {
            self.capture_sort = Default::default();
            let can_resort_in_place = self.built_source_base.as_ref()
                == Some(&next_source_key.base)
                && next_source_key.sort.is_some();
            if can_resort_in_place {
                if let Some((by, order)) = next_source_key.sort {
                    sort_catalog_items_with_order(&mut self.sorted_source_items, by, order);
                }
            } else {
                let mut source_items: Vec<CatalogItem> = match &self.active_source {
                    ActiveSource::Local => self.local_dir.to_catalog_items(),
                    ActiveSource::Plugin(view) => plugins
                        .source_entries(&view.source_id)
                        .map(|entry| {
                            catalog_item_from_source_entry(&view.plugin_id, &view.source_id, entry)
                        })
                        .collect(),
                };
                if let Some((by, order)) = next_source_key.sort {
                    sort_catalog_items_with_order(&mut source_items, by, order);
                }

                let (mut videos, mut audio, mut photos) = (0, 0, 0);
                for item in &source_items {
                    match item.media_kind() {
                        Some(Kind::Video) => videos += 1,
                        Some(Kind::Audio) => audio += 1,
                        Some(Kind::Photo) => photos += 1,
                        None => {}
                    }
                }
                self.counts.video = videos;
                self.counts.audio = audio;
                self.counts.photo = photos;
                self.sorted_source_items = source_items;
            }
            self.built_source_base = Some(next_source_key.base.clone());
            self.built_source_key = Some(next_source_key.clone());
            self.built_rows_key = None;
        }

        let next_rows_key = self.current_rows_key(next_source_key);
        if self.built_rows_key.as_ref() == Some(&next_rows_key) {
            self.sync_current_selection(effective_uri);
            return;
        }
        self.filter_rows_with_key(effective_uri, Some(next_rows_key));
    }

    /// Re-filters `rows`, `items`, `playable_count`, and `current_playable_number` using the
    /// active `filter` and `search_query`.
    pub fn filter_rows(&mut self, current_uri: Option<&MediaUri>) {
        let next_rows_key = self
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
        let needle_lower = if effective_query.is_empty() {
            String::new()
        } else {
            effective_query.to_lowercase()
        };
        let ascii_needle = needle_lower.is_ascii();
        let may_fold_non_ascii = ascii_needle
            && needle_lower
                .as_bytes()
                .iter()
                .any(|&b| b == b'i' || b == b'k');
        let has_query = !needle_lower.is_empty();

        let raw_items = if self.filter == MediaFilter::FavoritesOnly {
            &self.favorite_items
        } else {
            &self.sorted_source_items
        };

        let est_cap = if has_query {
            (raw_items.len() / 8).max(16).min(raw_items.len())
        } else {
            raw_items.len()
        };
        let mut rows = Vec::with_capacity(est_cap + 2);
        let mut items = Vec::with_capacity(est_cap);
        if trimmed.is_empty() && self.filter == MediaFilter::All && !photo_filter.active() {
            match &self.active_source {
                ActiveSource::Local => {
                    if let Some(parent) = self.local_dir.folder().and_then(Path::parent) {
                        rows.push(DirRow::Up {
                            parent_local: Some(parent.to_path_buf()),
                            parent_plugin: None,
                        });
                    }
                }
                ActiveSource::Plugin(ps) => {
                    let at_sub = ps.parent_id.is_some()
                        || ps
                            .folder_id
                            .as_deref()
                            .is_some_and(|f| !f.is_empty() && f != "/");
                    if at_sub {
                        rows.push(DirRow::Up {
                            parent_local: None,
                            parent_plugin: Some((
                                ps.plugin_id.clone(),
                                ps.source_id.clone(),
                                ps.parent_id.clone(),
                            )),
                        });
                    }
                }
            }
        }

        let store = &self.store;
        let media_filter = self.filter;
        let current_local = current_uri.and_then(MediaUri::as_local_path);
        let mut playable_indices = Vec::with_capacity(items.capacity());
        let mut current_playable_number = None;
        let mut photo_paths = Vec::new();
        let mut filmstrip_index = 0;
        let mut scratch = String::new();

        for item in raw_items {
            let type_ok = match media_filter {
                MediaFilter::All => true,
                MediaFilter::Video => item.media_kind() == Some(Kind::Video),
                MediaFilter::Photo => item.media_kind() == Some(Kind::Photo),
                MediaFilter::Audio => item.media_kind() == Some(Kind::Audio),
                MediaFilter::FavoritesOnly => store.is_favorite(&item.uri),
            };
            if !type_ok
                || (photo_filter.active()
                    && (item.media_kind() != Some(Kind::Photo)
                        || !photo_filter.matches(&item.uri, store)))
            {
                continue;
            }
            if has_query
                && !contains_case_insensitive(
                    &item.name,
                    &needle_lower,
                    ascii_needle,
                    may_fold_non_ascii,
                    &mut scratch,
                )
                && !item.subtitle.as_deref().is_some_and(|sub| {
                    contains_case_insensitive(
                        sub,
                        &needle_lower,
                        ascii_needle,
                        may_fold_non_ascii,
                        &mut scratch,
                    )
                })
            {
                continue;
            }

            let item_ix = items.len();
            if !item.is_folder() {
                let p_ix = playable_indices.len();
                playable_indices.push(item_ix);
                if current_playable_number.is_none() && current_uri == Some(&item.uri) {
                    current_playable_number = Some(p_ix + 1);
                }
                if item.media_kind() == Some(Kind::Photo)
                    && let Some(path) = item.uri.as_local_path()
                {
                    let px = photo_paths.len();
                    if current_local == Some(path) {
                        filmstrip_index = px;
                    }
                    photo_paths.push(path.to_path_buf());
                }
            }
            let cloned = item.clone();
            rows.push(DirRow::Item(cloned.clone()));
            items.push(cloned);
        }

        if let ActiveSource::Plugin(ps) = &self.active_source
            && let Some(np) = &ps.next_page
            && self.filter != MediaFilter::FavoritesOnly
        {
            rows.push(DirRow::LoadMore {
                plugin_id: ps.plugin_id.clone(),
                source_id: ps.source_id.clone(),
                folder_id: ps.folder_id.clone(),
                next_page: np.clone(),
            });
        }
        let same_playables = self.playable_indices.len() == playable_indices.len()
            && self
                .playable_indices
                .iter()
                .zip(playable_indices.iter())
                .all(|(&old_ix, &new_ix)| self.items[old_ix].uri == items[new_ix].uri);
        self.playable_count = playable_indices.len();
        self.playable_indices = playable_indices;
        if !same_playables {
            self.catalog_shuffle_plan.clear();
        }
        self.uri_slots = OnceLock::new();
        self.items = items;
        self.current_playable_number = current_playable_number;
        self.photo_paths = photo_paths;
        self.filmstrip_index = filmstrip_index;
        self.rows = rows;
        self.built_rows_key = rows_key;
        if let (Some(_), Some(cur)) = (self.current_playable_number, current_uri) {
            self.capture_play_source(cur);
        }
    }

    /// Remembers the active view's playable list as the source `Next` follows, once the
    /// current item is found in it. Re-captures only when the list actually changed.
    fn capture_play_source(&mut self, current: &MediaUri) {
        let same = self.play_source.as_ref().is_some_and(|src| {
            src.positions.contains_key(current)
                && src.items.len() == self.playable_indices.len()
                && src
                    .items
                    .iter()
                    .zip(&self.playable_indices)
                    .all(|(a, &ix)| a.uri == self.items[ix].uri)
        });
        if same {
            return;
        }
        let items: Vec<CatalogItem> = self
            .playable_indices
            .iter()
            .map(|&ix| self.items[ix].clone())
            .collect();
        let mut positions = HashMap::with_capacity(items.len());
        for (pos, item) in items.iter().enumerate() {
            positions.entry(item.uri.clone()).or_insert(pos);
        }
        self.play_source = Some(super::PlaySource {
            title: self.sidebar_header_title(),
            items,
            positions,
            shuffle_seed: self.catalog_shuffle_seed,
            shuffle_plan: self.catalog_shuffle_plan.clone(),
        });
    }

    pub fn set_filter(&mut self, filter: MediaFilter, current_uri: Option<&MediaUri>) {
        if !self.photo_filter.active() && self.filter == filter && self.built_rows_key.is_some() {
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
        if self.search_query == query && self.built_rows_key.is_some() {
            self.sync_current_selection(current_uri);
            return;
        }
        self.search_query = query;
        self.filter_rows(current_uri);
    }

    pub fn clear_search_query(&mut self, current_uri: Option<&MediaUri>) {
        if self.search_query.is_empty() && self.built_rows_key.is_some() {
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
        if self.active_source.is_local() {
            let next = next_sort_mode(self.sort_by, self.sort_order);
            let (next_by, next_ord) = if next.0 == SortBy::DateTaken
                && (self.counts.photo == 0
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
            self.capture_sort = Default::default();
            self.local_dir = dir;
            self.local_source_rev = self.local_source_rev.wrapping_add(1);
            self.built_rows_key = None;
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

    /// Issues a monotonic [`LocalRefreshTicket`] if a local folder is currently active.
    pub fn begin_local_directory_refresh(&mut self) -> Option<LocalRefreshTicket> {
        if !self.active_source.is_local() {
            return None;
        }
        let folder = self.local_dir.folder()?.to_path_buf();
        let generation = self.bump_dir_generation();
        self.active_local_refresh = Some((generation, folder.clone()));
        Some(LocalRefreshTicket { generation, folder })
    }

    /// Commits a completed background folder scan if and only if its `ticket` still matches
    /// the current `dir_generation`, active local folder, and non-pending media state.
    /// Late/stale scans are silently discarded (`false`).
    #[allow(clippy::too_many_arguments)]
    pub fn finish_local_directory_refresh(
        &mut self,
        ticket: &LocalRefreshTicket,
        scan: ScanResult,
        media_load_pending: bool,
        plugins: &PluginController,
        current_uri: Option<&MediaUri>,
        current_local: Option<&Path>,
    ) -> bool {
        let valid = !media_load_pending
            && self.dir_generation == ticket.generation
            && self.active_source.is_local()
            && self.local_dir.folder() == Some(ticket.folder.as_path())
            && self
                .active_local_refresh
                .as_ref()
                .is_some_and(|(g, f)| *g == ticket.generation && f == &ticket.folder);
        if !valid {
            return false;
        }
        self.active_local_refresh = None;
        self.local_dir = Arc::new(LocalDirectory {
            folder: Some(ticket.folder.clone()),
            entries: scan.entries,
            subfolders: scan.subfolders,
        });
        self.local_source_rev = self.local_source_rev.wrapping_add(1);
        self.built_rows_key = None;
        self.rebuild_rows(plugins, current_uri, current_local);
        true
    }

    /// Prepares a background [`FavoriteScanJob`] when `FavoritesOnly` is active and uncached.
    pub fn begin_favorite_scan(&mut self) -> Option<FavoriteScanJob> {
        if self.filter != MediaFilter::FavoritesOnly
            || self.favorite_scan_in_flight.is_some()
            || !self.favorite_items.is_empty()
            || self.favorite_uris.is_empty()
        {
            return None;
        }
        let generation = self.favorite_scan_generation;
        let uris = self
            .favorite_uris
            .iter()
            .map(|u| (u.clone(), self.store.recent_title(u).map(str::to_owned)))
            .collect();
        self.favorite_scan_in_flight = Some(generation);
        Some(FavoriteScanJob { generation, uris })
    }

    /// Accepts a completed favorite scan if its `generation` matches `favorite_scan_generation`.
    /// Stale results from superseded favorite sets are silently discarded (`false`).
    pub fn finish_favorite_scan(
        &mut self,
        completed: CompletedFavoriteScan,
        current_uri: Option<&MediaUri>,
    ) -> bool {
        if self.favorite_scan_in_flight != Some(completed.generation)
            || completed.generation != self.favorite_scan_generation
        {
            return false;
        }
        self.favorite_scan_in_flight = None;
        self.favorite_items = completed.items;
        if self.filter == MediaFilter::FavoritesOnly {
            self.filter_rows(current_uri);
        }
        true
    }

    /// Returns the row index matching `current_uri` for scroll-to-current navigation in O(1).
    pub fn current_row_index(&self, current_uri: Option<&MediaUri>) -> Option<usize> {
        let cur = current_uri?;
        self.uri_slots().get(cur).map(|slot| slot.row_index)
    }

    /// The visible photo index may lead the committed selection during key repeat.
    pub(crate) fn photo_index(&self, path: &Path) -> Option<usize> {
        let current = self.filmstrip_index();
        if self.photo_paths.get(current).is_some_and(|p| p == path) {
            return Some(current);
        }
        self.uri_slots().get(&MediaUri::from(path))?.photo_index
    }

    /// A photo-only step never consumes a pending queue insertion or changes the user's filter.
    /// Use the in-flight path for rapid key repeats, which can be ahead of the displayed selection.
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
                uri: next.uri.clone(),
                title: Some(next.title.clone()),
            });
        }
        if let Some(path) = current.as_local_path() {
            let photos = &self.photo_paths;
            let next = match self.photo_index(path) {
                Some(pos) if photos.len() > 1 => {
                    (pos as isize + dir).rem_euclid(photos.len() as isize) as usize
                }
                Some(_) => return None,
                None => self.step_from_excluded_photo(current, dir)?,
            };
            return Some(StepAction::OpenMediaUri {
                uri: MediaUri::Local(photos[next].clone()),
                title: None,
            });
        }
        // Only catalog entries advertise a trustworthy media kind and stream variants.
        // Never guess from a plugin playlist title or fall through to another source.
        let pos = self.uri_slots().get(current)?.playable_pos?;
        let len = self.playable_indices.len();
        (1..len).find_map(|distance| {
            let ix = (pos as isize + dir * distance as isize).rem_euclid(len as isize) as usize;
            let item = &self.items[self.playable_indices[ix]];
            (item.media_kind() == Some(Kind::Photo) && &item.uri != current)
                .then(|| StepAction::OpenCatalogItem(item.clone()))
        })
    }

    /// A full, center-outward decode window even when the visible slice is pinned to either end.
    pub(crate) fn prioritized_filmstrip_window(
        &self,
        selection: Option<usize>,
        filmstrip_enabled: bool,
    ) -> Vec<PathBuf> {
        let len = self.photo_paths.len();
        let Some(cur) = selection.filter(|&i| filmstrip_enabled && len >= 2 && i < len) else {
            return Vec::new();
        };
        let count = len.min(13);
        let start = cur.saturating_sub(count / 2).min(len - count);
        let end = start + count;
        let mut prioritized = Vec::with_capacity(count);
        prioritized.push(self.photo_paths[cur].clone());
        for d in 1..count {
            if cur + d < end {
                prioritized.push(self.photo_paths[cur + d].clone());
            }
            if d <= cur - start {
                prioritized.push(self.photo_paths[cur - d].clone());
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
                .and_then(|u| self.queue.position_of(u))
                .map_or_else(|| "—".to_string(), |i| (i + 1).to_string());
            return (pos, self.queue.len().to_string());
        }
        let standalone_remote = self.current_playable_number.is_none()
            && !has_local_current
            && self.active_source.is_local()
            && self.filter != MediaFilter::FavoritesOnly;
        if standalone_remote {
            if has_any_session_uri {
                ("1".to_string(), "1".to_string())
            } else {
                ("—".to_string(), "0".to_string())
            }
        } else {
            let pos = self
                .current_playable_number
                .map_or_else(|| "—".to_string(), |number| number.to_string());
            (pos, self.playable_count.to_string())
        }
    }
}
