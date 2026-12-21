//! Source switching, plugin browse coordination, pinned bookmark actions,
//! cross-source [`PlayQueue`] stepping, direct stream validation, and external
//! path batch planning (including single-instance IPC deliveries).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use iris_base::net::http_client::validate_stream_url;
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::{CatalogItem, QueueItem, QueueOrder, SidebarMode};
use iris_core::library::{self, Entry, Kind};
use iris_core::media_uri::MediaUri;
use iris_core::player::RemoteMediaRequest;
use iris_core::settings::Settings;

use super::CatalogController;
use crate::plugins::{
    ActiveSource, PluginBatchOutcome, PluginContext, PluginController, PluginPlaylistStep,
    ResolveEntryParams, SessionPort, SourceBrowseParams, remote_search_query,
};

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
    SinglePath(PathBuf),
    MultiQueue(Vec<PathBuf>),
}

/// Deterministic partition of dropped, CLI, Finder `on_open_urls`, or Windows single-instance IPC paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenBatchPlan {
    pub package_to_review: Option<PathBuf>,
    pub media_action: OpenMediaBatchAction,
    pub subtitles: Vec<PathBuf>,
}

/// Outcome of unified `Prev` / `Next` navigation across `PlayQueue`, plugin playlists, and active catalog.
#[derive(Debug)]
pub enum StepAction {
    OpenMediaUri {
        uri: MediaUri,
        title: Option<String>,
    },
    OpenCatalogItem(CatalogItem),
    PluginPlaylist(PluginBatchOutcome),
    /// Single-item wrapping loop: replay the active track from `0` without reopening the stream.
    ReplayCurrent,
    EndOfQueue,
    EndOfList,
    Noop,
}

/// Partitions an external path batch into at most one `.irisplugin` package, media paths, and subtitles.
pub fn plan_open_paths(paths: Vec<PathBuf>) -> OpenBatchPlan {
    let (packages, mut media_paths): (Vec<_>, Vec<_>) = paths.into_iter().partition(|p| {
        p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("irisplugin"))
    });
    let package_to_review = packages.into_iter().next();
    media_paths.retain(|path| !path.as_os_str().is_empty());
    let subtitles: Vec<PathBuf> = media_paths
        .extract_if(.., |path| library::is_subtitle(path))
        .collect();
    let media_action = match media_paths.as_slice() {
        [] => OpenMediaBatchAction::None,
        [single] => OpenMediaBatchAction::SinglePath(single.clone()),
        _ => OpenMediaBatchAction::MultiQueue(media_paths),
    };
    OpenBatchPlan {
        package_to_review,
        media_action,
        subtitles,
    }
}

