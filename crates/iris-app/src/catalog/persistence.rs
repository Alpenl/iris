//! Media-record persistence (`Store`), event-driven async [`StoreFlushIntent`] +
//! [`StoreFlushReceipt`] state machine, write-failure dirty-bit retention,
//! mutation-during-flush continuation, private-identity filtering, and sync shutdown flush.

use std::path::Path;

use iris_api::v2::ErrorCode;
use iris_core::bookmarks::LocationStore;
use iris_core::catalog::{PlayQueue, QueueItem};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::portable_import::{
    PortableImportCandidate, PortableImportError, PortableImportReport, PortableProfileFile,
    copy_portable_profile_in,
};
use iris_core::store::{
    AnnotationEdit, AnnotationSnapshot, ProgressFlush, ProgressFlushReceipt, QueueStore,
    QueueStoreError, Store,
};

use super::CatalogController;
use crate::plugins::{
    PendingHostAnnotation, PlayerProgress, PluginBatchOutcome, PluginController, SessionPort,
    should_record_progress,
};
use crate::state_util::CoalescingJobSlot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueReplaceError {
    Stale,
    Empty,
    Store(QueueStoreError),
}

/// Background `records.tsv` flush intent emitted by [`CatalogController`].
///
/// Executed off the UI thread via [`Self::run`], producing a [`StoreFlushReceipt`]
/// handed back to [`CatalogController::complete_store_flush`].
pub struct StoreFlushIntent {
    flush: ProgressFlush,
}

impl StoreFlushIntent {
    pub const fn id(&self) -> u64 {
        self.flush.id()
    }

    pub fn run(self) -> StoreFlushReceipt {
        StoreFlushReceipt {
            receipt: self.flush.run(),
        }
    }
}

/// Completion receipt returned by [`StoreFlushIntent::run`].
#[derive(Clone, Debug, PartialEq)]
pub struct StoreFlushReceipt {
    receipt: ProgressFlushReceipt,
}

impl StoreFlushReceipt {
    pub const fn id(&self) -> u64 {
        self.receipt.flush_id
    }

    pub const fn succeeded(&self) -> bool {
        self.receipt.is_committed()
    }
}

#[derive(Default, Debug)]
pub(super) struct StoreFlushState {
    // Only a successful sync of this window's exact revision can skip work.
    // Failed writes must retry even without another edit.
    queue_sync: Option<Result<u64, QueueStoreError>>,
    slot: CoalescingJobSlot<u64>,
}

impl CatalogController {
    pub fn is_store_flush_in_flight(&self) -> bool {
        self.jobs.flush.slot.is_active()
    }

    pub fn mutated_during_store_flush(&self) -> bool {
        self.jobs.flush.slot.is_rerun_pending()
    }

    /// Reconciles `flush` after a synchronous `Store` operation (`save()`, plugin command,
    /// or annotation commit). Clears the in-flight slot ONLY when `Store` is neither dirty
    /// nor write-blocked (meaning the synchronous sync actually cleared `active_flush` and
    /// persisted all edits); otherwise marks a coalesced rerun and lets the in-flight receipt
    /// complete `Store::finish_progress_flush`.
    pub(crate) fn reconcile_plugin_store_edits(&mut self) {
        if self.jobs.flush.slot.is_active() {
            if !self.store.is_dirty() && !self.store.is_records_write_blocked() {
                self.jobs.flush.slot.clear();
            } else {
                self.jobs.flush.slot.mark_rerun();
            }
        }
    }

    // Any save may adopt a sibling's history, even if a canonical rewrite fails.
    fn edit_store<R>(&mut self, edit: impl FnOnce(&mut Store) -> R) -> R {
        let titles = self.store.recent_titles_revision();
        let result = edit(&mut self.store);
        self.reconcile_plugin_store_edits();
        if titles != self.store.recent_titles_revision() {
            self.refresh_favorite_titles();
        }
        result
    }

