//! Source switching, plugin browse coordination, pinned bookmark actions,
//! cross-source [`PlayQueue`] stepping, direct stream validation, and external
//! path batch planning (including single-instance IPC deliveries).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use iris_base::net::http_client::validate_stream_url;
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::{CatalogItem, MediaFilter, QueueItem, QueueOrder, SidebarMode};
use iris_core::library::{self, Entry, Kind};
use iris_core::media_uri::MediaUri;
use iris_core::player::RemoteMediaRequest;
use iris_core::settings::Settings;

use super::{
    CatalogController, NativeOpen, NativePreparation, PlaySourceOrigin, ReturnSource, SourceOrigin,
};
use crate::playback::{MediaOpenIntent, QueueReplay};
use crate::plugins::{
    ActiveSource, PluginBatchOutcome, PluginContext, PluginController, PluginPlaylistStep,
    SessionPort, SourceBrowseParams, remote_search_query,
};
use crate::state_util::IndexedStep;

/// Direction and wrap/shuffle options for [`CatalogController::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepOptions {
    pub delta: isize,
    pub wrap: bool,
    pub shuffle: bool,
}

/// Navigation may follow an explicit open before the decoder confirms it.
/// Only a confirmed interruption can remove an item from the manual list.
enum StepOrigin<'a> {
    Directory,
    Source,
    Queue,
    Insert(&'a MediaUri),
    Interruption,
}

/// Resolved target action when opening a [`PinnedBookmark`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookmarkAction {
    OpenLocal(PathBuf),
    OpenArchiveEntry {
        archive: PathBuf,
        entry: String,
    },
    BrowsePlugin {
        plugin_id: String,
        source_id: String,
        folder_id: Option<String>,
    },
    OpenDirectStream {
        url: String,
        title: Option<String>,
    },
}

/// Validated target for `open_direct_stream_url`.
#[derive(Clone, Debug)]
pub enum DirectStreamTarget {
    Empty,
    LocalPath(PathBuf),
    InvalidScheme,
    Remote(Box<RemoteMediaRequest>),
}

/// Planned media action for an external path batch (`open_paths` / single-instance IPC).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenMediaBatchAction {
    None,
    Document(PathBuf),
    SinglePath(PathBuf),
    MultiQueue(Vec<PathBuf>),
}

/// Deterministic partition of dropped, CLI, Finder `on_open_urls`, or Windows single-instance IPC paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenBatchPlan {
    pub package_to_review: Option<PathBuf>,
    pub media_action: OpenMediaBatchAction,
    pub ignored_paths: usize,
    pub subtitles: Vec<PathBuf>,
}

/// Outcome of unified `Prev` / `Next` navigation across `PlayQueue`, plugin playlists, and active catalog.
#[derive(Debug)]
pub enum StepAction {
    OpenMediaUri {
        uri: MediaUri,
        title: Option<String>,
        intent: MediaOpenIntent,
    },
    OpenCatalogItem(CatalogItem),
    PluginPlaylist(PluginBatchOutcome),
    /// Single-item wrapping loop: replay the active track from `0` without reopening the stream.
    ReplayCurrent,
    EndOfQueue,
    EndOfList,
    Noop,
}

/// The first content path chooses the viewer. Never feed documents to the media
/// decoder or silently let a trailing PDF replace an entire playback queue.
pub fn plan_open_paths(mut paths: Vec<PathBuf>) -> OpenBatchPlan {
    let mut package_to_review = None;
    for package in paths.extract_if(.., |path| crate::is_plugin_package_path(path)) {
        package_to_review.get_or_insert(package);
    }
    paths.retain(|path| !path.as_os_str().is_empty());
    let mut subtitles: Vec<_> = paths
        .extract_if(.., |path| library::is_subtitle(path))
        .collect();
    let is_document = |path: &PathBuf| iris_core::document::is_document_path(path);
    let ignored_paths;
    let media_action = if paths.first().is_some_and(is_document) {
        let document = paths.swap_remove(0);
        ignored_paths = paths.len() + subtitles.len();
        subtitles.clear();
        OpenMediaBatchAction::Document(document)
    } else {
        ignored_paths = paths.extract_if(.., |path| is_document(path)).count();
        match paths.len() {
            0 => OpenMediaBatchAction::None,
            1 => OpenMediaBatchAction::SinglePath(paths.remove(0)),
            _ => OpenMediaBatchAction::MultiQueue(paths),
        }
    };
    OpenBatchPlan {
        package_to_review,
        media_action,
        ignored_paths,
        subtitles,
    }
}

/// Resolves local filesystem paths (including `.zip` / `.cbz` archives) into playable [`QueueItem`]s.
pub fn resolve_queue_paths(paths: Vec<PathBuf>) -> Vec<QueueItem> {
    let mut items = Vec::new();
    for path in paths {
        append_queue_path(&mut items, &path, false);
    }
    items
}

/// The browser's folder action queues direct media files or the indexed archive contents.
pub fn resolve_queue_folder(path: &Path) -> Vec<QueueItem> {
    let mut items = Vec::new();
    append_queue_path(&mut items, path, true);
    items
}

fn append_queue_path(items: &mut Vec<QueueItem>, path: &Path, folder_only: bool) {
    let path = library::resolve_media_path(path);
    if library::is_archive(&path) && path.is_file() {
        if let Ok(dir) = iris_core::archive::index_archive(&path) {
            items.extend(dir.entries.into_iter().map(|entry| {
                QueueItem::new(
                    MediaUri::archive(&dir.archive_path, entry.entry_path),
                    entry.name,
                    entry.kind,
                )
            }));
        }
    } else if folder_only {
        let entries = library::scan_local_or_share(&path).entries;
        items.extend(
            entries
                .into_iter()
                .map(|entry| QueueItem::new(MediaUri::Local(entry.path), entry.name, entry.kind)),
        );
    } else if let Some(kind) = library::queue_file_kind(&path) {
        let uri = MediaUri::Local(path);
        let title = uri.display_name();
        items.push(QueueItem::new(uri, title, kind));
    }
}

/// Parses and validates a user-supplied direct stream URL or local path fallback.
pub fn parse_direct_stream_input(
    locale: iris_core::locale::UiLocale,
    raw_url: &str,
    title: Option<String>,
) -> DirectStreamTarget {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return DirectStreamTarget::Empty;
    }
    if !trimmed.contains("://") {
        return DirectStreamTarget::LocalPath(PathBuf::from(trimmed));
    }
    let Ok(parsed) = validate_stream_url(trimmed) else {
        return DirectStreamTarget::InvalidScheme;
    };
    let clean_url = parsed.to_string();
    let fallback_title = locale.pick("网络媒体", "Network Media");
    let name = title.unwrap_or_else(|| {
        parsed
            .path_segments()
            .and_then(|mut s| s.rfind(|seg| !seg.is_empty()))
            .map(str::to_owned)
            .unwrap_or_else(|| parsed.host_str().unwrap_or(fallback_title).to_owned())
    });
    let kind = library::stream_kind(&parsed);
    DirectStreamTarget::Remote(Box::new(RemoteMediaRequest {
        uri: MediaUri::HttpUrl(clean_url.clone()),
        title: name,
        playback_url: clean_url,
        headers: BTreeMap::new(),
        kind,
        is_live: false,
        photo: None,
        subtitles: Vec::new(),
    }))
}

