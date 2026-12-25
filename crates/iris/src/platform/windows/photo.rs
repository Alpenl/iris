//! Bounded WIC and WebP decoding. No COM object or borrowed memory crosses to the render thread.

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use image::ImageFormat;
use iris_core::geometry::OrientationTransform;
use iris_core::photo::BmpLayout;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatJpeg,
    GUID_ContainerFormatPng, GUID_ContainerFormatTiff, GUID_WICPixelFormat8bppGray,
    GUID_WICPixelFormat8bppIndexed, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat24bppRGB,
    GUID_WICPixelFormat32bppBGR, GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA,
    IWICBitmapDecoder, IWICBitmapFrameDecode, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICColorContextExifColorSpace, WICColorContextProfile, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::{Interface, PCWSTR};

use super::ComScope;
use crate::platform::photo::Charge;
use crate::platform::{ComInitAction, classify_com_init_hr, valid_thumbnail_source};

const MAX_BYTES: u32 = 200 << 20;
const MAX_PHOTO_DIM: u32 = u16::MAX as u32;

pub(crate) struct PhotoPixels {
    /// Original and scaled dimensions in display order, before user transforms.
    pub(crate) source: (u32, u32),
    pub(crate) size: (u32, u32),
    pub(crate) bytes: u64,
    /// The GPU folds EXIF into its matrix to avoid a second full-size pixel allocation.
    pub(crate) exif: OrientationTransform,
    pub(crate) bgra: Box<[u8]>,
}

impl PhotoPixels {
    pub(crate) fn storage_size(&self) -> (u32, u32) {
        self.exif.transformed_dimensions(self.size.0, self.size.1)
    }
}

fn scaled_size((w, h): (u32, u32), max_edge: u32) -> Option<(u32, u32)> {
    // A long, narrow raster can exceed the thumbnail dimension limit but
    // still fit in one bounded BGRA plane. Keep the same budget for all
    // formats, including the header check before WIC sees a PNG.
    let long = w.max(h);
    if max_edge == 0 || w.min(h) == 0 || long > MAX_PHOTO_DIM {
        return None;
    }
    if !valid_thumbnail_source(w.into(), h.into())
        && u64::from(w) * u64::from(h) * 4 > u64::from(MAX_BYTES)
    {
        return None;
    }
    let edge = max_edge.min(8192).min(long);
    let scale = |n: u32| ((n * edge + long / 2) / long).max(1);
    let size = (scale(w), scale(h));
    (size.0.checked_mul(size.1)?.checked_mul(4)? <= MAX_BYTES).then_some(size)
}

/// WIC's PNG decoder can expose an APNG as just its first frame. Check the container
/// before entering WIC, with the same bounded header reader used by the image crate.
fn still_format_bytes(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.len() < 12 || bytes.len() > 256 << 20 {
        return None;
    }
    match image::guess_format(&bytes[..12]).ok()? {
        format @ (ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Bmp | ImageFormat::Tiff) => {
            Some(format)
        }
        ImageFormat::Png => {
            let mut limits = image::Limits::default();
            limits.max_alloc = Some(8 << 20);
            limits.max_image_width = Some(MAX_PHOTO_DIM);
            limits.max_image_height = Some(MAX_PHOTO_DIM);
            let png =
                image::codecs::png::PngDecoder::with_limits(Cursor::new(bytes), limits).ok()?;
            if png.is_apng().ok()?
                || png
                    .gamma_value()
                    .ok()?
                    .is_some_and(|gamma| (gamma - 0.45455).abs() > 1e-4)
            {
                return None;
            }
            Some(ImageFormat::Png)
        }
        _ => None,
    }
}