    /// Records `progress` into in-memory `Store` edits when
    /// `resume_playback && !scoped_released && !privacy_mode && !current_media_private`.
    pub fn record_progress(
        &mut self,
        progress: Option<PlayerProgress>,
        resume_playback: bool,
        scoped_released: bool,
        privacy_mode: bool,
    ) -> bool {
        if privacy_mode
            || self.current_media_private
            || !should_record_progress(resume_playback, scoped_released)
        {
            return false;
        }
        let Some(progress) = progress else {
            return false;
        };
        let changed = progress.remember(&mut self.store);
        if changed && self.jobs.flush.slot.is_active() && self.store.is_dirty() {
            self.jobs.flush.slot.mark_rerun();
        }
        changed
    }

    /// Records `progress` and initiates a background [`StoreFlushIntent`] when `Store` is dirty
    /// (or falls back to synchronous `Store::save()` when non-progress edits such as favorites or
    /// recent entries require full sync). Invoked on discrete persistence boundaries (pause,
    /// settled seek, window blur) so steady-state playback performs zero `records.tsv` writes.
    pub fn flush_progress(
        &mut self,
        progress: Option<PlayerProgress>,
        resume_playback: bool,
        scoped_released: bool,
        privacy_mode: bool,
    ) -> Option<StoreFlushIntent> {
        self.record_progress(
            progress,
            resume_playback,
            scoped_released,
            privacy_mode || self.current_media_private,
        );
        self.begin_store_flush()
    }

    /// Starts a background [`StoreFlushIntent`] if `Store` is dirty and no flush is currently in flight.
    ///
    /// - If a flush is already in flight while `Store` is dirty, marks `mutated_during_flush` so
    ///   [`Self::complete_store_flush`] automatically chains a follow-up flush.
    /// - If `Store` has non-progress edits (favorites, recent list or clear-all),
    ///   performs synchronous `Store::save()` (retaining dirty bits if disk I/O fails).
    pub fn begin_store_flush(&mut self) -> Option<StoreFlushIntent> {
        if !self.store.is_dirty() {
            return None;
        }
        if self.jobs.flush.slot.is_active() {
            self.jobs.flush.slot.mark_rerun();
            return None;
        }
        let Some(flush) = self.store.prepare_progress_flush() else {
            self.edit_store(Store::save);
            return None;
        };
        self.jobs.flush.slot.start(flush.id());
        Some(StoreFlushIntent { flush })
    }

    /// Applies a [`StoreFlushReceipt`] from a completed background [`StoreFlushIntent`]:
    ///
    /// - Always forwards `receipt` to `Store::finish_progress_flush` (which strictly fences on
    ///   `flush_id`) so `Store::active_flush` can never deadlock even if local state diverged.
    /// - Stale receipts (superseded by synchronous `save()` or `flush_on_shutdown()`) are ignored.
    /// - Failed writes retain dirty bits for subsequent persistence events. Corrupt records block writes until refresh.
    /// - Successful writes that observed concurrent mutations (`mutated_during_flush`) immediately
    ///   emit a follow-up [`StoreFlushIntent`] (or sync save) so new edits are persisted promptly.
    pub fn complete_store_flush(&mut self, receipt: StoreFlushReceipt) -> Option<StoreFlushIntent> {
        let receipt_id = receipt.id();
        let succeeded = receipt.succeeded();
        self.store.finish_progress_flush(receipt.receipt);
        let (_, had_concurrent_mutation) =
            self.jobs.flush.slot.finish_if(|&id| id == receipt_id)?;
        if succeeded && had_concurrent_mutation && self.store.is_dirty() {
            self.begin_store_flush()
        } else {
            None
        }
    }

    /// Synchronously records `progress` and flushes any dirty `Store` state (used before media
    /// switches and at EOF). If disk I/O fails, `Store::is_dirty()` remains `true` for retry.
    pub fn save_progress_sync(
        &mut self,
        progress: Option<PlayerProgress>,
        resume_playback: bool,
        scoped_released: bool,
        privacy_mode: bool,
    ) {
        self.save_progress_with(
            progress,
            resume_playback,
            scoped_released,
            privacy_mode,
            Store::save,
        );
    }