/// Returns `true` when `Prev` / `Next` (`delta`) can step `queue` to an entry different from `current`.
pub fn can_step_queue(
    queue: &iris_core::catalog::PlayQueue,
    current: Option<&MediaUri>,
    delta: isize,
) -> bool {
    match current {
        Some(current) => queue.can_advance(current, delta),
        None => !queue.is_empty(),
    }
}

impl CatalogController {
    /// Closes any active plugin browse view, bumps `dir_generation`, switches to `ActiveSource::Local`
    /// (`SidebarMode::Browse`), and rebuilds local rows.
    pub fn browse_local_source(
        &mut self,
        plugins: &mut PluginController,
        current_uri: Option<&MediaUri>,
        current_local: Option<&Path>,
    ) -> PluginBatchOutcome {
        let out = self.begin_local_browse(plugins);
        self.rebuild_rows(plugins, current_uri, current_local);
        out
    }

    fn begin_local_browse(&mut self, plugins: &mut PluginController) -> PluginBatchOutcome {
        let out = self.close_plugin_browse(plugins);
        self.cache.built_rows_key = None;
        self.sidebar_mode = SidebarMode::Browse;
        out
    }

    /// Closes any active plugin browse view and resets `active_source` to `Local`, bumping `dir_generation`
    /// so late browse pages or local refreshes cannot clobber the transition.
    pub fn close_plugin_browse(&mut self, plugins: &mut PluginController) -> PluginBatchOutcome {
        // Every local open fences old plugin requests, including sibling
        // turns. Only switching sources invalidates the local row index here.
        self.bump_dir_generation();
        if !self.active_source.is_local() {
            self.cache.built_rows_key = None;
        }
        let out = plugins.close_browse(&mut self.active_source);
        self.plugin_sort_override = None;
        self.active_source = ActiveSource::Local;
        out
    }

    /// Initiates or paginates a `MediaSource` plugin browse request with monotonic generation fencing.
    pub fn browse_plugin_source(
        &mut self,
        plugins: &mut PluginController,
        params: SourceBrowseParams<'_>,
        now: Instant,
    ) -> (bool, PluginBatchOutcome) {
        let is_new_view = params.page.is_none();
        if is_new_view {
            self.bump_dir_generation();
        }
        let (started, out) = plugins.browse_source(&mut self.active_source, params, now);
        if started && is_new_view {
            self.invalidate_capture_sort();
            self.plugin_sort_override = None;
            self.cache.built_rows_key = None;
            self.sidebar_mode = SidebarMode::Browse;
        }
        (started, out)
    }

    /// Refreshes the currently browsed plugin source if it matches `(plugin_id, source_id)`.
    /// Only an explicit search submission sends the text field to a provider.
    /// Refreshes (including those requested by a plugin) and filter changes
    /// replay the committed query, never the user's unsubmitted edits.
    fn browse_visible_plugin(
        &mut self,
        plugins: &mut PluginController,
        query: Option<String>,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        let view = self.visible_plugin_source()?;
        let query = query.filter(|_| view.supports_search);
        let pid = view.plugin_id.clone();
        let sid = view.source_id.clone();
        let folder_id = view.folder_id.clone();
        Some(self.browse_plugin_source(
            plugins,
            SourceBrowseParams {
                plugin_id: &pid,
                source_id: &sid,
                folder_id,
                page: None,
                query,
            },
            now,
        ))
    }

    pub fn refresh_plugin_source(
        &mut self,
        plugins: &mut PluginController,
        plugin_id: &str,
        source_id: &str,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        let view = self.visible_plugin_source()?;
        if view.plugin_id != plugin_id || view.source_id != source_id {
            return None;
        }
        self.browse_visible_plugin(plugins, view.remote_search_query.clone(), now)
    }

    pub fn submit_directory_search(
        &mut self,
        plugins: &mut PluginController,
        current_uri: Option<&MediaUri>,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        if self.supports_remote_search() {
            return self.browse_visible_plugin(
                plugins,
                remote_search_query(true, &self.search_query),
                now,
            );
        }
        if self.cache.built_rows_key.is_some() {
            self.sync_current_selection(current_uri);
        } else {
            self.filter_rows(current_uri);
        }
        None
    }

    pub fn clear_directory_search(
        &mut self,
        plugins: &mut PluginController,
        current_uri: Option<&MediaUri>,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        self.clear_search_query(current_uri);
        self.visible_plugin_source()?.remote_search_query.as_ref()?;
        self.browse_visible_plugin(plugins, None, now)
    }

    pub fn select_plugin_source_filter(
        &mut self,
        plugins: &mut PluginController,
        filter_id: &str,
        value: Option<String>,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        let view = self.visible_plugin_source()?;
        plugins.set_source_filter_value(filter_id, value);
        self.browse_visible_plugin(plugins, view.remote_search_query.clone(), now)
    }

    /// Returns the bookmark for the current local folder, archive, or plugin folder.
    pub fn current_location_bookmark(&self) -> Option<&PinnedBookmark> {
        if let Some(path) = self.visible_directory_path() {
            return self.locations.bookmarks.iter().find(|b| {
                b.folder_id.is_none() && matches!(&b.uri, MediaUri::Local(p) if p == path)
            });
        }
        let ps = self.visible_plugin_source()?;
        self.locations.bookmarks.iter().find(|b| {
            matches!(&b.uri, MediaUri::Plugin { plugin_id, source_id, .. }
                if plugin_id == &ps.plugin_id && source_id == &ps.source_id)
                && b.folder_id == ps.folder_id
        })
    }

