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
const SINGLE_LIMIT: u64 = 200 * MIB;
// Two full 48 MP surfaces (~372 MiB at 4 B/px) and the fit image that
// remains visible until its replacement is published. Shared by all windows.
const RESIDENT_LIMIT: u64 = 2 * SINGLE_LIMIT;
static RESIDENT: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Charge<'a> {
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

impl Charge<'static> {
    /// Reserve the input byte stream, canvas and codec work space
    /// before allocating them. Published frames carry their own charges.
    pub(crate) fn workspace(bytes: u64) -> Option<Self> {
        Self::reserve(&RESIDENT, bytes)
    }
}

impl Drop for Charge<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub(crate) struct PhotoPixels {
    pixels: native::PhotoPixels,
    pub(crate) preview: Option<super::PreviewInfo>,
    /// DirectComposition can reject a request asynchronously, after the
    /// decoded pixel buffer has already changed within the same animation.
    #[cfg(windows)]
    pub(crate) source_id: Arc<()>,
    _charge: Charge<'static>,
}

impl PhotoPixels {
    pub(crate) fn embedded_preview(&self) -> bool {
        self.preview.is_some_and(|p| p.embedded)
    }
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
        preview: None,
        _charge: charge,
        #[cfg(windows)]
        source_id: Arc::new(()),
    }))
}

/// Decodes bounded in-memory photo bytes (e.g. from a read-only `.zip`/`.cbz` archive)
/// directly into a native `PhotoPixels` surface with ZERO temporary files written to disk.
pub(crate) fn decode_photo_bytes(
    bytes: &[u8],
    max_edge: u32,
    source: Option<(u32, u32)>,
) -> Option<Arc<PhotoPixels>> {
    if bytes.is_empty() || !(1..=8192).contains(&max_edge) {
        return None;
    }
    let mut charge = Charge::reserve(&RESIDENT, forecast_bytes(max_edge, source))?;
    if let Some(pixels) = native::decode_photo_bytes(bytes, max_edge) {
        if source.is_some_and(|known| known != pixels.source) {
            return None;
        }
        charge.resize(pixels.bytes)?;
        return Some(Arc::new(PhotoPixels {
            pixels,
            preview: None,
            _charge: charge,
            #[cfg(windows)]
            source_id: Arc::new(()),
        }));
    }
    // Release the native reservation before bounded in-memory fallback (e.g. single-frame GIF,
    // ICC-tagged WebP, PNG with custom gamma, ICO/TGA) so `photo_from_rgba` charges once.
    drop(charge);
    decode_photo_bytes_fallback(bytes, max_edge, source)
}