/// Resolves local filesystem paths into playable [`QueueItem`]s (safe symlink/verbatim resolution).
pub fn resolve_queue_paths(paths: Vec<PathBuf>) -> Vec<QueueItem> {
    paths
        .into_iter()
        .map(|p| library::safe_resolve_path(&p))
        .filter_map(library::entry_from_path)
        .map(|e| QueueItem::from_local_entry(&e))
        .collect()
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
            .is_some_and(|next| &next.uri != current),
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
        self.built_rows_key = None;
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
            self.built_rows_key = None;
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
            self.plugin_sort_override = None;
            self.built_rows_key = None;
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

    /// Returns the bookmark `id` if the currently browsed local folder or plugin folder is pinned.
    pub fn current_location_bookmark_id(&self) -> Option<&str> {
        match &self.active_source {
            ActiveSource::Local => {
                let folder = self.local_dir.folder()?;
                self.locations
                    .bookmarks
                    .iter()
                    .find(|b| {
                        b.folder_id.is_none()
                            && matches!(&b.uri, MediaUri::Local(p) if p.as_path() == folder)
                    })
                    .map(|b| b.id.as_str())
            }
            ActiveSource::Plugin(ps) => self
                .locations
                .bookmarks
                .iter()
                .find(|b| match &b.uri {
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
                })
                .map(|b| b.id.as_str()),
        }
    }

    /// Pins the currently browsed local folder or plugin source folder to `locations.json`.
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
        let id = (1..)
            .map(|n| format!("bm-{n}"))
            .find(|id| !self.locations.bookmarks.iter().any(|bm| &bm.id == id))
            .expect("finite bookmark list");
        let bookmark = PinnedBookmark {
            id,
            name,
            uri,
            folder_id,
        };
        self.locations
            .add_bookmark(bookmark.clone())
            .map_err(|_| self.bookmark_save_error())?;
        Ok(bookmark)
    }

    pub fn remove_bookmark(&mut self, id: &str) -> Result<bool, &'static str> {
        self.locations
            .remove_bookmark(id)
            .map_err(|_| self.bookmark_save_error())
    }

    fn bookmark_save_error(&self) -> &'static str {
        self.locale.pick(
            "书签未保存，请检查 locations.json 后重试",
            "Bookmarks were not saved. Check locations.json and retry.",
        )
    }

    pub fn reload_locations(&mut self) {
        self.locations.reload();
    }

    /// Updates `active_source` / `sidebar_mode` for opening `bm` and returns the concrete action to execute.
    pub fn prepare_open_bookmark(&mut self, bm: &PinnedBookmark) -> BookmarkAction {
        match &bm.uri {
            MediaUri::Local(path) => {
                self.bump_dir_generation();
                self.plugin_sort_override = None;
                self.active_source = ActiveSource::Local;
                self.built_rows_key = None;
                self.sidebar_mode = SidebarMode::Browse;
                BookmarkAction::OpenLocal(path.clone())
            }
            MediaUri::Plugin {
                plugin_id,
                source_id,
                ..
            } => {
                self.sidebar_mode = SidebarMode::Browse;
                BookmarkAction::BrowsePlugin {
                    plugin_id: plugin_id.clone(),
                    source_id: source_id.clone(),
                    folder_id: bm.folder_id.clone(),
                }
            }
            MediaUri::HttpUrl(url) => BookmarkAction::OpenDirectStream {
                url: url.clone(),
                title: Some(bm.name.clone()),
            },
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
        let first = items.first().cloned();
        let added = self.queue.extend(items);
        let auto_open = if player_idle { first } else { None };
        (added, auto_open)
    }

    pub fn extend_queue_from_catalog(&mut self) -> usize {
        self.queue.extend_catalog(if self.items_use_source {
            self.sorted_source_items.as_slice()
        } else {
            &self.items
        })
    }

    pub fn replace_queue_from_entries(&mut self, entries: &[Entry]) {
        self.queue.replace_from_entries(entries);
        self.queue_return = None;
        self.queue_played.clear();
    }

    pub fn remove_queue_uri(&mut self, uri: &MediaUri) -> bool {
        self.queue.remove(uri)
    }

    pub fn remove_queue_at(&mut self, index: usize) -> Option<QueueItem> {
        self.queue.remove_at(index)
    }

    pub fn clear_queue(&mut self) {
        self.queue.clear();
        self.queue_return = None;
        self.queue_played.clear();
    }

    pub fn move_queue_item(&mut self, from: usize, to: usize) -> bool {
        self.queue.move_item(from, to)
    }

    pub fn insert_queue_next(&mut self, current: Option<&MediaUri>, item: QueueItem) -> usize {
        self.queue.insert_next(current, item)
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
        !self.queue.is_empty() && current.is_none_or(|u| self.queue.owns_or_anchored(u))
    }

    pub fn can_step_media(
        &self,
        plugins: &PluginController,
        current: Option<&MediaUri>,
        delta: isize,
    ) -> bool {
        if delta > 0
            && (self.queue_return.is_some()
                || current
                    .is_some_and(|u| !self.queue.is_empty() && !self.queue.owns_or_anchored(u)))
        {
            return true;
        }
        if delta < 0
            && self.queue_return.is_some()
            && current.is_some_and(|u| self.queue.contains(u))
        {
            return true;
        }
        if self.is_queue_active(current) {
            return can_step_queue(&self.queue, current, delta);
        }
        let in_source = current.is_some_and(|u| {
            self.play_source
                .as_ref()
                .is_some_and(|src| src.slice().len() > 1 && src.positions.contains_key(u))
        });
        self.playable_count > 1 || in_source || plugins.can_step_playlist(current, delta)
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
        let StepOptions {
            delta,
            wrap,
            shuffle,
        } = opts;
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
                Some(q) if current == Some(&q.uri) => StepAction::ReplayCurrent,
                Some(q) => StepAction::OpenMediaUri {
                    uri: q.uri,
                    title: Some(q.title),
                },
                None => StepAction::EndOfQueue,
            };
        }

        let cur_ix = current.and_then(|u| self.uri_slots().get(u)?.playable_pos);
        // The view no longer holds the current item (the user browsed elsewhere): keep
        // following the list playback was started from.
        let source_ix = match (cur_ix, current, &self.play_source) {
            (None, Some(u), Some(src)) if src.slice().len() > 1 => src.positions.get(u).copied(),
            _ => None,
        };
        let catalog_has_siblings =
            (self.playable_indices.len() > 1 && cur_ix.is_some()) || source_ix.is_some();
        let playlist_step = (!catalog_has_siblings || plugins.playlist().len() > 1)
            .then(|| {
                self.with_plugin_parts(|store, active_source| {
                    let ctx = PluginContext {
                        player,
                        store,
                        settings,
                        active_source,
                        ownership: None,
                    };
                    plugins.step_playlist(ctx, current, delta, wrap, shuffle, now)
                })
            })
            .flatten();
        if let Some(step) = playlist_step {
            return match step {
                PluginPlaylistStep::Outcome(out) => StepAction::PluginPlaylist(out),
                PluginPlaylistStep::ReplayCurrent => StepAction::ReplayCurrent,
            };
        }

        if let (Some(ix), Some(src)) = (source_ix, self.play_source.as_mut()) {
            let len = src.slice().len();
            return match step_playable(
                len,
                Some(ix),
                delta,
                wrap,
                shuffle,
                &mut src.shuffle_plan,
                &mut src.shuffle_seed,
            ) {
                PlayableStep::Replay => StepAction::ReplayCurrent,
                PlayableStep::Open(next) => StepAction::OpenCatalogItem(src.slice()[next].clone()),
                PlayableStep::End => StepAction::EndOfList,
            };
        }

        let len = self.playable_indices.len();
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
        match step_playable(
            len,
            cur_ix,
            delta,
            wrap,
            shuffle,
            &mut self.catalog_shuffle_plan,
            &mut self.catalog_shuffle_seed,
        ) {
            PlayableStep::Replay => StepAction::ReplayCurrent,
            PlayableStep::Open(ix) => {
                StepAction::OpenCatalogItem(self.items()[self.playable_indices[ix]].clone())
            }
            PlayableStep::End => StepAction::EndOfList,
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
        let (plugin_anchor, plugin_next) = match plugins.playlist_position(Some(anchor)) {
            Some((pid, ix)) => {
                let cur_entry = plugins
                    .playlist()
                    .get(ix)
                    .cloned()
                    .map(|e| (pid.to_owned(), e));
                let next_entry = plugins
                    .playlist()
                    .get(ix + 1)
                    .cloned()
                    .map(|e| (pid.to_owned(), e));
                (cur_entry, next_entry)
            }
            None => (None, None),
        };
        let anchor_title = plugin_anchor
            .as_ref()
            .map(|(_, e)| e.title.clone())
            .or_else(|| {
                self.play_source.as_ref().and_then(|src| {
                    src.positions
                        .get(anchor)
                        .and_then(|&ix| src.slice().get(ix))
                        .map(|it| it.name.clone())
                })
            })
            .or_else(|| self.store.recent_title(anchor).map(str::to_owned));
        Some(super::QueueReturn {
            anchor: anchor.clone(),
            anchor_title,
            plugin_anchor,
            plugin_next,
            played_base: self.queue_played.len(),
        })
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
        let in_queue = self.queue.contains(cur);
        if self.queue_return.is_some() && !in_queue {
            // The user opened something else since: the hand-back point is stale.
            self.queue_return = None;
        }
        if delta == 0 {
            return None;
        }
        if delta < 0 {
            let ret = self.queue_return.as_ref()?;
            let ix = self.queue.position_of(cur)?;
            let played_base = ret.played_base.min(self.queue_played.len());
            if self.queue_played.len() > played_base
                && let Some(prev) = self.queue_played.pop()
            {
                self.queue.insert_at(ix, prev.clone());
                return Some(StepAction::OpenMediaUri {
                    uri: prev.uri,
                    title: Some(prev.title),
                });
            }
            if ix > 0
                && let Some(prev) = self.queue.get(ix - 1).cloned()
            {
                return Some(StepAction::OpenMediaUri {
                    uri: prev.uri,
                    title: Some(prev.title),
                });
            }
            // At the start of the cut-in queue: return to the source anchor while leaving
            // `self.queue` intact so a subsequent `Next` re-enters the queue cleanly.
            let back = self.queue_return.take()?;
            if let Some((pid, entry)) = back.plugin_anchor {
                let out = self.with_plugin_parts(|store, active_source| {
                    let ctx = PluginContext {
                        player: &mut *player,
                        store,
                        settings,
                        active_source,
                        ownership: None,
                    };
                    plugins.resolve_entry(
                        ctx,
                        ResolveEntryParams {
                            plugin_id: &pid,
                            source_id: &entry.source_id,
                            entry_id: &entry.entry_id,
                            title: Some(entry.title.clone()),
                            variant: None,
                        },
                        now,
                    )
                });
                return Some(StepAction::PluginPlaylist(out));
            }
            if let Some(src) = &self.play_source
                && let Some(&pos) = src.positions.get(&back.anchor)
                && let Some(item) = src.slice().get(pos).cloned()
            {
                return Some(StepAction::OpenCatalogItem(item));
            }
            return Some(StepAction::OpenMediaUri {
                uri: back.anchor,
                title: back.anchor_title,
            });
        }
        if self.queue_return.is_none() {
            if self.queue.is_empty() || self.queue.owns_or_anchored(cur) {
                return None;
            }
            self.queue_return = self.build_queue_return(plugins, cur);
            let head = self.queue.items().first()?.clone();
            return Some(StepAction::OpenMediaUri {
                uri: head.uri,
                title: Some(head.title),
            });
        }
        // Playing a queued item that cut in: consume it, then the next queued one.
        let ix = self.queue.position_of(cur)?;
        if let Some(done) = self.queue.remove_at(ix) {
            if let Some(pos) = self.queue_played.iter().position(|q| q.uri == done.uri) {
                self.queue_played.remove(pos);
                if let Some(ret) = self.queue_return.as_mut()
                    && pos < ret.played_base
                {
                    ret.played_base = ret.played_base.saturating_sub(1);
                }
            }
            self.queue_played.push(done);
            if self.queue_played.len() > super::QUEUE_PLAYED_CAP {
                self.queue_played.remove(0);
                if let Some(ret) = self.queue_return.as_mut() {
                    ret.played_base = ret.played_base.saturating_sub(1);
                }
            }
        }
        if let Some(next) = self
            .queue
            .items()
            .get(ix)
            .or_else(|| self.queue.items().first())
            .cloned()
        {
            return Some(StepAction::OpenMediaUri {
                uri: next.uri,
                title: Some(next.title),
            });
        }
        let back = self.queue_return.take()?;
        if let Some((pid, entry)) = back.plugin_next {
            let out = self.with_plugin_parts(|store, active_source| {
                let ctx = PluginContext {
                    player: &mut *player,
                    store,
                    settings,
                    active_source,
                    ownership: None,
                };
                plugins.resolve_entry(
                    ctx,
                    ResolveEntryParams {
                        plugin_id: &pid,
                        source_id: &entry.source_id,
                        entry_id: &entry.entry_id,
                        title: Some(entry.title.clone()),
                        variant: None,
                    },
                    now,
                )
            });
            return Some(StepAction::PluginPlaylist(out));
        }
        Some(self.step(plugins, player, settings, Some(&back.anchor), opts, now))
    }

    /// Source item playback returns to after the queue that cut in runs out.
    pub fn queue_return_anchor(&self) -> Option<&MediaUri> {
        self.queue_return.as_ref().map(|r| &r.anchor)
    }

    /// Marks the queue as cutting in on `anchor` (a source item), so playing a queued
    /// row from the playlist page hands back to the source afterwards.
    pub fn begin_queue_cut_in(&mut self, plugins: &PluginController, anchor: Option<&MediaUri>) {
        match anchor {
            Some(a) if !self.queue.contains(a) => {
                self.queue_return = self.build_queue_return(plugins, a);
            }
            Some(_) => {}
            None => self.queue_return = None,
        }
    }

    /// Title and playable items of the list `Next` follows, plus `uri`'s index in it.
    pub fn play_source_view(
        &self,
        uri: Option<&MediaUri>,
    ) -> Option<(&str, &[CatalogItem], Option<usize>)> {
        let src = self.play_source.as_ref()?;
        let pos = uri.and_then(|u| src.positions.get(u).copied());
        Some((src.title.as_str(), src.slice(), pos))
    }

    /// Queue items already played this session after cutting in (oldest first).
    pub fn queue_played(&self) -> &[QueueItem] {
        &self.queue_played
    }
}