    /// Pins the currently browsed local folder, archive, or plugin source folder.
    pub fn pin_current_location(&mut self) -> Result<PinnedBookmark, &'static str> {
        if let Some(path) = self.visible_directory_path() {
            let uri = MediaUri::Local(path.to_owned());
            return self.pin_bookmark(uri.display_name(), uri, None);
        }
        let Some(ps) = self.visible_plugin_source() else {
            return Err(if self.filter == MediaFilter::FavoritesOnly {
                self.locale
                    .pick("收藏不是文件夹", "Favorites is not a folder")
            } else if self.active_source.is_archive() {
                self.locale
                    .pick("当前未打开压缩包", "No archive is currently open")
            } else {
                self.locale
                    .pick("当前未打开本地文件夹", "No local folder is currently open")
            });
        };
        self.pin_bookmark(
            ps.title.clone(),
            MediaUri::Plugin {
                plugin_id: ps.plugin_id.clone(),
                source_id: ps.source_id.clone(),
                entry_id: ps.folder_id.clone().unwrap_or_default(),
            },
            ps.folder_id.clone(),
        )
    }

    /// Adds or updates a pinned bookmark with a deterministic `bm-{n}` identifier and saves `locations.json`.
    pub fn pin_bookmark(
        &mut self,
        name: String,
        uri: MediaUri,
        folder_id: Option<String>,
    ) -> Result<PinnedBookmark, &'static str> {
        self.locations
            .pin_bookmark(name, uri, folder_id)
            .map_err(|err| self.bookmark_save_error(err.kind()))
    }

    pub fn remove_bookmark(&mut self, expected: &PinnedBookmark) -> Result<(), &'static str> {
        self.locations
            .remove_bookmark(expected)
            .map_err(|err| self.bookmark_save_error(err.kind()))
    }

    fn bookmark_save_error(&self, kind: std::io::ErrorKind) -> &'static str {
        if kind == std::io::ErrorKind::ResourceBusy {
            return self.locale.pick(
                "书签已发生变化，请确认后重试",
                "Bookmarks changed. Review them and try again.",
            );
        }
        self.locale.pick(
            "书签未保存，请检查 locations.json 后重试",
            "Bookmarks were not saved. Check locations.json and retry.",
        )
    }

    pub fn reload_locations(&mut self) {
        self.locations.reload();
    }

    /// Updates `active_source` / `sidebar_mode` for opening `bm`, closes any active plugin
    /// browse session when switching to a local bookmark, and returns `(BookmarkAction, PluginBatchOutcome)`.
    pub fn prepare_open_bookmark(
        &mut self,
        plugins: &mut PluginController,
        bm: &PinnedBookmark,
    ) -> (BookmarkAction, PluginBatchOutcome) {
        let action = match &bm.uri {
            MediaUri::Local(path) => BookmarkAction::OpenLocal(path.clone()),
            MediaUri::Archive { archive, entry } => BookmarkAction::OpenArchiveEntry {
                archive: archive.clone(),
                entry: entry.clone(),
            },
            MediaUri::Plugin {
                plugin_id,
                source_id,
                ..
            } => {
                self.sidebar_mode = SidebarMode::Browse;
                return (
                    BookmarkAction::BrowsePlugin {
                        plugin_id: plugin_id.clone(),
                        source_id: source_id.clone(),
                        folder_id: bm.folder_id.clone(),
                    },
                    PluginBatchOutcome::default(),
                );
            }
            MediaUri::HttpUrl(url) => {
                return (
                    BookmarkAction::OpenDirectStream {
                        url: url.clone(),
                        title: Some(bm.name.clone()),
                    },
                    PluginBatchOutcome::default(),
                );
            }
        };
        (action, self.begin_local_browse(plugins))
    }

    pub fn push_queue_item(&mut self, item: QueueItem) -> bool {
        if !self.queue.push(item) {
            return false;
        }
        self.schedule_queue_rows(self.queue.len() - 1, 1);
        true
    }

    pub(super) fn schedule_queue_rows(&mut self, start: usize, added: usize) {
        self.cut_ins.extend(
            self.queue.items()[start..start + added]
                .iter()
                .map(|item| item.uri.clone()),
        );
    }

    pub(crate) fn insert_queue_items(
        &mut self,
        items: Vec<QueueItem>,
        before: Option<&MediaUri>,
        idle: bool,
    ) -> (usize, Option<QueueItem>) {
        // Resolve the drop anchor after path resolution. Never insert at a stale row number.
        let start = self.queue.len();
        let at = match before {
            Some(uri) => match self.queue.position_of(uri) {
                Some(ix) => ix,
                None => return (0, None),
            },
            None => start,
        };
        let added = self.queue.insert_before(at, items);
        self.schedule_queue_rows(at, added);
        let first = (idle && added != 0).then(|| self.queue.items()[at].clone());
        (added, first)
    }

    pub fn extend_queue_from_catalog(&mut self, plugins: &PluginController) -> usize {
        let rows = self.cache.visible().items.iter();
        let start = self.queue.len();
        let added = if self.visible_plugin_source().is_none() {
            self.queue.extend_catalog(rows)
        } else {
            self.queue.extend_catalog_if(rows, |row| {
                let Ok(entry) = crate::plugins::QueuedSourceEntry::from_native(
                    plugins,
                    row.row_uri(),
                    &row.uri,
                ) else {
                    return false;
                };
                self.queue_metadata.insert(row.uri.clone(), entry);
                true
            })
        };
        self.schedule_queue_rows(start, added);
        added
    }

    pub(super) fn reset_queue_context(&mut self) {
        self.cut_ins.clear();
        self.queue_return = None;
        self.queue_played.clear();
        self.queue_metadata.clear();
    }

    pub fn replace_queue_from_entries(&mut self, entries: &[Entry]) {
        self.queue.replace_from_entries(entries);
        self.reset_queue_context();
        self.schedule_queue_rows(0, self.queue.len());
    }

    pub fn remove_queue_uri(&mut self, uri: &MediaUri) -> bool {
        self.queue
            .position_of(uri)
            .and_then(|index| self.remove_queue_at(index))
            .is_some()
    }

    pub fn remove_queue_at(&mut self, index: usize) -> Option<QueueItem> {
        self.remove_queue_indices(&[index]).pop()
    }

    pub(crate) fn remove_queue_indices(&mut self, indices: &[usize]) -> Vec<QueueItem> {
        // Resolve the live occurrence before removal creates new gaps. A
        // detached cursor must not inherit a replacement with the same URI.
        let selected = self
            .queue
            .cursor()
            .and_then(|uri| self.scheduled_position(uri));
        let removed = self.queue.remove_indices(indices);
        if removed.is_empty() {
            return removed;
        }
        if self.queue.is_empty() {
            self.reset_queue_context();
        } else {
            for (&index, item) in indices.iter().zip(&removed) {
                self.cut_ins.remove(&item.uri);
                let metadata = self.queue_metadata.remove(&item.uri);
                if let Some(ret) = &mut self.queue_return
                    && selected == Some(index)
                {
                    // Playback outlives the row. Re-adding its URI creates a new occurrence.
                    ret.removed = Some(super::PlayedQueueItem {
                        item: item.clone(),
                        metadata,
                    });
                }
            }
        }
        removed
    }

    pub fn clear_queue(&mut self) {
        let current = self.queue.cursor().cloned();
        self.queue.clear();
        // Like removing every row, clearing retires the selection but playback
        // can outlive it. A later insertion of its URI is a fresh occurrence.
        if let Some(uri) = current {
            self.queue.select_detached(&uri);
        }
        self.reset_queue_context();
    }

    // A native file added during playback can be confirmed without a cursor.
    // Pin its occurrence even if a bulk edit exceeds the bounded list of gaps.
    pub(crate) fn prepare_queue_removal(&mut self, player: &impl SessionPort, all: bool) {
        if self.queue.cursor().is_some() {
            // An unadmitted cut-in ends with its queue. Preparation keeps its
            // own gap until admission, so cancellation cannot strand a cursor.
            if all && self.queue.cursor() != player.current_media_uri().as_ref() {
                self.queue.select(None);
            }
        } else if player.is_loaded()
            && let Some(uri) = player.current_media_uri()
            && self.queue_playback(Some(&uri)).1.is_some()
        {
            self.queue.select(Some(uri));
        }
    }

    pub fn move_queue_item(&mut self, from: usize, to: usize) -> bool {
        self.queue.move_item(from, to)
    }

    /// Place the item immediately before an anchor in both the base list and this round.
    /// Previous restores a consumed item before the current row.
    pub(crate) fn place_queue_before(&mut self, from: usize, before: usize) {
        if self.queue.order() == QueueOrder::Shuffle
            && let Some(source) = self.queue.slot_of(from)
            && let Some(target) = self.queue.slot_of(before)
        {
            self.queue
                .move_slot(source, target - usize::from(source < target));
        }
        self.queue
            .move_item(from, before - usize::from(from < before));
    }

    pub fn insert_queue_next(&mut self, current: Option<&MediaUri>, item: QueueItem) -> usize {
        let queue_cursor = current.filter(|uri| self.is_queue_active(Some(uri)));
        let at = self.queue.insert_next(queue_cursor, item);
        self.schedule_queue_rows(at, 1);
        at
    }

    pub(crate) fn invalidate_playlist_rows(&mut self) {
        self.queue.invalidate_rows();
    }

    pub fn play_source_revision(&self) -> u64 {
        self.play_source_revision
    }

    pub(crate) fn play_source_shuffle(&self) -> &crate::state_util::ShufflePlan {
        self.play_source
            .as_ref()
            .map_or(&self.catalog_shuffle, |src| &src.shuffle)
    }

    pub(crate) fn select_playlist_source(&mut self, uri: MediaUri) {
        self.select_source(uri, SourceOrigin::Explicit);
    }

    pub(crate) fn select_source(&mut self, uri: MediaUri, origin: SourceOrigin) {
        self.commit_source(super::SourceSelection {
            uri,
            row: None,
            origin,
        });
    }

    fn commit_source(&mut self, selected: super::SourceSelection) {
        let same_source = self.selected_source.as_ref().is_some_and(|previous| {
            // A direct open can join the manual list after admission. Its
            // old URI then identifies a queue row, even without a new load.
            if self.queue_return.is_none() && self.is_queue_active(Some(&previous.uri)) {
                return false;
            }
            match (previous.origin, selected.origin) {
                (SourceOrigin::Playlist(a), SourceOrigin::Playlist(b)) => a == b,
                (SourceOrigin::Playlist(_), _) | (_, SourceOrigin::Playlist(_)) => false,
                _ => {
                    previous.uri == selected.uri
                        || (self.play_source_position(&previous.uri).is_some()
                            && self.play_source_position(&selected.uri).is_some())
                }
            }
        });
        // The return point can identify an interrupted source even when no
        // row was explicitly selected. Only a different activity retires its inserts.
        if !same_source
            && (self.selected_source.is_some()
                || self.queue_return.as_ref().map_or_else(
                    || self.queue.cursor().is_some(),
                    |back| back.anchor != selected.uri,
                ))
        {
            self.cut_ins.clear();
        }
        self.queue_return = None;
        self.queue.select(None);
        self.selected_source = Some(selected);
    }

    /// A queue cut-in keeps the interrupted selection for returning to it, but
    /// must not highlight that selection as the stream currently playing.
    pub(crate) fn confirmed_source_row(&self) -> Option<(&MediaUri, &MediaUri)> {
        let selected = self.selected_source.as_ref()?;
        self.queue_return.is_none().then_some((
            &selected.uri,
            selected.row.as_deref().unwrap_or(&selected.uri),
        ))
    }

    pub(super) fn catalog_row_uri<'a>(&'a self, uri: &'a MediaUri) -> &'a MediaUri {
        self.source_row_uri(uri, self.filter == MediaFilter::FavoritesOnly)
    }

    // Favorites store the durable playback URI, never a plugin's page-local row ID.
    // A captured list and the visible directory may belong to different sources.
    fn source_row_uri<'a>(&'a self, uri: &'a MediaUri, favorites: bool) -> &'a MediaUri {
        if favorites {
            return uri;
        }
        self.selected_source
            .as_ref()
            .filter(|selected| &selected.uri == uri)
            .and_then(|selected| selected.row.as_deref())
            .unwrap_or(uri)
    }

    /// Bind the explicit source choice to the current preparation, leaving
    /// the playing occurrence and any return point intact until Loaded.
    pub fn prepare_native_source(&mut self, uri: MediaUri) {
        self.jobs.native_preparation = Some(NativePreparation::Source(uri));
        self.queue.prepare_selection(None);
    }

    /// Bind the choice to this preparation, HTTP probe or plugin resolve.
    pub(crate) fn prepare_native_queue_item(&mut self, uri: Option<&MediaUri>, manual: bool) {
        self.jobs.native_preparation = uri.map(|_| {
            if manual {
                NativePreparation::ManualQueue
            } else {
                NativePreparation::Automatic
            }
        });
        // A batch edit may retire the cut-in before preparation finishes.
        self.queue.prepare_selection(uri);
    }

    pub(crate) fn clear_native_preparation(&mut self) {
        self.prepare_native_queue_item(None, false);
    }

    pub(crate) fn clear_native_open(&mut self) {
        self.clear_native_preparation();
        self.discard_opening_native();
    }

    pub(crate) fn admit_queue_selection(&mut self, uri: Option<&MediaUri>) {
        self.discard_opening_native();
        if uri.is_some() && self.preparing_manual_queue() == uri {
            self.queue.admit_selection();
        }
        self.clear_native_preparation();
    }

    pub(crate) fn admit_native(&mut self, generation: u64, uri: MediaUri, item: NativeOpen) {
        self.jobs.opening_native = Some((generation, uri, item));
    }

    pub(crate) fn opening_native(&self) -> Option<&(u64, MediaUri, NativeOpen)> {
        self.jobs.opening_native.as_ref()
    }

    pub(crate) fn take_opening_native(
        &mut self,
        generation: u64,
        current: Option<&MediaUri>,
    ) -> Option<(MediaUri, NativeOpen)> {
        let (admitted, uri, item) = self.jobs.opening_native.take()?;
        if admitted != generation || current != Some(&uri) {
            self.queue.finish_admission(None);
            return None;
        }
        Some((uri, item))
    }

    pub(crate) fn discard_opening_native(&mut self) {
        self.jobs.opening_native = None;
        self.queue.finish_admission(None);
    }

    pub(crate) fn confirm_manual_queue(&mut self, uri: &MediaUri) {
        self.queue.finish_admission(Some(uri));
        self.queue_return = None;
        self.selected_source = None;
    }

    pub(crate) fn preparing_source(&self) -> Option<&MediaUri> {
        match &self.jobs.native_preparation {
            Some(NativePreparation::Source(target)) => Some(target),
            _ => None,
        }
    }

    pub(crate) fn preparing_manual_queue(&self) -> Option<&MediaUri> {
        match &self.jobs.native_preparation {
            Some(NativePreparation::ManualQueue) => self.queue.preparing_selection(),
            _ => None,
        }
    }

    pub(crate) fn opening_manual_queue(&self, uri: &MediaUri) -> bool {
        match &self.jobs.native_preparation {
            Some(_) => self.preparing_manual_queue() == Some(uri),
            None => self.queue.admitted_selection() == Some(uri),
        }
    }

    fn opening_source(&self, uri: &MediaUri) -> bool {
        // The newest request owns navigation even for an identical URI.
        // Cancelling preparation reveals the decoder's still-live request.
        if self.jobs.native_preparation.is_some() {
            self.preparing_source() == Some(uri)
        } else {
            matches!(self.opening_native(),
                Some((_, target, NativeOpen::Source(SourceOrigin::Explicit))) if target == uri)
        }
    }

    fn explicitly_selected(&self, uri: &MediaUri) -> bool {
        self.queue_return.is_none()
            && self.selected_source.as_ref().is_some_and(|source| {
                &source.uri == uri && !matches!(source.origin, SourceOrigin::Direct)
            })
    }

    pub(crate) fn reserve_native_item(
        &mut self,
        uri: &MediaUri,
        replay: Option<QueueReplay>,
    ) -> NativeOpen {
        if replay.is_some() {
            return NativeOpen::Queue(replay);
        }
        if self.preparing_manual_queue() == Some(uri) {
            return NativeOpen::ManualQueue;
        }
        if self.preparing_source() == Some(uri) || self.explicitly_selected(uri) {
            return NativeOpen::Source(SourceOrigin::Explicit);
        }
        // A cut-in already pinned its own occurrence. Every other admission
        // must take the prepared selection, including a gap left during load.
        if self.owns_interrupted_open(uri, None) {
            return NativeOpen::Queue(None);
        }
        if self.queue.select_prepared(uri) {
            if let Some(ret) = &mut self.queue_return {
                ret.removed = None;
                ret.awaiting_load = true;
            }
            return NativeOpen::Queue(None);
        }
        if self.is_queue_active(Some(uri)) {
            NativeOpen::Queue(None)
        } else {
            NativeOpen::Source(SourceOrigin::Direct)
        }
    }

    fn queue_replay_matches(&self, uri: &MediaUri, target: QueueReplay) -> bool {
        self.queue.revision() == target.revision
            && self
                .queue_played
                .get(target.index)
                .is_some_and(|row| &row.item.uri == uri)
            && (!target.previous
                || self
                    .queue_return
                    .as_ref()
                    .is_some_and(|ret| target.index >= ret.played_base))
    }

    /// A regular open must still own the reserved occurrence. Previous can
    /// restore a played row, and a history click can replace a live alias.
    fn owns_interrupted_open(&self, uri: &MediaUri, replay: Option<QueueReplay>) -> bool {
        match replay {
            Some(target) => target.previous || self.is_queue_interruption(uri),
            None => self.queue.cursor() == Some(uri) && self.is_queue_interruption(uri),
        }
    }

    pub(crate) fn retains_interrupted_source(
        &self,
        uri: &MediaUri,
        replay: Option<QueueReplay>,
    ) -> bool {
        self.preparing_source() != Some(uri)
            && replay.is_none_or(|target| self.queue_replay_matches(uri, target))
            && self.owns_interrupted_open(uri, replay)
    }

    pub(crate) fn confirm_stream_item(
        &mut self,
        plugins: &PluginController,
        item: crate::plugins::ConfirmedStreamItem,
    ) {
        use crate::plugins::ConfirmedStreamItem;

        match item {
            ConfirmedStreamItem::Source(selected) => {
                let origin = if plugins.playlist_position(Some(&selected.uri)).is_some() {
                    SourceOrigin::Playlist(plugins.playlist_revision())
                } else {
                    SourceOrigin::Explicit
                };
                self.commit_source(super::SourceSelection {
                    uri: selected.uri,
                    row: selected.row,
                    origin,
                });
            }
            ConfirmedStreamItem::Queue {
                uri,
                replay,
                entry,
                interrupted,
            } => {
                if replay.is_some_and(|target| !self.queue_replay_matches(&uri, target)) {
                    // A late load may still play. It cannot claim a newly
                    // edited row with the same URI, or rewrite the queue.
                    self.select_playlist_source(uri);
                    return;
                }
                if !interrupted || !self.owns_interrupted_open(&uri, replay) {
                    self.queue_return = None;
                }
                if let Some(target) = replay {
                    self.restore_played_item(plugins, target.index, target.previous);
                } else if self.queue_return.is_none() {
                    if matches!(uri, MediaUri::Plugin { .. }) {
                        // An alias inserted during resolve has its own retained entry.
                        if self.queue_metadata.get(&uri) == entry.as_ref()
                            || self.queue.admitted_gap(&uri)
                        {
                            self.queue.finish_admission(Some(&uri));
                        } else {
                            self.queue.finish_admission(None);
                            if !self.queue.select_removed(&uri) {
                                self.select_playlist_source(uri);
                                return;
                            }
                        }
                    } else if self.queue.cursor() != Some(&uri) && self.queue.contains(&uri) {
                        self.queue.select(Some(uri));
                    }
                }
                if self.queue_return.is_none() {
                    self.selected_source = None;
                }
            }
        }
    }

    /// A scheduled URI can have both a detached occurrence and a live alias.
    /// Playback follows the cursor, while explicit queue edits target the alias.
    fn scheduled_position(&self, uri: &MediaUri) -> Option<usize> {
        self.queue
            .current_position(uri)
            .filter(|_| self.cut_ins.contains(uri))
    }

    /// The interrupted activity owns only scheduled rows or its own removed
    /// occurrence. Membership in the manual list does not authorize deletion.
    pub fn is_queue_interruption(&self, uri: &MediaUri) -> bool {
        self.queue_return.as_ref().is_some_and(|ret| {
            self.scheduled_position(uri).is_some()
                || ret.removed.as_ref().is_some_and(|row| &row.item.uri == uri)
        })
    }

    /// Queue ownership and the confirmed base index for display. A removed
    /// occurrence, a pending cut-in or an idle queue can be active without a row.
    pub(crate) fn queue_playback(&self, current: Option<&MediaUri>) -> (bool, Option<usize>) {
        let Some(uri) = current else {
            return (!self.queue.is_empty(), None);
        };
        if self.queue.is_empty() || self.explicitly_selected(uri) {
            return (false, None);
        }
        let cursor = self.queue.cursor();
        let Some(index) = self.queue.current_position(uri) else {
            let active = self.queue.has_removal_gap(uri)
                || (self.queue_return.is_some() && cursor == Some(uri));
            return (active, None);
        };
        // Native drops may identify a path before selection. Plugin rows need confirmation.
        let confirmed = !self
            .queue_return
            .as_ref()
            .is_some_and(|ret| ret.awaiting_load)
            && match cursor {
                Some(selected) => selected == uri,
                None => !matches!(uri, MediaUri::Plugin { .. }),
            };
        (true, confirmed.then_some(index))
    }

    pub fn queue_order(&self) -> QueueOrder {
        self.queue.order()
    }

    pub fn set_queue_order(&mut self, order: QueueOrder) {
        self.queue.set_order(order);
    }

    pub fn cycle_queue_order(&mut self) -> QueueOrder {
        self.queue.cycle_order()
    }

    /// Returns `true` when the persisted `PlayQueue` owns or anchors the active media item
    /// (or when idle with a non-empty queue).
    pub fn is_queue_active(&self, current: Option<&MediaUri>) -> bool {
        self.queue_playback(current).0
    }

    pub(crate) fn navigates_queue(&self, uri: &MediaUri) -> bool {
        self.opening_manual_queue(uri)
            || (!self.opening_source(uri) && self.is_queue_active(Some(uri)))
    }

    pub(crate) fn returning_plugin_source(&self, plugins: &PluginController) -> Option<&MediaUri> {
        if self.jobs.native_preparation.is_some() {
            return None;
        }
        let back = self.queue_return.as_ref()?;
        let occurrence = match back.source {
            ReturnSource::Plugin { revision, index } => Some((revision, index)),
            ReturnSource::Standalone | ReturnSource::Catalog { .. } => None,
        };
        plugins
            .opening_source(&back.anchor, occurrence)
            .then_some(&back.anchor)
    }

    fn step_origin<'a>(
        &self,
        plugins: &PluginController,
        current: Option<&'a MediaUri>,
        delta: isize,
    ) -> StepOrigin<'a> {
        if let Some(uri) = current {
            if self.opening_manual_queue(uri) {
                return StepOrigin::Queue;
            }
            let plugin_return = self.returning_plugin_source(plugins) == Some(uri);
            if plugin_return || self.opening_source(uri) {
                // A pending return already navigates from its anchor, but a
                // cancelled return must leave the interrupted queue untouched.
                if delta > 0 && self.queue_return_anchor() == Some(uri) && !self.cut_ins.is_empty()
                {
                    return StepOrigin::Insert(uri);
                }
                // Returning to a playlist follows its order even when the
                // filtered directory also contains the same row.
                if plugin_return {
                    return StepOrigin::Source;
                }
                // A directory click may overlap the interrupted list or queue.
                // A turn in a captured source can also point outside the visible directory.
                return if self.current_slot(uri).is_some() || self.source_gap(uri).is_some() {
                    StepOrigin::Directory
                } else {
                    StepOrigin::Source
                };
            }
            if let Some(ret) = &self.queue_return {
                // A pending successor can leave its predecessor in the player.
                let previous = self.queue_played[ret.played_base..]
                    .last()
                    .map_or(&ret.anchor, |row| &row.item.uri);
                if self.is_queue_interruption(uri)
                    || (ret.awaiting_load && uri == previous && self.queue.cursor() != Some(uri))
                {
                    return StepOrigin::Interruption;
                }
            }
        }
        if self.is_queue_active(current) {
            return StepOrigin::Queue;
        }
        if let Some(uri) = current
            && delta > 0
            && self.queue_return.is_none()
            && !self.cut_ins.is_empty()
        {
            return StepOrigin::Insert(uri);
        }
        StepOrigin::Source
    }

    pub fn can_step_media(
        &self,
        plugins: &PluginController,
        current: Option<&MediaUri>,
        delta: isize,
        shuffle: bool,
    ) -> bool {
        match self.step_origin(plugins, current, delta) {
            StepOrigin::Insert(_) => return true,
            StepOrigin::Interruption => {
                let ret = self.queue_return.as_ref().expect("interrupted source");
                if delta == 0 {
                    return false;
                }
                if delta < 0 {
                    return self.queue_played.len() > ret.played_base
                        || self.can_return(plugins, ret)
                        || self.previous_queued_item().is_some();
                }
                if self.next_cut_in_start(ret).is_some() {
                    return true;
                }
                if !self.can_return(plugins, ret) {
                    return false;
                }
                return match ret.source {
                    ReturnSource::Plugin { index, .. } => plugins
                        .playlist_step_target(Some(&ret.anchor), delta, shuffle, Some(index))
                        .is_some(),
                    // A manual Next can always wrap to a valid local anchor.
                    ReturnSource::Catalog { .. } => true,
                    ReturnSource::Standalone => false,
                };
            }
            StepOrigin::Queue => return can_step_queue(&self.queue, current, delta),
            StepOrigin::Source => {
                if plugins.playlist_position(current).is_some() {
                    return plugins.can_step_playlist(current, delta, shuffle);
                }
                if let Some((_, items, Some(index))) = self.play_source_view(current) {
                    return IndexedStep::can_open_neighbor(items.len(), Some(index));
                }
            }
            StepOrigin::Directory => {}
        }
        let index = current.and_then(|uri| self.current_slot(uri)?.playable_pos);
        IndexedStep::can_open_neighbor(self.playable_count(), index)
    }

    /// When the active directory filter/search excludes the currently playing item from
    /// the same directory, step from its anchor position in the directory's sort order
    /// to the next/previous matching playable item (never landing on hidden media kinds).
    fn step_from_excluded_catalog_item(
        &self,
        current: &MediaUri,
        delta: isize,
        wrap: bool,
    ) -> Option<StepAction> {
        let dir = delta.signum();
        if dir == 0 {
            return None;
        }
        let gap = self.source_gap(current)?;
        // The next playable already occupies the gap. Previous is one slot left.
        let index =
            iris_core::catalog::step_index(self.playable_count(), gap.playable, dir.min(0), wrap);
        Some(match index {
            Some(pos) => StepAction::OpenCatalogItem(self.cache.visible().playable_at(pos).clone()),
            None => StepAction::EndOfList,
        })
    }

    /// Execute the same route used to enable Previous and Next.
    pub fn step<P: SessionPort>(
        &mut self,
        plugins: &mut PluginController,
        player: &mut P,
        settings: &Settings,
        current: Option<&MediaUri>,
        opts: StepOptions,
        now: Instant,
    ) -> StepAction {
        let StepOptions { delta, wrap, .. } = opts;
        match self.step_origin(plugins, current, delta) {
            StepOrigin::Insert(uri) => self.begin_queue_cut_in(plugins, uri),
            StepOrigin::Interruption => self
                .step_queue_cut_in(plugins, player, settings, opts, now)
                .unwrap_or(StepAction::Noop),
            StepOrigin::Directory => self.step_directory(player, current, opts),
            StepOrigin::Source => self.step_source(plugins, player, settings, current, opts, now),
            StepOrigin::Queue => {
                let next_q = if let Some(u) = current {
                    self.queue.advance_with_order(u, delta, wrap).cloned()
                } else {
                    self.queue.first_for_step(delta).cloned()
                };
                match next_q {
                    Some(q)
                        if current == Some(&q.uri)
                            && self.queue.turn_position(&q.uri).is_some() =>
                    {
                        StepAction::ReplayCurrent
                    }
                    // A turn already routed through the manual list must keep
                    // that choice even if the preceding click never loads.
                    Some(q) => StepAction::OpenMediaUri {
                        intent: MediaOpenIntent::ManualQueue,
                        uri: q.uri,
                        title: Some(q.title),
                    },
                    None => StepAction::EndOfQueue,
                }
            }
        }
    }

    fn step_source<P: SessionPort>(
        &mut self,
        plugins: &mut PluginController,
        player: &mut P,
        settings: &Settings,
        current: Option<&MediaUri>,
        opts: StepOptions,
        now: Instant,
    ) -> StepAction {
        let StepOptions {
            delta,
            wrap,
            shuffle,
        } = opts;
        let source_ix = current.and_then(|u| self.play_source_position(u));
        let playlist_step = self.with_plugin_parts(|store, active_source| {
            let ctx = PluginContext {
                player,
                store,
                settings,
                active_source,
                ownership: None,
            };
            plugins.step_playlist(ctx, current, delta, wrap, shuffle, now)
        });
        if let Some(step) = playlist_step {
            return match step {
                PluginPlaylistStep::Outcome(out) => StepAction::PluginPlaylist(out),
                PluginPlaylistStep::ReplayCurrent => StepAction::ReplayCurrent,
            };
        }

        if let (Some(ix), Some(src)) = (source_ix, self.play_source.as_mut()) {
            let len = src.items.len();
            return match src.shuffle.step(len, Some(ix), delta, wrap, shuffle) {
                IndexedStep::Replay => StepAction::ReplayCurrent,
                IndexedStep::Open(next) => StepAction::OpenCatalogItem(src.items[next].clone()),
                IndexedStep::End => StepAction::EndOfList,
            };
        }

        self.step_directory(player, current, opts)
    }

    fn step_directory(
        &mut self,
        player: &impl SessionPort,
        current: Option<&MediaUri>,
        opts: StepOptions,
    ) -> StepAction {
        let StepOptions {
            delta,
            wrap,
            shuffle,
        } = opts;
        let len = self.playable_count();
        if len == 0 {
            let can_eof_replay = wrap
                && current.is_some()
                && player.state().ended
                && !player.state().is_live
                && matches!(player.kind(), Some(Kind::Video | Kind::Audio));
            return if can_eof_replay {
                StepAction::ReplayCurrent
            } else {
                StepAction::Noop
            };
        }
        let cur_ix = current.and_then(|u| self.current_slot(u)?.playable_pos);
        if !shuffle
            && cur_ix.is_none()
            && let Some(cur) = current
            && let Some(action) = self.step_from_excluded_catalog_item(cur, delta, wrap)
        {
            return action;
        }
        match self.catalog_shuffle.step(len, cur_ix, delta, wrap, shuffle) {
            IndexedStep::Replay => StepAction::ReplayCurrent,
            IndexedStep::Open(ix) => {
                StepAction::OpenCatalogItem(self.cache.visible().playable_at(ix).clone())
            }
            IndexedStep::End => StepAction::EndOfList,
        }
    }
}

