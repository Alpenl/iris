//! Bounded 3-slot photo decode/prefetch planner (`[Current, Next, Prev]`) with
//! deterministic generation fencing and byte-budget LRU eviction.

use std::collections::HashSet;

use iris_core::media_uri::MediaUri;

use super::CatalogController;

/// Default decoded photo surface cache budget (`150 MiB`).
pub const DEFAULT_PHOTO_CACHE_BYTES: u64 = 150 * 1024 * 1024;

/// Priority slot role in the 3-photo active window (`Current` -> `Next` -> `Prev`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhotoPrefetchRole {
    Current,
    Next,
    Prev,
}

/// One target slot in a [`PhotoPrefetchPlan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhotoPrefetchSlot {
    pub uri: MediaUri,
    pub role: PhotoPrefetchRole,
    pub already_cached: bool,
}

/// Metadata summary of an already-decoded photo surface held by the UI layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedPhotoEntry {
    pub uri: MediaUri,
    pub bytes: u64,
    pub last_used_seq: u64,
}

/// Pure, allocation-bounded prefetch and LRU eviction plan for the active photo folder or archive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhotoPrefetchPlan {
    pub generation: u64,
    pub targets: Vec<PhotoPrefetchSlot>,
    pub evict: Vec<MediaUri>,
}

/// Computes a bounded direction-aware 3-slot prefetch plan and LRU eviction list.
pub fn compute_photo_prefetch_plan(
    generation: u64,
    photo_uris: &[MediaUri],
    filmstrip_index: usize,
    direction: isize,
    budget_bytes: u64,
    cached: &[CachedPhotoEntry],
) -> PhotoPrefetchPlan {
    prefetch_plan(
        generation,
        |start| photo_uris.iter().skip(start),
        filmstrip_index,
        direction,
        budget_bytes,
        cached,
    )
}

fn prefetch_plan<'a, I: ExactSizeIterator<Item = &'a MediaUri>>(
    generation: u64,
    photos_from: impl Fn(usize) -> I,
    filmstrip_index: usize,
    direction: isize,
    budget_bytes: u64,
    cached: &[CachedPhotoEntry],
) -> PhotoPrefetchPlan {
    let mut cached_unique: Vec<&CachedPhotoEntry> = Vec::with_capacity(cached.len());
    let mut seen_cached = HashSet::with_capacity(cached.len());
    for entry in cached {
        if seen_cached.insert(&entry.uri) {
            cached_unique.push(entry);
        }
    }

    let current = filmstrip_index.min(photos_from(0).len().saturating_sub(1));
    let mut photos = photos_from(current.saturating_sub(1));
    let prev = if current > 0 { photos.next() } else { None };
    let mut candidates = [
        (photos.next(), PhotoPrefetchRole::Current),
        (photos.next(), PhotoPrefetchRole::Next),
        (prev, PhotoPrefetchRole::Prev),
    ];
    if direction < 0 {
        candidates.swap(1, 2);
    }
    let mut targets = Vec::with_capacity(3);
    for (uri, role) in candidates {
        let Some(uri) = uri else { continue };
        if targets.iter().any(|t: &PhotoPrefetchSlot| &t.uri == uri) {
            continue;
        }
        targets.push(PhotoPrefetchSlot {
            uri: uri.clone(),
            role,
            already_cached: seen_cached.contains(uri) && budget_bytes > 0,
        });
    }

    let mut total_bytes: u64 = cached_unique
        .iter()
        .fold(0u64, |acc, e| acc.saturating_add(e.bytes));
    let mut evict = Vec::new();

    if total_bytes > budget_bytes {
        let mut non_window: Vec<&CachedPhotoEntry> = cached_unique
            .iter()
            .copied()
            .filter(|e| !targets.iter().any(|t| t.uri == e.uri))
            .collect();
        non_window.sort_by_key(|e| e.last_used_seq);
        for entry in non_window {
            if total_bytes <= budget_bytes {
                break;
            }
            total_bytes = total_bytes.saturating_sub(entry.bytes);
            evict.push(entry.uri.clone());
        }

        // Shed the least likely neighbor first. A nonzero budget protects
        // only the visible current surface; the shared allocator caps it.
        for slot in targets.iter_mut().rev() {
            if total_bytes <= budget_bytes {
                break;
            }
            if slot.role == PhotoPrefetchRole::Current && budget_bytes > 0 {
                break;
            }
            if let Some(entry) = cached_unique.iter().copied().find(|e| e.uri == slot.uri) {
                total_bytes = total_bytes.saturating_sub(entry.bytes);
                slot.already_cached = false;
                evict.push(entry.uri.clone());
            }
        }
    }

    PhotoPrefetchPlan {
        generation,
        targets,
        evict,
    }
}

