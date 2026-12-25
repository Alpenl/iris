//! Directory catalog, cross-source queue, bookmarks, local/remote media open commits,
//! and `Store` progress persistence commands on [`super::AppModel`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use iris_base::net::http_client::HttpCancel;
use iris_core::archive::ArchiveError;
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::{MediaFilter, QueueItem, QueueOrder};
use iris_core::library::{Kind, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_core::player::{Prepared, RemoteMediaRequest, Session, UnreadablePhoto};

use super::AppModel;
use crate::catalog::{
    BookmarkAction, CaptureSortJob, CatalogController, CompletedCaptureSort, CompletedFavoriteScan,
    FavoriteScanJob, LocalRefreshOutcome, LocalRefreshTicket, PlaylistImportOutcome, StepAction,
    StoreFlushIntent, StoreFlushReceipt, TrashedPhotoOutcome, default_playlist_export_dir,
};
use crate::playback::{NowPlayingSnapshot, PlayerProgress, SessionPort, SlideshowState};
use crate::plugins::{DialCancelReason, PluginBatchOutcome};
use crate::workbench::WorkbenchDomainChanges;

/// A surface rejection changes the renderer of an existing photograph.
/// Only a user selection can change history, stream ownership or the album.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalOpenIntent {
    Select,
    Replay(crate::QueueReplay),
    PhotoFallback,
}

/// Outcome of committing an asynchronous local, multi-queue, or direct remote media open.
#[derive(Debug)]
pub enum MediaOpenCommit {
    /// Stale `generation` fenced out by a newer load or cancellation; ignore silently.
    StaleGeneration,
    /// The current native photo now uses mpv with the same identity and view.
    PhotoRecovered,
    /// Media opened and catalog/plugin state synchronized (`queued_count` set for multi-queue opens).
    Opened {
        queued_count: Option<usize>,
        flush_idle_subtitles: bool,
    },
    /// Media open failed or multi-queue contained zero playable files.
    Failed {
        message: String,
        is_error_toast: bool,
        now_playing: Option<Option<NowPlayingSnapshot>>,
    },
}

impl<S: SessionPort> AppModel<S> {
    pub fn has_media_load_pending(&self) -> bool {
        self.playback.pending_uri().is_some()
            || self.catalog.has_remote_load()
            || self.plugins.has_pending_media_load()
    }

    /// Cancels any in-flight plugin `resolve` request, remote probe, or local prepare generation.
    pub fn cancel_in_flight_media_loads(&mut self) -> bool {
        self.catalog.prepare_native_queue_item(None);
        let was_resolving = self.plugins.cancel_resolve_load();
        let was_remote = self.catalog.cancel_remote_load();
        self.playback
            .cancel_in_flight_load(was_resolving || was_remote)
    }

    /// Clearing local previews invalidates their decode without cancelling an
    /// unrelated HTTP probe or plugin resolve.
    pub fn clear_local_preview_load(&mut self) {
        if self.playback.cancel_in_flight_load(false) {
            self.catalog.prepare_native_queue_item(None);
        }
        self.playback.dismiss_failed_photo();
    }

    pub fn save_current_progress_sync(&mut self) {
        self.playback.clear_ready_seek_progress_flush();
        self.with_progress_sync(|app, progress| {
            app.catalog.save_progress_sync(
                progress,
                app.workbench.settings.resume_playback,
                app.plugins.scoped_released(),
                app.workbench.settings.privacy_mode,
            );
        });
    }

    pub fn flush_current_progress(&mut self) -> Option<StoreFlushIntent> {
        self.playback.clear_ready_seek_progress_flush();
        self.with_progress_sync(|app, progress| {
            app.catalog.flush_progress(
                progress,
                app.workbench.settings.resume_playback,
                app.plugins.scoped_released(),
                app.workbench.settings.privacy_mode,
            )
        })
    }

    pub fn complete_store_flush(&mut self, receipt: StoreFlushReceipt) -> Option<StoreFlushIntent> {
        self.with_progress_sync(|app, _| app.catalog.complete_store_flush(receipt))
    }

    /// When a sibling refresh cannot lock the store, any later synchronous
    /// save can finish that refresh. Retire the cached sample only when its
    /// watch record disappears, never for a first play or a favorite-only edit.
    pub(super) fn with_progress_sync<T>(
        &mut self,
        sync: impl FnOnce(&mut Self, Option<PlayerProgress>) -> T,
    ) -> T {
        let Some(progress) = self.plugins.player_progress(self.playback.session()) else {
            return sync(self, None);
        };
        let key = match &progress {
            PlayerProgress::Local { path, .. } => MediaUri::from(path.as_path()).to_uri_string(),
            PlayerProgress::Uri { uri, .. } => uri.to_uri_string(),
        };
        let has_progress = |catalog: &CatalogController| {
            catalog
                .store()
                .records()
                .get(&key)
                .is_some_and(|r| r.position > 0. || r.duration > 0.)
        };
        let recorded = has_progress(&self.catalog);
        let result = sync(self, Some(progress));
        if recorded
            && !self.catalog.store().is_records_write_blocked()
            && !has_progress(&self.catalog)
        {
            self.plugins.set_player_progress_cleared(true);
        }
        result
    }

    pub fn finish_media_open(&mut self) {
        self.finish_native_open(None);
    }

    pub(crate) fn finish_native_open(&mut self, replay: Option<crate::QueueReplay>) {
        let queued = self
            .playback
            .session()
            .current_media_uri()
            .filter(|uri| replay.is_some() || self.catalog.reserve_native_queue_item(uri));
        self.prepare_opened_media();
        if let Some(uri) = queued {
            if !self.playback.session().is_loaded() {
                self.opening_native_queue =
                    Some((self.playback.committed_generation(), uri, replay));
                return;
            }
            self.confirm_opened_item(crate::plugins::ConfirmedStreamItem::Queue {
                uri,
                replay,
                entry: None,
            });
        } else {
            self.record_opened_item();
        }
    }