impl CatalogController {
    fn build_queue_return(
        &self,
        plugins: &PluginController,
        anchor: &MediaUri,
    ) -> Option<super::QueueReturn> {
        // A private item may still be playing after exit. Do not make it a
        // return target for a subsequent public queue cut-in.
        if self.queue_before_privacy.is_none()
            && (self.current_media_private || self.store.playback_progress_suppressed())
        {
            return None;
        }
        let source = if let Some((_, index)) = plugins.playlist_position(Some(anchor)) {
            ReturnSource::Plugin {
                revision: plugins.playlist_revision(),
                index,
            }
        } else if self.play_source_position(anchor).is_some() {
            ReturnSource::Catalog {
                revision: self.play_source_revision,
            }
        } else {
            ReturnSource::Standalone
        };
        Some(super::QueueReturn {
            removed: None,
            awaiting_load: true,
            anchor: anchor.clone(),
            source,
            played_base: self.queue_played.len(),
        })
    }

    fn can_return(&self, plugins: &PluginController, back: &super::QueueReturn) -> bool {
        match back.source {
            ReturnSource::Plugin { revision, index } => {
                plugins.playlist_revision() == revision
                    && plugins
                        .playlist_position(Some(&back.anchor))
                        .is_some_and(|(_, ix)| ix == index)
            }
            ReturnSource::Catalog { revision } => {
                self.play_source_revision == revision
                    && self.play_source_position(&back.anchor).is_some()
            }
            ReturnSource::Standalone => true,
        }
    }

