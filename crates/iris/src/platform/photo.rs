//! Bound in-flight decodes and resident native surfaces together, across windows.
//! A layer and a cache may share a surface, so charge the last owner once.
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_os = "macos")]
use super::macos as native;
#[cfg(target_os = "windows")]
use super::windows as native;

const MIB: u64 = 1024 * 1024;
const RESIDENT_LIMIT: u64 = 384 * MIB;
const SINGLE_LIMIT: u64 = 200 * MIB;
static RESIDENT: AtomicU64 = AtomicU64::new(0);

struct Charge<'a> {
    counter: &'a AtomicU64,
    bytes: u64,
}

impl<'a> Charge<'a> {
    fn reserve(counter: &'a AtomicU64, bytes: u64) -> Option<Self> {
        let mut charge = Self { counter, bytes: 0 };
        charge.resize(bytes)?;
        Some(charge)
    }

    fn resize(&mut self, bytes: u64) -> Option<()> {
        if !(1..=SINGLE_LIMIT).contains(&bytes) {
            return None;
        }
        self.counter
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |total| {
                let next = total - self.bytes + bytes;
                (next <= RESIDENT_LIMIT).then_some(next)
            })
            .ok()?;
        self.bytes = bytes;
        Some(())
    }
}

impl Drop for Charge<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub(crate) struct PhotoPixels {
    pixels: native::PhotoPixels,
    _charge: Charge<'static>,
}

impl std::ops::Deref for PhotoPixels {
    type Target = native::PhotoPixels;

    fn deref(&self) -> &Self::Target {
        &self.pixels
    }
}

pub(crate) fn decode_photo(path: &Path, max_edge: u32) -> Option<Arc<PhotoPixels>> {
    if !(1..=8192).contains(&max_edge) {
        return None;
    }
    // Estimate before starting the codec. The decoder enforces its own limits
    // and reports the actual stride (including padding) before publication.
    let forecast = u64::from(max_edge).pow(2) * 4;
    let mut charge = Charge::reserve(&RESIDENT, forecast.min(SINGLE_LIMIT))?;
    let pixels = native::decode_photo(path, max_edge)?;
    charge.resize(pixels.bytes)?;
    Some(Arc::new(PhotoPixels {
        pixels,
        _charge: charge,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_budget_counts_concurrent_windows_and_releases_only_the_last_owner() {
        let resident = AtomicU64::new(0);
        let mut a = Charge::reserve(&resident, SINGLE_LIMIT).unwrap();
        assert!(Charge::reserve(&resident, SINGLE_LIMIT).is_none());
        a.resize(40 * MIB).unwrap();
        let a = Arc::new(a);
        let layer = Arc::clone(&a);
        let mut b = Charge::reserve(&resident, SINGLE_LIMIT).unwrap();
        assert!(b.resize(SINGLE_LIMIT + 1).is_none());
        drop(a);
        assert_eq!(resident.load(Ordering::Relaxed), 240 * MIB);
        drop(layer);
        assert!(Charge::reserve(&resident, 185 * MIB).is_none());
        drop(b);
        assert_eq!(resident.load(Ordering::Relaxed), 0);
    }
}
