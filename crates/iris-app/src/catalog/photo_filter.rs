//! Per-window photo filters operate on the accepted in-memory mark snapshot.
//! The original queue, media, and text search remain untouched.

use std::cell::RefMut;
use std::path::Path;
use std::sync::{Arc, Weak};

use iris_core::catalog::{MediaFilter, QueueItem, step_index};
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
    key: Option<(u64, PhotoFilter, Option<u64>)>,
    selected: Arc<[bool]>,
    slots: Option<Vec<usize>>,
    local_count: usize,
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

    // Match annotations once per base row. A reorder changes the queue revision,
    // while moving the cursor alone does not change membership.
    fn queue_photos(&self) -> RefMut<'_, QueuePhotos> {
        let mut photos = self.cache.queue_photos.borrow_mut();
        let filter = self.photo_filter;
        let marks = filter.active().then(|| self.store.annotation_revision());
        let key = (self.queue.revision(), filter, marks);
        if photos.key != Some(key) {
            let mut local_count = 0;
            let selected: Arc<[bool]> = self
                .queue
                .items()
                .iter()
                .map(|item| {
                    let selected =
                        item.kind == Kind::Photo && filter.matches(&item.uri, &self.store);
                    local_count += usize::from(selected && item.uri.is_local());
                    selected
                })
                .collect();
            // The gallery iterates base rows. Navigation searches playback order
            // and must keep the same permutation even across a removal gap.
            let slots = selected.contains(&false).then(|| {
                let order = self.queue.shuffle_order();
                (0..selected.len())
                    .filter(|&i| selected[order.map_or(i, |p| p[i])])
                    .collect()
            });
            *photos = QueuePhotos {
                key: Some(key),
                selected,
                slots,
                local_count,
                uris: Weak::new(),
            };
        }
        photos
    }

    pub(crate) fn queue_photo_step(
        &self,
        uri: &MediaUri,
        dir: isize,
        wrap: bool,
    ) -> Option<&QueueItem> {
        let eligible = |item: &QueueItem| item.kind == Kind::Photo && &item.uri != uri;
        // An unfiltered dense queue usually needs only the adjacent item.
        // Probe at most the comparison depth of a binary search before paying
        // to index the whole queue. Reuse a built index until the next edit.
        if !self.photo_filter.active()
            && self.cache.queue_photos.borrow().key
                != Some((self.queue.revision(), self.photo_filter, None))
        {
            let mut walk = self.queue.walk_ordered(uri, dir, wrap, None);
            for _ in 0..(usize::BITS - self.queue.len().leading_zeros()) {
                let item = walk.next()?;
                if eligible(item) {
                    return Some(item);
                }
            }
        }
        self.queue
            .walk_ordered(uri, dir, wrap, self.queue_photos().slots.as_deref())
            .find(|item| eligible(item))
    }

    pub(crate) fn queue_photo_snapshot(&self) -> Arc<Vec<MediaUri>> {
        let mut photos = self.queue_photos();
        if let Some(uris) = photos.uris.upgrade() {
            return uris;
        }
        let uris = Arc::new(
            self.queue
                .items()
                .iter()
                .zip(photos.selected.iter())
                // Navigation may also open remote photos. The grid only displays local files and archive pages.
                .filter(|(item, show)| **show && (item.uri.is_local() || item.uri.is_archive()))
                .map(|(item, _)| item.uri.clone())
                .collect(),
        );
        photos.uris = Arc::downgrade(&uris);
        uris
    }

    pub(crate) fn local_queue_photo_count(&self) -> usize {
        self.queue_photos().local_count
    }

    pub(crate) fn local_queue_photos(&self) -> impl Iterator<Item = &Path> {
        let selected = Arc::clone(&self.queue_photos().selected);
        self.queue
            .items()
            .iter()
            .enumerate()
            .filter(move |(i, _)| selected[*i])
            .filter_map(|(_, item)| item.uri.as_local_path())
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