    pub(super) fn confirm_opened_item(&mut self, item: crate::plugins::ConfirmedStreamItem) {
        let revision = self.catalog.queue().revision();
        self.catalog.confirm_stream_item(&self.plugins, item);
        if self.catalog.queue().revision() != revision {
            self.save_queue_if_allowed();
        }
        self.record_opened_item();
    }

    /// Stream admission starts a load. Keep the current history and stop-after-item policy
    /// intact until the backend confirms the target, including across failed variant changes.
    pub(super) fn prepare_opened_media(&mut self) {
        self.opening_native_queue = None;
        self.catalog.prepare_native_queue_item(None);
        let session = self.playback.session();
        let preserve_source = session
            .current_media_uri()
            .as_ref()
            .is_some_and(|uri| self.catalog.is_queue_interruption(uri));
        self.plugins.sync_media_open_state(session, preserve_source);
        if !self.plugins.opening_variant() {
            self.plugins.set_player_progress_cleared(false);
            self.catalog
                .bind_media_privacy(self.workbench.settings.privacy_mode);
        }
        self.playback
            .on_media_open_succeeded(self.workbench.settings.photo_default);
        self.sync_subtitle_track_revisions_to_plugins();
        if let Some(wb) = self.custom_workbench.as_mut() {
            wb.cancel_interactions(DialCancelReason::MediaChanged);
        }
    }

    pub(super) fn record_opened_item(&mut self) {
        let (cur_uri, share_identity, title) = {
            let session = self.playback.session();
            (
                session.current_media_uri(),
                session.may_share_current_identity(),
                session.current_title().map(str::to_owned),
            )
        };
        self.catalog
            .record_media_opened(cur_uri, share_identity, title.as_deref());
        self.catalog
            .rebuild_rows_for_player(&self.plugins, self.playback.session());
    }

    pub(super) fn finish_local_media_open(
        &mut self,
        resume: f64,
        replay: Option<crate::QueueReplay>,
    ) {
        self.finish_native_open(replay);
        if !self.settings().privacy_mode {
            self.playback.bind_folder_skip(resume, |folder| {
                self.catalog.store().folder_skip(folder).ok()
            });
        }
    }

    /// Stops active media and transitions playback cleanly back to idle/welcome state.
    pub fn stop_to_idle(&mut self) -> Result<()> {
        self.photo_edits.cancel_advance();
        self.opening_native_queue = None;
        self.catalog.prepare_native_queue_item(None);
        self.plugins.clear_active_stream_meta();
        let result = self.playback.stop_to_idle();
        self.rebuild_directory_rows();
        result
    }

    /// Releases the backend session handle (e.g. mpv holding an open photo file on Windows)
    /// without clearing active catalog/photo filters so a retry can still resolve the next
    /// filtered photo on success or reopen the same photo on failure.
    pub fn release_playback_for_trash(&mut self) -> Result<()> {
        self.photo_edits.cancel_advance();
        self.opening_native_queue = None;
        self.catalog.prepare_native_queue_item(None);
        self.plugins.clear_active_stream_meta();
        self.playback.stop_to_idle()
    }

    /// Removes a local photo already moved to the OS Recycle Bin / Trash from active catalog,
    /// queue, and play source state, persisting queue edits and transitioning to idle when the
    /// last remaining photo was removed while still viewed.
    pub fn remove_trashed_local_photo(
        &mut self,
        path: &Path,
        still_viewing: bool,
    ) -> TrashedPhotoOutcome {
        self.photo_edits.cancel_advance();
        let cur_uri = self.playback.session().current_media_uri();
        let cur_local = self.playback.session().current();
        let outcome = self.catalog.remove_trashed_local_photo(
            path,
            &self.plugins,
            cur_uri.as_ref(),
            cur_local,
            still_viewing,
        );
        if outcome.queue_changed {
            if self.catalog.queue().is_empty() {
                self.queue_pause_after_each = false;
            }
            self.save_queue_if_allowed();
        }
        if still_viewing && outcome.next_photo.is_none() {
            let _ = self.stop_to_idle();
        }
        outcome
    }

    pub fn begin_local_open(&mut self, first: Option<PathBuf>) -> u64 {
        self.plugins.clear_active_stream_meta();
        self.catalog
            .prepare_native_queue_item(first.as_deref().map(MediaUri::from).as_ref());
        self.playback.begin_local_load(first)
    }

    pub fn begin_archive_open(&mut self, uri: MediaUri) -> u64 {
        self.plugins.clear_active_stream_meta();
        self.catalog.prepare_native_queue_item(Some(&uri));
        self.playback.begin_uri_load(Some(uri))
    }

    pub fn begin_remote_stream_open(
        &mut self,
        uri: &MediaUri,
    ) -> (u64, HttpCancel, Arc<futures::lock::Mutex<()>>) {
        self.catalog.prepare_native_queue_item(Some(uri));
        let generation = self.playback.begin_remote_load();
        let (cancel, slot) = self.catalog.begin_remote_load();
        (generation, cancel, slot)
    }

    pub fn prepare_direct_remote_entry(&mut self) -> PluginBatchOutcome {
        // Keep the playing child's identity until the caller saves progress.
        // Advancing the media epoch then releases the stream metadata.
        let mut out = self.catalog.close_plugin_browse(&mut self.plugins);
        self.reconcile_plugin_outcome(&mut out);
        if !out.domain.catalog_changed && !out.domain.favorites_changed {
            self.rebuild_directory_rows();
        }
        out
    }