impl CatalogController {
    /// Returns the direction-aware 3-slot prefetch and LRU eviction plan
    /// fenced by [`Self::dir_generation`].
    pub fn photo_prefetch_plan(
        &self,
        direction: isize,
        budget_bytes: u64,
        cached: &[CachedPhotoEntry],
    ) -> PhotoPrefetchPlan {
        prefetch_plan(
            self.dir_generation(),
            |start| self.photos_from(start),
            self.filmstrip_index(),
            direction,
            budget_bytes,
            cached,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use iris_core::media_uri::MediaUri;

    use super::{
        CachedPhotoEntry, DEFAULT_PHOTO_CACHE_BYTES, PhotoPrefetchRole, compute_photo_prefetch_plan,
    };

    fn p(name: &str) -> MediaUri {
        MediaUri::Local(PathBuf::from(format!("/photos/{name}.heic")))
    }

    #[test]
    fn prioritizes_current_next_prev_and_handles_edges() {
        assert_eq!(DEFAULT_PHOTO_CACHE_BYTES, 150 * 1024 * 1024);

        let empty = compute_photo_prefetch_plan(7, &[], 0, 1, DEFAULT_PHOTO_CACHE_BYTES, &[]);
        assert_eq!(empty.generation, 7);
        assert!(empty.targets.is_empty());
        assert!(empty.evict.is_empty());

        let single =
            compute_photo_prefetch_plan(8, &[p("a")], 99, 1, DEFAULT_PHOTO_CACHE_BYTES, &[]);
        assert_eq!(single.targets.len(), 1);
        assert_eq!(single.targets[0].role, PhotoPrefetchRole::Current);
        assert_eq!(single.targets[0].uri, p("a"));

        let folder = vec![p("0"), p("1"), p("2"), p("3")];
        let at_start =
            compute_photo_prefetch_plan(9, &folder, 0, 1, DEFAULT_PHOTO_CACHE_BYTES, &[]);
        assert_eq!(
            at_start
                .targets
                .iter()
                .map(|s| (&s.uri, s.role))
                .collect::<Vec<_>>(),
            vec![
                (&p("0"), PhotoPrefetchRole::Current),
                (&p("1"), PhotoPrefetchRole::Next),
            ]
        );

        let mid = compute_photo_prefetch_plan(
            10,
            &folder,
            2,
            1,
            DEFAULT_PHOTO_CACHE_BYTES,
            &[CachedPhotoEntry {
                uri: p("3"),
                bytes: 40 * 1024 * 1024,
                last_used_seq: 1,
            }],
        );
        assert_eq!(mid.generation, 10);
        assert_eq!(mid.targets.len(), 3);
        assert_eq!(mid.targets[0].role, PhotoPrefetchRole::Current);
        assert_eq!(mid.targets[0].uri, p("2"));
        assert!(!mid.targets[0].already_cached);
        assert_eq!(mid.targets[1].role, PhotoPrefetchRole::Next);
        assert_eq!(mid.targets[1].uri, p("3"));
        assert!(mid.targets[1].already_cached);
        assert_eq!(mid.targets[2].role, PhotoPrefetchRole::Prev);
        assert_eq!(mid.targets[2].uri, p("1"));
    }

    #[test]
    fn reverse_changes_both_request_and_shedding_order() {
        let paths = vec![p("a"), p("b"), p("c")];
        let cached = paths
            .iter()
            .map(|uri| CachedPhotoEntry {
                uri: uri.clone(),
                bytes: 4,
                last_used_seq: 0,
            })
            .collect::<Vec<_>>();
        for (direction, keep, shed) in [(1, 2, 0), (-1, 0, 2)] {
            let plan = compute_photo_prefetch_plan(9, &paths, 1, direction, 8, &cached);
            assert_eq!(plan.targets[0].uri, paths[1]);
            assert_eq!(plan.targets[1].uri, paths[keep]);
            assert_eq!(plan.evict, [paths[shed].clone()]);
            assert!(!plan.targets[2].already_cached);
        }
        let none = compute_photo_prefetch_plan(10, &paths, 1, -1, 0, &cached);
        assert_eq!(none.evict.len(), 3);
        assert!(none.targets.iter().all(|slot| !slot.already_cached));
    }

    #[test]
    fn evicts_non_window_entries_in_lru_order_and_protects_current() {
        let folder = vec![p("0"), p("1"), p("2"), p("3"), p("4")];
        let mb = 1024 * 1024;
        let cached = vec![
            CachedPhotoEntry {
                uri: p("0"),
                bytes: 60 * mb,
                last_used_seq: 10,
            },
            CachedPhotoEntry {
                uri: p("4"),
                bytes: 60 * mb,
                last_used_seq: 2,
            },
            CachedPhotoEntry {
                uri: p("2"),
                bytes: 50 * mb,
                last_used_seq: 20,
            },
            CachedPhotoEntry {
                uri: p("1"),
                bytes: 50 * mb,
                last_used_seq: 19,
            },
        ];
        // Total = 220 MiB > 150 MiB budget; index=2 window is {2 (Current), 3 (Next), 1 (Prev)}.
        // Non-window cached entries are p("4") (seq=2) and p("0") (seq=10).
        // Evicting p("4") (60 MiB) -> 160 MiB; evicting p("0") (60 MiB) -> 100 MiB <= 150 MiB.
        let plan =
            compute_photo_prefetch_plan(42, &folder, 2, 1, DEFAULT_PHOTO_CACHE_BYTES, &cached);
        assert_eq!(plan.evict, vec![p("4"), p("0")]);
        assert!(
            plan.targets
                .iter()
                .find(|t| t.uri == p("2"))
                .unwrap()
                .already_cached
        );
        assert!(
            plan.targets
                .iter()
                .find(|t| t.uri == p("1"))
                .unwrap()
                .already_cached
        );

        // Tight 80 MiB budget sheds Prev (`p("1")`) while keeping Current (`p("2")`).
        let tight = compute_photo_prefetch_plan(43, &folder, 2, 1, 80 * mb, &cached);
        assert_eq!(tight.evict, vec![p("4"), p("0"), p("1")]);
        assert!(
            tight
                .targets
                .iter()
                .find(|t| t.uri == p("2"))
                .unwrap()
                .already_cached
        );
        assert!(
            !tight
                .targets
                .iter()
                .find(|t| t.uri == p("1"))
                .unwrap()
                .already_cached
        );
    }
}