    fn resume_source<P: SessionPort>(
        &mut self,
        plugins: &mut PluginController,
        player: &mut P,
        settings: &Settings,
        opts: StepOptions,
        now: Instant,
    ) -> Option<StepAction> {
        let back = self.queue_return.as_ref()?;
        let valid = self.can_return(plugins, back);
        let source = back.source;
        let anchor = back.anchor.clone();
        // Next has consumed the final row. Previous only requests a source
        // open: its confirmation will release the still-playing cut-in.
        if opts.delta > 0 || !valid {
            self.queue_return = None;
            self.queue.select(None);
        }
        if !valid {
            return Some(StepAction::EndOfList);
        }
        if opts.delta > 0 {
            if matches!(source, ReturnSource::Standalone) {
                return Some(StepAction::EndOfList);
            }
            let action = self.step_source(plugins, player, settings, Some(&anchor), opts, now);
            // A one-item source wraps to its anchor, never to the last cut-in item.
            if !matches!(action, StepAction::ReplayCurrent) {
                return Some(action);
            }
        }
        Some(match source {
            ReturnSource::Plugin { index, .. } => {
                let out = self.with_plugin_parts(|store, active_source| {
                    let ctx = PluginContext {
                        player,
                        store,
                        settings,
                        active_source,
                        ownership: None,
                    };
                    plugins.resolve_playlist_occurrence(ctx, index, now)
                });
                StepAction::PluginPlaylist(out)
            }
            ReturnSource::Catalog { .. } => self
                .play_source_view(Some(&anchor))
                .and_then(|(_, items, pos)| items.get(pos?))
                .cloned()
                .map_or(StepAction::EndOfList, StepAction::OpenCatalogItem),
            ReturnSource::Standalone => StepAction::OpenMediaUri {
                intent: MediaOpenIntent::ReturnSource,
                title: self.store.recent_title(&anchor).map(str::to_owned),
                uri: anchor,
            },
        })
    }