    pub fn step_media(&mut self, delta: isize, wrap: bool, now: Instant) -> StepAction {
        let shuffle = self.effective_playback_mode() == iris_core::settings::OnEof::Shuffle;
        self.step_media_with_mode(delta, wrap, shuffle, now)
    }

    fn source_step_mode(&self, wrap: bool, shuffle: bool) -> (bool, bool) {
        // An interrupted source has its own mode. The explicit queue's order
        // decides only which queued item goes next, never the source's round.
        if self.catalog.queue_return_anchor().is_some() {
            use iris_core::settings::OnEof;
            let mode = self.workbench.settings.on_eof;
            (
                wrap || matches!(mode, OnEof::Shuffle | OnEof::RepeatAll),
                mode == OnEof::Shuffle,
            )
        } else {
            (wrap, shuffle)
        }
    }

    pub fn step_media_with_mode(
        &mut self,
        delta: isize,
        wrap: bool,
        shuffle: bool,
        now: Instant,
    ) -> StepAction {
        let cur = self
            .playback
            .pending_uri()
            .cloned()
            .or_else(|| self.playback.session().current_media_uri());
        let queue_revision = self.catalog.queue().revision();
        let (wrap, shuffle) = self.source_step_mode(wrap, shuffle);
        // Queue navigation can start a plugin resolve directly. Its synchronous
        // save may observe a sibling reset while the old item is still loaded.
        let mut action = self.with_progress_sync(|app, _| {
            app.catalog.step(
                &mut app.plugins,
                app.playback.session_mut(),
                &app.workbench.settings,
                cur.as_ref(),
                crate::catalog::StepOptions {
                    delta,
                    wrap,
                    shuffle,
                },
                now,
            )
        });
        if self.catalog.queue().revision() != queue_revision {
            // A restored occurrence can replace an alias without changing the length.
            self.save_queue_if_allowed();
        }
        if let StepAction::PluginPlaylist(ref mut out) = action {
            self.reconcile_plugin_outcome(out);
        }
        action
    }

    /// An admitted URI or pending path alone cannot identify a playing queue row.
    pub(super) fn loaded_media_uri(&self) -> Option<MediaUri> {
        let session = self.playback.session();
        if session.is_loaded() {
            session.current_media_uri()
        } else {
            None
        }
    }

