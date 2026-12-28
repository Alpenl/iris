//! Per-window photo filters operate on the accepted in-memory mark snapshot.
//! The original queue, media, and text search remain untouched.

use std::path::Path;
use std::sync::{Arc, Weak};

use iris_core::catalog::{MediaFilter, step_index};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::store::{ColorLabel, Store};

use super::CatalogController;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhotoRatingFilter {
    #[default]
    Any,
    Unrated,
    Exact(u8),
    AtLeast(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhotoColorFilter {
    #[default]
    Any,
    Unlabelled,
    Label(ColorLabel),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhotoFilter {
    pub rating: PhotoRatingFilter,
    pub color: PhotoColorFilter,
    pub hide_rejected: bool,
}

impl PhotoFilter {
    pub fn active(self) -> bool {
        self != Self::default()
    }

    pub(super) fn matches(self, uri: &MediaUri, store: &Store) -> bool {
        if !self.active() {
            return true;
        }
        if !store.annotations_available()
            || uri.as_local_path().is_none()
            || !uri.may_share_identity()
        {
            return false;
        }
        let mark = store.annotations(uri);
        if self.hide_rejected && mark.is_some_and(|m| m.rejected) {
            return false;
        }
        let rating = mark.map_or(0, |m| m.rating);
        let color = mark.and_then(|m| m.color);
        let rating_matches = match self.rating {
            PhotoRatingFilter::Any => true,
            PhotoRatingFilter::Unrated => rating == 0,
            PhotoRatingFilter::Exact(stars) => rating == stars,
            PhotoRatingFilter::AtLeast(stars) => rating >= stars,
        };
        rating_matches
            && match self.color {
                PhotoColorFilter::Any => true,
                PhotoColorFilter::Unlabelled => color.is_none(),
                PhotoColorFilter::Label(label) => color == Some(label),
            }
    }
}

// The gallery and slideshow own the snapshot. A closed view must not keep
// paths from a previous queue (including private photos) alive.
#[derive(Default)]
pub(super) struct QueuePhotos {
    revision: u64,
    filter: PhotoFilter,
    marks: Option<u64>,
    uris: Weak<Vec<MediaUri>>,
}

impl CatalogController {
    pub fn photo_filter(&self) -> PhotoFilter {
        self.photo_filter
    }

    pub(crate) fn set_photo_filter(&mut self, filter: PhotoFilter, current: Option<&MediaUri>) {
        if self.photo_filter == filter {
            return;
        }
        if filter.active()
            && self.active_source.is_local()
            && matches!(self.filter, MediaFilter::Audio | MediaFilter::Video)
        {
            self.filter = MediaFilter::Photo;
        }
        self.photo_filter = filter;
        self.filter_rows(current);
    }

    pub(crate) fn invalidate_photo_filter(&mut self) -> bool {
        if self.photo_filter.active() {
            self.cache.built_rows_key = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn has_other_queue_photo(&self, current: &MediaUri) -> bool {
        self.queue.items().iter().any(|item| {
            item.kind == Kind::Photo
                && &item.uri != current
                && self.photo_filter.matches(&item.uri, &self.store)
        })
    }

    fn queue_photos(&self) -> impl Iterator<Item = &MediaUri> {
        self.queue
            .items()
            .iter()
            .filter(|item| {
                item.kind == Kind::Photo
                    && (item.uri.as_local_path().is_some() || item.uri.is_archive())
                    && self.photo_filter.matches(&item.uri, &self.store)
            })
            .map(|item| &item.uri)
    }

    pub(crate) fn queue_photo_snapshot(&self) -> Arc<Vec<MediaUri>> {
        let mut snapshot = self.cache.queue_photos.borrow_mut();
        let revision = self.queue.revision();
        let filter = self.photo_filter;
        let marks = filter.active().then(|| self.store.annotation_revision());
        if snapshot.revision == revision
            && snapshot.filter == filter
            && snapshot.marks == marks
            && let Some(uris) = snapshot.uris.upgrade()
        {
            return uris;
        }
        let uris = Arc::new(self.queue_photos().cloned().collect());
        *snapshot = QueuePhotos {
            revision,
            filter,
            marks,
            uris: Arc::downgrade(&uris),
        };
        uris
    }

    pub(crate) fn local_queue_photos(&self) -> impl Iterator<Item = &Path> {
        self.queue_photos().filter_map(MediaUri::as_local_path)
    }

    /// An edited or newly excluded current photo still anchors both directions
    /// in the original sort order. Membership follows the filtered rows, so text
    /// search, favorites and the user's current sort all remain in force.
    pub(super) fn step_from_excluded_photo(
        &self,
        current: &MediaUri,
        dir: isize,
        wrap: bool,
    ) -> Option<usize> {
        let len = self.photos_from(0).len();
        if !self.photo_filter.active() || len == 0 {
            return None;
        }
        let gap = self.source_gap(current)?;
        step_index(len, gap.photo, dir.min(0), wrap)
    }
}