    /// Synchronously flushes pending state during shutdown, invalidating in-flight async receipts.
    /// Waits up to one second if a background flush holds the records lock; on timeout, logs an
    /// error and the pending changes are lost on exit.
    pub fn flush_on_shutdown(
        &mut self,
        progress: Option<PlayerProgress>,
        resume_playback: bool,
        scoped_released: bool,
        privacy_mode: bool,
    ) {
        self.save_progress_with(
            progress,
            resume_playback,
            scoped_released,
            privacy_mode,
            Store::save_on_shutdown,
        );
    }

    /// Keep the public queue intact even if a private import replaces every item.
    pub(crate) fn sync_queue_privacy(&mut self, private: bool) -> bool {
        if private == self.queue_before_privacy.is_some() {
            return false;
        }
        self.queue_undo = None;
        // Visit grants must never outlive the privacy context that admitted them.
        self.queue_metadata.clear();
        for played in self.retained_queue_rows() {
            played.metadata = None;
        }
        // The history store uses the same privacy gate as queue snapshots.
        // Restore it immediately when leaving privacy mode unless the still-playing
        // item itself was opened privately (`current_media_private`).
        self.store
            .suppress_playback_progress(private || self.current_media_private);
        if private {
            self.queue_before_privacy = Some((self.queue.clone(), self.cut_ins.clone()));
            self.queue.invalidate_rows();
        } else if let Some((queue, cut_ins)) = self.queue_before_privacy.take() {
            self.cut_ins = cut_ins;
            self.queue.replace(queue);
            // Previous / Next must not reinsert a private cut-in or playlist.
            self.queue_played.clear();
            self.queue_return = None;
            self.play_source = None;
            self.selected_source = None;
        }
        true
    }

    /// Validate and persist a single candidate before changing any live navigation state.
    pub fn replace_queue_checked(
        &mut self,
        expected: u64,
        items: Vec<QueueItem>,
    ) -> Result<usize, QueueReplaceError> {
        if self.queue.revision() != expected {
            return Err(QueueReplaceError::Stale);
        }
        let mut next = PlayQueue::new();
        let count = next.extend(items);
        if count == 0 {
            return Err(QueueReplaceError::Empty);
        }
        self.install_queue(next).map_err(QueueReplaceError::Store)?;
        Ok(count)
    }

    pub(crate) fn install_queue(&mut self, mut next: PlayQueue) -> Result<(), QueueStoreError> {
        next.set_order(self.queue.order());
        let private = self.queue_before_privacy.is_some();
        self.queue_store.sync_replacement(&next, private)?;
        self.queue.replace(next);
        if !private {
            self.jobs.flush.queue_sync = Some(Ok(self.queue.revision()));
        }
        self.reset_queue_context();
        self.schedule_queue_rows(0, self.queue.len());
        Ok(())
    }

    pub(crate) fn undo_queue_edit(
        &mut self,
        revision: u64,
        plugins: &PluginController,
        pause_after_each: &mut bool,
    ) -> Result<bool, QueueStoreError> {
        let Some(undo) = self.pending_queue_undo().filter(|u| u.revision == revision) else {
            return Ok(false);
        };
        // Clear is additive if rows were added since. Preserve their order, cursor,
        // titles, grants and playback mode, even when the URI matches an old row.
        let merged = if self.queue_untouched(undo) {
            None
        } else {
            let mut next = self.queue.clone();
            if next.insert_before(0, undo.previous.queue.items().iter().cloned()) == 0 {
                self.queue_undo = None;
                return Ok(false);
            }
            Some(next)
        };
        let private = self.queue_before_privacy.is_some();
        let undo = self.queue_undo.take().expect("validated queue undo");
        // The old live queue may include temporary URLs. Save only its normal
        // restart projection and retain the undo for retry if the store rejects it.
        if !private
            && let Err(err) = self
                .queue_store
                .sync_from_queue(merged.as_ref().unwrap_or(&undo.previous.queue))
        {
            self.queue_undo = Some(undo);
            return Err(err);
        }
        let mut snapshot = undo.previous;
        if let Some(next) = merged {
            snapshot.metadata.retain(|uri, _| !self.queue.contains(uri));
            snapshot.cut_ins.retain(|uri| !self.queue.contains(uri));
            self.queue.replace(next);
            self.queue_metadata.extend(snapshot.metadata);
            self.cut_ins.extend(snapshot.cut_ins);
        } else {
            self.queue.replace(snapshot.queue);
            self.queue_return = snapshot.queue_return;
            self.queue_played = snapshot.played;
            self.queue_metadata = snapshot.metadata;
            self.cut_ins = snapshot.cut_ins;
            *pause_after_each = snapshot.pause_after_each;
        }
        self.reconcile_queue_metadata(plugins);
        if !private {
            self.jobs.flush.queue_sync = Some(Ok(self.queue.revision()));
        }
        Ok(true)
    }