fn still_format(path: &Path) -> Option<ImageFormat> {
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 256 << 20 {
        return None;
    }
    let mut signature = [0; 12];
    file.read_exact(&mut signature).ok()?;
    match image::guess_format(&signature).ok()? {
        format @ (ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Bmp | ImageFormat::Tiff) => {
            Some(format)
        }
        ImageFormat::Png => {
            file.rewind().ok()?;
            let mut limits = image::Limits::default();
            limits.max_alloc = Some(8 << 20);
            limits.max_image_width = Some(MAX_PHOTO_DIM);
            limits.max_image_height = Some(MAX_PHOTO_DIM);
            let png =
                image::codecs::png::PngDecoder::with_limits(BufReader::new(file), limits).ok()?;
            if png.is_apng().ok()?
                || png
                    .gamma_value()
                    .ok()?
                    .is_some_and(|gamma| (gamma - 0.45455).abs() > 1e-4)
            {
                return None;
            }
            Some(ImageFormat::Png)
        }
        _ => None,
    }
}

/// The target is SDR sRGB. An ambiguous or unavailable transform must fall back to mpv.
fn srgb(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    tagged: bool,
) -> Option<IWICBitmapSource> {
    // SAFETY: All COM objects belong to this decode call. WIC writes at most one context.
    unsafe {
        let format = frame.GetPixelFormat().ok()?;
        if ![
            GUID_WICPixelFormat8bppGray,
            GUID_WICPixelFormat8bppIndexed,
            GUID_WICPixelFormat24bppBGR,
            GUID_WICPixelFormat24bppRGB,
            GUID_WICPixelFormat32bppBGRA,
            GUID_WICPixelFormat32bppPBGRA,
        ]
        .contains(&format)
        {
            return None;
        }
        let mut contexts = [Some(factory.CreateColorContext().ok()?)];
        let mut count = 0;
        frame.GetColorContexts(&mut contexts, &mut count).ok()?;
        let source: IWICBitmapSource = frame.cast().ok()?;
        if count == 0 && !tagged {
            return Some(source);
        }
        if count != 1 {
            return None;
        }
        let input = contexts[0].as_ref()?;
        let kind = input.GetType().ok()?;
        if kind == WICColorContextExifColorSpace {
            return (input.GetExifColorSpace().ok()? == 1 && !tagged).then_some(source);
        }
        if kind != WICColorContextProfile {
            return None;
        }
        let output = factory.CreateColorContext().ok()?;
        output.InitializeFromExifColorSpace(1).ok()?;
        let transform = factory.CreateColorTransformer().ok()?;
        transform
            .Initialize(&source, input, &output, &GUID_WICPixelFormat32bppBGRA)
            .ok()?;
        transform.cast().ok()
    }
}

/// Windows need not have a system WebP codec. Decode at the requested
/// size so a fit preview never copies a full-resolution RGB plane to WIC.
fn webp_pixels_bytes(bytes: &[u8], (sw, sh): (u32, u32), (w, h): (u32, u32)) -> Option<Box<[u8]>> {
    use libwebp_sys::{
        VP8StatusCode::VP8_STATUS_OK,
        WEBP_CSP_MODE::{MODE_BGRA, MODE_RGBA},
        WebPDecode, WebPDecoderConfig, WebPFreeDecBuffer, WebPGetFeatures, WebPRGBABuffer,
    };

    // The output has its own reservation. Lossless WebP can still need
    // a full RGBA working plane even when the requested image is small.
    let _workspace = Charge::workspace(sw.checked_mul(sh)?.checked_mul(4)?.into())?;
    let len = u64::try_from(bytes.len()).ok()?;
    // Check the same immutable bytes we decode, including ICC chunks
    // without a corresponding VP8X flag.
    if crate::platform::webp_metadata(Cursor::new(bytes), len)?.has_icc {
        return None;
    }

    let mut config = WebPDecoderConfig::new().ok()?;
    // SAFETY: Only the immutable, length-checked bitstream and a live
    // decoder-owned features struct are used for this synchronous probe.
    let status = unsafe { WebPGetFeatures(bytes.as_ptr(), bytes.len(), &mut config.input) };
    if status != VP8_STATUS_OK
        || config.input.has_animation != 0
        || u32::try_from(config.input.width).ok()? != sw
        || u32::try_from(config.input.height).ok()? != sh
    {
        return None;
    }
    let pitch = w.checked_mul(4)?;
    let length = usize::try_from(pitch.checked_mul(h)?).ok()?;
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(length).ok()?;
    pixels.resize(length, 0);
    config.options.use_scaling = i32::from((w, h) != (sw, sh));
    config.options.scaled_width = w.try_into().ok()?;
    config.options.scaled_height = h.try_into().ok()?;
    // Request the final byte order for opaque pictures. For alpha, use
    // the shared rounded premultiply on just the scaled output.
    let alpha = config.input.has_alpha != 0;
    config.output.colorspace = if alpha { MODE_RGBA } else { MODE_BGRA };
    config.output.is_external_memory = 1;
    config.output.u.RGBA = WebPRGBABuffer {
        rgba: pixels.as_mut_ptr(),
        stride: pitch.try_into().ok()?,
        size: length,
    };
    // SAFETY: Both formats write four bytes per pixel to the checked stride
    // and capacity. Both buffers live until decode and cleanup complete.
    // With external storage the decoder frees only its own allocations.
    let status = unsafe {
        let status = WebPDecode(bytes.as_ptr(), bytes.len(), &mut config);
        WebPFreeDecBuffer(&mut config.output);
        status
    };
    if status != VP8_STATUS_OK {
        return None;
    }
    if alpha {
        crate::platform::photo::premultiply_bgra(&mut pixels);
    }
    Some(pixels.into_boxed_slice())
}