enum PlayableStep {
    Replay,
    Open(usize),
    End,
}

/// Steps through `len >= 1` playable slots, honoring wrap and the lazily built shuffle plan.
fn step_playable(
    len: usize,
    cur_ix: Option<usize>,
    delta: isize,
    wrap: bool,
    shuffle: bool,
    plan: &mut Vec<usize>,
    seed: &mut u64,
) -> PlayableStep {
    if len == 1 {
        return if wrap {
            if cur_ix == Some(0) {
                PlayableStep::Replay
            } else {
                PlayableStep::Open(0)
            }
        } else if cur_ix.is_some() {
            PlayableStep::End
        } else {
            PlayableStep::Open(0)
        };
    }
    let next_ix = if shuffle {
        if plan.len() != len {
            *plan = iris_core::catalog::build_shuffle_plan(len, *seed);
        }
        let cur_slot = cur_ix.and_then(|ix| plan.iter().position(|&p| p == ix));
        match cur_slot {
            Some(slot) => {
                let raw = slot as isize + delta;
                if raw >= 0 && (raw as usize) < len {
                    Some(plan[raw as usize])
                } else if wrap {
                    *seed = seed.wrapping_add(1);
                    *plan = if delta < 0 {
                        iris_core::catalog::build_shuffle_plan_avoiding_last(len, *seed, cur_ix)
                    } else {
                        iris_core::catalog::build_shuffle_plan_avoiding_first(len, *seed, cur_ix)
                    };
                    if delta < 0 {
                        plan.last().copied()
                    } else {
                        plan.first().copied()
                    }
                } else {
                    None
                }
            }
            None => {
                if delta < 0 {
                    plan.last().copied()
                } else {
                    plan.first().copied()
                }
            }
        }
    } else {
        match cur_ix {
            Some(i) => {
                let raw = i as isize + delta;
                if wrap {
                    Some(raw.rem_euclid(len as isize) as usize)
                } else if raw >= 0 && (raw as usize) < len {
                    Some(raw as usize)
                } else {
                    None
                }
            }
            None => Some(if delta < 0 { len - 1 } else { 0 }),
        }
    };
    match next_ix {
        Some(ix) => PlayableStep::Open(ix),
        None => PlayableStep::End,
    }
}