    pub(super) fn take_played_item(&mut self, index: usize) -> super::PlayedQueueItem {
        if let Some(ret) = self.queue_return.as_mut()
            && index < ret.played_base
        {
            ret.played_base -= 1;
        }
        self.queue_played.remove(index)
    }

    /// History clicks and Previous resolve the selected occurrence using the
    /// existing queue origin. Only a confirmed load commits the edit.
    pub(crate) fn replay_played_item<P: SessionPort>(
        &mut self,
        plugins: &mut PluginController,
        player: &mut P,
        settings: &Settings,
        index: usize,
        previous: bool,
        now: Instant,
    ) -> Option<StepAction> {
        let item = &self.queue_played.get(index)?.item;
        let title = Some(item.title.clone());
        let uri = item.uri.clone();
        let replay = QueueReplay {
            revision: self.queue.revision(),
            index,
            previous,
        };
        let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = &uri
        else {
            return Some(StepAction::OpenMediaUri {
                uri,
                title,
                intent: MediaOpenIntent::Replay(replay),
            });
        };
        let (intent, folder) = self.queue_intent(plugins, &uri, Some(replay), false);
        let out = self.with_plugin_parts(|store, active_source| {
            let mut ctx = PluginContext {
                player,
                store,
                settings,
                active_source,
                ownership: None,
            };
            let params = crate::plugins::ResolveEntryParams {
                plugin_id,
                source_id,
                entry_id,
                title,
                variant: None,
            };
            plugins.resolve_in_folder_with_intent(&mut ctx, params, folder, intent, now)
        });
        Some(StepAction::PluginPlaylist(out))
    }