    /// Keep unsaved edits visible until a successful save or a return to the saved queue.
    pub fn queue_save_error(&self) -> Option<QueueStoreError> {
        if self.queue_before_privacy.is_some() {
            None
        } else if self.queue_store.is_write_blocked() {
            Some(QueueStoreError::WriteBlocked)
        } else {
            self.jobs.flush.queue_sync.and_then(Result::err)
        }
    }

    /// Atomically persists pending `PlayQueue` changes to `queue.json` (fail-closed if corrupt).
    pub fn save_queue(&mut self) -> Result<bool, QueueStoreError> {
        let revision = self.queue.revision();
        if self.queue_before_privacy.is_some() || self.jobs.flush.queue_sync == Some(Ok(revision)) {
            return Ok(false);
        }
        let res = self.queue_store.sync_from_queue(&self.queue);
        if let Err(err) = &res
            && Some(Err(*err)) != self.jobs.flush.queue_sync
            && *err != QueueStoreError::WriteBlocked
        {
            log::warn!("saving persistent queue failed: {err}");
        }
        self.jobs.flush.queue_sync = Some(res.map(|_| revision));
        res
    }

    /// Persists pending `PlayQueue` changes to `queue.json` unless `privacy_mode` is enabled,
    /// keeping privacy-mode queue mutations strictly in-memory.
    pub fn save_queue_if_allowed(&mut self, privacy_mode: bool) -> Result<bool, QueueStoreError> {
        if privacy_mode {
            return Ok(false);
        }
        self.save_queue()
    }

    fn save_progress_with(
        &mut self,
        progress: Option<PlayerProgress>,
        resume_playback: bool,
        scoped_released: bool,
        privacy_mode: bool,
        save: fn(&mut Store),
    ) {
        self.record_progress(
            progress,
            resume_playback,
            scoped_released,
            privacy_mode || self.current_media_private,
        );
        if self.store.is_dirty() {
            self.edit_store(save);
        }
        let _ = self.save_queue_if_allowed(privacy_mode);
    }

    pub(crate) fn watch_interval(&mut self, from: f64, to: f64, duration: f64) {
        if !self.current_media_private {
            self.store.watch_interval(from, to, duration);
        }
    }

    pub(crate) fn bind_playback_record(
        &mut self,
        plugins: &PluginController,
        uri: Option<MediaUri>,
    ) {
        self.store.bind_playback_record(
            uri.and_then(|uri| plugins.playback_record_uri(uri))
                .as_ref(),
        );
    }

    pub(crate) fn playback_advanced(&mut self) {
        self.store.playback_advanced();
    }

    /// Bind privacy when the session accepts a new item. The user's setting can
    /// change before Loaded arrives and a variant switch keeps the same item.
    pub(crate) fn bind_media_privacy(&mut self, private: bool) {
        self.current_media_private = private;
        self.store.suppress_playback_progress(private);
    }

