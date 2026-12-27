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

use super::{CatalogController, ReturnSource};
use crate::playback::QueueReplay;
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
        replay: Option<QueueReplay>,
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
pub fn plan_open_paths(paths: Vec<PathBuf>) -> OpenBatchPlan {
    let (packages, mut media_paths): (Vec<_>, Vec<_>) = paths.into_iter().partition(|p| {
        p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("irisplugin"))
    });
    let package_to_review = packages.into_iter().next();
    media_paths.retain(|path| !path.as_os_str().is_empty());
    let mut subtitles: Vec<_> = media_paths
        .extract_if(.., |path| library::is_subtitle(path))
        .collect();
    let is_document = |path: &PathBuf| iris_core::document::is_document_path(path);
    let ignored_paths;
    let media_action = if media_paths.first().is_some_and(is_document) {
        let document = media_paths.swap_remove(0);
        ignored_paths = media_paths.len() + subtitles.len();
        subtitles.clear();
        OpenMediaBatchAction::Document(document)
    } else {
        ignored_paths = media_paths.extract_if(.., |path| is_document(path)).count();
        match media_paths.len() {
            0 => OpenMediaBatchAction::None,
            1 => OpenMediaBatchAction::SinglePath(media_paths.remove(0)),
            _ => OpenMediaBatchAction::MultiQueue(media_paths),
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
    for raw in paths {
        let resolved = library::safe_resolve_path(&raw);
        if resolved.metadata().is_ok_and(|m| m.is_file())
            && iris_core::archive::is_archive(&resolved)
        {
            if let Ok(dir) = iris_core::archive::index_archive(&resolved) {
                let archive_path = dir.archive_path().to_path_buf();
                for entry in dir.entries {
                    items.push(QueueItem::new(
                        MediaUri::archive(&archive_path, entry.entry_path),
                        entry.name,
                        entry.kind,
                    ));
                }
            }
            continue;
        }
        if let Some(entry) = library::entry_from_path(resolved) {
            items.push(QueueItem::from_local_entry(&entry));
        }
    }
    items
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
        Some(current) => queue
            .step_with_order(current, delta, true)
            .is_some_and(|next| &next.uri != current || queue.current_position(current).is_none()),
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
        self.bump_dir_generation();
        let out = plugins.close_browse(&mut self.active_source);
        self.plugin_sort_override = None;
        self.active_source = ActiveSource::Local;
        self.cache.built_rows_key = None;
        self.sidebar_mode = SidebarMode::Browse;
        self.rebuild_rows(plugins, current_uri, current_local);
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
    pub fn refresh_plugin_source(
        &mut self,
        plugins: &mut PluginController,
        plugin_id: &str,
        source_id: &str,
        search_open: bool,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        let ActiveSource::Plugin(view) = &self.active_source else {
            return None;
        };
        if view.plugin_id != plugin_id || view.source_id != source_id {
            return None;
        }
        let folder_id = view.folder_id.clone();
        let query = remote_search_query(view.supports_search && search_open, &self.search_query);
        Some(self.browse_plugin_source(
            plugins,
            SourceBrowseParams {
                plugin_id,
                source_id,
                folder_id,
                page: None,
                query,
            },
            now,
        ))
    }

    /// Submits the current `search_query`: triggers remote plugin `browse` when the active plugin
    /// source supports server-side search, otherwise filters local/cached rows in place (`None`).
    pub fn submit_directory_search(
        &mut self,
        plugins: &mut PluginController,
        current_uri: Option<&MediaUri>,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        if let ActiveSource::Plugin(ps) = &self.active_source
            && ps.supports_search
        {
            let (pid, sid, folder_id) = (
                ps.plugin_id.clone(),
                ps.source_id.clone(),
                ps.folder_id.clone(),
            );
            let query = remote_search_query(true, &self.search_query);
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
        } else {
            if self
                .cache
                .built_rows_key
                .as_ref()
                .is_some_and(|k| k.filter == self.filter && k.search_query == self.search_query)
            {
                self.sync_current_selection(current_uri);
            } else {
                self.filter_rows(current_uri);
            }
            None
        }
    }

    /// Clears `search_query` and, when the active remote plugin source was showing
    /// server-side search results (`remote_search_query.is_some()`), re-browses the
    /// same location with `query: None` to restore the normal feed.
    pub fn clear_directory_search(
        &mut self,
        plugins: &mut PluginController,
        current_uri: Option<&MediaUri>,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        self.clear_search_query(current_uri);
        if let ActiveSource::Plugin(ps) = &self.active_source
            && ps.remote_search_query.is_some()
        {
            let (pid, sid, folder_id) = (
                ps.plugin_id.clone(),
                ps.source_id.clone(),
                ps.folder_id.clone(),
            );
            Some(self.browse_plugin_source(
                plugins,
                SourceBrowseParams {
                    plugin_id: &pid,
                    source_id: &sid,
                    folder_id,
                    page: None,
                    query: None,
                },
                now,
            ))
        } else {
            None
        }
    }

    /// Updates a plugin source filter value and immediately triggers a fresh `browse` if a plugin source is active.
    pub fn select_plugin_source_filter(
        &mut self,
        plugins: &mut PluginController,
        filter_id: &str,
        value: Option<String>,
        search_open: bool,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        let ActiveSource::Plugin(view) = &self.active_source else {
            return None;
        };
        let (pid, sid, folder_id, supports_search) = (
            view.plugin_id.clone(),
            view.source_id.clone(),
            view.folder_id.clone(),
            view.supports_search,
        );
        plugins.set_source_filter_value(filter_id, value);
        let query = remote_search_query(supports_search && search_open, &self.search_query);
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

    /// Returns the bookmark for the current local folder, archive, or plugin folder.
    pub fn current_location_bookmark(&self) -> Option<&PinnedBookmark> {
        match &self.active_source {
            ActiveSource::Local => {
                let folder = self.local_dir.folder()?;
                self.locations.bookmarks.iter().find(|b| {
                    b.folder_id.is_none()
                        && matches!(&b.uri, MediaUri::Local(p) if p.as_path() == folder)
                })
            }
            ActiveSource::Archive => {
                let archive = self.archive_dir.as_ref()?.archive_path();
                self.locations.bookmarks.iter().find(|b| {
                    b.folder_id.is_none()
                        && matches!(&b.uri, MediaUri::Local(p) if p.as_path() == archive)
                })
            }
            ActiveSource::Plugin(ps) => self.locations.bookmarks.iter().find(|b| match &b.uri {
                MediaUri::Plugin {
                    plugin_id,
                    source_id,
                    ..
                } => {
                    plugin_id == &ps.plugin_id
                        && source_id == &ps.source_id
                        && b.folder_id.as_deref() == ps.folder_id.as_deref()
                }
                _ => false,
            }),
        }
    }

    /// Pins the currently browsed local folder, archive, or plugin source folder to `locations.json`.
    pub fn pin_current_location(&mut self) -> Result<PinnedBookmark, &'static str> {
        let (name, uri, folder_id) = match &self.active_source {
            ActiveSource::Local => {
                let Some(folder) = self.local_dir.folder().map(Path::to_path_buf) else {
                    return Err(self
                        .locale
                        .pick("当前未打开本地文件夹", "No local folder is currently open"));
                };
                let name = folder
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| folder.display().to_string());
                (name, MediaUri::Local(folder), None)
            }
            ActiveSource::Archive => {
                let Some(dir) = self.archive_dir.as_ref() else {
                    return Err(self
                        .locale
                        .pick("当前未打开压缩包", "No archive is currently open"));
                };
                (
                    dir.display_name(),
                    MediaUri::Local(dir.archive_path().to_path_buf()),
                    None,
                )
            }
            ActiveSource::Plugin(ps) => (
                ps.title.clone(),
                MediaUri::Plugin {
                    plugin_id: ps.plugin_id.clone(),
                    source_id: ps.source_id.clone(),
                    entry_id: ps.folder_id.clone().unwrap_or_default(),
                },
                ps.folder_id.clone(),
            ),
        };
        self.pin_bookmark(name, uri, folder_id)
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
        match &bm.uri {
            MediaUri::Local(path) => {
                let out = self.close_plugin_browse(plugins);
                self.cache.built_rows_key = None;
                self.sidebar_mode = SidebarMode::Browse;
                (BookmarkAction::OpenLocal(path.clone()), out)
            }
            MediaUri::Archive { archive, entry } => {
                let out = self.close_plugin_browse(plugins);
                self.cache.built_rows_key = None;
                self.sidebar_mode = SidebarMode::Browse;
                (
                    BookmarkAction::OpenArchiveEntry {
                        archive: archive.clone(),
                        entry: entry.clone(),
                    },
                    out,
                )
            }
            MediaUri::Plugin {
                plugin_id,
                source_id,
                ..
            } => {
                self.sidebar_mode = SidebarMode::Browse;
                (
                    BookmarkAction::BrowsePlugin {
                        plugin_id: plugin_id.clone(),
                        source_id: source_id.clone(),
                        folder_id: bm.folder_id.clone(),
                    },
                    PluginBatchOutcome::default(),
                )
            }
            MediaUri::HttpUrl(url) => (
                BookmarkAction::OpenDirectStream {
                    url: url.clone(),
                    title: Some(bm.name.clone()),
                },
                PluginBatchOutcome::default(),
            ),
        }
    }

    pub fn push_queue_item(&mut self, item: QueueItem) -> bool {
        self.queue.push(item)
    }

    pub fn extend_queue_with_idle_check(
        &mut self,
        items: Vec<QueueItem>,
        player_idle: bool,
    ) -> (usize, Option<QueueItem>) {
        self.insert_queue_items(items, None, player_idle)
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
        let first = if idle { items.first().cloned() } else { None };
        (self.queue.insert_before(at, items), first)
    }

    pub fn extend_queue_from_catalog(&mut self, plugins: &PluginController) -> usize {
        if self.active_source.is_local() || self.active_source.is_archive() {
            return self.queue.extend_catalog(self.cache.items());
        }
        let start = self.queue.len();
        for row in self.cache.items() {
            if let Some(item) = QueueItem::from_catalog_item(row)
                && !self.queue.contains(&item.uri)
                && let Ok(entry) = crate::plugins::QueuedSourceEntry::from_native(
                    plugins,
                    row.row_uri(),
                    &item.uri,
                )
                && self.queue.push(item)
            {
                self.queue_metadata.insert(row.uri.clone(), entry);
            }
        }
        self.queue.len() - start
    }

    pub fn replace_queue_from_entries(&mut self, entries: &[Entry]) {
        self.queue.replace_from_entries(entries);
        self.queue_return = None;
        self.queue_played.clear();
        self.queue_metadata.clear();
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
        let removed = self.queue.remove_indices(indices);
        if removed.is_empty() {
            return removed;
        }
        if self.queue.is_empty() {
            self.queue_return = None;
            self.queue_played.clear();
            self.queue_metadata.clear();
        } else {
            for item in &removed {
                let metadata = self.queue_metadata.remove(&item.uri);
                if let Some(ret) = &mut self.queue_return
                    && ret.removed.is_none()
                    && self.queue.cursor() == Some(&item.uri)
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
        self.queue.clear();
        self.queue_return = None;
        self.queue_played.clear();
        self.queue_metadata.clear();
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
        self.queue.insert_next(queue_cursor, item)
    }

    pub fn move_queue_slot(&mut self, from: usize, to: usize) -> bool {
        self.queue.move_slot(from, to)
    }

    pub(crate) fn invalidate_playlist_rows(&mut self) {
        self.queue.invalidate_rows();
    }

    pub(crate) fn play_source_revision(&self) -> u64 {
        self.play_source_revision
    }

    pub(crate) fn play_source_shuffle(&self) -> &crate::state_util::ShufflePlan {
        self.play_source
            .as_ref()
            .map_or(&self.catalog_shuffle, |src| &src.shuffle)
    }

    pub fn select_playlist_source(&mut self, uri: MediaUri) {
        self.queue_return = None;
        self.queue.select(None);
        self.selected_source = Some(crate::plugins::SelectedSource { uri, row: None });
    }

    pub(super) fn catalog_row_uri<'a>(&'a self, uri: &'a MediaUri) -> &'a MediaUri {
        self.selected_source
            .as_ref()
            .filter(|selected| &selected.uri == uri)
            .and_then(|selected| selected.row.as_deref())
            .unwrap_or(uri)
    }

    pub(crate) fn prepare_native_queue_item(&mut self, uri: Option<&MediaUri>) {
        self.queue
            .prepare_selection(uri.filter(|_| self.queue_return.is_none()));
    }

    pub(crate) fn reserve_native_queue_item(&mut self, uri: &MediaUri) -> bool {
        if self.queue_return.is_some() {
            return self.is_queue_active(Some(uri));
        }
        self.selected_source.as_ref().is_none_or(|s| &s.uri != uri)
            && (self.queue.select_prepared(uri) || self.is_queue_active(Some(uri)))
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

    /// A removal gap is only a navigation hint. Previous can restore history
    /// older than the gap cache, while opening a removed path by hand cannot.
    pub(crate) fn retains_interrupted_source(
        &self,
        uri: &MediaUri,
        replay: Option<QueueReplay>,
    ) -> bool {
        self.queue_return.is_some()
            && match replay {
                Some(target) => {
                    self.queue_replay_matches(uri, target)
                        && (target.previous || self.queue.contains(uri))
                }
                None => self.queue.cursor() == Some(uri) || self.queue.contains(uri),
            }
    }

    pub(crate) fn confirm_stream_item(
        &mut self,
        plugins: &PluginController,
        item: crate::plugins::ConfirmedStreamItem,
    ) {
        use crate::plugins::ConfirmedStreamItem;

        match item {
            ConfirmedStreamItem::Source(selected) => {
                self.queue_return = None;
                self.queue.select(None);
                self.selected_source = Some(selected);
            }
            ConfirmedStreamItem::Queue { uri, replay, entry } => {
                if let Some(target) = replay {
                    if !self.queue_replay_matches(&uri, target) {
                        // A late load may still play. It cannot claim a newly
                        // edited row with the same URI, or rewrite the queue.
                        self.select_playlist_source(uri);
                        return;
                    }
                    self.restore_played_item(plugins, target.index, target.previous);
                } else if self.queue_return.is_none() && matches!(uri, MediaUri::Plugin { .. }) {
                    // The previous manual selection remains active during resolve.
                    // An alias inserted in the meantime has its own retained entry.
                    if self.queue_metadata.get(&uri) == entry.as_ref() {
                        self.queue.select(Some(uri));
                    } else if !self.queue.select_removed(&uri) {
                        self.select_playlist_source(uri);
                        return;
                    }
                }
                if self.queue_return.is_none() {
                    self.selected_source = None;
                }
            }
        }
    }

    pub fn is_queue_interruption(&self, uri: &MediaUri) -> bool {
        self.queue_return.is_some()
            && (self.queue.cursor() == Some(uri) || self.queue.owns_or_anchored(uri))
    }

    /// Queue ownership and the confirmed base index for display. A removed
    /// occurrence, a pending cut-in or an idle queue can be active without a row.
    pub(crate) fn queue_playback(&self, current: Option<&MediaUri>) -> (bool, Option<usize>) {
        let Some(uri) = current else {
            return (!self.queue.is_empty(), None);
        };
        if self.queue.is_empty()
            || (self.queue_return.is_none()
                && self.selected_source.as_ref().is_some_and(|s| &s.uri == uri))
        {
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

    pub fn can_step_media(
        &self,
        plugins: &PluginController,
        current: Option<&MediaUri>,
        delta: isize,
        shuffle: bool,
    ) -> bool {
        if let Some(ret) = &self.queue_return
            && current.is_some_and(|u| self.is_queue_interruption(u))
        {
            if delta < 0 {
                return self.queue_played.len() > ret.played_base
                    || self.previous_queued_item().is_some()
                    || self.can_return(plugins, ret);
            }
            if delta > 0 {
                if self.next_cut_in_item(ret).is_some() {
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
        }
        if delta > 0
            && current.is_some()
            && !self.queue.is_empty()
            && !self.is_queue_active(current)
        {
            return true;
        }
        if self.is_queue_active(current) {
            return can_step_queue(&self.queue, current, delta);
        }
        if plugins.playlist_position(current).is_some() {
            return plugins.can_step_playlist(current, delta, shuffle);
        }
        if let Some((_, items, Some(_))) = self.play_source_view(current) {
            return items.len() > 1;
        }
        if let Some(cur) = current
            && self.filter != MediaFilter::FavoritesOnly
            && self.uri_slots().get(self.catalog_row_uri(cur)).is_none()
            && self
                .cache
                .sorted_source_items
                .iter()
                .any(|item| item.row_uri() == self.catalog_row_uri(cur))
        {
            return self.cache.playable_count > 0;
        }
        self.cache.playable_count > 1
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
        if dir == 0 || self.filter == MediaFilter::FavoritesOnly {
            return None;
        }
        let source = self.cache.sorted_source_items.as_slice();
        let target = self.catalog_row_uri(current);
        let anchor = source.iter().position(|item| item.row_uri() == target)?;
        let slots = self.uri_slots();
        let max_steps = if wrap {
            source.len().saturating_sub(1)
        } else if dir > 0 {
            source.len().saturating_sub(1 + anchor)
        } else {
            anchor
        };
        for distance in 1..=max_steps {
            let idx = (anchor as isize + dir * distance as isize).rem_euclid(source.len() as isize)
                as usize;
            if let Some(playable_pos) = slots
                .get(source[idx].row_uri())
                .and_then(|slot| slot.playable_pos)
            {
                let item = &self.items()[self.cache.playable_indices[playable_pos]];
                return Some(StepAction::OpenCatalogItem(item.clone()));
            }
        }
        Some(StepAction::EndOfList)
    }

    /// Unified `Prev` / `Next` navigation: steps `PlayQueue` first when active,
    /// then active plugin playlist, and finally playable `CatalogItem`s in the active view.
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
        if let Some(action) = self.step_queue_cut_in(plugins, player, settings, current, opts, now)
        {
            return action;
        }
        if self.is_queue_active(current) {
            let next_q = if let Some(u) = current {
                self.queue.advance_with_order(u, delta, wrap).cloned()
            } else {
                self.queue.first_for_step(delta).cloned()
            };
            return match next_q {
                Some(q)
                    if current == Some(&q.uri) && self.queue.current_position(&q.uri).is_some() =>
                {
                    StepAction::ReplayCurrent
                }
                Some(q) => StepAction::OpenMediaUri {
                    replay: None,
                    uri: q.uri,
                    title: Some(q.title),
                },
                None => StepAction::EndOfQueue,
            };
        }

        self.step_source(plugins, player, settings, current, opts, now)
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
        let cur_ix =
            current.and_then(|u| self.uri_slots().get(self.catalog_row_uri(u))?.playable_pos);
        // The playback list owns its round even if the browser still shows this URI.
        let source_ix = current.and_then(|u| {
            self.play_source
                .as_ref()?
                .positions
                .get(self.catalog_row_uri(u))
                .copied()
        });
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
            let len = src.slice().len();
            return match src.shuffle.step(len, Some(ix), delta, wrap, shuffle) {
                IndexedStep::Replay => StepAction::ReplayCurrent,
                IndexedStep::Open(next) => StepAction::OpenCatalogItem(src.slice()[next].clone()),
                IndexedStep::End => StepAction::EndOfList,
            };
        }

        let len = self.cache.playable_indices.len();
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
                StepAction::OpenCatalogItem(self.items()[self.cache.playable_indices[ix]].clone())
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
        } else if self
            .play_source
            .as_ref()
            .is_some_and(|src| src.positions.contains_key(self.catalog_row_uri(anchor)))
        {
            ReturnSource::Catalog {
                revision: self.play_source_revision,
            }
        } else {
            ReturnSource::Standalone
        };
        let anchor_title = self.store.recent_title(anchor).map(str::to_owned);
        Some(super::QueueReturn {
            removed: None,
            awaiting_load: true,
            anchor: anchor.clone(),
            anchor_title,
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
                    && self.play_source.as_ref().is_some_and(|src| {
                        src.positions
                            .contains_key(self.catalog_row_uri(&back.anchor))
                    })
            }
            ReturnSource::Standalone => true,
        }
    }

    fn resume_source<P: SessionPort>(
        &mut self,
        plugins: &mut PluginController,
        player: &mut P,
        settings: &Settings,
        back: super::QueueReturn,
        opts: StepOptions,
        now: Instant,
    ) -> StepAction {
        self.queue.select(None);
        if !self.can_return(plugins, &back) {
            return StepAction::EndOfList;
        }
        if opts.delta > 0 {
            if matches!(back.source, ReturnSource::Standalone) {
                return StepAction::EndOfList;
            }
            let action = self.step_source(plugins, player, settings, Some(&back.anchor), opts, now);
            // A one-item source wraps to its anchor, never to the last cut-in item.
            if !matches!(action, StepAction::ReplayCurrent) {
                return action;
            }
        }
        if self
            .selected_source
            .as_ref()
            .is_none_or(|s| s.uri != back.anchor)
        {
            self.select_playlist_source(back.anchor.clone());
        }
        match back.source {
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
                .play_source
                .as_ref()
                .and_then(|src| {
                    src.slice()
                        .get(*src.positions.get(self.catalog_row_uri(&back.anchor))?)
                })
                .cloned()
                .map_or(StepAction::EndOfList, StepAction::OpenCatalogItem),
            ReturnSource::Standalone => StepAction::OpenMediaUri {
                replay: None,
                uri: back.anchor,
                title: back.anchor_title,
            },
        }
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
                replay: Some(replay),
            });
        };
        let (intent, folder) = self.queue_intent(plugins, &uri, Some(replay));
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
        if let Some(ret) = self.queue_return.as_mut() {
            ret.awaiting_load = true;
            ret.removed = None;
            self.queue.select(Some(item.uri.clone()));
        }
        StepAction::OpenMediaUri {
            replay: None,
            uri: item.uri,
            title: Some(item.title),
        }
    }

    fn next_cut_in_item(&self, ret: &super::QueueReturn) -> Option<&QueueItem> {
        let uri = self.queue.cursor()?;
        let removed = ret.removed.is_some();
        // A second Next before admission, or after failure, can retry this
        // row. If it was removed, continue at its gap without consuming it.
        if ret.awaiting_load && !removed {
            return self.queue.get(self.queue.position_of(uri)?);
        }
        self.queue
            .step_with_order(uri, 1, true)
            .filter(|next| removed || &next.uri != uri)
    }

    /// Previous at the start of a cut-in goes back to its source even in repeat-all.
    fn previous_queued_item(&self) -> Option<&QueueItem> {
        // A removed cut-in with no played predecessor returns to its source.
        // In particular a fresh shuffle has no slot for a deleted row.
        if self.queue_return.as_ref()?.removed.is_some() {
            return None;
        }
        let current = self.queue.cursor()?;
        match self.queue.order() {
            QueueOrder::Shuffle => self.queue.step_with_order(current, -1, false),
            _ => self.queue.step(current, -1, false),
        }
    }

    /// 插队: `Next` on a source item plays the queue first, consuming each queued item it
    /// leaves, then hands back to the source item after the one the queue cut in on.
    /// `Prev` while playing a cut-in queue item walks back through played cut-in queue items
    /// (re-queuing them in order) and finally returns cleanly to the play-source anchor.
    /// Returns `None` when the legacy queue / source stepping applies.
    fn step_queue_cut_in<P: SessionPort>(
        &mut self,
        plugins: &mut PluginController,
        player: &mut P,
        settings: &Settings,
        current: Option<&MediaUri>,
        opts: StepOptions,
        now: Instant,
    ) -> Option<StepAction> {
        let delta = opts.delta;
        let cur = current?;
        if self.queue_return.is_some() && !self.is_queue_interruption(cur) {
            // The user opened something else since: the hand-back point is stale.
            self.queue_return = None;
        }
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
            let back = self.queue_return.take()?;
            return Some(self.resume_source(plugins, player, settings, back, opts, now));
        }
        if self.queue_return.is_none() {
            if self.queue.is_empty() || self.is_queue_active(current) {
                return None;
            }
            self.begin_queue_cut_in(plugins, cur);
            let head = self.queue.first_for_step(1)?.clone();
            return Some(StepAction::OpenMediaUri {
                replay: None,
                uri: head.uri,
                title: Some(head.title),
            });
        }
        // Use the cut-in cursor for both preview and consumption. The player
        // may already be loading a different occurrence of a queued URI.
        let ret = self.queue_return.as_ref()?;
        let next = self.next_cut_in_item(ret).cloned();
        let done = if ret.awaiting_load {
            None
        } else if let Some(row) = &ret.removed {
            // The history changes even when the playing row is already gone.
            self.queue.invalidate_rows();
            Some(row.clone())
        } else {
            self.queue
                .cursor()
                .and_then(|uri| self.queue.current_position(uri))
                .and_then(|ix| self.queue.remove_at(ix))
                .map(|item| super::PlayedQueueItem {
                    metadata: self.queue_metadata.remove(&item.uri),
                    item,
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
        let back = self.queue_return.take()?;
        Some(self.resume_source(plugins, player, settings, back, opts, now))
    }

    /// Source item playback returns to after the queue that cut in runs out.
    pub fn queue_return_anchor(&self) -> Option<&MediaUri> {
        self.queue_return.as_ref().map(|r| &r.anchor)
    }

    /// Only stepping forward from a source consumes temporary queue items.
    pub(crate) fn begin_queue_cut_in(&mut self, plugins: &PluginController, anchor: &MediaUri) {
        let first = self.queue.first_for_step(1).map(|row| row.uri.clone());
        self.queue_return = first
            .as_ref()
            .and_then(|_| self.build_queue_return(plugins, anchor));
        self.queue.select(first);
        if self.queue_return.is_none() {
            self.selected_source = None;
        }
    }

    pub fn select_manual_queue(&mut self) {
        if self
            .queue_return
            .take()
            .is_some_and(|ret| ret.awaiting_load)
        {
            self.queue.select(None);
        }
        self.selected_source = None;
    }

    /// Title and playable items of the list `Next` follows, plus `uri`'s index in it.
    pub fn play_source_view(
        &self,
        uri: Option<&MediaUri>,
    ) -> Option<(&str, &[CatalogItem], Option<usize>)> {
        let src = self.play_source.as_ref()?;
        let pos = uri.and_then(|u| src.positions.get(self.catalog_row_uri(u)).copied());
        Some((src.title.as_str(), src.slice(), pos))
    }

    /// Queue items already played this session after cutting in (oldest first).
    pub(crate) fn queue_played(&self) -> &[super::PlayedQueueItem] {
        &self.queue_played
    }
}
