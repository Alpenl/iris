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
use iris_core::library::{Entry, Kind, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_core::player::{Prepared, RemoteMediaRequest, Session, UnreadablePhoto};
use iris_core::settings::OnEof;

use super::AppModel;
use crate::catalog::{
    BookmarkAction, CompletedCaptureSort, CompletedFavoriteScan, LocalRefreshOutcome,
    LocalRefreshTicket, NativeOpen, StepAction, StepOptions, StoreFlushIntent, TrashedPhotoOutcome,
    default_playlist_export_dir,
};
use crate::playback::{MediaOpenIntent, NowPlayingSnapshot, SessionPort, SlideshowState};
use crate::plugins::{DialCancelReason, PluginBatchOutcome};
use crate::workbench::WorkbenchDomainChanges;

/// Outcome of committing an asynchronous local, multi-queue, or direct remote media open.
#[derive(Debug)]
pub enum MediaOpenCommit {
    /// Stale `generation` fenced out by a newer load or cancellation; ignore silently.
    StaleGeneration,
    /// The current native photo now uses mpv with the same identity and view.
    PhotoRecovered,
    /// The session accepted the request. A decoder may still have to confirm the item.
    Opened {
        /// Already confirmed here, so no later event will publish this open.
        media_open_confirmed: bool,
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

    // A failed queue click still owns the selected occurrence (or its removal
    // gap), but has no load in flight. A prior directory failure can instead
    // sit underneath a new preparation, even one for the same URI.
    fn failed_queue_photo_selected(&self) -> bool {
        self.playback.pending_uri().is_none()
            && self
                .playback
                .failed_photo_uri()
                .is_some_and(|uri| self.catalog.preparing_manual_queue() == Some(uri))
    }

    fn prepare_native_selection(&mut self, uri: Option<&MediaUri>, intent: MediaOpenIntent) {
        // Replacing the occurrence also retires its failed preview. Cancelling
        // the next request cannot restore a bare URI without that occurrence.
        if self.failed_queue_photo_selected() {
            self.playback.dismiss_failed_photo();
        }
        if let (Some(uri), MediaOpenIntent::ReturnSource) = (uri, intent) {
            self.catalog.prepare_native_source(uri.clone());
        } else {
            self.catalog
                .prepare_native_queue_item(uri, intent == MediaOpenIntent::ManualQueue);
        }
    }

    /// Cancels any in-flight plugin `resolve` request, remote probe, or local prepare generation.
    pub fn cancel_in_flight_media_loads(&mut self) -> bool {
        self.prepare_native_selection(None, MediaOpenIntent::Select);
        let was_resolving = self.plugins.cancel_resolve_load();
        let was_remote = self.catalog.cancel_remote_load();
        self.playback
            .cancel_in_flight_load(was_resolving || was_remote)
    }

    /// Clearing local previews invalidates their decode without cancelling an
    /// unrelated HTTP probe or plugin resolve.
    pub fn clear_local_preview_load(&mut self) {
        if self.playback.cancel_in_flight_load(false) || self.failed_queue_photo_selected() {
            self.catalog.clear_native_preparation();
        }
        self.playback.dismiss_failed_photo();
    }

    pub fn save_current_progress_sync(&mut self) {
        self.playback.clear_ready_seek_progress_flush();
        let progress = self.plugins.player_progress(self.playback.session());
        self.catalog.save_progress_sync(
            progress,
            self.workbench.settings.resume_playback,
            self.plugins.scoped_released(),
            self.workbench.settings.privacy_mode,
        );
    }

    pub fn flush_current_progress(&mut self) -> Option<StoreFlushIntent> {
        self.playback.clear_ready_seek_progress_flush();
        let progress = self.plugins.player_progress(self.playback.session());
        self.catalog.flush_progress(
            progress,
            self.workbench.settings.resume_playback,
            self.plugins.scoped_released(),
            self.workbench.settings.privacy_mode,
        )
    }

    pub fn finish_media_open(&mut self) {
        self.finish_native_open(None);
    }

    pub(crate) fn finish_native_open(&mut self, replay: Option<crate::QueueReplay>) {
        let item = self.playback.session().current_media_uri().map(|uri| {
            let item = self.catalog.reserve_native_item(&uri, replay);
            (uri, item)
        });
        self.prepare_opened_media(replay);
        match item {
            Some((uri, item)) if !self.playback.session().is_loaded() => {
                self.catalog
                    .admit_native(self.playback.committed_generation(), uri, item);
                // The installed directory is browsable even if decoding later fails.
                // The admitted selection keeps the previous playback source until Loaded.
                self.rebuild_directory_rows();
            }
            Some((uri, item)) => self.confirm_native_open(uri, item),
            None => self.record_opened_item(),
        }
    }

    pub(super) fn confirm_native_open(&mut self, uri: MediaUri, item: NativeOpen) {
        match item {
            NativeOpen::Source(origin) => self.catalog.select_source(uri, origin),
            NativeOpen::ManualQueue => {
                self.plugins.clear_source_playlist();
                self.catalog.confirm_manual_queue(&uri);
            }
            NativeOpen::Queue(replay) => {
                return self.confirm_opened_item(crate::plugins::ConfirmedStreamItem::Queue {
                    uri,
                    replay,
                    entry: None,
                    interrupted: true,
                });
            }
        }
        self.record_opened_item();
    }

    pub(super) fn confirm_opened_item(&mut self, item: crate::plugins::ConfirmedStreamItem) {
        let revision = self.catalog.queue().revision();
        self.catalog.confirm_stream_item(&self.plugins, item);
        self.save_queue_change(self.catalog.queue().revision() != revision);
        self.record_opened_item();
    }

    /// Stream admission starts a load. Keep the current history and stop-after-item policy
    /// intact until the backend confirms the target, including across failed variant changes.
    pub(super) fn prepare_opened_media(&mut self, replay: Option<crate::QueueReplay>) {
        let session = self.playback.session();
        let uri = session.current_media_uri();
        let preserve_source = uri.as_ref().is_some_and(|uri| {
            self.catalog.preparing_manual_queue() == Some(uri)
                || self.catalog.retains_interrupted_source(uri, replay)
        });
        self.catalog.admit_queue_selection(uri.as_ref());
        self.plugins.sync_media_open_state(session, preserve_source);
        if !self.plugins.opening_variant() {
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
        let session = self.playback.session();
        let uri = session.current_media_uri();
        self.catalog
            .bind_playback_record(&self.plugins, uri.clone());
        self.catalog.record_media_opened(
            uri,
            session.may_share_current_identity(),
            session.current_title(),
        );
        self.catalog.rebuild_rows_for_player(&self.plugins, session);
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
        self.catalog.clear_native_open();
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
        self.catalog.clear_native_open();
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
            self.save_queue_if_allowed();
        }
        if still_viewing && outcome.next_photo.is_none() {
            let _ = self.stop_to_idle();
        }
        outcome
    }

    pub fn begin_local_open(&mut self, first: Option<PathBuf>) -> u64 {
        self.plugins.clear_active_stream_meta();
        self.prepare_native_selection(
            first.as_deref().map(MediaUri::from).as_ref(),
            MediaOpenIntent::Select,
        );
        self.playback.begin_local_load(first)
    }

    pub fn begin_local_uri_open(&mut self, uri: MediaUri, intent: MediaOpenIntent) -> u64 {
        self.plugins.clear_active_stream_meta();
        self.prepare_native_selection(Some(&uri), intent);
        self.playback.begin_uri_load(Some(uri), intent)
    }

    pub fn begin_remote_stream_open(
        &mut self,
        uri: &MediaUri,
        intent: MediaOpenIntent,
    ) -> (u64, HttpCancel, Arc<futures::lock::Mutex<()>>) {
        self.prepare_native_selection(Some(uri), intent);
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
        let (current, opts) = self.manual_navigation(delta, wrap);
        self.step_from(current.as_ref(), opts, now)
    }

    /// A still-loading directory choice can share its URI with the playing
    /// queue row. Derive the order from the same selection as the destination.
    fn manual_navigation(&self, delta: isize, wrap: bool) -> (Option<MediaUri>, StepOptions) {
        let current = self.navigation_uri();
        let mode = self.playback_mode_for(|| {
            current
                .as_ref()
                .is_some_and(|uri| self.catalog.navigates_queue(uri))
        });
        (
            current,
            self.source_step_options(delta, wrap, mode == OnEof::Shuffle),
        )
    }

    fn navigation_uri(&self) -> Option<MediaUri> {
        // HTTP and plugin resolves have no pending local load. An explicit
        // queue or source choice owns turns from the start of preparation.
        if let Some(uri) = self
            .catalog
            .preparing_manual_queue()
            .or_else(|| self.catalog.preparing_source())
            .or_else(|| self.catalog.returning_plugin_source(&self.plugins))
        {
            return Some(uri.clone());
        }
        let (uri, replay) = if let Some((uri, intent)) = self.playback.pending_local_open() {
            (uri.clone(), intent.replay())
        } else if let Some(failed) = self.playback.failed_photo_uri()
            && self.catalog.queue_return_anchor() != Some(failed)
        {
            // An unreadable selection owns navigation. A failed return still
            // shows the photo error, but leaves the cut-in in charge of playback.
            return Some(failed.clone());
        } else {
            let session = self.playback.session();
            let Some(uri) = session.current_media_uri() else {
                // Releasing a scoped stream leaves the player idle until admission.
                return if self.plugins.scoped_released()
                    && self.catalog.queue_return_anchor().is_some()
                {
                    self.catalog.queue().cursor().cloned()
                } else {
                    None
                };
            };
            // An admission can be a regular open or a history replay. Both
            // expose a destination, but a failed decoder can retain its URI
            // after the request is gone. Only a live request owns navigation.
            let opening = if session.has_scoped_stream() {
                self.plugins
                    .opening_origin(&uri)
                    .map(|origin| match origin {
                        crate::plugins::PlaybackOrigin::Queue { replay, .. } => *replay,
                        _ => None,
                    })
            } else {
                self.catalog
                    .opening_native()
                    .filter(|(generation, target, _)| {
                        *generation == self.playback.committed_generation() && target == &uri
                    })
                    .map(|(_, _, item)| match item {
                        NativeOpen::Queue(replay) => *replay,
                        _ => None,
                    })
            };
            if opening.is_none()
                && !session.is_loaded()
                && self.catalog.queue_return_anchor().is_some()
            {
                return self.catalog.queue().cursor().cloned();
            }
            (uri, opening.flatten())
        };
        // Preparation and decoder admission expose the destination before
        // Loaded commits the history edit. Only that exact Previous request
        // keeps navigation on the cut-in cursor, even after its gap expires.
        if replay.is_some_and(|target| target.previous)
            && self.catalog.retains_interrupted_source(&uri, replay)
        {
            return self.catalog.queue().cursor().cloned();
        }
        Some(uri)
    }

    fn source_step_options(&self, delta: isize, wrap: bool, shuffle: bool) -> StepOptions {
        let mut opts = StepOptions {
            delta,
            wrap,
            shuffle,
        };
        // An interrupted source has its own mode. The explicit queue's order
        // decides only which queued item goes next, never the source's round.
        if self.catalog.queue_return_anchor().is_some() {
            let mode = self.workbench.settings.on_eof;
            opts.wrap |= matches!(mode, OnEof::Shuffle | OnEof::RepeatAll);
            opts.shuffle = mode == OnEof::Shuffle;
        }
        opts
    }

    pub fn step_media_with_mode(
        &mut self,
        delta: isize,
        wrap: bool,
        shuffle: bool,
        now: Instant,
    ) -> StepAction {
        let opts = self.source_step_options(delta, wrap, shuffle);
        self.step_from(self.navigation_uri().as_ref(), opts, now)
    }

    fn step_from(
        &mut self,
        current: Option<&MediaUri>,
        opts: StepOptions,
        now: Instant,
    ) -> StepAction {
        let queue_revision = self.catalog.queue().revision();
        let mut action = self.catalog.step(
            &mut self.plugins,
            self.playback.session_mut(),
            &self.workbench.settings,
            current,
            opts,
            now,
        );
        // A restored occurrence can replace an alias without changing the length.
        self.save_queue_change(self.catalog.queue().revision() != queue_revision);
        // A single-row wrap can only seek the track that actually loaded.
        if matches!(action, StepAction::ReplayCurrent)
            && (self.loaded_media_uri().as_ref() != current
                || current.is_some_and(|uri| self.catalog.opening_manual_queue(uri)))
        {
            return StepAction::Noop;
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
        let mut action = self.catalog.replay_played_item(
            &mut self.plugins,
            self.playback.session_mut(),
            &self.workbench.settings,
            played_index,
            false,
            now,
        )?;
        if let StepAction::PluginPlaylist(out) = &mut action {
            self.reconcile_plugin_outcome(out);
        }
        Some(action)
    }

    pub fn move_queue_to(
        &mut self,
        source: &crate::sidebar_pages::PlaylistRowKey,
        target: &crate::sidebar_pages::QueueDrop,
    ) -> bool {
        let view = self.playlist_view();
        let (Some(from), Some(boundary)) =
            (view.queue_row_slot(source), view.queue_drop_slot(target))
        else {
            return false;
        };
        self.move_queue_slot(from, boundary - usize::from(from < boundary))
    }

    pub fn can_step_media(&self, delta: isize) -> bool {
        let (current, opts) = self.manual_navigation(delta, true);
        self.catalog
            .can_step_media(&self.plugins, current.as_ref(), opts.delta, opts.shuffle)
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
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        let (started, mut out) =
            self.catalog
                .refresh_plugin_source(&mut self.plugins, plugin_id, source_id, now)?;
        self.reconcile_plugin_outcome(&mut out);
        Some((started, out))
    }

    pub fn select_plugin_source_filter(
        &mut self,
        filter_id: &str,
        value: Option<String>,
        now: Instant,
    ) -> Option<(bool, PluginBatchOutcome)> {
        let (started, mut out) =
            self.catalog
                .select_plugin_source_filter(&mut self.plugins, filter_id, value, now)?;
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

    pub fn finish_favorite_scan(&mut self, completed: CompletedFavoriteScan) -> bool {
        let cur_uri = self.playback.session().current_media_uri();
        self.catalog
            .finish_favorite_scan(completed, cur_uri.as_ref())
    }

    pub fn toggle_favorite(&mut self, uri: &MediaUri) -> bool {
        let cur_uri = self.playback.session().current_media_uri();
        let cur_local = self.playback.session().current();
        self.catalog
            .toggle_favorite(uri, &self.plugins, cur_uri.as_ref(), cur_local)
    }

    pub fn current_favorite_target(&self) -> Option<MediaUri> {
        let session = self.playback.session();
        if self.has_media_load_pending()
            || self.playback.failed_photo_uri().is_some()
            || session.is_failed()
        {
            return None;
        }
        session.current_media_uri()
    }

    pub fn toggle_current_favorite(&mut self) -> Option<(MediaUri, bool)> {
        let uri = self.current_favorite_target()?;
        let now_fav = self.toggle_favorite(&uri);
        Some((uri, now_fav))
    }

    pub fn prune_missing_local_records(&mut self) -> std::io::Result<usize> {
        let pruned = self.catalog.prune_missing_local_records();
        // A recent-list failure can follow a committed records change.
        if !matches!(pruned, Ok(0)) {
            self.rebuild_directory_rows();
        }
        pruned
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
        // Consumption, explicit removal and Trash can all end the last queue.
        if self.catalog.queue().is_empty() {
            self.queue_pause_after_each = false;
        }
        let _ = self
            .catalog
            .save_queue_if_allowed(self.workbench.settings.privacy_mode);
    }

    fn save_queue_change(&mut self, changed: bool) -> bool {
        if changed {
            self.save_queue_if_allowed();
        }
        changed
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

    pub(super) fn replace_queue_from_entries(&mut self, entries: &[Entry]) {
        self.catalog.replace_queue_from_entries(entries);
        self.queue_pause_after_each = false;
        self.save_queue_if_allowed();
    }

    pub fn clear_queue(&mut self) {
        self.catalog
            .prepare_queue_removal(self.playback.session(), true);
        self.catalog.clear_queue();
        self.save_queue_if_allowed();
    }

    pub fn move_queue_item(&mut self, from: usize, to: usize) -> bool {
        let moved = self.catalog.move_queue_item(from, to);
        self.save_queue_change(moved)
    }

    pub fn move_queue_slot(&mut self, from: usize, to: usize) -> bool {
        let moved = self.catalog.move_queue_slot(from, to);
        self.save_queue_change(moved)
    }

    pub fn insert_queue_next(&mut self, item: QueueItem) -> usize {
        let cur = self.playback.session().current_media_uri();
        let ix = self.catalog.insert_queue_next(cur.as_ref(), item);
        self.save_queue_if_allowed();
        ix
    }

    pub fn set_queue_order(&mut self, order: QueueOrder) -> WorkbenchDomainChanges {
        self.set_queue_pause_after_each(false);
        self.catalog.set_queue_order(order);
        self.save_queue_if_allowed();
        if self.is_queue_active_for_current() {
            self.clear_active_loop_for_queue()
        } else {
            WorkbenchDomainChanges::empty()
        }
    }

    pub fn cycle_queue_order(&mut self) -> (QueueOrder, WorkbenchDomainChanges) {
        let order = self.catalog.queue_order().next();
        (order, self.set_queue_order(order))
    }

    fn remove_queue_rows(&mut self, indices: &[usize]) -> Vec<QueueItem> {
        // Both callers supply strictly increasing indices.
        let len = self.catalog.queue().len();
        if indices.last().is_none_or(|&i| i >= len) {
            return Vec::new();
        }
        self.catalog
            .prepare_queue_removal(self.playback.session(), indices.len() == len);
        let removed = self.catalog.remove_queue_indices(indices);
        self.save_queue_change(!removed.is_empty());
        removed
    }

    pub fn remove_queue_indices(&mut self, indices: &std::collections::BTreeSet<usize>) -> bool {
        let indices: Vec<_> = indices.iter().copied().collect();
        !self.remove_queue_rows(&indices).is_empty()
    }

    pub fn remove_queue_at(&mut self, ix: usize) -> Option<QueueItem> {
        self.remove_queue_rows(&[ix]).pop()
    }

    pub fn remove_queue_uri(&mut self, uri: &MediaUri) -> bool {
        self.catalog
            .queue()
            .position_of(uri)
            .and_then(|index| self.remove_queue_at(index))
            .is_some()
    }

    pub fn push_queue_item(&mut self, item: QueueItem) -> bool {
        let pushed = self.catalog.push_queue_item(item);
        self.save_queue_change(pushed)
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
        self.save_queue_change(applied)
    }

    pub fn extend_queue_from_catalog(&mut self) -> usize {
        let added = self.catalog.extend_queue_from_catalog(&self.plugins);
        self.save_queue_change(added > 0);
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
        self.save_queue_change(result.0 > 0);
        result
    }

    pub fn insert_queue_items(
        &mut self,
        items: Vec<QueueItem>,
        before: Option<&MediaUri>,
        idle: bool,
    ) -> (usize, Option<QueueItem>) {
        let result = self.catalog.insert_queue_items(items, before, idle);
        self.save_queue_change(result.0 > 0);
        result
    }

    pub fn default_playlist_export_dir(&self) -> PathBuf {
        default_playlist_export_dir(self.catalog.local_dir().folder())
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
            return self
                .catalog
                .photo_index(&self.playback.photo_selection_uri()?);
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
        if self.catalog.photos_from(playing).next()? != &session.current_media_uri()? {
            return None;
        }
        self.playback
            .pending_uri()
            .and_then(|uri| self.catalog.photo_index(uri))
            .or(Some(playing))
    }

    /// The gallery and slideshow share the current ordered photo selection.
    pub fn filtered_photos(&self) -> Arc<Vec<MediaUri>> {
        if self.photo_queue_active() {
            self.catalog.queue_photo_snapshot()
        } else {
            Arc::clone(self.catalog.photo_snapshot())
        }
    }

    /// Borrow matching files in export order. Archive pages do not have a local photo path.
    pub fn iter_filtered_local_photos(&self) -> impl Iterator<Item = &Path> {
        let (album, queue) = if self.photo_queue_active() {
            (None, Some(self.catalog.local_queue_photos()))
        } else {
            (Some(self.catalog.photos_from(0)), None)
        };
        album
            .into_iter()
            .flatten()
            .filter_map(MediaUri::as_local_path)
            .chain(queue.into_iter().flatten())
    }

    /// Freeze the selection only when the user starts a batch export.
    pub fn filtered_local_photos(&self) -> Vec<PathBuf> {
        self.iter_filtered_local_photos()
            .map(Path::to_owned)
            .collect()
    }

    pub fn photo_filmstrip_available(&self) -> bool {
        self.catalog.photos_from(0).len() >= 2 && self.selected_photo_index().is_some()
    }

    pub fn prioritized_filmstrip_window(&self) -> Vec<MediaUri> {
        self.catalog.prioritized_filmstrip_window(
            self.selected_photo_index(),
            self.workbench.settings.photo_filmstrip,
        )
    }

    fn current_photo_uri(&self) -> Option<MediaUri> {
        if self.playback.failed_photo_uri().is_some() {
            return self.playback.photo_selection_uri();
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
        if self.catalog.navigates_queue(&current) {
            return self
                .catalog
                .queue_photo_step(&current, delta, true)
                .is_some();
        }
        if (current.as_local_path().is_some() || current.is_archive())
            && self.playback.pending_uri().is_none()
            && self.catalog.opening_native().is_none()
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
            && let Some(current) = self.playback.photo_selection_uri()
        {
            let uri = slides.shuffled_target(&self.filtered_photos(), &current)?;
            StepAction::OpenMediaUri {
                intent: self.catalog.photo_turn_intent(&current),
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
        let StepAction::OpenMediaUri { uri, .. } = &action else {
            return None;
        };
        (uri != &current && current.same_photo_album(uri)).then_some(action)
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
        let now_playing = self.playback.on_media_open_failed(now);
        let message = match error.downcast::<UnreadablePhoto>() {
            Ok(failed) => {
                if batch && let Some(local) = failed.directory.as_local() {
                    self.replace_queue_from_entries(&local.entries);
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
        if !self.failed_queue_photo_selected() {
            self.catalog.clear_native_preparation();
        }
        self.rebuild_directory_rows();
        MediaOpenCommit::Failed {
            message,
            is_error_toast: !batch || self.playback.failed_photo_uri().is_some(),
            now_playing,
        }
    }

    fn open_prepared_media(
        &mut self,
        prepared: Prepared,
        replay: Option<crate::QueueReplay>,
    ) -> Result<()> {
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
        if is_local {
            self.finish_local_media_open(resume, replay);
        } else {
            self.finish_native_open(replay);
        }
        Ok(())
    }

    fn opened_commit(&self, queued_count: Option<usize>) -> MediaOpenCommit {
        MediaOpenCommit::Opened {
            media_open_confirmed: self.catalog.opening_native().is_none(),
            queued_count,
            flush_idle_subtitles: self.playback.session().kind().is_none(),
        }
    }

    pub fn commit_prepared_local_open(
        &mut self,
        generation: u64,
        prepared: Result<Prepared>,
        now: Instant,
    ) -> MediaOpenCommit {
        let Some(intent) = self.playback.accept_prepared_local_load(generation) else {
            return MediaOpenCommit::StaleGeneration;
        };
        if intent == MediaOpenIntent::PhotoFallback {
            self.catalog.clear_native_preparation();
            let session = self.playback.session_mut();
            if !session.is_native_photo() {
                return MediaOpenCommit::StaleGeneration;
            }
            return match prepared.and_then(|item| session.switch_photo_backend(item)) {
                Ok(()) => MediaOpenCommit::PhotoRecovered,
                Err(error) => self.failed_local_open(error, false, now),
            };
        }
        let result = prepared.and_then(|item| self.open_prepared_media(item, intent.replay()));
        match result {
            Ok(()) => self.opened_commit(None),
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
        self.catalog.clear_native_preparation();
        let count = if is_archive {
            None
        } else {
            let len = prepared.entries().len();
            self.replace_queue_from_entries(prepared.entries());
            Some(len)
        };
        match self.open_prepared_media(prepared, None) {
            Ok(()) => self.opened_commit(count),
            Err(error) => self.failed_local_open(error, false, now),
        }
    }

    pub fn commit_prepared_remote_open(
        &mut self,
        generation: u64,
        req: RemoteMediaRequest,
        intent: MediaOpenIntent,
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
        match self
            .playback
            .session_mut()
            .open_remote(req, &self.workbench.settings, resume)
        {
            Ok(()) => {
                self.finish_native_open(intent.replay());
                self.opened_commit(None)
            }
            Err(error) => {
                self.catalog.clear_native_preparation();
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