fn webp_pixels(path: &Path, (sw, sh): (u32, u32), (w, h): (u32, u32)) -> Option<Box<[u8]>> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let _input = Charge::workspace(len)?;
    let mut bytes = Vec::new();
    let n = usize::try_from(len).ok()?;
    bytes.try_reserve_exact(n).ok()?;
    bytes.resize(n, 0);
    file.read_exact(&mut bytes).ok()?;
    webp_pixels_bytes(&bytes, (sw, sh), (w, h))
}

unsafe fn decoder_source(
    factory: &IWICImagingFactory,
    decoder: &IWICBitmapDecoder,
    container: windows::core::GUID,
    original: (u32, u32),
    tagged: bool,
) -> Option<IWICBitmapSource> {
    // SAFETY: Caller ensures COM is initialized and all interfaces stay within this thread/scope.
    unsafe {
        if decoder.GetContainerFormat().ok()? != container || decoder.GetFrameCount().ok()? != 1 {
            return None;
        }
        let frame = decoder.GetFrame(0).ok()?;
        let (mut sw, mut sh) = (0, 0);
        frame.GetSize(&mut sw, &mut sh).ok()?;
        if (sw, sh) != original {
            return None;
        }
        // The accepted BI_RGB header cannot contain a profile and the BMP
        // codec need not expose WIC colour contexts. Indexed palettes still
        // go through the same scaler and PBGRA conversion as other sources.
        if container == GUID_ContainerFormatBmp {
            frame.cast().ok()
        } else {
            srgb(factory, &frame, tagged)
        }
    }
}

fn file_source(
    factory: &IWICImagingFactory,
    path: &Path,
    container: windows::core::GUID,
    original: (u32, u32),
    tagged: bool,
) -> Option<IWICBitmapSource> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return None;
    }
    wide.push(0);
    // SAFETY: The filename stays alive and NUL-terminated. All interfaces
    // stay on this thread within the caller's COM scope.
    unsafe {
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        decoder_source(factory, &decoder, container, original, tagged)
    }
}

fn stream_source(
    factory: &IWICImagingFactory,
    bytes: &[u8],
    container: windows::core::GUID,
    original: (u32, u32),
    tagged: bool,
) -> Option<IWICBitmapSource> {
    // SAFETY: `bytes` outlives the WIC stream and decoder created within this function.
    // All COM interfaces drop before `decode_photo_bytes` returns.
    unsafe {
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        decoder_source(factory, &decoder, container, original, tagged)
    }
}