    pub fn playlist_view(&self) -> crate::sidebar_pages::PlaylistView<'_> {
        let cur = self.loaded_media_uri();
        crate::sidebar_pages::PlaylistView::with_mode(
            &self.catalog,
            &self.plugins,
            cur.as_ref(),
            self.workbench.settings.on_eof,
        )
    }

    /// Continue-watching / recent items visible on the Browse home and empty-state surfaces.
    /// Returns an empty list whenever `settings.privacy_mode` is enabled.
    pub fn browse_home_recent_items(
        &self,
        limit: usize,
    ) -> Vec<crate::sidebar_pages::BrowseRecentItem> {
        crate::sidebar_pages::browse_home_recent_items(
            &self.catalog,
            self.workbench.settings.privacy_mode,
            limit,
        )
    }

    /// Explicit playback selects the manual list, even when the same URI
    /// is also a source row or was playing as a temporary interruption.
    pub fn select_manual_queue(&mut self) {
        self.catalog.select_manual_queue();
    }

    pub fn replay_queue_item(
        &mut self,
        key: &crate::sidebar_pages::PlaylistRowKey,
        now: Instant,
    ) -> Option<StepAction> {
        let crate::sidebar_pages::PlaylistVirtualRow::PlayedQueue { played_index } = key.row()
        else {
            return None;
        };
        if !self.playlist_view().matches_row(key) {
            return None;
        }
        self.sync_plugin_context_meta();
        let mut action = self.with_progress_sync(|app, _| {
            app.catalog.replay_played_item(
                &mut app.plugins,
                app.playback.session_mut(),
                &app.workbench.settings,
                played_index,
                false,
                now,
            )
        })?;
        if let StepAction::PluginPlaylist(out) = &mut action {
            self.reconcile_plugin_outcome(out);
        }
        Some(action)
    }

    pub fn move_queue_before(
        &mut self,
        source: &crate::sidebar_pages::PlaylistRowKey,
        before: Option<&crate::sidebar_pages::PlaylistRowKey>,
    ) -> bool {
        let view = self.playlist_view();
        let Some(from) = view.queue_row_slot(source) else {
            return false;
        };
        let boundary = match before {
            Some(key) => match view.queue_row_slot(key) {
                Some(slot) => slot,
                None => return false,
            },
            None => view.queue_len(),
        };
        self.move_queue_slot(from, boundary - usize::from(from < boundary))
    }

    pub fn select_playlist_source(&mut self, uri: MediaUri) {
        self.catalog.select_playlist_source(uri);
    }

    pub fn can_step_media(&self, delta: isize) -> bool {
        let cur = self
            .playback
            .pending_uri()
            .cloned()
            .or_else(|| self.playback.session().current_media_uri());
        let shuffle = self.effective_playback_mode() == iris_core::settings::OnEof::Shuffle;
        let (_, shuffle) = self.source_step_mode(true, shuffle);
        self.catalog
            .can_step_media(&self.plugins, cur.as_ref(), delta, shuffle)
    }

    pub fn cycle_sort(&mut self) -> (Option<(SortBy, SortOrder)>, WorkbenchDomainChanges) {
        self.photo_edits.cancel_advance();
        let cur_uri = self.playback.session().current_media_uri();
        let cur_local = self.playback.session().current();
        let persist_sort =
            self.catalog.active_source().is_local() || self.catalog.active_source().is_archive();
        let next = self
            .catalog
            .cycle_sort(&self.plugins, cur_uri.as_ref(), cur_local);
        let changes = match (persist_sort, next) {
            (true, Some((by, ord))) => self.workbench.set_sort_preference(by, ord),
            _ => WorkbenchDomainChanges::empty(),
        };
        (next, changes)
    }

    pub fn set_filter(&mut self, filter: MediaFilter) {
        if self.catalog.filter() != filter || self.catalog.photo_filter().active() {
            self.photo_edits.cancel_advance();
        }
        let cur_uri = self.playback.session().current_media_uri();
        self.catalog.set_filter(filter, cur_uri.as_ref());
    }

    pub fn set_search_query(&mut self, query: String) {
        if self.catalog.search_query() != query {
            self.photo_edits.cancel_advance();
        }
        let cur_uri = self.playback.session().current_media_uri();
        self.catalog.set_search_query(query, cur_uri.as_ref());
    }

    pub fn rebuild_directory_rows(&mut self) {
        self.catalog
            .rebuild_rows_for_player(&self.plugins, self.playback.session());
    }

    pub fn submit_directory_search(
        &mut self,
        query: String,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        self.set_search_query(query);
        let cur_uri = self.playback.session().current_media_uri();
        let (started, mut out) =
            self.catalog
                .submit_directory_search(&mut self.plugins, cur_uri.as_ref(), now)?;
        self.reconcile_plugin_outcome(&mut out);
        Some((started, out))
    }

    pub fn clear_directory_search(&mut self, now: Instant) -> Option<(bool, PluginBatchOutcome)> {
        if !self.catalog.search_query().is_empty() {
            self.photo_edits.cancel_advance();
        }
        let cur_uri = self.playback.session().current_media_uri();
        let (started, mut out) =
            self.catalog
                .clear_directory_search(&mut self.plugins, cur_uri.as_ref(), now)?;
        self.reconcile_plugin_outcome(&mut out);
        Some((started, out))
    }

    pub fn refresh_plugin_source(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        query: String,
        search_open: bool,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        self.set_search_query(query);
        let (started, mut out) = self.catalog.refresh_plugin_source(
            &mut self.plugins,
            plugin_id,
            source_id,
            search_open,
            now,
        )?;
        self.reconcile_plugin_outcome(&mut out);
        Some((started, out))
    }

    pub fn select_plugin_source_filter(
        &mut self,
        query: String,
        filter_id: &str,
        value: Option<String>,
        search_open: bool,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        self.set_search_query(query);
        let (started, mut out) = self.catalog.select_plugin_source_filter(
            &mut self.plugins,
            filter_id,
            value,
            search_open,
            now,
        )?;
        self.reconcile_plugin_outcome(&mut out);
        Some((started, out))
    }

    pub fn browse_plugin_source(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        folder_id: Option<String>,
        page: Option<String>,
        query: Option<String>,
        now: Instant,
    ) -> (bool, PluginBatchOutcome) {
        let (started, mut out) = self.catalog.browse_plugin_source(
            &mut self.plugins,
            crate::plugins::SourceBrowseParams {
                plugin_id,
                source_id,
                folder_id,
                page,
                query,
            },
            now,
        );
        self.reconcile_plugin_outcome(&mut out);
        (started, out)
    }

    pub fn browse_local_source(&mut self) -> PluginBatchOutcome {
        let cur_uri = self.playback.session().current_media_uri();
        let cur_local = self.playback.session().current();
        let mut out =
            self.catalog
                .browse_local_source(&mut self.plugins, cur_uri.as_ref(), cur_local);
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn close_plugin_browse(&mut self) -> PluginBatchOutcome {
        let mut out = self.catalog.close_plugin_browse(&mut self.plugins);
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn begin_local_directory_refresh(&mut self) -> Option<(LocalRefreshTicket, u64)> {
        if self.playback.pending_uri().is_some() {
            return None;
        }
        let ticket = self.catalog.begin_local_directory_refresh()?;
        Some((ticket, self.playback.load_generation()))
    }

    pub fn is_local_directory_refresh_in_flight(&self) -> bool {
        self.catalog.is_local_directory_refresh_in_flight()
    }

    pub fn finish_local_directory_refresh(
        &mut self,
        ticket: &LocalRefreshTicket,
        outcome: LocalRefreshOutcome,
        load_gen_at_start: u64,
    ) -> bool {
        let media_pending = self.playback.load_generation() != load_gen_at_start
            || self.playback.pending_uri().is_some();
        let cur_uri = self.playback.session().current_media_uri();
        let cur_local = self.playback.session().current();
        self.catalog.finish_local_directory_refresh(
            ticket,
            outcome,
            media_pending,
            &self.plugins,
            cur_uri.as_ref(),
            cur_local,
        )
    }

    pub fn begin_capture_sort(&mut self) -> Option<CaptureSortJob> {
        self.catalog.begin_capture_sort()
    }

    pub fn finish_capture_sort(&mut self, completed: CompletedCaptureSort) -> bool {
        let current = self.playback.session().current_media_uri();
        let changed = self
            .catalog
            .finish_capture_sort(completed, current.as_ref());
        if changed && !self.is_queue_active_for_current() {
            self.photo_edits.cancel_advance();
        }
        changed
    }

    pub fn begin_favorite_scan(&mut self) -> Option<FavoriteScanJob> {
        self.catalog.begin_favorite_scan()
    }

    pub fn finish_favorite_scan(&mut self, completed: CompletedFavoriteScan) -> bool {
        let cur_uri = self.playback.session().current_media_uri();
        self.catalog
            .finish_favorite_scan(completed, cur_uri.as_ref())
    }

    pub fn toggle_favorite(&mut self, uri: &MediaUri) -> bool {
        self.with_progress_sync(|app, _| {
            let session = app.playback.session();
            app.catalog.toggle_favorite(
                uri,
                &app.plugins,
                session.current_media_uri().as_ref(),
                session.current(),
            )
        })
    }

    pub fn toggle_current_favorite(&mut self) -> Option<(MediaUri, bool)> {
        let uri = self.playback.session().current_media_uri()?;
        let now_fav = self.toggle_favorite(&uri);
        Some((uri, now_fav))
    }

    pub fn reset_progress(&mut self, uri: &MediaUri) -> std::io::Result<bool> {
        self.with_progress_sync(|app, _| app.catalog.reset_progress(uri))
    }

    pub fn clear_recent(&mut self) -> std::io::Result<()> {
        self.catalog.clear_recent()
    }

    /// Discard this window's pre-clear recent edits after a sibling committed the clear.
    pub fn observe_recent_clear(&mut self) {
        self.catalog.observe_recent_clear();
    }

    pub fn remove_recent(&mut self, uri: &MediaUri) -> bool {
        self.with_progress_sync(|app, _| app.catalog.remove_recent(uri))
    }

    pub fn prune_missing_local_records(&mut self) -> std::io::Result<usize> {
        let pruned = self.with_progress_sync(|app, _| app.catalog.prune_missing_local_records());
        // A recent-list failure can follow a committed records change.
        if !matches!(pruned, Ok(0)) {
            self.rebuild_directory_rows();
        }
        pruned
    }

    pub fn clear_progress(&mut self) -> std::io::Result<usize> {
        self.with_progress_sync(|app, _| app.catalog.clear_progress())
    }

    pub fn pin_current_location(&mut self) -> std::result::Result<PinnedBookmark, &'static str> {
        self.catalog.pin_current_location()
    }

    pub fn pin_bookmark(
        &mut self,
        name: String,
        uri: MediaUri,
        folder_id: Option<String>,
    ) -> std::result::Result<PinnedBookmark, &'static str> {
        self.catalog.pin_bookmark(name, uri, folder_id)
    }

    pub fn remove_bookmark(
        &mut self,
        expected: &PinnedBookmark,
    ) -> std::result::Result<(), &'static str> {
        self.catalog.remove_bookmark(expected)
    }

    pub fn prepare_open_bookmark(
        &mut self,
        bm: &PinnedBookmark,
    ) -> (BookmarkAction, PluginBatchOutcome) {
        let (action, mut out) = self.catalog.prepare_open_bookmark(&mut self.plugins, bm);
        self.reconcile_plugin_outcome(&mut out);
        (action, out)
    }

    /// Saves current edits, including an explicit retry after a transient I/O error.
    /// The UI reads the result via `CatalogController::queue_save_error`.
    pub fn save_queue_if_allowed(&mut self) {
        let _ = self
            .catalog
            .save_queue_if_allowed(self.workbench.settings.privacy_mode);
    }

    pub fn queue_visit_metadata(
        &self,
        uri: &MediaUri,
    ) -> Option<&iris_api::v2::source::PlaylistEntry> {
        self.catalog
            .queue_visit_metadata(&self.plugins, uri)
            .map(|(entry, _)| entry)
    }

    pub fn queue_visit_entry(
        &mut self,
        visit: u64,
        key: &crate::plugins::CatalogEntryKey,
        play_next: bool,
    ) -> PluginBatchOutcome {
        let current = self.playback.session().current_media_uri();
        let result =
            self.catalog
                .queue_visit_entry(&self.plugins, visit, key, play_next, current.as_ref());
        if result.is_ok() {
            self.save_queue_if_allowed();
        }
        self.finish_visit_queue_edit(result)
    }

    pub fn replace_queue_from_visit(
        &mut self,
        visit: u64,
        expected_revision: u64,
    ) -> PluginBatchOutcome {
        let result = self
            .catalog
            .replace_queue_from_visit(&self.plugins, visit, expected_revision);
        if result.is_ok() {
            self.queue_pause_after_each = false;
        }
        self.finish_visit_queue_edit(result.map(|_| ()))
    }

    fn finish_visit_queue_edit(
        &mut self,
        result: Result<(), iris_api::v2::ErrorCode>,
    ) -> PluginBatchOutcome {
        let mut out = match result {
            Ok(()) => self.broadcast_plugin_queue_changed(Instant::now()),
            Err(code) => {
                let mut out = PluginBatchOutcome::default();
                let locale = self.active_ui_locale();
                let prefix = locale.pick("未更改队列", "Queue unchanged");
                out.push_toast(
                    format!(
                        "{prefix} · {}",
                        crate::plugins::error_code_label(locale, code)
                    ),
                    true,
                );
                out
            }
        };
        out.domain.workbench_region_changed = true;
        out
    }

    pub fn replace_queue_checked(
        &mut self,
        expected: u64,
        items: Vec<QueueItem>,
    ) -> Result<usize, crate::catalog::QueueReplaceError> {
        let count = self.catalog.replace_queue_checked(expected, items)?;
        self.queue_pause_after_each = false;
        Ok(count)
    }

    pub fn clear_queue(&mut self) {
        self.queue_pause_after_each = false;
        self.catalog.clear_queue();
        self.save_queue_if_allowed();
    }

    pub fn move_queue_item(&mut self, from: usize, to: usize) -> bool {
        let moved = self.catalog.move_queue_item(from, to);
        if moved {
            self.save_queue_if_allowed();
        }
        moved
    }

    pub fn move_queue_slot(&mut self, from: usize, to: usize) -> bool {
        let moved = self.catalog.move_queue_slot(from, to);
        if moved {
            self.save_queue_if_allowed();
        }
        moved
    }

    pub fn insert_queue_next(&mut self, item: QueueItem) -> usize {
        let cur = self.playback.session().current_media_uri();
        let ix = self.catalog.insert_queue_next(cur.as_ref(), item);
        self.save_queue_if_allowed();
        ix
    }

    pub fn queue_order(&self) -> QueueOrder {
        self.catalog.queue_order()
    }

    pub fn set_queue_order(&mut self, order: QueueOrder) -> WorkbenchDomainChanges {
        self.queue_pause_after_each = false;
        self.catalog.set_queue_order(order);
        self.save_queue_if_allowed();
        if self.is_queue_active_for_current() {
            self.clear_active_loop_for_queue()
        } else {
            WorkbenchDomainChanges::empty()
        }
    }

    pub fn cycle_queue_order(&mut self) -> (QueueOrder, WorkbenchDomainChanges) {
        self.queue_pause_after_each = false;
        let next = self.catalog.cycle_queue_order();
        self.save_queue_if_allowed();
        let wb = if self.is_queue_active_for_current() {
            self.clear_active_loop_for_queue()
        } else {
            WorkbenchDomainChanges::empty()
        };
        (next, wb)
    }

    pub fn remove_queue_at(&mut self, ix: usize) -> Option<QueueItem> {
        let removed = self.catalog.remove_queue_at(ix);
        if removed.is_some() {
            if self.catalog.queue().is_empty() {
                self.queue_pause_after_each = false;
            }
            self.save_queue_if_allowed();
        }
        removed
    }

    pub fn remove_queue_uri(&mut self, uri: &MediaUri) -> bool {
        let removed = self.catalog.remove_queue_uri(uri);
        if removed {
            if self.catalog.queue().is_empty() {
                self.queue_pause_after_each = false;
            }
            self.save_queue_if_allowed();
        }
        removed
    }

    pub fn push_queue_item(&mut self, item: QueueItem) -> bool {
        let pushed = self.catalog.push_queue_item(item);
        if pushed {
            self.save_queue_if_allowed();
        }
        pushed
    }

    pub fn apply_plugin_queue_add(
        &mut self,
        entries: Vec<crate::plugins::QueuedSourceEntry>,
        play_next: bool,
    ) -> bool {
        let current = self.playback.session().current_media_uri();
        let applied = self.catalog.apply_plugin_queue_add(
            &self.plugins,
            entries,
            play_next,
            current.as_ref(),
        );
        if applied {
            self.save_queue_if_allowed();
        }
        applied
    }

    pub fn extend_queue_from_catalog(&mut self) -> usize {
        let added = self.catalog.extend_queue_from_catalog(&self.plugins);
        if added > 0 {
            self.save_queue_if_allowed();
        }
        added
    }

    pub fn insert_catalog_queue_item(
        &mut self,
        item: QueueItem,
        row: &MediaUri,
        before: Option<&MediaUri>,
        idle: bool,
    ) -> (usize, Option<QueueItem>) {
        let result = self
            .catalog
            .insert_catalog_queue_item(&self.plugins, item, row, before, idle);
        if result.0 > 0 {
            self.save_queue_if_allowed();
        }
        result
    }

    pub fn insert_queue_items(
        &mut self,
        items: Vec<QueueItem>,
        before: Option<&MediaUri>,
        idle: bool,
    ) -> (usize, Option<QueueItem>) {
        let result = self.catalog.insert_queue_items(items, before, idle);
        if result.0 > 0 {
            self.save_queue_if_allowed();
        }
        result
    }

    pub fn import_playlist_items(
        &mut self,
        items: Vec<QueueItem>,
        skipped: usize,
        idle: bool,
    ) -> PlaylistImportOutcome {
        let (added, auto_open) = self.insert_queue_items(items, None, idle);
        PlaylistImportOutcome {
            added,
            skipped,
            auto_open,
        }
    }

    pub fn queue_items_snapshot(&self) -> Vec<QueueItem> {
        self.catalog.queue_items_snapshot()
    }

    pub fn default_playlist_export_dir(&self) -> PathBuf {
        default_playlist_export_dir(self.catalog.local_dir().folder())
    }

    /// Navigation can lead the displayed pixels while opening another photo,
    /// or stay on an unreadable entry. Never use this for metadata or edits.
    pub fn photo_selection_path(&self) -> Option<&Path> {
        self.playback
            .pending_path()
            .or_else(|| self.playback.failed_photo())
            .or_else(|| self.playback.session().current())
    }

    /// Unified selection URI across local and archive photos.
    pub fn photo_selection_uri(&self) -> Option<MediaUri> {
        self.playback
            .pending_uri()
            .cloned()
            .or_else(|| self.playback.failed_photo_uri().cloned())
            .or_else(|| self.playback.session().current_media_uri())
    }

    pub fn photo_queue_active(&self) -> bool {
        if let Some(uri) = self.playback.failed_photo_uri() {
            self.catalog.is_queue_active(Some(uri))
        } else {
            self.is_queue_active_for_current()
        }
    }

    pub fn selected_photo_index(&self) -> Option<usize> {
        let session = self.playback.session();
        if self.playback.failed_photo_uri().is_some() {
            if self.photo_queue_active() {
                return None;
            }
            return self.catalog.photo_index(&self.photo_selection_uri()?);
        }
        if session.kind() != Some(Kind::Photo)
            || (!self.catalog.queue().is_empty() && self.is_queue_active_for_current())
        {
            return None;
        }
        if self.catalog.photo_filter().active()
            && let Some(uri) = self.playback.pending_uri()
            && let Some(index) = self.catalog.photo_index(uri)
        {
            return Some(index);
        }
        let playing = self.catalog.filmstrip_index();
        if self.catalog.photo_uris().get(playing)? != &session.current_media_uri()? {
            return None;
        }
        self.playback
            .pending_uri()
            .and_then(|uri| self.catalog.photo_index(uri))
            .or(Some(playing))
    }

    /// Snapshot for opening the gallery (local folders and read-only archives).
    pub fn filtered_photos(&self) -> Vec<MediaUri> {
        if self.photo_queue_active() {
            self.catalog.queue_photos().cloned().collect()
        } else {
            self.catalog.photo_uris().to_vec()
        }
    }

    /// Local-only snapshot for exporting files on disk (never includes archive entries).
    pub fn filtered_local_photos(&self) -> Vec<PathBuf> {
        if self.photo_queue_active() {
            self.catalog
                .local_queue_photos()
                .map(Path::to_owned)
                .collect()
        } else {
            self.catalog
                .photo_uris()
                .iter()
                .filter_map(|uri| uri.as_local_path().map(Path::to_owned))
                .collect()
        }
    }

    pub fn photo_filmstrip_available(&self) -> bool {
        self.catalog.photo_uris().len() >= 2 && self.selected_photo_index().is_some()
    }

    pub fn prioritized_filmstrip_window(&self) -> Vec<MediaUri> {
        self.catalog.prioritized_filmstrip_window(
            self.selected_photo_index(),
            self.workbench.settings.photo_filmstrip,
        )
    }

    fn current_photo_uri(&self) -> Option<MediaUri> {
        if self.playback.failed_photo_uri().is_some() {
            return self.photo_selection_uri();
        }
        let session = self.playback.session();
        if session.kind() != Some(Kind::Photo)
            || (self.playback.pending_uri().is_none() && self.has_media_load_pending())
        {
            return None;
        }
        self.playback
            .pending_uri()
            .cloned()
            .or_else(|| session.current_media_uri())
    }

    pub fn can_step_photo(&self, delta: isize) -> bool {
        let Some(current) = self.current_photo_uri() else {
            return false;
        };
        if self.catalog.is_queue_active(Some(&current)) {
            return delta != 0 && self.catalog.has_other_queue_photo(&current);
        }
        if (current.as_local_path().is_some() || current.is_archive())
            && self.playback.pending_uri().is_none()
            && !self.catalog.photo_filter().active()
        {
            return delta != 0 && self.photo_filmstrip_available();
        }
        self.catalog.photo_step_target(&current, delta).is_some()
    }

    pub fn photo_step_target(&self, delta: isize) -> Option<StepAction> {
        self.catalog
            .photo_step_target(&self.current_photo_uri()?, delta)
    }

    /// The slideshow follows the local or archive selection (including unreadable entries)
    /// without changing the playlist's playback mode or advancing a pending insert.
    pub fn slideshow_target(&self, slides: &mut SlideshowState) -> Option<StepAction> {
        let action = if slides.shuffled()
            && let Some(current) = self.photo_selection_uri()
        {
            let uri = if self.photo_queue_active() {
                slides.shuffled_target(&self.filtered_photos(), &current)
            } else {
                slides.shuffled_target(self.catalog.photo_uris(), &current)
            }?;
            StepAction::OpenMediaUri {
                replay: None,
                uri,
                title: None,
            }
        } else {
            self.photo_step_target(1)?
        };
        let target = match &action {
            StepAction::OpenMediaUri { uri, .. } => Some(uri),
            _ => None,
        };
        let failed = self.playback.failed_photo_uri().cloned().or_else(|| {
            self.playback
                .session()
                .is_failed()
                .then(|| self.playback.session().current_media_uri())
                .flatten()
        });
        slides
            .can_advance_to(failed.as_ref(), target)
            .then_some(action)
    }

    /// Compare pins pixels only within one local folder or one read-only archive.
    pub fn photo_compare_target(&self) -> Option<StepAction> {
        if self.playback.failed_photo_uri().is_some() {
            return None;
        }
        let current = self.current_photo_uri()?;
        let action = self.catalog.photo_step_target(&current, 1)?;
        match (&current, &action) {
            (
                MediaUri::Local(cur_path),
                StepAction::OpenMediaUri {
                    uri: MediaUri::Local(next_path),
                    ..
                },
            ) if cur_path != next_path
                && cur_path.parent().is_some()
                && cur_path.parent() == next_path.parent() =>
            {
                Some(action)
            }
            (
                MediaUri::Archive {
                    archive: cur_archive,
                    entry: cur_entry,
                },
                StepAction::OpenMediaUri {
                    uri:
                        MediaUri::Archive {
                            archive: next_archive,
                            entry: next_entry,
                        },
                    ..
                },
            ) if cur_archive == next_archive && cur_entry != next_entry => Some(action),
            _ => None,
        }
    }
}

