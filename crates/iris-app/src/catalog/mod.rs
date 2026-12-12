//! Headless [`CatalogController`] vertical slice: single authoritative owner of
//! directory catalog browsing, filter/sort/search state, monotonic async request
//! generations, cross-source [`PlayQueue`], pinned [`LocationStore`] bookmarks,
//! and [`Store`] persistence (`last_save`, flush intents, and completion receipts).
//!
//! Intentionally free of `gpui` types (`RenderImage`, `Task`, `UniformListScrollHandle`),
//! window visibility flags, and UI repaint scheduling policies.

mod navigation;
mod persistence;
mod photo_filter;
mod photo_prefetch;
mod playlist;
mod sync;
mod taken;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use iris_base::net::http_client::HttpCancel;
use iris_core::bookmarks::{LocationStore, PinnedBookmark};
pub use iris_core::catalog::QueueOrder;
use iris_core::catalog::{
    CatalogItem, LocalDirectory, MediaFilter, PlayQueue, QueueItem, SidebarMode,
};
use iris_core::library::{ScanResult, SortBy, SortOrder};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::store::{QueueStore, Store};

use crate::plugins::{ActiveSource, PluginController};

pub use navigation::{
    BookmarkAction, DirectStreamTarget, OpenBatchPlan, OpenMediaBatchAction, StepAction,
    can_step_queue, parse_direct_stream_input, parse_direct_stream_input_for, plan_open_paths,
    resolve_queue_paths,
};
pub use persistence::{SAVE_EVERY, StoreFlushIntent, StoreFlushReceipt};
pub use photo_filter::{PhotoColorFilter, PhotoFilter, PhotoRatingFilter};
pub use photo_prefetch::{
    CachedPhotoEntry, DEFAULT_PHOTO_CACHE_BYTES, PhotoPrefetchPlan, PhotoPrefetchRole,
    PhotoPrefetchSlot, compute_photo_prefetch_plan,
};
pub use playlist::{
    PlaylistExportOutcome, PlaylistImportOutcome, default_playlist_export_dir,
    ensure_m3u8_extension, export_queue_to_m3u8_file, load_playlist_from_path,
    playlist_entries_to_queue_items,
};
pub use sync::{
    CompletedFavoriteScan, FavoriteScanJob, LocalRefreshTicket, fav_uri_to_catalog_item,
};
pub use taken::{CaptureSortJob, CompletedCaptureSort};

use persistence::StoreFlushState;
use sync::{BuiltRowsKey, BuiltSourceBase, BuiltSourceKey, CatalogItemSlot};

/// Pure domain row model driving the unified `Files` virtual list across local
/// folders, `MediaSource` plugins, and favorites.
#[derive(Clone, Debug, PartialEq)]
pub enum DirRow {
    Up {
        parent_local: Option<PathBuf>,
        parent_plugin: Option<(String, String, Option<String>)>,
    },
    Item(CatalogItem),
    LoadMore {
        plugin_id: String,
        source_id: String,
        folder_id: Option<String>,
        next_page: String,
    },
}

/// Per-category item counts across the active catalog source and favorites store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CatalogCounts {
    pub video: usize,
    pub audio: usize,
    pub photo: usize,
    pub favorite: usize,
}

impl CatalogCounts {
    pub const fn total_media(self) -> usize {
        self.video + self.audio + self.photo
    }
}

/// Playable list captured from the view the current item was started in, so `Next`
/// keeps following that list while the user browses other folders.
#[derive(Debug, Default)]
struct PlaySource {
    title: String,
    items: Vec<CatalogItem>,
    positions: HashMap<MediaUri, usize>,
    shuffle_seed: u64,
    shuffle_plan: Vec<usize>,
}

/// Where playback returns once queued items that cut in (插队) have all played, or when
/// stepping `Previous` back out of the cut-in queue.
#[derive(Clone, Debug)]
struct QueueReturn {
    /// Source item that was playing when the queue cut in.
    anchor: MediaUri,
    /// Optional display title of the anchor item for direct `OpenMediaUri` fallbacks.
    anchor_title: Option<String>,
    /// Plugin playlist entry of the anchor itself, captured up front so `Previous` can
    /// re-open it even after the host drops the live plugin playlist for a non-plugin queue item.
    plugin_anchor: Option<(String, iris_api::v2::source::PlaylistEntry)>,
    /// Next entry of the plugin playlist the anchor came from, captured up front because
    /// the host drops that playlist as soon as a non-plugin queue item opens.
    plugin_next: Option<(String, iris_api::v2::source::PlaylistEntry)>,
    /// Length of `CatalogController::queue_played` when this cut-in began, so `Previous`
    /// steps back only through items played during this cut-in before returning to `anchor`.
    played_base: usize,
}