fn premultiplied(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
) -> Option<IWICBitmapSource> {
    // SAFETY: WIC retains the source for the lifetime of the converter.
    unsafe {
        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        converter.cast().ok()
    }
}

/// WIC's BMP decoder discards BI_RGB's fourth byte. Supply straight BGRA
/// directly, preserving mpv's convention that an entirely zero plane is
/// unused. Convert before scaling so transparent colours cannot bleed.
fn bmp_source(
    factory: &IWICImagingFactory,
    path: &Path,
    (w, h): (u32, u32),
    offset: u32,
    output_bytes: u32,
) -> Option<(IWICBitmapSource, Charge<'static>)> {
    let pitch = w.checked_mul(4)?;
    let total = pitch.checked_mul(h)?;
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > 256 << 20 || u64::from(offset) + u64::from(total) > len {
        return None;
    }
    file.seek(SeekFrom::Start(offset.into())).ok()?;
    // WIC copies the bytes. The input is dropped before allocating the
    // output, so only charge the excess over the reserved output buffer.
    let bitmap = Charge::workspace(total.into())?;
    let extra = total.checked_sub(output_bytes)?;
    let _scratch = if extra > 0 {
        Some(Charge::workspace(extra.into())?)
    } else {
        None
    };
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(total as usize).ok()?;
    file.take(total.into()).read_to_end(&mut pixels).ok()?;
    if pixels.len() != total as usize {
        return None;
    }
    let format = if pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0) {
        GUID_WICPixelFormat32bppBGRA
    } else {
        GUID_WICPixelFormat32bppBGR
    };
    // SAFETY: The checked pitch and height cover exactly the owned buffer.
    let source = unsafe {
        factory
            .CreateBitmapFromMemory(w, h, &format, pitch, &pixels)
            .ok()?
    };
    Some((premultiplied(factory, &source)?, bitmap))
}

fn bmp_source_bytes(
    factory: &IWICImagingFactory,
    bytes: &[u8],
    (w, h): (u32, u32),
    offset: u32,
) -> Option<(IWICBitmapSource, Charge<'static>)> {
    let pitch = w.checked_mul(4)?;
    let total = pitch.checked_mul(h)?;
    let start = usize::try_from(offset).ok()?;
    let end = start.checked_add(usize::try_from(total).ok()?)?;
    let pixels = bytes.get(start..end)?;
    let bitmap = Charge::workspace(total.into())?;
    let format = if pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0) {
        GUID_WICPixelFormat32bppBGRA
    } else {
        GUID_WICPixelFormat32bppBGR
    };
    // SAFETY: The checked pitch and height cover exactly the slice `pixels`.
    let source = unsafe {
        factory
            .CreateBitmapFromMemory(w, h, &format, pitch, pixels)
            .ok()?
    };
    Some((premultiplied(factory, &source)?, bitmap))
}