impl AppModel<Session> {
    /// Only current loads reach this point. Never discard the old album
    /// when a file went missing before we could scan its directory.
    fn failed_local_open(
        &mut self,
        error: anyhow::Error,
        batch: bool,
        now: Instant,
    ) -> MediaOpenCommit {
        self.catalog.prepare_native_queue_item(None);
        let now_playing = self.playback.on_media_open_failed(now);
        let message = match error.downcast::<UnreadablePhoto>() {
            Ok(failed) => {
                if batch && let Some(local) = failed.directory.as_local() {
                    self.catalog.replace_queue_from_entries(&local.entries);
                    self.save_queue_if_allowed();
                }
                self.playback.remember_failed_photo(failed.uri);
                if failed.directory.folder().is_some() || failed.directory.archive_path().is_some()
                {
                    self.catalog.install_prepared_directory(failed.directory);
                }
                self.active_locale
                    .pick("无法读取照片", "Cannot read photo")
                    .to_owned()
            }
            Err(error) => match error.downcast::<ArchiveError>() {
                Ok(archive_err) => archive_err.localized_message(self.active_locale).to_owned(),
                Err(error) if !batch => {
                    let prefix = self.active_locale.pick("无法打开", "Unable to open");
                    format!("{prefix} · {error}")
                }
                Err(_) => self
                    .active_locale
                    .pick(
                        "所选项目中没有可播放的媒体",
                        "No playable media in selection",
                    )
                    .to_owned(),
            },
        };
        self.rebuild_directory_rows();
        MediaOpenCommit::Failed {
            message,
            is_error_toast: !batch || self.playback.failed_photo_uri().is_some(),
            now_playing,
        }
    }

