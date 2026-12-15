//! One EXIF pass per local source revision and date-sort direction. Only a
//! permutation crosses back to the window, never dates or a second catalog.

use std::path::PathBuf;
use std::sync::Arc;

use iris_base::rt::CancelToken;
use iris_core::catalog::CatalogItem;
use iris_core::library::{self, Kind, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_core::photo::{FileVersion, probe_capture_time};

use super::{BuiltSourceBase, CatalogController};

#[derive(Default)]
pub(super) enum CaptureSort {
    #[default]
    Idle,
    Running(Arc<CancelToken>),
    Ready,
}

impl Drop for CaptureSort {
    fn drop(&mut self) {
        if let Self::Running(cancel) = self {
            cancel.cancel();
        }
    }
}

pub struct CaptureSortJob {
    cancel: Arc<CancelToken>,
    folder: PathBuf,
    order: SortOrder,
    media_count: usize,
    photos: Vec<(usize, PathBuf)>,
}

pub struct CompletedCaptureSort {
    cancel: Arc<CancelToken>,
    destinations: Vec<usize>,
}

impl CaptureSortJob {
    /// Run off the UI thread. Only one header and file handle are live at a time.
    pub fn run(self) -> CompletedCaptureSort {
        let cancel = self.cancel;
        let mut dated = Vec::new();
        if !cancel.is_cancelled() && !library::is_slow_network_path(&self.folder) {
            for (index, path) in self.photos {
                if cancel.is_cancelled() {
                    break;
                }
                // Multi-file drops can include files outside the browsed folder.
                if path.parent() == Some(self.folder.as_path())
                    && let Some((time, version)) = probe_capture_time(&path, &cancel)
                {
                    dated.push((time, index, path, version));
                }
            }
        }
        // An early file could have been replaced while later ones were read.
        dated.retain(|(_, _, path, version)| {
            !cancel.is_cancelled() && FileVersion::read(path).as_ref() == Some(version)
        });
        if dated.is_empty() {
            return CompletedCaptureSort {
                cancel,
                destinations: Vec::new(),
            };
        }
        // Stable ties in both directions. Undated media keep natural order *after*
        // the dated block, including when newest is first.
        dated.sort_by(|a, b| match self.order {
            SortOrder::Asc => a.0.cmp(&b.0),
            SortOrder::Desc => b.0.cmp(&a.0),
        });
        let mut destinations = vec![usize::MAX; self.media_count];
        let mut next = dated.len();
        for (target, (_, source, _, _)) in dated.into_iter().enumerate() {
            destinations[source] = target;
        }
        for target in &mut destinations {
            if *target == usize::MAX {
                *target = next;
                next += 1;
            }
        }
        CompletedCaptureSort {
            cancel,
            destinations,
        }
    }
}

impl CatalogController {
    pub(crate) fn begin_capture_sort(&mut self) -> Option<CaptureSortJob> {
        if self.active_sort() != Some((SortBy::DateTaken, self.sort_order))
            || !matches!(self.capture_sort, CaptureSort::Idle)
            || self.built_source_base != Some(BuiltSourceBase::Local(self.local_source_rev))
            || self.counts.photo == 0
        {
            return None;
        }
        let folder = self.local_dir.folder()?.to_owned();
        let start = self
            .sorted_source_items
            .partition_point(CatalogItem::is_folder);
        let media = &self.sorted_source_items[start..];
        let photos = media
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                if item.media_kind() != Some(Kind::Photo) {
                    return None;
                }
                Some((i, item.uri.as_local_path()?.to_owned()))
            })
            .collect();
        let cancel = Arc::new(CancelToken::new());
        self.capture_sort = CaptureSort::Running(cancel.clone());
        Some(CaptureSortJob {
            cancel,
            folder,
            order: self.sort_order,
            media_count: media.len(),
            photos,
        })
    }

    /// Same-folder flips may bump the navigation generation while retaining
    /// the very same source. Only changes to the source, sort or privacy
    /// invalidate this window's ticket.
    pub(crate) fn finish_capture_sort(
        &mut self,
        completed: CompletedCaptureSort,
        current: Option<&MediaUri>,
    ) -> bool {
        let CaptureSort::Running(cancel) = &self.capture_sort else {
            return false;
        };
        if !self.active_source.is_local() || !Arc::ptr_eq(cancel, &completed.cancel) {
            return false;
        }
        self.capture_sort = CaptureSort::Ready;
        let mut destinations = completed.destinations;
        let start = self.sorted_source_items.len() - destinations.len();
        let source = Arc::make_mut(&mut self.sorted_source_items);
        let media = &mut source[start..];
        let mut changed = false;
        // Each swap puts one row in its final slot. Preserve the original
        // LocalDirectory snapshot used by same-folder opens and explicit queues.
        for i in 0..destinations.len() {
            while destinations[i] != i {
                let j = destinations[i];
                media.swap(i, j);
                destinations.swap(i, j);
                changed = true;
            }
        }
        if changed {
            self.catalog_shuffle_plan.clear();
            self.filter_rows(current);
        }
        changed
    }

    pub(crate) fn invalidate_capture_sort(&mut self) -> bool {
        if matches!(self.capture_sort, CaptureSort::Idle) {
            return false;
        }
        self.capture_sort = CaptureSort::Idle;
        self.built_source_key = None;
        true
    }
}