fn decode_photo_bytes_fallback(
    bytes: &[u8],
    max_edge: u32,
    expected_source: Option<(u32, u32)>,
) -> Option<Arc<PhotoPixels>> {
    use image::ImageDecoder as _;
    use std::io::Cursor;

    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(SINGLE_LIMIT);
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    let (raw_w, raw_h) = decoder.dimensions();
    if !super::valid_thumbnail_source(raw_w.into(), raw_h.into()) {
        return None;
    }
    let workspace_bytes = decoder
        .total_bytes()
        .max(u64::from(raw_w) * u64::from(raw_h) * 4);
    let _workspace = Charge::workspace(workspace_bytes)?;
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    let orientation = iris_core::photo::exif_orientation_bytes(bytes, None);
    let oriented_source =
        iris_core::geometry::OrientationTransform::from_exif_orientation(orientation)
            .transformed_dimensions(raw_w, raw_h);
    if expected_source.is_some_and(|known| known != oriented_source) {
        return None;
    }
    let img = image::DynamicImage::from_decoder(decoder).ok()?;
    let img = if orientation != 1 {
        super::apply_exif_orientation(img, orientation)
    } else {
        img
    };
    let (ow, oh) = (img.width(), img.height());
    let long = ow.max(oh);
    let scaled = if long > max_edge {
        img.resize(max_edge, max_edge, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let mut surface = photo_from_rgba(scaled.into_rgba8())?;
    if let Some(inner) = Arc::get_mut(&mut surface) {
        inner.pixels.source = oriented_source;
    }
    Some(surface)
}

pub(crate) enum PhotoAllocError {
    /// Global resident surface budget is temporarily full; caller keeps untouched RGBA pixels.
    BudgetExhausted(image::RgbaImage),
    /// Invalid dimensions or native surface creation failure.
    Failed,
}

fn try_photo_from_rgba_in(
    counter: &'static AtomicU64,
    image: image::RgbaImage,
) -> Result<Arc<PhotoPixels>, PhotoAllocError> {
    let size = image.dimensions();
    if !(1..=8192).contains(&size.0) || !(1..=8192).contains(&size.1) {
        return Err(PhotoAllocError::Failed);
    }
    let bytes = u64::from(size.0) * u64::from(size.1) * 4;
    if image.as_raw().len() as u64 != bytes {
        return Err(PhotoAllocError::Failed);
    }
    let reserve = forecast_bytes(size.0.max(size.1), Some(size)).max(bytes);
    if !(1..=SINGLE_LIMIT).contains(&reserve) {
        return Err(PhotoAllocError::Failed);
    }
    let Some(mut charge) = Charge::reserve(counter, reserve) else {
        return Err(PhotoAllocError::BudgetExhausted(image));
    };
    let mut data = image.into_raw();
    premultiply_bgra(&mut data);
    #[cfg(target_os = "macos")]
    let Some(pixels) = native::photo_from_bgra(size, &data) else {
        return Err(PhotoAllocError::Failed);
    };
    #[cfg(windows)]
    let pixels = native::PhotoPixels {
        source: size,
        size,
        bytes,
        exif: iris_core::geometry::OrientationTransform::IDENTITY,
        bgra: data.into_boxed_slice(),
    };
    charge.resize(pixels.bytes).ok_or(PhotoAllocError::Failed)?;
    Ok(Arc::new(PhotoPixels {
        pixels,
        preview: None,
        _charge: charge,
        #[cfg(windows)]
        source_id: Arc::new(()),
    }))
}

/// Straight RGBA in display order, already oriented and converted to sRGB.
/// Reserves the global resident surface budget (including platform stride padding)
/// before mutating or consuming `image`, so callers can retry under transient
/// memory pressure without dropping or copying the decoded frame.
pub(crate) fn try_photo_from_rgba(
    image: image::RgbaImage,
) -> Result<Arc<PhotoPixels>, PhotoAllocError> {
    try_photo_from_rgba_in(&RESIDENT, image)
}

/// Straight RGBA in display order, already oriented and converted to sRGB.
pub(crate) fn photo_from_rgba(image: image::RgbaImage) -> Option<Arc<PhotoPixels>> {
    try_photo_from_rgba(image).ok()
}

/// Keep sensor dimensions for framing and the actual decoded pixel size
/// for zoom resolution and accounting.
pub(super) fn preview_from_rgba(
    image: image::RgbaImage,
    info: super::PreviewInfo,
) -> Option<Arc<PhotoPixels>> {
    let source = info.display();
    if image.width() > source.0 || image.height() > source.1 {
        return None;
    }
    let mut pixels = photo_from_rgba(image)?;
    let surface = Arc::get_mut(&mut pixels)?;
    surface.pixels.source = source;
    surface.preview = Some(info);
    Some(pixels)
}

pub(super) fn premultiply_bgra(data: &mut [u8]) {
    for pixel in data.as_chunks_mut::<4>().0 {
        let a = pixel[3];
        if a == 255 {
            pixel.swap(0, 2);
        } else if a == 0 {
            pixel[0] = 0;
            pixel[1] = 0;
            pixel[2] = 0;
        } else {
            let a = u32::from(a);
            let r = u32::from(pixel[0]) * a + 128;
            let g = u32::from(pixel[1]) * a + 128;
            let b = u32::from(pixel[2]) * a + 128;
            pixel[0] = ((b + (b >> 8)) >> 8) as u8;
            pixel[1] = ((g + (g >> 8)) >> 8) as u8;
            pixel[2] = ((r + (r >> 8)) >> 8) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_frames_use_premultiplied_bgra_and_keep_transparency() {
        let mut data = [255, 25, 0, 128, 100, 80, 70, 0, 7, 8, 9, 255];
        premultiply_bgra(&mut data);
        assert_eq!(data, [0, 13, 128, 128, 0, 0, 0, 0, 9, 8, 7, 255]);
        let rgba = image::RgbaImage::from_raw(1, 1, vec![1, 2, 3, 4]).unwrap();
        let surface = photo_from_rgba(rgba).unwrap();
        assert_eq!(surface.size, (1, 1));
        assert_eq!(surface.source, (1, 1));
        assert!(surface.bytes >= 4);
        assert!(photo_from_rgba(image::RgbaImage::new(8193, 1)).is_none());
    }

    #[test]
    fn premultiply_bgra_matches_exact_division_for_all_65536_channel_alpha_pairs() {
        for a in 0u8..=255 {
            let mut batch = Vec::with_capacity(256 * 4);
            for c in 0u8..=255 {
                batch.extend_from_slice(&[c, c.wrapping_add(1), 255 - c, a]);
            }
            premultiply_bgra(&mut batch);
            for c in 0u8..=255 {
                let px = &batch[usize::from(c) * 4..][..4];
                let expected = |v: u8| ((u32::from(v) * u32::from(a) + 127) / 255) as u8;
                assert_eq!(px[0], expected(255 - c), "B mismatch for c={c}, a={a}");
                assert_eq!(
                    px[1],
                    expected(c.wrapping_add(1)),
                    "G mismatch for c={c}, a={a}"
                );
                assert_eq!(px[2], expected(c), "R mismatch for c={c}, a={a}");
                assert_eq!(px[3], a, "A mismatch for c={c}, a={a}");
            }
        }
    }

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

    #[test]
    fn try_photo_from_rgba_returns_untouched_image_under_budget_exhaustion() {
        static TEST_RESIDENT: AtomicU64 = AtomicU64::new(0);
        let a = Charge::reserve(&TEST_RESIDENT, SINGLE_LIMIT).unwrap();
        let b = Charge::reserve(&TEST_RESIDENT, SINGLE_LIMIT).unwrap();
        let original = image::RgbaImage::from_raw(1, 1, vec![10, 20, 30, 128]).unwrap();
        let returned = match try_photo_from_rgba_in(&TEST_RESIDENT, original.clone()) {
            Err(PhotoAllocError::BudgetExhausted(img)) => img,
            Ok(_) => panic!("expected BudgetExhausted when resident budget is full"),
            Err(PhotoAllocError::Failed) => panic!("expected BudgetExhausted, got Failed"),
        };
        assert_eq!(returned.as_raw(), original.as_raw());
        drop((a, b));
        let surface = try_photo_from_rgba_in(&TEST_RESIDENT, returned)
            .ok()
            .expect("retry succeeds once budget frees");
        assert_eq!(surface.size, (1, 1));
        assert!(matches!(
            try_photo_from_rgba_in(&TEST_RESIDENT, image::RgbaImage::new(8193, 1)),
            Err(PhotoAllocError::Failed)
        ));
    }
}
