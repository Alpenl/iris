//! Headless [`CatalogController`] vertical slice: single authoritative owner of
//! directory catalog browsing, filter/sort/search state, monotonic async request
//! generations, cross-source [`PlayQueue`], pinned [`LocationStore`] bookmarks,
//! and [`Store`] persistence (event-driven flush intents and completion receipts).
//!
//! Intentionally free of `gpui` types (`RenderImage`, `Task`, `UniformListScrollHandle`),
//! window visibility flags, and UI repaint scheduling policies.

mod navigation;
mod persistence;
mod photo_filter;
mod photo_prefetch;
mod playlist;
mod queue_visits;
mod sync;
mod taken;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use iris_base::net::http_client::HttpCancel;
use iris_core::archive::ArchiveDirectory;
use iris_core::bookmarks::{LocationStore, PinnedBookmark};
pub use iris_core::catalog::QueueOrder;
use iris_core::catalog::{
    CatalogItem, LocalDirectory, MediaFilter, PlayQueue, QueueItem, SidebarMode,
};
use iris_core::library::{SortBy, SortOrder};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::store::{QueueStore, Store};

use crate::plugins::{ActiveSource, PluginController};
use crate::state_util::{EpisodeGridLayout, ShufflePlan, SingleFlightSlot};

pub use navigation::{
    BookmarkAction, DirectStreamTarget, OpenBatchPlan, OpenMediaBatchAction, StepAction,
    StepOptions, can_step_queue, parse_direct_stream_input, plan_open_paths, resolve_queue_paths,
};
pub use persistence::{QueueReplaceError, StoreFlushIntent, StoreFlushReceipt};
pub use photo_filter::{PhotoColorFilter, PhotoFilter, PhotoRatingFilter};
pub use photo_prefetch::{
    CachedPhotoEntry, DEFAULT_PHOTO_CACHE_BYTES, PhotoPrefetchPlan, PhotoPrefetchRole,
    PhotoPrefetchSlot, compute_photo_prefetch_plan,
};
pub use playlist::{
    PlaylistExportOutcome, PlaylistImportOutcome, default_playlist_export_dir,
    export_queue_to_m3u8_file, load_playlist_from_path, playlist_entries_to_queue_items,
};
pub use sync::{
    CompletedFavoriteScan, FavoriteScanJob, LocalRefreshOutcome, LocalRefreshTicket,
    TrashedPhotoOutcome, fav_uri_to_catalog_item,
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

/// Identifies the catalog container that a captured [`PlaySource`] was built from,
/// so changing the filter on the same active directory invalidates stale snapshots
/// while browsing a different directory leaves the playing source untouched.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PlaySourceOrigin {
    LocalFolder(PathBuf),
    Archive(PathBuf),
    PluginFolder {
        plugin_id: String,
        source_id: String,
        folder_id: Option<String>,
    },
    Favorites,
}

/// Playable list captured from the view the current item was started in, so `Next`
/// keeps following that list while the user browses other folders.
#[derive(Debug, Default)]
struct PlaySource {
    title: String,
    origin: Option<PlaySourceOrigin>,
    items: Arc<Vec<CatalogItem>>,
    offset: usize,
    positions: HashMap<MediaUri, usize>,
    shuffle: ShufflePlan,
    episode_grid: OnceLock<Option<EpisodeGridLayout>>,
}

impl PlaySource {
    fn slice(&self) -> &[CatalogItem] {
        self.items.get(self.offset..).unwrap_or(&[])
    }
}

/// Cached shuffle permutation and $O(1)$ inverse `index -> slot` table for `PlayQueue`.
#[derive(Debug)]
pub(crate) struct QueueShuffleIndex {
    revision: u64,
    order: Vec<usize>,
    slot_for_index: Vec<u32>,
}

impl QueueShuffleIndex {
    fn build(revision: u64, order: Vec<usize>) -> Self {
        let mut slot_for_index = vec![u32::MAX; order.len()];
        for (slot, &ix) in order.iter().enumerate() {
            if let Some(cell) = slot_for_index.get_mut(ix) {
                *cell = slot as u32;
            }
        }
        Self {
            revision,
            order,
            slot_for_index,
        }
    }

    pub(crate) fn order(&self) -> &[usize] {
        &self.order
    }

    #[inline]
    pub(crate) fn slot_of(&self, index: usize) -> Option<usize> {
        let slot = *self.slot_for_index.get(index)?;
        (slot != u32::MAX).then_some(slot as usize)
    }
}

