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
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use iris_base::net::http_client::HttpCancel;
use iris_core::archive::ArchiveDirectory;
use iris_core::bookmarks::{LocationStore, PinnedBookmark};
pub use iris_core::catalog::QueueOrder;
use iris_core::catalog::{
    CatalogItem, CatalogItemKind, LocalDirectory, MediaFilter, PlayQueue, QueueItem, SidebarMode,
};
use iris_core::library::{SortBy, SortOrder};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::store::{QueueStore, Store};

use crate::plugins::{ActiveSource, PluginController, PluginSourceView};
use crate::state_util::{EpisodeGridLayout, ShufflePlan, SingleFlightSlot};

pub use navigation::{
    BookmarkAction, DirectStreamTarget, OpenBatchPlan, OpenMediaBatchAction, StepAction,
    StepOptions, can_step_queue, parse_direct_stream_input, plan_open_paths, resolve_queue_folder,
    resolve_queue_paths,
};
pub use persistence::{QueueReplaceError, StoreFlushIntent, StoreFlushReceipt};
pub use photo_filter::{PhotoColorFilter, PhotoFilter, PhotoRatingFilter};
pub use photo_prefetch::{
    CachedPhotoEntry, DEFAULT_PHOTO_CACHE_BYTES, PhotoPrefetchPlan, PhotoPrefetchRole,
    PhotoPrefetchSlot, compute_photo_prefetch_plan,
};
pub use playlist::{
    PlaylistExportOutcome, default_playlist_export_dir, export_queue_to_m3u8_file,
    load_playlist_from_path,
};
pub use sync::{
    CompletedFavoriteScan, FavoriteScanJob, LocalRefreshOutcome, LocalRefreshTicket,
    TrashedPhotoOutcome, fav_uri_to_catalog_item,
};
pub use taken::{CaptureSortJob, CompletedCaptureSort};

use persistence::StoreFlushState;
use sync::{BuiltRowsKey, BuiltSourceBase, BuiltSourceKey};

/// Exactly one destination for the parent row.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DirParent {
    Local(PathBuf),
    Plugin {
        plugin_id: String,
        source_id: String,
        folder_id: Option<String>,
    },
}

/// Source identity shared by the contact sheet and the slideshow timer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GalleryAlbum {
    LocalFolder(PathBuf),
    Archive(PathBuf),
    Queue,
    Favorites,
}

impl GalleryAlbum {
    pub fn current(catalog: &CatalogController, in_queue: bool) -> Option<Self> {
        match catalog.visible_source() {
            _ if in_queue => Some(Self::Queue),
            None => Some(Self::Favorites),
            Some(ActiveSource::Archive) => catalog
                .archive_dir()
                .map(|d| Self::Archive(d.archive_path().to_owned())),
            Some(ActiveSource::Local) => catalog
                .local_dir()
                .folder()
                .map(|p| Self::LocalFolder(p.to_owned())),
            Some(ActiveSource::Plugin(_)) => None,
        }
    }

    // Browsing can change the candidate list without changing the displayed photo.
    // Conversely a manual turn can change the photo while Favorites stays open.
    pub fn allows_slideshow(
        &self,
        catalog: &CatalogController,
        in_queue: bool,
        current: Option<&MediaUri>,
    ) -> bool {
        Self::current(catalog, in_queue).as_ref() == Some(self)
            && current.is_some_and(|uri| match self {
                Self::Queue => true,
                Self::Favorites => catalog.store().is_favorite(uri),
                Self::LocalFolder(folder) => {
                    uri.as_local_path().and_then(|p| p.parent()) == Some(folder.as_path())
                }
                Self::Archive(path) => uri.as_archive().is_some_and(|(file, _)| file == path),
            })
    }
}

/// Continuation shared by the visible row and automatic pagination.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CatalogPage {
    pub plugin_id: String,
    pub source_id: String,
    pub folder_id: Option<String>,
    pub next_page: String,
}

/// Favorites are parsed from distinct saved keys. Path equality ignores some
/// separators and dot components, so keep the original spelling for row actions
/// and scan validation. Playback still navigates by MediaUri alone.
pub fn favorite_record_key(uri: &MediaUri) -> impl Eq + std::hash::Hash + '_ {
    let spelling = match uri {
        MediaUri::Local(path) | MediaUri::Archive { archive: path, .. } => Some(path.as_os_str()),
        _ => None,
    };
    (uri, spelling)
}

