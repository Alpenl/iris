//! Window-local undo/redo. Keep only one changed field and the original file
//! identity. The cursor moves on publication, never on a click or a failed save.

use std::collections::HashMap;
use std::mem::discriminant;

use iris_api::v2::ErrorCode;
use iris_base::net::http_client::HttpCancel;
use iris_core::catalog::MediaFilter;
use iris_core::library::{Kind, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_core::store::{AnnotationEdit, AnnotationSnapshot, PhotoMarkChange, Store};

use super::AppModel;
use crate::{
    PendingHostAnnotation, PhotoFilter, PhotoRatingFilter, PluginBatchOutcome, SessionPort,
    StepAction,
};

const HISTORY_LIMIT: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhotoHistoryAction {
    Undo,
    Redo,
}

#[derive(Clone)]
struct Entry {
    uri: MediaUri,
    change: PhotoMarkChange,
    conflicted: bool,
}

impl Entry {
    fn change_for(&self, action: Option<PhotoHistoryAction>) -> PhotoMarkChange {
        if action == Some(PhotoHistoryAction::Undo) {
            self.change.reversed()
        } else {
            self.change
        }
    }
}

struct Pending {
    job_id: u64,
    entry: Entry,
    replay: Option<PhotoHistoryAction>,
    saw_after: bool,
    cancel: HttpCancel,
    advance_from: Option<Advance>,
}

struct Advance {
    generation: u64,
    directory: u64,
    queue: bool,
    target: MediaUri,
}

#[derive(Default)]
pub(super) struct PhotoEdits {
    entries: Vec<Entry>,
    cursor: usize,
    pending: Option<Pending>,
    auto_advance: bool,
}

pub struct HostAnnotationCompletion {
    pub refresh: bool,
    pub outcome: PluginBatchOutcome,
    pub advance: Option<StepAction>,
    pub shared: Option<AnnotationSnapshot>,
}

impl PhotoEdits {
    /// A peer can change a mark and put it back before the next undo. The
    /// on-disk value check alone cannot detect that sequence. Latch conflicts
    /// only for the affected field, keeping the stale step until the user
    /// replays it so a single keypress never undoes an unrelated edit.
    pub(super) fn observe(&mut self, store: &Store) {
        if !store.annotations_available() {
            return;
        }
        let mut conflicts = HashMap::new();
        if let Some(pending) = &mut self.pending {
            let change = pending.entry.change_for(pending.replay);
            let uri = &pending.entry.uri;
            let mark = store.annotations(uri);
            // Disk refreshes and peer edits of other fields can see our own
            // publication before its UI receipt. Only before -> after is safe.
            if change.reversed().matches_before(mark) {
                pending.saw_after = true;
            } else if pending.saw_after || !change.matches_before(mark) {
                pending.entry.conflicted = true;
                pending.cancel.cancel();
            }
            conflicts.insert((uri, discriminant(&change)), pending.entry.conflicted);
        }
        // Only the entry nearest the cursor for each file and field describes
        // the current value. Earlier edits may have entirely different values.
        let (past, future) = self.entries.split_at_mut(self.cursor);
        for (entry, action) in past
            .iter_mut()
            .rev()
            .map(|e| (e, PhotoHistoryAction::Undo))
            .chain(future.iter_mut().map(|e| (e, PhotoHistoryAction::Redo)))
        {
            if entry.conflicted {
                continue;
            }
            let change = entry.change_for(Some(action));
            let uri = &entry.uri;
            entry.conflicted = *conflicts
                .entry((uri, discriminant(&change)))
                .or_insert_with(|| !change.matches_before(store.annotations(uri)));
        }
    }

    pub(super) fn cancel_advance(&mut self) {
        if let Some(edit) = &mut self.pending {
            edit.advance_from = None;
        }
    }

    fn next(&self, action: PhotoHistoryAction) -> Option<&Entry> {
        let index = match action {
            PhotoHistoryAction::Undo => self.cursor.checked_sub(1)?,
            PhotoHistoryAction::Redo => self.cursor,
        };
        self.entries.get(index)
    }

    fn commit(&mut self, entry: &Entry, action: Option<PhotoHistoryAction>) {
        match action {
            Some(PhotoHistoryAction::Undo) => self.cursor -= 1,
            Some(PhotoHistoryAction::Redo) => self.cursor += 1,
            None if entry.change != entry.change.reversed() => {
                self.entries.truncate(self.cursor);
                if self.entries.len() == HISTORY_LIMIT {
                    self.entries.remove(0);
                }
                self.entries.push(entry.clone());
                self.cursor = self.entries.len();
            }
            None => {}
        }
    }

    fn forget_conflict(&mut self, entry: &Entry) {
        let keep = |other: &Entry| {
            other.uri != entry.uri
                || discriminant(&other.change) != discriminant(&entry.change)
                // A fresh edit after an observed conflict can still be redone.
                || (entry.conflicted && !other.conflicted)
        };
        self.cursor = self.entries[..self.cursor]
            .iter()
            .filter(|item| keep(item))
            .count();
        self.entries.retain(keep);
    }
}

impl<S: SessionPort> AppModel<S> {
    pub fn can_cull_photos(&self) -> bool {
        self.can_access_photo_annotations()
            && self.playback.session().current().is_some()
            && self.catalog.store().annotations_available()
    }

    pub fn set_photo_filter(&mut self, filter: PhotoFilter) -> bool {
        if filter.active()
            && (!self.can_cull_photos()
                || self.has_media_load_pending()
                || (!self.catalog.active_source().is_local()
                    && !self.is_queue_active_for_current())
                || matches!(
                    filter.rating,
                    PhotoRatingFilter::Exact(0 | 6..) | PhotoRatingFilter::AtLeast(0 | 6..)
                ))
        {
            return false;
        }
        self.photo_edits.cancel_advance();
        let current = self.playback.session().current_media_uri();
        self.catalog.set_photo_filter(filter, current.as_ref());
        true
    }

    pub fn can_sort_gallery_by(&self, by: SortBy) -> bool {
        let Some(source) = self.catalog.visible_source() else {
            return false;
        };
        if self.photo_queue_active() || !(source.is_local() || source.is_archive()) {
            return false;
        }
        by != SortBy::DateTaken
            || (source.is_local()
                && self.catalog.local_dir().folder().is_some()
                && self.catalog.counts().photo > 0
                && matches!(self.catalog.filter(), MediaFilter::All | MediaFilter::Photo))
    }

    /// Gallery sorting changes the same local directory preference as Files.
    /// A queue owns its order and must never be reordered by a folder control.
    pub fn set_gallery_sort(
        &mut self,
        by: SortBy,
        order: SortOrder,
    ) -> Option<crate::WorkbenchDomainChanges> {
        if !self.can_sort_gallery_by(by) || self.catalog.active_sort() == Some((by, order)) {
            return None;
        }
        self.photo_edits.cancel_advance();
        let player = self.playback.session();
        let uri = player.current_media_uri();
        self.catalog
            .set_sort(by, order, &self.plugins, uri.as_ref(), player.current());
        Some(self.workbench.set_sort_preference(by, order))
    }

    pub fn matching_photo_count(&self) -> usize {
        if !self.can_cull_photos() {
            return 0;
        }
        self.iter_filtered_local_photos().count()
    }

    pub fn photo_auto_advance(&self) -> bool {
        self.photo_edits.auto_advance && self.can_cull_photos()
    }

    pub fn set_photo_auto_advance(&mut self, enabled: bool) {
        self.photo_edits.auto_advance = enabled && self.can_cull_photos();
        self.photo_edits.cancel_advance();
    }

    pub fn can_replay_photo_edit(&self, action: PhotoHistoryAction) -> bool {
        self.can_cull_photos()
            && !self.has_media_load_pending()
            && self.playback.session().is_loaded()
            && !self.playback.session().is_failed()
            && self.photo_edits.pending.is_none()
            && self.photo_edits.next(action).is_some()
    }

    pub fn begin_photo_history(
        &mut self,
        action: PhotoHistoryAction,
    ) -> Result<Option<PendingHostAnnotation>, PluginBatchOutcome> {
        if !self.can_replay_photo_edit(action) {
            return Ok(None);
        }
        let Some(entry) = self.photo_edits.next(action).cloned() else {
            return Ok(None);
        };
        if entry.conflicted {
            self.photo_edits.forget_conflict(&entry);
            return Err(self.photo_mark_conflict());
        }
        let change = entry.change_for(Some(action));
        // Reuse the same permission, ledger, cancellation and busy checks.
        // Only previously accepted local edits can supply the target URI.
        let Some(mut job) = self.begin_host_annotation(Some(AnnotationEdit::Photo(change)))? else {
            return Ok(None);
        };
        job.uri = entry.uri.clone();
        self.photo_edits.pending = Some(Pending {
            job_id: job.job_id,
            entry,
            replay: Some(action),
            saw_after: false,
            cancel: job.cancel.clone(),
            advance_from: None,
        });
        Ok(Some(job))
    }

    fn photo_mark_conflict(&self) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        out.push_toast(
            self.plugins.locale().pick(
                "照片标记已在别处更改，已跳过此操作",
                "Photo mark changed elsewhere. Skipped this edit.",
            ),
            false,
        );
        out
    }

    pub(super) fn guard_local_photo_edit(&mut self, job: &mut PendingHostAnnotation) {
        if self.playback.session().kind() != Some(Kind::Photo) || job.uri.as_local_path().is_none()
        {
            return;
        }
        let saved = self.catalog.store().annotations(&job.uri);
        let change = match &job.edit {
            Some(AnnotationEdit::Rating { rating }) => PhotoMarkChange::Rating {
                before: saved.map_or(0, |v| v.rating),
                after: *rating,
            },
            Some(AnnotationEdit::Color { color }) => PhotoMarkChange::Color {
                before: saved.and_then(|v| v.color),
                after: *color,
            },
            Some(AnnotationEdit::Rejected { rejected }) => PhotoMarkChange::Rejected {
                before: saved.is_some_and(|v| v.rejected),
                after: *rejected,
            },
            _ => return,
        };
        // A delayed save must not open a different photo after a queue reorder
        // or a change to the filtered set in another window.
        let advance_from = if self.photo_auto_advance()
            && matches!(change, PhotoMarkChange::Rating { after: 1..=5, .. })
            && let Some(StepAction::OpenMediaUri { uri: target, .. }) = self.photo_step_target(1)
        {
            Some(Advance {
                generation: self.playback.load_generation(),
                directory: self.catalog.dir_generation(),
                queue: self.is_queue_active_for_current(),
                target,
            })
        } else {
            None
        };
        job.edit = Some(AnnotationEdit::Photo(change));
        self.photo_edits.pending = Some(Pending {
            job_id: job.job_id,
            entry: Entry {
                uri: job.uri.clone(),
                change,
                conflicted: false,
            },
            replay: None,
            saw_after: false,
            cancel: job.cancel.clone(),
            advance_from,
        });
    }

    /// Portable import replaces the profile for every window, including idle
    /// windows. Accept its locked revision before the normal store refresh
    /// rebuilds views, even if a later background read has taken the lock.
    pub fn adopt_imported_annotations(&mut self, importer: &Self) {
        if let Some(snapshot) = AnnotationSnapshot::from_store(importer.catalog.store())
            && self.catalog.accept_shared_annotations(snapshot)
        {
            self.photo_edits.observe(self.catalog.store());
        }
    }

    /// Apply an immutable, already-accounted snapshot. Never reopen the store
    /// on a sibling window's UI thread or copy another window's undo history.
    pub fn accept_shared_photo_annotations(&mut self, snapshot: AnnotationSnapshot) -> bool {
        if !self.can_access_photo_annotations()
            || self.playback.session().current().is_none()
            || !self.catalog.accept_shared_annotations(snapshot)
        {
            return false;
        }
        self.photo_edits.observe(self.catalog.store());
        if self.catalog.invalidate_photo_filter() {
            self.rebuild_directory_rows();
        }
        true
    }

    pub fn finish_host_annotation(
        &mut self,
        job_id: u64,
        saving: bool,
        result: Result<AnnotationSnapshot, ErrorCode>,
    ) -> HostAnnotationCompletion {
        let pending = if self
            .photo_edits
            .pending
            .as_ref()
            .is_some_and(|edit| edit.job_id == job_id)
        {
            self.photo_edits
                .pending
                .take()
                .filter(|edit| edit.entry.conflicted || !edit.cancel.is_cancelled())
        } else {
            None
        };
        let replay = pending.as_ref().and_then(|p| p.replay);
        let rejection = pending.as_ref().and_then(|p| match p.entry.change {
            PhotoMarkChange::Rejected { after, .. } => Some(after),
            _ => None,
        });
        let mut shared = pending.as_ref().and_then(|_| result.as_ref().ok().cloned());
        let conflict = matches!(result, Err(ErrorCode::StaleHandle));
        let (mut refresh, mut outcome) = self.catalog.finish_host_annotation(
            &mut self.plugins,
            job_id,
            saving && replay.is_none() && rejection.is_none(),
            result,
        );
        // Move the cursor before reconciling the installed snapshot. Otherwise
        // observing our own write would invalidate the previous edit.
        if let Some(edit) = &pending {
            let store = self.catalog.store();
            let superseded = shared.is_some()
                && store.annotations_available()
                && !edit
                    .entry
                    .change_for(replay)
                    .reversed()
                    .matches_before(store.annotations(&edit.entry.uri));
            if edit.entry.conflicted || superseded {
                // A newer snapshot may already have replaced the successful
                // result while its receipt was queued. Do not announce it.
                shared = None;
                refresh = true;
                outcome.effects = self.photo_mark_conflict().effects;
                self.photo_edits.forget_conflict(&edit.entry);
            } else if shared.is_some() {
                self.photo_edits.commit(&edit.entry, replay);
            } else if conflict {
                self.photo_edits.forget_conflict(&edit.entry);
            }
        }
        self.reconcile_plugin_outcome(&mut outcome);
        let mut advance = None;
        if let Some(pending) = pending.filter(|_| shared.is_some()) {
            if self.can_access_photo_annotations() {
                let loc = self.plugins.locale();
                let message = match (replay, rejection) {
                    (Some(PhotoHistoryAction::Undo), _) => {
                        Some(loc.pick("已撤销标记", "Undid mark"))
                    }
                    (Some(PhotoHistoryAction::Redo), _) => {
                        Some(loc.pick("已重做标记", "Redid mark"))
                    }
                    (None, Some(true)) => {
                        Some(loc.pick("已标记淘汰，原图保留", "Rejected. Original kept"))
                    }
                    (None, Some(false)) => Some(loc.pick("已取消淘汰", "Rejection removed")),
                    (None, None) => None,
                };
                if let Some(message) = message {
                    outcome.push_toast(
                        format!("{message} · {}", pending.entry.uri.display_name()),
                        false,
                    );
                }
            }
            if let Some(from) = pending.advance_from
                && self.photo_auto_advance()
                && !self.has_media_load_pending()
                && self.playback.load_generation() == from.generation
                && self.catalog.dir_generation() == from.directory
                && self.is_queue_active_for_current() == from.queue
                && self.playback.session().current_media_uri().as_ref() == Some(&pending.entry.uri)
            {
                advance = self.photo_step_target(1).filter(|step| {
                    matches!(step, StepAction::OpenMediaUri { uri, .. } if uri == &from.target)
                });
            }
        }
        HostAnnotationCompletion {
            refresh,
            outcome,
            advance,
            shared,
        }
    }
}