/// Tagged storage backing [`CatalogController::items`]: either borrows `sorted_source_items`
/// directly (unfiltered `All` view) or owns a filtered subset.
#[derive(Default)]
enum FilteredItems {
    #[default]
    Source,
    Owned(Vec<CatalogItem>),
}

/// Derived row, count, filmstrip, and lookup caches rebuilt from the active source and filters.
struct CatalogRowCache {
    up_row: Option<DirRow>,
    load_more_row: Option<DirRow>,
    rows: OnceLock<Vec<DirRow>>,
    filtered: FilteredItems,
    playable_indices: Vec<usize>,
    uri_slots: OnceLock<HashMap<MediaUri, CatalogItemSlot>>,
    playable_count: usize,
    current_playable_number: Option<usize>,
    sorted_source_items: Arc<Vec<CatalogItem>>,
    local_source_rev: u64,
    archive_source_rev: u64,
    built_source_base: Option<BuiltSourceBase>,
    built_source_key: Option<BuiltSourceKey>,
    built_rows_key: Option<BuiltRowsKey>,
    photo_uris: Vec<MediaUri>,
    filmstrip_index: usize,
    counts: CatalogCounts,
}

impl CatalogRowCache {
    fn new(favorite_count: usize) -> Self {
        Self {
            up_row: None,
            load_more_row: None,
            rows: OnceLock::new(),
            filtered: FilteredItems::Owned(Vec::new()),
            playable_indices: Vec::new(),
            uri_slots: OnceLock::new(),
            playable_count: 0,
            current_playable_number: None,
            sorted_source_items: Arc::new(Vec::new()),
            local_source_rev: 0,
            archive_source_rev: 0,
            built_source_base: None,
            built_source_key: None,
            built_rows_key: None,
            photo_uris: Vec::new(),
            filmstrip_index: 0,
            counts: CatalogCounts {
                favorite: favorite_count,
                ..CatalogCounts::default()
            },
        }
    }

    fn items(&self) -> &[CatalogItem] {
        match &self.filtered {
            FilteredItems::Source => self.sorted_source_items.as_slice(),
            FilteredItems::Owned(items) => items,
        }
    }

    fn rows(&self) -> &[DirRow] {
        self.rows.get_or_init(|| {
            let items = self.items();
            let cap = items.len()
                + usize::from(self.up_row.is_some())
                + usize::from(self.load_more_row.is_some());
            let mut out = Vec::with_capacity(cap);
            if let Some(up) = &self.up_row {
                out.push(up.clone());
            }
            out.extend(items.iter().cloned().map(DirRow::Item));
            if let Some(more) = &self.load_more_row {
                out.push(more.clone());
            }
            out
        })
    }

    fn invalidate_uri_slots(&mut self) {
        self.uri_slots = OnceLock::new();
    }
}

/// Generation-fenced and coalescing async job trackers owned by [`CatalogController`].
struct CatalogJobs {
    local_refresh: SingleFlightSlot<PathBuf>,
    favorite_scan: SingleFlightSlot<()>,
    capture_sort: taken::CaptureSortTracker,
    remote_load: Option<RemoteLoadCancel>,
    remote_work_slot: Arc<futures::lock::Mutex<()>>,
    flush: StoreFlushState,
}

impl Default for CatalogJobs {
    fn default() -> Self {
        Self {
            local_refresh: SingleFlightSlot::default(),
            favorite_scan: SingleFlightSlot::default(),
            capture_sort: taken::CaptureSortTracker::default(),
            remote_load: None,
            remote_work_slot: Arc::new(futures::lock::Mutex::new(())),
            flush: StoreFlushState::default(),
        }
    }
}

/// Where playback returns once queued items that cut in (插队) have all played, or when
/// stepping `Previous` back out of the cut-in queue.
struct QueueReturn {
    /// Keep the removed occurrence's metadata until it enters history.
    removed: Option<PlayedQueueItem>,
    /// Opening reserves a position but does not authorize consumption.
    awaiting_load: bool,
    /// Source item that was playing when the queue cut in.
    anchor: MediaUri,
    /// Optional display title of the anchor item for direct `OpenMediaUri` fallbacks.
    anchor_title: Option<String>,
    /// The exact source and occurrence are revalidated before returning.
    source: ReturnSource,
    /// Length of `CatalogController::queue_played` when this cut-in began, so `Previous`
    /// steps back only through items played during this cut-in before returning to `anchor`.
    played_base: usize,
}