    /// A direct history click only replaces an existing alias in place.
    /// Previous also inserts the row before the current item or its gap.
    fn restore_played_item(&mut self, plugins: &PluginController, index: usize, previous: bool) {
        let item = &self.queue_played[index].item;
        if !self.queue.replace_occurrence(item) && !previous {
            // A direct click outside the live list ends the former cut-in.
            // Keep the row in history, even if its old gap has since expired.
            self.queue_return = None;
            self.queue.select_detached(&item.uri);
            return;
        }
        let played = self.take_played_item(index);
        let item = played.item;
        self.queue_metadata.remove(&item.uri);
        if let Some(grant) = played.metadata.filter(|entry| entry.live(plugins)) {
            self.queue_metadata.insert(item.uri.clone(), grant);
        }
        let uri = item.uri.clone();
        if previous {
            let current = self.queue.cursor().cloned();
            let restored = self.queue.insert_next(current.as_ref(), item);
            self.schedule_queue_rows(restored, 1);
            if let Some(current) = current.and_then(|uri| self.queue.current_position(&uri)) {
                self.place_queue_before(restored, current);
            }
        }
        self.queue.select(Some(uri));
        if let Some(ret) = &mut self.queue_return {
            ret.removed = None;
            ret.awaiting_load = false;
        }
    }