/// Session-only cap on the 已播放 (played queue items) list.
const QUEUE_PLAYED_CAP: usize = 50;

/// RAII guard cancelling an in-flight remote stream probe on replacement or drop.
struct RemoteLoadCancel(HttpCancel);

impl Drop for RemoteLoadCancel {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Single authoritative owner of directory browsing, playback queue, bookmarks,
/// and media-record persistence across an application window.
/// Default sidebar page when opening the sidebar without an explicit user or preset choice:
/// `Playlist` while media is loaded/loading, and `Browse` when idle/empty.
pub const fn default_sidebar_mode(has_active_media: bool) -> SidebarMode {
    if has_active_media {
        SidebarMode::Playlist
    } else {
        SidebarMode::Browse
    }
}

pub struct CatalogController {
    sidebar_mode: SidebarMode,
    sidebar_mode_explicit: bool,
    active_source: ActiveSource,
    local_dir: LocalDirectory,
    filter: MediaFilter,
    photo_filter: PhotoFilter,
    sort_by: SortBy,
    sort_order: SortOrder,
    plugin_sort_override: Option<(SortBy, SortOrder)>,
    search_query: String,
    rows: Vec<DirRow>,
    items: Vec<CatalogItem>,
    playable_indices: Vec<usize>,
    catalog_shuffle_seed: u64,
    catalog_shuffle_plan: Vec<usize>,
    play_source: Option<PlaySource>,
    queue_return: Option<QueueReturn>,
    queue_played: Vec<QueueItem>,
    uri_slots: OnceLock<HashMap<MediaUri, CatalogItemSlot>>,
    playable_count: usize,
    current_playable_number: Option<usize>,
    sorted_source_items: Vec<CatalogItem>,
    capture_sort: taken::CaptureSort,
    local_source_rev: u64,
    built_source_base: Option<BuiltSourceBase>,
    built_source_key: Option<BuiltSourceKey>,
    built_rows_key: Option<BuiltRowsKey>,
    favorite_uris: Vec<MediaUri>,
    favorite_items: Vec<CatalogItem>,
    photo_paths: Vec<PathBuf>,
    filmstrip_index: usize,
    counts: CatalogCounts,
    dir_generation: u64,
    active_local_refresh: Option<(u64, PathBuf)>,
    favorite_scan_generation: u64,
    favorite_scan_in_flight: Option<u64>,
    remote_load: Option<RemoteLoadCancel>,
    remote_work_slot: Arc<futures::lock::Mutex<()>>,
    queue: PlayQueue,
    queue_before_privacy: Option<PlayQueue>,
    queue_store: QueueStore,
    locations: LocationStore,
    store: Store,
    last_save: Instant,
    flush_state: StoreFlushState,
    locale: UiLocale,
}

impl CatalogController {
    /// Loads [`LocationStore`] and [`Store`] from the default application data directory.
    pub fn load(
        sidebar_mode: SidebarMode,
        sort_by: SortBy,
        sort_order: SortOrder,
        now: Instant,
    ) -> Self {
        Self::with_stores(
            LocationStore::load(),
            Store::load(),
            sidebar_mode,
            sort_by,
            sort_order,
            now,
        )
    }

