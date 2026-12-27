//! Per-window photo filters operate on the accepted in-memory mark snapshot.
//! The original queue, media, and text search remain untouched.

use std::path::Path;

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

    pub(crate) fn queue_photos(&self) -> impl Iterator<Item = &MediaUri> {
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

    pub(crate) fn local_queue_photos(&self) -> impl Iterator<Item = &Path> {
        self.queue
            .items()
            .iter()
            .filter(|item| {
                item.kind == Kind::Photo && self.photo_filter.matches(&item.uri, &self.store)
            })
            .filter_map(|item| item.uri.as_local_path())
    }

    pub(crate) fn matching_queue_photos(&self) -> usize {
        self.local_queue_photos().count()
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
        if !self.photo_filter.active() || self.cache.photo_uris.is_empty() {
            return None;
        }
        let source = if self.filter == MediaFilter::FavoritesOnly {
            self.favorite_items.as_slice()
        } else {
            self.cache.sorted_source_items.as_slice()
        };
        let mut i = source.iter().position(|item| &item.uri == current)?;
        let slots = self.uri_slots();
        for _ in 1..source.len() {
            i = step_index(source.len(), i, dir, wrap)?;
            if let Some(photo) = slots.get(&source[i].uri).and_then(|s| s.photo_index) {
                return Some(photo);
            }
        }
        None
    }
}