    /// Records a newly opened media item or local folder into `recent.tsv` while strictly
    /// suppressing privacy mode, private-identity streams, and tokenized HTTP URLs
    /// (`!uri.may_share_identity()`).
    pub fn record_media_opened(
        &mut self,
        current_uri: Option<MediaUri>,
        may_share_identity: bool,
        current_title: Option<&str>,
    ) {
        // Playback can switch sources without editing the queue or leaving a
        // cursor. A later undo must not reinstall the old playback occurrence.
        let _ = self
            .queue_undo
            .take_if(|undo| undo.replacement_count.is_some());
        if let Some(uri) = current_uri.as_ref()
            && self.is_queue_interruption(uri)
            && let Some(ret) = &mut self.queue_return
        {
            ret.awaiting_load = false;
            // A row removed while opening keeps its gap, even if re-added.
            if self.queue.cursor() != Some(uri) {
                self.queue.select(Some(uri.clone()));
                ret.removed = None;
            }
        } else {
            self.queue_return = None;
            if self.queue.cursor() != current_uri.as_ref() {
                self.queue.select(None);
            }
            if self.selected_source.as_ref().map(|s| &s.uri) != current_uri.as_ref() {
                self.selected_source = None;
            }
        }
        if self.store.playback_progress_suppressed() {
            return;
        }
        if let Some(uri) = current_uri {
            if may_share_identity {
                let title = match &uri {
                    MediaUri::Local(_) => None,
                    MediaUri::Archive { .. } | MediaUri::Plugin { .. } | MediaUri::HttpUrl(_) => {
                        current_title
                    }
                };
                self.edit_store(|store| store.push_recent_with_title(&uri, title));
            }
        } else if let Some(dir) = self.local_dir.folder().map(Path::to_path_buf)
            && self.active_source.is_local()
        {
            self.edit_store(|store| store.push_recent_path(&dir));
        }
    }

    /// Toggles favorite status for `uri` in `Store` and atomically synchronizes catalog counts/rows.
    pub fn toggle_favorite(
        &mut self,
        uri: &MediaUri,
        plugins: &PluginController,
        current_uri: Option<&MediaUri>,
        current_local: Option<&Path>,
    ) -> bool {
        let added = self.edit_store(|store| store.toggle_favorite(uri));
        if self.filter == iris_core::catalog::MediaFilter::FavoritesOnly {
            self.rebuild_rows(plugins, current_uri, current_local);
        } else {
            self.sync_favorites_from_store();
            let fallback_uri = current_uri
                .is_none()
                .then(|| current_local.map(|p| MediaUri::Local(p.to_path_buf())))
                .flatten();
            self.sync_current_selection(current_uri.or(fallback_uri.as_ref()));
        }
        added
    }

    pub fn reset_progress(&mut self, uri: &MediaUri) -> std::io::Result<bool> {
        self.edit_store(|store| store.reset_progress(uri))
    }

    pub fn clear_progress(&mut self) -> std::io::Result<usize> {
        self.edit_store(Store::clear_progress)
    }

    pub fn clear_recent(&mut self) -> std::io::Result<()> {
        self.store.clear_recent()?;
        self.refresh_favorite_titles();
        Ok(())
    }

    pub fn observe_recent_clear(&mut self) {
        self.store.observe_recent_clear();
        self.refresh_favorite_titles();
    }

    pub fn remove_recent(&mut self, uri: &MediaUri) -> bool {
        self.edit_store(|store| store.remove_recent(uri))
    }

    pub fn prune_missing_local_records(&mut self) -> std::io::Result<usize> {
        self.edit_store(Store::prune_missing_local_records)
    }

    pub(crate) fn locations_mut(&mut self) -> &mut iris_core::bookmarks::LocationStore {
        &mut self.locations
    }

    pub fn resume_for_local(&self, resume_playback: bool, target: Option<&Path>) -> f64 {
        if resume_playback {
            target.map_or(0., |p| self.store.resume_path(p))
        } else {
            0.
        }
    }

    pub fn resume_for_uri(&self, resume_playback: bool, target: Option<&MediaUri>) -> f64 {
        if !resume_playback {
            return 0.;
        }
        match target {
            Some(MediaUri::Local(path)) => self.store.resume_path(path),
            Some(uri) => self.store.resume(uri),
            None => 0.,
        }
    }