    pub fn commit_prepared_local_open(
        &mut self,
        generation: u64,
        prepared: Result<Prepared>,
        intent: LocalOpenIntent,
        now: Instant,
    ) -> MediaOpenCommit {
        if !self.playback.accept_prepared_load(generation) {
            return MediaOpenCommit::StaleGeneration;
        }
        if intent == LocalOpenIntent::PhotoFallback {
            self.catalog.prepare_native_queue_item(None);
            let session = self.playback.session_mut();
            if !session.is_native_photo() {
                return MediaOpenCommit::StaleGeneration;
            }
            return match prepared.and_then(|item| session.switch_photo_backend(item)) {
                Ok(()) => MediaOpenCommit::PhotoRecovered,
                Err(error) => self.failed_local_open(error, false, now),
            };
        }
        let result = prepared.and_then(|prepared| {
            let resume = if prepared.kind() == Some(Kind::Photo) {
                0.
            } else {
                self.catalog.resume_for_uri(
                    self.workbench.settings.resume_playback,
                    prepared.target_uri().as_ref(),
                )
            };
            let dir = self.playback.session_mut().open(prepared, resume)?;
            let is_local = dir.as_local().is_some();
            self.catalog.install_prepared_directory(dir);
            let replay = match intent {
                LocalOpenIntent::Replay(replay) => Some(replay),
                _ => None,
            };
            if is_local {
                self.finish_local_media_open(resume, replay);
            } else {
                self.finish_native_open(replay);
            }
            Ok(())
        });
        match result {
            Ok(()) => MediaOpenCommit::Opened {
                queued_count: None,
                flush_idle_subtitles: self.playback.session().kind().is_none(),
            },
            Err(error) => self.failed_local_open(error, false, now),
        }
    }

