//! Bound in-flight decodes and resident native surfaces together, across windows.
//! A layer and a cache may share a surface, so charge the last owner once.
use iris_core::library::{self, Kind};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

#[cfg(target_os = "macos")]
use super::macos as native;
#[cfg(target_os = "windows")]
use super::windows as native;

const MIB: u64 = 1024 * 1024;
const SINGLE_LIMIT: u64 = 200 * MIB;
// Two full 48 MP surfaces (~372 MiB at 4 B/px) and the fit image that
// remains visible until its replacement is published. Shared by all windows.
const RESIDENT_LIMIT: u64 = 2 * SINGLE_LIMIT;
static RESIDENT: AtomicU64 = AtomicU64::new(0);

/// A path alone is not a cache key. Check before and after a decode and
/// before promoting a prefetched surface, including for a repeated filename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileVersion {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
    #[cfg(windows)]
    windows: (u32, u32, u32, i64),
}

#[cfg(windows)]
fn windows_version(file: &std::fs::File) -> Option<(u32, u32, u32, i64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let mut id = BY_HANDLE_FILE_INFORMATION::default();
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: the handle lives through both calls. FileBasicInfo is the
    // matching class for the initialized, correctly sized FILE_BASIC_INFO.
    let ok = unsafe {
        GetFileInformationByHandle(file.as_raw_handle(), &mut id) != 0
            && GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileBasicInfo,
                (&raw mut info).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            ) != 0
    };
    ok.then_some((
        id.dwVolumeSerialNumber,
        id.nFileIndexHigh,
        id.nFileIndexLow,
        info.ChangeTime,
    ))
}

impl FileVersion {
    pub(crate) fn read(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if library::is_slow_network_path(path) || library::kind_of(path) != Some(Kind::Photo) {
            return None;
        }
        #[cfg(windows)]
        let file = std::fs::File::open(path).ok()?;
        #[cfg(windows)]
        let meta = file.metadata().ok()?;
        #[cfg(not(windows))]
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() == 0 {
            return None;
        }
        Some(Self {
            size: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            unix: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            windows: windows_version(&file)?,
        })
    }
}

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

pub(crate) fn forecast_bytes(max_edge: u32, source: Option<(u32, u32)>) -> u64 {
    let edge = u64::from(max_edge);
    let (width, height) = source.unwrap_or((max_edge, max_edge));
    let longest = u64::from(width.max(height)).max(1);
    let scaled = |n: u32| (u64::from(n) * edge.min(longest)).div_ceil(longest);
    let stride = (4 * scaled(width)).next_multiple_of(64);
    (stride * scaled(height)).min(SINGLE_LIMIT)
}

pub(crate) fn decode_photo(
    path: &Path,
    max_edge: u32,
    source: Option<(u32, u32)>,
) -> Option<Arc<PhotoPixels>> {
    if !(1..=8192).contains(&max_edge) {
        return None;
    }
    // Estimate before starting the codec. The decoder enforces its own limits
    // and reports the actual stride (including padding) before publication.
    let mut charge = Charge::reserve(&RESIDENT, forecast_bytes(max_edge, source))?;
    let pixels = native::decode_photo(path, max_edge)?;
    if source.is_some_and(|known| known != pixels.source) {
        return None;
    }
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
    fn photo_budget_can_replace_a_fit_preview_during_a_48mp_comparison() {
        let resident = AtomicU64::new(0);
        let size = Some((8064, 6048));
        let old = Charge::reserve(&resident, forecast_bytes(2048, size)).unwrap();
        let first = Charge::reserve(&resident, forecast_bytes(8064, size)).unwrap();
        let second = Charge::reserve(&resident, forecast_bytes(8064, size)).unwrap();
        assert_eq!(first.bytes, 8064 * 6048 * 4);
        assert_eq!(first.bytes, second.bytes);
        assert!(Charge::reserve(&resident, old.bytes * 2).is_none());
        assert_eq!(forecast_bytes(1024, Some((1, 2000))), 64 * 1024);
        assert_eq!(forecast_bytes(1024, None), 4 * MIB);
    }

    #[test]
    fn photo_budget_counts_concurrent_windows_and_releases_only_the_last_owner() {
        let resident = AtomicU64::new(0);
        let mut a = Charge::reserve(&resident, SINGLE_LIMIT).unwrap();
        let other = Charge::reserve(&resident, SINGLE_LIMIT).unwrap();
        assert!(Charge::reserve(&resident, 1).is_none());
        drop(other);
        a.resize(40 * MIB).unwrap();
        let a = Arc::new(a);
        let layer = Arc::clone(&a);
        let mut b = Charge::reserve(&resident, SINGLE_LIMIT).unwrap();
        assert!(b.resize(SINGLE_LIMIT + 1).is_none());
        drop(a);
        assert_eq!(resident.load(Ordering::Relaxed), 240 * MIB);
        assert!(Charge::reserve(&resident, 161 * MIB).is_none());
        drop(layer);
        assert_eq!(resident.load(Ordering::Relaxed), SINGLE_LIMIT);
        assert!(Charge::reserve(&resident, SINGLE_LIMIT).is_some());
        drop(b);
        assert_eq!(resident.load(Ordering::Relaxed), 0);
    }
}