/// Decodes bounded in-memory image bytes via WIC or libwebp with zero temporary files.
pub(crate) fn decode_photo_bytes(bytes: &[u8], max_edge: u32) -> Option<PhotoPixels> {
    let format = still_format_bytes(bytes)?;
    let header = iris_core::photo::probe_bytes(bytes, None);
    let original = header.size?;
    let (w, h) = scaled_size(original, max_edge)?;
    let mut exif = header.normalized_orientation();
    let container = match format {
        ImageFormat::Bmp
            if matches!(header.bmp, Some(BmpLayout::Opaque | BmpLayout::Bgra { .. })) =>
        {
            GUID_ContainerFormatBmp
        }
        ImageFormat::Tiff if header.primary_tiff => GUID_ContainerFormatTiff,
        ImageFormat::Jpeg => GUID_ContainerFormatJpeg,
        ImageFormat::Png => GUID_ContainerFormatPng,
        ImageFormat::WebP if header.colour.is_none() => {
            let bgra = webp_pixels_bytes(bytes, original, (w, h))?;
            return Some(PhotoPixels {
                source: exif.transformed_dimensions(original.0, original.1),
                size: exif.transformed_dimensions(w, h),
                bytes: bgra.len() as u64,
                exif,
                bgra,
            });
        }
        _ => return None,
    };
    // SAFETY: Balance only successful initializations. All interfaces drop before the scope.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let _scope = ComScope(match classify_com_init_hr(hr.0) {
        ComInitAction::ProceedAndUninit => true,
        ComInitAction::ProceedWithoutUninit => false,
        ComInitAction::Abort => return None,
    });
    // SAFETY: All interfaces belong to this COM scope and drop before `bytes` ends.
    unsafe {
        let _bitmap;
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let pitch = w.checked_mul(4)?;
        let total = pitch.checked_mul(h)?;
        let mut source = if let Some(BmpLayout::Bgra { offset, bottom_up }) = header.bmp {
            let (source, charge) = bmp_source_bytes(&factory, bytes, original, offset)?;
            _bitmap = charge;
            if bottom_up {
                exif = OrientationTransform::from_exif_orientation(4);
            }
            source
        } else {
            stream_source(
                &factory,
                bytes,
                container,
                original,
                header.colour.is_some(),
            )?
        };
        if (w, h) != original {
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&source, w, h, WICBitmapInterpolationModeFant)
                .ok()?;
            source = scaler.cast().ok()?;
        }
        if source.GetPixelFormat().ok()? != GUID_WICPixelFormat32bppPBGRA {
            source = premultiplied(&factory, &source)?;
        }
        let mut bgra = Vec::new();
        bgra.try_reserve_exact(total as usize).ok()?;
        bgra.resize(total as usize, 0);
        source.CopyPixels(std::ptr::null(), pitch, &mut bgra).ok()?;
        Some(PhotoPixels {
            source: exif.transformed_dimensions(original.0, original.1),
            size: exif.transformed_dimensions(w, h),
            bytes: total.into(),
            exif,
            bgra: bgra.into_boxed_slice(),
        })
    }
}