    /// Constructs a [`CatalogController`] from explicit [`LocationStore`] and [`Store`] instances
    /// (used by isolated headless tests without touching user data directories).
    pub fn with_stores(
        locations: LocationStore,
        store: Store,
        sidebar_mode: SidebarMode,
        sort_by: SortBy,
        sort_order: SortOrder,
        now: Instant,
    ) -> Self {
        let favorites = store.favorites();
        let favorite_count = favorites.len();
        let queue_store = store
            .backing_dir()
            .map(|dir| QueueStore::load_from(&dir.join("queue.json")))
            .unwrap_or_else(QueueStore::in_memory);
        let queue = queue_store.to_play_queue();
        Self {
            sidebar_mode,
            sidebar_mode_explicit: false,
            active_source: ActiveSource::Local,
            local_dir: LocalDirectory::default(),
            filter: MediaFilter::All,
            photo_filter: PhotoFilter::default(),
            sort_by,
            sort_order,
            plugin_sort_override: None,
            search_query: String::new(),
            rows: Vec::new(),
            items: Vec::new(),
            playable_indices: Vec::new(),
            catalog_shuffle_seed: 0,
            catalog_shuffle_plan: Vec::new(),
            play_source: None,
            queue_return: None,
            queue_played: Vec::new(),
            uri_slots: OnceLock::new(),
            playable_count: 0,
            current_playable_number: None,
            sorted_source_items: Vec::new(),
            capture_sort: Default::default(),
            local_source_rev: 0,
            built_source_base: None,
            built_source_key: None,
            built_rows_key: None,
            favorite_uris: favorites,
            favorite_items: Vec::new(),
            photo_paths: Vec::new(),
            filmstrip_index: 0,
            counts: CatalogCounts {
                favorite: favorite_count,
                ..CatalogCounts::default()
            },
            dir_generation: 0,
            active_local_refresh: None,
            favorite_scan_generation: 0,
            favorite_scan_in_flight: None,
            remote_load: None,
            remote_work_slot: Arc::new(futures::lock::Mutex::new(())),
            queue,
            queue_before_privacy: None,
            queue_store,
            locations,
            store,
            last_save: now,
            flush_state: StoreFlushState::default(),
            locale: UiLocale::default(),
        }
    }

    pub fn set_locale(&mut self, locale: UiLocale) {
        self.locale = locale;
    }

    pub const fn locale(&self) -> UiLocale {
        self.locale
    }

    pub fn sidebar_mode(&self) -> SidebarMode {
        self.sidebar_mode
    }

    pub fn is_sidebar_mode_explicit(&self) -> bool {
        self.sidebar_mode_explicit
    }

    pub fn set_sidebar_mode(&mut self, mode: SidebarMode) {
        self.sidebar_mode = mode;
        self.sidebar_mode_explicit = true;
    }

    /// Applies the default page rule when opening the sidebar without an explicit user or
    /// preset page choice: `Playlist` when media is actively playing/loaded, else `Browse`.
    pub fn apply_default_sidebar_mode_on_open(&mut self, has_active_media: bool) -> SidebarMode {
        if !self.sidebar_mode_explicit {
            self.sidebar_mode = default_sidebar_mode(has_active_media);
        }
        self.sidebar_mode
    }

    pub fn cycle_sidebar_mode(&mut self) -> SidebarMode {
        let next = self.sidebar_mode.cycled();
        self.set_sidebar_mode(next);
        next
    }

    pub fn active_source(&self) -> &ActiveSource {
        &self.active_source
    }

    pub fn local_dir(&self) -> &LocalDirectory {
        &self.local_dir
    }

    pub fn filter(&self) -> MediaFilter {
        self.filter
    }

    pub fn sort_by(&self) -> SortBy {
        self.sort_by
    }

    pub fn sort_order(&self) -> SortOrder {
        self.sort_order
    }

    /// Returns the effective sort mode for the active catalog view, or `None` when a
    /// remote plugin source is displaying entries in its native server/feed order.
    pub fn active_sort(&self) -> Option<(SortBy, SortOrder)> {
        match self.active_source {
            ActiveSource::Local => Some((self.sort_by, self.sort_order)),
            ActiveSource::Plugin(_) => self.plugin_sort_override,
        }
    }

    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    pub fn rows(&self) -> &[DirRow] {
        &self.rows
    }

    pub fn items(&self) -> &[CatalogItem] {
        &self.items
    }

    pub fn playable_count(&self) -> usize {
        self.playable_count
    }

    pub fn current_playable_number(&self) -> Option<usize> {
        self.current_playable_number
    }

    pub fn favorite_items(&self) -> &[CatalogItem] {
        &self.favorite_items
    }

    pub fn photo_paths(&self) -> &[PathBuf] {
        &self.photo_paths
    }

    pub fn filmstrip_index(&self) -> usize {
        self.filmstrip_index
    }

    pub fn counts(&self) -> CatalogCounts {
        self.counts
    }

    pub fn dir_generation(&self) -> u64 {
        self.dir_generation
    }

    pub fn favorite_scan_generation(&self) -> u64 {
        self.favorite_scan_generation
    }

    pub fn is_favorite_scan_in_flight(&self) -> bool {
        self.favorite_scan_in_flight.is_some()
    }

    pub fn queue(&self) -> &PlayQueue {
        &self.queue
    }