#[derive(Clone, Copy, Debug)]
enum ReturnSource {
    Plugin { revision: u64, index: usize },
    Catalog { revision: u64 },
    Standalone,
}

/// A consumed item owns the exact authorization and budget it had when queued.
/// A later insertion can have the same URI but a different source row.
#[derive(Clone)]
pub(crate) struct PlayedQueueItem {
    pub(crate) item: QueueItem,
    metadata: Option<crate::plugins::QueuedSourceEntry>,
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
    local_dir: Arc<LocalDirectory>,
    archive_dir: Option<Arc<ArchiveDirectory>>,
    filter: MediaFilter,
    photo_filter: PhotoFilter,
    sort_by: SortBy,
    sort_order: SortOrder,
    plugin_sort_override: Option<(SortBy, SortOrder)>,
    search_query: String,
    cache: CatalogRowCache,
    catalog_shuffle: ShufflePlan,
    play_source_revision: u64,
    /// Explicit source selection wins over URI membership in the manual queue.
    selected_source: Option<crate::plugins::SelectedSource>,
    play_source: Option<PlaySource>,
    queue_return: Option<QueueReturn>,
    queue_played: Vec<PlayedQueueItem>,
    queue_metadata: HashMap<MediaUri, crate::plugins::QueuedSourceEntry>,
    favorite_uris: Vec<MediaUri>,
    favorite_uri_set: HashSet<MediaUri>,
    favorite_items: Vec<CatalogItem>,
    jobs: CatalogJobs,
    queue: PlayQueue,
    queue_shuffle_cache: Mutex<Option<Arc<QueueShuffleIndex>>>,
    queue_before_privacy: Option<PlayQueue>,
    current_media_private: bool,
    queue_store: QueueStore,
    locations: LocationStore,
    store: Store,
    locale: UiLocale,
}