pub(crate) fn decode_photo(path: &Path, max_edge: u32) -> Option<PhotoPixels> {
    let format = still_format(path)?;
    let header = iris_core::photo::probe(path);
    let original = header.size?;
    let (w, h) = scaled_size(original, max_edge)?;
    let mut exif = header.normalized_orientation();
    let container = match format {
        ImageFormat::Bmp
            if matches!(header.bmp, Some(BmpLayout::Opaque | BmpLayout::Bgra { .. })) =>
        {
            GUID_ContainerFormatBmp
        }
        ImageFormat::Tiff if header.primary_tiff => GUID_ContainerFormatTiff,
        ImageFormat::Jpeg => GUID_ContainerFormatJpeg,
        ImageFormat::Png => GUID_ContainerFormatPng,
        ImageFormat::WebP if header.colour.is_none() => {
            let bgra = webp_pixels(path, original, (w, h))?;
            return Some(PhotoPixels {
                source: exif.transformed_dimensions(original.0, original.1),
                size: exif.transformed_dimensions(w, h),
                bytes: bgra.len() as u64,
                exif,
                bgra,
            });
        }
        _ => return None,
    };
    // SAFETY: Balance only successful initializations. All interfaces drop before the scope.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let _scope = ComScope(match classify_com_init_hr(hr.0) {
        ComInitAction::ProceedAndUninit => true,
        ComInitAction::ProceedWithoutUninit => false,
        ComInitAction::Abort => return None,
    });
    // SAFETY: All interfaces belong to this COM scope. Output length and
    // stride are checked before CopyPixels.
    unsafe {
        let _bitmap;
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let pitch = w.checked_mul(4)?;
        let total = pitch.checked_mul(h)?;
        let mut source = if let Some(BmpLayout::Bgra { offset, bottom_up }) = header.bmp {
            let (source, charge) = bmp_source(&factory, path, original, offset, total)?;
            _bitmap = charge;
            if bottom_up {
                // Fold scanline order into the existing GPU transform.
                exif = OrientationTransform::from_exif_orientation(4);
            }
            source
        } else {
            file_source(&factory, path, container, original, header.colour.is_some())?
        };
        if (w, h) != original {
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&source, w, h, WICBitmapInterpolationModeFant)
                .ok()?;
            source = scaler.cast().ok()?;
        }
        if source.GetPixelFormat().ok()? != GUID_WICPixelFormat32bppPBGRA {
            source = premultiplied(&factory, &source)?;
        }
        let mut bgra = Vec::new();
        bgra.try_reserve_exact(total as usize).ok()?;
        bgra.resize(total as usize, 0);
        source.CopyPixels(std::ptr::null(), pitch, &mut bgra).ok()?;
        Some(PhotoPixels {
            source: exif.transformed_dimensions(original.0, original.1),
            size: exif.transformed_dimensions(w, h),
            bytes: total.into(),
            exif,
            bgra: bgra.into_boxed_slice(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use image::{
        ExtendedColorType, ImageEncoder,
        codecs::{jpeg::JpegEncoder, png::PngEncoder},
    };

    use super::{File, OrientationTransform, PhotoPixels, decode_photo, scaled_size};

    fn decode(bytes: &[u8], edge: u32) -> Option<PhotoPixels> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "iris-wic-{}-{}.sample",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        File::create_new(&path).unwrap().write_all(bytes).unwrap();
        let decoded = decode_photo(&path, edge);
        std::fs::remove_file(path).unwrap();
        decoded
    }

    #[test]
    fn photo_wic_limits_source_and_allocation_before_decoding() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<PhotoPixels>();
        assert_eq!(scaled_size((8064, 6048), 8192), Some((8064, 6048)));
        assert_eq!(scaled_size((3000, 2000), 160), Some((160, 107)));
        assert_eq!(scaled_size((16_384, 1), 1), Some((1, 1)));
        assert_eq!(scaled_size((17000, 1024), 1024), Some((1024, 62)));
        assert_eq!(scaled_size((2400, 17000), 8192), Some((1157, 8192)));
        assert_eq!(scaled_size((65535, 1), 1024), Some((1024, 1)));
        for (size, edge) in [
            ((0, 1), 1),
            ((17000, 4096), 1024),
            ((65536, 1), 1024),
            ((1, 1), 0),
            ((u32::MAX, 2), 1),
            ((8192, 8192), 8192),
            ((16_384, 16_384), 20),
        ] {
            assert!(scaled_size(size, edge).is_none());
        }
        assert!(decode(b"GIF89a\x01\x00\x01\x00", 1).is_none());
        assert!(decode(b"\x89PNG\r\n\x1a\n", 1).is_none());
    }

    #[test]
    fn wic_tiff_uses_the_primary_raster_and_rejects_camera_previews() {
        use image::codecs::tiff::TiffEncoder;
        use std::io::Cursor;

        let mut data = Cursor::new(Vec::new());
        TiffEncoder::new(&mut data)
            .write_image(&[255, 0, 0, 0, 0, 255], 2, 1, ExtendedColorType::Rgb8)
            .unwrap();
        let frame = decode(data.get_ref(), 2).expect("single-page TIFF");
        assert_eq!(frame.source, (2, 1));
        assert_eq!(&*frame.bgra, &[0, 0, 255, 255, 255, 0, 0, 255]);

        let mut wide = Cursor::new(Vec::new());
        TiffEncoder::new(&mut wide)
            .write_image(&vec![255; 17000 * 3], 17000, 1, ExtendedColorType::Rgb8)
            .unwrap();
        let fit = decode(wide.get_ref(), 1024).expect("bounded TIFF panorama");
        assert_eq!(fit.source, (17000, 1));
        assert_eq!(fit.size, (1024, 1));

        let dng = include_bytes!("../../../../../tests/fixtures/preview/right.dng");
        assert!(decode(dng, 1024).is_none());
    }

    #[test]
    fn photo_wic_png_and_jpeg_admit_long_strips_in_both_directions() {
        for (w, h, expected) in [(40000, 4, (1024, 1)), (4, 40000, (1, 1024))] {
            let pixels = vec![255; (w * h * 3) as usize];
            let mut png = Vec::new();
            PngEncoder::new(&mut png)
                .write_image(&pixels, w, h, ExtendedColorType::Rgb8)
                .unwrap();
            let mut jpeg = Vec::new();
            JpegEncoder::new(&mut jpeg)
                .write_image(&pixels, w, h, ExtendedColorType::Rgb8)
                .unwrap();
            for data in [png, jpeg] {
                let frame = decode(&data, 1024).expect("bounded panorama");
                assert_eq!(frame.source, (w, h));
                assert_eq!(frame.size, expected);
                assert_eq!(frame.bgra.len(), 1024 * 4);
            }
        }
    }

    #[test]
    fn photo_wic_png_preserves_premultiplied_alpha_and_channels() {
        let mut data = Vec::new();
        PngEncoder::new(&mut data)
            .write_image(
                &[255, 0, 0, 255, 0, 0, 255, 128],
                2,
                1,
                ExtendedColorType::Rgba8,
            )
            .unwrap();
        let frame = decode(&data, 32).expect("single-frame WIC PNG");
        assert_eq!(frame.source, (2, 1));
        assert_eq!(frame.size, (2, 1));
        assert_eq!(frame.bytes, 8);
        assert_eq!(&*frame.bgra, &[0, 0, 255, 255, 128, 0, 0, 128]);
    }

    #[test]
    fn photo_wic_bmp_respects_row_order_and_padding() {
        // 1 × 2, 24-bit BI_RGB. Padding bytes must never become alpha.
        let mut bmp = [0_u8; 62];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2] = 62;
        bmp[10] = 54;
        bmp[14] = 40;
        bmp[18] = 1;
        bmp[26] = 1;
        bmp[28] = 24;
        bmp[34] = 8;
        bmp[54..].copy_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
        for height in [2_i32, -2] {
            bmp[22..26].copy_from_slice(&height.to_le_bytes());
            let frame = decode(&bmp, 32).expect("opaque WIC BMP");
            assert_eq!(frame.source, (1, 2));
            let top = if height < 0 { 0 } else { 255 };
            assert_eq!(
                &*frame.bgra,
                &[top, 0, 255 - top, 255, 255 - top, 0, top, 255]
            );
        }
        bmp[30] = 3;
        assert!(decode(&bmp, 32).is_none());
    }

    #[test]
    fn bmp_bgra_uses_scanline_order_and_premultiplies_before_scaling() {
        // The two bytes between the header and the pixels are not image data.
        let mut bmp = [0_u8; 64];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2] = 64;
        bmp[10] = 56;
        bmp[14] = 40;
        bmp[18] = 1;
        bmp[26] = 1;
        bmp[28] = 32;
        bmp[56..].copy_from_slice(&[0, 0, 255, 0, 0, 255, 0, 128]);
        for (height, orientation) in [(2_i32, 4), (-2, 1)] {
            bmp[22..26].copy_from_slice(&height.to_le_bytes());
            let frame = decode(&bmp, 2).unwrap();
            assert_eq!(
                frame.exif,
                OrientationTransform::from_exif_orientation(orientation)
            );
            assert_eq!(&*frame.bgra, &[0, 0, 0, 0, 0, 128, 0, 128]);
            let fit = decode(&bmp, 1).unwrap();
            assert_eq!(fit.size, (1, 1));
            assert_eq!(&*fit.bgra, &[0, 64, 0, 64]);
        }
        bmp[63] = 0;
        assert_eq!(
            &*decode(&bmp, 2).unwrap().bgra,
            &[0, 0, 255, 255, 0, 255, 0, 255]
        );
        assert!(decode(&bmp[..63], 2).is_none());
        bmp[10..14].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&bmp, 2).is_none());
    }

    #[test]
    fn opaque_webp_uses_the_native_plane_and_bounds_expanded_pixels() {
        // The animation suite's opaque yellow VP8L still. Its single-symbol
        // Huffman tables encode the same colour for any canvas dimensions.
        let mut data =
            *b"RIFF\x18\0\0\0WEBPVP8L\x0b\0\0\0\x2f\xbf\xc0\x1f\0\xe8\x7f\xff\xa3\xff\x01\0";
        let frame = decode(&data, 96).expect("opaque RGB WebP should stay native");
        assert_eq!(frame.source, (192, 128));
        assert_eq!(frame.size, (96, 64));
        assert_eq!(frame.bytes, 96 * 64 * 4);
        let (pixels, remainder) = frame.bgra.as_chunks::<4>();
        assert!(remainder.is_empty());
        assert_eq!(pixels.len(), 96 * 64);
        assert!(pixels.iter().all(|&p| p == [0, 255, 255, 255]));

        // Fit previews must remain native above eight megapixels.
        data[21..25].copy_from_slice(&(4095_u32 | (2048 << 14)).to_le_bytes());
        let preview = decode(&data, 96).unwrap();
        assert_eq!(preview.source, (4096, 2049));
        assert_eq!(preview.size, (96, 48));
        let (pixels, remainder) = preview.bgra.as_chunks::<4>();
        assert!(remainder.is_empty());
        assert_eq!(pixels.len(), 96 * 48);
        assert!(pixels.iter().all(|&p| p == [0, 255, 255, 255]));

        // RGB fits in 200 MiB at 8192 x 6401, but VP8L's RGBA workspace does not.
        data[21..25].copy_from_slice(&(8191_u32 | (6400 << 14)).to_le_bytes());
        assert!(decode(&data, 96).is_none());
    }

    #[test]
    fn photo_webp_scales_premultiplied_colours_without_bleeding_hidden_pixels() {
        let mut data = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut data)
            .write_image(
                &[255, 0, 0, 0, 40, 100, 200, 128],
                2,
                1,
                ExtendedColorType::Rgba8,
            )
            .unwrap();
        let frame = decode(&data, 2).unwrap();
        assert_eq!(&*frame.bgra, &[0, 0, 0, 0, 100, 50, 20, 128]);
        let scaled = decode(&data, 1).unwrap();
        assert_eq!(scaled.source, (2, 1));
        assert_eq!(scaled.size, (1, 1));
        assert_eq!(&*scaled.bgra, &[50, 25, 10, 64]);
    }

    #[test]
    fn photo_webp_rejects_unrecognized_icc_even_without_the_vp8x_flag() {
        let mut data = Vec::new();
        let mut encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut data);
        encoder.set_icc_profile(vec![1, 2, 3]).unwrap();
        encoder
            .write_image(&[40, 100, 200, 128], 1, 1, ExtendedColorType::Rgba8)
            .unwrap();
        assert_eq!(&data[12..16], b"VP8X");
        data[20] &= !0x20;
        assert!(decode(&data, 1).is_none());
    }

    #[test]
    fn photo_wic_jpeg_reports_exif_dimensions_without_copying_the_decoded_plane() {
        let mut data = Vec::new();
        let mut encoder = JpegEncoder::new(&mut data);
        // Little-endian TIFF IFD, one SHORT orientation entry = 6 (clockwise quarter turn).
        encoder
            .set_exif_metadata(
                b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec(),
            )
            .unwrap();
        encoder
            .write_image(&[80; 6 * 4 * 3], 6, 4, ExtendedColorType::Rgb8)
            .unwrap();
        let frame = decode(&data, 3).expect("single-frame WIC JPEG");
        assert_eq!(frame.source, (4, 6));
        assert_eq!(frame.size, (2, 3));
        assert_eq!(frame.storage_size(), (3, 2));
        assert_eq!(frame.bytes, 24);
        assert_eq!(frame.exif.to_exif_orientation(), 6);
    }
}
