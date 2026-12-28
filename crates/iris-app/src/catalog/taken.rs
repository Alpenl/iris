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
pub(super) enum CaptureSort {
    #[default]
    Idle,
    Running(Arc<CancelToken>),
    Ready,
}

impl CaptureSort {
    pub(super) fn reset(&mut self) -> bool {
        if matches!(self, Self::Idle) {
            return false;
        }
        *self = Self::Idle;
        true
    }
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
    items: Arc<Vec<CatalogItem>>,
}

pub struct CompletedCaptureSort {
    cancel: Arc<CancelToken>,
    destinations: Vec<usize>,
}

impl CaptureSortJob {
    /// Run off the UI thread. Only one 32 KiB header buffer and file handle are live at a time.
    pub fn run(self) -> CompletedCaptureSort {
        let cancel = self.cancel;
        let start = self.items.partition_point(CatalogItem::is_folder);
        let media = &self.items[start..];
        let mut dated: Vec<(CaptureTime, usize)> = Vec::new();
        if !media.is_empty()
            && !cancel.is_cancelled()
            && !library::is_slow_network_path(&self.folder)
        {
            let mut scratch = Vec::with_capacity(32 << 10);
            for (index, item) in media.iter().enumerate() {
                if cancel.is_cancelled() {
                    break;
                }
                // Multi-file drops can include files outside the browsed folder.
                // `probe_capture_time_with_buf` rejects symlinks via `symlink_metadata`, so any
                // matching regular file shares `self.folder`'s mount and skips per-file mount stats.
                if item.media_kind() == Some(Kind::Photo)
                    && let Some(path) = item.uri.as_local_path()
                    && path.parent() == Some(self.folder.as_path())
                    && let Some((time, _version)) =
                        probe_capture_time_with_buf(path, &cancel, &mut scratch, true)
                {
                    dated.push((time, index));
                }
            }
        }
        let media_count = media.len();
        // Release the shared snapshot before sorting or letting the UI reorder it.
        drop(self.items);
        if cancel.is_cancelled() || dated.is_empty() {
            return CompletedCaptureSort {
                cancel,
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
        let mut destinations = vec![usize::MAX; media_count];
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
            cancel,
            destinations,
        }
    }
}

impl CatalogController {
    pub fn begin_capture_sort(&mut self) -> Option<CaptureSortJob> {
        if self.active_sort() != Some((SortBy::DateTaken, self.sort_order))
            || !matches!(self.jobs.capture_sort, CaptureSort::Idle)
            || self.cache.built_source_key.as_ref().map(|key| &key.base)
                != Some(&BuiltSourceBase::Local)
            || self.cache.source.counts.photo == 0
        {
            return None;
        }
        let folder = self.local_dir.folder()?.to_owned();
        let cancel = Arc::new(CancelToken::new());
        self.jobs.capture_sort = CaptureSort::Running(Arc::clone(&cancel));
        Some(CaptureSortJob {
            cancel,
            folder,
            order: self.sort_order,
            items: Arc::clone(&self.cache.source.items.all),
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
        let CaptureSort::Running(cancel) = &self.jobs.capture_sort else {
            return false;
        };
        // This token belongs to a single request, even across windows.
        if !Arc::ptr_eq(cancel, &completed.cancel) {
            return false;
        }
        if !self.active_source.is_local() {
            self.jobs.capture_sort = CaptureSort::Idle;
            return false;
        }
        self.jobs.capture_sort = CaptureSort::Ready;
        let mut destinations = completed.destinations;
        if destinations.is_empty() || destinations.iter().enumerate().all(|(i, &d)| i == d) {
            return false;
        }
        let start = self.cache.source.items.len() - destinations.len();
        self.reorder_source(|source| {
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
        });
        self.filter_rows(current);
        true
    }

    pub(crate) fn invalidate_capture_sort(&mut self) -> bool {
        if !self.jobs.capture_sort.reset() {
            return false;
        }
        self.cache.built_source_key = None;
        self.cache.built_rows_key = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use iris_base::rt::CancelToken;
    use iris_core::catalog::CatalogItem;
    use iris_core::library::{self, FolderEntry, SortOrder};

    use super::CaptureSortJob;
    use crate::test_support::TempDir;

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

    fn media(path: PathBuf) -> CatalogItem {
        CatalogItem::from_local_entry(&library::entry_from_path(path).unwrap())
    }

    fn job(folder: &Path, items: Arc<Vec<CatalogItem>>, order: SortOrder) -> CaptureSortJob {
        CaptureSortJob {
            cancel: Arc::new(CancelToken::new()),
            folder: folder.to_owned(),
            order,
            items,
        }
    }

    #[test]
    fn capture_sort_job_reuses_scratch_respects_ties_external_files_and_cancellation() {
        let dir = TempDir::new("fast-path");
        let outside = TempDir::new("outside");

        let p0_undated = dir.0.join("00_undated.jpg");
        std::fs::write(&p0_undated, b"\xff\xd8\xff\xd9").unwrap();
        let p1_tie_a = dir.0.join("01_tie_a.jpg");
        write_exif_jpeg(&p1_tie_a, b"2024:06:15 10:00:00", 8192);
        let p2_png = dir.0.join("02_newest.png");
        write_exif_png_with_iccp(&p2_png, b"2025:01:01 00:00:00");
        let p3_tie_b = dir.0.join("03_tie_b.jpg");
        write_exif_jpeg(&p3_tie_b, b"2024:06:15 10:00:00", 0);
        let p4_video = dir.0.join("04_video.mp4");
        // EXIF bytes must not turn a non-photo slot into a dated image.
        write_exif_jpeg(&p4_video, b"2019:01:01 00:00:00", 0);
        let p5_outside = outside.0.join("05_outside.jpg");
        write_exif_jpeg(&p5_outside, b"2020:01:01 00:00:00", 0);
        let mut items = Arc::new(vec![
            CatalogItem::from_local_folder(&FolderEntry {
                path: dir.0.join("album"),
                name: "album".into(),
            }),
            media(p0_undated),
            media(p1_tie_a),
            media(p2_png),
            media(p3_tie_b),
            media(p4_video),
            media(p5_outside),
        ]);

        // The folder is outside the permutation. Dated ties keep natural order.
        let desc = job(&dir.0, Arc::clone(&items), SortOrder::Desc).run();
        assert_eq!(desc.destinations, vec![3, 1, 0, 2, 4, 5]);
        assert!(Arc::get_mut(&mut items).is_some());

        let asc = job(&dir.0, Arc::clone(&items), SortOrder::Asc).run();
        assert_eq!(asc.destinations, vec![3, 0, 2, 1, 4, 5]);

        let aborted = job(&dir.0, Arc::clone(&items), SortOrder::Asc);
        aborted.cancel.cancel();
        assert!(aborted.run().destinations.is_empty());
        assert!(Arc::get_mut(&mut items).is_some());

        // Slow network paths and empty sources skip probing altogether.
        let slow_dir = Path::new(r"\\nas\share\photos");
        let slow = job(
            slow_dir,
            Arc::new(vec![media(slow_dir.join("a.jpg"))]),
            SortOrder::Asc,
        );
        assert!(slow.run().destinations.is_empty());
        let empty = job(&dir.0, Arc::new(Vec::new()), SortOrder::Asc);
        assert!(empty.run().destinations.is_empty());
    }

    #[test]
    fn capture_sort_job_handles_many_varying_size_files_with_shared_scratch() {
        let dir = TempDir::new("batch-scratch");
        let mut photos = Vec::new();
        for i in 0..32usize {
            let path = dir.0.join(format!("img_{i:02}.jpg"));
            // Reverse chronological timestamps with alternating large/small payloads to exercise
            // scratch buffer shrinking and growing across iterations.
            let sec = 59 - i;
            let date_str = format!("2024:05:10 12:00:{sec:02}");
            let pad = if i % 2 == 0 { 24_000 } else { 0 };
            write_exif_jpeg(&path, date_str.as_bytes().try_into().unwrap(), pad);
            photos.push(media(path));
        }

        let asc = job(&dir.0, Arc::new(photos), SortOrder::Asc).run();
        let expected: Vec<usize> = (0..32).rev().collect();
        assert_eq!(asc.destinations, expected);
    }
}