impl CatalogController {
    /// Loads [`LocationStore`] and [`Store`] from the default application data directory.
    pub fn load(sidebar_mode: SidebarMode, sort_by: SortBy, sort_order: SortOrder) -> Self {
        Self::with_stores(
            LocationStore::load(),
            Store::load(),
            sidebar_mode,
            sort_by,
            sort_order,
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
    ) -> Self {
        let favorites = store.favorites();
        let favorite_count = favorites.len();
        let favorite_uri_set: HashSet<MediaUri> = favorites.iter().cloned().collect();
        let queue_store = store
            .backing_dir()
            .map(|dir| QueueStore::load_from(&dir.join("queue.json")))
            .unwrap_or_else(QueueStore::in_memory);
        let queue = queue_store.to_play_queue();
        Self {
            sidebar_mode,
            sidebar_mode_explicit: false,
            active_source: ActiveSource::Local,
            local_dir: Arc::default(),
            archive_dir: None,
            filter: MediaFilter::All,
            photo_filter: PhotoFilter::default(),
            sort_by,
            sort_order,
            plugin_sort_override: None,
            search_query: String::new(),
            cache: CatalogRowCache::new(favorite_count),
            catalog_shuffle: ShufflePlan::default(),
            play_source_revision: 0,
            selected_source: None,
            play_source: None,
            queue_return: None,
            queue_played: Vec::new(),
            queue_metadata: HashMap::new(),
            favorite_uris: favorites,
            favorite_uri_set,
            favorite_items: Vec::new(),
            jobs: CatalogJobs::default(),
            queue,
            queue_shuffle_cache: Mutex::new(None),
            queue_before_privacy: None,
            current_media_private: false,
            queue_store,
            locations,
            store,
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

    /// Restores a previously active sidebar mode without latching `sidebar_mode_explicit`.
    pub(crate) fn restore_sidebar_mode(&mut self, mode: SidebarMode) {
        self.sidebar_mode = mode;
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

    pub fn archive_dir(&self) -> Option<&ArchiveDirectory> {
        self.archive_dir.as_deref()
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
            ActiveSource::Archive => {
                let by = if self.sort_by == SortBy::DateTaken {
                    SortBy::Name
                } else {
                    self.sort_by
                };
                Some((by, self.sort_order))
            }
            ActiveSource::Plugin(_) => self.plugin_sort_override,
        }
    }

    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    pub fn rows(&self) -> &[DirRow] {
        self.cache.rows()
    }

    pub fn items(&self) -> &[CatalogItem] {
        self.cache.items()
    }

    pub fn playable_count(&self) -> usize {
        self.cache.playable_count
    }

    pub fn current_playable_number(&self) -> Option<usize> {
        self.cache.current_playable_number
    }

    pub fn favorite_items(&self) -> &[CatalogItem] {
        &self.favorite_items
    }

    pub fn photo_uris(&self) -> &[MediaUri] {
        &self.cache.photo_uris
    }

    pub fn filmstrip_index(&self) -> usize {
        self.cache.filmstrip_index
    }

    pub fn counts(&self) -> CatalogCounts {
        self.cache.counts
    }

    pub fn dir_generation(&self) -> u64 {
        self.jobs.local_refresh.generation()
    }

    pub fn favorite_scan_generation(&self) -> u64 {
        self.jobs.favorite_scan.generation()
    }

    pub fn is_favorite_scan_in_flight(&self) -> bool {
        self.jobs.favorite_scan.is_active()
    }

    pub fn queue(&self) -> &PlayQueue {
        &self.queue
    }

    pub(crate) fn queue_shuffle_index(&self) -> Option<Arc<QueueShuffleIndex>> {
        if self.queue.order() != QueueOrder::Shuffle {
            return None;
        }
        let rev = self.queue.revision();
        let len = self.queue.len();
        let mut guard = self
            .queue_shuffle_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = guard.as_ref()
            && cached.revision == rev
            && cached.order.len() == len
        {
            return Some(Arc::clone(cached));
        }
        let built = Arc::new(QueueShuffleIndex::build(
            rev,
            self.queue.shuffle_order()?.into_owned(),
        ));
        *guard = Some(Arc::clone(&built));
        Some(built)
    }

    pub(crate) fn play_source_episode_grid(&self) -> Option<&EpisodeGridLayout> {
        let src = self.play_source.as_ref()?;
        src.episode_grid
            .get_or_init(|| EpisodeGridLayout::new(src.slice().iter().map(|it| it.name.as_str())))
            .as_ref()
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

    pub fn has_remote_load(&self) -> bool {
        self.jobs.remote_load.is_some()
    }

    /// Starts a tracked remote stream preparation, cancelling any superseded load and
    /// returning its cancellation token plus the serialized header-probe mutex.
    pub fn begin_remote_load(&mut self) -> (HttpCancel, Arc<futures::lock::Mutex<()>>) {
        let cancel = HttpCancel::default();
        self.jobs.remote_load = Some(RemoteLoadCancel(cancel.clone()));
        (cancel, Arc::clone(&self.jobs.remote_work_slot))
    }

    /// Cancels any active remote stream preparation and returns `true` if one was active.
    pub fn cancel_remote_load(&mut self) -> bool {
        self.jobs.remote_load.take().is_some()
    }

    pub fn remote_work_slot(&self) -> &Arc<futures::lock::Mutex<()>> {
        &self.jobs.remote_work_slot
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
        let was_plugin = self.active_source.is_plugin();
        let out = op(&mut self.store, &mut self.active_source);
        if was_plugin && !self.active_source.is_plugin() {
            self.plugin_sort_override = None;
            self.cache.built_rows_key = None;
            self.bump_dir_generation();
        }
        self.reconcile_plugin_store_edits();
        out
    }

    pub(crate) fn bump_dir_generation(&mut self) -> u64 {
        self.jobs.local_refresh.invalidate()
    }

    /// Share the immutable listing across sibling opens. A refresh publishes a
    /// new snapshot, so no UI-thread copying or network scan is needed here.
    pub fn cached_parent_scan(&self, path: &Path) -> Option<Arc<LocalDirectory>> {
        self.local_dir
            .folder()
            .filter(|folder| path.parent() == Some(*folder))
            .map(|_| Arc::clone(&self.local_dir))
    }

    /// Reuses the cached archive directory index across sibling entry opens inside
    /// the same `.zip` / `.cbz` archive (validated against `FileVersion` off the UI thread).
    pub fn cached_archive_scan(&self, archive_path: &Path) -> Option<Arc<ArchiveDirectory>> {
        self.archive_dir
            .as_ref()
            .filter(|dir| dir.archive_path() == archive_path)
            .cloned()
    }

    /// Reloads bookmarks (`locations.json`), `Store` (`records.tsv`/`recent.tsv`/annotations),
    /// and reconciles favorite URIs + in-flight flush state for cross-window sync.
    pub fn refresh_shared_stores(&mut self) -> bool {
        self.locations.reload();
        self.store.refresh_from_disk();
        self.invalidate_photo_filter();
        self.reconcile_plugin_store_edits();
        let favs_changed = self.sync_favorites_from_store();
        if favs_changed {
            self.cache.built_rows_key = None;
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
