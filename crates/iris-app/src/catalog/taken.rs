//! One EXIF pass per local source revision and date-sort direction. Only a
//! permutation crosses back to the window, never dates or a second catalog.

use std::path::PathBuf;
use std::sync::Arc;

use iris_base::rt::CancelToken;
use iris_core::catalog::CatalogItem;
use iris_core::library::{self, Kind, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_core::photo::{CaptureTime, probe_capture_time_with_buf};

use super::{BuiltSourceBase, CatalogController};

#[derive(Default)]
pub(super) struct CaptureSortTracker {
    next_gen: u64,
    state: CaptureSort,
}

impl CaptureSortTracker {
    pub(super) fn reset(&mut self) -> bool {
        if matches!(self.state, CaptureSort::Idle) {
            return false;
        }
        self.state = CaptureSort::Idle;
        true
    }
}

#[derive(Default)]
enum CaptureSort {
    #[default]
    Idle,
    Running {
        generation: u64,
        cancel: Arc<CancelToken>,
    },
    Ready,
}

impl Drop for CaptureSort {
    fn drop(&mut self) {
        if let Self::Running { cancel, .. } = self {
            cancel.cancel();
        }
    }
}

pub struct CaptureSortJob {
    generation: u64,
    cancel: Arc<CancelToken>,
    folder: PathBuf,
    order: SortOrder,
    media_count: usize,
    photos: Vec<(usize, PathBuf)>,
}

pub struct CompletedCaptureSort {
    generation: u64,
    destinations: Vec<usize>,
}

impl CaptureSortJob {
    /// Run off the UI thread. Only one 32 KiB header buffer and file handle are live at a time.
    pub fn run(self) -> CompletedCaptureSort {
        let generation = self.generation;
        let cancel = self.cancel;
        let mut dated: Vec<(CaptureTime, usize)> = Vec::new();
        if !self.photos.is_empty()
            && !cancel.is_cancelled()
            && !library::is_slow_network_path(&self.folder)
        {
            let mut scratch = Vec::with_capacity(32 << 10);
            for (index, path) in self.photos {
                if cancel.is_cancelled() {
                    break;
                }
                // Multi-file drops can include files outside the browsed folder.
                // `probe_capture_time_with_buf` rejects symlinks via `symlink_metadata`, so any
                // matching regular file shares `self.folder`'s mount and skips per-file mount stats.
                if path.parent() == Some(self.folder.as_path())
                    && let Some((time, _version)) =
                        probe_capture_time_with_buf(&path, &cancel, &mut scratch, true)
                {
                    dated.push((time, index));
                }
            }
        }
        if cancel.is_cancelled() || dated.is_empty() {
            return CompletedCaptureSort {
                generation,
                destinations: Vec::new(),
            };
        }
        // Stable ties in both directions (preserving natural index order). Undated media keep
        // natural order *after* the dated block, including when newest is first.
        dated.sort_unstable_by(|a, b| {
            let ord = match self.order {
                SortOrder::Asc => a.0.cmp(&b.0),
                SortOrder::Desc => b.0.cmp(&a.0),
            };
            ord.then_with(|| a.1.cmp(&b.1))
        });
        let mut destinations = vec![usize::MAX; self.media_count];
        let mut next = dated.len();
        for (target, (_, source)) in dated.into_iter().enumerate() {
            destinations[source] = target;
        }
        for target in &mut destinations {
            if *target == usize::MAX {
                *target = next;
                next += 1;
            }
        }
        CompletedCaptureSort {
            generation,
            destinations,
        }
    }
}

impl CatalogController {
    pub(crate) fn begin_capture_sort(&mut self) -> Option<CaptureSortJob> {
        if self.active_sort() != Some((SortBy::DateTaken, self.sort_order))
            || !matches!(self.jobs.capture_sort.state, CaptureSort::Idle)
            || self.cache.built_source_base
                != Some(BuiltSourceBase::Local(self.cache.local_source_rev))
            || self.cache.counts.photo == 0
        {
            return None;
        }
        let folder = self.local_dir.folder()?.to_owned();
        let start = self
            .cache
            .sorted_source_items
            .partition_point(CatalogItem::is_folder);
        let media = &self.cache.sorted_source_items[start..];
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
        self.jobs.capture_sort.next_gen = self.jobs.capture_sort.next_gen.wrapping_add(1);
        let generation = self.jobs.capture_sort.next_gen;
        let cancel = Arc::new(CancelToken::new());
        self.jobs.capture_sort.state = CaptureSort::Running {
            generation,
            cancel: cancel.clone(),
        };
        Some(CaptureSortJob {
            generation,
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
        let CaptureSort::Running { generation, .. } = &self.jobs.capture_sort.state else {
            return false;
        };
        if *generation != completed.generation {
            return false;
        }
        if !self.active_source.is_local() {
            self.jobs.capture_sort.state = CaptureSort::Idle;
            return false;
        }
        self.jobs.capture_sort.state = CaptureSort::Ready;
        let mut destinations = completed.destinations;
        if destinations.is_empty() || destinations.iter().enumerate().all(|(i, &d)| i == d) {
            return false;
        }
        let start = self.cache.sorted_source_items.len() - destinations.len();
        let source = Arc::make_mut(&mut self.cache.sorted_source_items);
        let media = &mut source[start..];
        // Each swap puts one row in its final slot. Preserve the original
        // LocalDirectory snapshot used by same-folder opens and explicit queues.
        for i in 0..destinations.len() {
            while destinations[i] != i {
                let j = destinations[i];
                media.swap(i, j);
                destinations.swap(i, j);
            }
        }
        self.catalog_shuffle.clear();
        self.filter_rows(current);
        true
    }

    pub(crate) fn invalidate_capture_sort(&mut self) -> bool {
        if !self.jobs.capture_sort.reset() {
            return false;
        }
        self.cache.built_source_key = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use iris_base::rt::CancelToken;
    use iris_core::library::SortOrder;

    use super::CaptureSortJob;

    struct TempTakenDir(PathBuf);

    impl TempTakenDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("iris-taken-{label}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp taken dir");
            Self(dir)
        }
    }

    impl Drop for TempTakenDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_exif_jpeg(path: &Path, date: &[u8; 19], pad_bytes: usize) {
        let mut bytes = b"\xff\xd8\xff\xe1\0\x48Exif\0\0II*\0\x08\0\0\0".to_vec();
        bytes.extend(b"\x01\0\x69\x87\x04\0\x01\0\0\0\x1a\0\0\0\0\0\0\0");
        bytes.extend(b"\x01\0\x03\x90\x02\0\x14\0\0\0\x2c\0\0\0\0\0\0\0");
        bytes.extend(date);
        bytes.extend([0]);
        bytes.extend(std::iter::repeat_n(0xAAu8, pad_bytes));
        bytes.extend([0xff, 0xd9]);
        std::fs::write(path, bytes).unwrap();
    }

    fn write_exif_png_with_iccp(path: &Path, date: &[u8; 19]) {
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend(b"\x01\0\x69\x87\x04\0\x01\0\0\0\x1a\0\0\0\0\0\0\0");
        tiff.extend(b"\x01\0\x03\x90\x02\0\x14\0\0\0\x2c\0\0\0\0\0\0\0");
        tiff.extend(date);
        tiff.push(0);

        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut push_chunk = |kind: &[u8; 4], body: &[u8]| {
            png.extend((body.len() as u32).to_be_bytes());
            png.extend(kind);
            png.extend(body);
            png.extend([0u8; 4]);
        };
        let mut ihdr = Vec::new();
        ihdr.extend(16u32.to_be_bytes());
        ihdr.extend(16u32.to_be_bytes());
        ihdr.extend([8, 2, 0, 0, 0]);
        push_chunk(b"IHDR", &ihdr);
        // Deliberately bogus compressed iCCP payload: CaptureTimeOnly skips iCCP inflation.
        push_chunk(b"iCCP", b"sRGB\0\0not-valid-zlib-bytes");
        push_chunk(b"eXIf", &tiff);
        push_chunk(b"IEND", &[]);
        std::fs::write(path, png).unwrap();
    }

    #[test]
    fn capture_sort_job_reuses_scratch_respects_ties_external_files_and_cancellation() {
        let dir = TempTakenDir::new("fast-path");
        let outside = TempTakenDir::new("outside");

        let p0_undated = dir.0.join("00_undated.jpg");
        std::fs::write(&p0_undated, b"\xff\xd8\xff\xd9").unwrap();
        let p1_tie_a = dir.0.join("01_tie_a.jpg");
        write_exif_jpeg(&p1_tie_a, b"2024:06:15 10:00:00", 8192);
        let p2_png = dir.0.join("02_newest.png");
        write_exif_png_with_iccp(&p2_png, b"2025:01:01 00:00:00");
        let p3_tie_b = dir.0.join("03_tie_b.jpg");
        write_exif_jpeg(&p3_tie_b, b"2024:06:15 10:00:00", 0);
        let p4_outside = outside.0.join("04_outside.jpg");
        write_exif_jpeg(&p4_outside, b"2020:01:01 00:00:00", 0);
        // Index 4 is a non-photo video slot; index 5 is outside the folder and ignored.
        let photos = vec![
            (0, p0_undated),
            (1, p1_tie_a),
            (2, p2_png),
            (3, p3_tie_b),
            (5, p4_outside),
        ];

        // Desc: newest first (2), then stable tie (1, 3), then undated/non-photo/outside (0, 4, 5).
        let desc = CaptureSortJob {
            generation: 1,
            cancel: Arc::new(CancelToken::new()),
            folder: dir.0.clone(),
            order: SortOrder::Desc,
            media_count: 6,
            photos: photos.clone(),
        }
        .run();
        assert_eq!(desc.destinations, vec![3, 1, 0, 2, 4, 5]);

        // Asc: earliest tie first in natural order (1, 3), then newest (2), then undated (0, 4, 5).
        let asc = CaptureSortJob {
            generation: 2,
            cancel: Arc::new(CancelToken::new()),
            folder: dir.0.clone(),
            order: SortOrder::Asc,
            media_count: 6,
            photos: photos.clone(),
        }
        .run();
        assert_eq!(asc.destinations, vec![3, 0, 2, 1, 4, 5]);

        // Pre-cancelled token short-circuits and returns empty destinations.
        let cancelled = Arc::new(CancelToken::new());
        cancelled.cancel();
        let aborted = CaptureSortJob {
            generation: 3,
            cancel: cancelled,
            folder: dir.0.clone(),
            order: SortOrder::Asc,
            media_count: 6,
            photos,
        }
        .run();
        assert!(aborted.destinations.is_empty());

        // Slow network path skips probing altogether.
        let slow = CaptureSortJob {
            generation: 4,
            cancel: Arc::new(CancelToken::new()),
            folder: PathBuf::from(r"\\nas\share\photos"),
            order: SortOrder::Asc,
            media_count: 1,
            photos: vec![(0, PathBuf::from(r"\\nas\share\photos\a.jpg"))],
        }
        .run();
        assert!(slow.destinations.is_empty());

        // Empty photo list skips probing and returns empty destinations.
        let empty = CaptureSortJob {
            generation: 5,
            cancel: Arc::new(CancelToken::new()),
            folder: dir.0.clone(),
            order: SortOrder::Asc,
            media_count: 3,
            photos: Vec::new(),
        }
        .run();
        assert!(empty.destinations.is_empty());
    }

    #[test]
    fn capture_sort_job_handles_many_varying_size_files_with_shared_scratch() {
        let dir = TempTakenDir::new("batch-scratch");
        let mut photos = Vec::new();
        for i in 0..32usize {
            let path = dir.0.join(format!("img_{i:02}.jpg"));
            // Reverse chronological timestamps with alternating large/small payloads to exercise
            // scratch buffer shrinking and growing across iterations.
            let sec = 59 - i;
            let date_str = format!("2024:05:10 12:00:{sec:02}");
            let pad = if i % 2 == 0 { 24_000 } else { 0 };
            write_exif_jpeg(&path, date_str.as_bytes().try_into().unwrap(), pad);
            photos.push((i, path));
        }

        let asc = CaptureSortJob {
            generation: 6,
            cancel: Arc::new(CancelToken::new()),
            folder: dir.0.clone(),
            order: SortOrder::Asc,
            media_count: 32,
            photos,
        }
        .run();
        let expected: Vec<usize> = (0..32).rev().collect();
        assert_eq!(asc.destinations, expected);
    }
}