    pub fn commit_prepared_batch_open(
        &mut self,
        generation: u64,
        prepared: Result<Prepared>,
        now: Instant,
    ) -> MediaOpenCommit {
        if !self.playback.accept_prepared_load(generation) {
            return MediaOpenCommit::StaleGeneration;
        }
        let prepared = match prepared {
            Ok(item) => item,
            Err(error) => return self.failed_local_open(error, true, now),
        };
        let is_archive = prepared.is_archive_target();
        self.catalog.prepare_native_queue_item(None);
        let count = if is_archive {
            None
        } else {
            let len = prepared.entries().len();
            self.catalog.replace_queue_from_entries(prepared.entries());
            self.save_queue_if_allowed();
            Some(len)
        };
        let resume = if prepared.kind() == Some(Kind::Photo) {
            0.
        } else {
            self.catalog.resume_for_uri(
                self.workbench.settings.resume_playback,
                prepared.target_uri().as_ref(),
            )
        };
        match self.playback.session_mut().open(prepared, resume) {
            Ok(dir) => {
                let is_local = dir.as_local().is_some();
                self.catalog.install_prepared_directory(dir);
                if is_local {
                    self.finish_local_media_open(resume, None);
                } else {
                    self.finish_native_open(None);
                }
                MediaOpenCommit::Opened {
                    queued_count: count,
                    flush_idle_subtitles: false,
                }
            }
            Err(error) => self.failed_local_open(error, false, now),
        }
    }

