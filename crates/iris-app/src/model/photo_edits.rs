//! Window-local undo/redo. Keep only one changed field and the original file
//! identity. The cursor moves on publication, never on a click or a failed save.

use iris_api::v2::ErrorCode;
use iris_base::net::http_client::HttpCancel;
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::store::{AnnotationEdit, AnnotationSnapshot, PhotoMarkChange};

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
}

struct Pending {
    entry: Entry,
    replay: Option<PhotoHistoryAction>,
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

    fn commit(&mut self, entry: Entry, action: Option<PhotoHistoryAction>) {
        match action {
            Some(PhotoHistoryAction::Undo) => self.cursor -= 1,
            Some(PhotoHistoryAction::Redo) => self.cursor += 1,
            None if entry.change != entry.change.reversed() => {
                self.entries.truncate(self.cursor);
                if self.entries.len() == HISTORY_LIMIT {
                    self.entries.remove(0);
                }
                self.entries.push(entry);
                self.cursor = self.entries.len();
            }
            None => {}
        }
    }

    fn forget_conflict(&mut self, entry: &Entry) {
        let keep = |other: &Entry| {
            other.uri != entry.uri
                || std::mem::discriminant(&other.change) != std::mem::discriminant(&entry.change)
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

    pub fn matching_photo_count(&self) -> usize {
        if !self.can_cull_photos() {
            return 0;
        }
        if self.is_queue_active_for_current() {
            self.catalog.matching_queue_photos()
        } else {
            self.catalog.photo_paths().len()
        }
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
            && self.playback.session().state().loaded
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
        let change = match action {
            PhotoHistoryAction::Undo => entry.change.reversed(),
            PhotoHistoryAction::Redo => entry.change,
        };
        // Reuse the same permission, ledger, cancellation and busy checks.
        // Only previously accepted local edits can supply the target URI.
        let Some(mut job) = self.begin_host_annotation(Some(AnnotationEdit::Photo(change)))? else {
            return Ok(None);
        };
        job.1 = entry.uri.clone();
        self.photo_edits.pending = Some(Pending {
            entry,
            replay: Some(action),
            cancel: job.3.clone(),
            advance_from: None,
        });
        Ok(Some(job))
    }

    pub(super) fn guard_local_photo_edit(&mut self, job: &mut PendingHostAnnotation) {
        let (_, uri, edit, cancel, _) = job;
        if self.playback.session().kind() != Some(Kind::Photo) || uri.as_local_path().is_none() {
            return;
        }
        let saved = self.catalog.store().annotations(uri);
        let change = match edit {
            Some(AnnotationEdit::Rating { rating }) => PhotoMarkChange::Rating {
                before: saved.map_or(0, |v| v.rating),
                after: *rating,
            },
            Some(AnnotationEdit::Color { color }) => PhotoMarkChange::Color {
                before: saved.and_then(|v| v.color),
                after: *color,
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
        *edit = Some(AnnotationEdit::Photo(change));
        self.photo_edits.pending = Some(Pending {
            entry: Entry {
                uri: uri.clone(),
                change,
            },
            replay: None,
            cancel: cancel.clone(),
            advance_from,
        });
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
        if self.catalog.invalidate_photo_filter() {
            self.rebuild_directory_rows();
        }
        true
    }

    pub fn finish_host_annotation(
        &mut self,
        saving: bool,
        result: Result<AnnotationSnapshot, ErrorCode>,
    ) -> HostAnnotationCompletion {
        let pending = self
            .photo_edits
            .pending
            .take()
            .filter(|edit| !edit.cancel.is_cancelled());
        let replay = pending.as_ref().and_then(|p| p.replay);
        let shared = pending.as_ref().and_then(|_| result.as_ref().ok().cloned());
        let conflict = matches!(result, Err(ErrorCode::StaleHandle));
        let (refresh, mut outcome) = self.catalog.finish_host_annotation(
            &mut self.plugins,
            saving && replay.is_none(),
            result,
        );
        self.reconcile_plugin_outcome(&mut outcome);
        let mut advance = None;
        if let Some(pending) = pending {
            if shared.is_some() {
                if let Some(action) = replay
                    && self.can_access_photo_annotations()
                {
                    let loc = self.plugins.locale();
                    let message = match action {
                        PhotoHistoryAction::Undo => loc.pick("已撤销标记", "Undid mark"),
                        PhotoHistoryAction::Redo => loc.pick("已重做标记", "Redid mark"),
                    };
                    outcome.push_toast(
                        format!("{message} · {}", pending.entry.uri.display_name()),
                        false,
                    );
                }
                if let Some(from) = pending.advance_from
                    && self.photo_auto_advance()
                    && !self.has_media_load_pending()
                    && self.playback.load_generation() == from.generation
                    && self.catalog.dir_generation() == from.directory
                    && self.is_queue_active_for_current() == from.queue
                    && self.playback.session().current_media_uri().as_ref()
                        == Some(&pending.entry.uri)
                    && pending
                        .entry
                        .change
                        .reversed()
                        .matches_before(self.catalog.store().annotations(&pending.entry.uri))
                {
                    advance = self.photo_step_target(1).filter(|step| {
                        matches!(step, StepAction::OpenMediaUri { uri, .. } if uri == &from.target)
                    });
                }
                self.photo_edits.commit(pending.entry, replay);
            } else if conflict {
                self.photo_edits.forget_conflict(&pending.entry);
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