    pub fn resume_for_remote(
        &self,
        resume_playback: bool,
        is_live: bool,
        kind: Kind,
        uri: &MediaUri,
    ) -> f64 {
        if resume_playback && !is_live && matches!(kind, Kind::Video | Kind::Audio) {
            self.store.resume(uri)
        } else {
            0.
        }
    }

    pub fn begin_host_annotation<P: SessionPort>(
        &self,
        plugins: &mut PluginController,
        player: &P,
        edit: Option<AnnotationEdit>,
    ) -> Result<Option<PendingHostAnnotation>, PluginBatchOutcome> {
        plugins.begin_host_annotation(player, &self.store, edit)
    }

    pub fn finish_host_annotation(
        &mut self,
        plugins: &mut PluginController,
        job_id: u64,
        saving: bool,
        result: Result<AnnotationSnapshot, ErrorCode>,
    ) -> (bool, PluginBatchOutcome) {
        self.edit_store(|store| plugins.finish_host_annotation(store, job_id, saving, result))
    }

    pub(crate) fn accept_shared_annotations(&mut self, snapshot: AnnotationSnapshot) -> bool {
        self.store
            .apply_annotation_snapshot(snapshot)
            .unwrap_or(false)
    }

    /// Called synchronously under records.lock. No disk I/O or view refresh
    /// until the importer releases the lock and broadcasts the store sync.
    pub fn retire_imported_edits(&mut self, files: &[PortableProfileFile]) {
        if files.contains(&PortableProfileFile::Records) {
            self.store.retire_replaced_records();
            self.jobs.flush.slot.clear();
        }
        if files.contains(&PortableProfileFile::Recent) {
            self.store.observe_recent_clear();
        }
    }

    pub(crate) fn copy_portable_profile(
        &mut self,
        candidate: &PortableImportCandidate,
        blocked: &[&'static str],
        retire_peer_edits: impl FnOnce(&[PortableProfileFile]),
    ) -> Result<PortableImportReport, PortableImportError> {
        let report =
            copy_portable_profile_in(candidate, blocked, &mut self.store, retire_peer_edits)?;
        if report.copied_files.contains(&PortableProfileFile::Records) {
            self.jobs.flush.slot.clear();
        }
        Ok(report)
    }

    /// Reloads imported bookmarks and queue, and updates views of the media
    /// data already adopted during the copy.
    pub(crate) fn reload_imported_stores(
        &mut self,
        dir: &Path,
        copied_files: &[PortableProfileFile],
        privacy_mode: bool,
    ) -> (bool, bool, bool) {
        let mut bookmarks_changed = false;
        let mut store_changed = false;
        let mut queue_changed = false;

        if copied_files.contains(&PortableProfileFile::Bookmarks) {
            let path = self
                .locations
                .persistence_path()
                .unwrap_or_else(|| dir.join(PortableProfileFile::Bookmarks.file_name()));
            self.locations = LocationStore::load_from(&path);
            bookmarks_changed = true;
        }

        if copied_files.iter().any(|f| {
            matches!(
                f,
                PortableProfileFile::Records
                    | PortableProfileFile::Recent
                    | PortableProfileFile::Annotations
            )
        }) {
            self.store
                .suppress_playback_progress(privacy_mode || self.current_media_private);
            self.invalidate_photo_filter();
            self.sync_favorites_from_store();
            self.refresh_favorite_titles();
            store_changed = true;
        }

        if copied_files.contains(&PortableProfileFile::Queue) {
            let path = self
                .queue_store
                .backing_path()
                .map(Path::to_owned)
                .unwrap_or_else(|| dir.join(PortableProfileFile::Queue.file_name()));
            let queue_store = QueueStore::load_from(&path);
            let loaded_queue = queue_store.to_play_queue();
            self.queue_store = queue_store;
            self.jobs.flush.queue_sync = None;
            if self.queue_before_privacy.is_some() {
                self.queue_before_privacy = Some((loaded_queue, Default::default()));
            } else {
                self.queue.replace(loaded_queue);
                self.reset_queue_context();
            }
            queue_changed = true;
        }

        (bookmarks_changed, store_changed, queue_changed)
    }
}