    pub fn commit_prepared_remote_open(
        &mut self,
        generation: u64,
        req: RemoteMediaRequest,
        replay: Option<crate::QueueReplay>,
        now: Instant,
    ) -> MediaOpenCommit {
        if !self.playback.accept_prepared_load(generation) {
            return MediaOpenCommit::StaleGeneration;
        }
        self.catalog.cancel_remote_load();
        let resume = self.catalog.resume_for_remote(
            self.workbench.settings.resume_playback,
            req.is_live,
            req.kind,
            &req.uri,
        );
        let settings = self.workbench.settings.clone();
        match self
            .playback
            .session_mut()
            .open_remote(req, &settings, resume)
        {
            Ok(()) => {
                self.finish_native_open(replay);
                MediaOpenCommit::Opened {
                    queued_count: None,
                    flush_idle_subtitles: false,
                }
            }
            Err(error) => {
                self.catalog.prepare_native_queue_item(None);
                log::warn!("open_remote failed: {error:#}");
                let now_playing = self.playback.on_media_open_failed(now);
                MediaOpenCommit::Failed {
                    message: self
                        .active_locale
                        .pick(
                            "无法打开远程流，请检查地址与网络状态",
                            "Failed to open stream; check the URL and network connection",
                        )
                        .into(),
                    is_error_toast: true,
                    now_playing,
                }
            }
        }
    }
}