    fn select_cut_in_item(&mut self, item: QueueItem) -> StepAction {
        // Turning back from a pending return can select the very row that
        // is still playing. Its confirmation survives a cancelled retry.
        if let Some(ret) = self.queue_return.as_mut()
            && (ret.removed.is_some() || self.queue.cursor() != Some(&item.uri))
        {
            ret.awaiting_load = true;
            ret.removed = None;
        }
        self.queue.select(Some(item.uri.clone()));
        StepAction::OpenMediaUri {
            intent: MediaOpenIntent::Select,
            uri: item.uri,
            title: Some(item.title),
        }
    }

    /// Next wraps once, so its search has a result exactly when a scheduled
    /// row survives consumption. The controls only need to know that it exists.
    fn next_cut_in_start(&self, ret: &super::QueueReturn) -> Option<&QueueItem> {
        let uri = self.queue.cursor()?;
        let removed = ret.removed.is_some();
        // Retry an unconfirmed row. A removed occurrence instead continues at
        // its gap, and any new row with the same URI is a valid successor.
        if ret.awaiting_load && !removed {
            return self.queue.get(self.scheduled_position(uri)?);
        }
        let consumed = usize::from(!removed && self.cut_ins.contains(uri));
        if self.cut_ins.len() == consumed {
            return None;
        }
        self.queue.step_with_order(uri, 1, true)
    }

    /// Search in display order, including the start row. Only Next wraps.
    fn cut_in_target<'a>(&'a self, first: &'a QueueItem, delta: isize) -> Option<&'a QueueItem> {
        if self.cut_ins.contains(&first.uri) {
            return Some(first);
        }
        let start = self.queue.slot_of(self.queue.position_of(&first.uri)?)?;
        let order = self.queue.shuffle_order();
        let len = self.queue.len();
        let count = if delta < 0 { start + 1 } else { len };
        (1..count).find_map(|offset| {
            let slot = if delta < 0 {
                start - offset
            } else {
                (start + offset) % len
            };
            let row = self.queue.get(order.map_or(slot, |o| o[slot]))?;
            self.cut_ins.contains(&row.uri).then_some(row)
        })
    }

    /// Previous at the start of a cut-in goes back to its source even in repeat-all.
    fn previous_queued_item(&self) -> Option<&QueueItem> {
        // A removed cut-in with no played predecessor returns to its source.
        // In particular a fresh shuffle has no slot for a deleted row.
        if self.queue_return.as_ref()?.removed.is_some() {
            return None;
        }
        let uri = self.queue.cursor()?;
        let first = if self.queue.order() == QueueOrder::Shuffle {
            self.queue.step_with_order(uri, -1, false)?
        } else {
            self.queue.step(uri, -1, false)?
        };
        self.cut_in_target(first, -1)
    }

    /// 插队: `Next` on a source item plays the queue first, consuming each queued item it
    /// leaves, then hands back to the source item after the one the queue cut in on.
    /// `Prev` while playing a cut-in queue item walks back through played cut-in queue items
    /// (re-queuing them in order) and finally returns cleanly to the play-source anchor.
    fn step_queue_cut_in<P: SessionPort>(
        &mut self,
        plugins: &mut PluginController,
        player: &mut P,
        settings: &Settings,
        opts: StepOptions,
        now: Instant,
    ) -> Option<StepAction> {
        let delta = opts.delta;
        if delta == 0 {
            return None;
        }
        if delta < 0 {
            let ret = self.queue_return.as_ref()?;
            if self.queue_played.len() > ret.played_base {
                return self.replay_played_item(
                    plugins,
                    player,
                    settings,
                    self.queue_played.len() - 1,
                    true,
                    now,
                );
            }
            if let Some(prev) = self.previous_queued_item().cloned() {
                return Some(self.select_cut_in_item(prev));
            }
            // At the start of the cut-in queue: return to the source anchor while leaving
            // `self.queue` intact so a subsequent `Next` re-enters the queue cleanly.
            return self.resume_source(plugins, player, settings, opts, now);
        }
        // Use the cut-in cursor for both preview and consumption. The player
        // may already be loading a different occurrence of a queued URI.
        let ret = self.queue_return.as_ref()?;
        let next = self
            .next_cut_in_start(ret)
            .and_then(|row| self.cut_in_target(row, 1))
            .cloned();
        let done = if ret.awaiting_load {
            None
        } else if let Some(row) = &ret.removed {
            // The history changes even when the playing row is already gone.
            self.queue.invalidate_rows();
            Some(row.clone())
        } else {
            self.queue
                .cursor()
                .and_then(|uri| self.scheduled_position(uri))
                .and_then(|ix| self.queue.remove_at(ix))
                .map(|item| {
                    self.cut_ins.remove(&item.uri);
                    super::PlayedQueueItem {
                        metadata: self.queue_metadata.remove(&item.uri),
                        item,
                    }
                })
        };
        if let Some(done) = done {
            if let Some(pos) = self
                .queue_played
                .iter()
                .position(|q| q.item.uri == done.item.uri)
            {
                self.take_played_item(pos);
            }
            self.queue_played.push(done);
            if self.queue_played.len() > super::QUEUE_PLAYED_CAP {
                self.take_played_item(0);
            }
        }
        if let Some(next) = next {
            return Some(self.select_cut_in_item(next));
        }
        self.resume_source(plugins, player, settings, opts, now)
    }

    /// Source item playback returns to after the queue that cut in runs out.
    pub fn queue_return_anchor(&self) -> Option<&MediaUri> {
        self.queue_return.as_ref().map(|r| &r.anchor)
    }

    /// Only stepping forward from a source consumes temporary queue items.
    pub(crate) fn begin_queue_cut_in(
        &mut self,
        plugins: &PluginController,
        anchor: &MediaUri,
    ) -> StepAction {
        let Some(first) = self
            .queue
            .first_for_step(1)
            .and_then(|row| self.cut_in_target(row, 1))
            .cloned()
        else {
            return StepAction::Noop;
        };
        if self.queue_return_anchor() != Some(anchor) {
            self.queue_return = self.build_queue_return(plugins, anchor);
        }
        if self.queue_return.is_none() {
            self.selected_source = None;
        }
        self.select_cut_in_item(first)
    }

    fn play_source_position(&self, uri: &MediaUri) -> Option<usize> {
        let src = self.play_source.as_ref()?;
        let row = self.source_row_uri(uri, src.origin == Some(PlaySourceOrigin::Favorites));
        let rows = self.cache.visible();
        if let Some(order) = &src.items.positions
            && std::sync::Arc::ptr_eq(order, &rows.playable_indices)
            && let Some(pos) = self.cache.current.and_then(|slot| slot.playable_pos)
            && src.items[pos].row_uri() == row
        {
            return (&src.items[pos].uri == uri).then_some(pos);
        }
        let pos = src.items.position(row)?;
        (&src.items[pos].uri == uri).then_some(pos)
    }

    /// Title and playable items of the list `Next` follows, plus `uri`'s index in it.
    pub fn play_source_view(
        &self,
        uri: Option<&MediaUri>,
    ) -> Option<(&str, &super::CatalogItems, Option<usize>)> {
        let src = self.play_source.as_ref()?;
        let pos = uri.and_then(|u| self.play_source_position(u));
        let title = src.title.as_deref().unwrap_or_else(|| {
            self.default_source_title(src.origin == Some(PlaySourceOrigin::Favorites))
        });
        Some((title, &src.items, pos))
    }

    /// Queue items already played this session after cutting in (oldest first).
    pub(crate) fn queue_played(&self) -> &[super::PlayedQueueItem] {
        &self.queue_played
    }
}