    pub fn locations(&self) -> &LocationStore {
        &self.locations
    }

    pub fn bookmarks(&self) -> &[PinnedBookmark] {
        &self.locations.bookmarks
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn last_save(&self) -> Instant {
        self.last_save
    }

    pub fn has_remote_load(&self) -> bool {
        self.remote_load.is_some()
    }

    /// Starts a tracked remote stream preparation, cancelling any superseded load and
    /// returning its cancellation token plus the serialized header-probe mutex.
    pub fn begin_remote_load(&mut self) -> (HttpCancel, Arc<futures::lock::Mutex<()>>) {
        let cancel = HttpCancel::default();
        self.remote_load = Some(RemoteLoadCancel(cancel.clone()));
        (cancel, Arc::clone(&self.remote_work_slot))
    }

    /// Cancels any active remote stream preparation and returns `true` if one was active.
    pub fn cancel_remote_load(&mut self) -> bool {
        self.remote_load.take().is_some()
    }

    pub fn remote_work_slot(&self) -> &Arc<futures::lock::Mutex<()>> {
        &self.remote_work_slot
    }

    /// Splits mutable borrows of [`Store`] and [`ActiveSource`] for [`crate::PluginContext`],
    /// caller-paired with [`Self::reconcile_plugin_store_edits`] afterwards.
    pub fn plugin_context_parts_mut(&mut self) -> (&mut Store, &mut ActiveSource) {
        (&mut self.store, &mut self.active_source)
    }

    /// Executes `op` against [`PluginController`] with borrowed `store` and `active_source`,
    /// automatically reconciling any `Store` dirty-bit or `ActiveSource` generation transitions.
    pub fn with_plugin_parts<R>(
        &mut self,
        op: impl FnOnce(&mut Store, &mut ActiveSource) -> R,
    ) -> R {
        let was_plugin = !self.active_source.is_local();
        let out = op(&mut self.store, &mut self.active_source);
        if was_plugin && self.active_source.is_local() {
            self.plugin_sort_override = None;
            self.built_rows_key = None;
            self.bump_dir_generation();
        }
        self.reconcile_plugin_store_edits();
        out
    }

    pub(crate) fn bump_dir_generation(&mut self) -> u64 {
        self.dir_generation = self.dir_generation.wrapping_add(1);
        self.active_local_refresh = None;
        self.dir_generation
    }

    /// Re-Use cached `LocalDirectory` entries when opening another file in the same folder,
    /// avoiding redundant directory `stat` storms on slow SMB/UNC network shares.
    pub fn cached_parent_scan(&self, path: &Path) -> Option<(PathBuf, ScanResult)> {
        self.local_dir
            .folder()
            .filter(|folder| path.parent() == Some(*folder))
            .map(|folder| {
                (
                    folder.to_path_buf(),
                    ScanResult {
                        entries: self.local_dir.entries().to_vec(),
                        subfolders: self.local_dir.subfolders().to_vec(),
                    },
                )
            })
    }

    /// Reloads bookmarks (`locations.json`), `Store` (`records.tsv`/`recent.tsv`/annotations),
    /// and reconciles favorite URIs + in-flight flush state for cross-window sync.
    pub fn refresh_shared_stores(&mut self) -> bool {
        self.locations.reload();
        self.store.refresh_from_disk();
        self.invalidate_photo_filter();
        self.reconcile_plugin_store_edits();
        let next_favs = self.store.favorites();
        let favs_changed = self.favorite_uris != next_favs;
        if favs_changed {
            self.favorite_uris = next_favs;
            self.counts.favorite = self.favorite_uris.len();
            self.favorite_scan_generation = self.favorite_scan_generation.wrapping_add(1);
            self.favorite_scan_in_flight = None;
            self.built_rows_key = None;
        }
        favs_changed
    }

    /// Synchronizes `LocationStore` and catalog rows from a [`crate::PluginDomainChanges`] batch.
    pub fn apply_plugin_domain_changes(
        &mut self,
        d: crate::PluginDomainChanges,
        plugins: &PluginController,
        current_uri: Option<&MediaUri>,
        current_local: Option<&Path>,
    ) {
        if d.locations_reloaded {
            self.locations.reload();
        }
        if d.favorites_changed || d.catalog_changed {
            self.rebuild_rows(plugins, current_uri, current_local);
        }
    }
}

#[cfg(test)]
mod tests;