/// Stable identity shared by keyboard selection and delayed pointer callbacks.
/// Different occurrences may play the same media, and a provider may reuse
/// an occurrence for a different target after a refresh.
pub struct CatalogItemKey {
    pub uri: MediaUri,
    source_row: Option<Box<MediaUri>>,
    kind: CatalogItemKind,
}

impl CatalogItemKey {
    pub fn new(item: &CatalogItem) -> Self {
        Self {
            uri: item.uri.clone(),
            source_row: item.source_row.clone(),
            kind: item.kind.clone(),
        }
    }

    pub fn resolve<'a>(&self, catalog: &'a CatalogController) -> Option<(usize, &'a CatalogItem)> {
        let row = self.source_row.as_deref().unwrap_or(&self.uri);
        let index = catalog.action_row_position(row)?;
        let item = catalog.items().get(index)?;
        let offset = usize::from(catalog.cache.up_row.is_some());
        (item.uri == self.uri && item.kind == self.kind).then_some((index + offset, item))
    }
}

/// Virtual rows borrow the current projection, including all media variants.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DirRow<'a> {
    Up(&'a DirParent),
    Item(&'a CatalogItem),
    LoadMore(&'a CatalogPage),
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

/// A directory and its ordered subsets share the same immutable entries.
#[derive(Clone, Debug, Default)]
pub struct CatalogItems {
    all: Arc<Vec<CatalogItem>>,
    positions: Option<Arc<Vec<usize>>>,
    // An initialized index covers every subset. Until that first lookup,
    // leave each view free to index only its visible rows.
    by_row: OnceLock<Arc<RowIndex>>,
}

/// Row keys stay in the directory. A bucket contains all its candidates in
/// directory order, including aliases. A lookup always checks the full URI.
#[derive(Debug, Default)]
struct RowIndex {
    first: HashMap<u64, usize>,
    next: HashMap<usize, usize>,
}

fn ordered_position(order: &[usize], raw: usize) -> Option<usize> {
    let first = *order.first()?;
    let offset = raw.checked_sub(first)?;
    if order.get(offset) == Some(&raw) {
        Some(offset)
    } else {
        order.binary_search(&raw).ok()
    }
}

impl CatalogItems {
    fn new(all: impl Into<Arc<Vec<CatalogItem>>>) -> Self {
        Self {
            all: all.into(),
            positions: None,
            by_row: OnceLock::new(),
        }
    }

    fn subset(&self, positions: Arc<Vec<usize>>) -> Self {
        Self {
            positions: Some(positions),
            ..self.clone()
        }
    }

    fn occurrences<'a>(&'a self, uri: &'a MediaUri) -> impl Iterator<Item = usize> + Clone + 'a {
        let rows = self.by_row.get_or_init(|| {
            let mut first = HashMap::with_capacity(self.len());
            let mut next = HashMap::new();
            for ix in self.indices().rev() {
                let item = &self.all[ix];
                let key = first.hasher().hash_one(item.row_uri());
                if let Some(other) = first.insert(key, ix) {
                    next.insert(ix, other);
                }
            }
            Arc::new(RowIndex { first, next })
        });
        let key = rows.first.hasher().hash_one(uri);
        std::iter::successors(rows.first.get(&key).copied(), |i| rows.next.get(i).copied())
            .filter(move |&i| self.all[i].row_uri() == uri)
    }

    fn rank(&self, raw: usize) -> Option<usize> {
        match &self.positions {
            Some(order) => ordered_position(order, raw),
            None => Some(raw),
        }
    }

    fn position(&self, uri: &MediaUri) -> Option<usize> {
        self.occurrences(uri).find_map(|i| self.rank(i))
    }

    /// Keep just the captured playlist when its directory changes or is
    /// about to be reordered. Move entries in place if the last reader left.
    fn compact(&mut self) {
        let Some(positions) = self.positions.as_ref() else {
            return;
        };
        if positions.len() < self.all.len() {
            if let Some(all) = Arc::get_mut(&mut self.all) {
                // Positions increase, so every swap leaves the remaining sources intact.
                for (dest, &src) in positions.iter().enumerate() {
                    all.swap(dest, src);
                }
                all.truncate(positions.len());
                all.shrink_to_fit();
            } else {
                // An outstanding capture-time sort can still hold the old directory.
                self.all = Arc::new(self.iter().cloned().collect());
            }
            self.by_row.take();
        }
        self.positions = None;
    }

    pub fn len(&self) -> usize {
        self.positions.as_ref().map_or(self.all.len(), |v| v.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, index: usize) -> Option<&CatalogItem> {
        let raw = match &self.positions {
            Some(rows) => *rows.get(index)?,
            None => index,
        };
        self.all.get(raw)
    }

    fn indices(&self) -> impl ExactSizeIterator<Item = usize> + DoubleEndedIterator {
        (0..self.len()).map(|i| self.positions.as_ref().map_or(i, |rows| rows[i]))
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &CatalogItem> + DoubleEndedIterator {
        self.indices().map(|i| &self.all[i])
    }
}

impl std::ops::Index<usize> for CatalogItems {
    type Output = CatalogItem;
    fn index(&self, index: usize) -> &Self::Output {
        self.get(index).expect("catalog index out of bounds")
    }
}

/// Playable list captured from the view the current item was started in, so `Next`
/// keeps following that list while the user browses other folders.
#[derive(Debug, Default)]
struct PlaySource {
    title: Option<String>,
    origin: Option<PlaySourceOrigin>,
    items: CatalogItems,
    shuffle: ShufflePlan,
    episode_grid: OnceLock<Option<EpisodeGridLayout>>,
}

/// Counts before a hidden item are the insertion points in the two visible lists.
#[derive(Clone, Copy)]
struct FilterGap {
    playable: usize,
    photo: usize,
}

/// Positions belong to the ordered items. Header rows and selection belong to the view.
#[derive(Default)]
struct CatalogRows {
    items: CatalogItems,
    playable_indices: Arc<Vec<usize>>,
    photo_uris: OnceLock<Arc<Vec<MediaUri>>>,
    photo_indices: Vec<usize>,
    local_photo_count: usize,
    counts: CatalogCounts,
}

#[derive(Default)]
struct CatalogRowCache {
    queue_photos: std::cell::RefCell<photo_filter::QueuePhotos>,
    source: CatalogRows,
    filtered: Option<Arc<CatalogRows>>,
    up_row: Option<DirParent>,
    load_more_row: Option<CatalogPage>,
    current_favorite: Option<usize>,
    current: Option<sync::CatalogItemSlot>,
    built_source_key: Option<BuiltSourceKey>,
    built_rows_key: Option<BuiltRowsKey>,
}

impl CatalogRowCache {
    fn visible(&self) -> &CatalogRows {
        self.filtered.as_deref().unwrap_or(&self.source)
    }
}

/// Generation-fenced and coalescing async job trackers owned by [`CatalogController`].
#[derive(Default)]
struct CatalogJobs {
    local_refresh: SingleFlightSlot<PathBuf>,
    favorite_scan: SingleFlightSlot<()>,
    capture_sort: taken::CaptureSort,
    remote_load: Option<RemoteLoadCancel>,
    // A new preparation can be cancelled while the previous decoder is
    // still waiting for Loaded. Neither has changed the confirmed selection.
    native_preparation: Option<NativePreparation>,
    opening_native: Option<(u64, MediaUri, NativeOpen)>,
    remote_work_slot: Arc<futures::lock::Mutex<()>>,
    flush: StoreFlushState,
}

enum NativePreparation {
    Automatic,
    Source(MediaUri),
    ManualQueue,
}

/// A plain open identifies an activity but leaves queue membership free to
/// change. A chosen row owns navigation even if the same URI is also queued.
#[derive(Clone, Copy)]
pub(crate) enum NativeOpen {
    Source(SourceOrigin),
    Queue(Option<crate::QueueReplay>),
    ManualQueue,
}

#[derive(Clone, Copy)]
pub(crate) enum SourceOrigin {
    Direct,
    /// An explicit source row or a return to an interrupted standalone source.
    Explicit,
    Playlist(u64),
}

struct SourceSelection {
    uri: MediaUri,
    row: Option<Box<MediaUri>>,
    origin: SourceOrigin,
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
    selected_source: Option<SourceSelection>,
    play_source: Option<PlaySource>,
    queue_return: Option<QueueReturn>,
    queue_played: Vec<PlayedQueueItem>,
    queue_metadata: HashMap<MediaUri, crate::plugins::QueuedSourceEntry>,
    favorite_uris: Arc<[MediaUri]>,
    favorite_rows: Arc<CatalogRows>,
    // Only identities whose displayed label depends on history. Includes a
    // detached playback snapshot while another source is being browsed.
    favorite_title_uris: HashSet<MediaUri>,
    jobs: CatalogJobs,
    queue: PlayQueue,
    /// Temporary insertions in this activity. PlayQueue alone owns rows and order.
    cut_ins: HashSet<MediaUri>,
    queue_before_privacy: Option<(PlayQueue, HashSet<MediaUri>)>,
    current_media_private: bool,
    queue_store: QueueStore,
    locations: LocationStore,
    store: Store,
    locale: UiLocale,
}

impl CatalogController {
    /// Open all catalog stores in one explicit profile, including queue and annotations.
    pub fn load_from_dir(
        dir: &Path,
        sidebar_mode: SidebarMode,
        sort_by: SortBy,
        sort_order: SortOrder,
    ) -> Self {
        Self::with_stores(
            LocationStore::load_from(&dir.join("locations.json")),
            Store::load_from_dir(dir),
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
        let favorites = Arc::clone(store.favorites());
        let (queue_store, queue, synced) = store
            .backing_dir()
            .map(|dir| QueueStore::restore_from(&dir.join("queue.json")))
            .unwrap_or_else(|| (QueueStore::default(), PlayQueue::new(), true));
        let mut jobs = CatalogJobs::default();
        jobs.flush.restore_queue(&queue, synced);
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
            cache: CatalogRowCache::default(),
            catalog_shuffle: ShufflePlan::default(),
            play_source_revision: 0,
            selected_source: None,
            play_source: None,
            queue_return: None,
            queue_played: Vec::new(),
            queue_metadata: HashMap::new(),
            favorite_uris: favorites,
            favorite_rows: Arc::default(),
            favorite_title_uris: HashSet::new(),
            jobs,
            queue,
            cut_ins: HashSet::new(),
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

    /// Favorites are a local, mixed-source list. Keep the underlying directory
    /// alive for navigation, without routing favorites actions to it.
    pub fn visible_source(&self) -> Option<&ActiveSource> {
        (self.filter != MediaFilter::FavoritesOnly).then_some(&self.active_source)
    }

    fn visible_directory_path(&self) -> Option<&Path> {
        match self.visible_source()? {
            ActiveSource::Local => self.local_dir.folder(),
            ActiveSource::Archive => Some(self.archive_dir.as_ref()?.archive_path()),
            ActiveSource::Plugin(_) => None,
        }
    }

    pub fn visible_plugin_source(&self) -> Option<&PluginSourceView> {
        match self.visible_source()? {
            ActiveSource::Plugin(view) => Some(view),
            _ => None,
        }
    }

    /// The placeholder, Enter key and submit path must agree on where input goes.
    pub fn supports_remote_search(&self) -> bool {
        self.visible_plugin_source()
            .is_some_and(|ps| ps.supports_search)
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

    pub fn row_count(&self) -> usize {
        self.items().len()
            + usize::from(self.cache.up_row.is_some())
            + usize::from(self.cache.load_more_row.is_some())
    }

    pub fn row_at(&self, index: usize) -> Option<DirRow<'_>> {
        let items = self.items();
        // The optional parent maps to an out-of-range item index.
        let i = index.wrapping_sub(usize::from(self.cache.up_row.is_some()));
        if let Some(item) = items.get(i) {
            Some(DirRow::Item(item))
        } else if i == items.len() {
            self.load_more_row().map(DirRow::LoadMore)
        } else if index == 0 {
            self.cache.up_row.as_ref().map(DirRow::Up)
        } else {
            None
        }
    }

    pub fn load_more_row(&self) -> Option<&CatalogPage> {
        self.cache.load_more_row.as_ref()
    }

    /// A queued UI callback may outlive the page, the filter or the active request.
    pub fn available_page(&self) -> Option<&CatalogPage> {
        let source = self.visible_plugin_source()?;
        self.load_more_row().filter(|page| {
            !source.loading
                && source.matches_browse(
                    &page.plugin_id,
                    &page.source_id,
                    page.folder_id.as_deref(),
                    Some(&page.next_page),
                )
        })
    }

    pub fn automatic_page(&self, plugins: &PluginController) -> Option<&CatalogPage> {
        let source = self.visible_plugin_source()?;
        if source.error.is_some()
            || source.remote_search_query.is_some()
            || self.filter != MediaFilter::All
            || !self.search_query.trim().is_empty()
            // Earlier rows remain visible even when the latest page was empty
            // or entirely deduplicated. Leave further requests to the user.
            || plugins.pages().last().is_none_or(|p| p.page.entries.is_empty())
        {
            return None;
        }
        self.available_page()
    }

    pub fn item_at_row(&self, index: usize) -> Option<&CatalogItem> {
        self.items()
            .get(index.checked_sub(usize::from(self.cache.up_row.is_some()))?)
    }

    fn action_row_position(&self, row: &MediaUri) -> Option<usize> {
        let items = self.items();
        items
            .occurrences(row)
            .filter(|&i| {
                self.filter != MediaFilter::FavoritesOnly
                    || favorite_record_key(&items.all[i].uri) == favorite_record_key(row)
            })
            .find_map(|i| items.rank(i))
    }

    /// An action belongs to a directory occurrence, not a shared playback URI.
    pub fn item_by_row_uri(&self, row: &MediaUri) -> Option<&CatalogItem> {
        self.items().get(self.action_row_position(row)?)
    }

    pub fn items(&self) -> &CatalogItems {
        &self.cache.visible().items
    }

    pub fn playable_count(&self) -> usize {
        self.cache.visible().playable_indices.len()
    }

    pub fn current_playable_number(&self) -> Option<usize> {
        self.cache.current?.playable_pos.map(|i| i + 1)
    }

    pub fn favorite_items(&self) -> &[CatalogItem] {
        &self.favorite_rows.items.all
    }

    /// Borrow a suffix in filmstrip order. Slice before mapping so jumps
    /// to the far end never visit earlier photos.
    pub fn photos_from(&self, start: usize) -> impl ExactSizeIterator<Item = &MediaUri> {
        let rows = self.cache.visible();
        let indices = rows.photo_indices.get(start..).unwrap_or_default();
        indices.iter().map(|&ix| &rows.items.all[ix].uri)
    }

    /// Local export excludes archive pages even when the filmstrip includes both.
    pub(crate) fn local_photo_count(&self) -> usize {
        self.cache.visible().local_photo_count
    }

    pub fn photo_uris(&self) -> &[MediaUri] {
        self.photo_snapshot()
    }

    pub(crate) fn photo_snapshot(&self) -> &Arc<Vec<MediaUri>> {
        self.cache
            .visible()
            .photo_uris
            .get_or_init(|| Arc::new(self.photos_from(0).cloned().collect()))
    }

    pub fn filmstrip_index(&self) -> usize {
        self.cache
            .current
            .and_then(|slot| slot.photo_index)
            .unwrap_or(0)
    }

    pub fn counts(&self) -> CatalogCounts {
        CatalogCounts {
            favorite: self.favorite_uris.len(),
            ..self.cache.source.counts
        }
    }

    pub fn dir_generation(&self) -> u64 {
        self.jobs.local_refresh.generation()
    }

    pub fn is_favorite_scan_in_flight(&self) -> bool {
        self.jobs.favorite_scan.is_active()
    }

    pub fn queue(&self) -> &PlayQueue {
        &self.queue
    }

    pub(crate) fn play_source_episode_grid(&self) -> Option<&EpisodeGridLayout> {
        let src = self.play_source.as_ref()?;
        src.episode_grid
            .get_or_init(|| EpisodeGridLayout::new(src.items.iter().map(|it| it.name.as_str())))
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

    /// Executes `op` against [`PluginController`] with borrowed `store` and `active_source`,
    /// automatically reconciling any `Store` dirty-bit or `ActiveSource` generation transitions.
    pub fn with_plugin_parts<R>(
        &mut self,
        op: impl FnOnce(&mut Store, &mut ActiveSource) -> R,
    ) -> R {
        let was_plugin = self.active_source.is_plugin();
        let titles = self.store.recent_titles_revision();
        let out = op(&mut self.store, &mut self.active_source);
        if was_plugin && !self.active_source.is_plugin() {
            self.plugin_sort_override = None;
            self.cache.built_rows_key = None;
            self.bump_dir_generation();
        }
        self.reconcile_plugin_store_edits();
        if titles != self.store.recent_titles_revision() {
            self.refresh_favorite_titles();
        }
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
        let changed = self.sync_favorites_from_store();
        self.refresh_favorite_titles();
        changed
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
